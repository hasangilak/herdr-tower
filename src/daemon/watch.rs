//! The radar: follows every terminal through `hc events` (this machine) and
//! `hc ls` over `hc exec --on` (other machines). It keeps the brain's status
//! and the agent list current, says out loud when an agent needs the user,
//! and fires the brain's watches.

use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::book::{self, Became, Book, Going, Now, OpenJob, Owed, Pending, Stand, StandNow, Watch};
use super::state::{AgentLine, Shared};
use super::tts::Mouth;
use crate::brain;
use crate::config::{self, Alerts};
use crate::hc::{self, SessionStatus};

#[derive(Clone, Debug, Default)]
struct Seen {
    name: String,
    status: SessionStatus,
    /// When its terminal was made (another one at the same address is another session).
    created_ms: Option<u64>,
    /// Its turn count.
    turn: Option<u64>,
    /// When this look at it was.
    at_ms: u64,
    /// The folder it works in.
    cwd: String,
    app: String,
    /// The Claude account it runs under (see `accounts`), when known.
    account: Option<String>,
    live: bool,
    /// The Herdr space it's in, for focus (see `spaces`).
    space: Option<String>,
    /// A brain's terminal (the main one, or a space's own), by its name:
    /// the tower itself, never an agent to watch, ask about or report on.
    brain: Option<String>,
}

/// Whether a question stands on a screen whose folder question was answered.
fn still_asks(screen: &str) -> bool {
    brain::trust_keys(screen, true).is_some() || brain::other_question(screen).is_some()
}

/// What a session that waits at its first-run question is told with: the
/// question (for its tower), the words said, and its job's line. Not every one
/// that speaks of trust is whether to trust the folder.
fn first_question(screen: &str, name: &str, folder: &str) -> (String, String, String) {
    match brain::other_question(screen) {
        Some(q) => (format!("\"{q}\""), format!("{name} is asking: {q}"), format!("asks: {q}")),
        None => (format!("may it trust the folder {folder}?"), format!("{name} is asking whether to trust its folder."), "asks to trust its folder".into()),
    }
}

impl Seen {
    /// A terminal's facts from one look at it, on what the radar knew
    /// (`before`). Herdr describes a terminal in two shapes: whole (`hc get`,
    /// the snapshot `hc events` begins with: its status with the program
    /// that reported it, its labels, its foreground program, when it was
    /// made), and as a row of `hc ls` (its status a word, and no labels, no
    /// pids, no dates). What this look can't say is kept as it was known,
    /// never blanked.
    fn of(t: &Value, machine: Option<&str>, before: Option<&Seen>) -> Seen {
        let status = hc::status(t);
        let app = match &t["status"] {
            Value::Object(_) => hc::agent_app(t).unwrap_or_default(),
            // A row: an agent reports, and the row doesn't say which program it is.
            // (Its `agent` does for a terminal here that was never read whole.)
            Value::String(_) => before
                .map(|b| b.app.clone())
                .filter(|a| !a.is_empty())
                .or_else(|| t["agent"].as_str().filter(|_| machine.is_none()).map(String::from))
                .unwrap_or_default(),
            // No status: a plain program now.
            _ => String::new(),
        };
        let labelled = t["labels"].is_object();
        let name = match (hc::name(t), before) {
            // A row has no labels, so not the name `tower start --space` gave (`tower.name`).
            (None, Some(b)) if !labelled => b.name.clone(),
            _ => match machine {
                Some(m) => format!("{} on {m}", hc::spoken_name(t)),
                None => hc::spoken_name(t),
            },
        };
        let space = crate::spaces::space_of(t)
            .or_else(|| t["where"].as_str().and_then(|w| w.split(" / ").next()).map(str::trim).filter(|s| !s.is_empty()).map(String::from))
            .or_else(|| before.filter(|_| !labelled).and_then(|b| b.space.clone()));
        let account = match (machine, t["foreground"].is_object()) {
            (None, true) => crate::accounts::of_terminal(t),
            _ => before.and_then(|b| b.account.clone()),
        };
        let cwd = t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str()).map(String::from).or_else(|| before.map(|b| b.cwd.clone())).unwrap_or_default();
        // A brain is known by its name, here only (a look that doesn't give the name keeps what was known).
        let brain = match (brain::brain_of(t), machine) {
            (Some(n), None) => Some(n.to_string()),
            (None, None) if !labelled || t["name"].is_null() => before.and_then(|b| b.brain.clone()),
            _ => None,
        };
        Seen {
            brain,
            name,
            status,
            created_ms: hc::created_ms(t).or_else(|| before.and_then(|b| b.created_ms)),
            turn: hc::turn(t).or_else(|| before.and_then(|b| b.turn)),
            cwd,
            app,
            account,
            live: t["state"].as_str().is_none_or(|s| s == "live"),
            space,
            at_ms: crate::history::now_ms(),
        }
    }
}

/// Whether a row of `hc ls` says something the radar doesn't know: a
/// terminal it hasn't seen (or has never read whole), or one whose status,
/// turn or liveness moved without an event saying so.
fn row_news(known: Option<&Seen>, row: &hc::Row) -> bool {
    let Some(s) = known else { return true };
    s.created_ms.is_none() || s.live != row.live || s.status != row.status() || row.turn.is_some_and(|n| s.turn != Some(n))
}

/// Whether that terminal is read whole now: for news, or because an answer
/// waits for it (`waits`) while its row says it is ready. Only a whole look
/// says since when, and an answer older than half an hour goes in on nothing
/// less: one look that failed as the turn ended isn't the last. And when its
/// dialog couldn't be looked at the last time (`due`).
fn read_whole(known: Option<&Seen>, row: &hc::Row, waits: bool, due: bool) -> bool {
    row_news(known, row) || waits && row.status().ready() || due
}

/// How long after its first key what the user said may still be on its way to
/// its brain: hc waits up to a minute for somebody who types there.
const WENT: Duration = Duration::from_secs(90);
/// How long what the user said waits for a brain before they hear so.
const WAITS_MS: u64 = 10 * 60_000;

/// Terminals the brain asked to hear about, what each was last seen doing,
/// and reports not yet taken: the radar's book (see `book`), kept in
/// `watches.json` so a restarted voice still reports back, once.
#[derive(Clone)]
pub struct Watches {
    book: Arc<Mutex<Book>>,
    radar: Arc<OnceLock<Radar>>,
    /// One delivery at a time, so no report goes out twice.
    sending: Arc<Mutex<()>>,
    /// What the user said that was typed last (`Pending::at_ms`), and since when.
    went: Arc<Mutex<Option<(u64, Instant)>>>,
    /// How many brains are about to be stopped, for what the user took back:
    /// nothing kept is typed behind it meanwhile.
    stopping: Arc<AtomicUsize>,
    /// Wakes the outbox thread (a report is owed now).
    kick: Arc<(Mutex<bool>, Condvar)>,
}

impl Default for Watches {
    fn default() -> Self {
        Self {
            book: Arc::new(Mutex::new(Book::load_from(&Book::path()))),
            radar: Arc::new(OnceLock::new()),
            sending: Arc::new(Mutex::new(())),
            went: Arc::default(),
            stopping: Arc::default(),
            kick: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }
}

/// No kept words are typed for as long as this is there (`Watches::stopping`).
pub(super) struct Stopping(Watches);

impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.stopping.fetch_sub(1, Ordering::SeqCst);
        self.0.kick();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Watches {
    /// Nothing of the disk in it.
    #[cfg(test)]
    pub fn for_test() -> Watches {
        Watches { book: Default::default(), radar: Arc::default(), sending: Arc::default(), went: Arc::default(), stopping: Arc::default(), kick: Arc::new((Mutex::new(false), Condvar::new())) }
    }

    fn save(book: &Book) {
        book.save_to(&Book::path());
    }

    /// Watches a session (by its address or name): the brain hears when it
    /// stops. Returns its address. A session hc says isn't there is an error;
    /// one on a machine out of reach is watched as asked.
    pub fn add(&self, terminal: &str, note: &str, account: Option<String>) -> anyhow::Result<String> {
        let (address, created_ms, turn, status) = match hc::lookup(terminal) {
            hc::Lookup::Found(t) if t["state"] == "live" => (
                t["address"].as_str().unwrap_or(terminal).to_string(),
                hc::created_ms(&t),
                hc::turn(&t),
                hc::status(&t),
            ),
            hc::Lookup::Found(_) => anyhow::bail!("{terminal} has ended: nothing to watch"),
            hc::Lookup::Gone => anyhow::bail!("no session {terminal}"),
            hc::Lookup::Unreachable(e) => {
                eprintln!("[radar] watching {terminal}, out of reach right now: {e}");
                (terminal.to_string(), None, None, SessionStatus::Starting)
            }
        };
        let (t, n, acc) = (address.clone(), note.to_string(), account.clone());
        crate::history::later(move || {
            crate::history::job_start_on(&t, &n, acc);
        });
        self.set(&address, note, account, created_ms, turn, status);
        if let Some(r) = self.radar.get() {
            r.recheck(&address);
        }
        Ok(address)
    }

    /// `add`, with the session as it is now.
    fn set(&self, address: &str, note: &str, account: Option<String>, created_ms: Option<u64>, turn: Option<u64>, status: SessionStatus) {
        let mut b = lock(&self.book);
        let last = if status == SessionStatus::Starting { b.seen.get(address).cloned().unwrap_or_default() } else { status };
        // (At a prompt after its first turn began: most likely in the middle of one.)
        let worked = last == SessionStatus::Blocked && turn.is_some_and(|n| n > 0);
        b.watches.insert(address.to_string(), Watch { note: note.to_string(), since_ms: crate::history::now_ms(), last, account, created_ms, turn, told: false, worked });
        Self::save(&b);
    }

    /// A session is being ended on the user's word (`tower undo`): its watch
    /// goes with it, and nothing is reported about its end.
    pub fn forget(&self, address: &str) {
        let mut b = lock(&self.book);
        if b.watches.remove(address).is_some() {
            Self::save(&b);
        }
    }

    /// A note from the send queue for the brain: through the outbox, so it
    /// waits for a brain that's away and a space out of focus holds it.
    pub fn tell(&self, note: super::sendq::Note) {
        let space = note.space.or_else(|| self.radar.get().and_then(|r| lock(&r.seen).get(&note.session).and_then(|s| s.space.clone())));
        let p = Pending {
            address: note.session,
            name: note.name,
            space,
            status: "news".into(),
            msg: note.msg,
            speech: note.speech,
            kind: "queue".into(),
            at_ms: crate::history::now_ms(),
            ..Default::default()
        };
        if self.owe(p) {
            self.kick();
        }
    }

    /// News for the brain about work it handed out (a PR the user merged):
    /// through the outbox as a report of kind `pr`, so a space out of focus
    /// doesn't hold it.
    pub fn news(&self, address: &str, name: &str, space: Option<String>, msg: String, speech: String) {
        let p = Pending {
            address: address.into(),
            name: name.into(),
            space,
            status: "news".into(),
            msg,
            speech,
            kind: "pr".into(),
            at_ms: crate::history::now_ms(),
            ..Default::default()
        };
        if self.owe(p) {
            self.kick();
        }
    }

    /// A note from the agenda ledger for the brain: through the outbox, as
    /// work the user asked for (a space out of focus marks it, and lets it through).
    pub fn tell_agenda(&self, note: crate::agenda::Note) {
        let space = note.space.or_else(|| self.radar.get().and_then(|r| lock(&r.seen).get(&note.session).and_then(|s| s.space.clone())));
        let p = Pending {
            address: note.session,
            name: note.name,
            space,
            status: "news".into(),
            msg: note.msg,
            speech: note.speech,
            kind: "agenda".into(),
            at_ms: crate::history::now_ms(),
            ..Default::default()
        };
        if self.owe(p) {
            self.kick();
        }
    }

    /// A decision the brain raised for the user (`tower raise`): told as a
    /// session that needs them is (the alert, and said once), held for
    /// another space in focus as usual. False: the radar isn't up yet.
    pub fn raise(&self, address: &str, text: &str) -> bool {
        match self.radar.get() {
            Some(r) => {
                r.announce(address, text);
                true
            }
            None => false,
        }
    }

    /// What an agent session's hook said (see `sessions`).
    pub fn agent(&self, ev: &super::sessions::AgentEvent, change: &super::sessions::Change) {
        if let Some(r) = self.radar.get() {
            r.agent(ev, change);
        }
    }

    /// The outbox thread: deliver now.
    pub(super) fn kick(&self) {
        let (m, cv) = &*self.kick;
        *lock(m) = true;
        cv.notify_all();
    }

    /// The watch fires: out of the watches, its report into the outbox, in
    /// one write. None when it had fired already (each finish is told once).
    fn fire(&self, address: &str, prompt: bool, report: impl FnOnce(&Watch) -> Pending) -> Option<Pending> {
        let mut b = lock(&self.book);
        let p = if prompt { b.fire_prompt(address, report) } else { b.fire(address, report) }?;
        Self::save(&b);
        Some(p)
    }

    /// A report owed without a watch.
    fn owe(&self, p: Pending) -> bool {
        let mut b = lock(&self.book);
        let added = b.owe(p);
        if added {
            Self::save(&b);
        }
        added
    }

    /// Keeps what a brain wasn't there for (`book::KEPT`, `book::ASKED`): it
    /// goes in once that brain runs, after what is owed already.
    pub(super) fn keep_for_brain(&self, p: Pending) {
        if self.owe(p) {
            self.kick();
        }
    }

    /// Whether something is kept for a brain that `whose` picks.
    pub(super) fn keeps(&self, whose: impl Fn(&Pending) -> bool) -> bool {
        // (`whose` may look at the brains: not while the book is held. One the user is asked about holds up nothing.)
        let kept: Vec<Pending> = lock(&self.book).outbox.iter().filter(|p| p.kept() && p.unsure.is_none()).cloned().collect();
        kept.iter().any(whose)
    }

    /// The user takes back what they said at `at`: it isn't kept any more.
    /// Whether a brain has it; None: it wasn't kept.
    pub(super) fn unkeep(&self, at: u64) -> Option<Had> {
        let p = {
            let mut b = lock(&self.book);
            let p = b.take_back(at)?;
            Self::save(&b);
            p
        };
        Some(match &p.going {
            None if !p.again => Had::None,
            Some(g) if g.became(super::arrived::left_behind(&g.text, &g.places), crate::history::now_ms()) == Became::Out => Had::None,
            // (Its keys may be on their way, too: `just_went`.)
            _ => Had::Maybe,
        })
    }

    /// The user's word on what they said at `at` (`Book::decide`).
    pub(super) fn decide(&self, at: u64, again: bool) {
        let mut b = lock(&self.book);
        if b.decide(at, again) {
            Self::save(&b);
            drop(b);
            eprintln!("[radar] what the user said at {at}, and may be in: {}", if again { "sent again" } else { "left" });
            self.kick();
        }
    }

    /// `p` is typed now: that is on the disk before its first key, so a daemon
    /// that starts after a stop knows that it may be in. False: it is not to be
    /// typed, the user took it back.
    /// (`terminal`, `text`: where it is typed, and as it is typed.)
    pub(super) fn going(&self, p: &Pending, terminal: &str, text: &str) -> bool {
        // (Before the book is held: it asks Herdr.)
        let places = if terminal.is_empty() { vec![] } else { super::arrived::places_begun(terminal) };
        let mut b = lock(&self.book);
        if !b.going(p, Going { at_ms: crate::history::now_ms(), text: text.into(), places }) {
            return false;
        }
        Self::save(&b);
        if p.kind == book::ASKED {
            *lock(&self.went) = Some((p.at_ms, Instant::now()));
        }
        true
    }

    /// Whether what the user said at `at` is being typed, or was a moment ago:
    /// its brain may not say yet that it works on it.
    pub(super) fn just_went(&self, at: u64) -> bool {
        lock(&self.went).is_some_and(|(a, since)| a == at && since.elapsed() < WENT)
    }

    /// Nothing that is kept is typed from here on, until that is dropped.
    pub(super) fn stopping(&self) -> Stopping {
        self.stopping.fetch_add(1, Ordering::SeqCst);
        Stopping(self.clone())
    }

    /// Remembers a session's status (for the next start's reconcile).
    fn seen(&self, address: &str, status: &SessionStatus) {
        let mut b = lock(&self.book);
        let mut changed = b.note_seen(address, status);
        if let Some(w) = b.watches.get_mut(address)
            && w.last != *status
        {
            w.worked |= w.last == SessionStatus::Working;
            w.last = status.clone();
            w.told &= *status == SessionStatus::Blocked;
            changed = true;
        }
        if changed {
            Self::save(&b);
        }
    }

    fn watched(&self, terminal: &str) -> bool {
        lock(&self.book).watches.contains_key(terminal)
    }
    fn watch(&self, terminal: &str) -> Option<Watch> {
        lock(&self.book).watches.get(terminal).cloned()
    }
    fn snapshot(&self) -> Book {
        lock(&self.book).clone()
    }
    fn remote(&self) -> Vec<String> {
        lock(&self.book).watches.keys().filter(|k| k.contains('/')).cloned().collect()
    }
    fn all(&self) -> Vec<String> {
        lock(&self.book).watches.keys().cloned().collect()
    }

    /// A session's report went out while it stands at a prompt (`Stand`).
    /// Reported again at the same one (watched once more): it stands there
    /// since the first.
    fn stands(&self, address: &str, mut stand: Stand) {
        let mut b = lock(&self.book);
        if let Some(s) = b.stands.get(address) {
            stand.since_ms = stand.since_ms.min(s.since_ms);
        }
        b.stands.insert(address.to_string(), stand);
        Self::save(&b);
    }

    /// The stands to tell the user of now, taken out of the book with those
    /// that are over (`look`: what becomes of one, asked outside the lock).
    fn still_stand(&self, look: impl Fn(&str, &Stand) -> StandNow) -> Vec<(String, Stand)> {
        let stands = lock(&self.book).stands.clone();
        let done: Vec<(String, Stand, StandNow)> =
            stands.into_iter().map(|(a, s)| (look(&a, &s), a, s)).filter(|(n, ..)| *n != StandNow::Wait).map(|(n, a, s)| (a, s, n)).collect();
        if done.is_empty() {
            return vec![];
        }
        let mut b = lock(&self.book);
        let mut tell = vec![];
        for (a, s, now) in done {
            // (Over or another one by now: that one isn't this.)
            if b.stands.get(&a) != Some(&s) {
                continue;
            }
            b.stands.remove(&a);
            if now == StandNow::Tell {
                tell.push((a, s));
            }
        }
        Self::save(&b);
        tell
    }

    /// Hands the outbox to `send`, oldest first, outside the lock (it talks to
    /// Herdr); what it couldn't hand over stays for the next try. Each one is
    /// out of the book, on the disk too, as soon as its brain has it: a stop of
    /// the daemon in the middle doesn't have the next one type it again.
    fn deliver(&self, mut send: impl FnMut(&mut Pending) -> bool) {
        let _one = lock(&self.sending);
        let owed = {
            let mut b = lock(&self.book);
            if b.drop_stale(crate::history::now_ms()) {
                Self::save(&b);
            }
            b.outbox.clone()
        };
        // (One the user is asked about waits for their word: `ask_unsure`.)
        for mut p in owed.into_iter().filter(|p| p.unsure.is_none()) {
            // (The user took it back since this round began.)
            if !lock(&self.book).owes(&p) {
                continue;
            }
            let taken = send(&mut p);
            let mut b = lock(&self.book);
            if b.handed(p, taken) {
                Self::save(&b);
            }
        }
    }
}

/// Whether a brain has what the user takes back (`Watches::unkeep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Had {
    /// None has, for sure.
    None,
    /// It is going in, or was as the daemon stopped.
    Maybe,
}

/// How a session stands with its folder-trust question (`Radar::trust_check`).
enum Trusted {
    /// Nothing more to wait for: it reports a status, is gone, or its question was passed on.
    Over,
    /// The tower said yes to it. What stands there next may be a question of its own.
    Answered,
    /// It shows none, and reports no status yet.
    NotYet,
    /// It shows one that is the tower's to answer, and somebody else is at its terminal.
    Later,
}

#[derive(Clone)]
struct Radar {
    shared: Shared,
    mouth: Mouth,
    alerts: Alerts,
    watches: Watches,
    asks: super::asks::Asks,
    /// What needs the user, one decision each: told when a session works again or is gone.
    decisions: super::decisions::Decisions,
    seen: Arc<Mutex<HashMap<String, Seen>>>,
    /// Sessions that stopped to wait for the user (a watch's report said so):
    /// their job stays blocked until they work again or end.
    waiting: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Each session's status as last written to the history (`status` lines, `crate::active`).
    written: Arc<Mutex<HashMap<String, &'static str>>>,
    /// Watched sessions that stopped at a prompt the tower reads, and when (`fire_prompts`).
    prompts: Arc<Mutex<BTreeMap<String, u64>>>,
}

/// A prompt the tower answers itself is gone within a second or two. One that stands longer is reported.
const PROMPT_STANDS_MS: u64 = 5_000;

pub fn start(shared: Shared, mouth: Mouth, alerts: Alerts, watches: Watches, asks: super::asks::Asks, decisions: super::decisions::Decisions) {
    // What was known when the last run ended, before this run's first look updates it.
    let before = watches.snapshot();
    let radar =
        Radar { shared, mouth, alerts, watches: watches.clone(), asks, decisions, seen: Arc::new(Mutex::new(HashMap::new())), waiting: Arc::default(), written: Arc::default(), prompts: Arc::default() };
    let _ = watches.radar.set(radar.clone());
    super::brains::keep_in(watches.clone(), radar.decisions.clone());
    let r = radar.clone();
    radar.asks.set_notify(move |address, text| r.announce(address, text));
    // The cards the last run left, settled before the first look reads the dialogs again.
    radar.asks.restore();
    // A dialog answered tab by tab in the terminal: its card follows.
    radar.asks.follow();
    let r = radar.clone();
    thread::Builder::new().name("reconcile".into()).spawn(move || r.reconcile(before)).ok();
    let r = radar.clone();
    thread::Builder::new()
        .name("outbox".into())
        .spawn(move || {
            loop {
                // Every few seconds, or at once when a report is owed.
                let (m, cv) = &*r.watches.kick;
                let kicked = lock(m);
                let mut kicked = cv.wait_timeout_while(kicked, Duration::from_secs(5), |k| !*k).map(|g| g.0).unwrap_or_else(|e| e.into_inner().0);
                *kicked = false;
                drop(kicked);
                r.fire_prompts(crate::history::now_ms());
                r.deliver_now();
                r.tell_stands(crate::history::now_ms());
            }
        })
        .ok();
    let r = radar.clone();
    thread::Builder::new().name("events".into()).spawn(move || r.follow_local()).ok();
    let r = radar.clone();
    thread::Builder::new().name("remote".into()).spawn(move || r.poll_remote()).ok();
}

/// How a session stood before this look, and at which turn: as the radar knew
/// it (`before`), else as its watch has it. On another machine a row is all
/// that was known of one nobody watched, up to a poll old: there it is how it
/// stood when the watch was `set`.
fn stood(machine: Option<&str>, before: Option<&Seen>, set: Option<&Watch>, watch: Option<&Watch>) -> (SessionStatus, Option<u64>) {
    let row_only = machine.is_some() && before.is_none_or(|b| b.app.is_empty());
    let set = set.filter(|_| row_only);
    let was = set.map(|w| w.last.clone()).or_else(|| before.map(|b| b.status.clone())).or_else(|| watch.map(|w| w.last.clone())).unwrap_or_default();
    let turn = set.and_then(|w| w.turn).or_else(|| before.and_then(|b| b.turn)).or_else(|| watch.and_then(|w| w.turn));
    (was, turn)
}

impl Radar {
    /// `hc events`, restarted whenever it ends. Each event carries Herdr's
    /// sequence number: a gap (events missed) or a restarted stream means
    /// looking at every terminal again, so none is lost track of.
    fn follow_local(&self) {
        loop {
            let child = Command::new(config::hc_bin())
                .args(["events", "--json"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("[radar] hc events: {e}");
                    thread::sleep(Duration::from_secs(5));
                    continue;
                }
            };
            let Some(stdout) = child.stdout.take() else { continue };
            let mut last: Option<u64> = None;
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let seq = v["seq"].as_u64().or_else(|| v["params"]["seq"].as_u64());
                if let (Some(prev), Some(seq)) = (last, seq)
                    && seq > prev + 1
                    && v["terminals"].is_null()
                {
                    eprintln!("[radar] missed {} event(s) from Herdr: looking at every terminal again", seq - prev - 1);
                    self.event(&v);
                    self.resync_local();
                } else {
                    self.event(&v);
                }
                if seq.is_some() {
                    last = seq;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("[radar] hc events ended; following again");
            thread::sleep(Duration::from_secs(2));
        }
    }

    fn event(&self, v: &Value) {
        // The first line: a snapshot of every terminal. One the tower knew
        // that isn't in it ended while the stream was down.
        if let Some(list) = v["terminals"].as_array() {
            let first = lock(&self.seen).keys().all(|k| k.contains('/'));
            for t in list {
                self.observe(t, None, !first);
            }
            self.drop_missing_local(list.iter().filter(|t| t["state"].as_str().is_none_or(|s| s == "live")).filter_map(|t| t["address"].as_str().map(String::from)).collect());
            self.publish();
            return;
        }
        let p = &v["params"];
        let Some(address) = p["terminal"].as_str() else { return };
        let data = &p["data"];
        match p["type"].as_str().unwrap_or("") {
            "created" => {
                self.observe(data, None, true);
                self.check_startup(address, data);
                self.show_if_ours(address, data);
            }
            "finished" | "removed" | "lost" => self.gone(address),
            "status" | "turn" | "title" | "labels" | "restarted" => {
                // Re-read the terminal: events carry only what changed.
                match hc::lookup(address) {
                    hc::Lookup::Found(t) => self.observe(&t, None, true),
                    hc::Lookup::Gone => self.gone(address),
                    // hc didn't answer: what the event says, on what we knew.
                    hc::Lookup::Unreachable(e) => {
                        eprintln!("[radar] {address}: couldn't re-read it ({e}); going by the event");
                        if let Some(t) = self.with_event(address, p["type"].as_str().unwrap_or(""), data) {
                            self.observe(&t, None, true);
                        }
                    }
                }
            }
            _ => return,
        }
        self.publish();
    }

    /// A terminal's facts from what the radar last knew and one event's data
    /// (when hc can't be asked again).
    fn with_event(&self, address: &str, kind: &str, data: &Value) -> Option<Value> {
        let s = lock(&self.seen).get(address).cloned()?;
        let mut t = serde_json::json!({
            "address": address,
            "state": if s.live { "live" } else { "finished" },
            "status": { "state": s.status.word(), "app": s.app },
            "created_ms": s.created_ms,
            "turn": s.turn,
            "name": s.name,
        });
        match kind {
            "status" => {
                if let Some(st) = data["status"].as_object() {
                    t["status"] = Value::Object(st.clone());
                } else if let Some(st) = data["status"].as_str().or_else(|| data["state"].as_str()) {
                    t["status"]["state"] = Value::String(st.into());
                }
            }
            "turn" => {
                if let Some(n) = data["turn"].as_u64() {
                    t["turn"] = n.into();
                }
            }
            _ => {}
        }
        Some(t)
    }

    /// Every live terminal here, looked at again (after missed events, and
    /// every half minute): what changed is told, what's gone is gone. `hc ls`
    /// gives rows, which say less than an event did (see `Seen::of`): a row
    /// only shows whether a terminal moved, and one that did (or that the
    /// radar doesn't know) is read whole, as after an event.
    fn resync_local(&self) {
        let at_ms = crate::history::now_ms();
        match hc::list_on(None) {
            Ok(list) => {
                for row in &list {
                    let address = row.address.as_str();
                    let known = lock(&self.seen).get(address).cloned();
                    if !read_whole(known.as_ref(), row, self.asks.answer_waits(address), self.asks.look_due(address)) {
                        self.as_known(address, at_ms);
                        continue;
                    }
                    match hc::lookup(address) {
                        hc::Lookup::Found(t) => self.observe(&t, None, true),
                        hc::Lookup::Gone => self.gone(address),
                        // hc didn't answer: what the row says, on what we knew.
                        hc::Lookup::Unreachable(e) => {
                            eprintln!("[radar] {address}: couldn't re-read it ({e}); going by its row");
                            if let Some(mut t) = self.with_event(address, "", &Value::Null) {
                                match &row.status {
                                    Some(word) => t["status"]["state"] = word.as_str().into(),
                                    None => t["status"] = Value::Null,
                                }
                                if let Some(n) = row.turn {
                                    t["turn"] = n.into();
                                }
                                self.observe(&t, None, true);
                            }
                        }
                    }
                }
                self.drop_missing_local(list.iter().filter(|t| t.live).map(|t| t.address.clone()).collect());
                self.publish();
            }
            Err(e) => eprintln!("[radar] hc ls: {e:#}"),
        }
    }

    /// A look at `at_ms` found the session as the radar knows it.
    fn as_known(&self, address: &str, at_ms: u64) {
        if let Some(s) = lock(&self.seen).get_mut(address) {
            s.at_ms = s.at_ms.max(at_ms);
        }
    }

    /// The local terminals the radar knows that aren't among `live` (all of
    /// this machine's live ones) have ended.
    fn drop_missing_local(&self, live: HashSet<String>) {
        let gone: Vec<String> = lock(&self.seen).keys().filter(|k| !k.contains('/') && !live.contains(*k)).cloned().collect();
        for g in gone {
            self.gone(&g);
        }
    }

    /// What an agent session's hook said: it says so before (or instead of)
    /// Herdr's status catching up.
    fn agent(&self, ev: &super::sessions::AgentEvent, change: &super::sessions::Change) {
        use super::sessions::Change;
        let address = ev.terminal.as_str();
        // A test session's hooks never fire anything (as with its alerts).
        if self.watches.watched(address) && hc::get(address).is_some_and(|t| left_alone(&t)) {
            return;
        }
        match change {
            Change::Started => {
                // Herdr keeps the tie between terminal and agent session, across tower restarts.
                let (a, label) = (address.to_string(), format!("tower.session={}", ev.session_id));
                thread::spawn(move || {
                    let _ = hc::run(&["label", &a, &label]);
                });
            }
            Change::Stopped(_) => {
                // Herdr may still say working for a moment: the watch fires now.
                if self.watches.watched(address) {
                    let (name, space) = self.name_space(address);
                    let st = if ev.event == "stop-failed" { SessionStatus::Error } else { SessionStatus::Done };
                    self.fire_watch(address, &name, space, &st, "");
                }
                self.recheck_soon(address);
            }
            Change::Waiting => self.recheck_soon(address),
            Change::Ended => {
                if self.watches.watched(address) {
                    let (name, space) = self.name_space(address);
                    self.fire_watch(address, &name, space, &SessionStatus::Exited, "");
                }
            }
            // The tower moves it to another account (`failover`): no finish to report.
            Change::Limited(_) | Change::Prompted | Change::Nothing => {}
        }
    }

    fn name_space(&self, address: &str) -> (String, Option<String>) {
        let known = lock(&self.seen).get(address).map(|s| (s.name.clone(), s.space.clone()));
        // One the radar hasn't looked at yet (it was opened a moment ago): as Herdr has it.
        known.or_else(|| hc::get(address).map(|t| (hc::spoken_name(&t), crate::spaces::space_of(&t)))).unwrap_or_else(|| (address.to_string(), None))
    }

    /// Reads a terminal again in a moment (a hook ran ahead of Herdr).
    fn recheck_soon(&self, address: &str) {
        let (me, address) = (self.clone(), address.to_string());
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            if let Some(t) = hc::get(&address) {
                me.observe(&t, None, true);
                me.publish();
            }
        });
    }

    /// Other machines: their terminals by polling, and remote watches.
    fn poll_remote(&self) {
        let mut first: HashMap<String, bool> = HashMap::new();
        // Watches saved by an earlier run: check the local ones now.
        // (Those that ended meanwhile are the reconcile's.)
        for w in self.watches.all().into_iter().filter(|w| !w.contains('/')) {
            if let Some(t) = hc::get(&w).filter(|t| t["state"] == "live") {
                self.check_startup(&w, &t);
            }
        }
        let mut last_resync = std::time::Instant::now();
        loop {
            // This machine too, now and then: whatever the event stream missed.
            if last_resync.elapsed() >= Duration::from_secs(30) {
                last_resync = std::time::Instant::now();
                self.resync_local();
            }
            let machines = if self.alerts.remote_poll_secs == 0 { vec![] } else { hc::machines() };
            let mut read: HashSet<String> = HashSet::new();
            for m in machines {
                match hc::list_on(Some(&m)) {
                    Ok(list) => {
                        let announce = first.contains_key(&m);
                        first.insert(m.clone(), true);
                        let live: Vec<String> = list.iter().map(|t| t.address.clone()).collect();
                        for row in &list {
                            // A watched one is read whole, each time: a row there doesn't say which program
                            // reports, and without that nothing would be told of it.
                            if self.watches.watched(&row.address) {
                                read.insert(row.address.clone());
                                if let Some(t) = row.whole() {
                                    self.observe(&t, Some(&m), announce);
                                }
                            } else {
                                // Not any more: a row there can't say that only background work is left, so
                                // what the whole looks told of it goes with the watch.
                                if let Some(s) = lock(&self.seen).get_mut(&row.address) {
                                    s.app.clear();
                                }
                                self.observe(&row.thin(), Some(&m), announce);
                            }
                        }
                        // Terminals that went away there.
                        let prefix = format!("{m}/");
                        let gone: Vec<String> =
                            lock(&self.seen).keys().filter(|k| k.starts_with(&prefix) && !live.contains(k)).cloned().collect();
                        for g in gone {
                            self.gone(&g);
                        }
                    }
                    Err(e) => eprintln!("[radar] {e:#}"),
                }
            }
            // A watched terminal here that never reported a status may be
            // stuck on a first-run question.
            for w in self.watches.all().into_iter().filter(|w| !w.contains('/')) {
                let _ = self.trust_check(&w, false);
            }
            // A watched remote terminal may sit on a machine that isn't listed (yet), or none is polled.
            for w in self.watches.remote().into_iter().filter(|w| !read.contains(w)) {
                if let Some(t) = hc::get(&w) {
                    let m = w.split('/').next().map(String::from);
                    self.observe(&t, m.as_deref(), true);
                }
            }
            self.publish();
            thread::sleep(Duration::from_secs(if self.alerts.remote_poll_secs == 0 { 15 } else { self.alerts.remote_poll_secs.min(15) }));
        }
    }

    /// Records a terminal's facts, and reacts to what changed.
    fn observe(&self, t: &Value, machine: Option<&str>, announce: bool) {
        let Some(raw) = t["address"].as_str() else { return };
        let address = match machine {
            Some(m) if !raw.contains('/') => format!("{m}/{raw}"),
            _ => raw.to_string(),
        };
        let without = machine.is_none().then(|| self.without_panel(&address, t)).flatten();
        let t = without.as_ref().unwrap_or(t);
        let is_voice = machine.is_none() && t["name"].as_str() == Some(brain::VOICE_NAME);
        // Another terminal at an address the radar knew: the old one ended.
        let created_ms = hc::created_ms(t);
        let replaced = lock(&self.seen).get(&address).is_some_and(|s| matches!((s.created_ms, created_ms), (Some(a), Some(b)) if a != b));
        if replaced {
            eprintln!("[radar] {address} is a new terminal now: the old one ended");
            self.gone(&address);
        }
        // What this look says, on what the radar knew: a look that says less
        // (a row of `hc ls`, an event's data) blanks nothing.
        let seen = {
            let known = lock(&self.seen);
            Seen::of(t, machine, known.get(&address))
        };
        let (status, app, name, live, space, turn) = (seen.status.clone(), seen.app.clone(), seen.name.clone(), seen.live, seen.space.clone(), seen.turn);
        let whose = seen.brain.clone();
        let before = lock(&self.seen).insert(address.clone(), seen);

        // A brain (the main one, or a space's own) is the tower itself: what
        // it does is kept with the brains, and nothing below is about it (no
        // watch, no question, no decision, no alert).
        if let Some(brain_name) = whose {
            super::brains::seen(&brain_name, t);
            if brain_name == brain::NAME {
                self.shared.update(|s| {
                    // (A shell under its name is no brain. A look that doesn't say leaves it as it was.)
                    let there = match brain::inside::inside(t).absent() {
                        Some(absent) => !absent,
                        None => live && s.brain != "absent",
                    };
                    s.brain = if !there { "absent".into() } else if status == SessionStatus::Starting { "starting".into() } else { status.word().to_string() };
                    s.brain_app = app.clone();
                });
            }
            return;
        }
        if is_voice || app.is_empty() {
            return;
        }
        // (Before the watch notes this look.)
        let set = self.watches.watch(&address);
        // A test session (the tower's own fixtures): seen, never announced.
        if left_alone(t) {
            if live && status != SessionStatus::Starting {
                self.watches.seen(&address, &status);
            }
            return;
        }
        if live && status != SessionStatus::Starting {
            self.watches.seen(&address, &status);
        }
        // What it asks, as a question set (this machine's sessions).
        if machine.is_none() {
            self.asks.seen(&address, t, &if live { status.clone() } else { SessionStatus::Exited });
        }
        // Its status as it changes (working, waiting on the user, idle, ended), for its space's active
        // time (`crate::active`): a line each time, not in the record.
        if machine.is_none()
            && let Some(sp) = space.clone().filter(|s| !s.is_empty())
        {
            let word = match &status {
                _ if !live => "exited",
                SessionStatus::Working => "working",
                SessionStatus::Blocked => "blocked",
                SessionStatus::Starting => "",
                _ => "idle",
            };
            let changed = !word.is_empty() && lock(&self.written).insert(address.clone(), word) != Some(word);
            if changed && !cfg!(test) {
                let e = crate::history::Entry {
                    kind: "status".into(),
                    session: Some(address.clone()),
                    name: Some(name.clone()).filter(|n| !n.is_empty()),
                    space: Some(sp),
                    status: Some(word.into()),
                    ..Default::default()
                };
                crate::history::later(move || crate::history::append(e));
            }
        }
        // A decision about it: it waits on that unless it works on something else.
        if live {
            self.decisions.session_seen(&address, status != SessionStatus::Working);
            // Blocked on what the tower couldn't read: over once it isn't blocked.
            self.decisions.session_blocked(&address, status == SessionStatus::Blocked);
        } else {
            // (After a while: its conversation may go on in another terminal, `Decisions::carry_over`.)
            self.decisions.session_gone_later(&address);
        }
        // First sight of a watched session (a machine just reached, a start):
        // how it stood when the watch was set.
        let watch = self.watches.watch(&address);
        let (was, before_turn) = stood(machine, before.as_ref(), set.as_ref(), watch.as_ref());
        // A turn that ended since the last look, even if nobody saw it working.
        let turned = matches!((before_turn, turn), (Some(a), Some(b)) if b > a) && status.ready();
        let now = crate::history::now_ms();
        // Each turn looked at, kept for the next start.
        if machine.is_none()
            && live
            && status.ready()
            && let Some(n) = turn
        {
            self.asks.looked_turn(&address, created_ms, n, now);
        }
        // A watch on another terminal that had this address: that one ended.
        if let Some(w) = &watch
            && matches!((w.created_ms, created_ms), (Some(a), Some(b)) if a != b)
        {
            self.fire_watch(&address, &name, space.clone(), &SessionStatus::Exited, "");
            return;
        }
        if was == status && !turned {
            return;
        }
        let working = SessionStatus::Working;
        let stopped_working = (was == working && status != working) || (turned && was != working);
        // A turn ended: its last message may ask the user something.
        if stopped_working && status.ready() {
            self.asks.finished(&address, t, self.waiting.clone());
        }
        // Blocked on a dialog this machine can read: the questions go through
        // the brain (answered for the user, or told to them), not a plain notice.
        let handled = machine.is_none() && status == SessionStatus::Blocked && matches!(hc::block_kind(t), hc::BlockKind::Question | hc::BlockKind::Permission);
        let watched = self.watches.watched(&address);
        // Such a prompt is mostly answered by the tower in a moment: its watch is kept for what comes
        // after it, and reports the prompt only when that still stands in a while (`fire_prompts`).
        let at_prompt = watched && handled && live;
        if at_prompt {
            lock(&self.prompts).insert(address.clone(), now);
        }
        // (From the prompt right to the end of its turn: nobody saw it work in between. A session that
        // stood at one before its turn, as at a first-run question, has that still to come.)
        let from_prompt = was == SessionStatus::Blocked && (status.ready() || status == SessionStatus::Error) && self.watches.watch(&address).is_some_and(|w| w.has_worked(turn));
        let fires = watched && !at_prompt && (stopped_working || from_prompt || (status == SessionStatus::Blocked && !handled) || !live);

        // Its open job follows what it does: back to working, blocked on what
        // only a person can answer, done, an error, ended. Not a dialog the
        // tower handles (its card says so), nor a change a watch reports (the
        // watch moves the job), nor what happened while the tower was down
        // (the start's reconcile reports it, then moves the job).
        // Waiting for the user (to merge, approve, test): the job stays
        // blocked through the turn's end as Herdr sees it, until the session
        // works again or ends.
        if status == SessionStatus::Working || !live {
            lock(&self.waiting).remove(&address);
        }
        let waits = status.ready() && (lock(&self.waiting).contains(&address) || self.asks.waits_on(&address));
        if let Some(job) = crate::history::JobState::of_session(&status, live)
            && before.is_some()
            && (was != status || turned)
            && !fires
            && !waits
            && !(handled && job == crate::history::JobState::Blocked)
        {
            let a = address.clone();
            crate::history::later(move || crate::history::job_follow(&a, job, ""));
        }

        // The brain asked to hear when this one stops.
        if fires {
            let status = if live { status.clone() } else { SessionStatus::Exited };
            self.fire_watch(&address, &name, space.clone(), &status, "");
            return;
        }
        if !announce {
            return;
        }
        // The session by its space and what it works on: as it is written, and as it is said.
        let named = |line: String| crate::names::notice(&line, space.as_deref(), &name);
        // A finish nobody watched is written down, not told, unless the tower tells everything.
        if stopped_working && status.ready() && self.alerts.done && crate::tell::level().quiet() {
            self.shared.record(&address, &named(format!("{name} finished")).0, "done");
            return;
        }
        // What it asks, in a sentence (or just that it needs you).
        // A blocked session its status says nothing of: its screen may (an expired login).
        let screen = || if cfg!(test) { String::new() } else { hc::run(&["read", &address, "--lines", "0"]).map(|o| o.stdout).unwrap_or_default() };
        let plain = super::asks::blocked_notice(&name, &t["status"]);
        let plain = if status == SessionStatus::Blocked && plain == format!("{name} needs you") {
            super::asks::read_blocked(&name, &t["status"], &screen(), || super::reviews::account_of_terminal(t)).0
        } else {
            plain
        };
        let (notice, notice_said) = named(plain);
        let (finished, finished_said) = named(format!("{name} finished"));
        // A turn that ended on an error: a login it can't use any more says what to do.
        let error = if status == SessionStatus::Error {
            super::asks::error_notice(&name, &screen(), || super::reviews::account_of_terminal(t))
        } else {
            format!("{name} hit an error")
        };
        let (error, error_said) = named(error);
        let news = match status {
            SessionStatus::Blocked if self.alerts.blocked && !handled => Some(notice.clone()),
            SessionStatus::Done | SessionStatus::Idle if stopped_working && self.alerts.done => Some(finished.clone()),
            SessionStatus::Error => Some(error.clone()),
            _ => None,
        };
        let word = status.word();
        if let Some(news) = news
            && self.held(&address, &name, space.as_deref(), &news, word, "alert")
        {
            return;
        }
        if status == SessionStatus::Blocked && self.alerts.blocked && !handled {
            self.shared.alert(&address, &notice, "blocked");
            self.mouth.needs_you(format!("{notice_said}."), Some((address.as_str(), word)));
        } else if stopped_working && status.ready() && self.alerts.done {
            self.shared.alert(&address, &finished, "done");
            self.mouth.alert(format!("{finished_said}."), Some((address.as_str(), word)));
        } else if status == SessionStatus::Error {
            self.shared.alert(&address, &error, "error");
            if self.alerts.blocked {
                self.mouth.needs_you(format!("{error_said}."), Some((address.as_str(), word)));
            }
        }
    }

    /// `t` as it was before a side question's panel came up, when that is all
    /// that blocks it (`aside::needs_nobody`): Claude Code reports a dialog as
    /// soon as anything of the session's waits behind one. So nothing below
    /// takes it for a session that waits for the user, or for one that
    /// stopped; what it did meanwhile is seen once the panel is gone.
    fn without_panel(&self, address: &str, t: &Value) -> Option<Value> {
        let known = lock(&self.seen).get(address).filter(|s| s.live).cloned();
        // (A row of `hc ls` names no program: as it was known.)
        let app = hc::agent_app(t).or_else(|| known.as_ref().map(|s| s.app.clone()));
        if hc::status_live(t) != SessionStatus::Blocked || app.as_deref() != Some("claude-code") {
            return None;
        }
        let was = known.map(|s| s.status);
        // (Blocked at the last look too: on something else, or the panel was left alone too long.)
        if was == Some(SessionStatus::Blocked) || !only_a_panel(address, &SessionStatus::Blocked) {
            return None;
        }
        let fits = |s: &SessionStatus| s.ready() || *s == SessionStatus::Working;
        let was = was.filter(fits).or_else(|| super::sessions::registry().get(address).map(|h| h.state).filter(fits)).unwrap_or(SessionStatus::Working);
        let mut t = t.clone();
        match t["status"].as_object_mut() {
            Some(s) => {
                s.insert("state".into(), was.word().into());
            }
            None => t["status"] = was.word().into(),
        }
        // (Its turn count went up for that all the same: `Asks::seen`.)
        t["behind_panel"] = true.into();
        Some(t)
    }

    /// A question a session asks, told to the user (`asks`): as a blocked
    /// session's notice, held for another space in focus as usual.
    /// (Only its first paragraph is spoken.)
    fn announce(&self, address: &str, text: &str) {
        let (name, space) = self.name_space(address);
        // Its session by its space and what it works on: as it is written, and as it is said.
        let (text, said) = crate::names::notice(text, space.as_deref(), &name);
        if self.held(address, &name, space.as_deref(), &text, "blocked", "alert") {
            return;
        }
        self.shared.alert(address, &text, "blocked");
        if self.alerts.blocked {
            self.mouth.needs_you(said.split("\n\n").next().unwrap_or_default(), None);
        }
    }

    /// How news of `kind` and `status` from `space` goes with the focus as
    /// it is now, and the focus (empty: none).
    fn gate(&self, space: Option<&str>, status: &str, kind: &str) -> (crate::spaces::Gate, String) {
        let focus = crate::spaces::focus_now(self.alerts.focus_hours);
        let news = crate::spaces::News::of(kind, status);
        (crate::spaces::gate(space, focus.as_deref(), news, self.alerts.held_urgent), focus.unwrap_or_default())
    }

    /// With a space in focus, news from another space is kept for later
    /// instead of spoken (or handed to the brain): true when it was. An agent
    /// there needing the user still gets a bell and what it needs.
    fn held(&self, address: &str, name: &str, space: Option<&str>, text: &str, status: &str, kind: &str) -> bool {
        let (gate, focus) = self.gate(space, status, kind);
        self.keep(gate, &focus, address, name, space, text, status, kind)
    }

    /// Keeps news the gate holds: true when it did.
    #[allow(clippy::too_many_arguments)]
    fn keep(&self, gate: crate::spaces::Gate, focus: &str, address: &str, name: &str, space: Option<&str>, text: &str, status: &str, kind: &str) -> bool {
        use crate::spaces::Gate;
        if matches!(gate, Gate::Speak | Gate::Through) {
            return false;
        }
        let space = space.unwrap_or("");
        let (a, n, sp, t, st, k) =
            (address.to_string(), name.to_string(), space.to_string(), text.to_string(), status.to_string(), kind.to_string());
        crate::history::later(move || crate::spaces::hold(&k, &a, &n, &sp, &t, Some(&st)));
        if gate == Gate::Urgent {
            self.mouth.needs_you(crate::spaces::needs_you_line(space, text), Some((address, status)));
        }
        eprintln!("[radar] held for {space} (focus: {focus}): {text}");
        true
    }

    /// Herdr's window shows only terminals placed in a space; `hc run`
    /// leaves them hidden. Sessions the brain starts belong on screen.
    fn show_if_ours(&self, address: &str, t: &Value) {
        if !self.alerts.show_sessions || t["labels"].get("herdr.space").is_some() {
            return;
        }
        let parent = t["parent"].as_str().unwrap_or("");
        // Started by a brain: the main one, or a space's own.
        let brain = hc::get(brain::NAME).and_then(|b| b["address"].as_str().map(String::from)).unwrap_or_default();
        if parent.is_empty() || (parent != brain && !super::brains::is_brain_address(parent)) {
            return;
        }
        let address = address.to_string();
        thread::spawn(move || {
            // Let it register before the window places it.
            thread::sleep(Duration::from_millis(800));
            match crate::show_terminal(&address) {
                Ok(()) => eprintln!("[radar] {address}: shown in a tab"),
                Err(e) => eprintln!("[radar] {address}: couldn't show it: {e:#}"),
            }
        });
    }

    /// A new Claude Code or Codex reports no status while a first-run
    /// question (trusting its folder) holds it: treat that as needing a person.
    fn check_startup(&self, address: &str, t: &Value) {
        // (Past an `env CLAUDE_CODE_ENABLE_TODO_TOOLS=1` before it: `accounts::command`.)
        let argv: Vec<&str> = t["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let program = crate::accounts::program_of(&argv).to_string();
        // (A brain's own first-run question is the tower's to answer: see `brain::settle`.)
        if !["claude", "codex"].contains(&program.as_str()) || brain::brain_of(t).is_some() || left_alone(t) {
            return;
        }
        let me = self.clone();
        let address = address.to_string();
        thread::spawn(move || {
            let (mut looks, mut answered) = (0, false);
            while looks < 12 {
                thread::sleep(Duration::from_secs(4));
                match me.trust_check(&address, answered) {
                    Trusted::Over => return,
                    Trusted::NotYet => looks += 1,
                    // (Another question may stand right behind it, and that one is the user's.)
                    Trusted::Answered => (looks, answered) = (looks + 1, true),
                    // (Its question is there, and somebody else at its terminal: that is no look.)
                    Trusted::Later => {}
                }
            }
        });
    }

    /// Whether a session still has to get past its folder-trust question.
    /// `answered`: the tower said yes to it already, so its words may still stand above.
    fn trust_check(&self, address: &str, answered: bool) -> Trusted {
        let Some(t) = hc::get(address) else { return Trusted::Over };
        if t["state"] != "live" || hc::status_word(&t).is_some() {
            return Trusted::Over;
        }
        let shown = hc::run(&["read", address, "--lines", "0"]).map(|o| o.stdout).unwrap_or_default();
        let screen = shown.to_lowercase();
        if !screen.contains("trust") {
            return Trusted::NotYet;
        }
        if answered && !still_asks(&shown) {
            return Trusted::NotYet;
        }
        let name = hc::spoken_name(&t);
        let folder = t["cwd"].as_str().unwrap_or("its folder");
        // A folder the tower made for it: the tower's to say yes to, nobody is asked.
        if super::asks::trust_prompt(&shown, folder) == Some(super::asks::Trust::Answer) {
            match super::asks::trust_ours(address, &name, &shown, folder) {
                super::asks::Ours::Answered => return Trusted::Answered,
                super::asks::Ours::Later => return Trusted::Later,
                super::asks::Ours::Users => {}
            }
        }
        let (asks, speech, job) = first_question(&shown, &name, folder);
        let report = Pending {
            address: address.to_string(),
            name: name.clone(),
            space: crate::spaces::space_of(&t),
            status: "blocked".into(),
            msg: format!("[watch] {address} ({name}) is waiting on its first-run question: {asks} It can't start until someone answers. Ask me before you answer it."),
            speech,
            kind: "alert".into(),
            at_ms: crate::history::now_ms(),
            ..Default::default()
        };
        let r = report.clone();
        let watched = self.watches.watched(address);
        if self.watches.fire(address, true, move |_| r).is_some() {
            let a = address.to_string();
            crate::history::later(move || crate::history::job_update(&a, crate::history::JobState::Blocked, &job));
        } else if !watched {
            self.watches.owe(report);
        }
        self.watches.kick();
        Trusted::Over
    }

    fn gone(&self, address: &str) {
        super::brains::gone(address);
        self.asks.seen(address, &Value::Null, &SessionStatus::Gone);
        // A decision all of whose sessions are gone is over, once it has been
        // gone a while: its conversation may go on in another terminal.
        self.decisions.session_gone_later(address);
        super::sessions::registry().forget(address);
        self.asks.forget_turn(address);
        let removed = lock(&self.seen).remove(address);
        if (address == brain::NAME || removed.as_ref().is_some_and(|_| hc::get(brain::NAME).is_none())) && !brain::is_up(brain::NAME) {
            self.shared.update(|s| s.brain = "absent".into());
        }
        // Gone while the tower looked: nothing owed at the next start for it.
        if removed.as_ref().is_some_and(|r| !r.app.is_empty()) {
            self.watches.seen(address, &SessionStatus::Gone);
            // A watched one's job is the watch's to move (below).
            if !self.watches.watched(address) {
                let a = address.to_string();
                crate::history::later(move || crate::history::job_follow(&a, crate::history::JobState::Exited, ""));
            }
        }
        if self.watches.watched(address) {
            let space = removed.as_ref().and_then(|r| r.space.clone());
            let name = removed.map(|r| r.name).unwrap_or_else(|| address.to_string());
            self.fire_watch(address, &name, space, &SessionStatus::Exited, "");
        }
    }

    /// A watched session stopped (`status`): its report goes out, once
    /// (`why` adds how it was found, e.g. while the tower was down).
    fn fire_watch(&self, address: &str, name: &str, space: Option<String>, status: &SessionStatus, why: &str) -> bool {
        // Asked of the queue and the ledger before the book is held (the queue tells through the book).
        let has_work = super::asks::has_work(address);
        // At a prompt it stands in the middle of its turn: the watch stays for the end.
        let prompt = *status == SessionStatus::Blocked;
        let fired = self.watches.fire(address, prompt, |w| {
            let (t, a) = (address.to_string(), w.note.clone());
            // What it said at the end of its turn (its hook): often all the brain needs.
            let said = super::sessions::registry().said_since(address, w.since_ms).filter(|_| !status.ended());
            // It stopped to wait for the user (to merge, approve, test), or
            // ended its turn on a PR (it waits for their merge): not done.
            // (Idle is not blocked: one that only says it is ready, with nothing asked of it, waits for nothing.)
            // (`on_pr`: it said no more than a PR's link. That is the user's only once GitHub says the PR is open.)
            let mut on_pr = false;
            let waits = said.as_deref().filter(|s| status.ready() && (has_work || !crate::questions::ready_only(s))).and_then(|s| {
                crate::questions::waits_for_user(s).or_else(|| {
                    on_pr = true;
                    crate::prs::links(s)
                        .first()
                        .map(|(repo, n)| format!("Merge PR #{n} ({repo}), which it opened: the chat shows it with a Merge button"))
                })
            });
            // On a tower's instruction, and nothing of it the user's: that tower is asked first, and nothing says it waits for them.
            let first = said.as_deref().filter(|_| waits.is_some() && !on_pr).and_then(|s| self.asks.asked_first(address, s));
            let asks = waits.clone().filter(|_| first.is_some());
            let waits = waits.filter(|_| first.is_none());
            // A status that says nothing for a job (none, a word not known): the turn is over, as the watch says.
            let job = match &waits {
                Some(_) => crate::history::JobState::Blocked,
                None => crate::history::JobState::of_session(status, true).unwrap_or(match status {
                    SessionStatus::Other(w) => crate::history::JobState::Other(w.clone()),
                    _ => crate::history::JobState::Done,
                }),
            };
            crate::history::later(move || crate::history::job_watched(&t, job, &a));
            let mut p = report(address, name, space.clone(), status, &w.note, why, "watch");
            if prompt {
                p.msg.push_str(" (Its watch goes on: the end of its turn is reported too.)");
            }
            if let Some(said) = said {
                let said: String = said.chars().take(1200).collect();
                let ask = match (&waits, &asks, &first) {
                    (Some(r), ..) => wait_ask(crate::tell::level().quiet(), r, !on_pr),
                    (None, Some(r), Some(tower)) => first_ask(r, tower),
                    _ => " Tell me what happened, briefly (read its screen only if that isn't enough).".to_string(),
                };
                p.msg = p.msg.replace(
                    " Read its screen and tell me what happened, briefly.",
                    &format!(" It ended its turn saying: \"{}\"{ask}", said.replace('"', "'")),
                );
            }
            if let Some(r) = &waits {
                lock(&self.waiting).insert(address.to_string());
                p.status = "blocked".into();
                p.speech = format!("{}.", crate::questions::wait_line(name, r));
            }
            p
        });
        if fired.is_none() {
            return false;
        }
        eprintln!("[radar] watch on {address} fired: {status}{why}");
        // The outbox thread hands it over (typing into the brain can take a
        // while; this thread follows Herdr's events).
        self.watches.kick();
        true
    }

    /// Hands what's owed to the brain: kept in the outbox until it takes it
    /// (said out loud once meanwhile). From a space out of focus, a report
    /// on work the user asked for goes through, marked so; other news is held.
    fn deliver_now(&self) {
        self.deliver_by(crate::tell::level(), &super::brains::Handing { shared: &self.shared, mouth: &self.mouth });
    }

    /// `deliver_by`, `note` handing each report to the one brain there is (its
    /// space, the words, whether they are for the record only).
    #[cfg(test)]
    fn deliver_with(&self, level: crate::tell::Level, note: &dyn Fn(Option<&str>, &str, bool) -> anyhow::Result<()>) {
        self.deliver_by(level, &note);
    }

    /// No brain is there for `p`. The user's own words in it that wait for
    /// minutes now: they hear so, once.
    fn nobody_there(&self, p: &mut Pending, now: u64) {
        let since = *p.tried_ms.get_or_insert(now);
        if p.theirs && !p.spoken && now.saturating_sub(since) >= WAITS_MS {
            p.spoken = true;
            self.shared.alert(&p.address, &p.speech, "blocked");
            self.mouth.needs_you(p.speech.clone(), None);
        }
    }

    /// The cards for words of the user's that may be in already
    /// (`Pending::unsure`): one each, for as long as nobody can tell and they
    /// haven't said. A card they put away without a word: it is left.
    fn ask_unsure(&self, to: &dyn super::brains::Hands) {
        let asked: Vec<Pending> = lock(&self.watches.book).outbox.iter().filter(|p| p.unsure.is_some()).cloned().collect();
        let now = crate::history::now_ms();
        let mut open = vec![];
        for p in asked {
            let card = p.unsure.clone().unwrap_or_default();
            let left = !card.is_empty() && self.decisions.get(&card).is_some_and(|d| d.closed_ms.is_some());
            let id = if left || p.going.as_ref().is_some_and(|g| to.arrived(g) == Some(true)) {
                None
            } else {
                let brain = to.whose(&p.to, p.space.as_deref());
                let said = crate::brains::unsure_card(&brain, &p.msg, &crate::failover::when(p.at_ms, now), p.at_ms);
                open.push(p.at_ms);
                Some(self.decisions.offer_unsure(p.at_ms, Some(said)).unwrap_or_default())
            };
            let mut b = lock(&self.watches.book);
            // (Not what they decided meanwhile: that one is theirs by now.)
            let Some(i) = b.outbox.iter().position(|o| o.at_ms == p.at_ms && o.unsure.as_ref() == Some(&card)) else { continue };
            match id {
                None => drop(b.outbox.remove(i)),
                Some(id) if id == card => continue,
                Some(id) => b.outbox[i].unsure = Some(id),
            }
            Watches::save(&b);
        }
        // What is known by now, was taken back, or is left of a run that stopped in between.
        for at in self.decisions.unsure_open().into_iter().filter(|at| !open.contains(at)) {
            self.decisions.offer_unsure(at, None);
        }
    }

    /// `deliver_now` at `level`, `to` handing each on. In order: once a brain
    /// couldn't take one, those after it for that brain wait too.
    fn deliver_by(&self, level: crate::tell::Level, to: &dyn super::brains::Hands) {
        // The brains one waits for already, and whether that is only somebody at their terminal.
        let mut waits = HashMap::<String, bool>::new();
        // Those of them that aren't there at all.
        let mut away = HashSet::<String>::new();
        self.watches.deliver(|p| {
            if p.kept() {
                let brain = to.whose(&p.to, p.space.as_deref());
                let now = crate::history::now_ms();
                if waits.contains_key(&brain) {
                    if away.contains(&brain) {
                        self.nobody_there(p, now);
                    }
                    return false;
                }
                // (The user took back what this brain was given last: it is stopped first.)
                if self.watches.stopping.load(Ordering::SeqCst) > 0 {
                    waits.insert(brain, true);
                    return false;
                }
                // It was being typed as the last run ended, or as hc gave no answer.
                match p.going.as_ref().map(|g| g.became(to.arrived(g), now)) {
                    Some(Became::In) => {
                        eprintln!("[radar] {brain} has it already: {}", crate::running::clip(&p.msg, 80));
                        return true;
                    }
                    Some(Became::Soon) => {
                        waits.insert(brain, true);
                        return false;
                    }
                    Some(Became::Unsure) if p.users() => {
                        eprintln!("[radar] nobody can tell whether {brain} has it, the user is asked: {}", crate::running::clip(&p.msg, 80));
                        p.unsure = Some(String::new());
                        return false;
                    }
                    Some(Became::Unsure) => (p.going, p.again) = (None, true),
                    Some(Became::Out) => p.going = None,
                    None => {}
                }
                return match to.kept(p, &|terminal, text| self.watches.going(p, terminal, text)) {
                    Ok(()) => {
                        eprintln!("[radar] {brain} has what was kept for it since {}: {}", crate::failover::when(p.at_ms, now), crate::running::clip(&p.msg, 80));
                        true
                    }
                    Err(e) if e.is::<crate::brain::TakenBack>() => true,
                    Err(e) => {
                        // (hc didn't say whether it typed it: its transcript does, in a while.)
                        if e.is::<crate::brain::MayBeIn>() {
                            p.going = lock(&self.watches.book).how(p);
                        }
                        if p.tried_ms.is_none() {
                            eprintln!("[radar] kept for {brain} ({e:#}): {}", crate::running::clip(&p.msg, 80));
                        }
                        p.tried_ms.get_or_insert(now);
                        if e.is::<crate::brain::Away>() {
                            self.nobody_there(p, now);
                            away.insert(brain.clone());
                        }
                        waits.insert(brain, e.is::<hc::NotFree>());
                        false
                    }
                };
            }
            // At its usage limit, a session is no error and doesn't wait for the user: the failover moves it, and says so once.
            if p.kind != "queue" && p.kind != "agenda" && matches!(p.status.as_str(), "error" | "blocked") && super::failover::at_limit(&p.address) {
                eprintln!("[radar] {} ({}) is at its usage limit: the failover has it; not told", p.address, p.name);
                let line = format!("{} hit its account's usage limit", crate::names::shown(p.space.as_deref(), &p.name));
                self.shared.record(&p.address, &line, &p.status);
                return true;
            }
            let news = p.msg.trim_start_matches("[watch] ").trim_start_matches("[queue] ").trim_start_matches("[agenda] ").to_string();
            let (gate, focus) = self.gate(p.space.as_deref(), &p.status, &p.kind);
            if self.keep(gate, &focus, &p.address, &p.name, p.space.as_deref(), &news, &p.status, &p.kind) {
                return true;
            }
            let through = (gate == crate::spaces::Gate::Through).then(|| p.space.clone().unwrap_or_default());
            let msg = match &through {
                Some(space) => through_focus(&p.msg, space, &focus),
                None => p.msg.clone(),
            };
            if let Some(space) = &through {
                eprintln!("[radar] through the focus ({focus}) from {space}: work the user asked for");
                if !p.speech.is_empty() && !p.speech.starts_with("In ") {
                    p.speech = format!("In {space}, {}", lower_first(&p.speech));
                }
            }
            // At a quiet level a finish, a delivery or other news is for the
            // record: the brain acts on it and nobody is told. What needs the
            // user (blocked, an error) is told at every level.
            // A wait the tower put in front of the user as a decision (told
            // once, in its own words): the plain "is waiting for you" beside
            // it is only written down.
            // (Or one it is blocked on that the user was told of already: 26 Nov, a trust prompt's
            // "needs you" and "is waiting for you" 2 s apart.)
            let decided = beside_decision(level, &p.status, lock(&self.waiting).contains(&p.address) || self.decisions.told_for(&p.address));
            // A session of this Mac at a prompt: the tower answers that itself, or shows it as a card. The
            // plain line is told when it still stands there in a while, and nobody was asked (`tell_stands`).
            let prompt = at_prompt(level, p);
            let record = crate::tell::for_record(level, &p.status) || decided || prompt;
            // (Not looked at since: the next look says whether it stands there.)
            if prompt && !p.spoken && self.blocked_now(&p.address, p.at_ms) != Some(false) {
                let line = format!("{} is {}", crate::names::shown(p.space.as_deref(), &p.name), say_status(&p.status));
                let said = crate::names::notice(&p.speech, p.space.as_deref(), &p.name).1;
                let stand = Stand { name: p.name.clone(), space: p.space.clone(), line, said, since_ms: p.at_ms };
                self.watches.stands(&p.address, stand);
            }
            let status_line = |p: &Pending| {
                if p.kind == "queue" || p.kind == "pr" || p.kind == "agenda" {
                    return;
                }
                let line = format!("{} is {}", crate::names::shown(p.space.as_deref(), &p.name), say_status(&p.status));
                if record { self.shared.record(&p.address, &line, &p.status) } else { self.shared.alert(&p.address, &line, &p.status) }
            };
            // To the brain of its space, when that space has one that can take it; else the main brain.
            let space = p.space.clone().or_else(|| lock(&self.seen).get(&p.address).and_then(|s| s.space.clone()));
            let brain = to.whose("", space.as_deref());
            let handed = match waits.get(&brain) {
                Some(true) => return false,
                Some(false) => Err(anyhow::anyhow!("what came before it waits too")),
                None => to.note(space.as_deref(), &crate::tell::note_at(level, &msg), record),
            };
            if let Err(e) = &handed {
                waits.entry(brain).or_insert(e.is::<hc::NotFree>());
            }
            match handed {
                Ok(()) => {
                    if !p.spoken {
                        status_line(p);
                    }
                    true
                }
                // Somebody else is at that brain's terminal for a moment: no reason to say it out loud meanwhile.
                Err(e) if e.is::<hc::NotFree>() => {
                    eprintln!("[radar] a report waits: {e:#}");
                    false
                }
                Err(e) => {
                    if !p.spoken {
                        eprintln!("[radar] the brain can't take it yet ({e:#}): {}", p.msg);
                        status_line(p);
                        if !p.speech.is_empty() && !record {
                            let said = crate::names::notice(&p.speech, p.space.as_deref(), &p.name).1;
                            let about = Some((p.address.as_str(), p.status.as_str()));
                            // What needs the user is a decision's sentence; the rest is news.
                            if crate::tell::needs_you(&p.status) { self.mouth.needs_you(said, about) } else { self.mouth.alert(said, about) }
                        }
                        p.spoken = true;
                    }
                    false
                }
            }
        });
        self.ask_unsure(to);
    }

    /// Whether a session is blocked, as this run last saw it. None: nobody
    /// looked since `since_ms`, when it was reported as blocked (a report
    /// can come before the radar's own look, which follows within a minute).
    fn blocked_now(&self, address: &str, since_ms: u64) -> Option<bool> {
        let seen = lock(&self.seen);
        let s = seen.get(address)?;
        let blocked = s.live && s.status == SessionStatus::Blocked;
        (blocked || s.at_ms >= since_ms).then_some(blocked)
    }

    /// Watched sessions that stopped at a prompt a few seconds ago and still
    /// stand there: their report goes out now. One that went on keeps its
    /// watch, for the end of its turn.
    fn fire_prompts(&self, now_ms: u64) {
        let stands: Vec<(String, u64)> = lock(&self.prompts).iter().map(|(a, at)| (a.clone(), *at)).collect();
        for (a, at) in stands {
            let gone = self.blocked_now(&a, 0) != Some(true);
            if !gone && now_ms.saturating_sub(at) < PROMPT_STANDS_MS {
                continue;
            }
            {
                let mut p = lock(&self.prompts);
                // (Another prompt meanwhile: its time counts.)
                if p.get(&a) != Some(&at) {
                    continue;
                }
                p.remove(&a);
            }
            if !gone && self.watches.watched(&a) {
                let (name, space) = self.name_space(&a);
                self.fire_watch(&a, &name, space, &SessionStatus::Blocked, "");
            }
        }
    }

    /// The sessions that still stand at the prompt their report was about,
    /// with no card for it: the user hears of them now, once.
    fn tell_stands(&self, now_ms: u64) {
        let told = self.watches.still_stand(|a, s| {
            let dialogs: Vec<String> = self.asks.list().into_iter().filter(|q| q.session == a && q.kind != "text").map(|q| q.id).collect();
            book::stand_now(s, now_ms, self.blocked_now(a, s.since_ms), self.decisions.asks_about_prompt(a, &dialogs, s.since_ms))
        });
        for (a, s) in told {
            eprintln!("[radar] {a} ({}) still stands at its prompt, and no card asks about it: told", s.name);
            if self.held(&a, &s.name, s.space.as_deref(), &s.line, "blocked", "watch") {
                continue;
            }
            self.shared.alert(&a, &s.line, "blocked");
            if self.alerts.blocked {
                self.mouth.needs_you(s.said, Some((a.as_str(), "blocked")));
            }
        }
    }

    /// A watch set just now: the session may have finished already (before
    /// the watch was asked for). A prompt sent just now has started within a
    /// few seconds.
    fn recheck(&self, terminal: &str) {
        let me = self.clone();
        let terminal = terminal.to_string();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(3));
            let Some(t) = hc::get(&terminal) else { return };
            let status = hc::status_live(&t);
            let turned = me.watches.watch(&terminal).and_then(|w| w.turn).zip(hc::turn(&t)).is_some_and(|(a, b)| b > a);
            if !matches!(status, SessionStatus::Done | SessionStatus::Blocked | SessionStatus::Error | SessionStatus::Exited)
                && !(turned && status == SessionStatus::Idle)
            {
                return;
            }
            if only_a_panel(&terminal, &status) {
                return;
            }
            me.fire_watch(&terminal, &hc::spoken_name(&t), crate::spaces::space_of(&t), &status, "");
        });
    }

    /// At start: what finished, blocked or ended while the voice was down,
    /// among the watched sessions (`before`: the book as the last run left
    /// it) and those with an open job.
    fn reconcile(&self, before: Book) {
        // Let the brain's terminal settle when everything is starting at once.
        thread::sleep(Duration::from_secs(2));
        let mut now: BTreeMap<String, Now> = BTreeMap::new();
        let mut facts: HashMap<String, Value> = HashMap::new();
        let mut called: HashMap<String, (String, Option<String>)> = HashMap::new();
        let mut reached: Vec<String> = vec![];
        let mut lists = vec![(None, hc::list_on(None))];
        if before.watches.keys().any(|k| k.contains('/')) || self.alerts.remote_poll_secs > 0 {
            for m in hc::machines() {
                let l = hc::list_on(Some(&m));
                lists.push((Some(m), l));
            }
        }
        for (m, list) in lists {
            let Ok(list) = list else { continue };
            reached.push(m.map(|m| format!("{m}/")).unwrap_or_default());
            for row in list {
                let a = row.address.clone();
                // Each session here is read whole: a row says neither its name and space as the user knows them,
                // nor when its terminal was made, nor that only background work is left of its turn.
                let whole = if a.contains('/') || row.status.is_none() && !before.watches.contains_key(&a) { None } else { row.whole() };
                called.insert(a.clone(), whole.as_ref().map_or_else(|| (hc::spoken_name(&row.thin()), row.space().map(String::from)), |t| (hc::spoken_name(t), crate::spaces::space_of(t))));
                let t = whole.unwrap_or_else(|| row.thin());
                let status = at_start(&a, hc::status(&t), before.seen.get(&a));
                now.insert(
                    a.clone(),
                    Now {
                        live: row.live,
                        status,
                        created_ms: hc::created_ms(&t),
                        turn: hc::turn(&t),
                    },
                );
                facts.insert(a, t);
            }
        }
        let reachable = |a: &str| match a.split_once('/') {
            Some((m, _)) => reached.contains(&format!("{m}/")),
            None => reached.iter().any(String::is_empty),
        };
        let jobs: Vec<OpenJob> = crate::history::jobs(&crate::history::load())
            .into_iter()
            .filter(|j| j.open())
            .map(|j| OpenJob { session: j.session, status: j.status, title: j.title })
            .collect();
        let owed = book::reconcile(&before, &jobs, &now, reachable);
        // A turn that ended while the tower was down (a higher turn count than the
        // last run looked at): its end is looked at now, as if the radar saw it.
        for (a, n) in now.iter().filter(|(a, n)| !a.contains('/') && n.live && n.status.ready()) {
            let Some(turn) = n.turn else { continue };
            if !self.asks.missed_turn(a, n.created_ms, turn, crate::history::now_ms()) {
                continue;
            }
            let Some(t) = hc::get(a).or_else(|| facts.get(a).cloned()) else { continue };
            eprintln!("[radar] {a} ended a turn while the tower was down: its end is looked at now");
            self.asks.finished(a, &t, self.waiting.clone());
        }
        eprintln!("[radar] start: {} watch(es), {} open job(s), {} owed", before.watches.len(), jobs.len(), owed.len());
        let name_of = |a: &str| called.get(a).map_or_else(|| a.to_string(), |(name, _)| name.clone());
        let space_of = |a: &str| called.get(a).and_then(|(_, space)| space.clone());
        for o in owed {
            match o {
                Owed::Watch { address, status, was } => {
                    let why = down_why(&status, &was);
                    self.fire_watch(&address, &name_of(&address), space_of(&address), &status, &why);
                }
                Owed::Job { address, status, was, title } => {
                    let name = name_of(&address);
                    let p = report(&address, &name, space_of(&address), &status, &title, &down_why(&status, &was), "watch");
                    if self.watches.owe(p)
                        && let Some(job) = crate::history::JobState::of_session(&status, true)
                    {
                        crate::history::later(move || crate::history::job_follow(&address, job, ""));
                    }
                }
            }
        }
        self.watches.kick();
    }

    fn publish(&self) {
        let mut agents: Vec<AgentLine> = lock(&self.seen)
            .iter()
            .filter(|(_, s)| s.live && !s.app.is_empty())
            .map(|(a, s)| AgentLine {
                address: a.clone(),
                name: s.name.clone(),
                status: s.status.word().to_string(),
                app: s.app.clone(),
                account: s.account.clone(),
                question: None,
                folder: s.cwd.clone(),
                queued: 0,
                waiting: vec![],
                jobs: super::running::jobs_of(a),
                servers: super::running::servers_of(a),
                browsers: super::running::browsers_of(a),
                progress: super::running::progress_of(a).filter(|_| s.status.word() == "working"),
                tasks: super::running::tasks_of(a),
            })
            .filter(|a| !a.name.starts_with("tower"))
            .collect();
        let waiting = super::sendq::waiting_counts();
        let mut lines = super::sendq::waiting_lines();
        for a in &mut agents {
            a.queued = waiting.get(&a.address).copied().unwrap_or(0);
            a.waiting = lines.remove(&a.address).unwrap_or_default();
        }
        agents.sort_by(|a, b| a.address.cmp(&b.address));
        for set in self.asks.list() {
            if let Some(a) = agents.iter_mut().find(|a| a.address == set.session) {
                a.question = Some(set.id);
            }
        }
        self.shared.update(|s| s.agents = agents);
    }
}

/// A report on a watched (or job) session for the brain.
fn report(address: &str, name: &str, space: Option<String>, status: &SessionStatus, asked: &str, why: &str, kind: &str) -> Pending {
    let what = if asked.is_empty() { String::new() } else { format!(" You had asked it: {asked}.") };
    let (msg, speech) = if status.ended() {
        (format!("[watch] {address} ({name}) has exited{why}.{what} Tell me briefly."), format!("{name} has exited."))
    } else {
        (
            format!("[watch] {address} ({name}) is now {status}{why}.{what} Read its screen and tell me what happened, briefly."),
            format!("{name} is {}.", say_status(status.word())),
        )
    };
    Pending {
        address: address.into(),
        name: name.into(),
        space,
        status: status.word().to_string(),
        msg,
        speech,
        kind: kind.into(),
        at_ms: crate::history::now_ms(),
        ..Default::default()
    }
}

/// What a watch's report asks of the brain when its session waits for the
/// user (`request`). At a quiet level the tower has made that a decision and
/// told the user itself: the brain neither tells nor raises it again.
/// `shown`: the tower has done so. False for a turn that only ended on a
/// PR's link: its decision comes when GitHub says the PR is open, and when
/// GitHub can't be asked there is none, so the brain checks and raises it.
fn wait_ask(quiet: bool, request: &str, shown: bool) -> String {
    let request = request.replace('"', "'");
    if quiet && !shown {
        format!(
            " It ended its turn on a PR: \"{request}\". The tower puts an open PR in front of the user itself, as a merge decision. Look at `tower decisions` once: if that PR is there, do nothing; if it isn't (GitHub couldn't be asked, or it was taken out before), raise it with `tower raise <its address> --why merge \"<the PR and what the user should do>\"`."
        )
    } else if quiet {
        format!(" It is waiting for the user to act: \"{request}\". The tower has put that in front of the user itself, as a decision, and said it once: don't raise it again.")
    } else {
        format!(" It is waiting for the user to act: \"{request}\". Tell the user plainly what they need to do (with the PR or link if there is one).")
    }
}

/// What the report says when `tower`'s instruction started the turn, so that
/// what the session asks (`request`) is that tower's to answer first.
fn first_ask(request: &str, tower: &str) -> String {
    format!(
        " It asks: \"{}\". This turn was on an instruction of {tower}, so that is asked of {tower}, not of the user: it gets it as [question-text]. Tell the user nothing of it.",
        request.replace('"', "'")
    )
}

/// A report that a session waits for the user (`blocked`), when its turn
/// ended waiting for them (`waits`: that is a decision, which the tower
/// tells them of once): at a quiet level the plain "is waiting for you" is
/// not said beside it.
fn beside_decision(level: crate::tell::Level, status: &str, waits: bool) -> bool {
    level.quiet() && status == "blocked" && waits
}

/// `msg` from `space`, which isn't the one in focus: the brain is told so, and
/// to pass it on, unless it is only for the tower that gets it.
fn through_focus(msg: &str, space: &str, focus: &str) -> String {
    if msg.ends_with(crate::agenda::TOWERS_ONLY) { msg.to_string() } else { format!("{msg}{}", crate::spaces::out_of_focus(space, focus)) }
}

/// A report on a session of this Mac that stands at a prompt, at a quiet
/// level. Not the first-run question (`trust_check`: it reports no status, so
/// nobody could tell whether it still stands), nor another machine's session,
/// whose prompts the tower doesn't read.
fn at_prompt(level: crate::tell::Level, p: &Pending) -> bool {
    level.quiet() && p.status == "blocked" && matches!(p.kind.as_str(), "watch" | "job") && !p.address.contains('/')
}

/// How a report found at start came about.
fn down_why(status: &SessionStatus, was: &SessionStatus) -> String {
    let was = if *was == SessionStatus::Starting || was == status { String::new() } else { format!("; it was {was} when last seen") };
    if status.ended() { format!(" while the tower was down{was}") } else { format!(" (this happened while the tower was down{was})") }
}

/// A test session: labelled `tower.test`, or named `qfix-…`. It never raises
/// an alert, a trust notice or a question (start one with
/// `hc run --label tower.test=1 --name qfix-…`).
pub fn is_test(t: &Value) -> bool {
    t["labels"].get("tower.test").is_some() || t["name"].as_str().is_some_and(|n| n.starts_with("qfix-"))
}

/// A daemon started to test the tower (`HERDER_TOWER_TEST=1`, beside the
/// real one, with its own HERDER_TOWER_HOME/STATE/DATA).
pub fn test_daemon() -> bool {
    std::env::var_os("HERDER_TOWER_TEST").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Whether a session of this Mac is blocked by nothing but a side question's panel (`aside`).
fn only_a_panel(address: &str, status: &SessionStatus) -> bool {
    *status == SessionStatus::Blocked && !address.contains('/') && super::aside::needs_nobody(address, super::aside::screen_of(address).as_deref())
}

/// What `address` counts as at a start of the tower: blocked by nothing but a side question's panel, it is what the
/// last run saw it do before that (`was`), or at work.
fn at_start(address: &str, status: SessionStatus, was: Option<&SessionStatus>) -> SessionStatus {
    if !only_a_panel(address, &status) {
        return status;
    }
    was.filter(|s| **s != SessionStatus::Blocked).cloned().unwrap_or(SessionStatus::Working)
}

/// A session this daemon leaves alone (no alerts, cards, reports or jobs):
/// test sessions for the real tower, and every other session for a test
/// daemon, so the two never answer, announce or report the same session.
pub fn left_alone(t: &Value) -> bool {
    is_test(t) != test_daemon()
}

/// "Mediaroom is done." → "mediaroom is done." (after "In <space>, ").
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) if c.clone().next().is_some_and(char::is_lowercase) => f.to_lowercase().chain(c).collect(),
        _ => s.to_string(),
    }
}

fn say_status(status: &str) -> &str {
    match status {
        "blocked" => "waiting for you",
        "done" | "idle" => "done",
        "error" => "stuck on an error",
        "" => "stopped",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::is_test;
    use serde_json::json;

    /// The tower starts while a side question's panel stands somewhere: that session isn't blocked, so nothing is
    /// told of it. With anything else there it is.
    /// Not every first-run question with trust in it is the folder's: what is told of it is its own words. And
    /// one right behind the folder's, which the tower answered, isn't lost: the look goes on.
    #[test]
    fn a_first_run_question_is_told_in_its_own_words() {
        let rule = "─".repeat(60);
        let imports = format!("{rule}\n  Allow external CLAUDE.md file imports?\n  Only use this with files you trust.\n  ❯ No, disable external imports\n    Yes, allow external imports\n");
        let folder = format!("{rule}\n Trust this folder?\n /w/shop\n ❯ No, exit\n   Yes, I trust this folder\n");
        let (asks, speech, job) = super::first_question(&imports, "The shop session", "/w/shop");
        assert_eq!(asks, "\"Allow external CLAUDE.md file imports?\"");
        assert_eq!((speech.as_str(), job.as_str()), ("The shop session is asking: Allow external CLAUDE.md file imports?", "asks: Allow external CLAUDE.md file imports?"));
        let codex = " Trust this folder? Codex can read, edit, and run files here.\n › 1. Trust and continue\n   2. Open restricted";
        for screen in [folder.as_str(), codex] {
            assert!(super::first_question(screen, "The shop session", "/w/shop").0.contains("may it trust the folder /w/shop?"), "{screen}");
        }
        assert!(super::still_asks(&format!("{folder}{imports}")) && super::still_asks(&folder));
        // Its words above the prompt are none any more.
        assert!(!super::still_asks(&format!("{folder}{rule}\n❯ \n{rule}\n")) && !super::still_asks(" Trust this folder?\n starting"));
    }

    #[test]
    fn at_a_start_a_side_questions_panel_blocks_nobody() {
        use super::{SessionStatus, at_start};
        use crate::daemon::aside::SCREENS;
        let [blocked, idle, working] = ["blocked", "idle", "working"].map(SessionStatus::parse);
        let panel = crate::daemon::progress::tests::drawn(&[], "is the roof tight?", "    It is.", "c to copy \u{b7} f to fork \u{b7} esc to close");
        SCREENS.lock().unwrap().extend([("tw-start1".to_string(), panel), ("tw-start2".into(), "A drawing of a boat.".into())]);
        let counts = |at: &str, status: &SessionStatus, was: Option<&SessionStatus>| at_start(at, status.clone(), was);
        assert_eq!(counts("tw-start1", &blocked, Some(&idle)), idle);
        assert_eq!((counts("tw-start1", &blocked, None), counts("tw-start1", &blocked, Some(&blocked))), (working.clone(), working));
        assert_eq!((counts("tw-start2", &blocked, Some(&idle)), counts("far/tw-start1", &blocked, Some(&idle))), (blocked.clone(), blocked));
        assert_eq!(counts("tw-start1", &idle, None), idle);
        for at in ["tw-start1", "tw-start2"] {
            SCREENS.lock().unwrap().remove(at);
        }
    }

    /// Somebody else is at a tower's terminal as a report is handed over: it waits in the outbox, and isn't said
    /// out loud meanwhile, as when that tower can't take it. The others get theirs in the same round.
    #[test]
    fn a_report_waits_for_whoever_is_at_its_towers_terminal() {
        let (r, said) = radar();
        for (a, space) in [("tw-n1", "shop"), ("tw-n2", "site")] {
            super::lock(&r.watches.book).watches.insert(a.into(), super::Watch::default());
            assert!(r.fire_watch(a, "menu", Some(space.into()), &crate::hc::SessionStatus::Done, ""));
        }
        let given = std::cell::RefCell::new(vec![]);
        let round = |free: bool| {
            r.deliver_with(crate::tell::Level::Everything, &|space, _, _| {
                if space == Some("shop") && !free {
                    return Err(crate::hc::NotFree::test("tw-tower"));
                }
                given.borrow_mut().push(space.unwrap().to_string());
                Ok(())
            });
            super::lock(&r.watches.book).outbox.iter().map(|p| (p.address.clone(), p.spoken)).collect::<Vec<_>>()
        };
        assert_eq!(round(false), [("tw-n1".to_string(), false)]);
        assert_eq!(round(false), [("tw-n1".to_string(), false)]);
        assert!(said.try_recv().is_err(), "nothing is said for it");
        assert_eq!((round(true).len(), given.into_inner()), (0, vec!["site".to_string(), "shop".to_string()]));
    }

    /// The Mac restarted, and only a shell stands under the main tower's name: what is meant for it is kept, and
    /// goes in once it runs, in the order it came, once. Another space's tower has its own meanwhile.
    #[test]
    fn what_is_kept_for_a_tower_goes_in_once_it_runs_in_order_and_once() {
        use super::super::book::{ASKED, KEPT, Pending};
        let (r, said) = radar();
        let p = |kind: &str, space: Option<&str>, msg: &str, at_ms: u64| Pending { kind: kind.into(), space: space.map(String::from), msg: msg.into(), at_ms, ..Default::default() };
        let now = crate::history::now_ms();
        r.watches.keep_for_brain(p(KEPT, None, "[question] one", now - 9));
        r.watches.keep_for_brain(p(ASKED, None, "deploy it", now - 8));
        r.watches.keep_for_brain(p(KEPT, Some("shop"), "[question] shop's", now - 7));
        assert!(r.watches.owe(Pending { status: "done".into(), address: "tw-k1".into(), ..p("watch", None, "[watch] tw-k1 is now done", now - 6) }));
        r.watches.keep_for_brain(p(ASKED, None, "deploy it", now - 5));
        r.watches.keep_for_brain(p(ASKED, None, "and tell me", now - 4));
        let given = std::cell::RefCell::new(vec![]);
        // `free`: how many the main tower takes before it is gone again.
        let round = |free: usize| {
            let left = std::cell::Cell::new(free);
            r.deliver_with(crate::tell::Level::Decisions, &|space, text, _| {
                if space.is_none() {
                    if left.get() == 0 {
                        return Err(crate::brain::Away::Absent.into());
                    }
                    left.set(left.get() - 1);
                }
                given.borrow_mut().push(text.to_string());
                Ok(())
            });
            given.take()
        };
        assert_eq!(round(0), ["[question] shop's"]);
        assert!(round(0).is_empty(), "tried again, and nothing goes in twice");
        // The user takes one back meanwhile.
        assert!(r.watches.unkeep(now - 5) == Some(super::Had::None) && r.watches.unkeep(now - 5).is_none());
        // It is there for one, and gone: the others wait on, and don't overtake.
        assert_eq!(round(1), ["[question] one"]);
        let rest = round(9);
        assert_eq!(rest.iter().map(|t| t.split(" (").next().unwrap()).collect::<Vec<_>>()[..1], ["deploy it"]);
        assert!(rest[1].starts_with("[watch] tw-k1 is now done") && rest[2] == "and tell me" && rest.len() == 3, "{rest:?}");
        assert!(round(9).is_empty(), "once");
        assert!(said.try_recv().is_err(), "nothing of it is said out loud");
    }

    /// It comes up in the middle of a round: what came later doesn't overtake what it couldn't take a moment ago.
    #[test]
    fn a_tower_that_comes_up_during_a_round_gets_them_in_order() {
        use super::super::book::{KEPT, Pending};
        let now = crate::history::now_ms();
        let refusals: [fn() -> anyhow::Error; 2] = [|| crate::brain::Away::Starting.into(), || crate::hc::NotFree::test("t1").into()];
        for (i, refuses) in refusals.into_iter().enumerate() {
            let (r, said) = radar();
            for (msg, at_ms) in [("one", now - 3), ("two", now - 2)] {
                r.watches.keep_for_brain(Pending { kind: KEPT.into(), msg: msg.into(), at_ms, ..Default::default() });
            }
            let report = Pending { kind: "watch".into(), status: "done".into(), address: "tw-k9".into(), name: "menu".into(), msg: "[watch] tw-k9 is now done".into(), speech: "Menu is done.".into(), at_ms: now - 1, ..Default::default() };
            assert!(r.watches.owe(report));
            let (asked, given) = (std::cell::Cell::new(0), std::cell::RefCell::new(vec![]));
            let round = || {
                r.deliver_with(crate::tell::Level::Everything, &|_, text, _| {
                    asked.set(asked.get() + 1);
                    if asked.get() == 1 {
                        return Err(refuses());
                    }
                    given.borrow_mut().push(text.split(' ').next_back().unwrap_or("").to_string());
                    Ok(())
                });
                given.take()
            };
            assert_eq!((round(), asked.get()), (vec![], 1), "asked once, and nothing after it");
            // Where no tower is, the user hears of a finish meanwhile; somebody at its terminal for a moment is no reason to.
            assert_eq!(said.try_iter().count(), 1 - i);
            let then = round();
            assert_eq!((then.len(), &then[..2]), (3, &["one".to_string(), "two".to_string()][..]));
        }
    }

    /// They take it back while what came before it goes in: it isn't typed then, and it isn't kept again.
    #[test]
    fn words_taken_back_during_a_round_do_not_go_in() {
        use super::super::book::{ASKED, Pending};
        let (r, _said) = radar();
        let now = crate::history::now_ms();
        for (msg, at_ms) in [("first", now - 3), ("second", now - 2), ("third", now - 1)] {
            r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: msg.into(), at_ms, ..Default::default() });
        }
        let given = std::cell::RefCell::new(vec![]);
        r.deliver_with(crate::tell::Level::Decisions, &|_, text, _| {
            assert!(r.watches.unkeep(now - 2) == Some(super::Had::None) || !given.borrow().is_empty());
            given.borrow_mut().push(text.to_string());
            Ok(())
        });
        assert_eq!(given.take(), ["first", "third"]);
        // Taken back in the very moment it couldn't go in: not put back for the next round. (That no brain has it
        // isn't said: by then nobody knows.)
        r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: "fourth".into(), at_ms: now, ..Default::default() });
        r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| {
            assert_eq!(r.watches.unkeep(now), Some(super::Had::Maybe));
            Err(crate::brain::Away::Starting.into())
        });
        assert!(!r.watches.keeps(|_| true));
    }

    /// What the user said waits however long; a note is stale after a day, as every report.
    #[test]
    fn the_users_kept_words_are_never_dropped() {
        use super::super::book::{ASKED, Book, KEPT, Pending, STALE_MS};
        let mut b = Book::default();
        for kind in [ASKED, KEPT] {
            b.owe(Pending { kind: kind.into(), msg: kind.into(), at_ms: 1, ..Default::default() });
        }
        // (Their answer to a card, in a note for a tower.)
        b.owe(Pending { kind: KEPT.into(), msg: "[card] they said yes".into(), at_ms: 1, theirs: true, ..Default::default() });
        assert!(b.drop_stale(STALE_MS * 3) && !b.drop_stale(STALE_MS * 3));
        assert_eq!(b.outbox.iter().map(|p| (p.kind.as_str(), p.theirs)).collect::<Vec<_>>(), [(ASKED, false), (KEPT, true)]);
        // On disk as it is, and read back; a report has nothing of it.
        let text = serde_json::to_string(&Pending { kind: "watch".into(), ..Default::default() }).unwrap();
        assert!(!text.contains("aloud") && !text.contains("record"), "{text}");
        let one = Pending { kind: ASKED.into(), to: "tower".into(), source: "phone:x".into(), phone: Some("x".into()), aloud: true, ..Default::default() };
        assert_eq!(serde_json::from_str::<Pending>(&serde_json::to_string(&one).unwrap()).unwrap(), one);
    }

    /// The user answers a card whose session is gone, and no tower runs for more than a day: the first one that
    /// does has the answer, and when they gave it. They hear once that it waits.
    #[test]
    fn the_users_answer_in_a_note_waits_for_days_and_says_when_it_was() {
        use super::super::book::{KEPT, Pending, STALE_MS};
        let (r, said) = radar();
        let now = crate::history::now_ms();
        let note = |msg: &str, theirs: bool| Pending { kind: KEPT.into(), msg: msg.into(), at_ms: now - STALE_MS - 3_600_000, theirs, speech: if theirs { "Your answer waits.".into() } else { String::new() }, ..Default::default() };
        // (Behind another note, which goes in first.)
        r.watches.keep_for_brain(note("[question] of long ago", false));
        r.watches.keep_for_brain(Pending { at_ms: now, speech: "Not the user's.".into(), ..note("[question] of today", false) });
        r.watches.keep_for_brain(note("[card] The user answered card d1: \"yes\".", true));
        let away = |r: &super::Radar| r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| Err(crate::brain::Away::Absent.into()));
        away(&r);
        assert!(said.try_recv().is_err(), "it may only just be starting");
        // Minutes later, in this run of the daemon.
        super::lock(&r.watches.book).outbox.iter_mut().for_each(|p| p.tried_ms = Some(now - super::WAITS_MS));
        // (A tower that is there and can't take it just now is no missing one.)
        r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| anyhow::bail!("status_mismatch"));
        assert!(said.try_recv().is_err());
        for n in [1, 0, 0] {
            away(&r);
            assert_eq!(said.try_iter().count(), n);
        }
        let given = std::cell::RefCell::new(vec![]);
        r.deliver_with(crate::tell::Level::Decisions, &|_, text, _| Ok(given.borrow_mut().push(text.to_string())));
        let given = given.into_inner();
        assert!(given.len() == 2 && given[0] == "[question] of today", "{given:?}");
        assert!(given[1].starts_with("[card] The user answered card d1: \"yes\". (The user said this ") && given[1].ends_with("when no tower ran: handed on now.)"), "{given:?}");
        // Said a moment ago: nothing to add.
        assert_eq!(Pending { at_ms: now, ..note("x", true) }.words(now + 5_000), "x");
    }

    /// A brain of a test's own, and the transcript it writes: what `says` tells of it (None: nobody can read it).
    struct Brain<'a> {
        has: &'a std::cell::RefCell<Vec<String>>,
        says: bool,
        /// What `kept` does once its text is on the way (`has` it or not).
        then: &'a dyn Fn(&str) -> anyhow::Result<()>,
    }

    impl crate::daemon::brains::Hands for Brain<'_> {
        fn whose(&self, _: &str, _: Option<&str>) -> String {
            "tower".into()
        }
        fn note(&self, _: Option<&str>, _: &str, _: bool) -> anyhow::Result<()> {
            Ok(())
        }
        fn kept(&self, p: &super::Pending, going: &dyn Fn(&str, &str) -> bool) -> anyhow::Result<()> {
            let words = p.words(crate::history::now_ms());
            anyhow::ensure!(going("", &words), crate::brain::TakenBack);
            (self.then)(&words)
        }
        fn arrived(&self, g: &super::Going) -> Option<bool> {
            self.says.then(|| self.has.borrow().contains(&g.text))
        }
    }

    /// The daemon is ended at every step in which the user's words and a note go in: before the first key, as they are
    /// typed, and before it is written down that they are in. The next one never types a text again that is in, and
    /// loses none. Where nobody can tell, the user is asked about their words, and a mere note goes in again.
    #[test]
    fn a_stop_at_any_step_of_going_in_neither_loses_nor_doubles_the_users_words() {
        use super::super::book::{ASKED, Book, GOES_MS, KEPT, Pending};
        let now = crate::history::now_ms();
        let of = |kind: &str| Pending { kind: kind.into(), theirs: kind == "theirs", msg: "merge the boats".into(), at_ms: now, ..Default::default() };
        let kinds = [of(ASKED), Pending { kind: KEPT.into(), ..of("theirs") }, of(KEPT)];
        for (kind, one) in kinds.iter().enumerate() {
            for (step, says) in [0, 1, 2, 3].into_iter().flat_map(|s| [(s, true), (s, false)]) {
                let what = format!("kind {kind}, stopped at step {step}, transcript {says}");
                let has = std::cell::RefCell::new(vec![]);
                let (r, _said) = radar();
                r.watches.keep_for_brain(one.clone());
                let disk = || serde_json::to_string(&*super::lock(&r.watches.book)).unwrap();
                let left = std::cell::RefCell::new(disk());
                r.deliver_by(crate::tell::Level::Decisions, &Brain { has: &has, says, then: &|text| {
                    // 1: written down, and no key yet. 2: typed, and not written down.
                    if step == 1 { *left.borrow_mut() = disk() }
                    if step >= 2 { has.borrow_mut().push(text.into()) }
                    if step == 2 { *left.borrow_mut() = disk() }
                    Ok(())
                } });
                if step == 3 { *left.borrow_mut() = disk() }

                // The next daemon, at once and once hc can't be at it any more.
                let (next, _said) = radar();
                *super::lock(&next.watches.book) = serde_json::from_str::<Book>(&left.borrow()).unwrap();
                let typed = std::cell::RefCell::new(vec![]);
                let brain = Brain { has: &has, says, then: &|text| { has.borrow_mut().push(text.into()); Ok(typed.borrow_mut().push(text.to_string())) } };
                let round = || next.deliver_by(crate::tell::Level::Decisions, &brain);
                let age = |ms: u64| super::lock(&next.watches.book).outbox.iter_mut().for_each(|p| if let Some(g) = &mut p.going { g.at_ms -= ms });
                round();
                if step == 1 || step == 2 && !says {
                    assert!(typed.borrow().is_empty() && next.watches.keeps(|_| true), "{what}: hc may be at it still");
                    assert!(next.decisions.unsure_open().is_empty(), "{what}");
                }
                age(GOES_MS);
                round();
                round();
                let times = has.borrow().iter().filter(|t| t.starts_with("merge the boats")).count();
                if (step == 1 || step == 2) && !says {
                    if one.users() {
                        assert_eq!((typed.borrow().len(), next.decisions.unsure_open()), (0, vec![now]), "{what}: they are asked, and nothing is typed");
                    } else {
                        assert!(typed.borrow().len() == 1 && typed.borrow()[0].ends_with(crate::brain::MAY_BE_IN), "{what}: {typed:?}");
                    }
                } else {
                    assert_eq!((times, next.decisions.unsure_open().len()), (1, 0), "{what}: in once, and nobody is asked");
                    assert!(!has.borrow()[0].contains(crate::brain::MAY_BE_IN) && super::lock(&next.watches.book).outbox.is_empty(), "{what}");
                }
            }
        }
    }

    /// What the user hears of words that may be in already, and what each of their answers does, with a stop of the
    /// daemon at every step of that too.
    #[test]
    fn the_user_decides_about_words_that_may_be_in() {
        use super::super::book::{ASKED, Book, GOES_MS, Pending};
        let now = crate::history::now_ms();
        let has = std::cell::RefCell::new(vec![]);
        let typed = std::cell::RefCell::new(vec![]);
        let then = |text: &str| Ok(typed.borrow_mut().push(text.to_string()));
        let brain = |says: bool| Brain { has: &has, says, then: &then };
        let going = super::Going { at_ms: now - GOES_MS, text: "[voice] merge the boats".into(), places: vec![] };
        let asked = || {
            let (r, said) = radar();
            r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: "merge the boats".into(), at_ms: now - 7_200_000, going: Some(going.clone()), ..Default::default() });
            r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: "and paint them".into(), at_ms: now, ..Default::default() });
            r.deliver_by(crate::tell::Level::Decisions, &brain(false));
            (r, said)
        };
        let (r, _said) = asked();
        assert_eq!(typed.take(), ["and paint them"], "it holds up nothing else");
        assert!(!r.watches.keeps(|_| true));
        let card = r.decisions.get(super::lock(&r.watches.book).outbox[0].unsure.as_ref().unwrap()).unwrap();
        assert!(card.title.starts_with("The main tower may not have what you said ") && card.detail.contains("merge the boats"), "{card:?}");
        assert_eq!(card.options.iter().map(|o| (o.label.as_str(), o.pick)).collect::<Vec<_>>(), [("Send it again", false), ("Leave it", false)]);
        // Another run of the daemon: the same one card.
        let (next, _said) = radar();
        *super::lock(&next.watches.book) = serde_json::from_str::<Book>(&serde_json::to_string(&*super::lock(&r.watches.book)).unwrap()).unwrap();
        next.deliver_by(crate::tell::Level::Decisions, &brain(false));
        next.deliver_by(crate::tell::Level::Decisions, &brain(false));
        assert!(next.decisions.unsure_open().len() == 1 && typed.borrow().is_empty());
        for (n, again) in [(0, true), (1, false)] {
            let crate::decisions::Act::Unsure { at, again: said, .. } = crate::decisions::act(&card, &json!({ "choice": n }), true).unwrap() else { panic!() };
            assert_eq!((at, said), (now - 7_200_000, again));
            // The daemon stops before the card is closed: it is gone all the same, and pressing it twice does nothing more.
            let (r, _said) = asked();
            typed.take();
            r.watches.decide(at, said);
            r.watches.decide(at, said);
            r.deliver_by(crate::tell::Level::Decisions, &brain(false));
            r.deliver_by(crate::tell::Level::Decisions, &brain(false));
            assert_eq!(typed.take(), if again { vec![format!("merge the boats{}", crate::brain::MAY_BE_IN)] } else { vec![] });
            assert!(r.decisions.unsure_open().is_empty() && super::lock(&r.watches.book).outbox.is_empty());
        }
        // Neither words nor nothing are an answer to it.
        for body in [json!({ "other": "yes" }), json!({})] {
            assert!(crate::decisions::act(&card, &body, true).is_err(), "{body}");
        }
        // Put away without a word: left. Taken back: the card goes, and that no tower has it isn't said.
        let (r, _said) = asked();
        let id = super::lock(&r.watches.book).outbox[0].unsure.clone().unwrap();
        r.decisions.dismiss(&id).unwrap();
        r.deliver_by(crate::tell::Level::Decisions, &brain(false));
        assert!(super::lock(&r.watches.book).outbox.is_empty() && r.decisions.unsure_open().is_empty());
        let (r, _said) = asked();
        assert_eq!(r.watches.unkeep(now - 7_200_000), Some(super::Had::Maybe));
        r.deliver_by(crate::tell::Level::Decisions, &brain(false));
        assert!(r.decisions.unsure_open().is_empty());
        // They decide just as a look finds it in its transcript: their word counts.
        struct Meanwhile<'a>(&'a super::Watches);
        impl crate::daemon::brains::Hands for Meanwhile<'_> {
            fn whose(&self, _: &str, _: Option<&str>) -> String {
                "tower".into()
            }
            fn note(&self, _: Option<&str>, _: &str, _: bool) -> anyhow::Result<()> {
                Ok(())
            }
            fn kept(&self, _: &Pending, _: &dyn Fn(&str, &str) -> bool) -> anyhow::Result<()> {
                Ok(())
            }
            fn arrived(&self, _: &super::Going) -> Option<bool> {
                let at = super::lock(&self.0.book).outbox[0].at_ms;
                self.0.decide(at, true);
                Some(true)
            }
        }
        let (r, _said) = asked();
        r.ask_unsure(&Meanwhile(&r.watches));
        assert!(super::lock(&r.watches.book).outbox.first().is_some_and(|p| p.again && p.unsure.is_none()), "it goes in again");
        // Its transcript says so after all.
        let (r, _said) = asked();
        has.borrow_mut().push(going.text.clone());
        r.deliver_by(crate::tell::Level::Decisions, &brain(true));
        assert!(super::lock(&r.watches.book).outbox.is_empty() && r.decisions.unsure_open().is_empty());
        assert_eq!(typed.take(), ["and paint them"; 4], "and it never went in twice");
    }

    /// hc said that it typed nothing, or it said nothing at all.
    #[test]
    fn what_hc_did_not_type_is_as_it_was() {
        use super::super::book::{ASKED, Pending};
        let now = crate::history::now_ms();
        let (r, _said) = radar();
        r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: "merge the boats".into(), at_ms: now, ..Default::default() });
        let left = || super::lock(&r.watches.book).outbox.iter().map(|p| (p.words(now), p.going.as_ref().map(|g| g.text.clone()))).collect::<Vec<_>>();
        r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| anyhow::bail!("status_mismatch"));
        assert_eq!(left(), [("merge the boats".to_string(), None)]);
        r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| Err(anyhow::anyhow!("hc send took longer than 75s").context(crate::brain::MayBeIn)));
        assert_eq!(left(), [("merge the boats".to_string(), Some("merge the boats".to_string()))]);
    }

    /// The user takes it back before it is typed, as it is, and after.
    #[test]
    fn taken_back_is_no_brain_has_it_only_when_that_is_so() {
        use super::super::book::{ASKED, KEPT, Pending};
        use super::Had;
        let now = crate::history::now_ms();
        let both = |r: &super::Radar| {
            for (n, (kind, msg)) in [(ASKED, "merge the boats"), (KEPT, "[question] one")].into_iter().enumerate() {
                r.watches.keep_for_brain(Pending { kind: kind.into(), msg: msg.into(), at_ms: now + n as u64, ..Default::default() });
            }
        };
        let (r, _said) = radar();
        both(&r);
        assert!(!r.watches.just_went(now) && r.watches.unkeep(now) == Some(Had::None), "before: no brain has it");
        for at_the in [0, 1] {
            let (r, _said) = radar();
            both(&r);
            let typed = std::cell::RefCell::new(vec![]);
            r.deliver_with(crate::tell::Level::Decisions, &|_, text, _| {
                if typed.borrow().len() == at_the {
                    assert!(r.watches.unkeep(now) == (at_the == 0).then_some(Had::Maybe) && r.watches.just_went(now), "its brain is to be stopped");
                }
                Ok(typed.borrow_mut().push(text.to_string()))
            });
            assert_eq!(typed.into_inner(), ["merge the boats", "[question] one"]);
            assert!(!r.watches.keeps(|_| true) && r.watches.unkeep(now).is_none(), "gone, and typed once");
        }
        // Between two of a round: the next one isn't even begun. Right before its keys: they don't go in.
        let (r, _said) = radar();
        both(&r);
        r.watches.keep_for_brain(Pending { kind: ASKED.into(), msg: "and paint them".into(), at_ms: now + 2, ..Default::default() });
        let mut begun = vec![];
        r.watches.deliver(|p| {
            begun.push(p.msg.clone());
            p.at_ms != now || r.watches.unkeep(now + 2) == Some(Had::None)
        });
        assert_eq!(begun, ["merge the boats", "[question] one"]);
        let late = Pending { kind: ASKED.into(), msg: "sell them".into(), at_ms: now, ..Default::default() };
        r.watches.keep_for_brain(late.clone());
        assert!(r.watches.unkeep(now) == Some(Had::None) && !r.watches.going(&late, "", "") && !r.watches.just_went(now));
        // Nothing goes in behind it until its brain is stopped.
        let (r, _said) = radar();
        both(&r);
        let typed = std::cell::Cell::new(0);
        let round = || r.deliver_with(crate::tell::Level::Decisions, &|_, _, _| Ok(typed.set(typed.get() + 1)));
        let hold = r.watches.stopping();
        round();
        assert_eq!(typed.get(), 0);
        drop(hold);
        round();
        assert_eq!(typed.get(), 2);
    }

    /// The state's word for the main tower, as the orb and the phones show it.
    #[test]
    fn a_shell_under_the_towers_name_reads_as_absent() {
        use crate::brain::inside::tests::{brain, shell, starting};
        let (r, _said) = radar();
        let word = |t: serde_json::Value| {
            r.observe(&t, None, false);
            r.shared.with(|s| s.brain.clone())
        };
        assert_eq!(word(brain("idle")), "idle");
        assert_eq!(word(shell()), "absent");
        assert_eq!(word(serde_json::json!({ "address": "t1", "name": "tower", "state": "live" })), "absent", "a look that says less");
        assert_eq!(word(starting()), "starting");
        assert_eq!(word(brain("working")), "working");
    }

    /// A radar of a test's own: what the user is shown (its state), and what is said.
    fn radar() -> (super::Radar, std::sync::mpsc::Receiver<crate::daemon::tts::Msg>) {
        use std::sync::Arc;
        let (asks, decisions, _) = crate::daemon::asks::tests::deciding(|| crate::tell::Level::Decisions);
        let shared = crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test"));
        let mute = crate::config::state_dir().join("no-mute-here");
        let (mouth, said) = crate::daemon::tts::Mouth::for_test(Arc::new(crate::daemon::lan::hub::Hub::default()), mute);
        let watches = super::Watches::for_test();
        (super::Radar { shared, mouth, alerts: Default::default(), watches, asks, decisions, seen: Arc::default(), waiting: Arc::default(), written: Arc::default(), prompts: Arc::default() }, said)
    }

    /// A watched session stops at a prompt that is answered a moment later
    /// (the tower's own yes): nothing is reported, and the watch is still
    /// there for the end of the turn. Only a prompt that stands is reported.
    #[test]
    fn a_prompt_answered_at_once_leaves_the_watch() {
        use super::PROMPT_STANDS_MS;
        let see = |r: &super::Radar, a: &str, state: &str, kind: &str| {
            r.observe(&json!({ "address": a, "name": "menu", "state": "live", "turn": 3, "created_ms": 1, "status": { "app": "claude-code", "state": state, "kind": kind } }), None, true);
        };
        let reports = |r: &super::Radar| super::lock(&r.watches.book).outbox.iter().map(|p| p.status.clone()).collect::<Vec<_>>();
        let start = |a: &str| {
            let (r, said) = radar();
            see(&r, a, "working", "");
            super::lock(&r.watches.book).watches.insert(a.into(), super::Watch { note: "the menu".into(), ..Default::default() });
            (r, said)
        };
        let later = || crate::history::now_ms() + PROMPT_STANDS_MS + 1_000;

        // Answered at once, twice in a turn: only the end is reported.
        let (r, _said) = start("tw-keep1");
        for _ in 0..2 {
            see(&r, "tw-keep1", "blocked", "permission");
            r.fire_prompts(crate::history::now_ms());
            see(&r, "tw-keep1", "working", "");
            r.fire_prompts(later());
        }
        assert!(reports(&r).is_empty() && r.watches.watched("tw-keep1"));
        see(&r, "tw-keep1", "done", "");
        assert_eq!((reports(&r), r.watches.watched("tw-keep1")), (vec!["done".to_string()], false));

        // It still stands there: reported, once.
        let (r, _said) = start("tw-keep2");
        see(&r, "tw-keep2", "blocked", "permission");
        r.fire_prompts(crate::history::now_ms());
        assert!(reports(&r).is_empty());
        r.fire_prompts(later());
        r.fire_prompts(later());
        assert_eq!((reports(&r), r.watches.watched("tw-keep2")), (vec!["blocked".to_string()], true));

        // Answered, by whoever, and the turn's end: two reports, each once, whether or not anybody
        // saw it work in between.
        for between in [true, false] {
            let (r, _said) = start("tw-keep6");
            see(&r, "tw-keep6", "blocked", "permission");
            r.fire_prompts(later());
            if between {
                see(&r, "tw-keep6", "working", "");
            }
            for _ in 0..2 {
                see(&r, "tw-keep6", "idle", "");
                assert_eq!((reports(&r), r.watches.watched("tw-keep6")), (vec!["blocked".to_string(), "idle".to_string()], false), "{between}");
                see(&r, "tw-keep6", "working", "");
            }
        }
        // Two prompts that stand, in one turn: each is reported.
        let (r, _said) = start("tw-keep7");
        for _ in 0..2 {
            see(&r, "tw-keep7", "blocked", "question");
            r.fire_prompts(later());
            see(&r, "tw-keep7", "working", "");
        }
        see(&r, "tw-keep7", "error", "");
        assert_eq!(reports(&r), ["blocked", "blocked", "error"]);

        // Another prompt right after the first has its own time.
        let (r, _said) = start("tw-keep3");
        see(&r, "tw-keep3", "blocked", "permission");
        super::lock(&r.prompts).insert("tw-keep3".into(), 1);
        see(&r, "tw-keep3", "working", "");
        see(&r, "tw-keep3", "blocked", "question");
        r.fire_prompts(crate::history::now_ms());
        assert!(reports(&r).is_empty());

        // What the tower can't read is reported as it comes, and so is one that ends at its prompt.
        let (r, _said) = start("tw-keep4");
        see(&r, "tw-keep4", "blocked", "");
        assert_eq!((reports(&r), r.watches.watched("tw-keep4")), (vec!["blocked".to_string()], true));
        let (r, _said) = start("tw-keep5");
        see(&r, "tw-keep5", "blocked", "permission");
        r.gone("tw-keep5");
        r.fire_prompts(later());
        assert_eq!(reports(&r), ["exited"]);
    }

    /// A side question's panel stands on a session's screen, and something of
    /// the session's waits behind it: Claude Code calls that a dialog. The
    /// session goes on as it was: no alert, no report to its tower, no end of
    /// its turn, whoever asked. A real prompt is one as before.
    #[test]
    fn a_side_questions_panel_is_no_prompt() {
        use crate::daemon::aside::SCREENS;
        use crate::daemon::progress::tests::drawn;
        use crate::hc::SessionStatus;
        let small = "c to copy \u{b7} f to fork \u{b7} esc to close";
        let free = drawn(&[], "is the roof tight?", "    It is.", small);
        let behind = drawn(&[], "is the roof tight?", "    It is.\n\n  A request is waiting for your answer. It shows once this panel closes.", small);
        let prompt = "\n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n\n Esc to cancel\n".to_string();
        for (n, (screen, was, blocked)) in [(&free, "working", false), (&free, "done", false), (&behind, "working", false), (&prompt, "working", true)].into_iter().enumerate() {
            let a = format!("tw-panel{n}");
            let (r, said) = radar();
            let at = |state: &str| {
                let t = json!({ "address": a, "name": "roof", "state": "live", "turn": 3, "created_ms": 1, "status": { "app": "claude-code", "state": state, "msg": if state == "blocked" { "dialog open" } else { "" } } });
                r.observe(&t, None, true);
                super::lock(&r.seen)[&a].status.clone()
            };
            assert_eq!(at(was), SessionStatus::from(was));
            super::lock(&r.watches.book).watches.insert(a.clone(), super::Watch { note: "the roof".into(), ..Default::default() });
            SCREENS.lock().unwrap().insert(a.clone(), screen.clone());
            assert_eq!(at("blocked"), SessionStatus::from(if blocked { "blocked" } else { was }), "{screen}");
            let owed = !super::lock(&r.watches.book).outbox.is_empty() || super::lock(&r.prompts).contains_key(&a);
            assert_eq!((owed, r.watches.watched(&a)), (blocked, true), "a panel is not reported, and its watch goes on either way: {screen}");
            // The same from a row of `hc ls`, which says only the word.
            r.observe(&json!({ "address": a, "name": "roof", "state": "live", "turn": 3, "created_ms": 1, "status": "blocked" }), None, true);
            assert_eq!(super::lock(&r.seen)[&a].status, SessionStatus::from(if blocked { "blocked" } else { was }), "a row: {screen}");
            if !blocked {
                // Its panel is closed, and it stops: that is reported.
                SCREENS.lock().unwrap().remove(&a);
                at("working");
                at("done");
                assert!(!r.watches.watched(&a), "{was}");
            }
            assert!(blocked || r.shared.get().alerts.is_empty() && said.try_recv().is_err());
        }
    }

    /// The user's answer waits for its session's turn to end, and something
    /// stops that turn: Herdr's count goes up for it. It waits on, with a
    /// side question's panel over that (the user's, or the tower's own) as
    /// without one. It goes in once, at the turn's end, and is over when its
    /// session had a turn of its own by then.
    #[test]
    fn an_answer_waits_through_what_comes_up_behind_a_panel() {
        use crate::daemon::aside::SCREENS;
        use crate::daemon::progress::tests::drawn;
        let small = "c to copy \u{b7} f to fork \u{b7} esc to close";
        let q = "is the roof tight?";
        let behind = drawn(&[], q, "    It is.\n\n  A request is waiting for your answer. It shows once this panel closes.", small);
        let free = drawn(&[], q, "    It is.", small);
        let prompt = "\n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n\n Esc to cancel\n".to_string();
        let (asks_for, dialog) = (("permission", "approve Bash: touch roof.txt"), ("", "dialog open"));
        let rows = [("no panel", &prompt, asks_for, false), ("a request", &behind, asks_for, false), ("a request, the tower's panel", &behind, asks_for, true), ("a job's end", &free, dialog, false)];
        // (How it goes on: the state and count after that turn, and how often the answer was typed by then.)
        let ends = [("done", 6, 1), ("working", 6, 0)];
        for (n, ((what, screen, (kind, msg), own), (end, count, times))) in rows.into_iter().flat_map(|r| ends.map(|e| (r, e))).enumerate() {
            let a = format!("tw-behind{n}");
            let (mut r, _said) = radar();
            let typed = crate::daemon::asks::tests::noting_what_is_typed(&mut r.asks);
            let see = |state: &str, turn: u64| {
                let (kind, msg) = if state == "blocked" { (kind, msg) } else { ("", "") };
                r.observe(&json!({ "address": a, "name": "roof", "state": "live", "turn": turn, "created_ms": 1, "status": { "app": "claude-code", "state": state, "kind": kind, "msg": msg } }), None, true);
                r.asks.waiting_answers().len()
            };
            see("working", 4);
            crate::daemon::asks::tests::answered_at_work(&r.asks, &a, "Yes, both.", true);
            if own {
                crate::daemon::aside::tests::asked_there(&a, q, screen.clone());
            } else {
                SCREENS.lock().unwrap().insert(a.clone(), screen.clone());
            }
            let up = [see("blocked", 5), see("blocked", 5)];
            // Closed: a request shows by itself then and is answered, a job's end lets it work on at once.
            if kind == "permission" {
                SCREENS.lock().unwrap().insert(a.clone(), prompt.clone());
                assert_eq!(see("blocked", 5), 1, "{what}: the request by itself");
            }
            SCREENS.lock().unwrap().insert(a.clone(), "\u{276f} ".into());
            assert_eq!((up, see("working", 5)), ([1, 1], 1), "{what}: (while it is up, at work again)");
            assert!(typed.lock().unwrap().is_empty(), "{what}: typed too early");
            assert_eq!((see(end, count), typed.lock().unwrap().len()), (0, times), "{what}, then {end}: (waiting, typed)");
            SCREENS.lock().unwrap().remove(&a);
        }
    }

    /// A session at a first-run question, or at a menu while it is at rest,
    /// has its turn still to come: what it does right after that prompt isn't
    /// the end of one. Its end is reported once, whatever was seen before it.
    #[test]
    fn a_prompt_before_the_turn_is_not_its_end() {
        use super::PROMPT_STANDS_MS;
        // The states as they are seen (`!`: a prompt the tower can't read; `+`: it stands there), each with
        // the turn count, the watch set at the first one. What is reported, and whether it is watched on.
        let rows: [(&[(&str, u64)], &[&str], bool); 14] = [
            // At the start.
            (&[("blocked", 0), ("idle", 0), ("working", 1), ("done", 1)], &["done"], false),
            (&[("blocked", 0), ("idle", 0), ("done", 1)], &["done"], false),
            (&[("blocked", 0), ("idle", 0)], &[], true),
            (&[("", 0), ("blocked+", 0), ("idle", 0), ("working", 1), ("done", 1)], &["blocked", "done"], false),
            (&[("", 0), ("blocked!", 0), ("idle", 0), ("working", 1), ("done", 1)], &["blocked", "done"], false),
            (&[("", 0), ("blocked", 0), ("done", 1)], &["done"], false),
            // At rest.
            (&[("idle", 4), ("blocked!", 4), ("idle", 4), ("working", 5), ("done", 5)], &["blocked", "done"], false),
            (&[("idle", 4), ("blocked", 4), ("idle", 4)], &[], true),
            (&[("idle", 4), ("blocked+", 4), ("idle", 4)], &["blocked"], true),
            (&[("idle", 4), ("blocked", 5), ("done", 5)], &["done"], false),
            (&[("idle", 4), ("working", 5), ("blocked", 5), ("idle", 5)], &["idle"], false),
            // In the middle of a turn.
            (&[("working", 3), ("blocked", 3), ("idle", 3)], &["idle"], false),
            (&[("blocked", 3), ("idle", 3)], &["idle"], false),
            (&[("blocked", 3), ("error", 3)], &["error"], false),
        ];
        for (n, (states, want, watched)) in rows.iter().enumerate() {
            let (r, _said) = radar();
            let a = format!("tw-start{n}");
            for (i, (state, turn)) in states.iter().enumerate() {
                let kind = if state.contains('!') { "" } else { "question" };
                let word = state.trim_end_matches(['!', '+']);
                let t = json!({ "address": a, "name": "menu", "state": "live", "turn": turn, "created_ms": 1, "status": { "app": "claude-code", "state": word, "kind": kind } });
                r.observe(&t, None, true);
                if i == 0 {
                    r.watches.set(&a, "the menu", None, Some(1), Some(*turn), crate::hc::status(&t));
                }
                r.fire_prompts(crate::history::now_ms() + if state.contains('+') { PROMPT_STANDS_MS + 1_000 } else { 0 });
            }
            let reports: Vec<String> = super::lock(&r.watches.book).outbox.iter().map(|p| p.status.clone()).collect();
            assert_eq!((reports, r.watches.watched(&a)), (want.iter().map(|w| w.to_string()).collect(), *watched), "{states:?}");
        }
    }

    /// A watched session stops at a prompt. The tower answers it, or shows it
    /// as a card in its own words: the plain "is waiting for you" is only
    /// written down. The user hears it when the session still stands there
    /// a good two minutes later and nobody asked them.
    #[test]
    fn a_prompt_is_told_plainly_only_when_it_still_stands_and_nobody_asked() {
        use super::book::STANDS_MS;
        use crate::hc::SessionStatus;
        use crate::tell::Level::{Decisions, Everything};
        let see = |r: &super::Radar, a: &str, status: &str| {
            let at_ms = crate::history::now_ms();
            let s = super::Seen { name: "menu".into(), live: true, app: "claude-code".into(), status: status.into(), at_ms, ..Default::default() };
            super::lock(&r.seen).insert(a.into(), s);
            r.watches.seen(a, &SessionStatus::from(status));
        };
        // Its report goes out as it stops at the prompt; what its space's tower was given.
        let stops = |r: &super::Radar, a: &str, level, there: bool| {
            see(r, a, "blocked");
            super::lock(&r.watches.book).watches.insert(a.into(), super::Watch { note: "the menu".into(), ..Default::default() });
            assert!(r.fire_watch(a, "menu", Some("shop".into()), &SessionStatus::Blocked, ""));
            let given = std::cell::RefCell::new(vec![]);
            r.deliver_with(level, &|_, text, record| {
                given.borrow_mut().push((text.to_string(), record));
                if there { Ok(()) } else { anyhow::bail!("brain-blocked") }
            });
            given.into_inner()
        };
        let shown = |r: &super::Radar| r.shared.get().alerts.iter().map(|a| (a.terminal.clone(), a.text.clone())).collect::<Vec<_>>();
        let line = |a: &str| vec![(a.to_string(), "shop \u{203a} menu is waiting for you".to_string())];
        let now = crate::history::now_ms();
        let (soon, later) = (now + STANDS_MS / 2, now + STANDS_MS + 60_000);

        // Its space's tower has it at once, for the record; the user nothing, not even when that tower is busy.
        for there in [true, false] {
            let (r, said) = radar();
            let given = stops(&r, "tw-p1", Decisions, there);
            assert_eq!((given.len(), given[0].1), (1, true), "{given:?}");
            assert!(given[0].0.starts_with("[watch] tw-p1 (menu) is now blocked."), "{given:?}");
            r.tell_stands(soon);
            assert!(shown(&r).is_empty() && said.try_recv().is_err());
            // It still stands there: told, said, and once.
            r.tell_stands(later);
            r.tell_stands(later + STANDS_MS);
            assert_eq!(shown(&r), line("tw-p1"));
            assert!(matches!(said.try_recv(), Ok(crate::daemon::tts::Msg::Alert { yours: true, .. })) && said.try_recv().is_err());
        }

        // Answered meanwhile (the tower's own yes): never told. A prompt it stops at later isn't this one.
        let (r, said) = radar();
        stops(&r, "tw-p1", Decisions, true);
        see(&r, "tw-p1", "working");
        see(&r, "tw-p1", "blocked");
        r.tell_stands(later);
        assert!(shown(&r).is_empty() && said.try_recv().is_err());

        // Found at a start, before this run looked at the session: the first look says.
        for (status, told) in [("blocked", 1), ("idle", 0)] {
            let (r, _) = radar();
            super::lock(&r.watches.book).watches.insert("tw-p1".into(), super::Watch::default());
            assert!(r.fire_watch("tw-p1", "menu", Some("shop".into()), &SessionStatus::Blocked, ""));
            r.deliver_with(Decisions, &|_, _, _| Ok(()));
            r.tell_stands(later);
            assert!(shown(&r).is_empty(), "nobody looked yet");
            see(&r, "tw-p1", status);
            r.tell_stands(later);
            assert_eq!(shown(&r).len(), told, "{status}");
        }

        // A card asks about it: that is what the user hears. A merge card of its PR is about something else.
        let (r, _) = radar();
        stops(&r, "tw-p1", Decisions, true);
        let prs = [crate::daemon::decisions::tests::pr(7, "dev", "tw-p1")];
        r.decisions.sync_prs(&prs);
        r.decisions.tells(&r.decisions.for_prs(&prs), true);
        assert!(r.decisions.told_for("tw-p1"), "the user was told of the merge");
        stops(&r, "tw-p2", Decisions, true);
        r.decisions.blocked(Some("shop".into()), crate::decisions::Who::new("tw-p2", "menu"), "Needs you: it shows a menu");
        r.tell_stands(later);
        assert_eq!(shown(&r), line("tw-p1"));

        // Its dialog's own card, once the user was asked: that is what they hear.
        let (r, _) = radar();
        let dialog = |a: &str| crate::questions::QuestionSet { id: format!("q-{a}"), session: a.into(), ..crate::daemon::asks::tests::perm("approve Bash: ls") };
        for a in ["tw-p1", "tw-p2"] {
            stops(&r, a, Decisions, true);
            r.asks.upsert(dialog(a));
        }
        let set = r.asks.list().into_iter().find(|q| q.session == "tw-p2").unwrap();
        r.asks.recommend(&set.id, &json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "", "choice": 0 }] }]), Some("escalate"), "the user decides", false).unwrap();
        r.tell_stands(later);
        assert_eq!(shown(&r), line("tw-p1"), "the other one's dialog has no card yet");

        // Reported as blocked before the radar's own look, which still has it at work: the next look says.
        for (next, told) in [("blocked", 1), ("working", 0)] {
            let (r, _) = radar();
            see(&r, "tw-p1", "working");
            super::lock(&r.seen).get_mut("tw-p1").unwrap().at_ms = 1;
            super::lock(&r.watches.book).watches.insert("tw-p1".into(), super::Watch::default());
            assert!(r.fire_watch("tw-p1", "menu", Some("shop".into()), &SessionStatus::Blocked, ""));
            r.deliver_with(Decisions, &|_, _, _| Ok(()));
            r.tell_stands(later);
            assert!(shown(&r).is_empty() && super::lock(&r.watches.book).stands.len() == 1, "nobody looked since");
            // (A look that finds it as it was known counts as one.)
            if next == "working" { r.as_known("tw-p1", crate::history::now_ms()) } else { see(&r, "tw-p1", next) }
            r.tell_stands(later);
            assert_eq!((shown(&r).len(), super::lock(&r.watches.book).stands.len()), (told, 0), "{next}");
        }

        // Watched once more at the same prompt: it stands there since the first report.
        let (r, _) = radar();
        stops(&r, "tw-p1", Decisions, true);
        super::lock(&r.watches.book).stands.get_mut("tw-p1").unwrap().since_ms = 5;
        stops(&r, "tw-p1", Decisions, true);
        assert_eq!(super::lock(&r.watches.book).stands["tw-p1"].since_ms, 5);

        // The first-run question: nobody could tell whether it still stands, so it is told at once.
        let (r, _) = radar();
        r.watches.owe(super::Pending {
            address: "tw-p1".into(),
            name: "menu".into(),
            space: Some("shop".into()),
            status: "blocked".into(),
            msg: "[watch] tw-p1 (menu) is waiting on its first-run question.".into(),
            kind: "alert".into(),
            at_ms: now,
            ..Default::default()
        });
        r.deliver_with(Decisions, &|_, _, _| Ok(()));
        assert_eq!((shown(&r), super::lock(&r.watches.book).stands.len()), (line("tw-p1"), 0));

        // A question from the end of an earlier turn is still open: it isn't about the prompt either.
        let (r, _) = radar();
        let ask = "Which of the two menus should I print?";
        r.asks.waiting("tw-p1", "menu", None, ask, ask, "", false).unwrap();
        stops(&r, "tw-p1", Decisions, true);
        r.tell_stands(later);
        assert_eq!(shown(&r), line("tw-p1"));

        // Another machine's session, whose prompts the tower doesn't read, and a tower that tells everything: at once, as before.
        for (a, level) in [("box/tw-p1", Decisions), ("tw-p1", Everything)] {
            let (r, _) = radar();
            assert!(!stops(&r, a, level, true)[0].1);
            assert_eq!(shown(&r), line(a));
            r.tell_stands(later);
            assert_eq!(shown(&r).len(), 1, "{a}: once");
        }
    }

    #[test]
    fn a_note_only_for_the_tower_isnt_passed_on_from_a_space_out_of_focus() {
        let own = format!("[agenda] a1 (the user asked: \"get the shed ready\"): a part is still to come. {}", crate::agenda::TOWERS_ONLY);
        assert_eq!(super::through_focus(&own, "Harbour", "Shop"), own);
        let other = super::through_focus("[agenda] a1: its session hit an error.", "Harbour", "Shop");
        assert!(other.starts_with("[agenda] a1: its session hit an error. This is from the space Harbour") && other.contains("tell them"), "{other}");
    }

    #[test]
    fn a_wait_that_is_a_decision_is_not_said_twice() {
        use crate::tell::Level::*;
        // The tower tells everything: the plain line and the brain's words, as before.
        assert!(!super::beside_decision(Everything, "blocked", true));
        let loud = super::wait_ask(false, "you need to merge \"it\"", true);
        assert!(loud.contains("Tell the user plainly what they need to do") && loud.contains("you need to merge 'it'"));
        // A quiet level: the decision says it, once.
        for level in [Decisions, Results] {
            assert!(super::beside_decision(level, "blocked", true));
            assert!(!super::beside_decision(level, "blocked", false), "blocked on a dialog the tower can't read: still told");
            assert!(!super::beside_decision(level, "error", true));
        }
        let quiet = super::wait_ask(true, "you need to merge it", true);
        assert!(quiet.contains("don't raise it again") && !quiet.contains("Tell the user"));
        // A turn that only ended on a PR's link: the card comes when GitHub says the PR is open. The
        // brain is never told it is there before it is; it looks, and raises it when it isn't.
        let on_pr = super::wait_ask(true, "Merge PR #12 (o/app), which it opened", false);
        assert!(!on_pr.contains("don't raise it again") && on_pr.contains("tower decisions") && on_pr.contains("--why merge"), "{on_pr}");
        assert!(super::wait_ask(false, "Merge PR #12 (o/app), which it opened", false).contains("Tell the user plainly"));
    }

    /// A turn a tower's instruction started: its question is that tower's, and the report beside it says nothing to the user.
    #[test]
    fn a_report_of_what_a_tower_is_asked_is_nothing_to_tell_the_user() {
        let ask = super::first_ask("Once you have \"settled\" both, I test it again", "tower-harbour");
        assert!(ask.contains("It asks: \"Once you have 'settled' both, I test it again\"") && ask.contains("asked of tower-harbour, not of the user"));
        assert!(ask.ends_with("Tell the user nothing of it.") && !ask.contains("waiting for the user"));
    }

    #[test]
    fn a_row_of_hc_ls_never_blanks_what_an_event_told() {
        use super::Seen;
        use crate::hc::SessionStatus;
        // (Each row here is one that `hc ls` could print: `hc::row` refuses another.)
        let row_news = |known: Option<&Seen>, row: &serde_json::Value| super::row_news(known, &crate::hc::row(row.clone()));
        let read_whole = |known: Option<&Seen>, row: &serde_json::Value, waits: bool, due: bool| super::read_whole(known, &crate::hc::row(row.clone()), waits, due);
        // As `hc get` and the snapshot of `hc events` have a terminal.
        let whole = json!({
            "address": "t7", "name": null, "state": "live", "created_ms": 5000, "turn": 3, "cwd": "/w",
            "foreground": { "argv": ["node"], "cwd": "/w/.tower-worktrees/sandbox/app", "pid": 0 },
            "labels": { "where": "sandbox / app", "tower.name": "sandbox-app" },
            "status": { "app": "claude-code", "state": "working" },
        });
        let known = Seen { account: Some("orca".into()), ..Seen::of(&whole, None, None) };
        assert_eq!(known.brain, None, "an agent session is no brain");
        assert_eq!(
            (known.app.as_str(), known.space.as_deref(), known.name.as_str(), known.created_ms, known.turn, known.status.clone(), known.live),
            ("claude-code", Some("sandbox"), "app", Some(5000), Some(3), SessionStatus::Working, true),
            "its name within its space: the space isn't said twice"
        );
        // As `hc ls` has it half a minute later: its status a word, no labels, no pids, no dates.
        let row = json!({ "address": "t7", "agent": "claude-code", "cwd": "/w/.tower-worktrees/sandbox/app", "state": "live", "status": "working", "turn": 3, "where": "sandbox / app" });
        assert!(!row_news(Some(&known), &row), "nothing moved: the terminal isn't read again");
        // An answer waits for it: once it is ready, every look is a whole one, until the answer is in.
        assert!(!read_whole(Some(&known), &row, true, false) && !read_whole(Some(&known), &row, false, false), "at work");
        assert!(read_whole(Some(&known), &row, false, true), "its dialog couldn't be looked at the last time");
        let ended = json!({ "address": "t7", "agent": "claude-code", "state": "live", "status": "done", "turn": 4 });
        let by_event = Seen::of(&ended, None, Some(&known));
        assert!(!row_news(Some(&by_event), &ended) && read_whole(Some(&by_event), &ended, true, false) && !read_whole(Some(&by_event), &ended, false, false));
        let after = Seen::of(&row, None, Some(&known));
        assert_eq!(after.app, "claude-code", "still an agent: it stays in the state's agents");
        assert_eq!((after.space.as_deref(), after.account.as_deref(), after.name.as_str(), after.created_ms), (Some("sandbox"), Some("orca"), "app", Some(5000)));
        assert_eq!(after.cwd, "/w/.tower-worktrees/sandbox/app");
        // It moved without an event: the row says so (and the terminal is read whole), and takes nothing else away.
        let done = json!({ "address": "t7", "agent": "claude-code", "cwd": "/w", "state": "live", "status": "done", "turn": 4 });
        assert!(row_news(Some(&known), &done));
        let after = Seen::of(&done, None, Some(&known));
        assert_eq!((after.status.clone(), after.turn), (SessionStatus::Done, Some(4)));
        assert_eq!((after.app.as_str(), after.space.as_deref(), after.account.as_deref(), after.name.as_str()), ("claude-code", Some("sandbox"), Some("orca"), "app"));
        assert!(row_news(Some(&known), &json!({ "address": "t7", "state": "live", "status": "working", "turn": 4 })), "a turn ended and another began");
        assert!(row_news(Some(&known), &json!({ "address": "t7", "state": "finished", "status": "working", "turn": 3 })));
        // One the radar doesn't know, or knows only by a row, is read whole.
        assert!(row_news(None, &row));
        let by_row = Seen::of(&row, None, None);
        assert_eq!((by_row.app.as_str(), by_row.space.as_deref(), by_row.created_ms), ("claude-code", Some("sandbox"), None), "a row alone says this much");
        assert!(row_news(Some(&by_row), &row));
        // Its agent ended, a shell is left: no status is news, not a blank.
        let shell = json!({ "address": "t7", "agent": "zsh", "cwd": "/w", "state": "live", "turn": 4, "where": "sandbox / app" });
        assert!(row_news(Some(&known), &shell));
        assert_eq!(Seen::of(&shell, None, Some(&known)).app, "");
        // A whole look is believed as it is: a label that went is gone.
        let moved = json!({ "address": "t7", "state": "live", "created_ms": 5000, "turn": 3, "labels": {}, "status": { "app": "codex", "state": "idle" } });
        let after = Seen::of(&moved, None, Some(&known));
        assert_eq!((after.space, after.app.as_str(), after.account.as_deref()), (None, "codex", Some("orca")));
        // An event's data when hc can't be asked again (`with_event`): the same rule.
        let partial = json!({ "address": "t7", "state": "live", "status": { "state": "blocked", "app": "claude-code" }, "created_ms": 5000, "turn": 3, "name": "sandbox app" });
        let after = Seen::of(&partial, None, Some(&known));
        assert_eq!((after.status.clone(), after.space.as_deref(), after.account.as_deref(), after.cwd.as_str()), (SessionStatus::Blocked, Some("sandbox"), Some("orca"), "/w/.tower-worktrees/sandbox/app"));
        // Another machine's terminals are only ever rows: what one fuller look told (a watched one, by `hc get`) stays.
        let far = Seen::of(&json!({ "address": "vps/t2", "name": "api", "state": "live", "status": { "app": "codex", "state": "working" }, "labels": {} }), Some("vps"), None);
        let far_row = json!({ "address": "vps/t2", "name": "api", "agent": "codex", "state": "live", "status": "done", "turn": 1 });
        let after = Seen::of(&far_row, Some("vps"), Some(&far));
        assert_eq!((after.name.as_str(), after.app.as_str(), after.status.clone()), ("api on vps", "codex", SessionStatus::Done));
        // Alone such a row names no program, and nothing would be told of it: a watched one is read whole (`poll_remote`).
        assert_eq!(Seen::of(&far_row, Some("vps"), None).app, "");
    }

    /// The last row of a session on another machine can be older than the
    /// watch on it: a turn that ended in between isn't the watched one's end.
    #[test]
    fn a_session_on_another_machine_stood_as_when_its_watch_was_set() {
        use super::{Seen, SessionStatus, Watch, stood};
        let row = Seen::of(&json!({ "address": "vps/t2", "agent": "claude-code", "cwd": "/w/shop", "state": "live", "status": "working", "turn": 4, "where": "Shop / menu" }), Some("vps"), None);
        let whole = Seen::of(&json!({ "address": "vps/t2", "state": "live", "status": { "app": "claude-code", "state": "working" }, "turn": 5, "labels": {} }), Some("vps"), Some(&row));
        let set = Watch { last: SessionStatus::Idle, turn: Some(5), ..Default::default() };
        assert_eq!(stood(Some("vps"), Some(&row), Some(&set), Some(&set)), (SessionStatus::Idle, Some(5)));
        // Once it was read whole, that is newer; and here the radar's own looks are.
        assert_eq!(stood(Some("vps"), Some(&whole), Some(&set), Some(&set)), (SessionStatus::Working, Some(5)));
        assert_eq!(stood(None, Some(&row), Some(&set), Some(&set)), (SessionStatus::Working, Some(4)));
        assert_eq!((stood(None, None, None, Some(&set)), stood(None, None, None, None)), ((SessionStatus::Idle, Some(5)), (SessionStatus::Starting, None)));
    }

    #[test]
    fn a_tower_terminal_is_a_brain_and_never_an_agent_to_watch() {
        use super::Seen;
        // A space's own brain, as `hc get` has it: a Claude Code session by every other sign.
        let whole = json!({
            "address": "t12", "name": "tower-sandbox", "state": "live", "created_ms": 9000, "turn": 2, "cwd": "/h/brains/sandbox",
            "argv": ["claude", "-n", "tower-sandbox", "--model", "claude-opus-5-5", "--effort", "high"],
            "labels": { "tower.space": "Sandbox" }, "status": { "app": "claude-code", "state": "working" },
        });
        let s = Seen::of(&whole, None, None);
        assert_eq!((s.brain.as_deref(), s.app.as_str()), (Some("tower-sandbox"), "claude-code"));
        // The main brain; and one named by hand counts as one too.
        assert_eq!(Seen::of(&json!({ "address": "t7", "name": "tower", "state": "live", "status": { "app": "claude-code", "state": "idle" } }), None, None).brain.as_deref(), Some("tower"));
        assert_eq!(Seen::of(&json!({ "address": "t8", "name": "tower-b2c-tickets", "state": "live", "status": "idle" }), None, None).brain.as_deref(), Some("tower-b2c-tickets"));
        // The daemon's own terminal, a session whose name only starts alike, and a session of the space are not.
        for name in ["tower-voice", "towering", "sandbox-app"] {
            assert_eq!(Seen::of(&json!({ "address": "t9", "name": name, "state": "live", "status": "idle" }), None, None).brain, None, "{name}");
        }
        // Its row in `hc ls` half a minute later names it; an event's data when hc can't be asked may not: it stays a brain.
        let row = json!({ "address": "t12", "name": "tower-sandbox", "agent": "claude-code", "state": "live", "status": "done", "turn": 3 });
        assert_eq!(Seen::of(&row, None, Some(&s)).brain.as_deref(), Some("tower-sandbox"));
        let partial = json!({ "address": "t12", "state": "live", "status": { "state": "blocked", "app": "claude-code" }, "created_ms": 9000, "name": "tower sandbox" });
        assert_eq!(Seen::of(&partial, None, Some(&s)).brain.as_deref(), Some("tower-sandbox"));
        // Another terminal at that address, read whole and named otherwise, is not one.
        let other = json!({ "address": "t12", "name": "api", "state": "live", "created_ms": 9500, "labels": {}, "status": { "app": "claude-code", "state": "idle" } });
        assert_eq!(Seen::of(&other, None, Some(&s)).brain, None);
        // A terminal called `tower-…` on another machine is that machine's business.
        assert_eq!(Seen::of(&json!({ "address": "vps/t2", "name": "tower-sandbox", "state": "live", "status": "idle" }), Some("vps"), None).brain, None);
        // It is left out of the agents the state lists (by its name, as the main brain is).
        assert!(s.name.starts_with("tower"));
    }

    #[test]
    fn test_sessions_are_known_by_label_or_name() {
        assert!(is_test(&json!({ "name": "qfix-ask", "labels": {} })));
        assert!(is_test(&json!({ "name": "anything", "labels": { "tower.test": "1" } })));
        assert!(!is_test(&json!({ "name": "orb-rust", "labels": { "herdr.space": "sp1" } })));
        assert!(!is_test(&json!({ "address": "t3" })));
    }
}
