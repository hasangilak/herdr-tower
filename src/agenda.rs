//! The agenda ledger: everything the user asked for, kept until it is done
//! or someone says to drop it, so nothing falls through the cracks.
//!
//! An **agenda** is one request of the user's, in their own words: one
//! prompt that holds several tasks, work spread over several sessions or
//! Herdr spaces. Its **tasks** are what the tower handed out for it
//! (`tower dispatch`, `tower queue`, `tower start` register them by
//! themselves), each tied to the send queue's ids, so the ledger always
//! knows which session took which instruction, and when.
//!
//! Each task has one state machine (`TaskState`, `TaskState::next`):
//!
//! | From | Event | To |
//! |---|---|---|
//! | queued, stalled | delivered (its instruction went in) | running |
//! | queued, running, blocked, stalled | the session works on it | running |
//! | any open | the session asks something (dialog, or a turn that ends asking) | blocked |
//! | any open | its turn ends with a message | done-claimed |
//! | done-claimed (or any open, by hand) | the message its own turn ended with (not the turn before it) matches what was asked, or `tower agenda verify`, `tower job done` | verified |
//! | any but verified, abandoned | it says it couldn't, its turn failed, `tower agenda fail`, `tower job failed` | failed |
//! | any open | parked, expired, the session exited, vanished, errored, never took it, no progress | stalled |
//! | any | `tower agenda requeue`, a re-prompt, a follow-up for a session that waits | queued |
//! | any but verified | cancelled, `tower agenda abandon`, `close --force` | abandoned |
//!
//! Open: queued, running, blocked, done-claimed, stalled. Failed is not open
//! (the session stopped) but unfinished. Verified and abandoned are settled.
//! An agenda is `done` once every task is settled; `closed` and `abandoned`
//! are said by hand.
//!
//! Kept in `~/.local/state/herder-tower/agendas.json`, written whole through
//! a synced temporary file and a rename after every change: a crash leaves
//! the old ledger or the new one. The daemon holds it in memory and its
//! reconciler (`daemon::agendas`) moves the tasks; with no daemon running the
//! CLI reads and changes the file itself.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::hc::SessionStatus;
use crate::reading::{Reading, Says, ToRead};

/// A request the user made this long ago still collects what the tower hands out for it.
pub const REQUEST_MS: u64 = 30 * 60_000;
/// Delivered, the session free again, and it never took it: sent once more after this long
/// (longer than the send queue's retry window, so it is a new hand-over).
pub const REPROMPT_MS: u64 = 12 * 60_000;
/// Working, with nothing new on its screen, no turn, no hook event, for this long: stalled.
pub const STALL_MS: u64 = 25 * 60_000;
/// How the reason of such a stall begins: it may go on yet.
const NO_PROGRESS: &str = "no sign of progress";
/// A queue id the queue doesn't know, on a task that never went in, after this long: unaccounted for.
pub const UNKNOWN_MS: u64 = 10 * 60_000;
/// Taken, finished, with no final message from its hooks after this long: claimed done.
pub const NO_WORD_MS: u64 = 2 * 60_000;
/// How long a state must hold before the brain hears about it.
pub const GRACE_TROUBLE_MS: u64 = 45_000;
/// A claim the reconciler couldn't verify: the brain usually judges it from the watch report first.
pub const GRACE_CLAIM_MS: u64 = 3 * 60_000;
/// A part of it is still to come (`crate::reading`), and its session has done nothing for this long.
pub const GRACE_PART_MS: u64 = 30 * 60_000;
/// Waiting on the user this long: a reminder (the question itself was told when it came).
pub const GRACE_BLOCKED_MS: u64 = 30 * 60_000;
/// Unfinished work already told is told again after this long, at most `MAX_REMINDERS` times.
pub const REMIND_MS: u64 = 6 * 3_600_000;
pub const MAX_REMINDERS: u32 = 3;
/// Settled agendas are kept this long, then dropped (the newest few hundred stay regardless).
const KEEP_SETTLED_MS: u64 = 30 * 24 * 3_600_000;
/// A task that failed is sent once more by the tower itself (a quiet level) only this soon after
/// it failed: one that failed long ago (before a restart, under an older tower) is left as it is.
/// For this long after that retry, the brain's word that it failed is about the try before.
pub const AUTO_RETRY_MS: u64 = 10 * 60_000;
/// A finished request's receipt is asked for (`tower job done` says so) this long after it finished.
pub const RECEIPT_DUE_MS: u64 = 30 * 60_000;
const KEEP_AGENDAS: usize = 300;
const KEEP_STEPS: usize = 60;

pub fn path() -> PathBuf {
    crate::config::state_dir().join("agendas.json")
}

/// Where a task stands. On disk and on the wire: its kebab-case word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum TaskState {
    /// Handed out, not gone in yet (it waits in the send queue).
    #[default]
    Queued,
    /// Its session is on it.
    Running,
    /// Its session waits for a person (`question` says for what).
    Blocked,
    /// Its session ended its turn saying it's done; not verified yet.
    DoneClaimed,
    /// Done, checked: its last message matches what it was asked, or the brain or the user said so.
    Verified,
    /// It didn't work out (the session said so, its turn failed, or someone said so).
    Failed,
    /// Not moving and not finished: parked, its session gone, never taken, no progress.
    Stalled,
    /// Dropped on purpose (cancelled, abandoned, closed with its agenda).
    Abandoned,
}

impl TaskState {
    pub fn word(&self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Running => "running",
            TaskState::Blocked => "blocked",
            TaskState::DoneClaimed => "done-claimed",
            TaskState::Verified => "verified",
            TaskState::Failed => "failed",
            TaskState::Stalled => "stalled",
            TaskState::Abandoned => "abandoned",
        }
    }

    /// Nothing more will come of it, and nothing is owed.
    pub fn settled(&self) -> bool {
        matches!(self, TaskState::Verified | TaskState::Abandoned)
    }

    /// The reconciler still follows it.
    pub fn open(&self) -> bool {
        matches!(self, TaskState::Queued | TaskState::Running | TaskState::Blocked | TaskState::DoneClaimed | TaskState::Stalled)
    }

    /// Needs someone to look at it.
    pub fn trouble(&self) -> bool {
        matches!(self, TaskState::Blocked | TaskState::DoneClaimed | TaskState::Failed | TaskState::Stalled)
    }

    /// Where `ev` takes a task in this state (see the module's table).
    pub fn next(&self, ev: &TaskEv) -> Result<TaskState, Refused> {
        use TaskState::*;
        let s = *self;
        match ev {
            TaskEv::Requeue { .. } => Ok(Queued),
            TaskEv::Abandon { .. } => match s {
                Abandoned => Err(Refused::Same),
                Verified => Err(Refused::Settled(s)),
                _ => Ok(Abandoned),
            },
            TaskEv::Verify { .. } => match s {
                Verified => Err(Refused::Same),
                Abandoned => Err(Refused::Settled(s)),
                _ => Ok(Verified),
            },
            TaskEv::Fail { .. } => match s {
                Verified | Abandoned => Err(Refused::Settled(s)),
                _ => Ok(Failed),
            },
            // What the session does moves only an open task.
            _ if !s.open() => Err(Refused::Settled(s)),
            TaskEv::Delivered { .. } => Ok(match s {
                Queued | Stalled => Running,
                other => other,
            }),
            TaskEv::Working => match s {
                Queued | Blocked | Stalled => Ok(Running),
                Running => Err(Refused::Same),
                // Its turn is over; working again is the next instruction's (a requeue first).
                _ => Err(Refused::NotNow(s)),
            },
            TaskEv::Blocked { .. } => Ok(Blocked),
            TaskEv::Claimed { .. } => Ok(DoneClaimed),
            TaskEv::Stall { .. } => Ok(Stalled),
        }
    }
}

impl std::fmt::Display for TaskState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

/// What happens to a task.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskEv {
    /// Its instruction went in to `session` (typed, or a session started with it).
    Delivered { session: String, name: String, created_ms: Option<u64>, space: Option<String>, at_ms: u64, fresh: bool },
    /// The session works on it.
    Working,
    /// The session waits for a person.
    Blocked { question: String },
    /// The session ended its turn with this message.
    Claimed { said: String },
    /// Checked and done (`how`: by whom, on what grounds).
    Verify { how: String },
    Fail { why: String },
    Stall { why: String },
    /// A new try: this queue id carries it (`text`: a follow-up, when it isn't the instruction again).
    Requeue { queue_id: u64, text: String },
    Abandon { why: String },
}

/// A move the table doesn't allow.
#[derive(Debug, Clone, PartialEq)]
pub enum Refused {
    /// It is there already (with the same details).
    Same,
    /// It is verified, abandoned or failed: what its session does is no longer its.
    Settled(TaskState),
    /// Not from this state.
    NotNow(TaskState),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Same => f.write_str("it is there already"),
            Refused::Settled(s) => write!(f, "it is {s} already"),
            Refused::NotNow(s) => write!(f, "not while it is {s}"),
        }
    }
}

/// One move in a task's life.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub at_ms: u64,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Task {
    /// `a3.2`: its agenda's id and its place in it.
    pub id: String,
    /// Its id in a dispatch plan (`after` names these).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub plan_id: String,
    pub title: String,
    /// What the session was asked, whole.
    pub instruction: String,
    /// What it was told after (a follow-up, an answer to its question).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub followups: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Its session's address (`t5`, `vps/t2`), once it went in.
    pub session: String,
    pub name: String,
    /// When that terminal was made: another terminal at the same address is another session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// The send queue's ids for it, oldest first (the last is the current try).
    pub queue_ids: Vec<u64>,
    /// The history's job ids for it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<String>,
    /// Task ids in its agenda it waits for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// The plan stage it belongs to (`p1/s2`), when it was sent from a plan.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stage: String,
    pub state: TaskState,
    pub since_ms: u64,
    pub created_at_ms: u64,
    /// When the current try went in (0: not yet).
    pub delivered_ms: u64,
    /// It went in as a new session's first task.
    pub fresh: bool,
    /// What it waits for (blocked).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// What it said at the end of its turn (done-claimed and after).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub said: String,
    /// What was read in that (handed-out work only, `[agenda] read_claims`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
    /// Why it is where it is (stalled, failed, abandoned, how it was verified).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// Sent again by the reconciler.
    pub reprompts: u32,
    /// Tried again after it failed: by the tower itself (once, see
    /// `Ledger::failures`) or with `tower agenda requeue`.
    #[serde(skip_serializing_if = "is_zero")]
    pub retries: u32,
    /// When it was last tried again after a failure (0: never).
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub retried_ms: u64,
    /// It failed again after a retry, and that is in front of the user as a decision.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub raised: bool,
    /// The last sign of life: a hook event, a turn, its screen changing.
    pub progress_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// Its screen's last look (digits left out: timers move on their own), and when.
    pub screen: u64,
    pub screen_ms: u64,
    /// What the brain was told about it last (`state:why`), and when.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub told: String,
    pub told_ms: u64,
    pub history: Vec<Step>,
    /// The session that sent it, when it is a message from one session to
    /// another (while the tower tells everything, such a message is a task):
    /// its address. Never a request of the user's (`is_message`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Task {
    /// A message one session sent another, not work the user asked for: by
    /// its recorded sender, or, on what an older tower kept (when such
    /// messages were tasks, and those it took for the user's typing), by how
    /// it opens ("From t7h: …", "From web (t7h): …": `peers::sender_in`).
    pub fn is_message(&self) -> bool {
        self.from.is_some() || crate::peers::sender_in(&self.instruction).is_some()
    }
}

/// Whether the user typed `t` themselves, in its session's own terminal, in
/// an agenda of `origin`: they were there to see its turn end. What the
/// tower handed out for such a request (it has a queue id) went to sessions
/// nobody was looking at.
fn typed_there(origin: &str, t: &Task) -> bool {
    origin == TERMINAL && t.queue_ids.is_empty()
}

fn is_zero_ms(n: &u64) -> bool {
    *n == 0
}

impl Task {
    /// It as the user sees it while its session waits for the tower's answer,
    /// not for theirs (None: it waits for nobody).
    pub fn not_the_users(&self) -> Option<Task> {
        (self.state == TaskState::Blocked).then(|| Task { state: TaskState::Running, question: String::new(), ..self.clone() })
    }

    /// Moves it by `ev` (the table, plus its details). Ok(false): only details changed.
    pub fn apply(&mut self, ev: TaskEv, now: u64) -> Result<bool, Refused> {
        let to = self.state.next(&ev)?;
        let why = match ev {
            TaskEv::Delivered { session, name, created_ms, space, at_ms, fresh } => {
                let rebound = self.session != session || self.delivered_ms != at_ms;
                if !rebound && to == self.state {
                    return Err(Refused::Same);
                }
                let why = format!("went in to {} ({name})", session);
                self.session = session;
                self.name = name;
                self.created_ms = created_ms;
                if space.is_some() {
                    self.space = space;
                }
                self.delivered_ms = at_ms;
                self.fresh = fresh;
                self.progress_ms = now;
                why
            }
            TaskEv::Working => {
                self.progress_ms = now;
                "working on it".into()
            }
            TaskEv::Blocked { question } => {
                if self.state == TaskState::Blocked && self.question == question {
                    return Err(Refused::Same);
                }
                self.question = question.clone();
                if question.is_empty() { "waits for someone".into() } else { format!("asks: {}", clip(&question, 200)) }
            }
            TaskEv::Claimed { said } => {
                if self.state == TaskState::DoneClaimed && self.said == said {
                    return Err(Refused::Same);
                }
                // (A turn that ended without a word it could read says nothing new.)
                if self.said != said && !no_words(&said) && let Some(r) = &mut self.reading {
                    r.again(now);
                }
                self.said = said;
                self.question.clear();
                "ended its turn".into()
            }
            TaskEv::Verify { how } | TaskEv::Fail { why: how } | TaskEv::Stall { why: how } | TaskEv::Abandon { why: how } => {
                if to == self.state && self.why == how {
                    return Err(Refused::Same);
                }
                self.why = how.clone();
                how
            }
            TaskEv::Requeue { queue_id, text } => {
                if !self.queue_ids.contains(&queue_id) {
                    self.queue_ids.push(queue_id);
                }
                let text = text.trim().to_string();
                if !text.is_empty() && text != self.instruction && !self.followups.contains(&text) {
                    self.followups.push(text.clone());
                }
                // A try after it failed: counted, and what the user was asked about the failure is over.
                if self.state == TaskState::Failed {
                    self.retries += 1;
                    self.retried_ms = now;
                }
                self.raised = false;
                // The next try binds afresh, from its queue id.
                self.delivered_ms = 0;
                self.question.clear();
                self.why.clear();
                self.told.clear();
                self.reading = None;
                if text.is_empty() { format!("again, as #{queue_id}") } else { format!("told more, as #{queue_id}: {}", clip(&text, 160)) }
            }
        };
        if to != self.state {
            self.state = to;
            self.since_ms = now;
        }
        self.history.push(Step { at_ms: now, state: self.state, why });
        if self.history.len() > KEEP_STEPS {
            let n = self.history.len() - KEEP_STEPS;
            self.history.drain(..n);
        }
        Ok(true)
    }

    /// The current try's queue id.
    pub fn queue_id(&self) -> Option<u64> {
        self.queue_ids.last().copied()
    }

    /// Everything it was asked, for judging what it said.
    fn asked(&self) -> Vec<&str> {
        let mut v = vec![self.instruction.as_str()];
        v.extend(self.followups.iter().map(String::as_str));
        v
    }

    /// It isn't finished, as its session said: a later message may say it is.
    fn goes_on(&self) -> bool {
        self.reading.as_ref().is_some_and(|r| r.open.is_some())
    }

    /// Where a claim stands: what was read in it, or what it says.
    pub fn claim_line(&self) -> String {
        match &self.reading {
            Some(r) if r.says.or(r.open).is_some() => r.line(),
            _ => format!("said: {}", self.said),
        }
    }

    /// Whether the brain should hear of this claim now. One with a part still
    /// to come mostly goes on by itself within minutes: only when nothing has
    /// followed for a while, its session at rest.
    fn claim_due(&self, now: u64) -> bool {
        let (from, grace) = match &self.reading {
            Some(r) if r.says == Some(Says::Part) => (self.since_ms.max(r.busy_ms), GRACE_PART_MS),
            // Being read (tried twice), or the switch was turned off meanwhile.
            Some(r) if r.says.is_none() => (self.since_ms.max(r.busy_ms), 2 * GRACE_CLAIM_MS),
            _ => (self.since_ms, GRACE_CLAIM_MS),
        };
        now.saturating_sub(from) >= grace
    }

    /// Why it stands still when its session has ended and what was read in
    /// its last words doesn't finish it.
    fn left_open(&self) -> Option<String> {
        let r = self.reading.as_ref()?;
        r.says.filter(|s| *s != Says::Finished).map(|_| format!("its session ended, and {}", r.line()))
    }

    /// In trouble only by what was read in its session's words: its space's
    /// tower looks at it, and the user is never asked. (One that stalls for
    /// any other reason, an error, no progress, is told as ever.)
    fn towers_own(&self) -> bool {
        match self.state {
            TaskState::DoneClaimed => self.reading.is_some(),
            TaskState::Stalled => self.left_open().is_some_and(|w| w == self.why),
            _ => false,
        }
    }

    /// Whether its last message is to be read now.
    fn to_be_read(&self, now: u64) -> bool {
        self.state == TaskState::DoneClaimed && self.reading.as_ref().is_some_and(|r| r.due(now))
    }

    fn who(&self) -> String {
        match (self.name.is_empty(), self.session.is_empty()) {
            (_, true) => "no session yet".into(),
            (true, false) => self.session.clone(),
            (false, false) => format!("{} ({})", self.name, self.session),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AgendaState {
    #[default]
    Open,
    /// Every task settled, by itself.
    Done,
    /// Closed by hand.
    Closed,
    Abandoned,
}

impl AgendaState {
    pub fn word(&self) -> &'static str {
        match self {
            AgendaState::Open => "open",
            AgendaState::Done => "done",
            AgendaState::Closed => "closed",
            AgendaState::Abandoned => "abandoned",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Agenda {
    /// `a3`.
    pub id: String,
    /// The user's words, as they asked (or the instruction, for work the tower started itself).
    pub words: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// `user` (a request), `tower` (the brain handed it out on its own) or
    /// `terminal` (the user typed it in a session's own terminal).
    pub origin: String,
    /// When the request it came from was heard (0: none).
    pub request_ms: u64,
    pub spaces: Vec<String>,
    /// The space the user asked it in (a space's view, its tower); None: of the main tower.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_in: Option<String>,
    pub created_ms: u64,
    pub state: AgendaState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub tasks: Vec<Task>,
    /// The brain was told it's all done.
    pub told_done: bool,
    pub reminded: u32,
    pub reminded_ms: u64,
    /// When its receipt was given (`tower receipt`): one per request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_ms: Option<u64>,
    /// Typed in a session's window: when a tower last heard that what was
    /// handed out for it is done (0: never). More handed out later is told
    /// once it is done too.
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub last_word_ms: u64,
}

impl Agenda {
    pub fn unfinished(&self) -> Vec<&Task> {
        self.tasks.iter().filter(|t| !t.state.settled()).collect()
    }

    pub fn live(&self) -> bool {
        matches!(self.state, AgendaState::Open)
    }

    /// Open ↔ done, as its tasks are: done once every one is settled.
    fn settle(&mut self, now: u64) {
        let all = !self.tasks.is_empty() && self.tasks.iter().all(|t| t.state.settled());
        match (self.state, all) {
            (AgendaState::Open, true) => {
                self.state = AgendaState::Done;
                self.closed_ms = Some(now);
            }
            (AgendaState::Done, false) => {
                self.state = AgendaState::Open;
                self.closed_ms = None;
                self.told_done = false;
            }
            _ => {}
        }
        let mut spaces: Vec<String> = self.spaces.clone();
        for t in &self.tasks {
            if let Some(s) = &t.space
                && !spaces.contains(s)
            {
                spaces.push(s.clone());
            }
        }
        self.spaces = spaces;
    }

    /// `2/3 verified`.
    pub fn tally(&self) -> String {
        let v = self.tasks.iter().filter(|t| t.state == TaskState::Verified).count();
        let a = self.tasks.iter().filter(|t| t.state == TaskState::Abandoned).count();
        let mut s = format!("{v}/{} verified", self.tasks.len());
        if a > 0 {
            s += &format!(", {a} abandoned");
        }
        s
    }

    /// The space whose tower hears that it is done: its tasks' one, else,
    /// for a request typed in a session's window, the one that is in.
    fn told_in(&self) -> Option<String> {
        self.space().or_else(|| self.tasks.iter().find(|t| typed_there(&self.origin, t)).and_then(|t| t.space.clone()))
    }

    /// Nothing more comes of `t`: it is settled, or the user typed it in its
    /// session's window and saw it break off (the window was closed in the
    /// middle of its turn, or it said that it couldn't). One that only shows
    /// no progress still runs.
    fn over(&self, t: &Task) -> bool {
        let broke_off = t.state == TaskState::Failed || (t.state == TaskState::Stalled && !t.why.starts_with(NO_PROGRESS));
        t.state.settled() || (typed_there(&self.origin, t) && broke_off)
    }

    /// What was handed out for it and came to its end after `since`.
    fn handed_since(&self, since: u64) -> Vec<&Task> {
        self.tasks.iter().filter(|t| !t.queue_ids.is_empty() && t.state.settled() && t.since_ms > since).collect()
    }

    /// Until when its tower knows, or the user was told, what is done of it.
    fn told_until(&self) -> u64 {
        self.last_word_ms.max(self.receipt_ms.unwrap_or(0))
    }

    /// When the last of its tasks changed.
    fn quiet_since(&self) -> u64 {
        self.tasks.iter().map(|t| t.since_ms).max().unwrap_or(0)
    }

    /// Typed in a session's window, nothing of it runs any more, and
    /// something handed out for it came to its end: its tower hasn't heard
    /// so yet. (Not of what is over for a day: kept by an older tower.)
    fn owes_last_word(&self, now: u64) -> bool {
        self.origin == TERMINAL
            && matches!(self.state, AgendaState::Open | AgendaState::Done)
            && !self.told_done
            && self.tasks.iter().all(|t| self.over(t))
            && self.handed_since(self.told_until()).iter().any(|t| t.state == TaskState::Verified)
            && now.saturating_sub(self.quiet_since()) < LAST_WORD_LATE_MS
    }

    /// What its tower hears then: of what it hasn't heard of yet.
    fn last_word(&self) -> Note {
        let new = self.handed_since(self.told_until());
        let done = new.iter().filter(|t| t.state == TaskState::Verified).count();
        let again = if self.told_until() > 0 { "handed out for it since is done too" } else { "handed out for it is done" };
        // Not all of it, then: the tower doesn't say so either.
        let broke_off: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| !t.state.settled())
            .map(|t| format!(" The part {} was on itself broke off ({}: {}), and they saw that: speak only of what was handed out.", if t.name.is_empty() { &t.session } else { &t.name }, t.state, clip(&t.why, 120)))
            .take(1)
            .collect();
        Note {
            space: self.told_in(),
            msg: format!(
                "[agenda] {}: what was {again} ({done}/{} verified): {}. The user asked: \"{}\".{} Tell them in one line that it's done.",
                self.id,
                new.len(),
                named(&new),
                clip(&self.words, 200),
                broke_off.concat()
            ),
            speech: format!("What was {again}: {}.", clip(&self.title_or_words(), 60)),
            ..Default::default()
        }
    }

    /// The one space its tasks share, if they do (for the focus).
    fn space(&self) -> Option<String> {
        let set: BTreeSet<&String> = self.tasks.iter().filter_map(|t| t.space.as_ref()).collect();
        if set.len() == 1 { set.into_iter().next().cloned() } else { None }
    }
}

/// How a task registers: what the send queue did, and what the caller knows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tag {
    /// Join this agenda (`a3`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agenda: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub plan_id: String,
    /// Plan ids (in the same agenda) it waits for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// Not for the ledger (a start whose queue item already stands for it).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skip: bool,
    /// The plan stage it belongs to (`p1/s2`: see `crate::plans`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage: String,
    /// The session that sent it (the daemon's word, by who ran `tower
    /// queue`): a message from one session to another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The brain that ran it (`tower`, `tower-<space>`), by the daemon's word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brain: Option<String>,
    /// That brain's space, for a space's own tower (None: the main tower).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brain_space: Option<String>,
    /// That brain was on a note of the tower's (`[session]`, `[agenda]`,
    /// `[watch]`, …), not the user's words, when it ran it: no work for the
    /// user's request.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
}

/// A registration: a queue id, its session (empty: one still to start) and text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reg {
    pub queue_id: u64,
    pub session: String,
    pub name: String,
    pub text: String,
    pub tag: Tag,
    /// The space its session is in, as Herdr says (None: not known, or one still to start).
    pub session_space: Option<String>,
}

impl Agenda {
    /// A request of the user's: asked of the tower (`user`) or typed in a
    /// session's own terminal (`terminal`), not handed out by the tower on its own.
    pub fn users(&self) -> bool {
        self.origin == "user" || self.origin == TERMINAL
    }
}

/// How much earlier than a task went in its own turn may have begun, by the
/// clocks of the two that say so (the turn's hook, and the tower as it typed).
const TURN_SLACK_MS: u64 = 1_000;

/// How long a request typed in a session's window is done before a tower
/// hears so (more may be handed out for it), and how long the user is quiet
/// there, and with that tower, before it does (`Ledger::news_while`).
pub const LAST_WORD_MS: u64 = 2 * 60_000;

/// What has been over for this long is no news any more.
const LAST_WORD_LATE_MS: u64 = 24 * 3_600_000;

/// How many of a finished request's tasks its note names (the last ones).
const NAMED_DONE: usize = 8;

/// These tasks with their states, the last `NAMED_DONE` of them by name.
fn named(tasks: &[&Task]) -> String {
    let more = tasks.len().saturating_sub(NAMED_DONE);
    let mut titles: Vec<String> = tasks[more..].iter().map(|t| format!("{} ({})", t.title, t.state)).collect();
    if more > 0 {
        titles.push(format!("and {more} more"));
    }
    titles.join("; ")
}

/// The origin of the user's own work typed in a session's terminal (see `Ledger::typed`).
pub const TERMINAL: &str = "terminal";

/// A request the user typed in a session's own terminal.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Typed {
    pub session: String,
    pub name: String,
    /// When that terminal was made.
    pub created_ms: Option<u64>,
    pub space: Option<String>,
    pub words: String,
    /// When its prompt hook said it went in.
    pub at_ms: u64,
}

/// The user's latest request, as the daemon heard it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Heard {
    pub text: String,
    pub at_ms: u64,
    /// The space it was asked in (a space's view, its tower); None: of the main tower.
    pub space: Option<String>,
}

/// A prompt that is a note of the tower's to a brain (`[session] …`,
/// `[agenda] …`, `[watch] …`, `[question] …`), not the user's words (`[voice] …`).
pub fn is_note(prompt: &str) -> bool {
    let Some(rest) = prompt.trim_start().strip_prefix('[') else { return false };
    let word: String = rest.chars().take_while(|c| *c != ']' && !c.is_whitespace()).collect();
    !word.is_empty() && word.len() <= 24 && word != "voice"
}

/// The user's `words` name `space`: its whole name, or its last part
/// (`storefront-users-filter › bug-catalogue-quick`: "bug-catalogue-quick",
/// "catalogue quick" with the "bug" left off), as words of their own,
/// any case, hyphens as spaces. A part of one word or two letters never does.
pub fn names_space(words: &str, space: &str) -> bool {
    let flat = |s: &str| s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let said = format!(" {} ", flat(words));
    let has = |name: &str| name.len() >= 4 && said.contains(&format!(" {name} "));
    let last = space.rsplit('›').next().unwrap_or(space);
    let bare = flat(last).strip_prefix("bug ").map(String::from).unwrap_or_default();
    has(&flat(space)) || has(&flat(last)) || (bare.contains(' ') && has(&bare))
}

/// Two spaces' names are the same one.
fn same_space(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Whether a task handed out now (`reg`, into `space`) is work for the
/// user's fresh request `heard`: not a message between sessions, not what
/// a brain did on a note of the tower's (`relay`), not a space's tower's
/// unless the request was asked of it, and only into the space the request
/// was asked in (one asked of the main tower: wherever the main tower hands it).
fn for_request(reg: &Reg, heard: &Heard, space: Option<&str>) -> bool {
    if reg.tag.from.is_some() || reg.tag.relay {
        return false;
    }
    if let Some(own) = reg.tag.brain_space.as_deref()
        && heard.space.as_deref().is_none_or(|h| !same_space(h, own))
    {
        return false;
    }
    match heard.space.as_deref() {
        Some(asked) => space.is_none_or(|s| same_space(s, asked)),
        None => true,
    }
}

/// Where a registration went.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Registered {
    pub agenda: String,
    pub task: String,
    /// `new` (a task), `followup` (more for a task that waited), `same` (a retry).
    pub how: &'static str,
}

/// What the send queue knows about one of its ids.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum QueueFact {
    /// Still waiting (for its session, for what it waits for, or to start).
    Waiting { session: String, parked: Option<String>, start: bool },
    /// Being typed this moment.
    Claimed,
    /// It went in. `next_ms`: when the next instruction went in to that session (its turn was over by then).
    Delivered { session: String, at_ms: u64, turn_before: Option<u64>, taken: bool, finished: bool, next_ms: Option<u64> },
    Cancelled,
    /// Not sent: the user had told its session themselves, in its terminal (their words).
    Covered { said: String },
    /// Parked a week, then put away.
    Expired { why: String },
    /// Not known (never, or long forgotten).
    #[default]
    Unknown,
}

/// What Herdr says about a session now.
#[derive(Debug, Clone, PartialEq)]
pub enum Live {
    Here { status: SessionStatus, created_ms: Option<u64>, turn: Option<u64>, name: String, space: Option<String> },
    /// The terminal is there; its program ended.
    Exited,
    /// Herdr doesn't know it.
    Gone,
    Unreachable,
}

/// What a session's own hooks said (`daemon::sessions`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HookFact {
    pub state: SessionStatus,
    pub event: String,
    pub event_ms: u64,
    pub prompt_ms: u64,
    pub said: String,
    pub said_ms: u64,
    pub notice: String,
    pub started_ms: u64,
}

/// Everything the reconciler knows about one task now.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    pub queue: QueueFact,
    /// None: not looked at.
    pub live: Option<Live>,
    pub hook: Option<HookFact>,
    /// The question card open for its session.
    pub question: Option<String>,
    /// A fresh look at its screen (digits left out), when one was taken.
    pub screen: Option<u64>,
    /// Whether its last message is read (`[agenda] read_claims`), or judged by its words.
    pub reads: bool,
}

/// What the reconciler should do beyond moving a task.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Send its instruction again (the session never took it).
    Reprompt { task: String, session: String, text: String },
}

/// What is done about a task that failed (`Ledger::failures`).
#[derive(Debug, Clone, PartialEq)]
pub enum FailedTask {
    /// The first time: its instruction goes to its session once more.
    Retry { task: String, session: String, text: String, why: String },
    /// Again, after a retry: the user's to decide (try once more, or drop it).
    Decide { task: String, title: String, session: String, name: String, space: Option<String>, why: String },
}

/// Why a task's instruction doesn't go to the terminal that has its
/// session's address now: it isn't the one the task was handed to (`given`:
/// when that one was made; `there`: when the one there now was). An address
/// comes back for the next terminal, and what the tower sends by itself must
/// never land in a stranger. None: the same one, or nothing says otherwise.
pub fn another_terminal(session: &str, given: Option<u64>, there: Option<u64>) -> Option<String> {
    match (given, there) {
        (Some(was), Some(now)) if was != now => Some(format!("{session} is another terminal now than the one the task was given to")),
        _ => None,
    }
}

/// A note for the brain.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Note {
    pub session: String,
    pub name: String,
    pub space: Option<String>,
    pub msg: String,
    pub speech: String,
}

/// The lines of one agenda note for one space: the tasks there (`Ledger::news`).
struct NoteGroup {
    /// Its tasks' space; None: not known (then it is one session's: the radar finds its space).
    space: Option<String>,
    session: String,
    name: String,
    lines: Vec<String>,
    /// Only what was read in sessions' words (`Task::towers_own`): never with anything else in one note.
    towers_own: bool,
}

impl NoteGroup {
    /// `line` about `t`, with the others of its space (or of its session, when its space isn't known).
    fn add(groups: &mut Vec<NoteGroup>, t: &Task, line: String) {
        let towers_own = t.towers_own();
        let found = groups.iter_mut().filter(|g| g.towers_own == towers_own).find(|g| match (&g.space, &t.space) {
            (Some(a), Some(b)) => same_space(a, b),
            (None, None) => g.session == t.session,
            _ => false,
        });
        match found {
            Some(g) => g.lines.push(line),
            None => groups.push(NoteGroup { space: t.space.clone(), session: t.session.clone(), name: t.name.clone(), lines: vec![line], towers_own }),
        }
    }
}

/// A task the reconciler needs facts for.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub task: String,
    pub queue_id: Option<u64>,
    pub session: String,
    pub state: TaskState,
    /// Its screen is due a look (working a while with no other sign of life).
    pub look: bool,
}

/// What `judge` makes of a session's last message, against what it was asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// It says it's done, and talks about what it was asked.
    Done(String),
    /// It says it couldn't.
    Failed(String),
    /// It waits for the user.
    Asks(String),
    /// Can't tell: someone should look.
    Unclear(String),
}

/// How long after a session's turn ended a verdict on it (`tower job
/// done`) is still about that turn's task, not a newer one that went in since.
pub const TURN_JUDGED_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    pub next_id: u64,
    pub agendas: Vec<Agenda>,
    /// Tasks moved to another agenda (`tower agenda move`): old id → new id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub moved: BTreeMap<String, String>,
}

static TMP: AtomicU64 = AtomicU64::new(0);

impl Ledger {
    /// The ledger in `path`. A file that doesn't parse is kept aside (never lost) and the ledger starts empty.
    pub fn load_from(path: &Path) -> Ledger {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                let aside = path.with_extension(format!("bad-{}.json", crate::history::now_ms()));
                let _ = std::fs::copy(path, &aside);
                eprintln!("[agenda] {} unreadable ({e}); kept as {}", path.display(), aside.display());
                Ledger::default()
            }),
            Err(_) => Ledger::default(),
        }
    }

    /// Written whole: a synced temporary file, then a rename. A crash leaves the old ledger or the new one.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), TMP.fetch_add(1, Ordering::Relaxed)));
        let written = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
            f.sync_all()
        })();
        if let Err(e) = written.and_then(|_| crate::kept::make_way(path)).and_then(|_| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            bail!("saving {}: {e}", path.display());
        }
        Ok(())
    }

    pub fn agenda(&self, id: &str) -> Option<&Agenda> {
        self.agendas.iter().find(|a| a.id == id)
    }

    /// What a task just registered (`r`) hands out of a request of the
    /// user's into a space whose goal it may widen: that space (its own,
    /// else `session_space`, its session's), the user's words, and when they
    /// asked. Only a space the user's words are about: the one they asked
    /// in, or one they name (`names_space`); never one whose sessions only
    /// got work while the request was fresh. None for work the tower started
    /// on its own, typed in a terminal, with no space, or with no request
    /// heard (an agenda opened with its words, as `tower launch` opens one
    /// for its ticket).
    pub fn request_in_space(&self, r: &Registered, session_space: Option<&str>) -> Option<(String, String, u64)> {
        let a = self.agenda(&r.agenda).filter(|a| a.origin == "user" && a.request_ms > 0)?;
        let own = a.tasks.iter().find(|t| t.id == r.task).and_then(|t| t.space.clone());
        let space = own.or_else(|| session_space.map(String::from)).filter(|s| !s.trim().is_empty())?;
        let about = a.asked_in.as_deref().is_some_and(|s| same_space(s, &space)) || names_space(&a.words, &space);
        about.then(|| (space, a.words.clone(), a.request_ms))
    }

    fn agenda_mut(&mut self, id: &str) -> Option<&mut Agenda> {
        self.agendas.iter_mut().find(|a| a.id == id)
    }

    /// A task's id now: its own, when a task has it (a live task beats an
    /// alias), else the one it was moved to, if it was (`moved`).
    fn now_id(&self, id: &str) -> String {
        if self.agendas.iter().any(|a| a.tasks.iter().any(|t| t.id == id)) {
            return id.to_string();
        }
        let mut id = id.to_string();
        for _ in 0..8 {
            match self.moved.get(&id) {
                Some(next) => id = next.clone(),
                None => break,
            }
        }
        id
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        let id = self.now_id(id);
        self.agendas.iter().flat_map(|a| a.tasks.iter()).find(|t| t.id == id)
    }

    fn task_mut(&mut self, id: &str) -> Option<&mut Task> {
        let id = self.now_id(id);
        self.agendas.iter_mut().flat_map(|a| a.tasks.iter_mut()).find(|t| t.id == id)
    }

    fn agenda_of(&self, task: &str) -> Option<&Agenda> {
        let task = self.now_id(task);
        self.agendas.iter().find(|a| a.tasks.iter().any(|t| t.id == task))
    }

    /// `a3`, `3`, `#3` (an agenda) or `a3.2` (a task): which it is.
    pub fn resolve(&self, target: &str) -> Result<Target> {
        let t = target.trim().trim_start_matches('#');
        let t = if t.chars().next().is_some_and(|c| c.is_ascii_digit()) { format!("a{t}") } else { t.to_string() };
        if let Some(task) = self.task(&t) {
            return Ok(Target::Task(task.id.clone()));
        }
        if self.agenda(&t).is_some() {
            return Ok(Target::Agenda(t));
        }
        bail!("no agenda or task {target} (`tower agenda` lists them)")
    }

    /// The one receipt for a finished request (`target`: its agenda, or one
    /// of its tasks): refused while tasks are open, and a second time, unless
    /// more was handed out for it since and is done. Its
    /// agenda's id, the spaces it was about, and whether the user asked for
    /// it (not work the tower started on its own).
    pub fn receipt(&mut self, target: &str, now: u64) -> Result<(String, Vec<String>, bool)> {
        let id = match self.resolve(target)? {
            Target::Agenda(a) => a,
            Target::Task(t) => self.agenda_of(&t).map(|a| a.id.clone()).unwrap_or_default(),
        };
        let Some(a) = self.agenda_mut(&id) else { bail!("no agenda {target} (`tower agenda` lists them)") };
        // (A typed turn that broke off is no end by itself: it doesn't hold up what was handed out and is done.)
        let handed = a.handed_since(0).iter().any(|t| t.state == TaskState::Verified);
        let open: Vec<String> = a.unfinished().iter().filter(|t| !(handed && a.over(t))).map(|t| format!("{} \"{}\" is {}", t.id, t.title, t.state)).collect();
        if !open.is_empty() {
            bail!("{id} isn't finished: {}. Verify or drop what is open first; its receipt comes once, at the end.", open.join("; "));
        }
        if a.receipt_ms.is_some_and(|r| !a.handed_since(r).iter().any(|t| t.state == TaskState::Verified)) {
            bail!("{id} has its receipt already: one per request");
        }
        a.receipt_ms = Some(now);
        let mut spaces = a.spaces.clone();
        for s in a.tasks.iter().filter_map(|t| t.space.clone()) {
            if !spaces.contains(&s) {
                spaces.push(s);
            }
        }
        Ok((id, spaces, a.origin != "tower"))
    }

    /// The request of the user's that `session` worked on, finished within
    /// the last `within` ms, whose receipt hasn't been given: the latest.
    pub fn receipt_due(&self, session: &str, now: u64, within: u64) -> Option<&Agenda> {
        self.agendas.iter().rev().find(|a| {
            a.state == AgendaState::Done
                && a.receipt_ms.is_none()
                && a.origin != "tower"
                && a.origin != TERMINAL
                && a.closed_ms.is_some_and(|c| now.saturating_sub(c) < within)
                && a.tasks.iter().any(|t| t.session == session)
        })
    }

    /// A new agenda for `words`. A request that has one already gets that one.
    pub fn open(&mut self, words: &str, title: &str, origin: &str, request_ms: u64, spaces: &[String], now: u64) -> String {
        if request_ms > 0
            && let Some(a) = self.agendas.iter().find(|a| a.request_ms == request_ms && a.live())
        {
            return a.id.clone();
        }
        self.next_id = self.next_id.max(self.agendas.iter().filter_map(|a| a.id.trim_start_matches('a').parse::<u64>().ok()).max().unwrap_or(0)) + 1;
        let id = format!("a{}", self.next_id);
        self.agendas.push(Agenda {
            id: id.clone(),
            words: words.trim().to_string(),
            title: title.trim().to_string(),
            origin: origin.into(),
            request_ms,
            spaces: spaces.to_vec(),
            created_ms: now,
            ..Default::default()
        });
        id
    }

    /// The task the send queue's id stands for.
    pub fn by_queue_id(&self, id: u64) -> Option<&Task> {
        self.agendas.iter().flat_map(|a| a.tasks.iter()).find(|t| t.queue_ids.contains(&id))
    }

    /// The task `session` is on, or was until `within` ms ago: one handed
    /// out and not through its turn yet (queued, running, blocked), or one
    /// whose turn just ended. None: nothing was asked of it lately (what
    /// the user typed in its terminal is their own conversation there).
    pub fn at_work_on(&self, session: &str, now: u64, within: u64) -> Option<&Task> {
        self.handed()
            .map(|(_, t)| t)
            .filter(|t| !session.is_empty() && t.session == session)
            .filter(|t| matches!(t.state, TaskState::Queued | TaskState::Running | TaskState::Blocked) || now.saturating_sub(t.since_ms) < within)
            .max_by_key(|t| (t.delivered_ms, t.created_at_ms))
    }

    /// The tasks that stand failed and aren't dealt with. One that just
    /// failed for the first time is sent once more by the tower itself
    /// (`retry`: at a quiet level; while the tower tells everything the
    /// brain hears of it and asks the user, as before). One that failed
    /// again after a retry (the tower's, or `tower agenda requeue`) is the
    /// user's to decide, once.
    pub fn failures(&self, retry: bool, now: u64) -> Vec<FailedTask> {
        let mut out = vec![];
        for t in self.handed().filter(|(a, t)| a.live() && t.state == TaskState::Failed).map(|(_, t)| t) {
            if t.retries == 0 {
                if retry && !t.session.is_empty() && now.saturating_sub(t.since_ms) <= AUTO_RETRY_MS {
                    out.push(FailedTask::Retry {
                        task: t.id.clone(),
                        session: t.session.clone(),
                        text: t.followups.last().cloned().unwrap_or_else(|| t.instruction.clone()),
                        why: t.why.clone(),
                    });
                }
            } else if !t.raised {
                out.push(FailedTask::Decide {
                    task: t.id.clone(),
                    title: t.title.clone(),
                    session: t.session.clone(),
                    name: t.name.clone(),
                    space: t.space.clone(),
                    why: t.why.clone(),
                });
            }
        }
        out
    }

    /// The task on `session` that failed a moment ago and is on its way
    /// again (tried once more, its new turn not over): word that "it failed"
    /// now is about the try before, which is dealt with.
    pub fn retrying(&self, session: &str, now: u64) -> Option<String> {
        self.unfinished_on(session)
            .filter(|t| matches!(t.state, TaskState::Queued | TaskState::Running) && t.retries > 0 && now.saturating_sub(t.retried_ms) <= AUTO_RETRY_MS)
            .map(|t| t.id.clone())
    }

    /// The tower's own retry of a failed task couldn't be sent (`why`): it
    /// counts as tried, so the failure goes to the user.
    pub fn retry_unsent(&mut self, task: &str, why: &str) {
        if let Some(t) = self.task_mut(task) {
            t.retries += 1;
            t.why = format!("{}; and it couldn't be sent again: {why}", t.why.trim_end_matches('.'));
        }
    }

    /// A task's second failure is in front of the user as a decision.
    /// `told`: the brain hears of it from that (it isn't told the failure again).
    pub fn decided(&mut self, task: &str, told: bool, now: u64) {
        if let Some(t) = self.task_mut(task) {
            t.raised = true;
            if told {
                t.told = format!("{}:{}", t.state.word(), t.why);
                t.told_ms = now;
            }
        }
    }

    /// The tasks whose second failure is in front of the user now.
    pub fn failed_twice(&self) -> Vec<String> {
        self.agendas.iter().filter(|a| a.live()).flat_map(|a| a.tasks.iter()).filter(|t| t.state == TaskState::Failed && t.raised).map(|t| t.id.clone()).collect()
    }

    /// The task a verdict on `session` (`tower job done|failed`) is about,
    /// and whether it is settled already: the one whose turn answered last.
    /// A turn answers when it ends (claimed done) or ends on a question
    /// (blocked), after its task went in. A verdict comes after that answer:
    /// a task that went in afterwards hasn't answered anything yet, and an
    /// older one that answered earlier (the plan's long task, under a short
    /// note that went in after it) isn't what the verdict is about. A task
    /// settled at its own turn's end stays as it is (nothing changes). With
    /// no turn answered lately (`TURN_JUDGED_MS`): the newest unfinished
    /// task, as before.
    pub fn judged_task(&self, session: &str, now: u64) -> Option<(String, bool)> {
        let answered = |t: &Task| {
            t.history
                .iter()
                .filter(|h| matches!(h.state, TaskState::DoneClaimed | TaskState::Blocked) && t.delivered_ms > 0 && h.at_ms >= t.delivered_ms)
                .map(|h| h.at_ms)
                .max()
        };
        // Every request's, done ones too: the task its turn's end settled is often its request's
        // last, and that request is done by then (a781.2, 2026-11-19). A task that hasn't gone in
        // (the queue typed it a moment ago: a852.2) has answered nothing, so it is never the one
        // while a turn answered lately.
        let last = self
            .agendas
            .iter()
            .flat_map(|a| a.tasks.iter())
            .filter(|t| !session.is_empty() && t.session == session)
            .filter_map(|t| answered(t).map(|at| (at, t)))
            .max_by_key(|(at, t)| (*at, t.delivered_ms, t.created_at_ms));
        match last {
            Some((at, t)) if now.saturating_sub(at) < TURN_JUDGED_MS => Some((t.id.clone(), t.state.settled())),
            _ => self.unfinished_on(session).map(|u| (u.id.clone(), false)),
        }
    }

    /// The latest task on `session` that isn't settled, in an agenda still open.
    pub fn unfinished_on(&self, session: &str) -> Option<&Task> {
        self.agendas
            .iter()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter())
            .filter(|t| !session.is_empty() && t.session == session && !t.state.settled())
            .max_by_key(|t| (t.delivered_ms, t.created_at_ms))
    }

    /// `unfinished_on`, of what the user asked for: a request of theirs
    /// (origin `user`, or `terminal`: typed in the session); what the tower
    /// handed out on its own (origin `tower`, messages between sessions an
    /// older tower kept as tasks among it) and a message from another
    /// session (`Task::is_message`) are no work of the user's.
    pub fn unfinished_users_on(&self, session: &str) -> Option<&Task> {
        self.agendas
            .iter()
            .filter(|a| a.live() && a.users())
            .flat_map(|a| a.tasks.iter())
            .filter(|t| !session.is_empty() && t.session == session && !t.state.settled() && !t.is_message())
            .max_by_key(|t| (t.delivered_ms, t.created_at_ms))
    }

    /// The newest task on `session`, done or not, of what the user asked for
    /// (as `unfinished_users_on`) and that `is_request` takes.
    pub fn latest_users_on(&self, session: &str, is_request: impl Fn(&str) -> bool) -> Option<&Task> {
        self.agendas
            .iter()
            .filter(|a| a.users())
            .flat_map(|a| a.tasks.iter())
            .filter(|t| !session.is_empty() && t.session == session && !t.is_message() && is_request(&t.instruction))
            .max_by_key(|t| (t.delivered_ms, t.created_at_ms))
    }

    /// `unfinished_on`, of what the tower handed out: the user's own work in
    /// a session's terminal (origin `terminal`) is theirs, and what the
    /// tower sends that session is never more of it.
    fn unfinished_handed(&self, session: &str) -> Option<&Task> {
        self.handed()
            .filter(|(a, t)| a.live() && !session.is_empty() && t.session == session && !t.state.settled())
            .map(|(_, t)| t)
            .max_by_key(|t| (t.delivered_ms, t.created_at_ms))
    }

    /// Every task the tower handed out, wherever it is listed: all but what
    /// the user typed (`typed_there`).
    fn handed(&self) -> impl Iterator<Item = (&Agenda, &Task)> {
        self.agendas.iter().flat_map(|a| a.tasks.iter().map(move |t| (a, t))).filter(|(a, t)| !typed_there(&a.origin, t))
    }

    /// The tower that handed `session` its work saw to what it asked at the
    /// end of its turn (`said`), and nothing is left open for the user: its
    /// task waits for nobody, and is its tower's to check as any other.
    pub fn seen_to(&mut self, session: &str, said: &str, now: u64) -> bool {
        let Some(id) = self.unfinished_handed(session).filter(|t| t.state == TaskState::Blocked).map(|t| t.id.clone()) else { return false };
        self.apply(&id, TaskEv::Claimed { said: said.to_string() }, now).is_ok()
    }

    /// The user typed `words` into `session`'s own terminal (its prompt hook
    /// said so, and the tower typed nothing of it): their request, worked
    /// there. A new agenda of origin `terminal` with one task, already
    /// running (it went in as the user typed it); while the last one typed
    /// in that terminal is unfinished, more of the same task instead (the
    /// user carries on there). The brain is never told of it (`news`), the
    /// tower never sends it again (`failures`), and its turn's end settles it
    /// (`step`): the user was there to see it.
    pub fn typed(&mut self, t: &Typed, now: u64) -> Registered {
        let words = t.words.trim().to_string();
        let open = self
            .agendas
            .iter()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter().filter(|k| typed_there(&a.origin, k)))
            .filter(|k| k.session == t.session && !k.state.settled() && !matches!((k.created_ms, t.created_ms), (Some(a), Some(b)) if a != b))
            .max_by_key(|k| k.created_at_ms)
            .map(|k| k.id.clone());
        if let Some(id) = open {
            let agenda = self.agenda_of(&id).map(|a| a.id.clone()).unwrap_or_default();
            if let Some(k) = self.task_mut(&id) {
                if !words.is_empty() && words != k.instruction && !k.followups.contains(&words) {
                    k.followups.push(words.clone());
                }
                k.state = TaskState::Running;
                k.since_ms = now;
                k.delivered_ms = t.at_ms;
                k.progress_ms = now;
                k.said.clear();
                k.question.clear();
                k.why.clear();
                k.history.push(Step { at_ms: now, state: TaskState::Running, why: format!("told more in its terminal: {}", clip(&words, 160)) });
                if k.history.len() > KEEP_STEPS {
                    let n = k.history.len() - KEEP_STEPS;
                    k.history.drain(..n);
                }
            }
            if let Some(a) = self.agendas.iter_mut().find(|a| a.id == agenda) {
                a.settle(now);
            }
            return Registered { agenda, task: id, how: "followup" };
        }
        let spaces: Vec<String> = t.space.iter().cloned().collect();
        let agenda = self.open(&words, &title_of(&words), TERMINAL, t.at_ms, &spaces, now);
        let id = format!("{agenda}.1");
        if let Some(a) = self.agenda_mut(&agenda) {
            a.tasks.push(Task {
                id: id.clone(),
                title: title_of(&words),
                instruction: words.clone(),
                session: t.session.clone(),
                name: t.name.clone(),
                created_ms: t.created_ms,
                space: t.space.clone(),
                state: TaskState::Running,
                since_ms: now,
                created_at_ms: now,
                delivered_ms: t.at_ms,
                progress_ms: now,
                history: vec![Step { at_ms: now, state: TaskState::Running, why: format!("typed in its terminal ({})", t.session) }],
                ..Default::default()
            });
            a.settle(now);
        }
        Registered { agenda, task: id, how: "new" }
    }

    /// A task for what the send queue took on. Where it goes:
    /// 1. the same queue id again (a retry): the task it is already;
    /// 2. `tag.agenda`: that agenda (a plan's task with the same plan id there gets the id);
    /// 3. a session whose task waits (asked something; or claimed, stalled, failed with no
    ///    newer request from the user): more for that task;
    /// 4. the user's request of the last half hour, when it is work for it
    ///    (`for_request`: into a space it is about, not a relay): its agenda (opened now if it has none);
    /// 5. the session's open agenda; else the tower's open agenda already in its session's space;
    /// 6. a new agenda of the tower's own.
    pub fn register(&mut self, reg: &Reg, heard: &Heard, now: u64) -> Option<Registered> {
        if reg.tag.skip {
            return None;
        }
        if let Some(t) = self.by_queue_id(reg.queue_id) {
            let agenda = self.agenda_of(&t.id).map(|a| a.id.clone()).unwrap_or_default();
            return Some(Registered { agenda, task: t.id.clone(), how: "same" });
        }
        // Where it goes: the space it was handed out into, else its session's.
        let space: Option<String> = reg.tag.space.clone().or_else(|| reg.session_space.clone()).filter(|s| !s.trim().is_empty());
        let recent = (heard.at_ms > 0 && now.saturating_sub(heard.at_ms) < REQUEST_MS && !heard.text.trim().is_empty()).then_some(heard);
        // Not work for that request: as if none were fresh.
        let recent = recent.filter(|h| for_request(reg, h, space.as_deref()));
        let named = reg.tag.agenda.as_deref().and_then(|a| self.resolve(a).ok()).and_then(|t| match t {
            Target::Agenda(a) => Some(a),
            Target::Task(t) => self.agenda_of(&t).map(|a| a.id.clone()),
        });
        if let Some(a) = &named
            && !reg.tag.plan_id.is_empty()
            && let Some(t) = self.agenda(a).and_then(|ag| ag.tasks.iter().find(|t| t.plan_id == reg.tag.plan_id)).map(|t| t.id.clone())
        {
            self.requeue(&t, reg.queue_id, &reg.text, now);
            return Some(Registered { agenda: a.clone(), task: t, how: "followup" });
        }
        if named.is_none()
            && let Some(t) = self.unfinished_handed(&reg.session)
        {
            let newer_request = recent.is_some_and(|h| h.at_ms > t.since_ms);
            let waits = t.state == TaskState::Blocked
                || (matches!(t.state, TaskState::DoneClaimed | TaskState::Stalled | TaskState::Failed) && !newer_request);
            if waits {
                let (id, agenda) = (t.id.clone(), self.agenda_of(&t.id).map(|a| a.id.clone()).unwrap_or_default());
                self.requeue(&id, reg.queue_id, &reg.text, now);
                return Some(Registered { agenda, task: id, how: "followup" });
            }
        }
        let agenda = match named {
            Some(a) => a,
            None => match recent {
                Some(h) => {
                    let a = self.open(&h.text, "", "user", h.at_ms, &h.space.iter().cloned().collect::<Vec<_>>(), now);
                    if let Some(ag) = self.agenda_mut(&a).filter(|ag| ag.asked_in.is_none()) {
                        ag.asked_in = h.space.clone();
                    }
                    a
                }
                None => match self.unfinished_handed(&reg.session).and_then(|t| self.agenda_of(&t.id)).map(|a| a.id.clone()) {
                    Some(a) => a,
                    None => match space.as_deref().and_then(|s| self.open_in_space(s)) {
                        Some(a) => a,
                        None => self.open(&reg.text, &title_of(&reg.text), "tower", 0, &space.iter().cloned().collect::<Vec<_>>(), now),
                    },
                },
            },
        };
        let id = self.next_task_id(&agenda);
        let a = self.agenda_mut(&agenda)?;
        let after: Vec<String> =
            reg.tag.after.iter().filter_map(|p| a.tasks.iter().find(|t| &t.plan_id == p || &t.id == p).map(|t| t.id.clone())).collect();
        let title = if reg.tag.title.trim().is_empty() { title_of(&reg.text) } else { reg.tag.title.trim().to_string() };
        a.tasks.push(Task {
            id: id.clone(),
            plan_id: reg.tag.plan_id.clone(),
            title,
            instruction: reg.text.trim().to_string(),
            project: reg.tag.project.clone(),
            session: reg.session.clone(),
            name: reg.name.clone(),
            space: space.clone(),
            queue_ids: vec![reg.queue_id],
            after,
            stage: reg.tag.stage.clone(),
            from: reg.tag.from.clone(),
            state: TaskState::Queued,
            since_ms: now,
            created_at_ms: now,
            progress_ms: now,
            history: vec![Step { at_ms: now, state: TaskState::Queued, why: format!("handed out as #{}", reg.queue_id) }],
            ..Default::default()
        });
        a.settle(now);
        Some(Registered { agenda, task: id, how: "new" })
    }

    /// The next task id in `agenda`: after every number it ever gave, moved
    /// ones too (their old ids still find them: never another's).
    fn next_task_id(&self, agenda: &str) -> String {
        let prefix = format!("{agenda}.");
        let num = |id: &str| id.strip_prefix(&prefix).and_then(|n| n.parse::<u64>().ok());
        let here = self.agenda(agenda).into_iter().flat_map(|a| a.tasks.iter()).filter_map(|t| num(&t.id));
        let gone = self.moved.keys().filter_map(|k| num(k));
        format!("{agenda}.{}", here.chain(gone).max().unwrap_or(0) + 1)
    }

    /// The newest open agenda of the tower's own about `space` (one of its
    /// spaces, none of its tasks elsewhere): never a request of the user's
    /// (what isn't work for one doesn't go into one this way either), nor
    /// one typed in a terminal.
    fn open_in_space(&self, space: &str) -> Option<String> {
        self.agendas
            .iter()
            .rev()
            .filter(|a| a.live() && a.origin == "tower")
            .find(|a| {
                let mine = a.spaces.iter().any(|s| same_space(s, space)) || a.tasks.iter().any(|t| t.space.as_deref().is_some_and(|s| same_space(s, space)));
                let elsewhere = a.tasks.iter().any(|t| t.space.as_deref().is_some_and(|s| !same_space(s, space)));
                mine && !elsewhere
            })
            .map(|a| a.id.clone())
    }

    /// `tower agenda move <task> <agenda|new>`: the task goes to that agenda
    /// (a new one of its own with `new`), with the next id there; its old id
    /// still finds it. An agenda it leaves empty is closed; the one it joins
    /// opens again if it was done. (Its new id, the agenda it left.)
    pub fn move_task(&mut self, task: &str, to: &str, now: u64) -> Result<(String, String)> {
        let id = match self.resolve(task)? {
            Target::Task(t) => t,
            Target::Agenda(a) => bail!("{a} is an agenda: move takes a task (`a3.2`)"),
        };
        let from = self.agenda_of(&id).map(|a| a.id.clone()).unwrap_or_default();
        let dest = if to.trim().eq_ignore_ascii_case("new") {
            let t = self.task(&id).cloned().unwrap_or_default();
            let spaces: Vec<String> = t.space.iter().cloned().collect();
            self.open(&t.instruction, &t.title, "tower", 0, &spaces, now)
        } else {
            match self.resolve(to)? {
                Target::Agenda(a) => a,
                Target::Task(t) => self.agenda_of(&t).map(|a| a.id.clone()).unwrap_or_default(),
            }
        };
        if dest == from {
            bail!("{id} is in {from} already");
        }
        let a = self.agenda_mut(&from).expect("resolved");
        let pos = a.tasks.iter().position(|t| t.id == id).expect("resolved");
        let mut t = a.tasks.remove(pos);
        if a.tasks.is_empty() {
            a.state = AgendaState::Closed;
            a.closed_ms = Some(now);
            a.told_done = true;
            a.note = format!("its task moved to {dest}");
        } else {
            a.settle(now);
        }
        let new_id = self.next_task_id(&dest);
        let d = self.agenda_mut(&dest).expect("resolved");
        t.history.push(Step { at_ms: now, state: t.state, why: format!("moved here from {from} (it was {id})") });
        t.id = new_id.clone();
        // What it waited for in its old agenda isn't this one's.
        t.after.clear();
        d.tasks.push(t);
        if matches!(d.state, AgendaState::Done | AgendaState::Closed) && d.tasks.iter().any(|t| !t.state.settled()) {
            d.state = AgendaState::Open;
            d.closed_ms = None;
            d.told_done = false;
        }
        d.settle(now);
        self.moved.insert(id.clone(), new_id.clone());
        Ok((new_id, from))
    }

    /// A new try for a task, on queue id `queue_id` (`text`: what it was told this time).
    pub fn requeue(&mut self, task: &str, queue_id: u64, text: &str, now: u64) -> bool {
        let Some(t) = self.task_mut(task) else { return false };
        let ok = t.apply(TaskEv::Requeue { queue_id, text: text.into() }, now).is_ok();
        let a = self.agendas.iter_mut().find(|a| a.tasks.iter().any(|t| t.id == task));
        if let Some(a) = a {
            if a.state == AgendaState::Done || (ok && matches!(a.state, AgendaState::Closed | AgendaState::Abandoned)) {
                a.state = AgendaState::Open;
                a.closed_ms = None;
                a.told_done = false;
            }
            a.settle(now);
        }
        ok
    }

    /// Moves a task (by hand or by the reconciler) and settles its agenda.
    pub fn apply(&mut self, task: &str, ev: TaskEv, now: u64) -> Result<bool, Refused> {
        let a = self.agendas.iter_mut().find(|a| a.tasks.iter().any(|t| t.id == task)).ok_or(Refused::NotNow(TaskState::Queued))?;
        let t = a.tasks.iter_mut().find(|t| t.id == task).ok_or(Refused::NotNow(TaskState::Queued))?;
        let r = t.apply(ev, now);
        a.settle(now);
        r
    }

    /// `tower job done|failed <session>`: the brain's word on the task the
    /// session's last turn answered (`judged_task`). Its id.
    pub fn judged(&mut self, session: &str, ok: bool, text: &str, now: u64) -> Option<String> {
        self.judged_how(session, ok, text, now).map(|j| j.task)
    }

    /// `judged`, and what it did: which task, and whether it was settled already.
    pub fn judged_how(&mut self, session: &str, ok: bool, text: &str, now: u64) -> Option<Judged> {
        let (id, settled) = self.judged_task(session, now)?;
        let title = self.task(&id).map(|t| t.title.clone()).unwrap_or_default();
        let still_open = |l: &Ledger, id: &str| -> Vec<String> {
            l.agendas.iter().filter(|a| a.live()).flat_map(|a| a.tasks.iter()).filter(|t| t.session == session && t.id != id && !t.state.settled()).map(|t| format!("{} ({})", t.id, clip(&t.title, 60))).collect()
        };
        if settled {
            // About a task settled already (its turn's end checked it): it stays as it is, and the others run on.
            let state = self.task(&id).map(|t| t.state.word().to_string()).unwrap_or_default();
            let still_open = still_open(self, &id);
            return Some(Judged { task: id, title, already: Some(state), still_open });
        }
        let ev = if ok {
            TaskEv::Verify { how: if text.trim().is_empty() { "the brain checked it".into() } else { format!("the brain checked it: {}", clip(text, 200)) } }
        } else {
            TaskEv::Fail { why: if text.trim().is_empty() { "the brain says it didn't work out".into() } else { clip(text, 300) } }
        };
        self.apply(&id, ev, now).ok()?;
        Some(Judged { still_open: still_open(self, &id), task: id, title, already: None })
    }

    /// Abandons a task, or every unsettled task of an agenda (and the agenda). Returns the
    /// tasks it dropped and the queue ids still waiting that should be cancelled.
    pub fn abandon(&mut self, target: &str, why: &str, now: u64) -> Result<(Vec<String>, Vec<u64>)> {
        let why = if why.trim().is_empty() { "abandoned by hand".to_string() } else { why.trim().to_string() };
        let (agenda, only) = match self.resolve(target)? {
            Target::Agenda(a) => (a, None),
            Target::Task(t) => (self.agenda_of(&t).map(|a| a.id.clone()).unwrap_or_default(), Some(t)),
        };
        let a = self.agenda_mut(&agenda).expect("resolved");
        let mut dropped = vec![];
        let mut cancel = vec![];
        for t in a.tasks.iter_mut().filter(|t| only.as_ref().is_none_or(|o| &t.id == o)) {
            if t.state == TaskState::Queued && t.delivered_ms == 0 {
                cancel.extend(t.queue_id());
            }
            if t.apply(TaskEv::Abandon { why: why.clone() }, now).is_ok() {
                dropped.push(t.id.clone());
            }
        }
        if only.is_none() {
            a.state = AgendaState::Abandoned;
            a.closed_ms = Some(now);
            a.note = why;
        } else {
            a.settle(now);
        }
        Ok((dropped, cancel))
    }

    /// Closes an agenda. With tasks unfinished it refuses (listing them) unless `force`:
    /// then they are abandoned, said so, and their waiting queue ids returned for cancelling.
    pub fn close(&mut self, target: &str, force: bool, note: &str, now: u64) -> Result<(Vec<String>, Vec<u64>)> {
        let agenda = match self.resolve(target)? {
            Target::Agenda(a) => a,
            Target::Task(t) => bail!("{t} is a task: `tower agenda verify {t}` or `abandon {t}`; close takes an agenda"),
        };
        let a = self.agenda_mut(&agenda).expect("resolved");
        let open: Vec<String> = a.unfinished().iter().map(|t| format!("{} {} ({})", t.id, t.title, t.state)).collect();
        if !open.is_empty() && !force {
            bail!("{agenda} has unfinished tasks: {}. Verify or abandon them, or close it with --force (they are abandoned)", open.join("; "));
        }
        let mut dropped = vec![];
        let mut cancel = vec![];
        for t in a.tasks.iter_mut().filter(|t| !t.state.settled()) {
            if t.state == TaskState::Queued && t.delivered_ms == 0 {
                cancel.extend(t.queue_id());
            }
            if t.apply(TaskEv::Abandon { why: "closed with its agenda, unfinished".into() }, now).is_ok() {
                dropped.push(t.id.clone());
            }
        }
        a.state = AgendaState::Closed;
        a.closed_ms = Some(now);
        a.told_done = true;
        if !note.trim().is_empty() {
            a.note = note.trim().into();
        }
        Ok((dropped, cancel))
    }

    /// The open tasks the reconciler needs facts for (`now`: to see whose screen is due a look).
    pub fn probes(&self, now: u64) -> Vec<Probe> {
        self.agendas
            .iter()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter())
            .filter(|t| t.state.open())
            .map(|t| Probe {
                task: t.id.clone(),
                queue_id: t.queue_id(),
                session: t.session.clone(),
                state: t.state,
                look: t.state == TaskState::Running
                    && now.saturating_sub(t.progress_ms) >= 5 * 60_000
                    && now.saturating_sub(t.screen_ms) >= 2 * 60_000,
            })
            .collect()
    }

    /// One round: each probed task's facts move it; returns what else to do.
    pub fn step(&mut self, facts: &BTreeMap<String, Facts>, now: u64) -> Vec<Action> {
        let mut actions = vec![];
        for a in self.agendas.iter_mut().filter(|a| a.live()) {
            for t in a.tasks.iter_mut().filter(|t| t.state.open()) {
                let Some(f) = facts.get(&t.id) else { continue };
                let typed = typed_there(&a.origin, t);
                let reads = f.reads && !typed;
                notice_progress(t, f, now);
                // Turned off before its message was read: by its words after all.
                if !reads && t.reading.as_ref().is_some_and(|r| r.says.is_none()) {
                    t.reading = None;
                    if t.state == TaskState::DoneClaimed && let Verdict::Done(how) = judge(&t.asked(), &t.said) {
                        let _ = t.apply(TaskEv::Verify { how }, now);
                        continue;
                    }
                }
                // (Not looked at: a job it started still runs, or it moves to another account.)
                if let Some(r) = &mut t.reading && matches!(f.live, None | Some(Live::Here { status: SessionStatus::Working, .. })) {
                    r.at_work(now);
                }
                for act in assess(t, f, reads, now) {
                    match act {
                        Assessed::Ev(ev) => {
                            let claim = matches!(&ev, TaskEv::Claimed { said } if !no_words(said));
                            if t.apply(ev, now).is_ok() && claim && reads {
                                t.reading.get_or_insert_default();
                            }
                        }
                        // What the user typed there is theirs: the tower never types it again.
                        Assessed::Reprompt if typed => {}
                        Assessed::Reprompt => actions.push(Action::Reprompt {
                            task: t.id.clone(),
                            session: t.session.clone(),
                            text: t.followups.last().cloned().unwrap_or_else(|| t.instruction.clone()),
                        }),
                    }
                }
                // Its turn ended, with the user there to see it: done.
                if typed && t.state == TaskState::DoneClaimed {
                    let _ = t.apply(TaskEv::Verify { how: "its turn ended; the user worked it in its terminal".into() }, now);
                }
            }
            a.settle(now);
        }
        actions
    }

    /// Whether a message waits to be read.
    pub fn has_to_read(&self, now: u64) -> bool {
        self.agendas.iter().filter(|a| a.live()).flat_map(|a| a.tasks.iter()).any(|t| t.to_be_read(now))
    }

    /// The next message to be read, marked as asked: a handed-out task whose
    /// session ended its turn, and nobody knows yet whether that finishes it.
    pub fn next_to_read(&mut self, now: u64) -> Option<ToRead> {
        let t = self
            .agendas
            .iter_mut()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter_mut())
            .find(|t| t.to_be_read(now))?;
        t.reading.get_or_insert_default().asked_ms = now;
        Some(ToRead { task: t.id.clone(), asked: t.asked().into_iter().map(String::from).collect(), said: t.said.clone(), delivered_ms: t.delivered_ms })
    }

    /// What was read in `r`'s message (Err: no answer). Finished: verified.
    /// Anything else leaves its task done-claimed. An answer about a message
    /// that isn't its last any more, or about a task somebody settled or sent
    /// again meanwhile, says nothing. The task's state then.
    pub fn was_read(&mut self, r: &ToRead, got: Result<(Says, String)>, now: u64) -> Option<TaskState> {
        let t = self.task_mut(&r.task)?;
        if t.said != r.said || t.delivered_ms != r.delivered_ms || !t.state.open() {
            return None;
        }
        let reading = t.reading.as_mut()?;
        reading.heard(got, now);
        if reading.says == Some(Says::Finished) {
            let how = format!("read in its last message: {}", reading.why);
            let _ = t.apply(TaskEv::Verify { how }, now);
        }
        let (id, state) = (t.id.clone(), t.state);
        if let Some(a) = self.agendas.iter_mut().find(|a| a.tasks.iter().any(|t| t.id == id)) {
            a.settle(now);
        }
        Some(state)
    }

    /// What the brain should hear now: tasks that went wrong (once each, after a grace),
    /// agendas all done (two tasks or more: one finished session is its watch's news),
    /// and reminders of what is still unfinished. Marks them told.
    pub fn news(&mut self, now: u64) -> Vec<Note> {
        self.news_while(now, &|_| false)
    }

    /// The spaces whose tower is to hear a last word (None: the main one):
    /// for these `news_while` asks whether the user talks with it.
    pub fn last_words(&self, now: u64) -> BTreeSet<Option<String>> {
        self.agendas.iter().filter(|a| a.owes_last_word(now)).map(Agenda::told_in).collect()
    }

    /// `news`; `talking`: whether the user talks with the tower of this space
    /// now (None: the main one). The last word on what they typed in a
    /// session's window waits for the end of that.
    pub fn news_while(&mut self, now: u64, talking: &dyn Fn(Option<&str>) -> bool) -> Vec<Note> {
        let mut out = vec![];
        // The windows the user is at: they typed there a moment ago, or a turn of theirs just ended.
        let at_window: BTreeSet<String> = self
            .agendas
            .iter()
            .flat_map(|a| a.tasks.iter().filter(|t| typed_there(&a.origin, t)))
            .filter(|t| now.saturating_sub(t.since_ms.max(t.delivered_ms)) < LAST_WORD_MS)
            .map(|t| t.session.clone())
            .collect();
        for a in self.agendas.iter_mut() {
            // What the user typed in a terminal and saw end there: the brain hears nothing of it.
            // What was handed out for it they didn't see: once all of it is settled, it hears so,
            // and again of what is handed out after that.
            if a.owes_last_word(now) {
                let there = a.tasks.iter().any(|t| typed_there(&a.origin, t) && at_window.contains(&t.session));
                if !there && now.saturating_sub(a.quiet_since()) >= LAST_WORD_MS && !talking(a.told_in().as_deref()) {
                    out.push(a.last_word());
                    a.last_word_ms = now;
                    a.told_done = a.state == AgendaState::Done;
                }
                continue;
            }
            if a.origin == TERMINAL && a.state == AgendaState::Done {
                a.told_done = true;
            }
            if a.state == AgendaState::Done && !a.told_done {
                a.told_done = true;
                if a.tasks.len() >= 2 {
                    out.push(Note {
                        space: a.told_in(),
                        msg: format!(
                            "[agenda] {} is done: every task is settled ({}): {}. The user asked: \"{}\". Tell them in one line that it's all done.",
                            a.id,
                            a.tally(),
                            named(&a.tasks.iter().collect::<Vec<_>>()),
                            clip(&a.words, 200)
                        ),
                        speech: format!("Everything for {} is done.", clip(&a.title_or_words(), 60)),
                        ..Default::default()
                    });
                }
                continue;
            }
            if !a.live() {
                continue;
            }
            // Each to its own task's space: a note per space (per session, for a task with none known).
            let mut groups: Vec<NoteGroup> = vec![];
            for t in a.tasks.iter_mut().filter(|t| t.state.trouble() && !typed_there(&a.origin, t)) {
                // (One note for what was read, whatever its session says after it.)
                let key = match t.state {
                    TaskState::DoneClaimed if t.towers_own() => match t.reading.as_ref().and_then(|r| r.says) {
                        // (News after a part still to come: nothing more comes by itself.)
                        Some(Says::Failed) => "read:failed".to_string(),
                        _ => "read".to_string(),
                    },
                    TaskState::Blocked => format!("{}:{}", t.state.word(), t.question),
                    _ => format!("{}:{}", t.state.word(), t.why),
                };
                let due = match t.state {
                    TaskState::Blocked => now.saturating_sub(t.since_ms) >= GRACE_BLOCKED_MS,
                    TaskState::DoneClaimed => t.claim_due(now),
                    _ => now.saturating_sub(t.since_ms) >= GRACE_TROUBLE_MS,
                };
                if t.told == key || !due {
                    continue;
                }
                t.told = key;
                t.told_ms = now;
                NoteGroup::add(&mut groups, t, trouble_line(t));
            }
            if !groups.is_empty() {
                for g in groups {
                    let end = if g.towers_own { TOWERS_ONLY } else { "Tell the user in a line or two, unless you are handling it." };
                    out.push(Note {
                        session: g.session,
                        name: g.name,
                        space: g.space,
                        msg: format!("[agenda] {} (the user asked: \"{}\"; {}): {} {end}", a.id, clip(&a.words, 160), a.tally(), g.lines.join(" ")),
                        speech: if g.towers_own { String::new() } else { format!("Something from your request {} needs a look.", clip(&a.title_or_words(), 60)) },
                    });
                }
                a.reminded_ms = now;
                continue;
            }
            // Told already and still unfinished: a reminder now and then (to each task's own space).
            // (Not of what was read in a message: its note was the space's tower's.)
            let again = |t: &&Task| t.state.trouble() && !t.told.is_empty() && !t.towers_own();
            let stuck: Vec<&Task> = a.tasks.iter().filter(again).filter(|t| !typed_there(&a.origin, t)).collect();
            let last = a.reminded_ms.max(stuck.iter().map(|t| t.told_ms).max().unwrap_or(0));
            if !stuck.is_empty() && a.reminded < MAX_REMINDERS && now.saturating_sub(last) >= REMIND_MS {
                let mut groups: Vec<NoteGroup> = vec![];
                for t in &stuck {
                    NoteGroup::add(&mut groups, t, format!("{} \"{}\" on {} is {}", t.id, t.title, t.who(), t.state));
                }
                for g in groups {
                    out.push(Note {
                        session: g.session,
                        name: g.name,
                        space: g.space,
                        msg: format!(
                            "[agenda] still unfinished from earlier: {} (the user asked: \"{}\"): {}. `tower agenda show {}` has the details. Remind the user in one line and ask whether to retry or drop it.",
                            a.id,
                            clip(&a.words, 160),
                            g.lines.join("; "),
                            a.id
                        ),
                        speech: format!("Still unfinished: {}.", clip(&a.title_or_words(), 60)),
                    });
                }
                a.reminded += 1;
                a.reminded_ms = now;
            }
        }
        out
    }

    /// Settled agendas older than a month go, keeping the newest few hundred overall.
    pub fn prune(&mut self, now: u64) -> usize {
        let before = self.agendas.len();
        let old = |a: &Agenda| !a.live() && a.closed_ms.is_some_and(|c| now.saturating_sub(c) > KEEP_SETTLED_MS);
        self.agendas.retain(|a| !old(a));
        while self.agendas.len() > KEEP_AGENDAS {
            match self.agendas.iter().position(|a| !a.live()) {
                Some(i) => {
                    self.agendas.remove(i);
                }
                None => break,
            }
        }
        before - self.agendas.len()
    }

    /// Open agendas, oldest first.
    pub fn open_agendas(&self) -> Vec<&Agenda> {
        self.agendas.iter().filter(|a| a.live()).collect()
    }

    /// The requests about one space, for its mission: those still open and
    /// those finished since `since_ms`, each with its tasks settled out of
    /// all of them; and how many of each.
    ///
    /// What is shown is each agenda as a request of the user's
    /// (`Agenda::request`): messages between sessions are no part of one,
    /// and a request is listed in its own space only (`Request::space`).
    /// A view: the ledger as it is kept is not changed.
    pub fn requests_of(&self, space: &str, since_ms: u64) -> Requests {
        let here = |r: &Request| r.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space.trim()));
        let mine: Vec<Request> = self.agendas.iter().filter_map(Agenda::request).filter(here).collect();
        let mut out = Requests::default();
        for r in mine.iter().filter(|r| r.state == AgendaState::Open) {
            out.open += 1;
            out.rows.push(r.row());
        }
        let mut done: Vec<&Request> = mine.iter().filter(|r| r.state != AgendaState::Open && r.closed_ms.is_some_and(|c| c >= since_ms)).collect();
        done.sort_by_key(|r| std::cmp::Reverse(r.closed_ms));
        for r in done {
            out.finished += 1;
            out.rows.push(r.row());
        }
        out
    }

    /// The tasks of any request (the user's, the tower's, a plan's, a
    /// message) still in flight in `space`: queued, running, blocked,
    /// claimed but not checked, or stalled, for one of its `sessions` or
    /// handed out in it. A space with one isn't finished.
    pub fn in_flight(&self, space: &str, sessions: &[&str]) -> usize {
        self.in_flight_tasks(space, sessions).len()
    }

    /// `in_flight`, the tasks themselves.
    pub fn in_flight_tasks(&self, space: &str, sessions: &[&str]) -> Vec<&Task> {
        self.agendas
            .iter()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter())
            .filter(|t| matches!(t.state, TaskState::Queued | TaskState::Running | TaskState::Blocked | TaskState::DoneClaimed | TaskState::Stalled))
            .filter(|t| t.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space.trim())) || (!t.session.is_empty() && sessions.contains(&t.session.as_str())))
            .collect()
    }

    /// The open requests that are about `space` and no other: closed with it.
    pub fn only_in(&self, space: &str) -> Vec<String> {
        self.agendas
            .iter()
            .filter(|a| a.live())
            .filter(|a| {
                let mut spaces = a.spaces.iter().chain(a.tasks.iter().filter_map(|t| t.space.as_ref())).peekable();
                spaces.peek().is_some() && spaces.all(|s| s.eq_ignore_ascii_case(space.trim()))
            })
            .map(|a| a.id.clone())
            .collect()
    }

    /// One short line for the brain with each request: what is still open.
    pub fn radar_note(&self) -> Option<String> {
        let open = self.open_agendas();
        if open.is_empty() {
            return None;
        }
        let mut parts = vec![];
        for a in open.iter().rev().take(3) {
            let trouble: Vec<String> = a.tasks.iter().filter(|t| t.state.trouble()).map(|t| format!("{} {}", t.id, t.state)).collect();
            let running = a.tasks.iter().filter(|t| matches!(t.state, TaskState::Queued | TaskState::Running)).count();
            let mut s = format!("{} \"{}\" {}", a.id, clip(&a.title_or_words(), 50), a.tally());
            if running > 0 {
                s += &format!(", {running} in progress");
            }
            if !trouble.is_empty() {
                s += &format!(" ({})", trouble.join(", "));
            }
            parts.push(s);
        }
        let more = if open.len() > 3 { format!("; +{} more", open.len() - 3) } else { String::new() };
        Some(format!("[agendas] unfinished: {}{more}. `tower agenda` has them.", parts.join("; ")))
    }
}

impl Agenda {
    fn title_or_words(&self) -> String {
        if self.title.is_empty() { self.words.clone() } else { self.title.clone() }
    }

    /// This agenda as a request of the user's, for its space's mission; None
    /// when none of it is one. Its tasks that are messages between sessions
    /// (`Task::is_message`) are left out, and an agenda of nothing else is no
    /// request; nor is what an older tower took for the user's typing that
    /// was a message from another session or the session's own notice of
    /// background work (`<task-notification>`). Done once the tasks that are
    /// its own are; it belongs to one space (`home`).
    pub fn request(&self) -> Option<Request> {
        if self.words.trim_start().starts_with("<task-notification>") {
            return None;
        }
        let own: Vec<&Task> = self.tasks.iter().filter(|t| !t.is_message()).collect();
        if own.is_empty() && !self.tasks.is_empty() {
            return None;
        }
        let (state, closed_ms) = match self.state {
            AgendaState::Open if !own.is_empty() && own.iter().all(|t| t.state.settled()) => {
                (AgendaState::Done, own.iter().map(|t| t.since_ms).max())
            }
            s => (s, self.closed_ms),
        };
        // Its title is the user's words; one the tower made of a message gives way to its own first task's.
        let title = match own.first() {
            Some(t) if crate::peers::sender_in(&self.title_or_words()).is_some() => t.title.clone(),
            _ => self.title_or_words(),
        };
        let space = self.home(&own);
        Some(Request { id: self.id.clone(), title, state, closed_ms, done: own.iter().filter(|t| t.state.settled()).count(), total: own.len(), space })
    }

    /// The one space a request belongs to: the one the user asked it in (the
    /// space it was opened with), else that of its first task of its own.
    /// `spaces` holds the ones it was opened with first, then those its
    /// tasks took it to: one only a message between sessions took it to is
    /// not its own.
    fn home(&self, own: &[&Task]) -> Option<String> {
        let of = |list: &mut dyn Iterator<Item = &Task>| list.filter_map(|t| t.space.clone()).collect::<Vec<String>>();
        let mine = of(&mut own.iter().copied());
        let theirs = of(&mut self.tasks.iter().filter(|t| t.is_message()));
        let has = |list: &[String], s: &str| list.iter().any(|x| x.eq_ignore_ascii_case(s));
        self.spaces
            .iter()
            .find(|s| has(&mine, s) || !has(&theirs, s))
            .cloned()
            .or_else(|| mine.first().cloned())
            .or_else(|| self.spaces.first().cloned())
    }
}

/// An agenda as a request of the user's (`Agenda::request`).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: String,
    pub title: String,
    /// Open, or done once its own tasks are (the agenda's own word when it was closed or dropped).
    pub state: AgendaState,
    pub closed_ms: Option<u64>,
    /// Its own tasks settled, of all its own.
    pub done: usize,
    pub total: usize,
    /// The space it belongs to.
    pub space: Option<String>,
}

impl Request {
    /// `{id, title, state, done, total}`, as a mission lists it.
    fn row(&self) -> serde_json::Value {
        serde_json::json!({ "id": self.id, "title": clip(&self.title, 80), "state": self.state.word(), "done": self.done, "total": self.total })
    }
}

impl Ledger {
    /// The reconciler sent a task's instruction again, as `queue_id`.
    pub fn reprompted(&mut self, task: &str, queue_id: u64, now: u64) {
        self.requeue(task, queue_id, "", now);
        if let Some(t) = self.task_mut(task) {
            t.reprompts += 1;
        }
    }

    /// The history's jobs (`session`, id, started) that belong to tasks that went in
    /// lately and have none yet. True when one was added.
    pub fn attach_jobs(&mut self, jobs: &[(String, String, u64)]) -> bool {
        let mut changed = false;
        for t in self.agendas.iter_mut().filter(|a| a.live()).flat_map(|a| a.tasks.iter_mut()) {
            if t.session.is_empty() || t.delivered_ms == 0 {
                continue;
            }
            for (s, id, started) in jobs {
                if *s == t.session && *started + 10_000 >= t.delivered_ms && !t.jobs.contains(id) {
                    t.jobs.push(id.clone());
                    changed = true;
                }
            }
        }
        changed
    }

    /// Tasks that went in in the last `within` ms and have no job yet: the history is worth a look.
    pub fn wants_jobs(&self, now: u64, within: u64) -> bool {
        self.agendas
            .iter()
            .filter(|a| a.live())
            .flat_map(|a| a.tasks.iter())
            .any(|t| t.jobs.is_empty() && t.delivered_ms > 0 && now.saturating_sub(t.delivered_ms) < within)
    }
}

/// A `tower agenda` command, done to a ledger (the daemon's, or the file's when no daemon runs).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cmd {
    pub action: String,
    pub target: String,
    pub text: String,
    pub session: String,
    pub title: String,
    pub spaces: Vec<String>,
    pub force: bool,
    pub all: bool,
    pub ok: bool,
    /// open: its words are a launch's ticket (a finding's write-up, a goal the
    /// tower wrote), not the user's: no request of theirs, whatever they just said.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ticket: bool,
    /// requeue: the card the user asked for it on (`sendq::Item::card`), and when that asked last.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub card: String,
    pub asked_ms: u64,
}

/// What a command did: its answer, the queue ids to cancel, whether the ledger changed.
pub struct Acted {
    pub value: serde_json::Value,
    pub cancel: Vec<u64>,
    pub changed: bool,
}

/// Every command but `requeue` (which needs the send queue).
pub fn act(l: &mut Ledger, c: &Cmd, heard: &Heard, now: u64) -> Result<Acted> {
    use serde_json::json;
    let read = |value| Ok(Acted { value, cancel: vec![], changed: false });
    match c.action.as_str() {
        "list" | "" => {
            let list: Vec<&Agenda> = l.agendas.iter().filter(|a| c.all || a.live()).collect();
            read(json!({ "agendas": list }))
        }
        "tasks" => {
            let rows: Vec<serde_json::Value> = l
                .open_agendas()
                .iter()
                .flat_map(|a| a.unfinished().into_iter().map(move |t| json!({ "agenda": a.id, "words": a.words, "task": t })))
                .collect();
            read(json!({ "tasks": rows }))
        }
        "show" => {
            let (agenda, task) = match l.resolve(&c.target)? {
                Target::Agenda(a) => (a, None),
                Target::Task(t) => (l.agenda_of(&t).map(|a| a.id.clone()).unwrap_or_default(), Some(t)),
            };
            read(json!({ "agenda": l.agenda(&agenda), "task": task }))
        }
        "open" | "new" => {
            let recent = heard.at_ms > 0 && now.saturating_sub(heard.at_ms) < REQUEST_MS && !heard.text.trim().is_empty();
            // A launch's ticket is the tower's words: it never takes the fresh request's
            // place (what joins that request would join it, and its words would count
            // as the user's for other spaces' goals: f37's write-up and dashboard-date-format),
            // unless its words are the request itself.
            let theirs = recent && (!c.ticket || c.text.trim() == heard.text.trim());
            let (words, request_ms, origin) = match (c.text.trim(), theirs) {
                ("", true) => (heard.text.clone(), heard.at_ms, "user"),
                ("", false) => (c.title.clone(), 0, "tower"),
                (w, true) => (w.to_string(), heard.at_ms, "user"),
                (w, false) => (w.to_string(), 0, "user"),
            };
            if words.trim().is_empty() {
                bail!("an agenda needs the user's words (or a title)");
            }
            let id = l.open(&words, &c.title, origin, request_ms, &c.spaces, now);
            Ok(Acted { value: json!({ "id": id, "words": l.agenda(&id).map(|a| a.words.clone()) }), cancel: vec![], changed: true })
        }
        "close" => {
            let (abandoned, cancel) = l.close(&c.target, c.force, &c.text, now)?;
            let id = l.resolve(&c.target).map(|t| match t {
                Target::Agenda(a) | Target::Task(a) => a,
            })?;
            Ok(Acted { value: json!({ "closed": id, "abandoned": abandoned, "cancelled": cancel }), cancel, changed: true })
        }
        // `tower agenda move <task> <agenda|new>`.
        "move" => {
            let to = c.text.trim();
            if to.is_empty() {
                bail!("tower agenda move <task> <agenda|new>");
            }
            let (task, from) = l.move_task(&c.target, to, now)?;
            let agenda = l.agenda_of(&task).map(|a| a.id.clone()).unwrap_or_default();
            Ok(Acted { value: json!({ "task": task, "was": c.target.trim(), "from": from, "agenda": agenda }), cancel: vec![], changed: true })
        }
        "abandon" => {
            let (abandoned, cancel) = l.abandon(&c.target, &c.text, now)?;
            Ok(Acted { value: json!({ "abandoned": abandoned, "cancelled": cancel }), cancel, changed: true })
        }
        "forget" => {
            let id = match l.resolve(&c.target)? {
                Target::Agenda(a) => a,
                Target::Task(_) => bail!("tower agenda forget takes an agenda (`a3`), not a task"),
            };
            let open: Vec<String> = l.agenda(&id).map(|a| a.unfinished().iter().map(|t| t.id.clone()).collect()).unwrap_or_default();
            if !open.is_empty() {
                bail!("{id} still has unfinished tasks ({}): close it first (`tower agenda close {id} --force`)", open.join(", "));
            }
            l.agendas.retain(|a| a.id != id);
            Ok(Acted { value: json!({ "forgotten": id }), cancel: vec![], changed: true })
        }
        "verify" | "fail" => {
            let tasks: Vec<String> = match l.resolve(&c.target)? {
                Target::Task(t) => vec![t],
                Target::Agenda(a) => l.agenda(&a).map(|a| a.unfinished().iter().map(|t| t.id.clone()).collect()).unwrap_or_default(),
            };
            let words = c.text.trim();
            let mut moved = vec![];
            for t in &tasks {
                let ev = if c.action == "verify" {
                    TaskEv::Verify { how: if words.is_empty() { "checked by hand".into() } else { format!("checked by hand: {}", clip(words, 300)) } }
                } else {
                    TaskEv::Fail { why: if words.is_empty() { "failed, by hand".into() } else { clip(words, 300) } }
                };
                match l.apply(t, ev, now) {
                    Ok(_) => moved.push(t.clone()),
                    Err(e) if tasks.len() == 1 => bail!("{t}: {e}"),
                    Err(_) => {}
                }
            }
            Ok(Acted { value: json!({ "action": c.action, "moved": moved }), cancel: vec![], changed: !moved.is_empty() })
        }
        "judge" => {
            // "It failed", about a task the tower just sent once more: that is the try before.
            let retried = (!c.ok).then(|| l.retrying(&c.session, now)).flatten();
            if retried.is_some() {
                return Ok(Acted { value: json!({ "task": null, "retried": retried, "agenda_done": null }), cancel: vec![], changed: false });
            }
            let j = l.judged_how(&c.session, c.ok, &c.text, now);
            // The user's request this session worked on, when it is finished
            // now (by this, or checked by the tower itself a moment ago) and
            // its receipt is still to come.
            let done = l.receipt_due(&c.session, now, RECEIPT_DUE_MS).map(|a| a.id.clone());
            let changed = j.as_ref().is_some_and(|j| j.already.is_none());
            let value = match &j {
                Some(j) => json!({ "task": j.task, "title": j.title, "already": j.already, "still_open": j.still_open, "agenda_done": done }),
                None => json!({ "task": null, "agenda_done": done }),
            };
            Ok(Acted { value, cancel: vec![], changed })
        }
        // `tower receipt --agenda <id>`: marks the request as receipted.
        "receipt" => {
            let (id, spaces, asked) = l.receipt(&c.target, now)?;
            Ok(Acted { value: json!({ "agenda": id, "spaces": spaces, "asked": asked }), cancel: vec![], changed: true })
        }
        other => bail!("tower agenda {other}: use list, tasks, show, new, close, abandon, verify, fail, requeue or move"),
    }
}

/// What `tower job done|failed` did (`Ledger::judged_how`).
#[derive(Debug, Clone, PartialEq)]
pub struct Judged {
    /// The task the verdict was about: the one the session's last turn answered.
    pub task: String,
    pub title: String,
    /// Settled already at its own turn's end (its state): nothing changed.
    pub already: Option<String>,
    /// The session's other unsettled tasks ("a1244.2 (eyz-mediaroom-serverless)"): left as they are.
    pub still_open: Vec<String>,
}

/// A space's requests (`Ledger::requests_of`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Requests {
    /// `{id, title, state, done, total}`: the open ones, oldest first, then those finished lately, newest first.
    pub rows: Vec<serde_json::Value>,
    /// Still open.
    pub open: usize,
    /// Done, closed or dropped since then.
    pub finished: usize,
}

/// What `resolve` found.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Agenda(String),
    Task(String),
}

/// Signs of life: a hook event, a new turn, its screen changing.
fn notice_progress(t: &mut Task, f: &Facts, now: u64) {
    if let Some(h) = &f.hook
        && h.event_ms > t.progress_ms
        && h.event_ms >= t.delivered_ms
    {
        t.progress_ms = h.event_ms;
    }
    if let Some(Live::Here { turn: Some(n), .. }) = &f.live {
        if t.turn.is_some_and(|was| was != *n) {
            t.progress_ms = now;
        }
        t.turn = Some(*n);
    }
    if let Some(h) = f.screen {
        if t.screen != 0 && t.screen != h {
            t.progress_ms = now;
        }
        t.screen = h;
        t.screen_ms = now;
    }
}

enum Assessed {
    Ev(TaskEv),
    Reprompt,
}

/// What the facts say happened to an open task (see the module's table).
/// `reads`: what its last message says is read (`Reading`), not judged by its words.
fn assess(t: &Task, f: &Facts, reads: bool, now: u64) -> Vec<Assessed> {
    let stall = |why: String| -> Vec<Assessed> {
        if t.state == TaskState::Stalled && t.why == why { vec![] } else { vec![Assessed::Ev(TaskEv::Stall { why })] }
    };
    let mut out = vec![];
    // Where its current try is, as the send queue says.
    let (session, since, next_ms, taken_q, finished_q, turn_known) = match &f.queue {
        QueueFact::Cancelled => return vec![Assessed::Ev(TaskEv::Abandon { why: "its queued instruction was cancelled".into() })],
        QueueFact::Covered { said } => {
            return vec![Assessed::Ev(TaskEv::Abandon { why: format!("not sent: the user had told the session themselves (\"{}\")", clip(said, 120)) })];
        }
        QueueFact::Expired { why } => return stall(format!("its instruction sat parked a week ({why}) and was put away; it never went in")),
        QueueFact::Waiting { parked: Some(why), session, .. } => return stall(parked_why(why, session)),
        QueueFact::Waiting { .. } | QueueFact::Claimed => {
            if t.state == TaskState::Stalled {
                // Retargeted, or its session is back: waiting again.
                return vec![Assessed::Ev(TaskEv::Requeue { queue_id: t.queue_id().unwrap_or(0), text: String::new() })];
            }
            if let Some(Live::Here { status: SessionStatus::Error, .. }) = &f.live {
                return stall("its session is in error; the instruction waits for it to be idle".into());
            }
            return vec![];
        }
        QueueFact::Delivered { session, at_ms, turn_before, taken, finished, next_ms } => {
            if t.session != *session || t.delivered_ms != *at_ms {
                let (name, created_ms, space) = match &f.live {
                    Some(Live::Here { name, created_ms, space, .. }) => (name.clone(), *created_ms, space.clone()),
                    _ => (t.name.clone(), t.created_ms, t.space.clone()),
                };
                let fresh = t.fresh || *turn_before == Some(0);
                out.push(Assessed::Ev(TaskEv::Delivered { session: session.clone(), name, created_ms, space, at_ms: *at_ms, fresh }));
            }
            (session.clone(), *at_ms, *next_ms, *taken, *finished, turn_before.is_some())
        }
        QueueFact::Unknown => {
            if t.delivered_ms == 0 {
                if now.saturating_sub(t.created_at_ms) >= UNKNOWN_MS && t.state == TaskState::Queued {
                    return stall("the send queue has no trace of its instruction: unaccounted for".into());
                }
                return vec![];
            }
            (t.session.clone(), t.delivered_ms, None, false, false, false)
        }
    };
    let fresh = t.fresh || matches!(&f.queue, QueueFact::Delivered { turn_before: Some(0), .. });
    // A new session's first turn may end before its start was written down.
    let from = if fresh { since.saturating_sub(60_000) } else { since };
    // One that isn't finished may be so in a later message, whatever its session was given since.
    let goes_on = reads && t.goes_on();
    let until = next_ms.filter(|_| !goes_on).unwrap_or(u64::MAX);
    let hook = f.hook.as_ref();
    // What a turn ends with is about that turn: one under way before this went in says nothing
    // about it. When its own turn's start isn't known, because that hook was missed, its words
    // count: no start is known at all, or Herdr counted a turn after this went in, and it is over.
    // (`finished` alone is less: no count is known, or it was typed into the turn under way.)
    let counted = taken_q && finished_q;
    let own = hook.filter(|h| fresh || counted || h.prompt_ms == 0 || h.prompt_ms + TURN_SLACK_MS >= since);
    let claim = own.filter(|h| !h.said.trim().is_empty() && h.said_ms >= from && h.said_ms < until).map(|h| h.said.clone());
    let failed_turn = own.filter(|h| h.event == "stop-failed" && h.event_ms >= from && h.event_ms < until);
    let taken = taken_q || (finished_q && turn_known) || own.is_some_and(|h| h.prompt_ms >= from || h.said_ms >= from);
    let replaced = matches!(&f.live, Some(Live::Here { created_ms: Some(c), .. }) if t.created_ms.is_some_and(|was| was != *c));
    // Its turn ended with a message: what that says decides.
    let judged = |out: &mut Vec<Assessed>, said: String| {
        if t.said == said && matches!(t.state, TaskState::DoneClaimed | TaskState::Blocked) {
            return;
        }
        // Another instruction's turn: what it asks, or couldn't do, is that one's. It may still finish this one.
        if goes_on && next_ms.is_some_and(|n| hook.is_some_and(|h| h.said_ms >= n)) {
            out.push(Assessed::Ev(TaskEv::Claimed { said }));
            return;
        }
        if failed_turn.is_some() {
            out.push(Assessed::Ev(TaskEv::Fail { why: format!("its turn failed: {}", clip(&said, 300)) }));
            return;
        }
        match judge(&t.asked(), &said) {
            Verdict::Asks(q) => out.push(Assessed::Ev(TaskEv::Blocked { question: q })),
            Verdict::Failed(why) => out.push(Assessed::Ev(TaskEv::Fail { why: format!("it says it couldn't: {why}") })),
            Verdict::Done(how) if !reads => {
                out.push(Assessed::Ev(TaskEv::Claimed { said }));
                out.push(Assessed::Ev(TaskEv::Verify { how }));
            }
            Verdict::Done(_) | Verdict::Unclear(_) => out.push(Assessed::Ev(TaskEv::Claimed { said })),
        }
    };
    // Another instruction went in to its session after it: its turn was over by then.
    if next_ms.is_some() && claim.is_none() && t.state.open() && t.state != TaskState::DoneClaimed {
        out.push(Assessed::Ev(TaskEv::Claimed { said: NOT_KEPT.into() }));
        return out;
    }
    match &f.live {
        Some(Live::Here { .. }) if replaced => match claim {
            Some(said) => judged(&mut out, said),
            None => out.extend(stall(format!("its session vanished: {session} is another terminal now"))),
        },
        Some(Live::Here { status, .. }) => match status {
            // (Another instruction's turn asks: not this one's.)
            SessionStatus::Blocked if goes_on && next_ms.is_some() => {}
            SessionStatus::Blocked => {
                let q = f.question.clone().or_else(|| hook.map(|h| h.notice.clone()).filter(|n| !n.is_empty())).unwrap_or_default();
                if t.state != TaskState::Blocked || (!q.is_empty() && q != t.question) {
                    out.push(Assessed::Ev(TaskEv::Blocked { question: q }));
                }
            }
            SessionStatus::Working => {
                if let Some(said) = claim.filter(|_| hook.is_some_and(|h| h.state.ready() && h.said_ms >= h.prompt_ms)) {
                    // The hook says the turn is over before Herdr does.
                    judged(&mut out, said);
                } else if matches!(t.state, TaskState::Queued | TaskState::Blocked | TaskState::Stalled)
                    && !(t.state == TaskState::Stalled && t.why.starts_with(NO_PROGRESS) && now.saturating_sub(t.progress_ms) >= STALL_MS)
                {
                    out.push(Assessed::Ev(TaskEv::Working));
                } else if t.state == TaskState::Running && now.saturating_sub(t.progress_ms.max(since)) >= STALL_MS {
                    out.extend(stall(format!("{NO_PROGRESS} for {} min while it says it's working", STALL_MS / 60_000)));
                }
            }
            SessionStatus::Idle | SessionStatus::Done => match claim {
                Some(said) => judged(&mut out, said),
                None if !taken && (turn_known || hook.is_some()) && now.saturating_sub(since) >= REPROMPT_MS => {
                    if t.reprompts == 0 {
                        out.push(Assessed::Reprompt);
                    } else {
                        out.extend(stall("it never took the instruction, even when sent again".into()));
                    }
                }
                None if (taken || finished_q) && now.saturating_sub(t.progress_ms.max(since)) >= NO_WORD_MS && t.state != TaskState::DoneClaimed => {
                    out.push(Assessed::Ev(TaskEv::Claimed { said: NO_MESSAGE.into() }));
                }
                None => {}
            },
            SessionStatus::Error => match claim {
                Some(said) => judged(&mut out, said),
                None => out.extend(stall("its session hit an error".into())),
            },
            _ => {}
        },
        Some(Live::Exited) | Some(Live::Gone) => match claim {
            // Its last words are read first; what they leave open, nobody there will finish.
            Some(said) if reads && t.said != said => judged(&mut out, said),
            Some(_) if reads && t.reading.is_some() => out.extend(t.left_open().into_iter().flat_map(stall)),
            // Its last words settle it if they can; a claim nobody could check, from a session
            // that is gone now, will never be checked: stalled.
            Some(said) => match judge(&t.asked(), &said) {
                Verdict::Unclear(why) if failed_turn.is_none() => {
                    out.extend(stall(format!("its session ended, and its last words didn't show it was done ({why})")))
                }
                _ => judged(&mut out, said),
            },
            None => out.extend(stall(if f.live == Some(Live::Exited) {
                "its session exited before it finished".into()
            } else {
                "its session vanished before it finished".into()
            })),
        },
        Some(Live::Unreachable) | None => {
            if let Some(said) = claim {
                judged(&mut out, said);
            }
        }
    }
    out
}

/// How a note ends that is only for the tower that gets it, never for the user.
pub const TOWERS_ONLY: &str = "This is yours to settle: don't raise it or ask the user about it.";

/// What stands for a last message the tower doesn't have.
const NOT_KEPT: &str = "(its turn ended before the next instruction went in; its last words weren't kept)";
const NO_MESSAGE: &str = "(it finished its turn without a final message the tower could read)";

fn no_words(said: &str) -> bool {
    said.trim().is_empty() || said == NOT_KEPT || said == NO_MESSAGE
}

fn parked_why(why: &str, session: &str) -> String {
    match why {
        "gone" => format!("its session {session} ended before the instruction went in (it's parked in the queue)"),
        "replaced" => format!("{session} is another terminal now; the instruction is parked in the queue"),
        "after-cancelled" => "what it waited for was cancelled; it's parked in the queue".into(),
        "start-failed" => "its session couldn't be started; it's parked in the queue".into(),
        "not-taken" => format!("it was typed into {session} and never reached it; it's parked in the queue"),
        other => format!("parked in the queue ({other})"),
    }
}

/// One sentence for a task in trouble, with what to do about it.
fn trouble_line(t: &Task) -> String {
    let what = format!("{} \"{}\" on {}", t.id, t.title, t.who());
    let again = format!(
        "`tower agenda requeue {} [<session>]` sends it again (to that session or another), `tower agenda abandon {}` drops it; ask the user which unless it's clear.",
        t.id, t.id
    );
    match t.state {
        _ if t.towers_own() => {
            let r = t.reading.clone().unwrap_or_default();
            let stands = match (t.state, r.says) {
                (TaskState::Stalled, _) => t.why.clone(),
                (_, Some(Says::Part)) => format!("nothing has followed, and {}", r.line()),
                _ => r.line(),
            };
            format!(
                "{what} may not be finished: {stands}. It was asked: \"{}\". Look at it (hc read {}): if it is done after all, `tower agenda verify {}`; if not, tell it to go on, or `tower agenda requeue {} [<session>]` sends it again (to that session or another); if it can't be done like that, `tower agenda fail {} \"<why>\"`: that goes its usual way, sent once more and then the user's decision.",
                clip(&t.instruction, 160),
                t.session,
                t.id,
                t.id,
                t.id
            )
        }
        TaskState::Stalled => format!("{what} is stalled: {}. It was asked: \"{}\". {again}", t.why, clip(&t.instruction, 200)),
        TaskState::Failed => format!("{what} failed: {}. {again}", clip(&t.why, 300)),
        TaskState::DoneClaimed => format!(
            "{what} ended its turn saying \"{}\", which doesn't clearly show it did what it was asked (\"{}\"). Check it (hc read {}), then `tower agenda verify {}` or `tower agenda fail {} \"<why>\"`; tell the user only if it didn't do it.",
            clip(&t.said, 300),
            clip(&t.instruction, 160),
            t.session,
            t.id,
            t.id
        ),
        TaskState::Blocked => format!(
            "{what} has waited for the user for {} min: \"{}\". Remind them in one line.",
            GRACE_BLOCKED_MS / 60_000,
            clip(if t.question.is_empty() { "it needs someone" } else { &t.question }, 240)
        ),
        _ => what,
    }
}

/// A few words for a task with no title.
pub fn title_of(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().take(8).collect();
    let mut s = words.join(" ");
    if text.split_whitespace().count() > 8 {
        s.push('…');
    }
    s
}

/// At most `n` characters, on one line.
pub fn clip(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ").replace('"', "'");
    if flat.chars().count() <= n { flat } else { format!("{}…", flat.chars().take(n).collect::<String>().trim_end()) }
}

/// A screen's fingerprint, without the digits (timers and token counts move by themselves).
pub fn screen_hash(screen: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    screen.chars().filter(|c| !c.is_ascii_digit()).collect::<String>().hash(&mut h);
    h.finish().max(1)
}

const FAIL: &[&str] = &[
    "i couldn't",
    "i could not",
    "i can't",
    "i cannot",
    "i was unable",
    "i'm unable",
    "i am unable",
    "unable to",
    "failed to",
    "wasn't able to",
    "was not able to",
    "didn't work",
    "did not work",
    "not possible to",
    "gave up",
    "giving up",
    "i'm stuck",
    "i am stuck",
    "permission denied",
    "no access to",
];

const DONE: &[&str] = &[
    "done", "fixed", "finished", "complete", "completed", "implemented", "added", "created", "updated", "committed", "merged", "passes",
    "passing", "passed", "wrote", "written", "removed", "renamed", "refactored", "deployed", "pushed", "opened", "built", "resolved",
    "changed", "ready", "verified", "succeeded", "successful", "successfully", "shipped", "landed", "applied", "installed", "configured",
    "migrated", "exists", "summary", "✅", "replaced", "moved", "cleaned", "upgraded", "bumped", "released", "tested",
];

/// It says the work goes on after its turn: someone has to check later.
const PENDING: &[&str] = &[
    "will create",
    "will be created",
    "will finish",
    "will run",
    "will confirm",
    "will let you know",
    "i'll confirm",
    "i'll let you know",
    "i'll check",
    "i'll report",
    "is running",
    "is still running",
    "still running",
    "in progress",
    "in the background",
    "once it finishes",
    "once the",
    "once its",
    "when it finishes",
    "when the completion",
    "waiting for the",
    "not yet",
    "hasn't finished",
    "haven't finished",
    "about to",
];

const NEG: &[&str] = &["not", "nothing", "no", "never", "isn't", "wasn't", "aren't", "haven't", "hasn't", "didn't", "hadn't", "nor", "without"];

const STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "then", "than", "please", "make", "sure", "also", "can", "you", "your", "should", "would",
    "could", "need", "want", "into", "from", "have", "has", "had", "all", "any", "some", "each", "when", "what", "them", "its", "are",
    "was", "were", "will", "just", "now", "new", "fix", "add", "run", "use", "get", "set", "let", "see", "look", "check", "update",
    "change", "write", "make", "sure", "there", "here", "out", "our", "but", "not", "one", "two", "via", "per", "it's", "don't", "does",
    "did", "done", "only", "same", "other", "more", "most", "very", "much", "into", "onto", "about", "over", "under", "after", "before",
    "they", "their", "it", "is", "be", "to", "of", "in", "on", "at", "by", "an", "a", "or", "if", "so", "as", "we", "i", "me", "my",
];

/// The words that carry meaning, roughly stemmed (`tests`/`testing` → `test`).
fn keywords(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '\''))
        .map(|w| w.trim_matches(|c: char| c == '-' || c == '\''))
        .filter(|w| w.chars().count() >= 3 && !STOP.contains(w) && !w.chars().all(|c| c.is_ascii_digit()))
        .map(stem)
        .collect()
}

fn stem(w: &str) -> String {
    for suf in ["ing", "ed", "es", "s"] {
        if let Some(base) = w.strip_suffix(suf)
            && base.chars().count() >= 3
            // "fixes" → "fix", but "notes" → "note".
            && (suf != "es" || ["s", "x", "z", "ch", "sh"].iter().any(|e| base.ends_with(e)))
        {
            return base.to_string();
        }
    }
    w.to_string()
}

/// Whether a session's last message shows it did what it was asked: it says it's done
/// (and not that it couldn't), and it talks about the same things. A message that
/// waits for the user is a question; one that only says it couldn't is a failure;
/// anything else is for someone to read.
pub fn judge(asked: &[&str], said: &str) -> Verdict {
    let said = said.trim();
    if said.is_empty() {
        return Verdict::Unclear("it said nothing at the end of its turn".into());
    }
    if let Some(r) = crate::questions::waits_for_user(said) {
        // Told to wait for instructions, and it says it does: that is what
        // it was asked, not a question for the user.
        let as_asked = crate::questions::ready_only(said) && asked.iter().any(|a| crate::questions::ready_only(a));
        if !as_asked {
            return Verdict::Asks(r);
        }
    }
    // It says what isn't asked, and maybe what is: no rule of words tells.
    if let Some(r) = crate::questions::may_wait(said) {
        return Verdict::Unclear(format!("it may be waiting for the user: \"{r}\""));
    }
    let low = said.to_lowercase().replace(['’', '‘'], "'");
    let fail = FAIL.iter().find(|p| low.contains(*p));
    // Still going ("the job is running and will create it once …"): not a claim it's done.
    if let Some(p) = PENDING.iter().find(|p| low.contains(*p)) {
        return Verdict::Unclear(format!("it says it's still going: \"{}\"", sentence_with(said, p)));
    }
    // Words as written: a file name (`DONE-web.txt`, `fix_done.rs`) is one word, not "done".
    let words: Vec<&str> = low
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '(' | ')' | '"' | '`' | '*' | '!' | '?' | '[' | ']'))
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | '\'' | '-' | '_')))
        .filter(|w| !w.is_empty())
        .collect();
    // "nothing changed", "not done": no claim.
    let negated = |i: usize| i > 0 && NEG.contains(&words[i - 1]);
    let done = words
        .iter()
        .enumerate()
        .find(|(i, w)| DONE.contains(*w) && !negated(*i))
        .map(|(_, w)| *w)
        .or_else(|| low.contains('✅').then_some("✅"));
    let want: BTreeSet<String> = asked.iter().flat_map(|a| keywords(a)).collect();
    let got = keywords(said);
    let shared: Vec<&String> = want.iter().filter(|w| got.contains(*w)).collect();
    let need = (want.len() as f64 * 0.2).ceil().clamp(1.0, 3.0) as usize;
    let relevant = want.is_empty() || shared.len() >= need;
    match (fail, done) {
        (Some(f), None) => Verdict::Failed(sentence_with(said, f)),
        (None, Some(d)) if relevant => {
            let named: Vec<&str> = shared.iter().take(4).map(|s| s.as_str()).collect();
            Verdict::Done(if named.is_empty() {
                format!("its last message says \"{d}\"")
            } else {
                format!("its last message says \"{d}\" and names {}", named.join(", "))
            })
        }
        (Some(f), Some(_)) => Verdict::Unclear(format!("it says it's done, but also \"{}\"", sentence_with(said, f))),
        (None, Some(_)) => Verdict::Unclear("it says it's done, but doesn't talk about what it was asked".into()),
        (None, None) => Verdict::Unclear("its last message doesn't say it's done".into()),
    }
}

/// The sentence of `text` that holds `phrase` (lowercase), clipped.
fn sentence_with(text: &str, phrase: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let low = flat.to_lowercase();
    let Some(at) = low.find(phrase) else { return clip(&flat, 200) };
    let start = low[..at].rfind(['.', '!', '?', '\n']).map(|i| i + 1).unwrap_or(0);
    let end = low[at..].find(['.', '!', '?', '\n']).map(|i| at + i + 1).unwrap_or(flat.len());
    clip(flat.get(start..end).unwrap_or(&flat).trim(), 200)
}

// ---------------------------------------------------------------- printing

fn ago(ms: u64) -> String {
    crate::phone::ago(ms)
}

/// One agenda, its tasks under it, for `tower agenda`.
pub fn render(a: &Agenda, detail: bool) -> String {
    let spaces = if a.spaces.is_empty() { String::new() } else { format!(" [{}]", a.spaces.join(", ")) };
    let mut out = format!("{} {} · {} · {}{} · {}\n   \"{}\"\n", a.id, a.state.word(), a.tally(), a.origin, spaces, ago(a.created_ms), clip(&a.words, 300));
    if !a.note.is_empty() {
        out += &format!("   note: {}\n", a.note);
    }
    for t in &a.tasks {
        let why = match t.state {
            TaskState::Blocked => t.question.clone(),
            TaskState::DoneClaimed => t.claim_line(),
            _ => t.why.clone(),
        };
        let why = if why.is_empty() { String::new() } else { format!(": {}", clip(&why, if detail { 400 } else { 110 })) };
        let ids: Vec<String> = t.queue_ids.iter().map(|i| format!("#{i}")).collect();
        out += &format!("   {} {:<12} {} on {} {}{why}\n", t.id, t.state.word(), t.title, t.who(), ids.join(" "));
        if detail {
            out += &format!("      asked: {}\n", clip(&t.instruction, 600));
            for f in &t.followups {
                out += &format!("      then: {}\n", clip(f, 300));
            }
            if !t.after.is_empty() {
                out += &format!("      after: {}\n", t.after.join(", "));
            }
            if !t.jobs.is_empty() {
                out += &format!("      jobs: {}\n", t.jobs.join(", "));
            }
            for s in &t.history {
                out += &format!("      {} {:<12} {}\n", ago(s.at_ms), s.state.word(), clip(&s.why, 200));
            }
        }
    }
    out
}

/// Unfinished agendas touching `space` (all with None), a line each, for `tower digest`.
pub fn digest_lines(l: &Ledger, space: Option<&str>) -> Vec<String> {
    l.open_agendas()
        .into_iter()
        .filter(|a| space.is_none_or(|s| a.spaces.iter().any(|x| x == s) || a.spaces.is_empty()))
        .map(|a| {
            let open: Vec<String> = a.unfinished().iter().map(|t| format!("{} {}", t.title, t.state)).collect();
            format!("- {} \"{}\" ({}): still open: {}", a.id, clip(&a.words, 120), a.tally(), open.join("; "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger_with(n: usize, now: u64) -> (Ledger, String, Vec<String>) {
        let mut l = Ledger::default();
        let heard = Heard { text: "fix the login bug in the api and update the docs site".into(), at_ms: now - 1000, space: None };
        let mut ids = vec![];
        let mut agenda = String::new();
        for i in 0..n {
            let r = l
                .register(
                    &Reg { queue_id: 10 + i as u64, session: format!("t{}", i + 1), name: format!("s{}", i + 1), text: format!("task number {i}: fix the login bug"), tag: Tag::default(), session_space: None },
                    &heard,
                    now,
                )
                .unwrap();
            agenda = r.agenda.clone();
            ids.push(r.task);
        }
        (l, agenda, ids)
    }

    /// A registration from `session` in `space` (as Herdr says), sent as `tag` says.
    fn reg_in(queue_id: u64, session: &str, space: &str, tag: Tag) -> Reg {
        Reg { queue_id, session: session.into(), name: session.into(), text: format!("work {queue_id}"), tag, session_space: Some(space.into()) }
    }

    /// a835 (the user's "make the PR every time", asked in M5 Pro) took in
    /// 14 tasks across six spaces: other spaces' towers, the main tower's
    /// relays. Now a task joins a fresh request only when it is work for it:
    /// into the space it was asked in, not from another space's tower, not
    /// a relay of a tower note. Anything else gets an agenda of its own, or
    /// joins the open one already in its session's space. Asked of the main
    /// tower, the main tower's work still joins it in any space.
    #[test]
    fn work_handed_out_while_a_request_is_fresh_joins_it_only_in_its_space_and_from_the_users_words() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let heard = Heard { text: "make the PR every time".into(), at_ms: now - 1000, space: Some("M5 Pro".into()) };
        let main = || Tag { brain: Some("tower".into()), ..Default::default() };
        // The request's own work, in M5 Pro: its agenda.
        let own = l.register(&reg_in(1, "t12w", "M5 Pro", main()), &heard, now).unwrap();
        let request = own.agenda.clone();
        assert_eq!((l.agenda(&request).unwrap().origin.as_str(), l.agenda(&request).unwrap().spaces.clone()), ("user", vec!["M5 Pro".to_string()]));
        assert_eq!(l.task(&own.task).unwrap().space.as_deref(), Some("M5 Pro"), "the task knows its session's space");
        // The main tower's, into another space: an agenda of its own.
        let ci = l.register(&reg_in(2, "t1rw", "dashboard-date-format › bug-help-center", main()), &heard, now + 1).unwrap();
        assert_ne!(ci.agenda, request);
        assert_eq!(l.agenda(&ci.agenda).unwrap().origin, "tower");
        // Another in that space: the open agenda already there.
        let more = l.register(&reg_in(3, "t1rx", "dashboard-date-format › bug-help-center", main()), &heard, now + 2).unwrap();
        assert_eq!(more.agenda, ci.agenda);
        // Another space's own tower: never the request's, whatever its session.
        let kb = Tag { brain: Some("tower-kb-full-dump".into()), brain_space: Some("kb-full-dump".into()), ..Default::default() };
        let push = l.register(&reg_in(4, "t1s5", "kb-full-dump", kb.clone()), &heard, now + 3).unwrap();
        assert!(push.agenda != request && push.agenda != ci.agenda);
        assert_eq!(l.register(&reg_in(5, "t1s6", "M5 Pro", kb), &heard, now + 4).unwrap().agenda != request, true, "not even into the request's space");
        // A relay (the main tower on a [session] note), into M5 Pro itself: not the request's either.
        let relay = l.register(&reg_in(6, "t12x", "M5 Pro", Tag { relay: true, ..main() }), &heard, now + 5).unwrap();
        assert_ne!(relay.agenda, request);
        // What makes it a relay: the brain's prompt was a note of the tower's, not the user's words.
        assert!(is_note("[session] t1rr (browser sharing) says: done") && is_note("[agenda] a835 …") && is_note("[question-text] t5 q1 {}"));
        assert!(!is_note("[voice] make the PR every time [radar t12w working]") && !is_note("make the PR every time") && !is_note(""));
        // A message between sessions: not the request's.
        assert_ne!(l.register(&reg_in(7, "t12y", "M5 Pro", Tag { from: Some("t1rr".into()), ..Default::default() }), &heard, now + 6).unwrap().agenda, request);
        assert_eq!(l.agenda(&request).unwrap().tasks.len(), 1, "only its own work: {:?}", l.agenda(&request).unwrap().tasks.iter().map(|t| &t.id).collect::<Vec<_>>());
        // Asked in a space whose own tower took it: that tower's work there joins it.
        let mut k = Ledger::default();
        let asked = Heard { text: "release the export".into(), at_ms: now - 1000, space: Some("kb-full-dump".into()) };
        let tkb = Tag { brain: Some("tower-kb-full-dump".into()), brain_space: Some("kb-full-dump".into()), ..Default::default() };
        let a = k.register(&reg_in(1, "t1s5", "kb-full-dump", tkb.clone()), &asked, now).unwrap();
        assert_eq!(k.agenda(&a.agenda).unwrap().origin, "user");
        assert_eq!(k.register(&reg_in(2, "t1s7", "kb-full-dump", tkb), &asked, now + 1).unwrap().agenda, a.agenda);
        // Asked of the main tower: its work joins it in any space; a space's tower's doesn't.
        let mut m = Ledger::default();
        let of_main = Heard { text: "fix the login bug in the api and update the docs site".into(), at_ms: now - 1000, space: None };
        let api = m.register(&reg_in(1, "t1", "api", main()), &of_main, now).unwrap();
        assert_eq!(m.register(&reg_in(2, "t2", "docs", main()), &of_main, now + 1).unwrap().agenda, api.agenda, "one request, two spaces");
        let docs_tower = Tag { brain: Some("tower-docs".into()), brain_space: Some("docs".into()), ..Default::default() };
        assert_ne!(m.register(&reg_in(3, "t3", "docs", docs_tower), &of_main, now + 2).unwrap().agenda, api.agenda);
    }

    /// The user's M5 Pro request ("make the god damn pr everytime … let me
    /// write something in the pr cards") widened the goal of
    /// storefront-users-filter › bug-catalogue-quick, whose session only got
    /// work while it was fresh: a finished bug space would never be ready. A
    /// request widens only the goals of spaces the user's words are about:
    /// the one they asked in, or one they name.
    #[test]
    fn a_request_widens_only_the_goal_of_a_space_its_words_are_about() {
        let now = 10_000_000;
        let words = "hey tower is always asking me to make a pr. make the god damn pr everytime bro. also in the pr cards in the queue let me write something";
        let bug = "storefront-users-filter › bug-catalogue-quick";
        let main = || Tag { brain: Some("tower".into()), ..Default::default() };
        // Asked in M5 Pro: M5 Pro's goal may take it; the bug space's never (its work isn't the request's at all).
        let mut l = Ledger::default();
        let in_m5 = Heard { text: words.into(), at_ms: now - 1000, space: Some("M5 Pro".into()) };
        let r = l.register(&reg_in(1, "t12w", "M5 Pro", main()), &in_m5, now).unwrap();
        assert_eq!(l.request_in_space(&r, Some("M5 Pro")).map(|(s, _, at)| (s, at)), Some(("M5 Pro".to_string(), now - 1000)));
        let other = l.register(&reg_in(2, "t1qx", bug, main()), &in_m5, now + 1).unwrap();
        assert_eq!(l.request_in_space(&other, Some(bug)), None);
        // Asked of the main tower: its work joins the request in any space, yet no goal takes the words...
        let mut m = Ledger::default();
        let of_main = Heard { text: words.into(), at_ms: now - 1000, space: None };
        let a = m.register(&reg_in(1, "t12w", "M5 Pro", main()), &of_main, now).unwrap();
        let b = m.register(&reg_in(2, "t1qx", bug, main()), &of_main, now + 1).unwrap();
        assert_eq!(a.agenda, b.agenda, "one request");
        assert_eq!((m.request_in_space(&a, Some("M5 Pro")), m.request_in_space(&b, Some(bug))), (None, None));
        // ... unless the words name the space.
        let mut n = Ledger::default();
        let named = Heard { text: "in catalogue quick, also show the year without a separator".into(), at_ms: now - 1000, space: None };
        let c = n.register(&reg_in(1, "t1qx", bug, main()), &named, now).unwrap();
        assert_eq!(n.request_in_space(&c, Some(bug)).map(|(s, _, _)| s), Some(bug.to_string()));
        // What names a space, and what doesn't.
        assert!(names_space("fix the bug-catalogue-quick filter", bug) && names_space("In storefront-users-filter › bug-catalogue-quick: go on", bug));
        assert!(names_space("ask m5 pro to fix it", "M5 Pro"));
        assert!(!names_space(words, bug) && !names_space("the storefront looks fine", bug) && !names_space("a quick look at the catalogue", bug));
        assert!(!names_space("push to dev", "dev"), "too short to be named by a word");
    }

    /// f37 was spun out into its own space while the user's last request was
    /// fresh. Its launch opened agenda a830 with the finding's write-up as the
    /// request of the user's (their request's time on it): t1s1's MediaRoom
    /// check in dashboard-date-format joined it, and the write-up widened
    /// dashboard-date-format's goal. A launch's ticket is no request of the
    /// user's: nothing joins it as one, and its words widen no other space's goal.
    #[test]
    fn a_launch_ticket_is_no_request_of_the_users_and_widens_no_other_goal() {
        let now = 10_000_000;
        let bug = "kb-full-dump › bug-project-export";
        let writeup = "Fix: Project export writes each document's latest revision, not the one live in production\n\nThis bug was found off its space's goal and spun out here by the tower. Found in kb-full-dump while checking the dashboard-date-format release.";
        let heard = Heard { text: "check the dashboard dates on dev".into(), at_ms: now - 60_000, space: None };
        let mut l = Ledger::default();
        let open = |l: &mut Ledger, ticket: bool, text: &str| {
            let c = Cmd { action: "open".into(), text: text.into(), title: "Fix the project export".into(), spaces: vec![bug.into()], ticket, ..Default::default() };
            act(l, &c, &heard, now).unwrap().value["id"].as_str().unwrap().to_string()
        };
        let a830 = open(&mut l, true, writeup);
        let ag = l.agenda(&a830).unwrap().clone();
        assert_eq!((ag.request_ms, ag.spaces.clone()), (0, vec![bug.to_string()]), "not the fresh request");
        // Its own session's first task joins it (by name); its words are no goal request, not even for the space it opens (the launch gives it its goal).
        let first = l.register(&reg_in(1, "t1s4", bug, Tag { agenda: Some(a830.clone()), ..Default::default() }), &heard, now).unwrap();
        assert_eq!(first.agenda, a830);
        assert_eq!(l.request_in_space(&first, Some(bug)), None);
        // The main tower's work for the user's fresh request, in dashboard-date-format: its own request's agenda, never a830.
        let check = l.register(&reg_in(2, "t1s1", "dashboard-date-format", Tag { brain: Some("tower".into()), ..Default::default() }), &heard, now + 1).unwrap();
        assert_ne!(check.agenda, a830);
        assert_eq!(l.agenda(&check.agenda).unwrap().words, "check the dashboard dates on dev");
        // Even a task put into a830 by name, elsewhere, gives the write-up to no goal (it names kb-full-dump and dashboard-date-format).
        let named = l.register(&reg_in(3, "t1rm", "dashboard-date-format", Tag { agenda: Some(a830.clone()), ..Default::default() }), &heard, now + 2).unwrap();
        assert_eq!((l.request_in_space(&named, Some("dashboard-date-format")), l.request_in_space(&named, Some("kb-full-dump"))), (None, None));
        // `tower agenda new "<the user's words>"` (no ticket), and a ticket that is their very words: their request, as before.
        for (ticket, words) in [(false, "fix the dates"), (true, "check the dashboard dates on dev")] {
            let mut u = Ledger::default();
            let id = open(&mut u, ticket, words);
            assert_eq!(u.agenda(&id).unwrap().request_ms, now - 60_000, "{words}");
        }
    }

    /// The [agenda] note for a835.13 (t1rw, in dashboard-date-format ›
    /// bug-help-center) went to the kb-full-dump tower (t1s5): one note for
    /// every troubled task, addressed to the first. Now each space's tasks
    /// have a note of their own, to that space, about its own session.
    #[test]
    fn an_agenda_note_goes_to_each_tasks_own_space_not_the_agendas_first() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let a = l.open("make the PR every time", "", "user", now - 1000, &["M5 Pro".to_string()], now);
        let tag = || Tag { agenda: Some(a.clone()), ..Default::default() };
        let kb = l.register(&reg_in(1, "t1s5", "kb-full-dump › bug-project-export", tag()), &Heard::default(), now).unwrap().task;
        let ci = l.register(&reg_in(2, "t1rw", "dashboard-date-format › bug-help-center", tag()), &Heard::default(), now).unwrap().task;
        let ci2 = l.register(&reg_in(3, "t1ry", "dashboard-date-format › bug-help-center", tag()), &Heard::default(), now).unwrap().task;
        for t in [&kb, &ci, &ci2] {
            l.apply(t, TaskEv::Fail { why: format!("{t} failed") }, now).unwrap();
        }
        let notes = l.news(now + GRACE_TROUBLE_MS);
        let by: Vec<(Option<&str>, &str, bool, bool)> =
            notes.iter().map(|n| (n.space.as_deref(), n.session.as_str(), n.msg.contains(&format!("{kb} failed")), n.msg.contains(&format!("{ci} failed")))).collect();
        assert_eq!(by, [(Some("kb-full-dump › bug-project-export"), "t1s5", true, false), (Some("dashboard-date-format › bug-help-center"), "t1rw", false, true)]);
        assert!(notes[1].msg.contains(&format!("{ci2} failed")), "both tasks of that space in its note");
        // The reminder later: the same, per space.
        let later = l.news(now + GRACE_TROUBLE_MS + REMIND_MS + 1);
        assert_eq!(later.iter().map(|n| n.space.as_deref()).collect::<Vec<_>>(), [Some("kb-full-dump › bug-project-export"), Some("dashboard-date-format › bug-help-center")]);
        assert!(later[0].msg.contains(&kb) && !later[0].msg.contains(&ci), "{}", later[0].msg);
    }

    /// a883.5 (the chat SDK notice) was moved out; the next task filed in
    /// a883 got a883.5 again, and `tower agenda move a883.5 new` moved the chat
    /// SDK task a second time (through its alias), leaving the new one. Ids
    /// are never given twice in an agenda, and a task that has the id beats
    /// an alias of it.
    #[test]
    fn a_moved_tasks_id_is_never_given_again_and_a_live_task_beats_its_alias() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let a = l.open("resolve conflict button", "", "user", now - 1000, &["M5 Pro".to_string()], now);
        let tag = || Tag { agenda: Some(a.clone()), ..Default::default() };
        let ids: Vec<String> = (1..=5).map(|q| l.register(&reg_in(q, &format!("t{q}"), "M5 Pro", tag()), &Heard::default(), now).unwrap().task).collect();
        assert_eq!(ids[4], format!("{a}.5"));
        let c = |action: &str, target: &str, text: &str| Cmd { action: action.into(), target: target.into(), text: text.into(), ..Default::default() };
        let v = act(&mut l, &c("move", &ids[4], "new"), &Heard::default(), now + 1).unwrap().value;
        let moved = v["task"].as_str().unwrap().to_string();
        // The next one in a883 is a883.6, never a883.5 again.
        let next = l.register(&reg_in(6, "t1t8", "M5 Pro", tag()), &Heard::default(), now + 2).unwrap().task;
        assert_eq!(next, format!("{a}.6"));
        assert_eq!(l.task(&ids[4]).unwrap().id, moved, "the old id still finds the moved task");
        // Moving into an agenda counts past what moved out of it too.
        let v = act(&mut l, &c("move", &next, &v["agenda"].as_str().unwrap().to_string()), &Heard::default(), now + 3).unwrap().value;
        assert_eq!(v["task"].as_str().unwrap(), format!("{}.2", v["agenda"].as_str().unwrap()));
        // An id given twice before this fix (a883.4 here): the task that has it is the one moved.
        let mut r = Ledger::default();
        let b = r.open("resolve conflict button", "", "user", now - 1000, &["M5 Pro".to_string()], now);
        let first = r.register(&reg_in(1, "t1tw", "M5 Pro", Tag { agenda: Some(b.clone()), ..Default::default() }), &Heard::default(), now).unwrap().task;
        let (gone, _) = r.move_task(&first, "new", now + 1).unwrap();
        // (As the old counting did: the same id again for t1sv's note.)
        r.agenda_mut(&b).unwrap().tasks.push(Task { id: first.clone(), session: "t1sv".into(), title: "Thanks: the bug you reported".into(), state: TaskState::Queued, ..Default::default() });
        assert_eq!(r.task(&first).unwrap().session, "t1sv", "the live task, not the alias");
        let (again, from) = r.move_task(&first, "new", now + 2).unwrap();
        assert_eq!((from.as_str(), r.task(&again).unwrap().session.as_str()), (b.as_str(), "t1sv"));
        assert_eq!(r.task(&gone).unwrap().session, "t1tw", "the one moved first stays where it went");
    }

    /// `tower agenda move <task> <agenda|new>`: a task that landed in the
    /// wrong request goes to another (with the next id there; its old id
    /// still finds it), or to one of its own. The agenda it leaves empty is
    /// closed; the one it joins, if done, opens again.
    #[test]
    fn a_task_moves_to_another_agenda_and_its_old_id_still_finds_it() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let wrong = l.open("the kb export bug", "", "user", now - 9000, &["kb-full-dump".to_string()], now);
        let right = l.open("dashboard dates", "", "user", now - 8000, &["dashboard-date-format".to_string()], now);
        let tag = |a: &str| Tag { agenda: Some(a.to_string()), ..Default::default() };
        let stays = l.register(&reg_in(1, "t1s5", "kb-full-dump", tag(&wrong)), &Heard::default(), now).unwrap().task;
        let lost = l.register(&reg_in(2, "t1s1", "dashboard-date-format", tag(&wrong)), &Heard::default(), now).unwrap().task;
        let there = l.register(&reg_in(3, "t1s2", "dashboard-date-format", tag(&right)), &Heard::default(), now).unwrap().task;
        l.apply(&there, TaskEv::Verify { how: "checked".into() }, now).unwrap();
        assert_eq!(l.agenda(&right).unwrap().state, AgendaState::Done);
        let c = |action: &str, target: &str, text: &str| Cmd { action: action.into(), target: target.into(), text: text.into(), ..Default::default() };
        let v = act(&mut l, &c("move", &lost, &right), &Heard::default(), now + 1).unwrap().value;
        let new_id = format!("{right}.2");
        assert_eq!((v["task"].as_str(), v["from"].as_str(), v["agenda"].as_str()), (Some(new_id.as_str()), Some(wrong.as_str()), Some(right.as_str())), "{v}");
        assert_eq!(l.agenda(&right).unwrap().state, AgendaState::Open, "it has unfinished work again");
        assert_eq!(l.agenda(&wrong).unwrap().tasks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [stays.as_str()]);
        // Its old id still finds it (`show`, `verify`, a failed card's task).
        assert_eq!(l.task(&lost).map(|t| t.id.as_str()), Some(new_id.as_str()));
        assert_eq!(l.resolve(&lost).unwrap(), Target::Task(new_id.clone()));
        assert!(l.task(&new_id).unwrap().history.last().unwrap().why.contains(&format!("moved here from {wrong}")));
        // To one of its own; the agenda it leaves empty closes.
        let v = act(&mut l, &c("move", &stays, "new"), &Heard::default(), now + 2).unwrap().value;
        let own = v["agenda"].as_str().unwrap().to_string();
        assert!(own != wrong && own != right);
        assert_eq!(l.agenda(&own).unwrap().spaces, ["kb-full-dump"]);
        assert_eq!(l.agenda(&wrong).unwrap().state, AgendaState::Closed);
        // Not where it is already; not an agenda.
        assert!(act(&mut l, &c("move", &new_id, &right), &Heard::default(), now + 3).is_err());
        assert!(act(&mut l, &c("move", &right, &own), &Heard::default(), now + 3).is_err());
        assert!(act(&mut l, &c("move", &new_id, ""), &Heard::default(), now + 3).is_err());
    }

    fn delivered(session: &str, at_ms: u64) -> QueueFact {
        QueueFact::Delivered { session: session.into(), at_ms, turn_before: Some(3), taken: true, finished: false, next_ms: None }
    }

    fn here(status: SessionStatus) -> Option<Live> {
        Some(Live::Here { status, created_ms: Some(1), turn: Some(4), name: "api".into(), space: Some("B2C".into()) })
    }

    fn hook_said(said: &str, at: u64) -> Option<HookFact> {
        Some(HookFact { state: SessionStatus::Done, event: "stop".into(), event_ms: at, prompt_ms: at - 5000, said: said.into(), said_ms: at, ..Default::default() })
    }

    /// A boat shed's task, handed to t5 as #1 for a request of the user's.
    const SHED: &str = "Paint the boat shed green and hang the oars on the north wall.";

    fn shed(origin: &str, now: u64) -> (Ledger, String) {
        let mut l = Ledger::default();
        let a = l.open("get the boat shed ready", "", origin, 0, &[], now);
        let reg = Reg { queue_id: 1, session: "t5".into(), name: "shed".into(), text: SHED.into(), tag: Tag { agenda: Some(a), ..Default::default() }, session_space: Some("Harbour".into()) };
        let task = l.register(&reg, &Heard::default(), now).unwrap().task;
        (l, task)
    }

    /// Its session ended a turn at `at` with `said`; another instruction went in at `next_ms`.
    fn turn_ended(task: &str, said: &str, sent: u64, at: u64, next_ms: Option<u64>) -> BTreeMap<String, Facts> {
        let queue = QueueFact::Delivered { session: "t5".into(), at_ms: sent, turn_before: Some(3), taken: true, finished: false, next_ms };
        BTreeMap::from([(task.to_string(), Facts { queue, live: here(SessionStatus::Idle), hook: hook_said(said, at), reads: true, ..Default::default() })])
    }

    fn read_as(says: Says, why: &str) -> Result<(Says, String)> {
        Ok((says, why.into()))
    }

    #[test]
    fn a_handed_out_task_is_done_only_once_its_last_message_was_read_as_finished() {
        let now = 10_000_000;
        let (mut l, task) = shed("user", now);
        // Shares its words with the task, and says it's done: by the words alone it was ticked off.
        let said = "Done: the boat shed is green, two coats. The oars for the north wall come tomorrow.";
        assert!(matches!(judge(&[SHED], said), Verdict::Done(_)));
        l.step(&turn_ended(&task, said, now, now + 60_000, None), now + 61_000);
        assert_eq!(l.task(&task).unwrap().state, TaskState::DoneClaimed);
        let r = l.next_to_read(now + 61_000).unwrap();
        assert_eq!((r.task.as_str(), r.asked.as_slice(), r.said.as_str()), (task.as_str(), [SHED.to_string()].as_slice(), said));
        assert_eq!(l.next_to_read(now + 62_000), None, "asked once");
        assert_eq!(l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), now + 65_000), Some(TaskState::DoneClaimed));
        assert_eq!(l.next_to_read(now + 66_000), None, "read once");
        // The same message at the next look: nothing new.
        l.step(&turn_ended(&task, said, now, now + 60_000, None), now + 80_000);
        assert_eq!((l.task(&task).unwrap().state, l.next_to_read(now + 80_000)), (TaskState::DoneClaimed, None));
        // It goes on by itself, and its next message says the rest is done.
        let said = "All six oars hang now.";
        l.step(&turn_ended(&task, said, now, now + 300_000, None), now + 301_000);
        let r = l.next_to_read(now + 301_000).unwrap();
        assert_eq!(r.said, said);
        assert_eq!(l.was_read(&r, read_as(Says::Finished, "the oars hang"), now + 305_000), Some(TaskState::Verified));
        assert_eq!(l.agendas[0].state, AgendaState::Done);
        assert!(l.news(now + 40 * 60_000).is_empty(), "and nobody was told anything");
    }

    #[test]
    fn a_part_still_to_come_may_be_done_in_the_turn_of_another_instruction() {
        let now = 10_000_000;
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The shed is green. The oars come next.", now, now + 60_000, None), now + 61_000);
        let r = l.next_to_read(now + 61_000).unwrap();
        l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), now + 62_000);
        // Another instruction goes in. What its turn asks, or couldn't do, is that one's.
        for (i, said) in ["Should the jetty lamps be warm or cold white?", "I couldn't reach the lamp shop.", "The lamps are up."].into_iter().enumerate() {
            let at = now + 200_000 + i as u64 * 100_000;
            l.step(&turn_ended(&task, said, now, at, Some(now + 100_000)), at + 1_000);
            assert_eq!(l.task(&task).unwrap().state, TaskState::DoneClaimed, "{said}");
            let r = l.next_to_read(at + 1_000).unwrap();
            l.was_read(&r, read_as(Says::Other, "about the lamps"), at + 2_000);
            assert_eq!(l.task(&task).unwrap().claim_line(), "a part is still to come: the oars aren't up yet");
        }
        let mut blocked = turn_ended(&task, "The lamps are up.", now, now + 400_000, Some(now + 100_000));
        blocked.get_mut(&task).unwrap().live = here(SessionStatus::Blocked);
        l.step(&blocked, now + 500_000);
        assert_eq!(l.task(&task).unwrap().state, TaskState::DoneClaimed, "nor is its prompt this one's");
        l.step(&turn_ended(&task, "Lamps and oars are both up.", now, now + 600_000, Some(now + 100_000)), now + 601_000);
        let r = l.next_to_read(now + 601_000).unwrap();
        assert_eq!(l.was_read(&r, read_as(Says::Finished, "the oars are up"), now + 602_000), Some(TaskState::Verified));
        // A turn that ends without a word says nothing new.
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The shed is green. The oars come next.", now, now + 60_000, None), now + 61_000);
        let r = l.next_to_read(now + 61_000).unwrap();
        l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), now + 62_000);
        l.apply(&task, TaskEv::Blocked { question: "Which hooks?".into() }, now + 63_000).unwrap();
        l.apply(&task, TaskEv::Claimed { said: NO_MESSAGE.into() }, now + 64_000).unwrap();
        assert_eq!(l.next_to_read(now + 65_000), None);
        assert_eq!(l.task(&task).unwrap().claim_line(), "a part is still to come: the oars aren't up yet");
        // One that was finished, or never read as open, ends with the next instruction, as before.
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The lamps are up.", now, now + 200_000, Some(now + 100_000)), now + 201_000);
        assert_eq!(l.next_to_read(now + 201_000), None);
        assert_eq!(l.task(&task).unwrap().said, NOT_KEPT);
    }

    #[test]
    fn a_part_still_to_come_is_told_once_to_its_spaces_tower_and_only_when_nothing_follows() {
        let now = 10_000_000;
        let min = 60_000;
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The shed is green. The oars come next.", now, now + min, None), now + min);
        assert!(l.news(now + 4 * min).is_empty(), "it is being read");
        let r = l.next_to_read(now + 4 * min).unwrap();
        l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), now + 4 * min);
        assert!(l.news(now + 20 * min).is_empty(), "it mostly goes on by itself");
        // Its session is at work until minute 50; after that a job it started runs until minute 70.
        let mut at_work = turn_ended(&task, "The shed is green. The oars come next.", now, now + min, None);
        at_work.get_mut(&task).unwrap().live = here(SessionStatus::Working);
        for m in 21..=70 {
            if m > 50 {
                at_work.get_mut(&task).unwrap().live = None;
            }
            l.step(&at_work, now + m * min);
            assert!(l.news(now + m * min).is_empty(), "minute {m}");
        }
        // (The ledger is on disk after every change: not at every look.)
        let before = l.clone();
        l.step(&at_work, now + 70 * min + 20_000);
        assert_eq!(l, before);
        // Nothing for half an hour: one note, to its space, nothing to say aloud, nothing for the user.
        assert!(l.news(now + 99 * min).is_empty());
        let notes = l.news(now + 100 * min);
        assert_eq!(notes.len(), 1);
        let n = &notes[0];
        assert_eq!((n.space.as_deref(), n.speech.as_str()), (Some("B2C"), ""));
        assert!(n.msg.contains("nothing has followed, and a part is still to come: the oars aren't up yet"), "{}", n.msg);
        assert!(n.msg.ends_with("This is yours to settle: don't raise it or ask the user about it."), "{}", n.msg);
        for no in ["Tell the user", "Remind", "ask the user which"] {
            assert!(!n.msg.contains(no), "{no}: {}", n.msg);
        }
        // Never again: not as a reminder, not for its next message. When its session ends
        // nothing can follow any more: that is one more note, and it is only the tower's too.
        let at = now + 101 * min;
        l.step(&turn_ended(&task, "The brushes are clean.", now, at, None), at);
        let r = l.next_to_read(at).unwrap();
        l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), at);
        let mut gone = turn_ended(&task, "The brushes are clean.", now, at, None);
        gone.get_mut(&task).unwrap().live = Some(Live::Exited);
        for h in 0..60 {
            let t = at + h * 3_600_000;
            if h == 30 {
                l.step(&gone, t);
                assert_eq!(l.task(&task).unwrap().state, TaskState::Stalled);
            }
            let notes = l.news(t + 5 * min);
            assert_eq!(notes.len(), usize::from(h == 30), "hour {h}");
            assert!(notes.iter().all(|n| n.speech.is_empty() && n.msg.contains("its session ended, and a part is still to come") && n.msg.ends_with(TOWERS_ONLY)), "{notes:?}");
            assert!(l.failures(true, t).is_empty() && l.failed_twice().is_empty(), "nothing to decide for anyone");
        }
    }

    #[test]
    fn other_work_unsure_or_no_answer_leave_it_done_claimed_with_one_look_by_the_tower() {
        let now = 10_000_000;
        let min = 60_000;
        let no = || Err(anyhow::anyhow!("no answer"));
        for (first, line) in [
            (read_as(Says::Other, "about the jetty photos"), "its last message is about other work: about the jetty photos"),
            (read_as(Says::Unsure, "it only says ok"), "its last message doesn't tell: it only says ok"),
            (no(), "its last message doesn't tell: nobody could read it"),
        ] {
            let (mut l, task) = shed("user", now);
            l.step(&turn_ended(&task, "The jetty photos are uploaded.", now, now + min, None), now + min);
            let r = l.next_to_read(now + min).unwrap();
            let failed = first.is_err();
            assert_eq!(l.was_read(&r, first, now + min), Some(TaskState::DoneClaimed));
            if failed {
                assert_eq!(l.next_to_read(now + 2 * min), None, "not at once again");
                let r = l.next_to_read(now + 4 * min).expect("but a little later");
                assert_eq!(l.was_read(&r, no(), now + 4 * min), Some(TaskState::DoneClaimed));
                assert_eq!(l.next_to_read(now + 60 * min), None, "and that was it");
            }
            // Its session may work on whatever it likes: this one gets its look.
            let mut busy = turn_ended(&task, "The jetty photos are uploaded.", now, now + min, None);
            busy.get_mut(&task).unwrap().live = here(SessionStatus::Working);
            l.step(&busy, now + 4 * min);
            let notes = l.news(now + 5 * min);
            assert_eq!(notes.len(), 1, "{line}");
            assert!(notes[0].msg.contains(line) && notes[0].msg.contains("This is yours to settle") && notes[0].speech.is_empty(), "{}", notes[0].msg);
            assert!(l.news(now + 48 * 60 * min).is_empty() && l.failures(true, now + 48 * 60 * min).is_empty());
        }
    }

    /// It says it couldn't, in words no list knows: told to its space's tower
    /// within minutes, with the way that leads to the user.
    #[test]
    fn a_task_read_as_failed_is_told_at_once_and_can_be_called_failed() {
        let now = 10_000_000;
        let min = 60_000;
        let said = "The green paint is too old and doesn't dry. I took it off again and left the oars.";
        assert!(matches!(judge(&[SHED], said), Verdict::Unclear(_)), "no word gives it away");
        for part_first in [false, true] {
            let (mut l, task) = shed("user", now);
            let mut at = now + min;
            if part_first {
                l.step(&turn_ended(&task, "The first coat is on. The oars come next.", now, at, None), at);
                let r = l.next_to_read(at).unwrap();
                l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), at);
                assert_eq!(l.news(at + 31 * min).len(), 1);
                at += 40 * min;
            }
            l.step(&turn_ended(&task, said, now, at, None), at);
            let r = l.next_to_read(at).unwrap();
            assert_eq!(l.was_read(&r, read_as(Says::Failed, "the paint doesn't dry"), at), Some(TaskState::DoneClaimed), "read, not known: it isn't failed by that alone");
            assert!(l.failures(true, at).is_empty());
            let notes = l.news(at + GRACE_CLAIM_MS);
            assert_eq!(notes.len(), 1, "part first: {part_first}");
            let n = &notes[0].msg;
            assert!(n.contains("it says it couldn't, or not all of it: the paint doesn't dry") && n.contains(&format!("`tower agenda fail {task} \"<why>\"`")) && n.ends_with(TOWERS_ONLY), "{n}");
            assert!(l.news(at + 48 * 60 * min).is_empty(), "once");
            // The tower calls it failed: sent once more, as any failure.
            l.apply(&task, TaskEv::Fail { why: "the paint is too old".into() }, at + 5 * min).unwrap();
            assert!(matches!(l.failures(true, at + 6 * min).as_slice(), [FailedTask::Retry { .. }]));
        }
    }

    /// What was read once doesn't keep a later, ordinary trouble from the user.
    #[test]
    fn a_task_that_was_read_and_stalls_for_another_reason_is_told_as_ever() {
        let now = 10_000_000;
        let min = 60_000;
        for told in [false, true] {
            let (mut l, task) = shed("user", now);
            let said = "The shed is green. The oars come next.";
            l.step(&turn_ended(&task, said, now, now + min, None), now + min);
            let r = l.next_to_read(now + min).unwrap();
            l.was_read(&r, read_as(Says::Part, "the oars aren't up yet"), now + min);
            assert_eq!(l.news(now + 32 * min).len(), 1);
            let mut at = now + 40 * min;
            // It asks, is answered, works, and then nothing moves any more (or its session breaks).
            let mut f = turn_ended(&task, said, now, now + min, None);
            for status in [SessionStatus::Blocked, SessionStatus::Working] {
                let f = f.get_mut(&task).unwrap();
                f.live = here(status.clone());
                if status == SessionStatus::Working {
                    f.hook = f.hook.take().map(|h| HookFact { state: status, event: "prompt".into(), event_ms: at, prompt_ms: at, ..h });
                }
                l.step(&BTreeMap::from([(task.clone(), f.clone())]), at);
                at += min;
            }
            assert_eq!(l.task(&task).unwrap().state, TaskState::Running);
            if told {
                f.get_mut(&task).unwrap().hook = None;
                f.get_mut(&task).unwrap().live = here(SessionStatus::Error);
            } else {
                at += STALL_MS;
            }
            l.step(&f, at);
            let t = l.task(&task).unwrap();
            assert_eq!(t.state, TaskState::Stalled, "{}", t.why);
            let notes = l.news(at + min);
            assert_eq!(notes.len(), 1);
            assert!(notes[0].msg.contains("is stalled") && notes[0].msg.contains("Tell the user in a line or two") && !notes[0].speech.is_empty(), "{}", notes[0].msg);
            assert_eq!(l.news(at + min + REMIND_MS).len(), 1, "and a reminder, as ever");
        }
    }

    #[test]
    fn a_note_about_something_read_is_never_one_with_a_real_trouble() {
        let now = 10_000_000;
        let (mut l, task) = shed("user", now);
        let a = l.agendas[0].id.clone();
        let reg = Reg { queue_id: 2, session: "t6".into(), name: "jetty".into(), text: "Fix the jetty lamps".into(), tag: Tag { agenda: Some(a), ..Default::default() }, session_space: Some("B2C".into()) };
        let lamps = l.register(&reg, &Heard::default(), now).unwrap().task;
        l.step(&turn_ended(&task, "The jetty photos are uploaded.", now, now + 60_000, None), now + 60_000);
        let r = l.next_to_read(now + 60_000).unwrap();
        l.was_read(&r, read_as(Says::Other, "about photos"), now + 60_000);
        l.apply(&lamps, TaskEv::Stall { why: "its session hit an error".into() }, now + 60_000).unwrap();
        let notes = l.news(now + 600_000);
        assert_eq!(notes.len(), 2);
        assert!(notes.iter().all(|n| n.space.as_deref() == Some("B2C")), "both of one space");
        let (own, users): (Vec<&Note>, Vec<&Note>) = notes.iter().partition(|n| n.speech.is_empty());
        assert!(own[0].msg.contains(&task) && !own[0].msg.contains("lamps"), "{}", own[0].msg);
        assert!(users[0].msg.contains("lamps") && users[0].msg.contains("Tell the user") && !users[0].msg.contains("photos"), "{}", users[0].msg);
    }

    #[test]
    fn an_answer_about_an_older_message_or_a_settled_task_says_nothing() {
        let now = 10_000_000;
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The shed is green.", now, now + 60_000, None), now + 60_000);
        let old = l.next_to_read(now + 60_000).unwrap();
        // It said something else while the model read.
        l.step(&turn_ended(&task, "The oars come tomorrow.", now, now + 90_000, None), now + 90_000);
        assert_eq!(l.was_read(&old, read_as(Says::Finished, "all green"), now + 91_000), None);
        assert_eq!(l.task(&task).unwrap().state, TaskState::DoneClaimed);
        let new = l.next_to_read(now + 91_000).expect("the new one is read at once");
        assert_eq!(new.said, "The oars come tomorrow.");
        // Sent again meanwhile: the answer is about the try before.
        l.requeue(&task, 9, "", now + 92_000);
        assert_eq!(l.was_read(&new, read_as(Says::Finished, "?"), now + 93_000), None);
        assert_eq!((l.task(&task).unwrap().state, l.task(&task).unwrap().reading.clone()), (TaskState::Queued, None));
        // Settled by hand meanwhile.
        let (mut l, task) = shed("user", now);
        l.step(&turn_ended(&task, "The shed is green.", now, now + 60_000, None), now + 60_000);
        let r = l.next_to_read(now + 60_000).unwrap();
        l.apply(&task, TaskEv::Verify { how: "looked at it".into() }, now + 61_000).unwrap();
        assert_eq!(l.was_read(&r, read_as(Says::Part, "?"), now + 62_000), None);
        assert_eq!(l.task(&task).unwrap().why, "looked at it");
    }

    #[test]
    fn what_the_user_typed_is_never_read_and_the_switch_brings_the_words_back() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let typed = l.typed(&Typed { session: "t5".into(), name: "shed".into(), created_ms: Some(1), space: Some("Harbour".into()), words: SHED.into(), at_ms: now }, now).task;
        let mut f = turn_ended(&typed, "The oars come tomorrow.", now, now + 60_000, None);
        f.get_mut(&typed).unwrap().queue = QueueFact::Unknown;
        l.step(&f, now + 61_000);
        assert_eq!((l.task(&typed).unwrap().state, l.next_to_read(now + 61_000)), (TaskState::Verified, None), "they saw its turn end");
        assert_eq!(l.task(&typed).unwrap().reading, None);
        // Handed out for something typed in a terminal: read, like all handed-out work.
        let (mut l, task) = shed(TERMINAL, now);
        l.step(&turn_ended(&task, "The oars come tomorrow.", now, now + 60_000, None), now + 61_000);
        assert!(l.next_to_read(now + 61_000).is_some());
        // Switched off: judged by its words, and nothing is read.
        let (mut l, task) = shed("user", now);
        let mut f = turn_ended(&task, "Done: the boat shed is green and the oars hang on the north wall.", now, now + 60_000, None);
        f.get_mut(&task).unwrap().reads = false;
        l.step(&f, now + 61_000);
        assert_eq!((l.task(&task).unwrap().state, l.next_to_read(now + 61_000)), (TaskState::Verified, None));
        // Switched off while a message waited to be read: by its words after all.
        for (said, state) in [("Done: the boat shed is green and the oars hang on the north wall.", TaskState::Verified), ("The lamps are up.", TaskState::DoneClaimed)] {
            let (mut l, task) = shed("user", now);
            let mut f = turn_ended(&task, said, now, now + 60_000, None);
            l.step(&f, now + 61_000);
            assert!(l.has_to_read(now + 61_000));
            f.get_mut(&task).unwrap().reads = false;
            l.step(&f, now + 62_000);
            assert!(!l.has_to_read(u64::MAX));
            assert_eq!(l.task(&task).unwrap().state, state);
            assert_eq!(l.agendas[0].state, if state == TaskState::Verified { AgendaState::Done } else { AgendaState::Open });
        }
    }

    #[test]
    fn the_last_words_of_a_session_that_ended_are_read_before_it_is_called_stalled() {
        let now = 10_000_000;
        for (says, state) in [(Says::Finished, TaskState::Verified), (Says::Part, TaskState::Stalled), (Says::Unsure, TaskState::Stalled)] {
            let (mut l, task) = shed("user", now);
            let mut f = turn_ended(&task, "The shed is green.", now, now + 60_000, None);
            f.get_mut(&task).unwrap().live = Some(Live::Exited);
            l.step(&f, now + 61_000);
            l.step(&f, now + 62_000);
            assert_eq!(l.task(&task).unwrap().state, TaskState::DoneClaimed, "its words are being read");
            let r = l.next_to_read(now + 62_000).unwrap();
            l.was_read(&r, read_as(says, "the oars"), now + 63_000);
            l.step(&f, now + 64_000);
            assert_eq!(l.task(&task).unwrap().state, state);
            l.step(&f, now + 65_000);
            let notes = l.news(now + 600_000);
            assert_eq!(notes.len(), usize::from(state == TaskState::Stalled));
            assert!(notes.iter().all(|n| n.speech.is_empty() && n.msg.contains("its session ended") && n.msg.contains("This is yours to settle")), "{notes:?}");
        }
    }

    #[test]
    fn the_table_allows_what_it_says_and_refuses_the_rest() {
        use TaskState::*;
        let stall = TaskEv::Stall { why: "x".into() };
        let delivered = TaskEv::Delivered { session: "t1".into(), name: "a".into(), created_ms: None, space: None, at_ms: 1, fresh: false };
        let rows: Vec<(TaskState, TaskEv, Result<TaskState, Refused>)> = vec![
            (Queued, delivered.clone(), Ok(Running)),
            (Stalled, delivered.clone(), Ok(Running)),
            (Blocked, delivered.clone(), Ok(Blocked)),
            (Queued, TaskEv::Working, Ok(Running)),
            (Blocked, TaskEv::Working, Ok(Running)),
            (Running, TaskEv::Working, Err(Refused::Same)),
            (DoneClaimed, TaskEv::Working, Err(Refused::NotNow(DoneClaimed))),
            (Running, TaskEv::Blocked { question: "q".into() }, Ok(Blocked)),
            (Running, TaskEv::Claimed { said: "s".into() }, Ok(DoneClaimed)),
            (DoneClaimed, TaskEv::Verify { how: "h".into() }, Ok(Verified)),
            (Running, TaskEv::Verify { how: "by hand".into() }, Ok(Verified)),
            (Verified, TaskEv::Verify { how: "h".into() }, Err(Refused::Same)),
            (Running, TaskEv::Fail { why: "w".into() }, Ok(Failed)),
            (Verified, TaskEv::Fail { why: "w".into() }, Err(Refused::Settled(Verified))),
            (Running, stall.clone(), Ok(Stalled)),
            (Failed, stall.clone(), Err(Refused::Settled(Failed))),
            (Verified, stall.clone(), Err(Refused::Settled(Verified))),
            (Abandoned, TaskEv::Working, Err(Refused::Settled(Abandoned))),
            (Failed, TaskEv::Requeue { queue_id: 9, text: String::new() }, Ok(Queued)),
            (Verified, TaskEv::Requeue { queue_id: 9, text: String::new() }, Ok(Queued)),
            (Running, TaskEv::Abandon { why: "w".into() }, Ok(Abandoned)),
            (Verified, TaskEv::Abandon { why: "w".into() }, Err(Refused::Settled(Verified))),
            (Abandoned, TaskEv::Abandon { why: "w".into() }, Err(Refused::Same)),
            (Failed, TaskEv::Verify { how: "the user says so".into() }, Ok(Verified)),
        ];
        for (from, ev, want) in rows {
            assert_eq!(from.next(&ev), want, "{from} + {ev:?}");
        }
    }

    #[test]
    fn apply_records_history_and_details() {
        let mut t = Task { id: "a1.1".into(), instruction: "do x".into(), queue_ids: vec![1], ..Default::default() };
        t.apply(TaskEv::Delivered { session: "t5".into(), name: "api".into(), created_ms: Some(7), space: Some("B2C".into()), at_ms: 100, fresh: false }, 100).unwrap();
        assert_eq!((t.state, t.session.as_str(), t.delivered_ms), (TaskState::Running, "t5", 100));
        t.apply(TaskEv::Blocked { question: "Which db?".into() }, 200).unwrap();
        assert_eq!(t.apply(TaskEv::Blocked { question: "Which db?".into() }, 210), Err(Refused::Same));
        t.apply(TaskEv::Working, 300).unwrap();
        t.apply(TaskEv::Stall { why: "gone".into() }, 400).unwrap();
        assert_eq!(t.apply(TaskEv::Stall { why: "gone".into() }, 410), Err(Refused::Same));
        t.apply(TaskEv::Requeue { queue_id: 2, text: "try again on t6".into() }, 500).unwrap();
        assert_eq!((t.state, t.delivered_ms, t.queue_ids.clone()), (TaskState::Queued, 0, vec![1, 2]));
        assert_eq!(t.followups, vec!["try again on t6".to_string()]);
        let states: Vec<TaskState> = t.history.iter().map(|s| s.state).collect();
        assert_eq!(states, vec![TaskState::Running, TaskState::Blocked, TaskState::Running, TaskState::Stalled, TaskState::Queued]);
    }

    #[test]
    fn a_multi_task_request_is_one_agenda_and_survives_a_restart() {
        let now = 1_000_000_000;
        let (l, agenda, ids) = ledger_with(3, now);
        assert_eq!(l.agendas.len(), 1);
        assert_eq!(ids, vec![format!("{agenda}.1"), format!("{agenda}.2"), format!("{agenda}.3")]);
        assert_eq!(l.agendas[0].origin, "user");
        let dir = std::env::temp_dir().join(format!("tower-agenda-test-{}", std::process::id()));
        let path = dir.join("agendas.json");
        l.save_to(&path).unwrap();
        // No temporary file left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let back = Ledger::load_from(&path);
        assert_eq!(back, l);
        // A garbled file is kept aside, never lost.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Ledger::load_from(&path), Ledger::default());
        assert!(std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().contains("bad-")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registering_groups_by_request_follows_up_and_retries() {
        let now = 5_000_000_000;
        let mut l = Ledger::default();
        let heard = Heard { text: "do A and B".into(), at_ms: now - 60_000, space: None };
        let reg = |q: u64, s: &str, text: &str| Reg { queue_id: q, session: s.into(), name: s.into(), text: text.into(), tag: Tag::default(), session_space: None };
        let a = l.register(&reg(1, "t1", "do A"), &heard, now).unwrap();
        let b = l.register(&reg(2, "t2", "do B"), &heard, now).unwrap();
        assert_eq!((a.agenda.as_str(), b.agenda.as_str(), a.how, b.how), ("a1", "a1", "new", "new"));
        assert_eq!(l.agendas[0].words, "do A and B");
        // The same queue id again: the same task.
        assert_eq!(l.register(&reg(2, "t2", "do B"), &heard, now).unwrap().how, "same");
        // A blocked task's session gets more: the same task, a follow-up.
        l.apply(&a.task, TaskEv::Delivered { session: "t1".into(), name: "t1".into(), created_ms: None, space: None, at_ms: now, fresh: false }, now).unwrap();
        l.apply(&a.task, TaskEv::Blocked { question: "Which way?".into() }, now + 1).unwrap();
        let later = Heard { text: "use the second way".into(), at_ms: now + 2, space: None };
        let f = l.register(&reg(3, "t1", "use the second way"), &later, now + 3).unwrap();
        assert_eq!((f.task.as_str(), f.how), (a.task.as_str(), "followup"));
        assert_eq!(l.task(&a.task).unwrap().state, TaskState::Queued);
        // An old request and no task on the session: an agenda of the tower's own.
        let t = l.register(&reg(4, "t9", "tidy the logs"), &heard, now + 2 * REQUEST_MS).unwrap();
        assert_eq!(l.agenda(&t.agenda).unwrap().origin, "tower");
        // Named: it joins that agenda, and a plan id's task gets the new id.
        let mut tag = Tag { agenda: Some("a1".into()), plan_id: "web".into(), title: "the web part".into(), ..Default::default() };
        let w = l.register(&Reg { tag: tag.clone(), ..reg(5, "", "start web") }, &Heard::default(), now).unwrap();
        assert_eq!((w.agenda.as_str(), w.how), ("a1", "new"));
        tag.after = vec!["web".into()];
        let again = l.register(&Reg { tag: tag.clone(), ..reg(6, "t7", "start web") }, &Heard::default(), now).unwrap();
        assert_eq!((again.task.as_str(), again.how), (w.task.as_str(), "followup"));
        // skip: not registered.
        assert!(l.register(&Reg { tag: Tag { skip: true, ..Default::default() }, ..reg(7, "t1", "x") }, &heard, now).is_none());
        // A request asked of the main tower, handed out into a space its words don't name: no goal there takes it.
        assert_eq!(l.request_in_space(&a, Some("Shop")), None);
        assert_eq!(l.request_in_space(&a, None), None, "no space: nothing to follow");
        // Asked in a space: that space, their words, when they asked (its goal follows it); the task's own space first.
        let mut d = Ledger::default();
        let in_docs = Heard { text: "do C".into(), at_ms: now - 60_000, space: Some("Docs".into()) };
        let spaced = d.register(&Reg { tag: Tag { space: Some("Docs".into()), ..Default::default() }, ..reg(8, "t3", "do C") }, &in_docs, now).unwrap();
        assert_eq!(d.request_in_space(&spaced, Some("Shop")), Some(("Docs".into(), "do C".into(), now - 60_000)), "the task's own space first");
        // Work of the tower's own: none.
        assert_eq!(l.request_in_space(&t, Some("Shop")), None);
    }

    #[test]
    fn a_session_that_finishes_and_says_so_is_verified() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        let t0 = now + 1000;
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", t0), live: here(SessionStatus::Working), ..Default::default() });
        l.step(&facts, t0 + 10);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Running);
        assert_eq!(l.task(&ids[0]).unwrap().space.as_deref(), Some("B2C"));
        facts.insert(
            ids[0].clone(),
            Facts { queue: delivered("t1", t0), live: here(SessionStatus::Idle), hook: hook_said("Fixed the login bug: the token check was inverted. Tests pass.", t0 + 60_000), ..Default::default() },
        );
        l.step(&facts, t0 + 61_000);
        let t = l.task(&ids[0]).unwrap();
        assert_eq!(t.state, TaskState::Verified, "{:?}", t.history);
        assert!(t.why.contains("login"), "{}", t.why);
        assert_eq!(l.agendas[0].state, AgendaState::Done);
        // One task: the watch already told it; no agenda note.
        assert!(l.news(t0 + 200_000).is_empty());
    }

    #[test]
    fn a_killed_session_is_stalled_and_told_once_then_reminded() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(2, now);
        let t0 = now + 1000;
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", t0), live: here(SessionStatus::Working), ..Default::default() });
        facts.insert(ids[1].clone(), Facts { queue: delivered("t2", t0), live: here(SessionStatus::Working), ..Default::default() });
        l.step(&facts, t0);
        // t2 is killed.
        facts.insert(ids[1].clone(), Facts { queue: delivered("t2", t0), live: Some(Live::Gone), ..Default::default() });
        l.step(&facts, t0 + 5_000);
        let t = l.task(&ids[1]).unwrap();
        assert_eq!(t.state, TaskState::Stalled);
        assert!(t.why.contains("vanished"), "{}", t.why);
        // Not told within the grace, told after it, once.
        assert!(l.news(t0 + 10_000).is_empty());
        let n = l.news(t0 + 5_000 + GRACE_TROUBLE_MS);
        assert_eq!(n.len(), 1);
        assert!(n[0].msg.starts_with(&format!("[agenda] {agenda}")), "{}", n[0].msg);
        assert!(n[0].msg.contains("stalled") && n[0].msg.contains("tower agenda requeue"), "{}", n[0].msg);
        assert!(l.news(t0 + 5_000 + GRACE_TROUBLE_MS + 1).is_empty());
        // The same facts again: no new move, no new note.
        l.step(&facts, t0 + 100_000);
        assert!(l.news(t0 + 100_000 + GRACE_TROUBLE_MS).is_empty());
        // Hours later, still unfinished: a reminder, at most MAX_REMINDERS times.
        let mut at = t0 + 100_000;
        let mut reminders = 0;
        for _ in 0..6 {
            at += REMIND_MS;
            reminders += l.news(at).len();
        }
        assert_eq!(reminders, MAX_REMINDERS as usize);
        // Survives a restart as it is.
        let path = std::env::temp_dir().join(format!("tower-agenda-stall-{}.json", std::process::id()));
        l.save_to(&path).unwrap();
        let back = Ledger::load_from(&path);
        assert_eq!(back.task(&ids[1]).unwrap().state, TaskState::Stalled);
        assert!(back.radar_note().unwrap().contains(&format!("{} stalled", ids[1])));
        let _ = std::fs::remove_file(&path);
    }

    /// Not sent because the user had told its session themselves: dropped, saying so.
    #[test]
    fn an_instruction_the_user_already_gave_is_dropped_with_their_words() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: QueueFact::Covered { said: "merged on dev".into() }, ..Default::default() });
        l.step(&facts, now + 1);
        let t = l.task(&ids[0]).unwrap();
        assert_eq!(t.state, TaskState::Abandoned);
        assert_eq!(t.why, "not sent: the user had told the session themselves (\"merged on dev\")");
    }

    #[test]
    fn exited_parked_cancelled_and_unknown_are_never_silent() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(4, now);
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: Some(Live::Exited), ..Default::default() });
        facts.insert(ids[1].clone(), Facts { queue: QueueFact::Waiting { session: "t2".into(), parked: Some("gone".into()), start: false }, ..Default::default() });
        facts.insert(ids[2].clone(), Facts { queue: QueueFact::Cancelled, ..Default::default() });
        facts.insert(ids[3].clone(), Facts { queue: QueueFact::Unknown, ..Default::default() });
        l.step(&facts, now + 1);
        let st = |i: usize, l: &Ledger| l.task(&ids[i]).unwrap().state;
        assert_eq!((st(0, &l), st(1, &l), st(2, &l), st(3, &l)), (TaskState::Stalled, TaskState::Stalled, TaskState::Abandoned, TaskState::Queued));
        assert!(l.task(&ids[0]).unwrap().why.contains("exited"));
        l.step(&facts, now + UNKNOWN_MS);
        assert_eq!(st(3, &l), TaskState::Stalled);
        assert!(l.task(&ids[3]).unwrap().why.contains("unaccounted"));
        // The parked one is retargeted: it waits again.
        facts.insert(ids[1].clone(), Facts { queue: QueueFact::Waiting { session: "t5".into(), parked: None, start: false }, ..Default::default() });
        l.step(&facts, now + UNKNOWN_MS + 1);
        assert_eq!(st(1, &l), TaskState::Queued);
    }

    #[test]
    fn a_session_that_never_takes_it_is_sent_again_once_then_stalled() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        let not_taken = QueueFact::Delivered { session: "t1".into(), at_ms: now, turn_before: Some(3), taken: false, finished: false, next_ms: None };
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: not_taken.clone(), live: here(SessionStatus::Idle), ..Default::default() });
        assert!(l.step(&facts, now + 60_000).is_empty());
        let acts = l.step(&facts, now + REPROMPT_MS);
        assert_eq!(acts.len(), 1);
        let Action::Reprompt { session, .. } = &acts[0];
        assert_eq!(session, "t1");
        // The daemon queues it again.
        l.requeue(&ids[0], 99, "", now + REPROMPT_MS);
        l.task_mut(&ids[0]).unwrap().reprompts = 1;
        let again = QueueFact::Delivered { session: "t1".into(), at_ms: now + REPROMPT_MS, turn_before: Some(3), taken: false, finished: false, next_ms: None };
        facts.insert(ids[0].clone(), Facts { queue: again, live: here(SessionStatus::Idle), ..Default::default() });
        assert!(l.step(&facts, now + 2 * REPROMPT_MS + 1).is_empty());
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Stalled);
    }

    #[test]
    fn working_without_progress_stalls_and_a_moving_screen_counts() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Working), screen: Some(1), ..Default::default() });
        l.step(&facts, now);
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Working), screen: Some(2), ..Default::default() });
        l.step(&facts, now + STALL_MS - 1000);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Running);
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Working), screen: Some(2), ..Default::default() });
        l.step(&facts, now + 2 * STALL_MS);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Stalled);
        // Signs of life again: running.
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Working), screen: Some(3), ..Default::default() });
        l.step(&facts, now + 2 * STALL_MS + 1);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Running);
    }

    /// a772.1 and a773.1 (2026-11-19): t12w ended its turn on A (checked by
    /// that turn's end), B went in two seconds later, and the brain's
    /// `tower job done t12w` about A came after: it settled B.
    #[test]
    fn a_job_done_settles_the_task_its_turn_ended_on_not_a_newer_one() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(3, now);
        let (a, b, c) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
        let to = |l: &mut Ledger, id: &str, at: u64| {
            l.task_mut(id).unwrap().apply(TaskEv::Delivered { session: "t12w".into(), name: "m5pro".into(), created_ms: None, space: None, at_ms: at, fresh: false }, at).unwrap();
        };
        to(&mut l, &a, now);
        l.task_mut(&a).unwrap().apply(TaskEv::Claimed { said: "Merged into main and installed.".into() }, now + 600_000).unwrap();
        l.task_mut(&a).unwrap().apply(TaskEv::Verify { how: "its last message says \"merged\"".into() }, now + 600_000).unwrap();
        to(&mut l, &b, now + 602_000);
        assert_eq!(l.task(&b).unwrap().state, TaskState::Running);
        // The brain's word on A's turn: A it is (settled already: as it is), and B runs on.
        assert_eq!(l.judged_task("t12w", now + 609_000), Some((a.clone(), true)));
        assert_eq!(l.judged("t12w", true, "Plan-card bug fixed and installed", now + 609_000), Some(a.clone()));
        assert_eq!(l.task(&b).unwrap().state, TaskState::Running, "the newer task isn't finished by it");
        assert!(!l.task(&a).unwrap().why.contains("Plan-card"), "A's own check stays");
        // A claimed, not checked yet, when B goes in: the verdict checks A.
        to(&mut l, &c, now + 700_000);
        l.task_mut(&c).unwrap().apply(TaskEv::Claimed { said: "Done.".into() }, now + 800_000).unwrap();
        // (B, delivered before C's turn ended, is what C's session was on before: still running.)
        let mut l2 = l.clone();
        assert_eq!(l2.judged("t12w", true, "done", now + 801_000), Some(c.clone()));
        assert_eq!((l2.task(&c).unwrap().state, l2.task(&b).unwrap().state), (TaskState::Verified, TaskState::Running));
        // B's own turn ends: then a verdict is B's.
        l.task_mut(&b).unwrap().apply(TaskEv::Claimed { said: "The planner opens in a tab.".into() }, now + 900_000).unwrap();
        l.task_mut(&c).unwrap().apply(TaskEv::Verify { how: "checked".into() }, now + 900_000).unwrap();
        assert_eq!(l.judged("t12w", true, "planner tab done", now + 901_000), Some(b.clone()));
        assert_eq!(l.task(&b).unwrap().state, TaskState::Verified);
        // A's request had only A: its turn's end settled it, and the request with it (a781.2 and
        // a783.2, 2026-11-19). The verdict is still A's, and B, of another request, runs on.
        let mut l = Ledger::default();
        let reg = |l: &mut Ledger, agenda: &str, queue_id: u64| {
            let tag = Tag { agenda: Some(agenda.into()), title: format!("task {queue_id}"), ..Default::default() };
            l.register(&Reg { queue_id, session: "t12w".into(), name: "m5pro".into(), text: format!("do {queue_id}"), tag, session_space: None }, &Heard::default(), now).unwrap().task
        };
        let ra = l.open("Fix the ready check", "", "user", 0, &["M5 Pro".to_string()], now);
        let rb = l.open("Remap p6's PR 3", "", "user", 0, &["M5 Pro".to_string()], now);
        let (a, b) = (reg(&mut l, &ra, 3238), reg(&mut l, &rb, 3244));
        let went = |l: &mut Ledger, id: &str, at: u64| {
            l.apply(id, TaskEv::Delivered { session: "t12w".into(), name: "m5pro".into(), created_ms: None, space: None, at_ms: at, fresh: false }, at).unwrap();
        };
        went(&mut l, &a, now);
        l.apply(&a, TaskEv::Claimed { said: "Merged and installed: a space is ready only when nothing is open.".into() }, now + 500_000).unwrap();
        l.apply(&a, TaskEv::Verify { how: "its last message says \"ready\"".into() }, now + 500_000).unwrap();
        assert!(!l.agendas.iter().find(|x| x.id == ra).unwrap().live(), "A's request is done with it");
        went(&mut l, &b, now + 501_000);
        assert_eq!(l.judged_task("t12w", now + 509_000), Some((a.clone(), true)));
        assert_eq!(l.judged("t12w", true, "Ready check fixed", now + 509_000), Some(a.clone()));
        assert_eq!(l.task(&b).unwrap().state, TaskState::Running, "the newer task of another request isn't finished by it");
        // a835.16's turn ended and its check verified it; the queue typed in the next one, a852.2
        // (moved there from a835.20 with `tower agenda move`), and the verdict came 4 s later, before
        // the ledger saw it go in. The verdict is a835.16's; a852.2 isn't settled by it.
        let mut l = Ledger::default();
        let first = l.open("goal requests", "", "user", 0, &["M5 Pro".to_string()], now);
        let other = l.open("the PR words", "", "user", 0, &["M5 Pro".to_string()], now);
        let (done, next) = (reg(&mut l, &first, 3546), reg(&mut l, &other, 3565));
        let (next, _) = l.move_task(&next, "new", now + 1).unwrap();
        assert_eq!(l.task(&next).unwrap().state, TaskState::Queued);
        went(&mut l, &done, now + 2);
        l.apply(&done, TaskEv::Claimed { said: "Merged into main and installed.".into() }, now + 400_000).unwrap();
        l.apply(&done, TaskEv::Verify { how: "its last message says \"merged\"".into() }, now + 400_000).unwrap();
        assert_eq!(l.judged_task("t12w", now + 404_000), Some((done.clone(), true)));
        assert_eq!(l.judged("t12w", true, "Goal-requests now widen only the space the user asked in", now + 404_000), Some(done.clone()));
        assert_eq!(l.task(&next).unwrap().state, TaskState::Queued, "still to be worked on, moved or not");
        // Once the ledger sees it go in (by its new id, from its queue id), it runs; its own turn's end is what settles it.
        let facts: BTreeMap<String, Facts> = [(next.clone(), Facts { queue: QueueFact::Delivered { session: "t12w".into(), at_ms: now + 401_000, turn_before: Some(3), taken: true, finished: false, next_ms: None }, ..Default::default() })].into();
        l.step(&facts, now + 405_000);
        assert_eq!(l.task(&next).unwrap().state, TaskState::Running, "{:?}", l.task(&next).unwrap().history);
        assert_eq!(l.judged_task("t12w", now + 406_000), Some((done.clone(), true)), "it went in after that turn ended");
        l.apply(&next, TaskEv::Claimed { said: "Fixed and installed.".into() }, now + 700_000).unwrap();
        assert_eq!(l.judged("t12w", true, "fixed", now + 701_000), Some(next.clone()));
        assert_eq!(l.task(&next).unwrap().state, TaskState::Verified);
        // No turn ended lately: the newest unfinished task, as before.
        let (mut old, _, ids) = ledger_with(1, now);
        to(&mut old, &ids[0], now);
        assert_eq!(old.judged("t12w", false, "it didn't work", now + 5_000), Some(ids[0].clone()));
        assert_eq!(old.task(&ids[0]).unwrap().state, TaskState::Failed);
    }

    /// a1244/a1245 (2026-11-26): a session with a plan's long task and a
    /// short FYI note open at once. Twice `tower job done` about the FYI's
    /// turn settled the plan task instead, so the plan read all done.
    #[test]
    fn a_job_done_settles_the_task_whose_turn_answered_last_of_two_open_on_one_session() {
        let now = 9_000_000_000;
        let to = |l: &mut Ledger, id: &str, at: u64| {
            l.task_mut(id).unwrap().apply(TaskEv::Delivered { session: "t25c".into(), name: "mediaroom".into(), created_ms: None, space: None, at_ms: at, fresh: false }, at).unwrap();
        };
        // 1) The plan task ended its turn (claimed, not checked yet); the FYI went in and its
        // own turn's end checked it; then the brain's word on that FYI turn.
        let (mut l, _, ids) = ledger_with(2, now);
        let (plan, fyi) = (ids[0].clone(), ids[1].clone());
        to(&mut l, &plan, now);
        l.task_mut(&plan).unwrap().apply(TaskEv::Claimed { said: "PR 1 is open; waiting for its review.".into() }, now + 2_852_000).unwrap();
        to(&mut l, &fyi, now + 2_865_000);
        l.task_mut(&fyi).unwrap().apply(TaskEv::Claimed { said: "Noted: Zendesk sign-in passed.".into() }, now + 2_887_000).unwrap();
        l.task_mut(&fyi).unwrap().apply(TaskEv::Verify { how: "its last message says \"passed\"".into() }, now + 2_887_000).unwrap();
        assert_eq!(l.judged_task("t25c", now + 2_898_000), Some((fyi.clone(), true)));
        let j = l.judged_how("t25c", true, "Took the Zendesk sign-in note", now + 2_898_000).unwrap();
        assert_eq!((j.task.as_str(), j.already.as_deref()), (fyi.as_str(), Some("verified")), "the FYI's turn, settled already: nothing changes");
        assert_eq!(j.still_open, [format!("{plan} ({})", l.task(&plan).unwrap().title)], "it says what it left open");
        assert_eq!(l.task(&plan).unwrap().state, TaskState::DoneClaimed, "the plan task is not verified by a word about the FYI");
        // Its own word later: the plan task's turn is the last to answer then.
        l.task_mut(&plan).unwrap().apply(TaskEv::Claimed { said: "PR 1 reviewed and merged.".into() }, now + 3_500_000).unwrap();
        assert_eq!(l.judged("t25c", true, "PR 1 merged", now + 3_510_000), Some(plan.clone()));
        assert_eq!(l.task(&plan).unwrap().state, TaskState::Verified);

        // 2) The FYI's turn ended on a question (blocked); the older plan note went in 1.5 s
        // later; the brain's word on the FYI's turn came 3 s after that.
        let (mut l, _, ids) = ledger_with(2, now);
        let (heads_up, fyi) = (ids[0].clone(), ids[1].clone());
        to(&mut l, &fyi, now);
        l.task_mut(&fyi).unwrap().apply(TaskEv::Blocked { question: "PR 3 is waiting for its re-review and your merge.".into() }, now + 14_000).unwrap();
        to(&mut l, &heads_up, now + 15_700);
        l.task_mut(&fyi).unwrap().apply(TaskEv::Working, now + 16_000).unwrap();
        let j = l.judged_how("t25c", true, "Took the Zendesk sign-in note", now + 17_000).unwrap();
        assert_eq!((j.task.as_str(), j.already.as_deref()), (fyi.as_str(), None));
        assert_eq!((l.task(&fyi).unwrap().state, l.task(&heads_up).unwrap().state), (TaskState::Verified, TaskState::Running), "the one that just went in runs on");
        assert!(l.task(&fyi).unwrap().why.contains("Zendesk sign-in note"));
    }

    #[test]
    fn blocked_failed_and_unclear_claims() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(3, now);
        let mut facts = BTreeMap::new();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Blocked), question: Some("Which database?".into()), ..Default::default() });
        facts.insert(ids[1].clone(), Facts { queue: delivered("t2", now), live: here(SessionStatus::Idle), hook: hook_said("I couldn't reach the staging server, so nothing changed.", now + 9000), ..Default::default() });
        facts.insert(ids[2].clone(), Facts { queue: delivered("t3", now), live: here(SessionStatus::Idle), hook: hook_said("Here is what I found about the weather.", now + 9000), ..Default::default() });
        l.step(&facts, now + 10_000);
        let t = |i: usize| l.task(&ids[i]).unwrap().clone();
        assert_eq!((t(0).state, t(0).question.as_str()), (TaskState::Blocked, "Which database?"));
        assert_eq!(t(1).state, TaskState::Failed);
        assert_eq!(t(2).state, TaskState::DoneClaimed);
        // The brain checks the claim: `tower job done t3`.
        assert_eq!(l.judged("t3", true, "it did", now + 20_000), Some(ids[2].clone()));
        assert_eq!(l.task(&ids[2]).unwrap().state, TaskState::Verified);
        // A failed turn (StopFailure) fails it whatever it says.
        let (mut l2, _, ids2) = ledger_with(1, now);
        let mut h = hook_said("Fixed the login bug.", now + 5000).unwrap();
        h.event = "stop-failed".into();
        let mut f2 = BTreeMap::new();
        f2.insert(ids2[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Idle), hook: Some(h), ..Default::default() });
        l2.step(&f2, now + 6000);
        assert_eq!(l2.task(&ids2[0]).unwrap().state, TaskState::Failed);
    }

    #[test]
    fn close_refuses_unfinished_unless_forced_and_abandon_cancels_waiting() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(2, now);
        let err = l.close(&agenda, false, "", now).unwrap_err().to_string();
        assert!(err.contains(&ids[0]) && err.contains("--force"), "{err}");
        let (dropped, cancel) = l.close(&agenda, true, "the user is happy", now).unwrap();
        assert_eq!(dropped.len(), 2);
        assert_eq!(cancel, vec![10, 11]);
        assert_eq!(l.agendas[0].state, AgendaState::Closed);
        let (mut l, agenda, ids) = ledger_with(2, now);
        let (dropped, _) = l.abandon(&ids[1], "not needed", now).unwrap();
        assert_eq!(dropped, vec![ids[1].clone()]);
        assert_eq!(l.agenda(&agenda).unwrap().state, AgendaState::Open);
        l.abandon(&agenda, "", now).unwrap();
        assert_eq!(l.agenda(&agenda).unwrap().state, AgendaState::Abandoned);
        assert!(l.radar_note().is_none());
        assert!(l.resolve("1").is_ok() && l.resolve("#1").is_ok() && l.resolve("a9").is_err());
    }

    #[test]
    fn an_agenda_of_several_tasks_says_when_it_is_all_done() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(2, now);
        for id in &ids {
            l.apply(id, TaskEv::Verify { how: "by hand".into() }, now).unwrap();
        }
        assert_eq!(l.agenda(&agenda).unwrap().state, AgendaState::Done);
        let n = l.news(now + 1);
        assert_eq!(n.len(), 1);
        assert!(n[0].msg.contains("is done"), "{}", n[0].msg);
        assert!(l.news(now + 2).is_empty());
        // A follow-up reopens it.
        l.requeue(&ids[0], 77, "one more thing", now + 3);
        assert_eq!(l.agenda(&agenda).unwrap().state, AgendaState::Open);
    }

    #[test]
    fn nothing_is_sent_again_into_a_terminal_that_only_has_the_address() {
        // The task went to the terminal made at 7; the one at its address now was made at 9.
        let why = another_terminal("t5", Some(7), Some(9)).unwrap();
        assert_eq!(why, "t5 is another terminal now than the one the task was given to");
        assert_eq!(another_terminal("t5", Some(7), Some(7)), None, "the same terminal");
        // Nothing to tell them apart by (an older task, a look that didn't say): as before.
        assert_eq!((another_terminal("t5", None, Some(9)), another_terminal("t5", Some(7), None)), (None, None));
        // A retry that isn't sent counts as tried: the failure is the user's to decide, not sent anywhere.
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        l.apply(&ids[0], TaskEv::Fail { why: "the tests fail".into() }, now).unwrap();
        assert!(matches!(&l.failures(true, now + 1)[..], [FailedTask::Retry { .. }]));
        l.retry_unsent(&ids[0], &why);
        assert!(matches!(&l.failures(true, now + 2)[..], [FailedTask::Decide { why, .. }] if why.contains("another terminal now")));
    }

    #[test]
    fn a_task_that_fails_is_tried_once_more_and_then_is_the_users() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        l.task_mut(&ids[0]).unwrap().space = Some("Shop".into());
        assert!(l.failures(true, now).is_empty(), "nothing failed");
        l.apply(&ids[0], TaskEv::Fail { why: "it says it couldn't: the tests fail".into() }, now).unwrap();
        // While the tower tells everything, the brain hears of it and asks the user, as before.
        assert!(l.failures(false, now).is_empty());
        // One that failed long ago (before a restart, under an older tower) is left as it is.
        assert!(l.failures(true, now + AUTO_RETRY_MS + 1).is_empty());
        // At a quiet level the tower sends it once more by itself.
        let f = l.failures(true, now + 5);
        assert!(matches!(&f[..], [FailedTask::Retry { task, session, why, .. }] if task == &ids[0] && session == "t1" && why.contains("the tests fail")), "{f:?}");
        l.requeue(&ids[0], 50, "", now + 1);
        let t = l.task(&ids[0]).unwrap();
        assert_eq!((t.state, t.retries, t.retried_ms, t.raised), (TaskState::Queued, 1, now + 1, false));
        assert!(l.failures(true, now + 1).is_empty(), "it is on its way again");
        // The brain's word on the try before comes late (`tower job failed`): it doesn't fail the new try.
        let late = act(&mut l, &Cmd { action: "judge".into(), session: "t1".into(), ok: false, text: "the tests fail".into(), ..Default::default() }, &Heard::default(), now + 30_000).unwrap();
        assert_eq!((late.value["retried"].as_str(), late.value["task"].is_null(), late.changed), (Some(ids[0].as_str()), true, false));
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Queued);
        // It fails again: the user's to decide, at every level, once.
        l.apply(&ids[0], TaskEv::Fail { why: "its turn failed: rate limit".into() }, now + 2).unwrap();
        assert!(l.retrying("t1", now + 3).is_none());
        for retry in [true, false] {
            let f = l.failures(retry, now + 2);
            assert!(matches!(&f[..], [FailedTask::Decide { task, space, why, .. }] if task == &ids[0] && space.as_deref() == Some("Shop") && why.contains("rate limit")), "{f:?}");
        }
        assert!(l.failed_twice().is_empty());
        l.decided(&ids[0], true, now + 3);
        assert!(l.failures(true, now + 3).is_empty() && l.failed_twice() == ids);
        assert!(l.news(now + 3 + GRACE_TROUBLE_MS).is_empty(), "the brain isn't told the failure again: the decision says it");
        // The user says try again: a new try, and the decision about the old failure is over.
        l.requeue(&ids[0], 51, "", now + 4);
        let t = l.task(&ids[0]).unwrap();
        assert_eq!((t.state, t.retries, t.raised), (TaskState::Queued, 2, false));
        assert!(l.failed_twice().is_empty());
        // A retry that can't be sent (its session is gone) counts as tried.
        let (mut l, _, ids) = ledger_with(1, now);
        l.apply(&ids[0], TaskEv::Fail { why: "it says it couldn't".into() }, now).unwrap();
        l.retry_unsent(&ids[0], "t1 has ended");
        assert!(matches!(&l.failures(true, now)[..], [FailedTask::Decide { why, .. }] if why.contains("couldn't be sent again: t1 has ended")));
        // Kept across a restart, and absent from a task that never failed.
        l.decided(&ids[0], false, now);
        let back: Ledger = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!((back.task(&ids[0]).unwrap().retries, back.task(&ids[0]).unwrap().raised), (1, true));
        let fresh = serde_json::to_string(&Task::default()).unwrap();
        assert!(!fresh.contains("retries") && !fresh.contains("retried_ms") && !fresh.contains("raised"), "{fresh}");
    }

    #[test]
    fn a_session_is_at_work_while_its_task_is_open_or_just_ended() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(2, now);
        assert_eq!(l.at_work_on("t1", now, 60_000).map(|t| t.id.as_str()), Some(ids[0].as_str()), "handed out, not through its turn");
        assert!(l.at_work_on("t9", now, 60_000).is_none() && l.at_work_on("", now, 60_000).is_none());
        l.apply(&ids[0], TaskEv::Verify { how: "checked".into() }, now + 1_000).unwrap();
        assert!(l.at_work_on("t1", now + 2_000, 60_000).is_some(), "its turn ended a moment ago");
        assert!(l.at_work_on("t1", now + 120_000, 60_000).is_none(), "long done: nothing was asked of it lately");
        assert!(l.at_work_on("t2", now + 120_000, 60_000).is_some());
    }

    #[test]
    fn judging_last_messages() {
        let asked = ["Fix the failing login test in the api and make sure the suite passes"];
        assert!(matches!(judge(&asked, "Fixed the login test: the fixture used an expired token. The suite passes now."), Verdict::Done(_)));
        assert!(matches!(judge(&asked, "I couldn't run the suite: the database container won't start."), Verdict::Failed(_)));
        assert!(matches!(judge(&asked, "Done."), Verdict::Unclear(_)));
        assert!(matches!(judge(&asked, "I looked around the repository."), Verdict::Unclear(_)));
        assert!(matches!(judge(&asked, ""), Verdict::Unclear(_)));
        assert!(matches!(judge(&["update the docs"], "Updated the docs ✅"), Verdict::Done(_)));
        // Waiting for instructions is a question, unless that is what it was told to do.
        assert!(matches!(judge(&asked, "I'm waiting for your instructions."), Verdict::Asks(_)));
        let wait = ["First task: read CLAUDE.md and README.md, then wait for your instructions"];
        assert!(!matches!(judge(&wait, "I've read CLAUDE.md and README.md. I'm on dev and waiting for your instructions."), Verdict::Asks(_)));
        assert!(matches!(judge(&wait, "Read both. Please merge PR #12 first."), Verdict::Asks(_)), "a real wait still is one");
        // Seen live: a background job "will create" the file; and a file name holding "DONE".
        let web = ["Run the shell command: sleep 240 && echo ok > DONE-web.txt . When finished, reply with one sentence saying you created DONE-web.txt."];
        assert!(matches!(
            judge(&web, "The background job is running and will create `DONE-web.txt` in the working directory once its 240-second sleep finishes. I'll confirm it when the completion notice arrives."),
            Verdict::Unclear(_)
        ));
        assert!(matches!(judge(&web, "Wrote DONE-web.txt after the sleep finished."), Verdict::Done(_)));
        // Too terse to tell against a long instruction: someone checks.
        assert!(matches!(judge(&web, "Wrote DONE-web.txt"), Verdict::Unclear(_)));
        assert!(matches!(judge(&["write the report"], "See DONE-report.md for the outline."), Verdict::Unclear(_)));
        assert!(matches!(judge(&web, "I created DONE-web.txt containing ok."), Verdict::Done(_)));
        // Seen live: "working directory" is no claim, so a message that says it couldn't is a failure.
        assert!(matches!(
            judge(&web, "I couldn't create DONE-web.txt in the foreground. The shell blocks sleep 200 in the working directory."),
            Verdict::Failed(_)
        ));
        assert!(matches!(judge(&web, "DONE-web.txt exists in the working directory and contains ok; the sleep finished."), Verdict::Done(_)));
    }

    #[test]
    fn a_turn_superseded_by_the_next_instruction_is_claimed_not_lost() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(1, now);
        let mut facts = BTreeMap::new();
        let q = QueueFact::Delivered { session: "t1".into(), at_ms: now, turn_before: Some(3), taken: true, finished: true, next_ms: Some(now + 50_000) };
        // The hook's last words are the next turn's.
        facts.insert(ids[0].clone(), Facts { queue: q, live: here(SessionStatus::Working), hook: hook_said("Next thing done.", now + 90_000), ..Default::default() });
        l.step(&facts, now + 100_000);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::DoneClaimed);
    }

    #[test]
    fn commands_work_on_a_ledger_and_the_wire_keeps_them() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(2, now);
        let heard = Heard::default();
        let cmd = |action: &str, target: &str| Cmd { action: action.into(), target: target.into(), ..Default::default() };
        let v = act(&mut l, &cmd("list", ""), &heard, now).unwrap().value;
        assert_eq!(v["agendas"].as_array().unwrap().len(), 1);
        let v = act(&mut l, &cmd("tasks", ""), &heard, now).unwrap().value;
        assert_eq!(v["tasks"].as_array().unwrap().len(), 2);
        let v = act(&mut l, &cmd("show", &ids[1]), &heard, now).unwrap().value;
        assert_eq!((v["agenda"]["id"].as_str(), v["task"].as_str()), (Some(agenda.as_str()), Some(ids[1].as_str())));
        let a = act(&mut l, &Cmd { text: "it works, I tried it".into(), ..cmd("verify", &ids[0]) }, &heard, now).unwrap();
        assert!(a.changed);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Verified);
        assert!(act(&mut l, &cmd("verify", &ids[0]), &heard, now).is_err());
        let a = act(&mut l, &Cmd { text: "not needed".into(), ..cmd("abandon", &ids[1]) }, &heard, now).unwrap();
        assert_eq!(a.cancel, vec![11]);
        assert_eq!(l.agenda(&agenda).unwrap().state, AgendaState::Done);
        // A new agenda from the user's latest request, or from words given.
        let recent = Heard { text: "ship the release".into(), at_ms: now - 1000, space: None };
        let v = act(&mut l, &cmd("open", ""), &recent, now).unwrap().value;
        assert_eq!(v["words"], "ship the release");
        let again = act(&mut l, &cmd("open", ""), &recent, now).unwrap().value;
        assert_eq!(again["id"], v["id"]);
        assert!(act(&mut l, &cmd("open", ""), &Heard::default(), now).is_err());
        assert!(act(&mut l, &cmd("nonsense", ""), &heard, now).is_err());
        // On the socket: the request's tag and the command's fields side by side.
        let req = crate::protocol::Request::Agenda { ledger: Cmd { force: true, ..cmd("close", "a1") } };
        let wire = serde_json::to_string(&req).unwrap();
        assert!(wire.contains("\"cmd\":\"agenda\"") && wire.contains("\"action\":\"close\""), "{wire}");
        let back: crate::protocol::Request = serde_json::from_str(&wire).unwrap();
        assert!(matches!(back, crate::protocol::Request::Agenda { ledger } if ledger.force && ledger.target == "a1"));
        // A queue request from an older client has no tag; one with a tag keeps it.
        let old: crate::protocol::Request = serde_json::from_str(r#"{"cmd":"queue","action":"add","session":"t1","text":"x"}"#).unwrap();
        assert!(matches!(old, crate::protocol::Request::Queue { tag: None, .. }));
        let tagged: crate::protocol::Request =
            serde_json::from_str(r#"{"cmd":"queue","action":"add","session":"t1","text":"x","tag":{"agenda":"a2","title":"t"}}"#).unwrap();
        assert!(matches!(tagged, crate::protocol::Request::Queue { tag: Some(Tag { agenda: Some(ref a), .. }), .. } if a == "a2"));
    }

    #[test]
    fn a_finished_request_gets_one_receipt() {
        let now = 1_000_000;
        let (mut l, id, tasks) = ledger_with(2, now);
        l.task_mut(&tasks[0]).unwrap().space = Some("Shop".into());
        let e = l.receipt(&id, now).unwrap_err().to_string();
        assert!(e.contains("isn't finished") && e.contains(&tasks[0]), "{e}");
        for t in &tasks {
            l.apply(t, TaskEv::Verify { how: "checked".into() }, now).unwrap();
        }
        let cmd = Cmd { action: "receipt".into(), target: tasks[1].clone(), ..Default::default() };
        let acted = act(&mut l, &cmd, &Heard::default(), now + 5).unwrap();
        assert_eq!((acted.value["agenda"].as_str(), acted.changed), (Some(id.as_str()), true), "by one of its tasks, too");
        assert_eq!(acted.value["spaces"], serde_json::json!(["Shop"]));
        assert_eq!(acted.value["asked"], true, "a request of the user's");
        assert_eq!(l.agenda(&id).unwrap().receipt_ms, Some(now + 5));
        assert!(l.receipt(&id, now + 9).unwrap_err().to_string().contains("has its receipt already"));
        // `tower job done` on a request's last open task says the request is done, until it has its receipt.
        let (mut j, jid, jtasks) = ledger_with(2, now);
        let judge = |l: &mut Ledger, session: &str| act(l, &Cmd { action: "judge".into(), session: session.into(), ok: true, ..Default::default() }, &Heard::default(), now).unwrap().value;
        let first = judge(&mut j, "t1");
        assert_eq!((first["task"].as_str(), first["agenda_done"].is_null()), (Some(jtasks[0].as_str()), true), "one task is still open");
        assert_eq!(judge(&mut j, "t2")["agenda_done"].as_str(), Some(jid.as_str()));
        // The tower had checked it by itself already: the brain's `tower job done` still hears the request is done.
        let again = judge(&mut j, "t2");
        assert_eq!((again["task"].is_null(), again["agenda_done"].as_str()), (true, Some(jid.as_str())));
        assert!(j.receipt_due("t2", now + RECEIPT_DUE_MS + 1, RECEIPT_DUE_MS).is_none(), "not for a request finished long ago");
        j.receipt(&jid, now).unwrap();
        assert!(judge(&mut j, "t2")["agenda_done"].is_null(), "it has its receipt");
        // Work the tower started on its own is no request of the user's.
        j.agenda_mut(&jid).unwrap().receipt_ms = None;
        j.agenda_mut(&jid).unwrap().origin = "tower".into();
        assert!(j.receipt_due("t2", now, RECEIPT_DUE_MS).is_none());
        assert!(!j.receipt(&jid, now).unwrap().2);
        assert!(l.receipt("a99", now).is_err());
        // Kept across a restart, and absent from an agenda that has none.
        let back: Ledger = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back.agenda(&id).unwrap().receipt_ms, Some(now + 5));
        assert!(!serde_json::to_string(&Agenda::default()).unwrap().contains("receipt_ms"));
    }

    #[test]
    fn forget_takes_a_finished_agenda_out_of_the_ledger_and_refuses_an_open_one() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(1, now);
        let forget = |l: &mut Ledger, target: &str| act(l, &Cmd { action: "forget".into(), target: target.into(), ..Default::default() }, &Heard::default(), now);
        let refused = forget(&mut l, &agenda).err().unwrap().to_string();
        assert!(refused.contains("still has unfinished tasks") && refused.contains(&ids[0]), "{refused}");
        assert!(forget(&mut l, &ids[0]).err().unwrap().to_string().contains("not a task"));
        act(&mut l, &Cmd { action: "close".into(), target: agenda.clone(), force: true, ..Default::default() }, &Heard::default(), now).unwrap();
        let done = forget(&mut l, &agenda).unwrap();
        assert_eq!((done.value["forgotten"].as_str(), done.changed), (Some(agenda.as_str()), true));
        assert!(l.agenda(&agenda).is_none() && l.agendas.is_empty());
        assert!(forget(&mut l, &agenda).is_err(), "gone");
    }

    #[test]
    fn what_a_session_is_on_for_the_user_is_a_request_of_theirs() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(1, now);
        l.apply(&ids[0], TaskEv::Delivered { session: "t1".into(), name: "api".into(), created_ms: None, space: Some("B2C".into()), at_ms: now, fresh: false }, now).unwrap();
        let any = |_: &str| true;
        assert_eq!(l.unfinished_users_on("t1").map(|t| t.instruction.as_str()), Some("task number 0: fix the login bug"));
        assert_eq!(l.latest_users_on("t1", any).map(|t| t.instruction.as_str()), Some("task number 0: fix the login bug"));
        // Handed out by the tower on its own (a message between sessions an older tower kept, too): not the user's.
        l.agenda_mut(&agenda).unwrap().origin = "tower".into();
        assert!(l.unfinished_users_on("t1").is_none() && l.latest_users_on("t1", any).is_none());
        assert!(l.unfinished_on("t1").is_some(), "it is still the session's task");
        // The user's again, but the text answers a question: `is_request` leaves it out.
        l.agenda_mut(&agenda).unwrap().origin = TERMINAL.into();
        assert!(l.latest_users_on("t1", |t| !t.starts_with("task number")).is_none());
    }

    #[test]
    fn digest_and_radar_lines_name_what_is_open() {
        let now = 9_000_000_000;
        let (mut l, agenda, ids) = ledger_with(2, now);
        l.apply(&ids[0], TaskEv::Delivered { session: "t1".into(), name: "api".into(), created_ms: None, space: Some("B2C".into()), at_ms: now, fresh: false }, now).unwrap();
        l.apply(&ids[0], TaskEv::Stall { why: "its session exited before it finished".into() }, now).unwrap();
        let lines = digest_lines(&l, Some("B2C"));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains(&agenda) && lines[0].contains("stalled"), "{}", lines[0]);
        assert!(digest_lines(&l, Some("Elsewhere")).is_empty());
        let r = l.radar_note().unwrap();
        assert!(r.starts_with("[agendas] unfinished: ") && r.contains(&format!("{} stalled", ids[0])) && r.contains("1 in progress"), "{r}");
        let text = render(l.agenda(&agenda).unwrap(), true);
        assert!(text.contains("asked: task number 0") && text.contains("stalled"), "{text}");
    }

    #[test]
    fn a_session_that_ends_on_an_unchecked_claim_is_stalled() {
        let now = 9_000_000_000;
        let (mut l, _, ids) = ledger_with(2, now);
        let mut facts = BTreeMap::new();
        let going = "The job is running in the background and will create the file once it finishes.";
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Idle), hook: hook_said(going, now + 9000), ..Default::default() });
        facts.insert(ids[1].clone(), Facts { queue: delivered("t2", now), live: here(SessionStatus::Idle), hook: hook_said("Fixed the login bug.", now + 9000), ..Default::default() });
        l.step(&facts, now + 10_000);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::DoneClaimed);
        // Both sessions are killed: the unchecked claim stalls, the verified task stays verified.
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: Some(Live::Gone), hook: hook_said(going, now + 9000), ..Default::default() });
        facts.insert(ids[1].clone(), Facts { queue: delivered("t2", now), live: Some(Live::Gone), ..Default::default() });
        l.step(&facts, now + 20_000);
        let t = l.task(&ids[0]).unwrap();
        assert_eq!(t.state, TaskState::Stalled);
        assert!(t.why.contains("still going"), "{}", t.why);
        assert_eq!(l.task(&ids[1]).unwrap().state, TaskState::Verified);
        // Its background job reports later, in a new turn: claimed again, and judged again.
        let (mut l, _, ids) = ledger_with(1, now);
        facts.clear();
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Idle), hook: hook_said(going, now + 9000), ..Default::default() });
        l.step(&facts, now + 10_000);
        facts.insert(ids[0].clone(), Facts { queue: delivered("t1", now), live: here(SessionStatus::Idle), hook: hook_said("The sleep finished and I created the login bug fix file.", now + 300_000), ..Default::default() });
        l.step(&facts, now + 301_000);
        assert_eq!(l.task(&ids[0]).unwrap().state, TaskState::Verified);
    }

    #[test]
    fn stems_are_rough_but_not_wrong() {
        assert_eq!(stem("notes"), "note");
        assert_eq!(stem("fixes"), "fix");
        assert_eq!(stem("tests"), "test");
        assert_eq!(stem("testing"), "test");
    }

    #[test]
    fn screens_hash_without_digits() {
        assert_eq!(screen_hash("Working (12s)"), screen_hash("Working (13s)"));
        assert_ne!(screen_hash("Working"), screen_hash("Reading file"));
    }

    /// What the user typed in a session's own terminal is their request
    /// there: an agenda of origin `terminal`, running at once; more typed
    /// while it is unfinished is more of it; what the tower hands that
    /// session is never part of it; its turn's end settles it; and no brain
    /// hears a word of it, whatever happens to it.
    #[test]
    fn work_typed_in_a_terminal_is_the_users_own_request() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let typed = |words: &str, at: u64| Typed {
            session: "t5".into(),
            name: "api".into(),
            created_ms: Some(1),
            space: Some("Shop".into()),
            words: words.into(),
            at_ms: at,
        };
        let r = l.typed(&typed("add rate limiting to the login endpoint", now), now);
        assert_eq!(r.how, "new");
        let a = l.agenda(&r.agenda).unwrap().clone();
        assert_eq!((a.origin.as_str(), a.words.as_str(), a.spaces.as_slice()), (TERMINAL, "add rate limiting to the login endpoint", &["Shop".to_string()][..]));
        let t = l.task(&r.task).unwrap().clone();
        assert_eq!((t.state, t.session.as_str(), t.space.as_deref(), t.queue_ids.len()), (TaskState::Running, "t5", Some("Shop"), 0));
        // "What's left?" and the space's mission have it.
        assert_eq!(l.requests_of("Shop", 0).open, 1);
        assert!(digest_lines(&l, None).iter().any(|line| line.contains("rate limiting")), "{:?}", digest_lines(&l, None));
        // It is no work the tower handed out (the idle check), and no receipt is owed for it.
        assert!(l.at_work_on("t5", now, 60_000).is_none());
        // More typed there while it is open: the same task.
        let more = l.typed(&typed("also log the rejected ones", now + 60_000), now + 60_000);
        assert_eq!((more.task.as_str(), more.how), (r.task.as_str(), "followup"));
        assert_eq!(l.task(&r.task).unwrap().followups, ["also log the rejected ones"]);
        // The brain hands the same session something: a task of its own, not more of the user's.
        let reg = Reg { queue_id: 7, session: "t5".into(), name: "api".into(), text: "update the API docs".into(), tag: Tag::default(), session_space: None };
        let theirs = l.register(&reg, &Heard::default(), now + 70_000).unwrap();
        assert_ne!(theirs.agenda, r.agenda);
        assert_eq!(l.agenda(&theirs.agenda).unwrap().origin, "tower");
        // Its turn ends with a message: done, with what it said (an unclear claim too: the user saw it).
        let facts = |said: &str, at: u64| {
            let mut m = BTreeMap::new();
            m.insert(r.task.clone(), Facts { live: here(SessionStatus::Done), hook: hook_said(said, at), ..Default::default() });
            m
        };
        l.step(&facts("Here is what I changed.", now + 120_000), now + 120_000);
        let t = l.task(&r.task).unwrap();
        assert_eq!((t.state, t.said.as_str()), (TaskState::Verified, "Here is what I changed."));
        assert_eq!(l.agenda(&r.agenda).unwrap().state, AgendaState::Done);
        assert!(l.receipt_due("t5", now + 121_000, RECEIPT_DUE_MS).is_none(), "the user saw it end there: nothing for the brain to report");
        // Done, failed, stalled or blocked: no note to any brain, ever; never sent again, never a decision.
        let next = l.typed(&typed("now deploy it", now + 200_000), now + 200_000);
        assert_eq!(next.how, "new", "the last one is settled: a new request");
        l.apply(&next.task, TaskEv::Fail { why: "the deploy key is missing".into() }, now + 210_000).unwrap();
        let later = now + 210_000 + REMIND_MS + GRACE_BLOCKED_MS;
        assert!(l.failures(true, now + 211_000).is_empty(), "not sent again by the tower");
        let notes = l.news(later);
        assert!(notes.iter().all(|n| !n.msg.contains("rate limiting") && !n.msg.contains("deploy it")), "{notes:?}");
        // The tower's own task there is still followed as before.
        assert!(l.unfinished_handed("t5").is_some_and(|t| t.id == theirs.task));
    }

    /// The words at a turn's end are about what that turn was about: one that
    /// was under way before the task went in settles nothing of it, whatever
    /// it says and however late its end is told.
    #[test]
    fn a_turn_that_began_before_a_task_says_nothing_about_it() {
        let now = 10_000_000;
        let words = "Paint the boat shed green, and hang the oars on the north wall.";
        let about = "Done: the boat shed's roof is fixed. Next I paint the boat shed green and hang the oars on the north wall.";
        let turn = |began: u64, said: &str, at: u64| Some(HookFact { prompt_ms: began, ..hook_said(said, at).unwrap() });
        for handed in [false, true] {
            let mut l = Ledger::default();
            let (task, queue) = if handed {
                let reg = Reg { queue_id: 7, session: "t5".into(), name: "shed".into(), text: words.into(), tag: Tag::default(), session_space: None };
                (l.register(&reg, &Heard::default(), now).unwrap().task, delivered("t5", now))
            } else {
                let t = Typed { session: "t5".into(), name: "shed".into(), created_ms: Some(1), space: None, words: words.into(), at_ms: now };
                (l.typed(&t, now).task, QueueFact::Unknown)
            };
            let mut look = |hook: Option<HookFact>, at: u64| {
                l.step(&[(task.clone(), Facts { queue: queue.clone(), live: here(SessionStatus::Idle), hook, ..Default::default() })].into(), at);
                let t = l.task(&task).unwrap();
                (t.state, t.said.clone())
            };
            assert_eq!(look(turn(now - 60_000, about, now + 300), now + 400), (TaskState::Running, String::new()), "handed {handed}: the turn before it");
            // Its own turn, begun a moment before the tower wrote down that it went in.
            let own = "Done: the boat shed is green, and the oars hang on the north wall.";
            assert_eq!(look(turn(now - 200, own, now + 90_000), now + 91_000), (TaskState::Verified, own.to_string()), "handed {handed}: its own");
        }
        // When the turn began isn't known (its hook was missed): the words count, as they did.
        let mut l = Ledger::default();
        let reg = Reg { queue_id: 7, session: "t5".into(), name: "shed".into(), text: words.into(), tag: Tag::default(), session_space: None };
        let task = l.register(&reg, &Heard::default(), now).unwrap().task;
        l.step(&[(task.clone(), Facts { queue: delivered("t5", now), live: here(SessionStatus::Idle), hook: turn(0, about, now + 90_000), ..Default::default() })].into(), now + 91_000);
        assert_eq!(l.task(&task).unwrap().state, TaskState::Verified);
    }

    fn oars(l: &mut Ledger, now: u64) -> String {
        let reg = Reg { queue_id: 7, session: "t5".into(), name: "shed".into(), text: "Paint the boat shed green, and hang the oars on the north wall.".into(), tag: Tag::default(), session_space: None };
        l.register(&reg, &Heard::default(), now).unwrap().task
    }

    /// The prompt hook of its own turn never came (the tower knows an older turn's start), but
    /// Herdr counted that turn: taken, and over.
    #[test]
    fn a_turn_whose_start_was_missed_still_says_how_it_went() {
        let now = 10_000_000;
        for (said, want) in [("Done: the boat shed is green, and the oars hang on the north wall.", TaskState::Verified), ("I couldn't paint the boat shed: there is no green paint left.", TaskState::Failed)] {
            let mut l = Ledger::default();
            let task = oars(&mut l, now);
            let queue = QueueFact::Delivered { session: "t5".into(), at_ms: now, turn_before: Some(3), taken: true, finished: true, next_ms: None };
            let hook = Some(HookFact { prompt_ms: now - 3_600_000, ..hook_said(said, now + 90_000).unwrap() });
            for at in [now + 91_000, now + 91_000 + NO_WORD_MS] {
                l.step(&[(task.clone(), Facts { queue: queue.clone(), live: here(SessionStatus::Idle), hook: hook.clone(), ..Default::default() })].into(), at);
            }
            let t = l.task(&task).unwrap();
            assert_eq!(t.state, want, "{}", t.why);
        }
    }

    /// Only the turn before it ended after it went in; the session never took it.
    #[test]
    fn an_instruction_never_taken_is_sent_again_though_the_turn_before_ended_after_it() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let task = oars(&mut l, now);
        let queue = QueueFact::Delivered { session: "t5".into(), at_ms: now, turn_before: Some(3), taken: false, finished: false, next_ms: None };
        let hook = Some(HookFact { prompt_ms: now - 60_000, ..hook_said("The roof is fixed.", now + 300).unwrap() });
        let mut acts = vec![];
        for at in [now + 400, now + NO_WORD_MS + 1_000, now + REPROMPT_MS + 1_000] {
            acts.extend(l.step(&[(task.clone(), Facts { queue: queue.clone(), live: here(SessionStatus::Idle), hook: hook.clone(), ..Default::default() })].into(), at));
        }
        let t = l.task(&task).unwrap();
        assert!(matches!(&acts[..], [Action::Reprompt { .. }]), "{:?} \"{}\"", t.state, t.said);
    }

    /// The queue calls a hand-over finished without a turn of its own, too: it was typed into the turn
    /// under way, or no count is known. What that turn ended with is still about something else.
    #[test]
    fn a_turn_nobody_counted_ticks_nothing_off() {
        let now = 10_000_000;
        for turn_before in [Some(4), None] {
            let mut l = Ledger::default();
            let task = oars(&mut l, now);
            let queue = QueueFact::Delivered { session: "t5".into(), at_ms: now, turn_before, taken: false, finished: true, next_ms: None };
            let hook = Some(HookFact { prompt_ms: now - 60_000, ..hook_said("Done: the jetty photos are uploaded.", now + 5_000).unwrap() });
            let mut acts = vec![];
            let mut at = |l: &mut Ledger, at: u64| acts.extend(l.step(&[(task.clone(), Facts { queue: queue.clone(), live: here(SessionStatus::Idle), hook: hook.clone(), ..Default::default() })].into(), at));
            at(&mut l, now + 6_000);
            let t = l.task(&task).unwrap();
            assert_eq!((t.state, t.said.as_str()), (TaskState::Running, ""), "{turn_before:?}");
            // (Two minutes from the first look.)
            at(&mut l, now + 6_000 + NO_WORD_MS);
            let t = l.task(&task).unwrap();
            assert!(t.state == TaskState::DoneClaimed && t.said.starts_with("(it finished"), "{turn_before:?}: its tower looks: {:?} {}", t.state, t.said);
            if turn_before.is_some() {
                // It went into that turn, as far as the queue can tell: not typed a second time.
                at(&mut l, now + REPROMPT_MS + 1_000);
                assert!(!acts.iter().any(|a| matches!(a, Action::Reprompt { .. })));
            }
        }
    }

    /// A session that is gone: what it said before it exited, its own turn's start missed.
    #[test]
    fn the_last_words_of_a_session_that_exited_count_when_its_turns_start_was_missed() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let task = oars(&mut l, now);
        let queue = QueueFact::Delivered { session: "t5".into(), at_ms: now, turn_before: Some(3), taken: true, finished: true, next_ms: None };
        let hook = Some(HookFact { prompt_ms: now - 3_600_000, ..hook_said("Done: the boat shed is green, and the oars hang on the north wall.", now + 90_000).unwrap() });
        l.step(&[(task.clone(), Facts { queue, live: Some(Live::Exited), hook, ..Default::default() })].into(), now + 91_000);
        let t = l.task(&task).unwrap();
        assert_eq!(t.state, TaskState::Verified, "{}", t.why);
    }

    /// The user asks a space's tower for something in its own terminal, and
    /// it hands that out to other sessions: the user saw none of those turns
    /// end. What was handed out is checked, sent again and told as anywhere
    /// else; only what they typed is theirs to have seen.
    #[test]
    fn what_is_handed_out_for_words_typed_in_a_terminal_is_checked_like_the_rest() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let t = Typed { session: "t1".into(), name: "harbour tower".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "get the boat list and the tide table in order".into(), at_ms: now };
        let mine = l.typed(&t, now);
        let hand = |l: &mut Ledger, id: u64, to: &str, text: &str| {
            let tag = Tag { agenda: Some(mine.agenda.clone()), space: Some("Harbour".into()), ..Default::default() };
            let r = l.register(&Reg { queue_id: id, session: to.into(), name: to.into(), text: text.into(), tag, session_space: None }, &Heard::default(), now + 1_000).unwrap();
            assert_eq!(r.agenda, mine.agenda);
            r.task
        };
        let boats = hand(&mut l, 11, "t2", "Sort the boat list by length and drop the sold ones.");
        let tides = hand(&mut l, 12, "t3", "Rebuild the tide table for January.");
        let at = now + 60_000;
        let facts: BTreeMap<String, Facts> = [
            (mine.task.clone(), Facts { live: here(SessionStatus::Done), hook: hook_said("Both are handed out.", at), ..Default::default() }),
            // A report on something else.
            (boats.clone(), Facts { queue: delivered("t2", now + 2_000), live: here(SessionStatus::Done), hook: hook_said("The jetty photos are uploaded.", at), ..Default::default() }),
            (tides.clone(), Facts { queue: delivered("t3", now + 2_000), live: here(SessionStatus::Done), hook: hook_said("I couldn't rebuild it: the station's file is empty.", at), ..Default::default() }),
        ]
        .into();
        l.step(&facts, at);
        let state = |l: &Ledger, id: &str| l.task(id).unwrap().state;
        assert_eq!(state(&l, &mine.task), TaskState::Verified, "what they typed: they saw it");
        assert_eq!(state(&l, &boats), TaskState::DoneClaimed, "{}", l.task(&boats).unwrap().why);
        assert_eq!(state(&l, &tides), TaskState::Failed);
        assert_eq!(l.agenda(&mine.agenda).unwrap().state, AgendaState::Open);
        // The one that failed is sent once more by the tower itself.
        assert!(matches!(&l.failures(true, at + 1_000)[..], [FailedTask::Retry { task, .. }] if *task == tides), "{:?}", l.failures(true, at + 1_000));
        // What the user types in such a session is a request of its own, not more of what was handed out.
        let theirs = l.typed(&Typed { session: "t2".into(), name: "t2".into(), created_ms: Some(1), space: None, words: "what does the winch cost".into(), at_ms: at }, at);
        assert_eq!((theirs.how, theirs.agenda == mine.agenda), ("new", false));
        // Both sessions are at work for the tower, the user's own terminal isn't.
        assert!(l.at_work_on("t2", at, 600_000).is_some() && l.at_work_on("t1", at, 600_000).is_none());
        // More for a session whose task waits is that task again.
        assert_eq!(l.unfinished_handed("t2").map(|t| t.id.as_str()), Some(boats.as_str()));
        // Its space's tower is asked to look, about what was handed out and nothing else.
        let notes = l.news(at + GRACE_CLAIM_MS + 1_000);
        let all: String = notes.iter().map(|n| n.msg.clone()).collect();
        assert!(all.contains(&format!("{boats} ")) && all.contains(&format!("{tides} ")) && !all.contains(&format!("{} \"", mine.task)), "{all}");
        // (In the space their sessions are in: `here` puts them there.)
        assert!(notes.len() == 1 && notes[0].space.as_deref() == Some("B2C"), "{notes:?}");
        assert!(l.news(at + GRACE_CLAIM_MS + 2_000).is_empty(), "once");
        // What the user typed there and it couldn't do: they read that in its window.
        let second = l.typed(&Typed { session: "t1".into(), name: "harbour tower".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "and order two new oars".into(), at_ms: at + 1_000 }, at + 1_000);
        l.apply(&second.task, TaskEv::Fail { why: "it says it couldn't: the shop is closed".into() }, at + 2_000).unwrap();
        assert!(l.failures(true, at + 3_000).iter().all(|f| !matches!(f, FailedTask::Retry { task, .. } if *task == second.task)));
        assert!(l.news(at + GRACE_TROUBLE_MS + GRACE_CLAIM_MS).iter().all(|n| !n.msg.contains(&second.task)), "{:?}", l.news(at));
        // All settled: the user was there for their own part; no note says it is all done.
        for id in [&boats, &tides] {
            l.apply(id, TaskEv::Verify { how: "checked by hand".into() }, at + 400_000).unwrap();
        }
        let a = l.agenda_mut(&mine.agenda).unwrap();
        a.settle(at + 400_000);
        assert_eq!(a.state, AgendaState::Done);
        // (What it hears then: `a_request_typed_in_a_window_gets_its_last_word_once`.)
    }

    /// The user types a request in a session's own window, and a tower hands
    /// parts of it to other sessions (`--agenda`): nobody sees those end. When
    /// all of it is settled, that tower hears so once, as for any request.
    #[test]
    fn a_request_typed_in_a_window_gets_its_last_word_once() {
        let now = 10_000_000;
        let nobody = |_: Option<&str>| false;
        let typed = |l: &mut Ledger, words: &str, at: u64| {
            l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: words.into(), at_ms: at }, at)
        };
        let hand = |l: &mut Ledger, agenda: &str, id: u64, text: &str, at: u64| {
            let tag = Tag { agenda: Some(agenda.into()), space: Some("Harbour".into()), ..Default::default() };
            l.register(&Reg { queue_id: id, session: format!("t{id}"), name: format!("s{id}"), text: text.into(), tag, session_space: None }, &Heard::default(), at).unwrap().task
        };
        let settle = |l: &mut Ledger, agenda: &str, task: &str, ev: TaskEv, at: u64| {
            l.apply(task, ev, at).unwrap();
            l.agenda_mut(agenda).unwrap().settle(at);
        };
        let done = || TaskEv::Verify { how: "checked".into() };
        let mut l = Ledger::default();
        let r = typed(&mut l, "get the boat list and the tide table in order", now);
        let (boats, tides) = (hand(&mut l, &r.agenda, 11, "Sort the boat list.", now + 1_000), hand(&mut l, &r.agenda, 12, "Rebuild the tide table.", now + 1_000));
        settle(&mut l, &r.agenda, &r.task, done(), now + 5_000);
        settle(&mut l, &r.agenda, &boats, done(), now + 60_000);
        assert!(l.news_while(now + 900_000, &nobody).is_empty(), "the tide table is still open");
        assert!(l.last_words(now + 900_000).is_empty());
        let end = now + 1_000_000;
        settle(&mut l, &r.agenda, &tides, done(), end);
        assert_eq!(l.last_words(end), [Some("Harbour".to_string())].into(), "its tower is asked about");
        assert!(l.news_while(end + LAST_WORD_MS - 1, &nobody).is_empty(), "more may be handed out in a moment");
        // The user talks with that tower: it waits, and isn't lost.
        for at in [end + LAST_WORD_MS, end + 20 * LAST_WORD_MS] {
            assert!(l.news_while(at, &|s| s == Some("Harbour")).is_empty(), "the user talks with the tower");
        }
        // They are at work in the window they typed it in: the same.
        let later = end + 21 * LAST_WORD_MS;
        let more = typed(&mut l, "what does the winch cost", later);
        assert!(l.news_while(later + LAST_WORD_MS - 1, &nobody).is_empty(), "they just typed there");
        let read = later + LAST_WORD_MS - 1;
        settle(&mut l, &more.agenda, &more.task, done(), read);
        assert!(l.news_while(read + LAST_WORD_MS - 1, &nobody).is_empty(), "its turn just ended: they read it");
        // Then once.
        let at = read + LAST_WORD_MS;
        let mut kept: Ledger = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        for l in [&mut l, &mut kept] {
            let notes = l.news_while(at, &nobody);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].msg.starts_with(&format!("[agenda] {}: what was handed out for it is done (2/2 verified): Sort the boat list", r.agenda)) && notes[0].msg.contains("The user asked: \"get the boat list and the tide table in order\". Tell them"), "{}", notes[0].msg);
            assert_eq!(notes[0].space.as_deref(), Some("Harbour"));
            // Not again, and its receipt can be given: once.
            assert!(l.news_while(at + 1_000, &nobody).is_empty() && l.last_words(at + 1_000).is_empty());
            assert!(l.news_while(at + 100 * LAST_WORD_MS, &nobody).is_empty(), "never twice");
            assert!(l.receipt(&r.agenda, at + 100 * LAST_WORD_MS).is_ok_and(|(_, _, asked)| asked), "the user asked for it");
            assert!(l.receipt(&r.agenda, at + 101 * LAST_WORD_MS).is_err(), "one, while nothing new is done");
        }
    }

    #[test]
    fn what_was_only_typed_or_dropped_or_told_gets_no_last_word() {
        let (now, nobody) = (10_000_000, |_: Option<&str>| false);
        let late = now + 500 * LAST_WORD_MS;
        // `parts`: what was handed out for it, and how that ended; `then`: before the tower looks.
        let words = |parts: &[TaskEv], then: &dyn Fn(&mut Ledger, &str)| {
            let mut l = Ledger::default();
            let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
            for (i, ev) in parts.iter().enumerate() {
                let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
                let t = l.register(&Reg { queue_id: 20 + i as u64, session: "t9".into(), name: "s9".into(), text: format!("count pier {i}"), tag, session_space: None }, &Heard::default(), now).unwrap().task;
                l.apply(&t, ev.clone(), now + 1_000).unwrap();
            }
            l.apply(&r.task, TaskEv::Verify { how: "its turn ended".into() }, now + 2_000).unwrap();
            l.agenda_mut(&r.agenda).unwrap().settle(now + 2_000);
            then(&mut l, &r.agenda);
            l.news_while(late, &nobody).len()
        };
        let (done, gone) = (|| TaskEv::Verify { how: "checked".into() }, || TaskEv::Abandon { why: "not needed".into() });
        assert_eq!(words(&[], &|_, _| {}), 0, "answered there, in the turn they saw");
        assert_eq!(words(&[gone(), gone()], &|_, _| {}), 0, "all of it dropped");
        assert_eq!(words(&[done(), gone()], &|_, _| {}), 1);
        assert_eq!(words(&[done()], &|_, _| {}), 1, "one is enough: the user didn't see it end");
        assert_eq!(words(&[done()], &|l, a| drop(l.receipt(a, now + 3_000).unwrap())), 0, "its receipt is out");
        // Something else typed in that window never ends (its session was closed): that holds nothing up.
        let stuck = |l: &mut Ledger, _: &str| {
            let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "paint the pier".into(), at_ms: now + 4_000 }, now + 4_000);
            l.apply(&r.task, TaskEv::Stall { why: "its session exited before it finished".into() }, now + 5_000).unwrap();
        };
        assert_eq!(words(&[done()], &stuck), 1);
        // Done before this version ran: told of nothing now.
        assert_eq!(words(&[done()], &|l, a| l.agenda_mut(a).unwrap().told_done = true), 0);
    }

    /// The window they typed it in is closed in the middle of the turn, or its
    /// session says it couldn't: they saw that. What was handed out is done all
    /// the same, and its tower hears so.
    #[test]
    fn a_typed_turn_that_broke_off_holds_no_last_word_up() {
        let (now, nobody) = (10_000_000, |_: Option<&str>| false);
        for (word, ev) in [("stalled", TaskEv::Stall { why: "its session exited before it finished".into() }), ("failed", TaskEv::Fail { why: "I couldn't".into() })] {
            let mut l = Ledger::default();
            let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
            let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
            let t = l.register(&Reg { queue_id: 20, session: "t9".into(), name: "s9".into(), text: "count pier 1".into(), tag, session_space: None }, &Heard::default(), now).unwrap().task;
            l.apply(&t, TaskEv::Verify { how: "checked".into() }, now + 60_000).unwrap();
            assert!(l.news_while(now + 10 * LAST_WORD_MS, &nobody).is_empty(), "{word}: the typed turn still runs");
            assert!(l.receipt(&r.agenda, now + 10 * LAST_WORD_MS).is_err(), "{word}: and so no receipt");
            let off = now + 11 * LAST_WORD_MS;
            l.apply(&r.task, ev, off).unwrap();
            assert!(l.agenda(&r.agenda).unwrap().live(), "{word}: it stays open");
            assert!(l.news_while(off + LAST_WORD_MS - 1, &nobody).is_empty(), "{word}: they were there a moment ago");
            let notes = l.news_while(off + LAST_WORD_MS, &nobody);
            assert_eq!(notes.len(), 1, "{word}");
            assert!(notes[0].msg.contains("(1/1 verified): count pier 1 (verified).") && notes[0].msg.contains(&format!("The part harbour was on itself broke off ({word}: ")), "{}", notes[0].msg);
            assert!(l.news_while(off + 50 * LAST_WORD_MS, &nobody).is_empty() && l.last_words(off + 50 * LAST_WORD_MS).is_empty(), "{word}: once");
            assert!(l.receipt(&r.agenda, off + 50 * LAST_WORD_MS).is_ok(), "{word}: it can be told");
        }
        // Alone it is no end that could be told: nothing was handed out for it.
        for ev in [TaskEv::Stall { why: "its session exited before it finished".into() }, TaskEv::Fail { why: "I couldn't".into() }] {
            let mut l = Ledger::default();
            let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
            l.apply(&r.task, ev, now + 1).unwrap();
            assert!(l.news_while(now + 10 * LAST_WORD_MS, &nobody).is_empty());
            assert!(l.receipt(&r.agenda, now + 10 * LAST_WORD_MS).unwrap_err().to_string().contains("isn't finished"));
        }
        // It only shows no progress (a long build, say): it still runs, until its window is closed.
        let mut l = Ledger::default();
        let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
        let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
        let t = l.register(&Reg { queue_id: 20, session: "t9".into(), name: "s9".into(), text: "count pier 1".into(), tag, session_space: None }, &Heard::default(), now).unwrap().task;
        l.apply(&t, TaskEv::Verify { how: "checked".into() }, now + 1).unwrap();
        l.apply(&r.task, TaskEv::Stall { why: format!("{NO_PROGRESS} for 25 min while it says it's working") }, now + STALL_MS).unwrap();
        let slow = now + STALL_MS + 10 * LAST_WORD_MS;
        assert!(l.news_while(slow, &nobody).is_empty() && l.receipt(&r.agenda, slow).is_err(), "it still runs");
        l.apply(&r.task, TaskEv::Stall { why: "its session exited before it finished".into() }, slow).unwrap();
        assert_eq!(l.news_while(slow + 10 * LAST_WORD_MS, &nobody).len(), 1, "now it is over");
        // Over for a day when this tower first looks at it: no news.
        let mut l = Ledger::default();
        let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
        let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
        let t = l.register(&Reg { queue_id: 20, session: "t9".into(), name: "s9".into(), text: "count pier 1".into(), tag, session_space: None }, &Heard::default(), now).unwrap().task;
        l.apply(&t, TaskEv::Verify { how: "checked".into() }, now + 1).unwrap();
        l.apply(&r.task, TaskEv::Stall { why: "its session exited before it finished".into() }, now + 1).unwrap();
        assert!(l.news_while(now + 1 + LAST_WORD_LATE_MS, &nobody).is_empty());
        assert_eq!(l.news_while(now + LAST_WORD_LATE_MS, &nobody).len(), 1);
    }

    /// Only what was typed there is over when it broke off: something handed
    /// out that stalled or failed is still its tower's to see to. No last
    /// word, and no receipt, in the first round and in a later one.
    #[test]
    fn what_was_handed_out_and_broke_off_is_not_done() {
        let (now, nobody) = (10_000_000, |_: Option<&str>| false);
        for later in [false, true] {
            for ev in [TaskEv::Stall { why: "its session exited before it finished".into() }, TaskEv::Fail { why: "I couldn't".into() }] {
                let what = format!("{ev:?}, later: {later}");
                let mut l = Ledger::default();
                let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats".into(), at_ms: now }, now);
                l.apply(&r.task, TaskEv::Verify { how: "its turn ended".into() }, now + 1_000).unwrap();
                let mut n = 20;
                let mut hand_out = |l: &mut Ledger, text: &str, at: u64| {
                    n += 1;
                    let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
                    l.register(&Reg { queue_id: n, session: format!("t{n}"), name: format!("s{n}"), text: text.into(), tag, session_space: None }, &Heard::default(), at).unwrap().task
                };
                let mut at = now + 2_000;
                if later {
                    let first = hand_out(&mut l, "count pier 1", at);
                    l.apply(&first, TaskEv::Verify { how: "checked".into() }, at + 1).unwrap();
                    at += 1 + LAST_WORD_MS;
                    assert_eq!(l.news_while(at, &nobody).len(), 1, "{what}: the first round's");
                    l.receipt(&r.agenda, at + 1).unwrap();
                    at += 2;
                }
                let (done, off) = (hand_out(&mut l, "count pier 2", at), hand_out(&mut l, "count pier 3", at));
                l.apply(&done, TaskEv::Verify { how: "checked".into() }, at + 1).unwrap();
                l.apply(&off, ev, at + 1).unwrap();
                at += 1 + LAST_WORD_MS;
                assert!(!l.news_while(at, &nobody).iter().any(|n| n.msg.contains("handed out for it")), "{what}: pier 3 isn't counted");
                assert!(l.receipt(&r.agenda, at).is_err(), "{what}: nor can it be told as done");
                // Dropped by its tower: what is left is done.
                l.apply(&off, TaskEv::Abandon { why: "pier 3 is closed".into() }, at + 1).unwrap();
                at += 1 + LAST_WORD_MS;
                assert!(l.news_while(at, &nobody).iter().any(|n| n.msg.contains("(1/2 verified)")), "{what}: and then it hears so");
            }
        }
    }

    /// One step after the other, each handed out only once the one before was
    /// checked and its tower had heard so: it hears of each end, once, and only
    /// of what is new; and each can be told to the user.
    #[test]
    fn what_is_handed_out_after_the_last_word_gets_one_of_its_own() {
        let (now, nobody) = (10_000_000, |_: Option<&str>| false);
        for receipts in [false, true] {
            let mut l = Ledger::default();
            let r = l.typed(&Typed { session: "t1".into(), name: "harbour".into(), created_ms: Some(1), space: Some("Harbour".into()), words: "count the boats, then the tides".into(), at_ms: now }, now);
            l.apply(&r.task, TaskEv::Verify { how: "its turn ended".into() }, now + 1_000).unwrap();
            let mut at = now + 2_000;
            for (i, part) in ["Count the boats.", "Count the tides.", "Oil the winch."].iter().enumerate() {
                let tag = Tag { agenda: Some(r.agenda.clone()), ..Default::default() };
                let t = l.register(&Reg { queue_id: 20 + i as u64, session: "t9".into(), name: "s9".into(), text: (*part).into(), tag, session_space: None }, &Heard::default(), at).unwrap().task;
                assert!(l.news_while(at + 50 * LAST_WORD_MS, &nobody).is_empty(), "{part}: it is still open");
                at += 51 * LAST_WORD_MS;
                l.apply(&t, TaskEv::Verify { how: "checked".into() }, at).unwrap();
                assert!(l.news_while(at + LAST_WORD_MS - 1, &nobody).is_empty(), "{part}: more may be handed out in a moment");
                at += LAST_WORD_MS;
                let notes = l.news_while(at, &nobody);
                assert_eq!(notes.len(), 1, "{part}: nobody hears that it is done");
                let since = if i == 0 { "handed out for it is done (1/1" } else { "handed out for it since is done too (1/1" };
                assert!(notes[0].msg.contains(since) && notes[0].msg.contains(part.trim_end_matches('.')) && (i == 0 || !notes[0].msg.contains("Count the boats")), "only what is new: {}", notes[0].msg);
                assert!(l.news_while(at + LAST_WORD_MS, &nobody).is_empty(), "{part}: twice");
                if receipts {
                    l.receipt(&r.agenda, at + 1).unwrap();
                    assert!(l.receipt(&r.agenda, at + 2).unwrap_err().to_string().contains("has its receipt already"), "{part}");
                }
                at += 2 * LAST_WORD_MS;
            }
        }
        // For a request asked in the panel, too: its second part can be told.
        let (mut l, id, tasks) = ledger_with(1, now);
        l.apply(&tasks[0], TaskEv::Verify { how: "checked".into() }, now + 1).unwrap();
        l.receipt(&id, now + 2).unwrap();
        let tag = Tag { agenda: Some(id.clone()), ..Default::default() };
        let t = l.register(&Reg { queue_id: 90, session: "t9".into(), name: "s9".into(), text: "Oil the winch.".into(), tag, session_space: None }, &Heard::default(), now + 3).unwrap().task;
        assert!(l.receipt(&id, now + 4).unwrap_err().to_string().contains("isn't finished"));
        l.apply(&t, TaskEv::Abandon { why: "not needed".into() }, now + 5).unwrap();
        assert!(l.receipt(&id, now + 6).is_err(), "dropped: nothing to tell");
        let tag = Tag { agenda: Some(id.clone()), ..Default::default() };
        let t = l.register(&Reg { queue_id: 91, session: "t9".into(), name: "s9".into(), text: "Paint the winch.".into(), tag, session_space: None }, &Heard::default(), now + 7).unwrap().task;
        l.apply(&t, TaskEv::Verify { how: "checked".into() }, now + 8).unwrap();
        assert!(l.receipt(&id, now + 9).is_ok() && l.receipt(&id, now + 10).is_err());
    }

    #[test]
    fn a_done_note_names_a_few_tasks_and_counts_the_rest() {
        let now = 10_000_000;
        let mut l = Ledger::default();
        let a = l.open("tidy the harbour", "", "user", now, &[], now);
        for i in 0..30u64 {
            let tag = Tag { agenda: Some(a.clone()), ..Default::default() };
            let t = l.register(&Reg { queue_id: 1 + i, session: "t9".into(), name: "s9".into(), text: format!("clean pier {i}"), tag, session_space: None }, &Heard::default(), now).unwrap().task;
            l.apply(&t, TaskEv::Verify { how: "checked".into() }, now).unwrap();
        }
        l.agenda_mut(&a).unwrap().settle(now);
        let notes = l.news(now + 1);
        assert!(notes[0].msg.contains("(30/30 verified)") && notes[0].msg.contains("clean pier 29") && notes[0].msg.contains("and 22 more"), "{}", notes[0].msg);
    }

    /// Agendas shaped like those an older tower kept (when a session's
    /// message to another was a task): a request of the user's whose tasks
    /// are mostly such messages, in two spaces; agendas made of messages
    /// only; a message and a background-task notice taken for the user's
    /// typing. A request lists in its own space only, with its own tasks;
    /// the rest are no requests. The ledger itself is left as it was.
    #[test]
    fn messages_between_sessions_are_no_request_and_a_request_has_one_space() {
        let day = 1_000_000_000u64;
        let task = |id: &str, state: &str, session: &str, space: Option<&str>, instruction: &str, since: u64| {
            serde_json::json!({ "id": id, "title": clip(instruction, 40), "instruction": instruction, "session": session, "name": session,
                                "space": space, "queue_ids": [], "state": state, "since_ms": since, "created_at_ms": since })
        };
        let ledger = serde_json::json!({ "next_id": 6, "agendas": [
            { "id": "a1", "words": "open a session for the phone app in Studio on my second account", "origin": "user", "request_ms": day,
              "spaces": ["Studio", "Garden"], "created_ms": day, "state": "open", "tasks": [
                task("a1.1", "verified", "t7j", Some("Garden"), "From t7j: yes, the session token can live in memory only.", day + 1),
                task("a1.2", "verified", "t7r", Some("Studio"), "Wait for instructions from the user. Do nothing until told.", day + 2),
                task("a1.3", "verified", "t7k", Some("Garden"), "From t7h: t7j answered; four things for your layer.", day + 3),
                task("a1.4", "verified", "t7r", Some("Studio"), "From t7p (Claude in ~/w/tower, Studio space), at the user's request. I am building the API.", day + 4),
                task("a1.5", "queued", "t7p", None, "From t7r (Phone). Status and what I need from your side.", day + 5),
                task("a1.6", "queued", "t7p", None, "About \"Phone check: did this card reach you?\": the user decided: It arrived", day + 6),
              ] },
            { "id": "a2", "words": "From t7h: thanks, all of it is worked into the plan.", "title": "From t7h: thanks, all of it…", "origin": "tower",
              "spaces": ["Garden"], "created_ms": day + 10, "state": "done", "closed_ms": day + 20, "tasks": [
                task("a2.1", "verified", "t7j", Some("Garden"), "From t7h: thanks, all of it is worked into the plan.", day + 20),
              ] },
            { "id": "a3", "words": "From t7p (studio tower). Sorry for the silence: your messages reached me late.", "origin": "terminal",
              "request_ms": day + 30, "spaces": ["Studio"], "created_ms": day + 30, "state": "open", "tasks": [
                task("a3.1", "running", "t7r", Some("Studio"), "From t7p (studio tower). Sorry for the silence: your messages reached me late.", day + 30),
              ] },
            { "id": "a4", "words": "<task-notification> <summary>Goal check-in: background work still running</summary> </task-notification>",
              "origin": "terminal", "spaces": ["Studio"], "created_ms": day + 40, "state": "done", "closed_ms": day + 41, "tasks": [
                task("a4.1", "verified", "t7p", Some("Studio"), "<task-notification> <summary>Goal check-in…</summary>", day + 41),
              ] },
            { "id": "a5", "words": "rename the settings tabs", "origin": "user", "spaces": [], "created_ms": day + 50, "state": "open", "tasks": [
                task("a5.1", "queued", "t9", Some("Garden"), "From t9: which tabs?", day + 50),
                task("a5.2", "running", "t5", Some("Studio"), "rename the settings tabs to General and Billing", day + 51),
              ] },
        ] });
        let mut l: Ledger = serde_json::from_value(ledger).unwrap();
        // One recorded by its sender (a session's instruction while the tower tells everything).
        l.agendas[4].tasks.push(Task { id: "a5.3".into(), instruction: "please look at the tabs too".into(), from: Some("t9".into()), space: Some("Garden".into()), ..Default::default() });
        let kept = l.clone();
        let ids = |r: &Requests| r.rows.iter().map(|x| x["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();

        let studio = l.requests_of("studio", 0);
        assert_eq!(ids(&studio), ["a1", "a5"], "the user's requests, in the space they asked in");
        assert_eq!((studio.open, studio.finished), (2, 0));
        let a1 = &studio.rows[0];
        assert_eq!((a1["state"].as_str(), a1["done"].as_u64(), a1["total"].as_u64()), (Some("open"), Some(1), Some(2)), "its own tasks only: {a1}");
        assert_eq!(a1["title"].as_str(), Some("open a session for the phone app in Studio on my second account"));
        assert_eq!((studio.rows[1]["done"].as_u64(), studio.rows[1]["total"].as_u64()), (Some(0), Some(1)));
        // Nothing of it in the other space its messages went to; and messages alone are no request.
        let garden = l.requests_of("Garden", 0);
        assert!(garden.rows.is_empty() && garden.open == 0 && garden.finished == 0, "{:?}", garden.rows);
        assert!(l.agendas[1].request().is_none() && l.agendas[2].request().is_none() && l.agendas[3].request().is_none());
        assert_eq!(l.agendas[4].request().unwrap().space.as_deref(), Some("Studio"), "opened with no space: its first task of its own's");

        // Its own last task is done: the request is done (the messages left queued don't hold it open).
        l.agendas[0].tasks[5].state = TaskState::Verified;
        l.agendas[0].tasks[5].since_ms = day + 99;
        let studio = l.requests_of("Studio", day + 90);
        assert_eq!(ids(&studio), ["a5", "a1"]);
        assert_eq!((studio.open, studio.finished, studio.rows[1]["state"].as_str()), (1, 1, Some("done")));
        assert!(l.requests_of("Studio", day + 100).rows.iter().all(|r| r["id"] != "a1"), "finished before the day began: not listed");
        // A view: what is kept is as it was.
        assert_eq!(l.agendas[1..], kept.agendas[1..]);
        assert_eq!(l.agendas[0].state, AgendaState::Open);
    }
}
