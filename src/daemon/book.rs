//! What the radar must not forget across a restart, in one file
//! (`watches.json` in the state folder):
//!
//! - `watches`: the sessions the brain asked to hear about (`tower watch`),
//!   with what it asked and the status the session had when last seen.
//! - `seen`: the last status of every agent session, so a restarted voice can
//!   tell which ones stopped working while it was down.
//! - `outbox`: reports decided but not yet taken by the brain (it may be
//!   restarting too), and whatever else was meant for a brain that wasn't
//!   there (`KEPT`, `ASKED`), in one order. A watch moves into the outbox the moment it fires, in
//!   one write, so a finish is reported once: never lost, never twice.
//!
//! `reconcile` is the startup check: given the book, the open jobs in the
//! history and what Herdr says now, which reports are owed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::arrived::Place;
use crate::hc::SessionStatus;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watch {
    /// What the brain asked the session to do.
    pub note: String,
    pub since_ms: u64,
    /// Its status when watched or last seen (Starting, "": unknown).
    pub last: SessionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// When the terminal was made: the watch is for that one (an address can
    /// come back for another terminal).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<u64>,
    /// Its turn count when watched: a turn that ended since is a finish, even
    /// if nobody saw it working.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// The prompt its session stands at was reported. Over once it goes on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub told: bool,
    /// It was at work since it is watched, before `last`. (One written down
    /// before this was kept: as if it had, or the end of its turn is lost.)
    #[serde(default = "yes")]
    pub worked: bool,
}

fn yes() -> bool {
    true
}

impl Watch {
    /// Its session (its turn count now: `turn`) was at work since it is
    /// watched, seen or not: what it does after a prompt is the end of that
    /// turn. A session that stood at a first-run question, or at a menu while
    /// it was at rest, has its turn still to come.
    pub fn has_worked(&self, turn: Option<u64>) -> bool {
        self.worked
            || match (self.turn, turn) {
                (Some(then), Some(now)) => now > then,
                // (Out of reach when it was watched: any turn counts.)
                (None, now) => now != Some(0),
                (Some(_), None) => false,
            }
    }
}

/// `Pending::kind` of a note nobody has again: kept because its brain wasn't there.
pub const KEPT: &str = "kept";
/// `Pending::kind` of the user's own words, kept for the same reason.
pub const ASKED: &str = "asked";

/// A report owed to the brain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pending {
    pub address: String,
    pub name: String,
    pub space: Option<String>,
    /// What it is now: `done`, `blocked`, `exited`, ...
    pub status: String,
    /// The `[watch] ...` line for the brain.
    pub msg: String,
    /// The short line to say out loud when the brain can't take it.
    pub speech: String,
    /// `watch` (asked for) or `job` (an open job, no watch); `KEPT` and `ASKED`.
    pub kind: String,
    pub at_ms: u64,
    /// Already said out loud once (the brain was away).
    pub spoken: bool,
    /// Kept for the one brain of this name, and no other (else: its space's, or the main one).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// A kept note that is for the record only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub record: bool,
    /// The user's words: where they were said (`mac`, `phone:<device>`), the
    /// phone that hears the answer, and whether they were spoken.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub aloud: bool,
    /// A kept note with the user's own words in it (their answer to a card,
    /// say): never dropped for its age, and it says when they said that.
    /// `speech` is what they hear when no brain comes for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub theirs: bool,
    /// It is being typed, saved before the first key. One that a daemon finds
    /// so as it starts may be in already: its transcript says (`Became`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub going: Option<Going>,
    /// It may be in already, nobody can tell, and it goes in all the same.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// The user's words, and nobody can tell whether they are in: a card asks
    /// them (its id; empty: not raised yet). Not typed until they say so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsure: Option<String>,
    /// Since when this run of the daemon tries to hand it on.
    #[serde(skip)]
    pub tried_ms: Option<u64>,
}

/// How a kept text is being typed: since when, as it is typed (with all that
/// goes with it), and where the transcripts of that session ended then.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Going {
    pub at_ms: u64,
    pub text: String,
    pub places: Vec<Place>,
}

/// How long hc may take to type something: by then it is in, or never will be.
pub const GOES_MS: u64 = 90_000;

/// What became of a text that was being typed as the daemon stopped, or as hc gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Became {
    /// Its brain has it.
    In,
    /// It has not, for sure.
    Out,
    /// hc may be at it still.
    Soon,
    /// Nobody can tell.
    Unsure,
}

impl Going {
    /// `found`: whether it stands in the transcript (None: that can't be told).
    pub fn became(&self, found: Option<bool>, now_ms: u64) -> Became {
        match found {
            Some(true) => Became::In,
            _ if now_ms.saturating_sub(self.at_ms) < GOES_MS => Became::Soon,
            Some(false) => Became::Out,
            None => Became::Unsure,
        }
    }
}

impl Pending {
    /// Meant for a brain that wasn't there (no report of the radar's).
    pub fn kept(&self) -> bool {
        self.kind == KEPT || self.kind == ASKED
    }

    /// The user's own words are in it: what they said, asked or answered.
    /// Such a one may have a tower merge something, so it never goes in twice
    /// on a guess. (A note of the tower's own may.)
    pub fn users(&self) -> bool {
        self.kind == ASKED || self.theirs
    }

    /// The very same one, whatever became of it meanwhile (`spoken`, `going`).
    fn is(&self, o: &Pending) -> bool {
        (&self.kind, &self.address, &self.status, &self.to, &self.msg, self.at_ms) == (&o.kind, &o.address, &o.status, &o.to, &o.msg, o.at_ms)
    }

    /// A kept note as its brain gets it now: with what it can't know itself.
    pub fn words(&self, now_ms: u64) -> String {
        let mut said = self.msg.clone();
        if self.theirs && now_ms.saturating_sub(self.at_ms) >= LATE_MS {
            said += &format!(" (The user said this {}, when no tower ran: handed on now.)", crate::failover::when(self.at_ms, now_ms));
        }
        if self.again {
            said += crate::brain::MAY_BE_IN;
        }
        said
    }
}

/// What the user said is old enough to say when that was.
const LATE_MS: u64 = 60_000;

/// A session that stood at a prompt when its report went out. The line about
/// it was only written down: the tower answers most prompts itself, and shows
/// the others as a card in its own words. The user hears it when the session
/// still stands there `STANDS_MS` later and no card asks them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stand {
    pub name: String,
    pub space: Option<String>,
    /// The line as it is written, and as it is said.
    pub line: String,
    pub said: String,
    pub since_ms: u64,
}

/// What becomes of a `Stand` at a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandNow {
    /// Not long enough yet, or not looked at since the tower started.
    Wait,
    /// It went on, or a card asks the user: nothing is said.
    Over,
    /// It still stands there, and nobody was asked.
    Tell,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub watches: BTreeMap<String, Watch>,
    pub seen: BTreeMap<String, SessionStatus>,
    pub outbox: Vec<Pending>,
    /// By the session's address (`Stand`).
    pub stands: BTreeMap<String, Stand>,
}

/// How long a session stands at a prompt before the plain line about it is
/// told. Longer than the two minutes after which Claude Code refuses some
/// prompts by itself: such a one is gone by then.
pub const STANDS_MS: u64 = 150_000;

/// What becomes of a stand now: `blocked` says whether its session is blocked
/// (None: not looked at yet), `card` whether an open card asks about it.
pub fn stand_now(s: &Stand, now_ms: u64, blocked: Option<bool>, card: bool) -> StandNow {
    let age = now_ms.saturating_sub(s.since_ms);
    match blocked {
        None if age < STALE_MS => StandNow::Wait,
        None | Some(false) => StandNow::Over,
        Some(true) if card => StandNow::Over,
        Some(true) if age < STANDS_MS => StandNow::Wait,
        Some(true) => StandNow::Tell,
    }
}

/// Reports older than this are dropped rather than delivered.
pub const STALE_MS: u64 = 24 * 3600 * 1000;

impl Book {
    pub fn path() -> PathBuf {
        crate::config::state_dir().join("watches.json")
    }

    /// The book in `path`; also reads the old format (address -> what was asked).
    pub fn load_from(path: &Path) -> Book {
        let Ok(text) = std::fs::read_to_string(path) else { return Book::default() };
        if let Ok(b) = serde_json::from_str::<Book>(&text)
            && (text.contains("\"watches\"") || text.contains("\"outbox\"") || text.contains("\"seen\""))
        {
            return b;
        }
        let old: BTreeMap<String, String> = serde_json::from_str(&text).unwrap_or_default();
        Book { watches: old.into_iter().map(|(a, note)| (a, Watch { note, ..Default::default() })).collect(), ..Default::default() }
    }

    /// Written whole, through a temporary file: a crash leaves the old book or the new one.
    pub fn save_to(&self, path: &Path) {
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// The watch on `address` fires: it leaves the watches and its report
    /// joins the outbox (save once after this). None when it had already fired.
    pub fn fire(&mut self, address: &str, report: impl FnOnce(&Watch) -> Pending) -> Option<Pending> {
        let w = self.watches.remove(address)?;
        let p = report(&w);
        self.outbox.push(p.clone());
        Some(p)
    }

    /// The session on `address` stands at a prompt: that is reported, once,
    /// and the watch stays for the end of its turn. None when it was, or
    /// nobody watches it.
    pub fn fire_prompt(&mut self, address: &str, report: impl FnOnce(&Watch) -> Pending) -> Option<Pending> {
        let w = self.watches.get_mut(address).filter(|w| !w.told)?;
        w.told = true;
        let p = report(w);
        self.outbox.push(p.clone());
        Some(p)
    }

    /// A report owed without a watch (an open job). Once per address and
    /// status; a note (the send queue's) once per text.
    pub fn owe(&mut self, p: Pending) -> bool {
        // Notes (the send queue's, the agenda ledger's) and PR news are each their own; a session's status is told once.
        let own = |k: &str| k == "queue" || k == "pr" || k == "agenda" || k == KEPT || k == ASKED;
        // (The user's words are theirs each time they say them.)
        let same = |o: &Pending| match p.kind.as_str() {
            ASKED => false,
            KEPT => o.kind == KEPT && o.msg == p.msg && o.to == p.to,
            k if own(k) => o.msg == p.msg,
            _ => o.address == p.address && o.status == p.status && !own(&o.kind),
        };
        if self.outbox.iter().any(same) {
            return false;
        }
        self.outbox.push(p);
        true
    }

    /// Remembers a session's last status, forgetting the oldest ended ones
    /// past a few hundred (the book stays small).
    pub fn note_seen(&mut self, address: &str, status: &SessionStatus) -> bool {
        if self.seen.get(address) == Some(status) {
            return false;
        }
        // It went on (or ended): the prompt it stood at is over, a next one counts anew.
        if *status != SessionStatus::Blocked {
            self.stands.remove(address);
        }
        self.seen.insert(address.to_string(), status.clone());
        if self.seen.len() > 400 {
            let ended: Vec<String> = self.seen.iter().filter(|(a, s)| **s == SessionStatus::Gone && !self.watches.contains_key(*a)).map(|(a, _)| a.clone()).collect();
            for a in ended.into_iter().take(self.seen.len() - 400) {
                self.seen.remove(&a);
            }
        }
        true
    }

    /// Drops the reports that are too old to be told. Whether there were any.
    /// (What the user said is never dropped: it says when that was.)
    pub fn drop_stale(&mut self, now_ms: u64) -> bool {
        let before = self.outbox.len();
        self.outbox.retain(|p| p.users() || now_ms.saturating_sub(p.at_ms) < STALE_MS);
        self.outbox.len() < before
    }

    pub fn owes(&self, p: &Pending) -> bool {
        self.outbox.iter().any(|o| o.is(p))
    }

    /// `p` is about to be typed. False: it is owed no more (the user took it back).
    pub fn going(&mut self, p: &Pending, going: Going) -> bool {
        let Some(o) = self.outbox.iter_mut().find(|o| o.is(p)) else { return false };
        o.going = Some(going);
        true
    }

    /// How `p` is being typed, as it was written down.
    pub fn how(&self, p: &Pending) -> Option<Going> {
        self.outbox.iter().find(|o| o.is(p))?.going.clone()
    }

    /// The user's word on what they said at `at`, when nobody could tell
    /// whether it is in (`Pending::unsure`): it goes in `again`, or it is left.
    /// False: that isn't asked (any more).
    pub fn decide(&mut self, at: u64, again: bool) -> bool {
        let Some(i) = self.outbox.iter().position(|p| p.at_ms == at && p.unsure.is_some()) else { return false };
        if again {
            let p = &mut self.outbox[i];
            (p.going, p.unsure, p.again) = (None, None, true);
        } else {
            self.outbox.remove(i);
        }
        true
    }

    /// What came of handing `p` on: it is out of the outbox when its brain
    /// took it, else there as it is by now. Whether that changed the book.
    pub fn handed(&mut self, p: Pending, taken: bool) -> bool {
        let Some(i) = self.outbox.iter().position(|o| o.is(&p)) else { return false };
        if taken {
            self.outbox.remove(i);
            return true;
        }
        let changed = self.outbox[i] != p;
        self.outbox[i] = p;
        changed
    }

    /// The user takes back what they said at `at`: it is out of the outbox.
    /// None: it isn't there. Else as it was: with `going` its keys may be on
    /// their way, or in since the last run.
    pub fn take_back(&mut self, at: u64) -> Option<Pending> {
        let i = self.outbox.iter().position(|p| p.kind == ASKED && p.at_ms == at)?;
        Some(self.outbox.remove(i))
    }
}

/// A session as Herdr has it now.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub live: bool,
    pub status: SessionStatus,
    /// When its terminal was made (another terminal at the same address is another session).
    pub created_ms: Option<u64>,
    /// Its turn count.
    pub turn: Option<u64>,
}

/// An open job in the history (no watch needed).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenJob {
    pub session: String,
    /// The job's own status (working or blocked).
    pub status: crate::history::JobState,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Owed {
    /// A watched session stopped working, is blocked or exited.
    Watch { address: String, status: SessionStatus, was: SessionStatus },
    /// A session with an open job (and no watch) did, while nobody looked.
    Job { address: String, status: SessionStatus, was: SessionStatus, title: String },
}

/// What is owed after a restart. `now` has every session on the machines
/// that answered; `reachable(address)` says whether its machine did (a
/// session on a machine that didn't answer is unknown, not gone).
pub fn reconcile(book: &Book, jobs: &[OpenJob], now: &BTreeMap<String, Now>, reachable: impl Fn(&str) -> bool) -> Vec<Owed> {
    let mut out = vec![];
    for (address, w) in &book.watches {
        if !reachable(address) {
            continue;
        }
        let was = book.seen.get(address).cloned().unwrap_or_else(|| w.last.clone());
        let other = |n: &Now| matches!((w.created_ms, n.created_ms), (Some(a), Some(b)) if a != b);
        // (Up from a prompt: only the end of a turn is one.)
        let finished = |n: &Now| was == SessionStatus::Working || w.has_worked(n.turn);
        match now.get(address) {
            None => out.push(Owed::Watch { address: address.clone(), status: SessionStatus::Gone, was }),
            Some(n) if !n.live || other(n) => out.push(Owed::Watch { address: address.clone(), status: SessionStatus::Exited, was }),
            Some(n) if n.status.stopped() && (finished(n) || n.status == SessionStatus::Blocked) => {
                out.push(Owed::Watch { address: address.clone(), status: n.status.clone(), was })
            }
            // Still working, or not reporting yet (a first-run question: the trust check has it).
            Some(_) => {}
        }
    }
    let mut done: Vec<&str> = vec![];
    for j in jobs {
        let a = j.session.as_str();
        if book.watches.contains_key(a) || done.contains(&a) || !reachable(a) {
            continue;
        }
        done.push(a);
        // Where it stood when last seen; the job's own word when never seen.
        let was = book.seen.get(a).cloned().unwrap_or_else(|| SessionStatus::parse(j.status.word()));
        let status = match now.get(a) {
            None => SessionStatus::Gone,
            Some(n) if !n.live => SessionStatus::Exited,
            Some(n) => n.status.clone(),
        };
        let owed = match status {
            // Unless the radar saw it end while it was up.
            SessionStatus::Gone | SessionStatus::Exited => !was.ended(),
            // Finished since it was last seen working.
            SessionStatus::Done | SessionStatus::Idle | SessionStatus::Error => was == SessionStatus::Working,
            // Newly waiting on someone (a job already marked blocked was told).
            SessionStatus::Blocked => j.status != crate::history::JobState::Blocked && was != SessionStatus::Blocked,
            _ => false,
        };
        if owed {
            out.push(Owed::Job { address: a.into(), status, was, title: j.title.clone() });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(list: &[(&str, bool, &str)]) -> BTreeMap<String, Now> {
        list.iter().map(|(a, live, s)| (a.to_string(), Now { live: *live, status: SessionStatus::parse(s), created_ms: None, turn: None })).collect()
    }

    fn watch(note: &str, last: &str) -> Watch {
        Watch { note: note.into(), since_ms: 1, last: last.into(), ..Default::default() }
    }

    fn report(address: &str, status: &str) -> Pending {
        Pending {
            address: address.into(),
            status: status.into(),
            msg: format!("[watch] {address} is now {status}."),
            at_ms: 100,
            ..Default::default()
        }
    }

    /// A stand is over when its session went on or a card asks about it,
    /// waits its time, and one nobody looked at yet waits for a look.
    #[test]
    fn a_stand_is_told_only_when_it_still_stands_and_nobody_was_asked() {
        let s = Stand { since_ms: 1_000, ..Default::default() };
        let (young, old) = (1_000 + STANDS_MS - 1, 1_000 + STANDS_MS);
        for (now, blocked, card, want) in [
            (young, Some(true), false, StandNow::Wait),
            (old, Some(true), false, StandNow::Tell),
            (old, Some(true), true, StandNow::Over),
            (young, Some(true), true, StandNow::Over),
            (young, Some(false), false, StandNow::Over),
            (old, Some(false), false, StandNow::Over),
            (old, None, false, StandNow::Wait),
            (1_000 + STALE_MS, None, false, StandNow::Over),
        ] {
            assert_eq!(stand_now(&s, now, blocked, card), want, "{now} {blocked:?} {card}");
        }
        // It is kept in the book, and leaves it when its session goes on.
        let mut b = Book::default();
        b.note_seen("t1", &"blocked".into());
        b.stands.insert("t1".into(), s);
        let again: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(again, b);
        b.note_seen("t1", &"blocked".into());
        assert_eq!(b.stands.len(), 1);
        b.note_seen("t1", &"working".into());
        assert!(b.stands.is_empty());
    }

    #[test]
    fn reconcile_reports_what_changed_while_down() {
        let mut b = Book::default();
        b.watches.insert("t1".into(), watch("run the tests", "working"));
        b.watches.insert("t2".into(), watch("deploy", "working"));
        b.watches.insert("t3".into(), watch("fix it", "working"));
        b.watches.insert("t4".into(), watch("ask", "working"));
        b.watches.insert("t5".into(), watch("long job", "working"));
        b.watches.insert("vps/t1".into(), watch("remote", "working"));
        let n = now(&[("t1", true, "done"), ("t2", true, "blocked"), ("t3", false, ""), ("t5", true, "working")]);
        let owed = reconcile(&b, &[], &n, |a| !a.starts_with("vps/"));
        assert_eq!(
            owed,
            vec![
                Owed::Watch { address: "t1".into(), status: "done".into(), was: "working".into() },
                Owed::Watch { address: "t2".into(), status: "blocked".into(), was: "working".into() },
                Owed::Watch { address: "t3".into(), status: "exited".into(), was: "working".into() },
                Owed::Watch { address: "t4".into(), status: "gone".into(), was: "working".into() },
            ],
            "t5 still works; vps didn't answer, so its session is unknown, not gone"
        );
    }

    /// A prompt that was reported isn't again after a restart of the tower,
    /// and the end of that turn still is.
    #[test]
    fn a_prompt_is_reported_once_and_the_watch_outlives_a_restart() {
        let path = std::env::temp_dir().join(format!("tower-watch-told-{}.json", std::process::id()));
        let mut b = Book::default();
        b.watches.insert("t5".into(), Watch { turn: Some(3), worked: true, ..watch("paint the boat shed", "blocked") });
        assert!(b.fire_prompt("t5", |_| report("t5", "blocked")).is_some());
        b.seen.insert("t5".into(), "blocked".into());
        b.save_to(&path);
        let mut b = Book::load_from(&path);
        assert!(b.fire_prompt("t5", |_| report("t5", "blocked")).is_none());
        let done = BTreeMap::from([("t5".to_string(), Now { live: true, status: "done".into(), created_ms: None, turn: Some(3) })]);
        assert_eq!(reconcile(&b, &[], &done, |_| true), vec![Owed::Watch { address: "t5".into(), status: "done".into(), was: "blocked".into() }]);
        assert!(b.fire("t5", |_| report("t5", "done")).is_some() && b.watches.is_empty());
        assert_eq!(b.outbox.iter().map(|p| p.status.as_str()).collect::<Vec<_>>(), ["blocked", "done"]);
        let _ = std::fs::remove_file(path);
    }

    /// The tower restarts while a session stands at a prompt: up from a
    /// first-run question is no end of a turn, up from one in the middle is.
    #[test]
    fn up_from_a_prompt_over_a_restart_is_an_end_only_after_work() {
        let path = std::env::temp_dir().join(format!("tower-watch-worked-{}.json", std::process::id()));
        for (last, then, worked, now, turn, owed) in [
            ("blocked", Some(0), false, "idle", 0, false),
            ("blocked", Some(0), false, "done", 1, true),
            ("blocked", Some(4), false, "idle", 4, false),
            ("blocked", Some(4), true, "idle", 4, true),
            ("blocked", Some(0), false, "blocked", 0, true),
            ("blocked", None, false, "idle", 0, false),
            ("blocked", None, false, "idle", 2, true),
            // At work when it was last seen: the end of that turn, whatever its count says.
            ("working", Some(4), false, "done", 4, true),
            ("idle", Some(4), false, "idle", 4, false),
        ] {
            let mut b = Book::default();
            b.watches.insert("t5".into(), Watch { turn: then, worked, ..watch("paint the boat shed", last) });
            b.seen.insert("t5".into(), last.into());
            b.save_to(&path);
            let b = Book::load_from(&path);
            let now = BTreeMap::from([("t5".to_string(), Now { live: true, status: now.into(), created_ms: None, turn: Some(turn) })]);
            assert_eq!(reconcile(&b, &[], &now, |_| true).len(), usize::from(owed), "{last} {then:?} {worked} {now:?}");
        }
        // As a tower wrote it that didn't keep whether it worked: the end of its turn is owed.
        std::fs::write(&path, r#"{"watches":{"t5":{"note":"paint the boat shed","since_ms":1,"last":"blocked","turn":3}},"seen":{"t5":"blocked"}}"#).unwrap();
        let b = Book::load_from(&path);
        assert!(b.watches["t5"].has_worked(Some(3)));
        let now = BTreeMap::from([("t5".to_string(), Now { live: true, status: "idle".into(), created_ms: None, turn: Some(3) })]);
        assert_eq!(reconcile(&b, &[], &now, |_| true).len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reconcile_catches_open_jobs_without_a_watch() {
        let mut b = Book::default();
        b.seen.insert("t1".into(), "working".into());
        b.seen.insert("t2".into(), "done".into());
        b.watches.insert("t6".into(), watch("watched", "working"));
        let job = |s: &str, st: &str| OpenJob { session: s.into(), status: crate::history::JobState::parse(st), title: format!("job on {s}") };
        b.seen.insert("t8".into(), "gone".into());
        let jobs = [
            job("t1", "working"),
            job("t2", "working"),
            job("t3", "working"),
            job("t4", "blocked"),
            job("t5", "working"),
            job("t6", "working"),
            job("t7", "working"),
            job("t8", "working"),
            job("t1", "working"),
        ];
        let n = now(&[
            ("t1", true, "done"),
            ("t2", true, "done"),
            ("t4", true, "blocked"),
            ("t5", true, "working"),
            ("t6", true, "working"),
            ("t7", true, "blocked"),
        ]);
        let owed = reconcile(&b, &jobs, &n, |_| true);
        assert_eq!(
            owed,
            vec![
                Owed::Job { address: "t1".into(), status: "done".into(), was: "working".into(), title: "job on t1".into() },
                Owed::Job { address: "t3".into(), status: "gone".into(), was: "working".into(), title: "job on t3".into() },
                Owed::Job { address: "t7".into(), status: "blocked".into(), was: "working".into(), title: "job on t7".into() },
            ],
            "t2 was already done when last seen; t4's job already says blocked; t5 works; t6 has a watch; t8 ended while the tower looked; t1 once"
        );
    }

    #[test]
    fn old_format_loads() {
        let dir = std::env::temp_dir().join(format!("tower-book-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("watches.json");
        std::fs::write(&path, r#"{ "t22": "release it" }"#).unwrap();
        let b = Book::load_from(&path);
        assert_eq!(b.watches["t22"].note, "release it");
        assert_eq!(b.watches["t22"].last, SessionStatus::Starting);
        std::fs::write(&path, r#"{ "watches": {}, "seen": {}, "outbox": [] }"#).unwrap();
        assert_eq!(Book::load_from(&path), Book::default());
        // What an older tower wrote: the session words as strings, read back as they were.
        std::fs::write(&path, r#"{ "watches": {"t3": {"note": "x", "since_ms": 1, "last": "working"}}, "seen": {"t3": "working", "t4": "gone", "t5": ""}, "outbox": [] }"#).unwrap();
        let b = Book::load_from(&path);
        assert_eq!(b.watches["t3"].last, SessionStatus::Working);
        assert_eq!((b.seen["t4"].clone(), b.seen["t5"].clone()), (SessionStatus::Gone, SessionStatus::Starting));
        b.save_to(&path);
        let again: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((again["seen"]["t4"].as_str(), again["watches"]["t3"]["last"].as_str()), (Some("gone"), Some("working")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The tower goes down while a watched session works, the session
    /// finishes, the tower comes back (twice), and the brain is away at first.
    #[test]
    fn simulated_restart_reports_once() {
        let dir = std::env::temp_dir().join(format!("tower-book-restart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("watches.json");

        // Before: the brain watches t22 while it works.
        let mut b = Book::default();
        b.watches.insert("t22".into(), watch("release the dashboard", "working"));
        b.seen.insert("t22".into(), "working".into());
        b.save_to(&path);
        // ... the tower is down; t22 finishes.
        let herdr = now(&[("t22", true, "done")]);

        // First start: the finish is owed; the brain isn't up yet.
        let mut b = Book::load_from(&path);
        let owed = reconcile(&b, &[], &herdr, |_| true);
        assert_eq!(owed, vec![Owed::Watch { address: "t22".into(), status: "done".into(), was: "working".into() }]);
        assert!(
            b.fire("t22", |w| {
                assert_eq!(w.note, "release the dashboard");
                report("t22", "done")
            })
            .is_some()
        );
        assert!(b.fire("t22", |_| report("t22", "done")).is_none(), "a watch fires once");
        b.save_to(&path);
        let mut told = b.outbox[0].clone();
        told.spoken = true;
        assert!(!b.drop_stale(200) && b.handed(told.clone(), false) && !b.handed(told, false));
        assert_eq!((b.outbox.len(), b.outbox[0].spoken), (1, true), "kept for later, said out loud once");
        b.save_to(&path);

        // Restarted again before the brain took it: nothing new is owed, the report is still waiting.
        let mut b = Book::load_from(&path);
        assert!(reconcile(&b, &[], &herdr, |_| true).is_empty(), "no second report for the same finish");
        assert_eq!(b.outbox.len(), 1);
        let got = b.outbox[0].clone();
        assert_eq!(got.msg, "[watch] t22 is now done.");
        assert!(b.owes(&got) && b.handed(got.clone(), true) && !b.owes(&got) && !b.handed(got, true));
        b.save_to(&path);

        // And once more: all quiet.
        let mut b = Book::load_from(&path);
        assert!(reconcile(&b, &[], &herdr, |_| true).is_empty());
        assert!(b.outbox.is_empty() && !b.drop_stale(400), "nothing left to send");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_terminal_at_the_address_ends_the_watch() {
        let mut b = Book::default();
        b.watches.insert("t1".into(), Watch { note: "x".into(), last: "working".into(), created_ms: Some(10), turn: Some(3), ..Default::default() });
        b.watches.insert("t2".into(), Watch { note: "y".into(), last: "done".into(), created_ms: Some(20), turn: Some(3), ..Default::default() });
        b.watches.insert("t3".into(), Watch { note: "z".into(), last: "done".into(), created_ms: Some(30), turn: Some(3), ..Default::default() });
        let mut n = now(&[("t1", true, "idle"), ("t2", true, "done"), ("t3", true, "done")]);
        n.get_mut("t1").unwrap().created_ms = Some(99);
        // t2 took a turn and finished it while nobody looked; t3 hasn't moved.
        n.get_mut("t2").unwrap().turn = Some(4);
        n.get_mut("t3").unwrap().turn = Some(3);
        let owed = reconcile(&b, &[], &n, |_| true);
        assert_eq!(
            owed,
            vec![
                Owed::Watch { address: "t1".into(), status: "exited".into(), was: "working".into() },
                Owed::Watch { address: "t2".into(), status: "done".into(), was: "done".into() },
            ]
        );
    }

    #[test]
    fn queue_notes_are_owed_once_per_text() {
        let mut b = Book::default();
        let note = |m: &str| Pending { address: "t1".into(), status: "news".into(), msg: m.into(), kind: "queue".into(), ..Default::default() };
        assert!(b.owe(note("[queue] delivered to t1: a")));
        assert!(b.owe(note("[queue] delivered to t1: b")));
        assert!(!b.owe(note("[queue] delivered to t1: a")));
        assert!(b.owe(report("t1", "news")), "a job report isn't a queue note");
    }

    #[test]
    fn seen_stays_small() {
        let mut b = Book::default();
        for i in 0..500 {
            b.note_seen(&format!("t{i}"), &SessionStatus::Gone);
        }
        assert!(b.seen.len() <= 401);
        assert!(!b.note_seen("t499", &SessionStatus::Gone));
    }

    #[test]
    fn job_reports_are_owed_once_and_go_stale() {
        let mut b = Book::default();
        assert!(b.owe(report("t1", "done")));
        assert!(!b.owe(report("t1", "done")));
        assert!(b.owe(report("t1", "blocked")));
        assert!(!b.drop_stale(99 + STALE_MS) && b.drop_stale(100 + STALE_MS), "a day-old report is dropped");
        assert_eq!(b.outbox.len(), 0);
    }
}
