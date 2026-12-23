//! Restarts a Claude Code session on an installed update while it is idle
//! (`crate::restart`), and turns ultracode on again if it was on.
//!
//! - **When.** The session says "Update installed" over its input box, and
//!   nothing is going on in it: every guard is in `ready`, asked twice, the
//!   second time while the session is held.
//! - **Held** (`holds`): what waits for it in the queue, an answer of the
//!   user's, and its agenda wait until it is over.
//! - **How.** `/effort status` says the effort and ultracode; `/restart`; then
//!   the conversation, name, model, effort and mode are compared, and
//!   `/effort ultracode` turns it on for that session only. Each step is in the
//!   book before it is typed (`restarts.json`), so a daemon that ends in
//!   between goes on from there.
//! - **Not as it was.** Its conversation is resumed once with what it had
//!   (`Kept`, as `tower reopen` does); if that doesn't do it, one card. That
//!   ends its program, so it is only for what nobody else can have changed:
//!   once the user may have been at it (`Entry::touched`), what is different
//!   is theirs, and one they ended (`Entry::up`) stays ended.
//! - One session at a time, and none twice for one update. One that says no
//!   ("work is running in the background") is asked again later.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use super::state::lock;
use crate::claude_code::Version;
use crate::hc::{self, Lookup};
use crate::reopen::Kept;
use crate::restart::{self, After, BACK_MS, Before, Book, Entry, OWED_MS, Said, Stage};

const EVERY: Duration = Duration::from_secs(30);
const FIRST: Duration = Duration::from_secs(45);
/// How long a command of its own may take to answer.
const ANSWER_MS: u64 = 10_000;
/// How often it is asked for its effort after a restart without an answer.
const ASKS: u32 = 3;
/// Looks at a session, a second apart, before it counts as not back: a clock
/// that jumped (a Mac that slept) isn't time it had.
const LOOKS: u32 = 20;
/// `/restart` says that it started before the new version takes the place of
/// the old: within this long, the old one isn't it yet.
const SAME_MS: u64 = 10_000;
/// How long after a `/restart` that seemed to do nothing the new version still counts as its doing.
const LATE_MS: u64 = 2 * 3600_000;
/// How many keys Claude Code's questions about the restart itself are given
/// (two for each folder besides).
const KEYS: u32 = 4;
/// How long a session's terminal may take for a key, before it is left for the next look.
const KEY_WITHIN: Duration = Duration::from_secs(10);
/// So many looks (one a second) without its input box: something else is there.
const UP: u32 = 3;
const BUSY: &str = "the tower couldn't look at it since: something is open or typed there";
/// How long typing may take: a person's half-typed text makes `hc send` wait
/// (it would type onto it in the end). Given up before that, nothing is typed.
const TYPE_WITHIN: Duration = Duration::from_secs(8);
/// How much of a transcript's end is read for its model and its wake-ups.
const TAIL: u64 = 4 << 20;
/// A version just written may still be downloading.
const SETTLE: Duration = Duration::from_secs(60);

static HELD: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The session at `address` is being restarted on an update: nothing is typed
/// into it, and its turn's end isn't judged, until it runs again.
pub fn holds(address: &str) -> bool {
    lock(&HELD).contains(address)
}

/// For the tests of what holds back for it.
#[cfg(test)]
pub fn hold_in_test(address: &str, on: bool) {
    let mut held = lock(&HELD);
    if on {
        held.insert(address.to_string())
    } else {
        held.remove(address)
    };
}

/// Those a daemon before this one was in the middle of are held from its
/// start on (before the queue runs).
pub fn hold_again() {
    let open: Vec<String> = restart::load_from(&restart::path()).sessions.into_values().filter(Entry::open).map(|e| e.address).collect();
    lock(&HELD).extend(open);
}

/// What Claude Code writes down of a running session (`sessions/<pid>.json`).
#[derive(Debug, Clone, Default, PartialEq)]
struct File {
    conversation: String,
    /// Its name, if someone gave it one.
    name: Option<String>,
    version: String,
    /// `idle`, `busy`, `waiting`.
    status: String,
}

/// What the rest of the tower knows of a session.
#[derive(Debug, Clone, Default, PartialEq)]
struct Known {
    /// Its last hook event (Unix ms, 0: none).
    hook_ms: u64,
    /// The tower typed into it in the last quiet minutes.
    typed: bool,
    /// It asked the user something that is open.
    asks: bool,
    /// An answer waits to go in, goes in, or isn't known to be in yet.
    answer: bool,
    /// Something is going in from the queue.
    going_in: bool,
    /// It moves to another account, or waits for one.
    moves: bool,
}

/// What became of a line that was to be typed.
#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Typed,
    /// Nothing was typed, for sure.
    Not(String),
    /// It may have been: nothing said so in time.
    Maybe(String),
}

/// hc says for sure that nothing was typed only with a refusal of its own;
/// after a timeout or a connection that broke it may still have arrived.
fn sent(out: Result<hc::Output>) -> Sent {
    const REFUSALS: [&str; 7] = ["blocked", "status_mismatch", "not_found", "machine_unknown", "finished", "cancelled", "invalid_params"];
    let out = match out {
        Ok(out) if out.code == 0 => return Sent::Typed,
        Ok(out) => out,
        Err(e) => return Sent::Maybe(format!("{e:#}")),
    };
    let said = format!("hc send: {}{}", out.stderr.trim(), out.stdout.trim());
    let kind = |t: &str| serde_json::from_str::<Value>(t.trim()).ok()?["error"]["kind"].as_str().map(String::from);
    match kind(&out.stdout).or_else(|| kind(&out.stderr)) {
        Some(k) if REFUSALS.contains(&k.as_str()) => Sent::Not(said),
        _ => Sent::Maybe(said),
    }
}

/// Why a command of the tower's has no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quiet {
    /// It wasn't typed: the session isn't free.
    NotTyped,
    NoAnswer,
}

/// What a restart needs of Herdr, Claude Code's files and the rest of the tower.
trait World: Send + Sync {
    fn on(&self) -> bool;
    /// The newest version installed.
    fn newest(&self) -> Option<Version>;
    /// The live terminals here, as `hc ls` rows (`get` has the whole of one). None: Herdr doesn't say.
    fn sessions(&self) -> Option<Vec<hc::Row>>;
    fn get(&self, address: &str) -> Lookup;
    /// Another tower's (a test one's, or the real one's).
    fn left_alone(&self, t: &Value) -> bool;
    fn screen(&self, address: &str) -> String;
    fn file(&self, t: &Value) -> Option<File>;
    /// Its transcript from byte `from` on (None: its end), and how long it is.
    fn rows(&self, t: &Value, from: Option<u64>) -> Option<(String, u64)>;
    /// Whether a prompt is scheduled in it that may still come (None: can't be said).
    fn planned(&self, t: &Value) -> Option<bool>;
    fn known(&self, address: &str) -> Known;
    /// Whether it is in the tab that Herdr's window shows.
    fn shown(&self, address: &str) -> bool;
    /// Whether a shell, a job, an agent or a helper of its own runs (None: can't be said).
    fn work(&self, t: &Value) -> Option<bool>;
    /// Types a line and Enter (`idle`: only while Herdr still calls it idle).
    fn send(&self, address: &str, text: &str, idle: bool) -> Sent;
    /// Presses the key that is `due` by what shows there once a key goes in at once. False: none was.
    fn press(&self, address: &str, due: &dyn Fn(&str) -> Option<&'static str>) -> bool;
    /// Herdr keeps the terminal as a shell if its program dies.
    fn keep(&self, address: &str, on: bool);
    fn account(&self, t: &Value) -> Option<String>;
    /// Ends what is left of the session, and resumes its conversation. Where that starts now.
    fn resume(&self, k: &Kept) -> Result<String>;
    /// Waits for one resumed at `address` to run.
    fn up(&self, address: &str) -> Result<()>;
    /// What waits for the session at `old` waits for it at `new`.
    fn follow(&self, old: &str, new: &str);
    /// What waited for it may go in.
    fn released(&self, address: &str);
    fn card(&self, conversation: &str, card: Option<crate::failover::Card>);
    fn record(&self, address: &str, text: &str, status: &str);
    fn quiet_ms(&self) -> u64;
    fn sleep(&self, ms: u64);
    fn now(&self) -> u64;
}

/// Why a session isn't restarted now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    // No update for it, or not the tower's to restart.
    NotOurs,
    UpToDate,
    Over,
    // It has an update, and waits for this:
    Works,
    NoBox,
    HalfTyped,
    PutAside,
    Background,
    Fresh,
    Shown,
    Typed,
    Asks,
    Answer,
    GoingIn,
    Moves,
    Loop,
    Planned,
    Unknown,
}

impl Wait {
    /// In the log's words (None: nothing waits).
    fn word(self) -> Option<&'static str> {
        Some(match self {
            Wait::NotOurs | Wait::UpToDate | Wait::Over => return None,
            Wait::Works => "it works, or did a moment ago",
            Wait::NoBox => "something other than its input box is open",
            Wait::HalfTyped => "something is half typed in it",
            Wait::PutAside => "a draft is put aside in it",
            Wait::Background => "something of its own runs in the background",
            Wait::Fresh => "its screen changed a moment ago",
            Wait::Shown => "it is in the tab that is shown, and someone may be reading there",
            Wait::Typed => "the tower typed into it a moment ago",
            Wait::Asks => "a question about it waits for the user",
            Wait::Answer => "an answer of the user's is on its way to it",
            Wait::GoingIn => "a message is going in",
            Wait::Moves => "it moves to another account, or waits for one",
            Wait::Loop => "it waits for a wake-up it set itself, which a restart would drop",
            Wait::Planned => "a prompt is scheduled in it, which a restart may drop",
            Wait::Unknown => "the tower can't tell whether something of its own runs or is scheduled",
        })
    }
}

/// A session that may be restarted now.
struct Ready {
    address: String,
    t: Value,
    file: File,
}

/// How a restarted session stands.
enum Came {
    /// At its input box again.
    Back,
    Refused(String),
    /// Its program ended.
    Ended,
    NotYet(Not),
}

/// Why it isn't back yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Not {
    /// It runs what it ran, at rest, and said nothing to `/restart`.
    Unmoved,
    /// It runs what it ran, and works: `/restart` may come after that turn.
    Working,
    /// The new version stands there, with something open in it, or at work.
    Up,
    /// It can't be told, or it is on its way.
    Unsure,
}

/// What is next for a session in the middle of a restart.
#[derive(PartialEq)]
enum Next {
    /// The stage it is in now, at once.
    Now,
    /// Nothing now: looked at again with the next look.
    Look,
}

struct Restarts {
    book: Mutex<Book>,
    path: PathBuf,
    world: Arc<dyn World>,
    /// Each candidate's screen, and since when it is the same.
    seen: Mutex<BTreeMap<String, Seen>>,
    /// Why each waits, as last logged.
    waits: Mutex<BTreeMap<String, Wait>>,
}

#[derive(PartialEq)]
struct Seen {
    conversation: String,
    words: u64,
    mode: Option<String>,
    since: u64,
}

/// Looks every `EVERY`. (A test daemon too: it handles only test sessions.)
pub fn start(decisions: super::decisions::Decisions, asks: super::asks::Asks, sendq: super::sendq::SendQueue) {
    let _ = std::thread::Builder::new().name("restart-updates".into()).spawn(move || {
        let restarts = Restarts::open(restart::path(), Arc::new(Real { decisions, asks, sendq, plans: Default::default() }));
        std::thread::sleep(FIRST);
        loop {
            // (One that broke off must not keep a session's queue held for good.)
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| restarts.look())).is_err() {
                eprintln!("[restart] a look broke off: nothing is held any more");
                lock(&HELD).clear();
            }
            std::thread::sleep(EVERY);
        }
    });
}

fn at_rest(t: &Value) -> bool {
    // (Herdr's own word: `hc::status` calls a turn done whose background work runs on.)
    t["state"] == "live"
        && matches!(t["status"]["state"].as_str(), Some("idle" | "done"))
        && !hc::background_only(t["status"]["msg"].as_str().unwrap_or(""))
}

fn argv(t: &Value) -> Vec<String> {
    t["foreground"]["argv"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

impl Restarts {
    fn open(path: PathBuf, world: Arc<dyn World>) -> Restarts {
        let mut book = restart::load_from(&path);
        // Nobody watched those a daemon before this one was in the middle of:
        // the user may have been there. (One already resumed isn't again.)
        for e in book.sessions.values_mut().filter(|e| e.open() && !e.mended) {
            e.touched = true;
        }
        Restarts { book: Mutex::new(book), path, world, seen: Mutex::default(), waits: Mutex::default() }
    }

    /// Whether it is written.
    fn save(&self, b: &Book) -> bool {
        serde_json::to_string_pretty(b)
            .map_err(anyhow::Error::from)
            .and_then(|t| Ok(crate::save::whole(&self.path, t)?))
            .inspect_err(|e| eprintln!("[restart] {}: {e:#}", self.path.display()))
            .is_ok()
    }

    fn put(&self, id: &str, e: &Entry) -> bool {
        let mut b = lock(&self.book);
        b.sessions.insert(id.to_string(), e.clone());
        self.save(&b)
    }

    fn look(&self) {
        let w = self.world.as_ref();
        let Some(sessions) = w.sessions() else { return };
        // (By this list: one resumed in a new terminal below isn't in it yet.)
        self.tidy(&sessions);
        self.take_up();
        self.moved_on();
        // What is begun is finished first, the switch off or not.
        let open: Vec<(String, Entry)> =
            lock(&self.book).sessions.iter().filter(|(_, e)| e.open()).map(|(id, e)| (id.clone(), e.clone())).collect();
        for (id, e) in open {
            lock(&HELD).insert(e.address.clone());
            self.go_on(&id, e);
        }
        // One at a time: a question the new version comes up with stands in one session, not in all.
        if !w.on() || lock(&self.book).sessions.values().any(Entry::open) {
            return;
        }
        let Some(newest) = w.newest() else { return };
        for row in &sessions {
            let address = row.address.as_str();
            // The list's rows lack its labels, its command line and since when: a Claude Code session is read whole.
            let looked = match row.agent.as_str() {
                "claude-code" => match w.get(address) {
                    Lookup::Found(t) => self.ready(&t, &newest),
                    _ => Err(Wait::Unknown),
                },
                _ => Err(Wait::NotOurs),
            };
            match looked {
                // One at a time: the next one with the next look.
                Ok(r) => {
                    lock(&self.waits).remove(address);
                    return self.restart(r, &newest);
                }
                Err(why) => {
                    let was = lock(&self.waits).insert(address.to_string(), why);
                    if was != Some(why)
                        && let Some(word) = why.word()
                    {
                        eprintln!("[restart] {address} has a Claude Code update and waits: {word}");
                    }
                }
            }
        }
    }

    /// One whose `/restart` seemed to do nothing runs the new version after
    /// all (it had a turn to end first, or was slow): gone on with.
    fn take_up(&self) {
        let w = self.world.as_ref();
        let late: Vec<(String, Entry)> = lock(&self.book)
            .sessions
            .iter()
            .filter(|(_, e)| e.stage == Stage::Later && e.typed && w.now().saturating_sub(e.at_ms) < LATE_MS)
            .map(|(id, e)| (id.clone(), e.clone()))
            .collect();
        for (id, mut e) in late {
            let Lookup::Found(t) = w.get(&e.address) else { continue };
            if t["state"] == "live" && w.file(&t).is_some_and(|f| f.conversation == id && f.version != e.from) {
                (e.stage, e.at_ms, e.typed, e.touched) = (Stage::Back, w.now(), false, true);
                self.put(&id, &e);
            }
        }
    }

    /// Told to stay on the old version, one runs another by now (the tower's
    /// next try, or the user's own `/restart`), or the switch is off and
    /// nothing is tried any more: its card goes.
    fn moved_on(&self) {
        let w = self.world.as_ref();
        let told: Vec<(String, Entry)> =
            lock(&self.book).sessions.iter().filter(|(_, e)| e.stays && !e.open()).map(|(id, e)| (id.clone(), e.clone())).collect();
        for (id, mut e) in told {
            let moved = || matches!(w.get(&e.address), Lookup::Found(t) if w.file(&t).is_some_and(|f| f.conversation != id || f.version != e.from));
            if !w.on() || moved() {
                w.card(&id, None);
                // (Turned on again, it is counted anew.)
                (e.stays, e.missed) = (false, 0);
                self.put(&id, &e);
            }
        }
    }

    /// The book without what is long over, and no card for a session that is
    /// gone (one whose program was lost keeps it: nothing else tells of it).
    fn tidy(&self, sessions: &[hc::Row]) {
        let live = |a: &str| sessions.iter().any(|t| t.address == a);
        lock(&self.seen).retain(|a, _| live(a));
        lock(&self.waits).retain(|a, _| live(a));
        let mut b = lock(&self.book);
        let was = b.clone();
        for (id, e) in b.sessions.iter_mut().filter(|(_, e)| (e.card && !e.lost || e.stays) && !live(&e.address)) {
            self.world.card(id, None);
            (e.card, e.stays) = (false, false);
        }
        b.tidy(self.world.now());
        if *b != was {
            self.save(&b);
        }
    }

    /// Whether this session may be restarted now. Every guard is here.
    fn ready(&self, t: &Value, newest: &Version) -> Result<Ready, Wait> {
        let w = self.world.as_ref();
        let (now, quiet) = (w.now(), w.quiet_ms());
        let address = t["address"].as_str().unwrap_or_default().to_string();
        let here = !address.is_empty() && !address.contains('/') && !t["machine"].is_string();
        // Not the towers' own terminals, nor those they keep for themselves (the planner, the reviewers).
        let ours = crate::brain::brain_of(t).is_none() && t["labels"]["tower.role"].as_str().is_none_or(str::is_empty);
        if !here || !ours || w.left_alone(t) {
            return Err(Wait::NotOurs);
        }
        let file = w.file(t).filter(|f| !f.conversation.is_empty()).ok_or(Wait::NotOurs)?;
        if Version::parse(&file.version).is_none_or(|v| v >= *newest) {
            return Err(Wait::UpToDate);
        }
        if !lock(&self.book).may(&file.conversation, newest, now) {
            return Err(Wait::Over);
        }
        let rests = |ms: u64| now.saturating_sub(ms) >= quiet;
        if !at_rest(t) || !matches!(file.status.as_str(), "" | "idle") || !t["status_ms"].as_u64().is_some_and(rests) {
            return Err(Wait::Works);
        }
        let screen = restart::read(&w.screen(&address));
        // Someone is at it: it is quiet from when that is over.
        if screen.as_ref().is_none_or(|s| !s.typed.is_empty() || s.stashed || s.open) {
            lock(&self.seen).remove(&address);
        }
        let screen = screen.ok_or(Wait::NoBox)?;
        // Since when it is the same: from the first look at it on.
        let since = {
            let mut seen = lock(&self.seen);
            let mut is = Seen { conversation: file.conversation.clone(), words: screen.words, mode: screen.mode.clone(), since: now };
            if let Some(was) = seen.get(&address) {
                is.since = was.since;
                if is != *was {
                    is.since = now;
                }
            }
            let since = is.since;
            seen.insert(address.clone(), is);
            since
        };
        if !screen.update {
            return Err(Wait::UpToDate);
        }
        if !screen.typed.is_empty() {
            return Err(Wait::HalfTyped);
        }
        if screen.stashed {
            return Err(Wait::PutAside);
        }
        if screen.background {
            return Err(Wait::Background);
        }
        if screen.open {
            return Err(Wait::NoBox);
        }
        if !rests(since) {
            return Err(Wait::Fresh);
        }
        // Someone may be reading there. (Not for good: the last one shown stays so overnight.)
        let still = since.max(t["status_ms"].as_u64().unwrap_or(now));
        if now.saturating_sub(still) < restart::SHOWN_MS && w.shown(&address) {
            return Err(Wait::Shown);
        }
        let k = w.known(&address);
        let no = [
            (k.moves, Wait::Moves),
            (k.asks, Wait::Asks),
            (k.answer, Wait::Answer),
            (k.going_in, Wait::GoingIn),
            (k.typed, Wait::Typed),
            (!rests(k.hook_ms), Wait::Works),
        ];
        if let Some((_, why)) = no.into_iter().find(|(is, _)| *is) {
            return Err(why);
        }
        let (rows, _) = w.rows(t, None).ok_or(Wait::Unknown)?;
        if restart::wakes_itself(&rows, now) {
            return Err(Wait::Loop);
        }
        if w.planned(t).ok_or(Wait::Unknown)? {
            return Err(Wait::Planned);
        }
        // Last: it takes a look at every process.
        match w.work(t) {
            Some(false) => Ok(Ready { address, t: t.clone(), file }),
            Some(true) => Err(Wait::Background),
            None => Err(Wait::Unknown),
        }
    }

    fn restart(&self, r: Ready, newest: &Version) {
        let (address, id) = (r.address.clone(), r.file.conversation.clone());
        lock(&HELD).insert(address.clone());
        self.try_restart(r, newest);
        if !lock(&self.book).sessions.get(&id).is_some_and(Entry::open) {
            self.release(&address);
        }
    }

    fn release(&self, address: &str) {
        if lock(&HELD).remove(address) {
            self.world.released(address);
        }
    }

    fn try_restart(&self, r: Ready, newest: &Version) {
        let w = self.world.as_ref();
        // Again, now that nothing new goes in: something may have on the way here.
        let Lookup::Found(t) = w.get(&r.address) else { return };
        let Ok(r) = self.ready(&t, newest) else { return };
        let (a, id) = (r.address.as_str(), r.file.conversation.as_str());
        let name = r.file.name.clone().or_else(|| hc::name(&r.t).map(String::from)).unwrap_or_else(|| a.to_string());
        let space = crate::spaces::space_of(&r.t);
        let mut e = Entry::default();
        if let Some(was) = lock(&self.book).sessions.get(id) {
            if was.to == newest.to_string() {
                (e.tries, e.again_ms, e.told, e.missed) = (was.tries, was.again_ms, was.told, was.missed);
            }
            // (A card of an update before is still open: it goes with the session.)
            (e.card, e.lost, e.stays) = (was.card, was.lost, was.stays);
        }
        (e.address, e.called) = (a.to_string(), crate::failover::called(&name, space.as_deref(), None));
        (e.from, e.to) = (r.file.version.clone(), newest.to_string());
        let later = |mut e: Entry, why: &str| {
            eprintln!("[restart] {a} ({}) isn't restarted now: {why}", e.called);
            e.later(w.now());
            self.put(id, &e);
        };
        let not_begun = |mut e: Entry, why: &str| {
            eprintln!("[restart] {a} ({}) isn't restarted now: {why}", e.called);
            self.not_begun(id, &mut e);
            self.put(id, &e);
        };
        let Some(effort) = self.ask_effort(a, &r.t, "status").ok().and_then(|said| restart::effort_of(&said)) else {
            return not_begun(e, "/effort status didn't answer");
        };
        let argv = argv(&r.t);
        let Some((rows, read_to)) = w.rows(&r.t, None) else { return later(e, "its transcript can't be read") };
        // (Its mode as it is now: a key changes it while the effort is asked.)
        let Some(screen) = restart::read(&w.screen(a)) else { return later(e, "its input box isn't there any more") };
        e.before = Before {
            name: r.file.name.clone(),
            ran: restart::ran(&rows, &argv),
            effort: effort.level,
            ultracode: effort.ultracode,
            mode: screen.mode,
        };
        (e.read_to, e.turn, e.was_kept) = (read_to, hc::turn(&r.t), r.t["keep"] == true);
        (e.typed, e.stage, e.at_ms) = (true, Stage::Restarting, w.now());
        e.folders = restart::folders(&argv, r.t["cwd"].as_str().unwrap_or_default());
        e.reopen = Some(Kept {
            session_id: id.to_string(),
            app: "claude-code".into(),
            space: space.unwrap_or_default(),
            tab: crate::reopen::tab_of(&r.t),
            address: a.to_string(),
            name: r.file.name.clone().unwrap_or_default(),
            cwd: r.t["foreground"]["cwd"].as_str().or(r.t["cwd"].as_str()).unwrap_or_default().to_string(),
            account: w.account(&r.t),
            flags: restart::flags(&crate::reopen::flags_of(&argv), &e.before),
            labels: crate::reopen::tower_labels(&r.t),
            ..Default::default()
        });
        if !self.put(id, &e) {
            // A daemon after this one wouldn't know that ultracode is owed.
            e.typed = false;
            return later(e, "what it had can't be written down");
        }
        // Should the new version not come up, a shell is left to resume it in.
        w.keep(a, true);
        eprintln!(
            "[restart] {a} ({}) is restarted: Claude Code {} → {}, effort {}{}",
            e.called,
            e.from,
            e.to,
            e.before.effort,
            if e.before.ultracode { ", ultracode" } else { "" }
        );
        match self.type_in(a, "/restart") {
            Sent::Typed => {}
            Sent::Not(why) => {
                self.unkeep(&e);
                e.typed = false;
                return not_begun(e, &why);
            }
            // What the session does tells.
            Sent::Maybe(why) => {
                eprintln!("[restart] {a}: /restart may not have gone in: {why}");
                e.unsure = true;
            }
        }
        if !e.unsure {
            e.missed = 0;
        }
        self.go_on(id, e);
    }

    /// Nothing of its restart went in: again soon, and after a few times in
    /// a row the user hears of it, once.
    fn not_begun(&self, id: &str, e: &mut Entry) {
        e.not_begun(self.world.now());
        if e.missed >= restart::TELL_AFTER && !e.stays {
            e.stays = true;
            self.world.card(id, Some(restart::stays_card(e)));
        }
    }

    /// Types a command into the session's empty input box, while it is at rest.
    fn type_in(&self, address: &str, text: &str) -> Sent {
        let w = self.world.as_ref();
        let _typing = match hc::typing_within(address, hc::HISTORY_ENDS) {
            Ok(t) => t,
            Err(e) => return Sent::Not(e.to_string()),
        };
        let idle = match w.get(address) {
            // (hc looks at that once more as it types; it has no such check for a turn that is done.)
            Lookup::Found(t) if at_rest(&t) => t["status"]["state"] == "idle",
            _ => return Sent::Not("it isn't idle any more".into()),
        };
        match restart::read(&w.screen(address)) {
            Some(s) if s.typed.is_empty() => w.send(address, text, idle),
            Some(_) => Sent::Not("something is half typed in it".into()),
            None => Sent::Not("its input box isn't there".into()),
        }
    }

    /// What `/effort <arg>` answers.
    fn ask_effort(&self, address: &str, t: &Value, arg: &str) -> Result<String, Quiet> {
        let w = self.world.as_ref();
        let (_, from) = w.rows(t, None).ok_or(Quiet::NoAnswer)?;
        if let Sent::Not(why) = self.type_in(address, &format!("/effort {arg}")) {
            eprintln!("[restart] {address}: /effort {arg} wasn't typed: {why}");
            return Err(Quiet::NotTyped);
        }
        let until = w.now() + ANSWER_MS;
        while w.now() < until {
            w.sleep(500);
            if let Some(a) = w.rows(t, Some(from)).and_then(|(rows, _)| restart::answer_to(&rows, &["effort"])) {
                return Ok(a);
            }
        }
        Err(Quiet::NoAnswer)
    }

    /// Goes on with a restart from the stage it is in, as far as it goes now.
    fn go_on(&self, id: &str, mut e: Entry) {
        // (Two resumes' worth of stages at most: never a loop that runs on.)
        for _ in 0..6 {
            let next = match e.stage {
                Stage::Restarting | Stage::Mending => self.come_back(id, &mut e),
                Stage::Back => self.check(id, &mut e),
                _ => Next::Look,
            };
            self.put(id, &e);
            if next == Next::Look {
                break;
            }
        }
        if !e.open() {
            self.unkeep(&e);
            self.release(&e.address);
        }
    }

    fn unkeep(&self, e: &Entry) {
        if !e.was_kept {
            self.world.keep(&e.address, false);
        }
    }

    /// Waits until the session is at its input box again.
    fn come_back(&self, id: &str, e: &mut Entry) -> Next {
        let w = self.world.as_ref();
        let until = e.at_ms + BACK_MS;
        let (mut looks, mut ended, mut up) = (0, 0, 0);
        let not = loop {
            looks += 1;
            match self.came(e) {
                Came::Back => {
                    (e.stage, e.at_ms, e.typed) = (Stage::Back, w.now(), false);
                    return Next::Now;
                }
                Came::Refused(said) => {
                    e.refused(&said, w.now());
                    // (It did go in: the card that says it couldn't be begun, and
                    // to type /restart, isn't true any more, and no miss counts.)
                    if e.stays {
                        w.card(id, None);
                    }
                    (e.stays, e.missed) = (false, 0);
                    eprintln!("[restart] {} ({}) says no: {said}", e.address, e.called);
                    if !e.told {
                        e.told = true;
                        w.record(&e.address, &restart::refused_line(e, &said), "refused");
                    }
                    return Next::Look;
                }
                // Three looks running: not the moment in between.
                Came::Ended if ended == 2 && (e.up || e.touched) => return self.closed(id, e),
                Came::Ended if ended == 2 => return self.mend(id, e, "its program ended".into()),
                Came::Ended => ended += 1,
                Came::NotYet(not) => {
                    ended = 0;
                    // (For a moment there is no box yet; then something else is in its place.)
                    up = if matches!(not, Not::Up) { up + 1 } else { 0 };
                    e.up |= up >= UP;
                    if w.now() >= until && (e.touched || looks >= LOOKS) {
                        break not;
                    }
                }
            }
            w.sleep(1000);
        };
        // From here on it is looked at now and then only.
        e.touched = true;
        match not {
            Not::Unmoved => {
                eprintln!("[restart] {} ({}): /restart did nothing", e.address, e.called);
                if e.unsure { self.not_begun(id, e) } else { e.later(w.now()) }
                Next::Look
            }
            Not::Working => {
                if w.now().saturating_sub(e.at_ms) >= OWED_MS {
                    e.later(w.now());
                }
                Next::Look
            }
            Not::Up => {
                e.up = true;
                self.overdue(id, e, BUSY)
            }
            Not::Unsure => self.overdue(id, e, BUSY),
        }
    }

    fn came(&self, e: &mut Entry) -> Came {
        let w = self.world.as_ref();
        let t = match w.get(&e.address) {
            Lookup::Found(t) => t,
            Lookup::Gone => return Came::Ended,
            Lookup::Unreachable(_) => return Came::NotYet(Not::Unsure),
        };
        if t["state"] != "live" || crate::reopen::kept_shell(&t) {
            return Came::Ended;
        }
        let file = w.file(&t);
        if e.stage == Stage::Restarting && file.as_ref().is_some_and(|f| f.version == e.from) {
            let said = w
                .rows(&t, Some(e.read_to))
                .and_then(|(rows, _)| restart::answer_to(&rows, &["restart", "update"]))
                .map(|a| restart::restart_said(&a));
            match said {
                Some(Said::Refused(why)) => return Came::Refused(why),
                Some(Said::Started) if w.now() < e.at_ms + SAME_MS => return Came::NotYet(Not::Unsure),
                Some(Said::Started) => {}
                None if at_rest(&t) => return Came::NotYet(Not::Unmoved),
                None => return Came::NotYet(Not::Working),
            }
        }
        let screen = w.screen(&e.address);
        if at_rest(&t)
            && file.is_some()
            && let Some(s) = restart::read(&screen)
        {
            e.came_in = Some(s.mode.unwrap_or_default());
            return Came::Back;
        }
        // Asked only because of the restart, with one answer that leaves it as it
        // was: the whole conversation, not a summary; the folders it had.
        let due = |screen: &str| restart::resume_key(screen).or_else(|| restart::folder_key(screen, &e.folders));
        if e.keys < KEYS + 2 * e.folders.len() as u32 && due(&screen).is_some() {
            // (Looked at again for the key: one that comes late would answer whatever shows by then.)
            let pressed = w.press(&e.address, &due);
            e.keys += u32::from(pressed);
            return Came::NotYet(Not::Unsure);
        }
        // (At a question before it is up it may have written nothing down yet.)
        let asks = t["status"]["state"] == "blocked";
        e.up |= asks;
        let up = file.is_some() || asks;
        Came::NotYet(if up { Not::Up } else { Not::Unsure })
    }

    /// It runs again: is it as it was? And ultracode on again.
    fn check(&self, id: &str, e: &mut Entry) -> Next {
        let w = self.world.as_ref();
        let shell = |t: &Value| t["state"] == "live" && crate::reopen::kept_shell(t);
        let t = match w.get(&e.address) {
            Lookup::Unreachable(_) => return self.overdue(id, e, "Herdr doesn't answer"),
            Lookup::Found(t) if shell(&t) => {
                if e.touched || hc::turn(&t) != e.turn {
                    return self.closed(id, e);
                }
                // Nobody was there: it was lost, unless it is only the moment in between.
                for _ in 0..2 {
                    w.sleep(1000);
                    if !matches!(w.get(&e.address), Lookup::Found(t) if shell(&t)) {
                        return Next::Look;
                    }
                }
                return self.mend(id, e, "its program ended".into());
            }
            Lookup::Found(t) if t["state"] == "live" => t,
            _ => return self.closed(id, e),
        };
        let (Some(file), Some(screen)) = (w.file(&t), restart::read(&w.screen(&e.address))) else { return self.busy(id, e) };
        let here = file.conversation == id;
        // Someone was at it since: what is different now is theirs.
        let someone = |e: &Entry| {
            let from = if here { e.read_to } else { 0 };
            e.touched
                || e.came_in.as_ref().is_some_and(|m| *m != screen.mode.clone().unwrap_or_default())
                || hc::turn(&t) != e.turn
                || w.now().saturating_sub(e.at_ms) > 2 * BACK_MS
                || w.rows(&t, Some(from)).is_some_and(|(rows, _)| restart::someone_there(&rows))
        };
        let mut is = After {
            conversation: file.conversation,
            name: file.name,
            model: restart::flag(&argv(&t), "--model").map(String::from),
            effort: None,
            mode: screen.mode.clone(),
        };
        if !here {
            // (Nothing is typed into a conversation that isn't the one.)
            if someone(e) {
                return self.done(e, &file.version, Some("The user went on there in another conversation."), false);
            }
            return self.put_right(id, e, &is, restart::changed(id, &e.before, &is));
        }
        let said = match self.ask_effort(&e.address, &t, "status") {
            Ok(said) => said,
            Err(quiet) => return self.unanswered(id, e, quiet, "/effort status doesn't answer there"),
        };
        is.effort = restart::effort_of(&said);
        let wrong = restart::changed(id, &e.before, &is);
        let theirs = someone(e);
        if !wrong.is_empty() && !theirs {
            return self.put_right(id, e, &is, wrong);
        }
        let mut ultra = is.effort.as_ref().is_some_and(|e| e.ultracode);
        if e.before.ultracode && !ultra {
            match self.ask_effort(&e.address, &t, "ultracode") {
                Ok(said) if restart::turned_on(&said) => ultra = true,
                Ok(said) => return self.failed(id, e, &format!("ultracode can't be turned on again: it says \"{said}\"")),
                Err(quiet) => return self.unanswered(id, e, quiet, "ultracode is off: `/effort ultracode` doesn't answer there"),
            }
        }
        let note = if !wrong.is_empty() {
            Some(format!("Since then it was changed there: {}.", wrong.join(", and ")))
        } else if is.effort.is_none() {
            Some(format!("Its effort can't be read there: it says \"{said}\"."))
        } else {
            restart::other_model(&e.before, &is).map(|m| {
                let last = e.before.ran.model.as_deref().unwrap_or_default();
                format!("Same conversation, name, effort and permission mode; it runs on the model {m} (it last answered on {last}).")
            })
        };
        self.done(e, &file.version, note.as_deref(), ultra && e.before.ultracode)
    }

    fn done(&self, e: &mut Entry, to: &str, note: Option<&str>, ultra: bool) -> Next {
        e.stage = Stage::Done;
        let line = restart::done_line(e, to, note, ultra);
        eprintln!("[restart] {}: {line}", e.address);
        self.world.record(&e.address, &line, "restarted");
        Next::Look
    }

    /// The user ended it, as far as can be told: nothing is left to do, and
    /// the history says how to open it again, should it have been lost.
    fn closed(&self, id: &str, e: &mut Entry) -> Next {
        eprintln!("[restart] {} ({}) ended after its restart", e.address, e.called);
        self.world.record(&e.address, &restart::closed_line(id, e), "ended");
        e.stage = Stage::Done;
        Next::Look
    }

    /// Someone is at it, or something is open there: later, and what is different then is theirs.
    fn busy(&self, id: &str, e: &mut Entry) -> Next {
        // (A shell where it just was: its program was lost, by nobody's hand.)
        let lost = matches!(self.world.get(&e.address), Lookup::Found(t) if crate::reopen::kept_shell(&t));
        e.touched |= !lost;
        self.overdue(id, e, BUSY)
    }

    /// A command of the tower's got no answer there.
    fn unanswered(&self, id: &str, e: &mut Entry, quiet: Quiet, why: &str) -> Next {
        if quiet == Quiet::NotTyped {
            return self.busy(id, e);
        }
        e.asked += 1;
        e.touched |= restart::read(&self.world.screen(&e.address)).is_some_and(|s| !s.typed.is_empty());
        if e.asked >= ASKS { self.give_up(id, e, why) } else { self.overdue(id, e, why) }
    }

    /// Something is left to do and can't be done now: again with the next look, up to `OWED_MS`.
    fn overdue(&self, id: &str, e: &mut Entry, why: &str) -> Next {
        if self.world.now().saturating_sub(e.at_ms) < OWED_MS { Next::Look } else { self.give_up(id, e, why) }
    }

    /// It is the user's now, if ultracode is what is left.
    fn give_up(&self, id: &str, e: &mut Entry, why: &str) -> Next {
        if e.before.ultracode {
            return self.failed(id, e, &format!("ultracode was on and may be off now ({why})"));
        }
        let to = e.to.clone();
        self.done(e, &to, Some(&format!("Whether it is as it was isn't known: {why}.")), false)
    }

    /// `wrong` isn't as it was, and nobody changed it: once more a look, as
    /// this ends its program, then its conversation is resumed.
    fn put_right(&self, id: &str, e: &mut Entry, is: &After, wrong: Vec<String>) -> Next {
        let w = self.world.as_ref();
        let free = match w.get(&e.address) {
            Lookup::Found(t) => {
                at_rest(&t)
                    && hc::turn(&t) == e.turn
                    && w.file(&t).is_some_and(|f| f.conversation == is.conversation)
                    && w.work(&t) == Some(false)
                    && restart::read(&w.screen(&e.address))
                        .is_some_and(|s| s.typed.is_empty() && !s.stashed && !s.background && !s.open && s.mode == is.mode)
            }
            _ => false,
        };
        if !free {
            return self.busy(id, e);
        }
        // It came back, so the model it runs on is its own: what the transcript tells of it may be older.
        let ran = &e.before.ran;
        let other = restart::other_model(&e.before, is).is_some();
        if !(ran.sure && other || ran.picked && is.model.is_none())
            && let Some(k) = &mut e.reopen
        {
            k.flags = restart::with_flag(&k.flags, "--model", is.model.as_deref());
        }
        self.mend(id, e, wrong.join(", and "))
    }

    /// The one try to put it right: its conversation resumed with what it had.
    fn mend(&self, id: &str, e: &mut Entry, why: String) -> Next {
        let w = self.world.as_ref();
        let Some(k) = e.reopen.clone().filter(|_| !e.mended) else { return self.failed(id, e, &why) };
        eprintln!("[restart] {} ({}) isn't as it was: {why}. Its conversation is resumed", e.address, e.called);
        (e.mended, e.stage, e.at_ms) = (true, Stage::Mending, w.now());
        (e.touched, e.up, e.asked, e.keys, e.came_in) = (false, false, 0, 0, None);
        self.put(id, e);
        let not = |err: anyhow::Error| format!("{why}, and resuming it didn't work ({err:#})");
        let address = match w.resume(&k) {
            Ok(address) => address,
            Err(err) => return self.failed(id, e, &not(err)),
        };
        if address != e.address {
            // Held and in the book where it is now, before what waited follows it there.
            lock(&HELD).insert(address.clone());
            let old = std::mem::replace(&mut e.address, address);
            self.put(id, e);
            w.follow(&old, &e.address);
            self.release(&old);
        }
        if let Err(err) = w.up(&e.address) {
            return self.failed(id, e, &not(err));
        }
        // (Resumed, its turns are counted anew.)
        e.turn = match w.get(&e.address) {
            Lookup::Found(t) => hc::turn(&t),
            _ => None,
        };
        e.at_ms = w.now();
        Next::Now
    }

    fn failed(&self, id: &str, e: &mut Entry, why: &str) -> Next {
        eprintln!("[restart] {} ({}): {why}: the user is told", e.address, e.called);
        // (Not running any more, its card doesn't go with its terminal.)
        let runs = matches!(self.world.get(&e.address), Lookup::Found(t) if t["state"] == "live" && !crate::reopen::kept_shell(&t));
        (e.stage, e.card, e.lost, e.stays) = (Stage::Failed, true, !runs, false);
        self.world.card(id, Some(restart::card(id, e, why)));
        self.world.record(&e.address, &format!("{} isn't as it was after its restart on Claude Code {}: {why}.", e.called, e.to), "failed");
        Next::Look
    }
}

/// Herdr, Claude Code's files and the tower, for real.
struct Real {
    decisions: super::decisions::Decisions,
    asks: super::asks::Asks,
    sendq: super::sendq::SendQueue,
    /// What each transcript says of scheduled prompts, and how far it was read.
    plans: Mutex<HashMap<PathBuf, (u64, restart::Planned)>>,
}

/// Reads what a transcript has more of than `kept` knows: whole lines only.
fn read_plans(path: &Path, kept: &mut (u64, restart::Planned)) -> std::io::Result<()> {
    use std::io::{BufRead, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    if f.metadata()?.len() < kept.0 {
        *kept = Default::default();
    }
    f.seek(SeekFrom::Start(kept.0))?;
    let mut lines = std::io::BufReader::with_capacity(1 << 20, f);
    let mut row = vec![];
    loop {
        row.clear();
        let n = lines.read_until(b'\n', &mut row)?;
        if row.last() != Some(&b'\n') {
            return Ok(());
        }
        kept.0 += n as u64;
        kept.1.row(&String::from_utf8_lossy(&row));
    }
}

/// Whether a prompt that may still come is scheduled in the session whose
/// transcript is at `own`: by itself, an agent of its own, or in a
/// conversation before a `/clear`, as those go on with the program. None: it
/// can't be told, as where the program had another conversation before
/// (`switched`) and nothing says which.
fn planned_in(own: PathBuf, switched: bool, plans: &mut HashMap<PathBuf, (u64, restart::Planned)>, now: u64) -> Option<bool> {
    let (mut left, mut seen, mut deleted) = (vec![own.clone()], BTreeSet::new(), BTreeSet::new());
    while let Some(conversation) = left.pop() {
        if !seen.insert(conversation.clone()) {
            continue;
        }
        let agents = crate::calls::helpers(&conversation, Duration::MAX);
        for path in [conversation.clone()].into_iter().chain(agents) {
            let kept = plans.entry(path.clone()).or_default();
            read_plans(&path, kept).inspect_err(|e| eprintln!("[restart] {}: {e}", path.display())).ok()?;
            deleted.extend(kept.1.deleted.iter().cloned());
            if kept.1.waits(&deleted, now) {
                return Some(true);
            }
        }
        let plan = &plans[&conversation].1;
        if plan.listed {
            break;
        }
        if switched && conversation == own && plan.cleared.is_empty() {
            return None;
        }
        left.extend(plan.cleared.iter().map(|id| conversation.with_file_name(format!("{id}.jsonl"))));
    }
    Some(false)
}

/// Whether a terminal that was started from this one is live (`hc run --bg`):
/// it ends with the session's program. None: it can't be told.
fn helpers_of(address: &str) -> Option<bool> {
    let live = hc::list_on(None).inspect_err(|e| eprintln!("[restart] {address}: {e:#}")).ok()?;
    // (The list doesn't say whose they are.)
    for t in &live {
        match hc::lookup(&t.address) {
            Lookup::Found(t) if t["state"] == "live" && hc::parent(&t) == Some(address) => return Some(true),
            Lookup::Unreachable(_) => return None,
            _ => {}
        }
    }
    Some(false)
}

impl World for Real {
    fn on(&self) -> bool {
        crate::config::Config::live().sessions.restart_on_update
    }

    fn newest(&self) -> Option<Version> {
        crate::claude_code::installed(&crate::claude_code::versions_dir(), SETTLE).pop().map(|(v, _)| v)
    }

    fn sessions(&self) -> Option<Vec<hc::Row>> {
        hc::list_on(None).ok()
    }

    fn get(&self, address: &str) -> Lookup {
        hc::lookup(address)
    }

    fn left_alone(&self, t: &Value) -> bool {
        super::watch::left_alone(t)
    }

    fn screen(&self, address: &str) -> String {
        hc::run(&["read", address]).ok().filter(|o| o.code == 0).map(|o| o.stdout).unwrap_or_default()
    }

    fn file(&self, t: &Value) -> Option<File> {
        let v = crate::questions::session_file_of(crate::accounts::claude_pid(t)?)?;
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        Some(File {
            conversation: text("sessionId"),
            name: Some(text("name")).filter(|n| !n.is_empty() && v["nameSource"] == "user"),
            version: text("version"),
            status: text("status"),
        })
    }

    fn rows(&self, t: &Value, from: Option<u64>) -> Option<(String, u64)> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(crate::questions::transcript_path_of(crate::accounts::claude_pid(t)?)?).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(from.unwrap_or(len.saturating_sub(TAIL)).min(len))).ok()?;
        let mut bytes = vec![];
        f.take(2 * TAIL).read_to_end(&mut bytes).ok()?;
        Some((String::from_utf8_lossy(&bytes).into_owned(), len))
    }

    fn planned(&self, t: &Value) -> Option<bool> {
        let pid = crate::accounts::claude_pid(t)?;
        // (Claude Code writes since when it has this conversation only if it had another one before.)
        let switched = !crate::questions::session_file_of(pid)?["sessionSince"].is_null();
        planned_in(crate::questions::transcript_path_of(pid)?, switched, &mut lock(&self.plans), self.now())
    }

    fn known(&self, address: &str) -> Known {
        Known {
            hook_ms: super::sessions::registry().get(address).map_or(0, |s| s.event_ms),
            typed: super::typed::typed_lately(address, self.quiet_ms()),
            asks: self.asks.list().iter().any(|s| s.session == address) || self.decisions.asks_about(address),
            answer: self.asks.answer_on_its_way(address),
            going_in: super::sendq::going_in(address),
            moves: super::failover::holds(address),
        }
    }

    fn shown(&self, address: &str) -> bool {
        crate::spaces::shown().iter().any(|a| a == address)
    }

    fn work(&self, t: &Value) -> Option<bool> {
        let address = t["address"].as_str()?;
        let v = super::running::look_at(address).inspect_err(|e| eprintln!("[restart] {address}: {e:#}")).ok()?;
        let any = |k: &str| v[k].as_array().is_some_and(|a| !a.is_empty());
        let path = crate::questions::transcript_path_of(crate::accounts::claude_pid(t)?)?;
        Some(
            any("shells")
                || any("jobs")
                || any("helpers")
                || !super::running::jobs_of(address).is_empty()
                || helpers_of(address)?
                || !crate::calls::helpers(&path, Duration::from_millis(self.quiet_ms())).is_empty(),
        )
    }

    fn send(&self, address: &str, text: &str, idle: bool) -> Sent {
        // As the daemon itself: from inside a session, hc would type it as that session's message.
        let mut cmd = std::process::Command::new(crate::config::hc_bin());
        cmd.arg("send").args(if idle { &["--if", "idle"][..] } else { &[] });
        cmd.args(["--json", "--", address, text]).env_remove("HC_TERMINAL_ID").env_remove("HC_SCOPE");
        sent(hc::output_within(cmd, "hc send", TYPE_WITHIN))
    }

    fn press(&self, address: &str, due: &dyn Fn(&str) -> Option<&'static str>) -> bool {
        // (Not for long, here and below: the other sessions wait for this one's turn.)
        let later = |e: &dyn std::fmt::Display| eprintln!("[restart] {address}: its question is answered later: {e:#}");
        let _typing = match hc::typing_within(address, hc::SOON) {
            Ok(t) => t,
            Err(e) => {
                later(&e);
                return false;
            }
        };
        let shows = || due(&self.screen(address));
        // (It may have gone while somebody else was at that terminal: F12 is for a question, a shell writes it out.)
        if shows().is_none() {
            return false;
        }
        if let Err(e) = hc::free_within(address, KEY_WITHIN) {
            later(&e);
            return false;
        }
        // One that was cut off may have gone in: it counts.
        shows().is_some_and(|key| hc::run(&["keys", address, key]).map_or(true, |o| o.code <= 0))
    }

    fn keep(&self, address: &str, on: bool) {
        let args: &[&str] = if on { &["keep", address] } else { &["keep", address, "--off"] };
        let _ = hc::run(args);
    }

    fn account(&self, t: &Value) -> Option<String> {
        crate::accounts::of_terminal(t)
    }

    fn resume(&self, k: &Kept) -> Result<String> {
        let hands = super::failover::hands(self.sendq.clone());
        let t = hc::get(&k.address).filter(|t| t["state"] == "live" && !crate::reopen::kept_shell(t));
        if let Some(t) = t {
            super::failover::end_for_a_shell(hands.as_ref(), &k.address, crate::accounts::claude_pid(&t).context("no claude runs there")?)?;
        }
        super::reopen::resume_one(k)
    }

    fn up(&self, address: &str) -> Result<()> {
        super::failover::started(super::failover::hands(self.sendq.clone()).as_ref(), address, "")
    }

    fn follow(&self, old: &str, new: &str) {
        self.sendq.follow(old, new);
    }

    fn released(&self, address: &str) {
        self.sendq.kick();
        // An answer the user gave meanwhile: nothing else may tell that it can go in now.
        if self.asks.answer_waits(address)
            && let Some(t) = hc::get(address)
        {
            self.asks.seen(address, &t, &hc::status_live(&t));
        }
    }

    fn card(&self, conversation: &str, card: Option<crate::failover::Card>) {
        self.decisions.offer_restart(conversation, card);
    }

    fn record(&self, address: &str, text: &str, status: &str) {
        let (address, text, status) = (address.to_string(), text.to_string(), status.to_string());
        crate::history::later(move || crate::history::record_session_as("restart", &address, &text, Some(&status), true));
    }

    fn quiet_ms(&self) -> u64 {
        // (A test daemon may be told to wait less.)
        let told = super::watch::test_daemon().then(|| std::env::var("HERDER_TOWER_RESTART_QUIET").ok()?.parse::<u64>().ok()).flatten();
        told.map_or(restart::QUIET_MS, |s| s * 1000)
    }

    fn sleep(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn now(&self) -> u64 {
        crate::history::now_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::tests::{FOOT, LINE, PLAN, called, folder_question, gave, how_to_resume, scheduled, screen};
    use anyhow::bail;
    use serde_json::json;

    const MIN: u64 = 60_000;
    const OLD: &str = "9.0.1";
    const NEW: &str = "9.0.2";
    const BUSY: &str = "Can't restart while work is running in the background. Wait for it to finish or stop it in /tasks, then try again.";

    /// What the rest of the tower knows of an answer: also of one that waits for nothing any more, since it is typed.
    #[test]
    fn an_answer_on_its_way_is_known() {
        let file = std::env::temp_dir().join(format!("herder-tower-restart-knows-{}.json", std::process::id()));
        let (asks, decisions, _) = crate::daemon::asks::tests::deciding(|| crate::tell::Level::Decisions);
        let w = Real { decisions, asks: asks.clone(), sendq: super::super::sendq::SendQueue::at(file), plans: Default::default() };
        assert!(!w.known("tw-knows").answer);
        asks.goes_in_test("tw-knows");
        assert!(w.known("tw-knows").answer && !w.known("tw-knows-not").answer && !asks.answer_waits("tw-knows"));
        // (Between the two: it waits no more, and isn't noted as going in yet.)
        asks.taken_out_test("tw-knows-out");
        assert!(w.known("tw-knows-out").answer && !asks.answer_waits("tw-knows-out"));
    }

    /// What `/restart` does in a made-up session.
    #[derive(Clone, PartialEq)]
    enum Does {
        Updates,
        Refuses(&'static str),
        Nothing,
        /// The new version doesn't come up.
        Dies,
        /// Its program seems gone for a moment, and comes up after all.
        Blinks,
        /// Neither does it, and Herdr keeps no shell.
        Vanishes,
        /// It comes up at a question.
        Asks,
        /// It asks whether to go on from a summary.
        AsksHow,
        /// It asks about this folder.
        AsksFolder(&'static str),
        /// It says nothing until it is up.
        Late,
        /// It comes up on another model than the transcript tells of.
        OnModel(&'static str),
        /// Its `/effort` has other words.
        Rewords,
        /// Its `/effort` says nothing.
        Mute,
        /// Its account has no ultracode any more.
        NoUltra,
        LosesEffort,
        LosesConversation,
        /// It starts again on the version it ran.
        Stays,
    }

    /// A made-up session, which answers as Claude Code does.
    struct Sim {
        conversation: String,
        version: String,
        file_status: String,
        state: String,
        msg: String,
        status_ms: u64,
        turn: u64,
        keep: bool,
        shell: bool,
        gone: bool,
        argv: Vec<String>,
        labels: Value,
        name: Option<String>,
        app: String,
        said: String,
        over: String,
        foot: String,
        typed: String,
        dialog: bool,
        /// The line of the resume dialog its cursor stands on, and what was taken there.
        how: Option<usize>,
        took: Option<usize>,
        /// Whether a prompt is scheduled in it can't be read.
        unread: bool,
        /// It is in the shown tab.
        shown: bool,
        /// The folder it asks about, and where the cursor stands.
        folder: Option<(&'static str, usize)>,
        /// It takes no key; how many it was given.
        deaf: bool,
        pressed: u32,
        /// How often its terminal keeps a key back, and what becomes of it while one is waited for.
        kept_back: u32,
        meanwhile: Option<fn(&mut Sim)>,
        effort: String,
        ultra: bool,
        /// `/effort` answers.
        answers: bool,
        /// It does, in words of its own.
        reworded: bool,
        /// Typed text goes in, and hc doesn't say so.
        unsaid: bool,
        /// Typing what starts like this hangs (something else has hold of its terminal), and how often it did.
        stuck: &'static str,
        hung: u32,
        /// Herdr doesn't answer for it.
        unreachable: bool,
        /// It writes its session file only once it is past its questions.
        unfiled: bool,
        rows: Vec<String>,
        /// Its transcript, while it is in another conversation.
        left: Vec<String>,
        known: Known,
        work: Option<bool>,
        does: Does,
        /// Resumed by the tower, it has what it was given.
        mends: bool,
        /// Resumed, its effort is still another one.
        still: bool,
        sent: Vec<String>,
        /// A shell stood in its terminal when it was resumed.
        in_shell: bool,
        resumed: Vec<Kept>,
        released: u32,
    }

    #[derive(Default)]
    struct All {
        now: u64,
        off: bool,
        sims: BTreeMap<String, Sim>,
        cards: Vec<(String, Option<crate::failover::Card>)>,
        records: Vec<(String, String)>,
        /// What happens at a time.
        then: Vec<(u64, Box<dyn FnOnce(&mut Sim) + Send>, String)>,
        /// What happens as `hc get` is asked the next time (the second look).
        on_get: Option<Box<dyn FnOnce(&mut Sim) + Send>>,
        /// What happens right before `/restart` is typed.
        on_send: Option<Box<dyn FnOnce(&mut Sim) + Send>>,
        /// The Mac sleeps this long, a second after `/restart`.
        nap: u64,
        /// The queue's items that went from one terminal to another.
        followed: Vec<(String, String)>,
        newest: Option<String>,
        /// The book's file, and what it said when `/restart` was typed.
        book: PathBuf,
        typed_at: Vec<Option<Stage>>,
    }

    #[derive(Default)]
    struct Fake(Mutex<All>);

    fn sim(now: u64) -> Sim {
        Sim {
            conversation: "c1".into(),
            version: OLD.into(),
            file_status: "idle".into(),
            state: "idle".into(),
            msg: String::new(),
            status_ms: now - 10 * MIN,
            turn: 4,
            keep: false,
            shell: false,
            gone: false,
            argv: ["/bin/claude", "--model", "sonnet", "--effort", "high"].map(String::from).to_vec(),
            labels: json!({ "where": "Shop / 2" }),
            name: None,
            app: "claude-code".into(),
            said: "⏺ Fixed the login.".into(),
            over: LINE.into(),
            foot: FOOT.into(),
            typed: String::new(),
            dialog: false,
            how: None,
            took: None,
            unread: false,
            shown: false,
            folder: None,
            deaf: false,
            pressed: 0,
            kept_back: 0,
            meanwhile: None,
            effort: "high".into(),
            ultra: true,
            answers: true,
            reworded: false,
            unsaid: false,
            stuck: "",
            hung: 0,
            unreachable: false,
            unfiled: false,
            rows: vec![json!({ "type": "assistant", "message": { "model": "claude-sonnet-5-6", "content": [] } }).to_string()],
            left: vec![],
            known: Known::default(),
            work: Some(false),
            does: Does::Updates,
            mends: true,
            still: false,
            sent: vec![],
            in_shell: false,
            resumed: vec![],
            released: 0,
        }
    }

    impl Sim {
        fn t(&self, address: &str) -> Value {
            let argv = if self.shell { vec!["-zsh".to_string()] } else { self.argv.clone() };
            json!({
                "address": address, "name": self.name, "state": if self.gone { "exited" } else { "live" }, "status_ms": self.status_ms, "turn": self.turn, "keep": self.keep, "labels": self.labels, "pid": 7, "cwd": "/w/shop",
                "status": { "app": self.app, "state": self.state, "msg": self.msg },
                "foreground": { "argv": argv, "pid": 7, "cwd": "/w/shop" },
            })
        }

        /// `command` was typed there, and printed `out`.
        fn ran(&mut self, command: &str, out: &str) {
            let (name, args) = command.split_once(' ').unwrap_or((command, ""));
            for t in [
                format!("<command-name>/{name}</command-name>\n<command-args>{args}</command-args>"),
                format!("<local-command-stdout>{out}</local-command-stdout>"),
            ] {
                self.rows.push(json!({ "type": "user", "rowSource": "local", "message": { "content": t } }).to_string());
            }
        }

        fn types(&mut self, text: &str) {
            self.sent.push(text.to_string());
            match text {
                "/effort status" if self.reworded => self.ran("effort status", "Effort: high, with ultracode"),
                "/effort status" if self.answers => {
                    let ultra = if self.ultra { " · Ultracode on" } else { "" };
                    self.ran("effort status", &format!("Current effort level: {} (Thorough){ultra}", self.effort));
                }
                "/effort ultracode" if self.does == Does::NoUltra => {
                    self.ran("effort ultracode", "Ultracode isn't available on this model.")
                }
                "/effort ultracode" if self.answers => {
                    self.ultra = true;
                    self.ran("effort ultracode", "Ultracode on (this session only): dynamic workflows on every task. Effort stays high.");
                }
                "/restart" => match self.does.clone() {
                    Does::Refuses(why) => self.ran("restart", why),
                    Does::Nothing | Does::Late => {}
                    // (Herdr leaves a shell only where it keeps the terminal.)
                    Does::Dies => (self.shell, self.gone) = (self.keep, !self.keep),
                    Does::Vanishes => self.gone = true,
                    Does::Stays => self.ran("restart", "Session resumed"),
                    does => {
                        self.shell = does == Does::Blinks;
                        self.ran("restart", &format!("Successfully updated from {OLD} to version {NEW}"));
                    }
                },
                _ => {}
            }
        }

        /// The new version takes the old one's place, as it does a moment after `/restart`.
        fn comes_up(&mut self) {
            match self.does.clone() {
                Does::Refuses(_) | Does::Nothing | Does::Dies | Does::Vanishes => return,
                Does::Stays => return self.ultra = false,
                Does::Asks => (self.dialog, self.state) = (true, "blocked".into()),
                Does::AsksHow => (self.how, self.state) = (Some(0), "blocked".into()),
                Does::AsksFolder(f) => (self.folder, self.state) = (Some((f, 0)), "blocked".into()),
                Does::LosesEffort => self.effort = "low".into(),
                Does::LosesConversation => (self.conversation, self.left) = ("c9".into(), std::mem::take(&mut self.rows)),
                Does::OnModel(m) => self.argv[2] = m.into(),
                Does::Rewords => self.reworded = true,
                Does::Mute => self.answers = false,
                Does::Updates | Does::Blinks | Does::Late | Does::NoUltra => {}
            }
            (self.shell, self.version, self.ultra, self.over) = (false, NEW.into(), false, String::new());
        }
    }

    impl World for Fake {
        fn on(&self) -> bool {
            !lock(&self.0).off
        }
        fn newest(&self) -> Option<Version> {
            Version::parse(lock(&self.0).newest.as_deref().unwrap_or(NEW))
        }
        fn sessions(&self) -> Option<Vec<hc::Row>> {
            // As `hc ls` gives them: rows without labels, a command line or since when.
            let row = |(a, s): (&String, &Sim)| hc::row(json!({ "address": a, "agent": s.app, "cwd": "/w/shop", "state": "live", "status": s.state, "turn": s.turn, "where": "" }));
            Some(lock(&self.0).sims.iter().filter(|(_, s)| !s.gone).map(row).collect())
        }
        fn get(&self, address: &str) -> Lookup {
            let mut all = lock(&self.0);
            // (Between its two looks: it is held for the second.)
            let first = if holds(address) { all.on_get.take() } else { None };
            let Some(s) = all.sims.get_mut(address) else { return Lookup::Gone };
            if let Some(f) = first {
                f(s);
            }
            if s.unreachable {
                return Lookup::Unreachable("no answer".into());
            }
            Lookup::Found(s.t(address))
        }
        fn left_alone(&self, t: &Value) -> bool {
            t["labels"].get("tower.test").is_some()
        }
        fn screen(&self, address: &str) -> String {
            let all = lock(&self.0);
            let s = &all.sims[address];
            if let Some((folder, at)) = s.folder {
                folder_question(folder, at)
            } else if let Some(at) = s.how {
                how_to_resume(at)
            } else if s.dialog || s.shell {
                "Adding a new directory\n ❯ 1. Yes, add it\n   2. No, exit\n".into()
            } else {
                screen(&s.said, &s.over, &s.typed, &s.foot)
            }
        }
        fn file(&self, t: &Value) -> Option<File> {
            let all = lock(&self.0);
            let s = &all.sims[t["address"].as_str()?];
            let asks = s.dialog || s.how.is_some() || s.folder.is_some();
            (!s.shell && !(s.unfiled && asks)).then(|| File {
                conversation: s.conversation.clone(),
                name: Some("fix-login".into()),
                version: s.version.clone(),
                status: s.file_status.clone(),
            })
        }
        fn rows(&self, t: &Value, from: Option<u64>) -> Option<(String, u64)> {
            let all = lock(&self.0);
            let rows = &all.sims[t["address"].as_str()?].rows;
            Some((rows[from.unwrap_or(0) as usize..].join("\n"), rows.len() as u64))
        }
        fn planned(&self, t: &Value) -> Option<bool> {
            let now = self.now();
            let all = lock(&self.0);
            let s = &all.sims[t["address"].as_str()?];
            let mut p = restart::Planned::default();
            s.rows.iter().for_each(|r| p.row(r));
            (!s.unread).then(|| p.waits(&p.deleted, now))
        }
        fn known(&self, address: &str) -> Known {
            lock(&self.0).sims[address].known.clone()
        }
        fn shown(&self, address: &str) -> bool {
            lock(&self.0).sims[address].shown
        }
        fn work(&self, t: &Value) -> Option<bool> {
            lock(&self.0).sims[t["address"].as_str()?].work
        }
        fn send(&self, address: &str, text: &str, idle: bool) -> Sent {
            assert!(holds(address), "typed into a session that isn't held");
            let mut all = lock(&self.0);
            let s = all.sims.get_mut(address).unwrap();
            if !s.stuck.is_empty() && text.starts_with(s.stuck) {
                s.hung += 1;
                return Sent::Maybe("hc send took longer than 8s".into());
            }
            let before = if text == "/restart" { all.on_send.take() } else { None };
            let s = all.sims.get_mut(address).unwrap();
            if let Some(f) = before {
                f(s);
            }
            if idle && s.state != "idle" {
                return Sent::Not("hc send: status_mismatch".into());
            }
            s.types(text);
            let sent = if s.unsaid { Sent::Maybe("hc send took longer than 8s".into()) } else { Sent::Typed };
            if text == "/restart" {
                let stage = restart::load_from(&all.book).sessions.values().next().map(|e| e.stage);
                all.typed_at.push(stage);
                let up = all.now + 1500;
                all.then.push((up, Box::new(Sim::comes_up), address.to_string()));
            }
            sent
        }
        fn press(&self, address: &str, due: &dyn Fn(&str) -> Option<&'static str>) -> bool {
            {
                let mut all = lock(&self.0);
                let s = all.sims.get_mut(address).unwrap();
                if s.kept_back > 0 {
                    s.kept_back -= 1;
                    return false;
                }
                if let Some(f) = s.meanwhile.take() {
                    f(s);
                }
            }
            let Some(key) = due(&self.screen(address)) else { return false };
            let mut all = lock(&self.0);
            let s = all.sims.get_mut(address).unwrap();
            s.pressed += 1;
            match (key, s.how) {
                _ if s.deaf => {}
                ("down", _) if s.folder.is_some_and(|f| f.1 == 0) => s.folder = s.folder.map(|f| (f.0, 1)),
                ("enter", _) if s.folder.is_some_and(|f| f.1 == 1) => (s.folder, s.state) = (None, "idle".into()),
                ("down", Some(at)) => s.how = Some(at + 1),
                ("enter", Some(at)) => (s.how, s.took, s.state) = (None, Some(at), "idle".into()),
                _ => panic!("{key} pressed outside the dialog"),
            }
            true
        }
        fn keep(&self, address: &str, on: bool) {
            if let Some(s) = lock(&self.0).sims.get_mut(address) {
                s.keep = on;
            }
        }
        fn account(&self, _: &Value) -> Option<String> {
            Some("work".into())
        }
        fn resume(&self, k: &Kept) -> Result<String> {
            let mut all = lock(&self.0);
            let s = all.sims.get_mut(&k.address).unwrap();
            s.resumed.push(k.clone());
            s.in_shell = s.shell;
            if !s.mends {
                bail!("no shell came up in its terminal");
            }
            (s.shell, s.dialog, s.ultra, s.version, s.turn) = (false, false, false, NEW.into(), 0);
            (s.conversation, s.over, s.does) = (k.session_id.clone(), String::new(), Does::Updates);
            if !s.left.is_empty() {
                s.rows = std::mem::take(&mut s.left);
            }
            if !s.still {
                s.effort = restart::flag(&k.flags, "--effort").unwrap().into();
            }
            s.argv = std::iter::once("/bin/claude".to_string()).chain(k.flags.clone()).collect();
            s.state = "idle".into();
            // (Its terminal is gone: in a new one.)
            if !std::mem::take(&mut s.gone) {
                return Ok(k.address.clone());
            }
            let new = format!("{}n", k.address);
            let s = all.sims.remove(&k.address).unwrap();
            all.sims.insert(new.clone(), s);
            Ok(new)
        }
        fn up(&self, address: &str) -> Result<()> {
            assert!(holds(address), "not held where it starts");
            let all = lock(&self.0);
            assert!(restart::load_from(&all.book).sessions.values().any(|e| e.address == address), "the book has another terminal");
            Ok(())
        }
        fn follow(&self, old: &str, new: &str) {
            assert!(holds(old) && holds(new), "the queue could go in on the way");
            lock(&self.0).followed.push((old.into(), new.into()));
        }
        fn released(&self, address: &str) {
            assert!(!holds(address));
            if let Some(s) = lock(&self.0).sims.get_mut(address) {
                s.released += 1;
            }
        }
        fn card(&self, conversation: &str, card: Option<crate::failover::Card>) {
            lock(&self.0).cards.push((conversation.into(), card));
        }
        fn record(&self, _: &str, text: &str, status: &str) {
            lock(&self.0).records.push((status.into(), text.into()));
        }
        fn quiet_ms(&self) -> u64 {
            restart::QUIET_MS
        }
        fn sleep(&self, ms: u64) {
            let mut all = lock(&self.0);
            if ms == 1000 && all.nap > 0 {
                // (What was due comes that much later: the Mac slept.)
                let nap = std::mem::take(&mut all.nap);
                all.now += nap;
                all.then.iter_mut().for_each(|(at, ..)| *at += nap);
            }
            all.now += ms;
            let now = all.now;
            let (mut due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut all.then).into_iter().partition(|(at, ..)| *at <= now);
            due.sort_by_key(|(at, ..)| *at);
            all.then = rest;
            for (_, f, address) in due {
                if let Some(s) = all.sims.get_mut(&address) {
                    f(s);
                }
            }
        }
        fn now(&self) -> u64 {
            lock(&self.0).now
        }
    }

    /// One tower with one session at `a` (an address of the test's own: what is held is held for all).
    struct Bench {
        a: String,
        world: Arc<Fake>,
        tower: Restarts,
        path: PathBuf,
    }

    impl Bench {
        fn new(a: &str) -> Bench {
            let world = Arc::new(Fake::default());
            {
                let mut all = lock(&world.0);
                all.now = 100_000 * MIN;
                let now = all.now;
                all.sims.insert(a.into(), sim(now));
            }
            let path = std::env::temp_dir().join(format!("tower-restarts-{a}-{}-{}.json", std::process::id(), crate::history::now_ms()));
            Bench::at_path(a, world, path)
        }
        fn at_path(a: &str, world: Arc<Fake>, path: PathBuf) -> Bench {
            // What is held is one list for all tests, which run at the same
            // time: no two of them may have a session of the same name.
            static OWNERS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
            let me = std::thread::current().name().unwrap_or_default().to_string();
            let owner = lock(&OWNERS).entry(a.into()).or_insert_with(|| me.clone()).clone();
            assert_eq!(owner, me, "two tests have a session {a}");
            lock(&world.0).book = path.clone();
            Bench { a: a.into(), tower: Restarts::open(path.clone(), world.clone()), world, path }
        }
        fn with(self, f: impl FnOnce(&mut Sim)) -> Bench {
            self.set(f);
            self
        }
        /// Where its session is: at `a`, or in the new terminal it was resumed in.
        fn here(&self) -> String {
            let new = format!("{}n", self.a);
            if lock(&self.world.0).sims.contains_key(&new) { new } else { self.a.clone() }
        }
        fn set(&self, f: impl FnOnce(&mut Sim)) {
            let here = self.here();
            f(lock(&self.world.0).sims.get_mut(&here).unwrap());
        }
        /// Looks as the daemon does, for `minutes`.
        fn pass(&self, minutes: u64) {
            let until = self.world.now() + minutes * MIN;
            while self.world.now() < until {
                self.tower.look();
                self.world.sleep(EVERY.as_millis() as u64);
            }
        }
        fn at(&self, after_ms: u64, f: impl FnOnce(&mut Sim) + Send + 'static) {
            let mut all = lock(&self.world.0);
            let at = all.now + after_ms;
            all.then.push((at, Box::new(f), self.a.clone()));
        }
        fn sent(&self) -> Vec<String> {
            self.see(|s| s.sent.clone())
        }
        fn restarts(&self) -> usize {
            self.sent().iter().filter(|s| *s == "/restart").count()
        }
        fn see<T>(&self, f: impl FnOnce(&Sim) -> T) -> T {
            let here = self.here();
            f(&lock(&self.world.0).sims[&here])
        }
        fn stage(&self) -> Option<Stage> {
            restart::load_from(&self.path).sessions.get("c1").map(|e| e.stage)
        }
        /// The cards raised, as the user sees them.
        fn cards(&self) -> Vec<String> {
            lock(&self.world.0).cards.iter().filter_map(|(_, c)| Some(c.as_ref()?.detail.clone())).collect()
        }
        fn records(&self) -> Vec<(String, String)> {
            lock(&self.world.0).records.clone()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            hold_in_test(&self.a, false);
            hold_in_test(&format!("{}n", self.a), false);
        }
    }

    /// A session that was idle long enough, `f` done `after_ms` into its
    /// restart, and one look. (The effort answers after half a second, then
    /// `/restart` is typed; it is up 1.5 s later, looked at at 2.5 s, and its
    /// effort asked again until 3 s.)
    fn into(b: Bench, after_ms: u64, f: impl FnOnce(&mut Sim) + Send + 'static) -> Bench {
        b.pass(5);
        b.at(after_ms, f);
        b.tower.look();
        assert_eq!(b.restarts(), 1);
        b
    }

    #[test]
    fn an_idle_session_is_restarted_once_and_ultracode_is_on_again() {
        let b = Bench::new("rs1");
        b.pass(20);
        assert_eq!(b.sent(), ["/effort status", "/restart", "/effort status", "/effort ultracode"]);
        assert!(b.see(|s| s.ultra && s.version == NEW));
        assert_eq!(b.stage(), Some(Stage::Done));
        assert_eq!(b.records(), [("restarted".to_string(), "fix-login (Shop) was restarted on Claude Code 9.0.2 (it ran 9.0.1). Same conversation, name, model, effort and permission mode. Ultracode is on again.".to_string())]);
        assert!(b.cards().is_empty());
        assert!(!holds("rs1"));
        assert_eq!(b.see(|s| (s.released, s.keep, s.resumed.len())), (1, false, 0));
        assert_eq!(lock(&b.world.0).typed_at, [Some(Stage::Restarting)], "in the book before it is typed");
    }

    #[test]
    fn ultracode_is_not_turned_on_where_it_was_off() {
        let b = Bench::new("rs2").with(|s| s.ultra = false);
        b.pass(20);
        assert_eq!(b.sent(), ["/effort status", "/restart", "/effort status"]);
        assert!(!b.see(|s| s.ultra));
        assert!(!b.records()[0].1.contains("ltracode"), "{:?}", b.records());
    }

    /// Each reason alone keeps a session as it is; without it, it is restarted.
    #[test]
    fn each_guard_alone_keeps_a_session_from_a_restart() {
        type Set = fn(&mut Sim);
        let wakes: Set = |s| {
            s.rows.push(json!({ "type": "assistant", "timestamp": "1970-03-11T10:40:00.000Z", "message": { "content": [{ "type": "tool_use", "name": "ScheduleWakeup", "input": { "delaySeconds": 3600 } }] } }).to_string())
        };
        let guards: Vec<(&str, Wait, Set)> = vec![
            ("a tower's own terminal", Wait::NotOurs, |s| s.name = Some("tower-shop".into())),
            ("the planner's or a reviewer's", Wait::NotOurs, |s| s.labels = json!({ "tower.role": "reviewer" })),
            ("another tower's", Wait::NotOurs, |s| s.labels = json!({ "tower.test": "1" })),
            ("Codex", Wait::NotOurs, |s| s.app = "codex".into()),
            ("no conversation yet", Wait::NotOurs, |s| s.conversation.clear()),
            ("on the newest version", Wait::UpToDate, |s| s.version = NEW.into()),
            ("no line about an update", Wait::UpToDate, |s| s.over = "● high · /effort".into()),
            ("a turn", Wait::Works, |s| s.state = "working".into()),
            ("a dialog", Wait::Works, |s| s.state = "blocked".into()),
            ("a turn that left a shell running", Wait::Works, |s| (s.state, s.msg) = ("working".into(), "1 shell still running".into())),
            ("Claude Code says it is busy", Wait::Works, |s| s.file_status = "busy".into()),
            ("a panel over its input box", Wait::NoBox, |s| s.dialog = true),
            ("a key offered for something open", Wait::NoBox, |s| s.foot = "⏵⏵ auto mode on · esc to interrupt".into()),
            ("half-typed text", Wait::HalfTyped, |s| s.typed = "now the ot".into()),
            ("a draft put aside", Wait::PutAside, |s| s.over = format!("draft stashed · {LINE}")),
            ("a background shell in the footer", Wait::Background, |s| s.foot = "⏵⏵ auto mode on · 1 shell".into()),
            ("a shell, a job or an agent among its processes", Wait::Background, |s| s.work = Some(true)),
            ("its processes can't be read", Wait::Unknown, |s| s.work = None),
            ("a question waits for the user", Wait::Asks, |s| s.known.asks = true),
            ("the user's answer is on its way", Wait::Answer, |s| s.known.answer = true),
            ("a message is going in", Wait::GoingIn, |s| s.known.going_in = true),
            ("the tower typed there", Wait::Typed, |s| s.known.typed = true),
            ("it moves to another account", Wait::Moves, |s| s.known.moves = true),
            ("a wake-up it set itself", Wait::Loop, wakes),
            ("a scheduled prompt", Wait::Planned, |s| s.rows.extend(scheduled("aaaa1111", true, 0))),
            ("its scheduled prompts can't be read", Wait::Unknown, |s| s.unread = true),
        ];
        for (i, (what, why, set)) in guards.into_iter().enumerate() {
            let a = format!("rsg{i}");
            let b = Bench::new(&a).with(set);
            b.pass(20);
            assert!(b.sent().is_empty(), "{what}: {:?}", b.sent());
            assert_eq!(lock(&b.tower.waits).get(&a), Some(&why), "{what}");
            assert!(!holds(&a) && b.records().is_empty() && b.cards().is_empty(), "{what}");
        }
    }

    #[test]
    fn nothing_moves_while_it_is_off_or_on_another_machine() {
        let b = Bench::new("rs3");
        lock(&b.world.0).off = true;
        b.pass(20);
        assert!(b.sent().is_empty());
        let b = Bench::new("vps/t3");
        b.pass(20);
        assert!(b.sent().is_empty());
    }

    fn deletes(job: &str) -> [String; 2] {
        [called("CronDelete", "toolu_d", json!({ "id": job })), gave("toolu_d", false, json!({ "id": job }))]
    }

    #[test]
    fn a_transcript_is_read_whole_once_and_then_what_was_added() {
        let path = std::env::temp_dir().join(format!("tower-restart-plans-{}.jsonl", std::process::id()));
        let (rows, now) = (scheduled("aaaa1111", false, 2_000), 1_000);
        let mut kept = Default::default();
        let after = |text: &str, kept: &mut (u64, restart::Planned)| {
            std::fs::write(&path, text).unwrap();
            read_plans(&path, kept).unwrap();
            (kept.0 as usize, kept.1.waits(&kept.1.deleted, now))
        };
        // Far before its end, and a row that is still being written.
        let far = format!("{}\n{}\n", rows.join("\n"), "{}\n".repeat(400_000));
        assert_eq!(after(&far, &mut kept), (far.len(), true));
        let gone = deletes("aaaa1111").map(|r| format!("{r}\n")).concat();
        let half = far.len() + gone.len() - 9;
        assert!(after(&format!("{far}{gone}")[..half], &mut kept).1, "half a row says nothing");
        assert_eq!(after(&format!("{far}{gone}"), &mut kept), (far.len() + gone.len(), false));
        // Another one in its place.
        assert!(after(&format!("{}\n", rows.join("\n")), &mut kept).1);
        std::fs::remove_file(&path).unwrap();
        assert!(read_plans(&path, &mut kept).is_err());
    }

    #[test]
    fn what_was_scheduled_before_a_clear_or_by_an_agent_counts() {
        let dir = std::env::temp_dir().join(format!("tower-restart-planned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("agents/subagents")).unwrap();
        let write = |name: &str, rows: &[String]| {
            std::fs::write(dir.join(name), rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap()
        };
        let from = |id: &str| json!({ "type": "derived-from", "sessions": [{ "id": id, "via": "clear" }] }).to_string();
        let plan = scheduled("aaaa1111", true, 0);
        write("planned.jsonl", &plan);
        write("once.jsonl", &[from("planned")]);
        write("twice.jsonl", &[from("once")]);
        write("agents.jsonl", &[]);
        write("agents/subagents/agent-1.jsonl", &plan);
        write("none.jsonl", &[]);
        write("clear.jsonl", &[from("none")]);
        write("lost.jsonl", &[from("deleted")]);
        write("round.jsonl", &[from("round")]);
        // Deleted, or listed, after the `/clear`: that says it for the conversation before it too.
        let list = [called("CronList", "toolu_l", json!({})), gave("toolu_l", false, json!({ "jobs": [] }))];
        write("deleted-after.jsonl", &[&[from("planned")], &deletes("aaaa1111")[..]].concat());
        write("another-deleted.jsonl", &[&[from("planned")], &deletes("bbbb2222")[..]].concat());
        write("listed-after.jsonl", &[&[from("planned")], &list[..]].concat());
        write("only-listed.jsonl", &list);
        let of = |name: &str, switched| planned_in(dir.join(format!("{name}.jsonl")), switched, &mut HashMap::new(), 1_000);
        for name in ["planned", "once", "twice", "agents"] {
            assert_eq!((of(name, true), of(name, false)), (Some(true), Some(true)), "{name}");
        }
        assert_eq!((of("clear", true), of("round", true), of("none", false)), (Some(false), Some(false), Some(false)));
        assert_eq!((of("deleted-after", true), of("another-deleted", true)), (Some(false), Some(true)));
        assert_eq!((of("listed-after", true), of("only-listed", true)), (Some(false), Some(false)));
        assert_eq!((of("none", true), of("lost", true), of("not there", false)), (None, None, None), "it can't be told");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn it_has_to_be_quiet_for_some_minutes() {
        // Its state is old; the screen is watched from the first look on.
        let b = Bench::new("rs4");
        b.pass(4);
        assert!(b.sent().is_empty());
        // Something is said there.
        b.set(|s| s.said.push_str("\n⏺ And the logout."));
        b.pass(4);
        assert!(b.sent().is_empty());
        b.pass(3);
        assert_eq!(b.restarts(), 1);
        // Its state is young, or a hook has just told of something.
        let b = Bench::new("rs5");
        let now = b.world.now();
        b.set(|s| s.status_ms = now + 3 * MIN);
        b.pass(7);
        assert!(b.sent().is_empty());
        let b = Bench::new("rsh");
        b.set(|s| s.known.hook_ms = now + 3 * MIN);
        b.pass(7);
        assert!(b.sent().is_empty());
        b.pass(3);
        assert_eq!(b.restarts(), 1);
    }

    #[test]
    fn what_comes_between_the_first_look_and_the_hold_stops_it() {
        let b = Bench::new("rs6");
        b.pass(4);
        lock(&b.world.0).on_get = Some(Box::new(|s| s.known.going_in = true));
        b.pass(5);
        assert!(b.sent().is_empty());
        assert_eq!(b.see(|s| s.released), 1, "held, and let go again");
        assert!(!holds("rs6"));
    }

    #[test]
    fn text_typed_while_it_looks_at_the_effort_stops_it() {
        // (Its first command answers half a second later.)
        for (i, f) in [(|s: &mut Sim| s.typed = "wait".into()) as fn(&mut Sim), |s| s.state = "working".into(), |s| s.dialog = true]
            .into_iter()
            .enumerate()
        {
            let b = Bench::new(&format!("rst{i}"));
            b.pass(5);
            b.at(400, f);
            b.tower.look();
            assert_eq!(b.sent(), ["/effort status"]);
            assert_eq!((b.stage(), b.see(|s| (s.keep, s.released))), (Some(Stage::Later), (false, 1)));
        }
    }

    #[test]
    fn one_that_says_no_is_asked_again_later_and_the_history_has_it_once() {
        let b = Bench::new("rs7").with(|s| s.does = Does::Refuses(BUSY));
        b.pass(20);
        assert_eq!((b.restarts(), b.stage(), b.see(|s| (s.keep, s.released))), (1, Some(Stage::Later), (false, 1)));
        assert_eq!(
            b.records(),
            [(
                "refused".to_string(),
                format!("fix-login (Shop) still runs Claude Code 9.0.1: /restart says \"{BUSY}\" The tower tries again later.")
            )]
        );
        b.pass(40);
        assert_eq!((b.restarts(), b.records().len()), (2, 1));
        // Free now: it goes through, and nothing of it was lost.
        b.set(|s| s.does = Does::Updates);
        b.pass(150);
        assert_eq!((b.restarts(), b.stage(), b.cards().len()), (3, Some(Stage::Done), 0));
        assert!(b.see(|s| s.ultra));
        // Restarted by the user after it said no, it isn't the tower's to go on with.
        let b = Bench::new("rs51").with(|s| s.does = Does::Refuses(BUSY));
        b.pass(6);
        b.set(|s| (s.version, s.ultra, s.over) = (NEW.into(), false, String::new()));
        b.pass(20);
        assert_eq!(b.sent(), ["/effort status", "/restart"]);
        // One that never can isn't asked again.
        let b = Bench::new("rs8").with(|s| s.does = Does::Refuses("Can't restart. This session isn't being saved."));
        b.pass(3 * 24 * 60);
        assert_eq!((b.restarts(), b.stage(), b.records().len()), (1, Some(Stage::Refused), 1));
    }

    #[test]
    fn one_that_could_not_be_typed_into_is_tried_again_within_minutes() {
        for (a, stuck) in [("rs60", "/effort"), ("rs61", "/restart")] {
            let b = Bench::new(a).with(|s| s.stuck = stuck);
            b.pass(7);
            assert_eq!((b.restarts(), b.see(|s| (s.hung, s.ultra)), b.stage()), (0, (1, true), Some(Stage::Later)), "{stuck}");
            b.set(|s| s.stuck = "");
            b.pass(5);
            assert_eq!((b.restarts(), b.stage()), (1, Some(Stage::Done)), "{stuck}");
            assert!(b.see(|s| s.ultra && s.version == NEW && !s.keep) && b.cards().is_empty(), "{stuck}");
        }
    }

    #[test]
    fn the_user_hears_once_that_one_stays_on_the_old_version() {
        let last = |b: &Bench| lock(&b.world.0).cards.last().map(|(_, c)| c.is_some());
        for (a, stuck) in [("rs62", "/effort"), ("rs63", "/restart")] {
            let b = Bench::new(a).with(|s| s.stuck = stuck);
            b.pass(12);
            assert_eq!((b.see(|s| s.hung), b.cards().len()), (2, 0), "{stuck}: twice is no word to the user yet");
            b.pass(3 * 24 * 60);
            assert!(b.see(|s| s.hung > 5), "{stuck}: it goes on trying");
            assert_eq!((b.cards().len(), last(&b)), (1, Some(true)), "{stuck}");
            let card = lock(&b.world.0).cards[0].1.clone().unwrap();
            assert_eq!(card.title, "fix-login (Shop) stays on Claude Code 9.0.1 for now");
            assert!(card.detail.contains("type `/restart` in its terminal"), "{}", card.detail);
            // It goes in at last: the card goes, and nothing else is said.
            b.set(|s| s.stuck = "");
            b.pass(25 * 60);
            assert_eq!((b.restarts(), b.stage(), last(&b), b.cards().len()), (1, Some(Stage::Done), Some(false), 1), "{stuck}");
        }
        // The user did it by hand, or closed it.
        let by_hand: fn(&mut Sim) = |s| (s.version, s.ultra, s.over) = (NEW.into(), false, String::new());
        for (a, then) in [("rs64", by_hand), ("rs65", |s: &mut Sim| s.gone = true)] {
            let b = Bench::new(a).with(|s| s.stuck = "/");
            b.pass(30);
            assert_eq!(last(&b), Some(true), "{a}");
            b.set(then);
            b.pass(2);
            assert_eq!((last(&b), b.cards().len()), (Some(false), 1), "{a}");
        }
    }

    /// Its card as the user has it: put away with "Noted", it doesn't come
    /// back while the tower goes on missing, not from a new daemon either.
    #[test]
    fn a_noted_card_does_not_come_back() {
        use crate::daemon::state::{Shared, State};
        let dir = std::env::temp_dir().join(format!("tower-restart-noted-{}-{}", std::process::id(), crate::history::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = crate::daemon::decisions::Decisions::at(Shared::new(State::new("ptt", "test", "test")), dir.join("decisions.json"));
        let open = || d.list(None, false)["count"].clone();
        let b = Bench::new("rs68").with(|s| s.stuck = "/");
        let shows = || std::mem::take(&mut lock(&b.world.0).cards).into_iter().filter_map(|(c, card)| d.offer_restart(&c, card)).map(|(id, _)| id).collect::<Vec<_>>();
        b.pass(30);
        let ids = shows();
        assert_eq!((ids.len(), open()), (1, json!(1)));
        assert!(d.answered(&ids[0], "Noted").is_some());
        assert_eq!(open(), 0);
        let hung = b.see(|s| s.hung);
        b.pass(24 * 60);
        let next = Restarts::open(b.path.clone(), b.world.clone());
        for _ in 0..(48 * 60) {
            next.look();
            b.world.sleep(MIN);
        }
        assert!(b.see(|s| s.hung) > hung + 3, "it went on trying");
        shows();
        assert_eq!(open(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_switch_off_takes_the_card_away_and_on_again_counts_anew() {
        let b = Bench::new("rs69").with(|s| s.stuck = "/");
        b.pass(30);
        lock(&b.world.0).off = true;
        b.pass(60);
        let hung = b.see(|s| s.hung);
        assert!(matches!(lock(&b.world.0).cards[..], [(_, Some(_)), (_, None)]), "raised, then withdrawn");
        lock(&b.world.0).off = false;
        b.pass(6);
        assert_eq!((b.see(|s| s.hung), b.cards().len()), (hung + 2, 1), "twice is no word to the user yet");
        b.pass(6);
        assert_eq!((b.see(|s| s.hung), b.cards().len()), (hung + 3, 2));
    }

    const BUSY_NOW: &str = "Can't restart while work is running in the background. Wait for it to finish or stop it in /tasks, then try again.";

    #[test]
    fn a_no_takes_the_card_away_that_it_could_not_be_begun() {
        let never = "Can't restart. This session isn't being saved.";
        for (a, why, stage) in [("rs70", never, Stage::Refused), ("rs71", BUSY_NOW, Stage::Later)] {
            let b = Bench::new(a).with(|s| s.stuck = "/");
            b.pass(30);
            assert!(matches!(lock(&b.world.0).cards[..], [(_, Some(_))]), "{a}");
            b.set(|s| (s.stuck, s.does) = ("", Does::Refuses(why)));
            b.pass(60);
            assert_eq!((b.restarts() > 0, b.stage(), b.records().len()), (true, Some(stage), 1), "{a}");
            assert!(matches!(lock(&b.world.0).cards[..], [(_, Some(_)), (_, None)]), "{a}: the history says it now, not the card");
        }
        // Nothing said that /restart went in, but its no did: counted anew.
        let b = Bench::new("rs72").with(|s| s.stuck = "/");
        b.pass(12);
        b.set(|s| (s.stuck, s.unsaid, s.does) = ("", true, Does::Refuses(BUSY_NOW)));
        b.pass(12);
        assert_eq!((b.see(|s| s.hung), b.restarts()), (2, 1));
        b.set(|s| s.stuck = "/effort");
        b.pass(24);
        assert_eq!((b.see(|s| s.hung), b.cards().len()), (4, 0));
    }

    #[test]
    fn only_misses_in_a_row_count_and_a_worse_card_stays() {
        // Twice nothing went in, then /restart did and was refused for now: counted anew.
        let b = Bench::new("rs66").with(|s| (s.stuck, s.does) = ("/effort", Does::Refuses(BUSY_NOW)));
        b.pass(12);
        b.set(|s| s.stuck = "");
        b.pass(12);
        assert_eq!((b.see(|s| s.hung), b.restarts()), (2, 1));
        b.set(|s| s.stuck = "/effort");
        b.pass(24);
        assert_eq!((b.see(|s| s.hung), b.cards().len()), (4, 0));
        // The same where /restart went in and did nothing.
        let b = Bench::new("rs73").with(|s| (s.stuck, s.does) = ("/effort", Does::Nothing));
        b.pass(12);
        b.set(|s| s.stuck = "");
        b.pass(12);
        assert_eq!((b.see(|s| s.hung), b.restarts()), (2, 1));
        b.set(|s| s.stuck = "/effort");
        b.pass(25);
        assert_eq!((b.see(|s| s.hung), b.cards().len()), (4, 0));
        // Told that it stays, it is restarted after all and isn't as it was: that card is the one left.
        let b = Bench::new("rs67").with(|s| s.stuck = "/");
        b.pass(30);
        b.set(|s| (s.stuck, s.does, s.still) = ("", Does::LosesEffort, true));
        b.pass(60);
        assert_eq!((b.stage(), b.cards().len()), (Some(Stage::Failed), 2));
        let last = lock(&b.world.0).cards.last().unwrap().1.clone().expect("it was withdrawn");
        assert_eq!(last.title, "fix-login (Shop) isn't as it was after its Claude Code update");
    }

    #[test]
    fn one_that_does_not_answer_is_left_as_it_is() {
        let b = Bench::new("rs9").with(|s| s.answers = false);
        b.pass(7);
        assert_eq!((b.sent(), b.stage()), (vec!["/effort status".to_string()], Some(Stage::Later)));
        b.pass(48 * 60);
        assert_eq!((b.restarts(), b.cards().len()), (0, 1), "what isn't known isn't guessed, and the user hears it once");
        let b = Bench::new("rs10").with(|s| s.does = Does::Nothing);
        b.pass(20);
        assert_eq!((b.restarts(), b.stage(), b.records().len(), b.cards().len()), (1, Some(Stage::Later), 0, 0));
        assert_eq!(b.see(|s| (s.keep, s.released)), (false, 1));
    }

    #[test]
    fn one_that_lost_something_is_resumed_once_with_what_it_had() {
        for (i, does) in [Does::LosesEffort, Does::LosesConversation, Does::Dies].into_iter().enumerate() {
            let b = Bench::new(&format!("rsm{i}")).with(|s| s.does = does);
            b.pass(20);
            let resumed = b.see(|s| s.resumed.clone());
            assert_eq!(resumed.len(), 1);
            let k = &resumed[0];
            assert_eq!(
                (k.session_id.as_str(), k.name.as_str(), k.account.as_deref(), k.cwd.as_str(), k.space.as_str()),
                ("c1", "fix-login", Some("work"), "/w/shop", "Shop")
            );
            let flag = |name: &str| restart::flag(&k.flags, name);
            assert_eq!([flag("--model"), flag("--effort"), flag("--permission-mode")], [Some("sonnet"), Some("high"), Some("auto")]);
            assert_eq!(k.flags.len(), 6);
            assert!(b.see(|s| s.ultra && s.effort == "high" && s.conversation == "c1" && !s.keep));
            assert_eq!((b.stage(), b.cards().len(), b.restarts(), b.see(|s| s.released)), (Some(Stage::Done), 0, 1, 1));
            assert!(b.records()[0].1.contains("the tower resumed its conversation"), "{:?}", b.records());
            if i == 2 {
                assert!(b.see(|s| s.in_shell), "Herdr kept its terminal for it");
            }
        }
    }

    #[test]
    fn a_program_that_seems_gone_for_a_moment_is_waited_for() {
        let b = Bench::new("rs22").with(|s| s.does = Does::Blinks);
        b.pass(20);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.see(|s| s.ultra)), (Some(Stage::Done), 0, true));
    }

    #[test]
    fn one_resumed_and_still_not_as_it_was_is_not_resumed_again() {
        let b = Bench::new("rs23").with(|s| (s.does, s.still) = (Does::LosesEffort, true));
        b.pass(60);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len()), (Some(Stage::Failed), 1, 1));
        assert!(b.cards()[0].contains("its effort is low, not high. It resumed the conversation once"), "{}", b.cards()[0]);
    }

    #[test]
    fn what_cannot_be_put_right_is_one_card_and_is_not_tried_again() {
        let b = Bench::new("rs11").with(|s| (s.does, s.mends) = (Does::LosesEffort, false));
        b.pass(2 * 24 * 60);
        assert_eq!((b.restarts(), b.see(|s| s.resumed.len()), b.stage()), (1, 1, Some(Stage::Failed)));
        let cards = b.cards();
        assert_eq!(cards.len(), 1);
        assert!(
            cards[0].contains("its effort is low, not high, and resuming it didn't work (no shell came up in its terminal)"),
            "{}",
            cards[0]
        );
        assert_eq!(b.records().iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["failed"]);
        assert!(!holds("rs11"));
        // Its terminal ends: the card goes.
        b.set(|s| s.gone = true);
        b.tower.look();
        assert!(lock(&b.world.0).cards.last().unwrap().1.is_none());
        let n = lock(&b.world.0).cards.len();
        b.tower.look();
        assert_eq!(lock(&b.world.0).cards.len(), n);
    }

    /// The card as the user has it: raised once, put away without a word to
    /// the session, never made a rule, and gone with the session.
    #[test]
    fn the_card_is_the_towers_own() {
        use crate::daemon::state::{Shared, State};
        let dir = std::env::temp_dir().join(format!("tower-restart-card-{}-{}", std::process::id(), crate::history::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = crate::daemon::decisions::Decisions::at(Shared::new(State::new("ptt", "test", "test")), dir.join("decisions.json"));
        let e = Entry { called: "fix-login (Shop)".into(), from: OLD.into(), to: NEW.into(), ..Default::default() };
        let (id, _) = d.offer_restart("c1", Some(restart::card("c1", &e, "its effort is low, not high"))).unwrap();
        d.offer_restart("c1", Some(restart::card("c1", &e, "its effort is low, not high")));
        assert_eq!(d.list(None, false)["count"], 1);
        let c = d.get(&id).unwrap();
        assert!(!c.raised_by_a_brain() && !crate::gist::prose(&c));
        assert!(matches!(crate::decisions::act(&c, &json!({ "choice": 0 }), true).unwrap(), crate::decisions::Act::Noted { .. }));
        assert_eq!(crate::decisions::rule_for(c.kind, &c.why, &c.title, None, "Noted"), None);
        d.offer_restart("c1", None);
        assert_eq!(d.list(None, false)["count"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_next_update_is_a_new_one() {
        let b = Bench::new("rs12");
        b.pass(20);
        assert_eq!(b.restarts(), 1);
        b.set(|s| s.over = LINE.into());
        b.pass(60);
        assert_eq!(b.restarts(), 1, "it runs the newest");
        lock(&b.world.0).newest = Some("9.0.3".into());
        b.pass(20);
        assert_eq!(b.restarts(), 2);
    }

    #[test]
    fn a_question_it_comes_up_with_is_the_users_and_ultracode_follows() {
        let b = Bench::new("rs13").with(|s| s.does = Does::Asks);
        b.pass(20);
        assert_eq!((b.restarts(), b.stage(), b.cards().len(), b.see(|s| s.resumed.len())), (1, Some(Stage::Restarting), 0, 0));
        assert!(holds("rs13"), "nothing goes in before ultracode is on");
        // (They choose another mode as they answer it: theirs.)
        b.set(|s| (s.dialog, s.state, s.foot) = (false, "idle".into(), "⏸ plan mode on".into()));
        b.pass(2);
        assert!(b.see(|s| s.ultra && s.resumed.is_empty()));
        assert_eq!((b.stage(), holds("rs13"), b.cards().len()), (Some(Stage::Done), false, 0));
    }

    #[test]
    fn someone_typing_after_the_restart_is_waited_for_and_then_the_user_is_told() {
        let b = Bench::new("rs14");
        b.pass(5);
        // (The effort is asked, the restart typed; then they begin to type.)
        b.at(600, |s| s.typed = "and now".into());
        b.set(|s| s.typed.clear());
        b.tower.look();
        assert_eq!(b.restarts(), 1);
        b.pass(10);
        assert!(holds("rs14"));
        assert!(!b.see(|s| s.ultra));
        // They cleared it and changed the effort: that is theirs, ultracode is still owed.
        b.set(|s| (s.typed, s.effort) = (String::new(), "low".into()));
        b.pass(2);
        assert!(b.see(|s| s.ultra && s.resumed.is_empty()));
        assert_eq!((b.stage(), b.cards().len()), (Some(Stage::Done), 0));
        assert!(
            b.records()[0].1.contains("Since then it was changed there: its effort is low, not high. Ultracode is on again."),
            "{:?}",
            b.records()
        );
        // Left there for half an hour.
        let b = Bench::new("rs15");
        b.pass(5);
        b.at(600, |s| s.typed = "and now".into());
        b.tower.look();
        b.pass(40);
        assert_eq!((b.stage(), holds("rs15")), (Some(Stage::Failed), false));
        assert!(
            b.cards()[0]
                .contains("ultracode was on and may be off now (the tower couldn't look at it since: something is open or typed there)"),
            "{:?}",
            b.cards()
        );
        // Without ultracode nothing is owed: no card.
        let b = Bench::new("rs16").with(|s| s.ultra = false);
        b.pass(5);
        b.at(600, |s| s.typed = "and now".into());
        b.tower.look();
        b.pass(40);
        assert_eq!((b.stage(), b.cards().len(), b.records().len()), (Some(Stage::Done), 0, 1));
    }

    #[test]
    fn a_daemon_that_ended_in_between_is_gone_on_from() {
        // It ended right after `/restart` was typed; the switch is off by now.
        let b = Bench::new("rs17").with(|s| s.does = Does::Asks);
        b.pass(6);
        assert_eq!(b.stage(), Some(Stage::Restarting));
        hold_in_test("rs17", false);
        b.set(|s| (s.dialog, s.state) = (false, "idle".into()));
        lock(&b.world.0).off = true;
        let next = Restarts::open(b.path.clone(), b.world.clone());
        next.look();
        assert!(b.see(|s| s.ultra));
        assert_eq!((b.restarts(), b.stage(), holds("rs17")), (1, Some(Stage::Done), false));
        // It ended before it was typed: nothing happened, and it is tried again later.
        let b = Bench::new("rs18").with(|s| s.does = Does::Nothing);
        b.pass(6);
        let mut book = restart::load_from(&b.path);
        let e = book.sessions.get_mut("c1").unwrap();
        (e.stage, e.at_ms) = (Stage::Restarting, b.world.now());
        crate::save::whole(&b.path, serde_json::to_string(&book).unwrap()).unwrap();
        let next = Restarts::open(b.path.clone(), b.world.clone());
        next.look();
        assert_eq!((b.restarts(), b.stage()), (1, Some(Stage::Later)));
    }

    #[test]
    fn one_session_at_a_time() {
        let b = Bench::new("rs19");
        let now = b.world.now();
        lock(&b.world.0).sims.insert("rs20".into(), Sim { conversation: "c2".into(), ..sim(now) });
        b.pass(5);
        b.tower.look();
        let done = |a: &str| lock(&b.world.0).sims[a].version == NEW;
        assert_eq!((done("rs19"), done("rs20")), (true, false));
        b.tower.look();
        assert!(done("rs20"));
    }

    #[test]
    fn a_restart_that_brings_no_update_is_said_so_and_not_repeated() {
        let b = Bench::new("rs21").with(|s| s.does = Does::Stays);
        b.pass(60);
        assert_eq!((b.restarts(), b.stage()), (1, Some(Stage::Done)));
        assert!(b.see(|s| s.ultra));
        assert!(b.records()[0].1.ends_with("the update didn't take."), "{:?}", b.records());
    }

    #[test]
    fn what_the_user_changes_right_after_the_restart_is_theirs() {
        let low = |s: &mut Sim| {
            s.ran("effort low", "Set effort level to low");
            s.effort = "low".into();
        };
        let b = into(Bench::new("rs24"), 2200, low);
        assert_eq!((b.stage(), b.see(|s| (s.resumed.len(), s.ultra)), b.cards().len()), (Some(Stage::Done), (0, true), 0));
        // They sent a prompt, and its turn is over.
        let b = into(Bench::new("rs25"), 2200, |s| (s.turn, s.effort) = (5, "low".into()));
        assert_eq!((b.stage(), b.see(|s| s.resumed.len())), (Some(Stage::Done), 0));
        // Another mode, chosen while the tower asked for the effort: the restart keeps that one.
        let b = into(Bench::new("rs26"), 400, |s| s.foot = "⏸ plan mode on".into());
        assert_eq!(b.see(|s| s.resumed.len()), 0);
        assert!(b.records()[0].1.contains("Same conversation, name, model, effort and permission mode."), "{:?}", b.records());
    }

    #[test]
    fn another_conversation_the_user_opened_there_is_left_alone() {
        let clear = |s: &mut Sim| {
            (s.conversation, s.rows) = ("c9".into(), vec![]);
            s.ran("clear", "");
        };
        let b = into(Bench::new("rs27"), 2200, clear);
        // Typed there first, and in another one when it is free again.
        let c = into(Bench::new("rs28"), 600, |s| s.typed = "and now".into());
        c.set(|s| (s.typed, s.conversation, s.rows) = (String::new(), "c9".into(), vec![]));
        c.pass(2);
        for b in [b, c] {
            assert_eq!(b.sent(), ["/effort status", "/restart"], "nothing is typed into it");
            assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len()), (Some(Stage::Done), 0, 0));
            assert!(b.records()[0].1.ends_with("The user went on there in another conversation."), "{:?}", b.records());
        }
    }

    /// The program is ended only where nothing is going on, looked at right before.
    #[test]
    fn what_begins_while_it_is_compared_keeps_its_program_alive() {
        let begins: [(&str, fn(&mut Sim)); 8] = [
            ("half-typed text", |s| s.typed = "and now".into()),
            ("a turn", |s| s.state = "working".into()),
            ("a turn that is over", |s| s.turn = 5),
            ("a dialog", |s| s.dialog = true),
            ("a draft put aside", |s| s.over = "draft stashed".into()),
            ("a shell of its own", |s| s.foot = "⏵⏵ auto mode on · 1 shell".into()),
            ("a panel", |s| s.foot = "⏵⏵ auto mode on · esc to close".into()),
            ("another mode", |s| s.foot = "⏸ plan mode on".into()),
        ];
        for (i, (what, f)) in begins.into_iter().enumerate() {
            let b = into(Bench::new(&format!("rsb{i}")).with(|s| s.does = Does::LosesEffort), 2700, f);
            b.pass(10);
            assert_eq!((b.see(|s| s.resumed.len()), b.cards().len()), (0, 0), "{what}");
        }
        // In another conversation by then.
        let b = into(Bench::new("rsb8").with(|s| s.does = Does::LosesEffort), 2700, |s| s.conversation = "c9".into());
        b.pass(10);
        assert_eq!(b.see(|s| s.resumed.len()), 0);
    }

    #[test]
    fn the_card_of_one_whose_program_was_lost_stays() {
        for (i, does) in [Does::Vanishes, Does::Dies].into_iter().enumerate() {
            let b = Bench::new(&format!("rsl{i}")).with(|s| (s.does, s.mends) = (does, false));
            b.pass(20);
            assert_eq!((b.stage(), b.cards().len()), (Some(Stage::Failed), 1));
            b.set(|s| s.gone = true);
            b.pass(60);
            assert!(lock(&b.world.0).cards.last().unwrap().1.is_some(), "nothing else tells of it");
        }
    }

    #[test]
    fn a_card_of_the_update_before_still_goes_with_its_session() {
        let b = Bench::new("rs29").with(|s| (s.does, s.mends) = (Does::LosesEffort, false));
        b.pass(20);
        assert_eq!(b.cards().len(), 1);
        lock(&b.world.0).newest = Some("9.0.3".into());
        b.set(|s| (s.does, s.over) = (Does::Updates, LINE.into()));
        b.pass(20);
        assert_eq!((b.restarts(), b.stage()), (2, Some(Stage::Done)));
        b.set(|s| s.gone = true);
        b.tower.look();
        assert!(lock(&b.world.0).cards.last().unwrap().1.is_none());
    }

    #[test]
    fn a_turn_that_begins_as_it_is_typed_is_not_restarted_into() {
        let b = Bench::new("rs30");
        lock(&b.world.0).on_send = Some(Box::new(|s| s.state = "working".into()));
        b.pass(7);
        assert_eq!(
            (b.sent(), b.stage(), b.see(|s| (s.keep, s.released))),
            (vec!["/effort status".to_string()], Some(Stage::Later), (false, 1))
        );
        // They restart it themselves: that isn't the tower's to go on with.
        b.set(|s| (s.version, s.ultra, s.over, s.state) = (NEW.into(), false, String::new(), "idle".into()));
        b.pass(60);
        assert_eq!(b.sent(), ["/effort status"]);
    }

    /// After a turn that was done, hc types whatever begins there: `/restart` waits for that turn's end.
    #[test]
    fn a_restart_that_waits_for_a_turn_is_waited_for() {
        for (i, minutes) in [3, 45].into_iter().enumerate() {
            let b = Bench::new(&format!("rsw{i}")).with(|s| (s.state, s.does) = ("done".into(), Does::Nothing));
            lock(&b.world.0).on_send = Some(Box::new(|s| s.state = "working".into()));
            b.pass(5);
            b.at(minutes * MIN, |s| {
                (s.does, s.state) = (Does::Updates, "idle".into());
                s.comes_up();
            });
            b.pass(2);
            assert_eq!((b.stage(), holds(&b.a)), (Some(Stage::Restarting), true));
            // (Held for half an hour at the most.)
            b.pass(minutes.saturating_sub(5));
            assert_eq!(holds(&b.a), minutes < 30);
            b.pass(10);
            assert_eq!(
                (b.restarts(), b.stage(), b.see(|s| (s.ultra, s.keep)), holds(&b.a)),
                (1, Some(Stage::Done), (true, false), false),
                "{minutes}"
            );
        }
    }

    #[test]
    fn a_restart_hc_did_not_confirm_is_gone_on_with() {
        let b = Bench::new("rs31").with(|s| s.unsaid = true);
        b.pass(5);
        b.tower.look();
        assert_eq!((b.restarts(), b.stage(), b.see(|s| s.ultra)), (1, Some(Stage::Done), true));
        let out = |code, stdout: &str| sent(Ok(hc::Output { code, stdout: stdout.into(), stderr: String::new() }));
        assert_eq!(out(0, ""), Sent::Typed);
        for kind in ["blocked", "status_mismatch", "not_found", "finished", "cancelled"] {
            let said = json!({ "error": { "kind": kind, "message": "no" } }).to_string();
            assert!(matches!(out(3, &said), Sent::Not(_)), "{kind}");
        }
        assert!(matches!(out(3, &json!({ "error": { "kind": "unavailable" } }).to_string()), Sent::Maybe(_)));
        assert!(matches!(out(-1, ""), Sent::Maybe(_)));
        assert!(matches!(sent(Err(anyhow::anyhow!("hc send took longer than 8s"))), Sent::Maybe(_)));
    }

    #[test]
    fn a_mac_that_slept_gives_it_its_time() {
        let b = Bench::new("rs32").with(|s| s.does = Does::Late);
        lock(&b.world.0).nap = 2 * 60 * MIN;
        b.pass(5);
        b.tower.look();
        assert_eq!((b.stage(), b.see(|s| s.ultra)), (Some(Stage::Done), true));
    }

    #[test]
    fn one_the_user_ends_at_its_question_stays_ended() {
        let gone: fn(&mut Sim) = |s| s.gone = true;
        let shell: fn(&mut Sim) = |s| s.shell = true;
        for (i, end) in [gone, shell, gone, shell].into_iter().enumerate() {
            let b = Bench::new(&format!("rse{i}")).with(|s| (s.does, s.unfiled) = (Does::Asks, i > 1));
            b.pass(8);
            assert_eq!(b.stage(), Some(Stage::Restarting));
            b.set(end);
            b.pass(3);
            assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len(), holds(&b.a)), (Some(Stage::Done), 0, 0, false));
        }
    }

    #[test]
    fn one_the_user_ends_in_its_first_minute_stays_ended_and_the_history_says_so() {
        for (i, (secs, shell)) in [(3, false), (5, false), (20, true), (50, false), (50, true)].into_iter().enumerate() {
            let end = move |s: &mut Sim| if shell { s.shell = true } else { s.gone = true };
            // (After 3 s its question was seen once: that is enough.)
            let b = into(Bench::new(&format!("rsf{i}")).with(|s| s.does = Does::Asks), secs * 1000, end);
            b.pass(3);
            assert_eq!(
                (b.stage(), b.see(|s| s.resumed.len()), b.cards().len()),
                (Some(Stage::Done), 0, 0),
                "after {secs} s, a shell left: {shell}"
            );
            let said = b.records();
            assert_eq!((said.len(), said[0].0.as_str()), (1, "ended"), "{said:?}");
        }
        // Something else is in place of its box, and Herdr calls it idle: only once
        // it stood there for some looks. Before that it was lost as it came up.
        for (i, (ms, resumed)) in [(12_000, 0), (3_000, 1)].into_iter().enumerate() {
            let b = Bench::new(&format!("rsf-i{i}")).with(|s| s.does = Does::Asks);
            b.pass(5);
            b.at(2_100, |s| s.state = "idle".into());
            b.at(ms, |s| s.shell = true);
            b.pass(3);
            assert_eq!((b.restarts(), b.see(|s| s.resumed.len())), (1, resumed), "after {ms} ms");
        }
    }

    #[test]
    fn one_that_ended_later_stays_ended_where_someone_may_have_been_there() {
        // A turn began as /restart was typed; the session was ended while that waited.
        for mins in [2u64, 10, 25] {
            let b = Bench::new(&format!("rsg-t{mins}")).with(|s| s.does = Does::Nothing);
            b.pass(5);
            b.at(600, |s| (s.state, s.turn) = ("working".into(), 5));
            b.pass(mins);
            assert_eq!((b.restarts(), b.stage()), (1, Some(Stage::Restarting)));
            b.set(|s| (s.gone, s.state) = (true, "idle".into()));
            b.pass(3);
            assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.records().len()), (Some(Stage::Done), 0, 1), "{mins} min");
        }
        // It ended while no daemon ran.
        for (i, shell) in [false, true].into_iter().enumerate() {
            let b = into(Bench::new(&format!("rsg-d{i}")).with(|s| s.does = Does::Asks), 1, |_| {});
            b.set(move |s| if shell { s.shell = true } else { s.gone = true });
            lock(&b.world.0).now += 5 * MIN;
            let next = Bench::at_path(&b.a, b.world.clone(), b.path.clone());
            next.pass(3);
            assert_eq!((next.stage(), next.see(|s| s.resumed.len()), next.records().len()), (Some(Stage::Done), 0, 1));
        }
    }

    #[test]
    fn a_mode_picked_while_its_effort_isnt_known_yet_is_the_users() {
        for (i, wait) in [5_000u64, 30_000, 60_000, 90_000].into_iter().enumerate() {
            let b = into(Bench::new(&format!("rsm-p{i}")).with(|s| s.does = Does::Mute), 1, |_| {});
            assert_eq!(b.stage(), Some(Stage::Back));
            b.set(|s| (s.answers, s.foot) = (true, PLAN.into()));
            b.world.sleep(wait);
            b.pass(2);
            assert_eq!(
                (b.stage(), b.see(|s| (s.resumed.len(), s.foot == PLAN, s.ultra))),
                (Some(Stage::Done), (0, true, true)),
                "{wait} ms"
            );
            assert!(b.records()[0].1.contains("Since then it was changed there"), "{:?}", b.records());
        }
        // One it came back in is a loss, also when that is seen late.
        let b = Bench::new("rsm-l").with(|s| s.does = Does::Mute);
        b.pass(5);
        b.at(1_550, |s| s.foot = PLAN.into());
        b.tower.look();
        b.set(|s| s.answers = true);
        b.pass(2);
        assert_eq!(b.see(|s| s.resumed.len()), 1);
    }

    #[test]
    fn it_isnt_quiet_while_someone_is_at_it() {
        type Set = fn(&mut Sim);
        let cases: Vec<(&str, Set, Set)> = vec![
            ("typed and cleared", |s| s.typed = "now the ot".into(), |s| s.typed.clear()),
            ("a panel opened and closed", |s| s.dialog = true, |s| s.dialog = false),
            ("a key offered for something open", |s| s.foot = "⏵⏵ auto mode on · esc to interrupt".into(), |s| s.foot = FOOT.into()),
            ("a draft put aside and taken back", |s| s.over = format!("draft stashed · {LINE}"), |s| s.over = LINE.into()),
            ("another mode", |s| s.foot = PLAN.into(), |s| s.foot = FOOT.into()),
        ];
        for (i, (what, on, off)) in cases.into_iter().enumerate() {
            let b = Bench::new(&format!("rsq{i}"));
            b.pass(4);
            b.set(on);
            b.pass(3);
            b.set(off);
            b.pass(4);
            assert_eq!(b.restarts(), 0, "{what}");
            b.pass(3);
            assert_eq!(b.restarts(), 1, "{what}");
        }
    }

    #[test]
    fn one_in_the_shown_tab_waits_longer_but_not_for_good() {
        let b = Bench::new("rsv1").with(|s| s.shown = true);
        b.pass(25);
        assert_eq!((b.restarts(), lock(&b.tower.waits).get("rsv1")), (0, Some(&Wait::Shown)));
        b.pass(8);
        assert_eq!(b.restarts(), 1);
        // Another tab is shown.
        let b = Bench::new("rsv2").with(|s| s.shown = true);
        b.pass(10);
        b.set(|s| s.shown = false);
        b.pass(2);
        assert_eq!(b.restarts(), 1);
    }

    #[test]
    fn nothing_is_ended_that_has_work_of_its_own() {
        for (i, work) in [Some(true), None].into_iter().enumerate() {
            let b = into(Bench::new(&format!("rs-work{i}")).with(|s| s.does = Does::LosesEffort), 1_550, move |s| s.work = work);
            b.pass(5);
            assert_eq!((b.restarts(), b.see(|s| s.resumed.len())), (1, 0));
        }
    }

    #[test]
    fn a_shell_after_the_restart_is_the_users_or_a_lost_program() {
        // They typed there, and then left it.
        let b = into(Bench::new("rs33"), 600, |s| s.typed = "and now".into());
        b.set(|s| (s.typed, s.shell) = (String::new(), true));
        b.pass(3);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len()), (Some(Stage::Done), 0, 0));
        // They sent something first.
        let b = into(Bench::new("rs34"), 2700, |s| (s.shell, s.turn) = (true, 5));
        b.pass(3);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len())), (Some(Stage::Done), 0));
        // Nobody was there.
        let b = into(Bench::new("rs35"), 2700, |s| s.shell = true);
        b.pass(3);
        assert_eq!((b.stage(), b.see(|s| (s.resumed.len(), s.ultra))), (Some(Stage::Done), (1, true)));
    }

    #[test]
    fn an_effort_in_other_words_or_none_is_not_asked_again_and_again() {
        let b = Bench::new("rs36").with(|s| s.does = Does::Rewords);
        b.pass(40);
        assert_eq!(b.sent(), ["/effort status", "/restart", "/effort status", "/effort ultracode"]);
        assert_eq!((b.stage(), b.cards().len()), (Some(Stage::Done), 0));
        assert!(b.records()[0].1.contains("Its effort can't be read there"), "{:?}", b.records());
        let b = Bench::new("rs37").with(|s| (s.does, s.ultra) = (Does::Rewords, false));
        b.pass(40);
        assert_eq!(b.sent(), ["/effort status", "/restart", "/effort status"]);
        // None at all.
        let b = Bench::new("rs38").with(|s| s.does = Does::Mute);
        b.pass(10);
        assert_eq!((b.sent().len(), b.stage(), b.cards().len()), (2 + ASKS as usize, Some(Stage::Failed), 1));
        let b = Bench::new("rs39").with(|s| (s.does, s.ultra) = (Does::Mute, false));
        b.pass(10);
        assert_eq!((b.sent().len(), b.stage(), b.cards().len()), (2 + ASKS as usize, Some(Stage::Done), 0));
    }

    #[test]
    fn ultracode_that_cannot_be_turned_on_is_the_users_to_know() {
        let b = Bench::new("rs52").with(|s| s.does = Does::NoUltra);
        b.pass(20);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len()), (Some(Stage::Failed), 0, 1));
        assert!(b.cards()[0].contains("it says \"Ultracode isn't available on this model.\""), "{}", b.cards()[0]);
    }

    #[test]
    fn no_other_session_is_restarted_while_one_is_open() {
        let b = Bench::new("rs40").with(|s| s.does = Does::Asks);
        let now = b.world.now();
        lock(&b.world.0).sims.insert("rs41".into(), Sim { conversation: "c2".into(), ..sim(now) });
        b.pass(20);
        let done = || lock(&b.world.0).sims["rs41"].version == NEW;
        assert!(holds("rs40") && !done());
        // Herdr doesn't answer for it any more: it still comes to an end.
        b.set(|s| s.unreachable = true);
        b.pass(25);
        assert_eq!((b.stage(), b.cards().len(), done()), (Some(Stage::Failed), 1, true));
        // The same once it is back.
        let b = into(Bench::new("rs42"), 2700, |s| s.unreachable = true);
        b.pass(35);
        assert_eq!((b.stage(), holds("rs42")), (Some(Stage::Failed), false));
    }

    #[test]
    fn asked_whether_to_go_on_from_a_summary_it_takes_the_whole_conversation() {
        for (i, unfiled) in [false, true].into_iter().enumerate() {
            let b = Bench::new(&format!("rs-how{i}")).with(|s| (s.does, s.unfiled) = (Does::AsksHow, unfiled));
            b.pass(20);
            assert_eq!((b.see(|s| (s.took, s.ultra)), b.stage(), b.cards().len()), ((Some(1), true), Some(Stage::Done), 0));
        }
    }

    #[test]
    fn a_folder_it_was_started_with_is_added_again_and_no_other() {
        let with = |s: &mut Sim| s.argv.extend(["--add-dir".into(), "/w/docs".into()]);
        let b = Bench::new("rs53").with(|s| {
            (s.does, s.unfiled) = (Does::AsksFolder("/w/docs"), true);
            with(s);
        });
        b.pass(20);
        assert_eq!((b.see(|s| (s.pressed, s.ultra)), b.stage(), b.cards().len()), ((2, true), Some(Stage::Done), 0));
        let b = Bench::new("rs54").with(|s| {
            s.does = Does::AsksFolder("/w/other");
            with(s);
        });
        b.pass(20);
        assert_eq!((b.see(|s| (s.pressed, s.folder)), b.stage()), ((0, Some(("/w/other", 0))), Some(Stage::Restarting)));
    }

    #[test]
    fn a_summary_dialog_that_takes_no_key_is_the_users() {
        let b = Bench::new("rs50").with(|s| (s.does, s.deaf) = (Does::AsksHow, true));
        b.pass(20);
        assert_eq!((b.see(|s| s.pressed), b.stage(), b.see(|s| s.resumed.len())), (KEYS, Some(Stage::Restarting), 0));
    }

    /// Its terminal keeps keys back for a while (a look above its screen that goes on): none is pressed and none
    /// counted, and it is answered once one goes in.
    #[test]
    fn a_key_that_would_wait_is_not_pressed() {
        let b = Bench::new("rs-back").with(|s| (s.does, s.kept_back) = (Does::AsksHow, KEYS + 2));
        b.pass(20);
        assert_eq!((b.see(|s| (s.kept_back, s.pressed, s.took)), b.stage(), b.cards().len()), ((0, 2, Some(1)), Some(Stage::Done), 0));
    }

    /// The user answers its question while the key for it is waited for, and something else is asked by then: that
    /// is theirs.
    #[test]
    fn a_key_is_for_the_question_that_shows_when_it_goes_in() {
        let b = Bench::new("rs-other").with(|s| {
            s.does = Does::AsksHow;
            s.meanwhile = Some(|s| (s.how, s.dialog) = (None, true));
        });
        b.pass(20);
        assert_eq!(b.see(|s| (s.meanwhile.is_none(), s.pressed, s.dialog)), (true, 0, true));
    }

    /// An answer that is only slow is no sign of the user; a long time in which nobody looked is.
    #[test]
    fn a_late_answer_is_compared_and_one_after_a_long_time_is_the_users() {
        for (i, (wait, resumed)) in [(30_000, 1), (10 * MIN, 0)].into_iter().enumerate() {
            let b = into(Bench::new(&format!("rsz{i}")).with(|s| s.does = Does::Mute), 1, |_| {});
            b.set(|s| (s.answers, s.effort) = (true, "low".into()));
            b.world.sleep(wait);
            b.tower.look();
            assert_eq!((b.see(|s| s.resumed.len()), b.stage()), (resumed, Some(Stage::Done)));
        }
        // They typed something while it was waited for, and took it back.
        let b = into(Bench::new("rsz2").with(|s| s.does = Does::Mute), 5000, |s| s.typed = "and now".into());
        b.set(|s| (s.answers, s.effort, s.typed) = (true, "low".into(), String::new()));
        b.world.sleep(30_000);
        b.tower.look();
        assert_eq!((b.see(|s| s.resumed.len()), b.stage()), (0, Some(Stage::Done)));
    }

    #[test]
    fn another_model_is_put_right_only_where_the_user_had_picked_one() {
        // (alt+p leaves no trace, and the restart keeps what was picked with it.)
        let b = Bench::new("rs44").with(|s| s.does = Does::OnModel("opus"));
        b.pass(20);
        assert_eq!((b.stage(), b.see(|s| s.resumed.len()), b.cards().len()), (Some(Stage::Done), 0, 0));
        assert!(b.records()[0].1.contains("it runs on the model opus (it last answered on claude-sonnet-5-6)"), "{:?}", b.records());
        let b = Bench::new("rs45").with(|s| {
            s.does = Does::OnModel("opus");
            s.ran("model", "Set model to `Sonnet 5.6` for this session only");
        });
        b.pass(20);
        assert_eq!(
            b.see(|s| s.resumed.iter().map(|k| restart::flag(&k.flags, "--model").map(String::from)).collect::<Vec<_>>()),
            [Some("claude-sonnet-5-6".to_string())]
        );
        // Resumed for something else, it keeps the one it came back on.
        let b = into(Bench::new("rs46").with(|s| s.does = Does::LosesEffort), 2200, |s| s.argv[2] = "opus".into());
        assert_eq!(b.see(|s| restart::flag(&s.resumed[0].flags, "--model").map(String::from)).as_deref(), Some("opus"));
    }

    #[test]
    fn nothing_is_typed_that_the_book_does_not_have() {
        let world = Bench::new("rs47").world.clone();
        let b = Bench::at_path("rs47", world, "/dev/null/restarts.json".into());
        b.pass(20);
        assert_eq!((b.sent(), b.see(|s| (s.keep, s.released))), (vec!["/effort status".to_string()], (false, 1)));
    }

    #[test]
    fn resumed_in_a_new_terminal_it_is_held_there_before_the_queue_follows() {
        let b = Bench::new("rs48").with(|s| s.does = Does::Vanishes);
        b.pass(20);
        assert_eq!(lock(&b.world.0).followed, [("rs48".to_string(), "rs48n".to_string())]);
        assert_eq!((b.stage(), b.see(|s| (s.resumed.len(), s.ultra, s.released))), (Some(Stage::Done), (1, true, 1)));
        assert!(!holds("rs48") && !holds("rs48n"));
    }

    #[test]
    fn a_daemon_that_goes_on_takes_what_is_different_for_the_users() {
        let b = Bench::new("rs49").with(|s| s.does = Does::Asks);
        b.pass(6);
        let mut book = restart::load_from(&b.path);
        let e = book.sessions.get_mut("c1").unwrap();
        (e.stage, e.at_ms, e.touched) = (Stage::Back, b.world.now(), false);
        crate::save::whole(&b.path, serde_json::to_string(&book).unwrap()).unwrap();
        b.set(|s| (s.dialog, s.state, s.effort) = (false, "idle".into(), "low".into()));
        Restarts::open(b.path.clone(), b.world.clone()).look();
        assert_eq!((b.stage(), b.see(|s| (s.resumed.len(), s.ultra)), b.cards().len()), (Some(Stage::Done), (0, true), 0));
    }
}
