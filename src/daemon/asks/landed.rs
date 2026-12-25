//! Whether the user's answer really is in its session.
//!
//! An answer in words is typed when its session is free, and Herdr sees a
//! turn start. That turn may be about something else (background work that
//! came back at that moment), and what the session shows in place of its
//! input box may have taken the keys. So the session's transcript is asked:
//!
//! - It is there, also behind what stood in the input box already: what
//!   hangs on it is done (`Asks::is_in`).
//! - Nobody can tell (another machine, another program, a text written down
//!   in other words): it counts as there, as ever, with a line in the record.
//! - It isn't: its card is open again with what the user had answered, and
//!   they are told once. It isn't typed again by itself. When its question is
//!   over for another reason (they typed there themselves, the session asks
//!   something else, it ended), there is no card: they have their words back
//!   in a note (`Asks::words_back`), and the record has a line.
//!   One that comes late after all closes its card again: it is looked for
//!   a while longer, and once more before the card is answered again
//!   (`Asks::first_answer_first`). The user may say the same there
//!   themselves meanwhile: then it is over as well (`Asks::said_there`).
//!
//! One answer to a card goes in at a time (`Asks::the_one`): while it isn't
//! known what became of it, another one isn't typed. It waits on the card.
//!
//! It is looked for behind where the transcript ended before the first key,
//! whatever the lines say of their time. A session that writes another
//! transcript by then (`/clear`, a move to another account) can't be asked;
//! one that is over is asked by the transcript it left.
//!
//! A dialog is answered with keys: the result of its call says whether it was
//! (`Arrivals::result`), and one that still stands there has no answer.
//!
//! Kept in `questions.json` from before the first key, so that a tower that
//! starts again looks once more. One that waited for the turn's end is kept as
//! waiting until that moment (`Inner::waiting`). When nobody can tell at a
//! start, the card is open and says that the answer may have gone in already:
//! nobody saw how its typing ended.
//!
//! A tower's own answer is kept in the same way, and only while it is typed
//! (`Asks::type_own`): this tower knows how that ends, so only one that
//! stopped meanwhile leaves it to the next. Then its question is the user's,
//! unless it is there.

use std::time::{Duration, Instant};

use super::last_look::{Bare, Latest, Look, NotYet, latest};
use super::*;
use crate::daemon::arrived::{self, Hand, NoWord, Place};
use crate::daemon::typed::words;

/// How long an answer that wasn't there in time is still looked for, its card
/// open again: it may come late.
const LATE: Duration = Duration::from_secs(60);
/// Between two looks, at first.
const EVERY: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 150 });
/// How long an answer may be on its way in before another one to its card is
/// typed all the same: longer than any typing takes.
const GOING_IN_MS: u64 = 3 * 60_000;

/// A card says that the first answer to it is there after all: how long that
/// has to stand there until the user has read it. An answer before that was
/// on its way already.
const READ: Duration = Duration::from_secs(2);

/// How long until the next look, `gone` after the first: each one asks Herdr,
/// and it is a busy Mac that needs many.
fn pause(gone: Duration) -> Duration {
    (gone / 8).clamp(EVERY, 24 * EVERY)
}

/// An answer that was typed, until it is known to be in its session: the
/// user's, or a tower's own (`Reply::own`) for as long as its typing takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Going {
    session: String,
    /// What it answers, with its card.
    reply: Reply,
    /// The words as they were typed.
    typed: String,
    /// When the typing began.
    typed_ms: u64,
    /// Where the session's transcripts ended then.
    #[serde(default)]
    from: Vec<Place>,
    /// A card beside it that the answer settles too is still to be looked at.
    #[serde(default)]
    beside: bool,
    /// It wasn't there in time: since when its card is open again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back_ms: Option<u64>,
    /// It was there after all when the user gave another answer: since when
    /// their card, open still, says so. The next answer to it is typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told_ms: Option<u64>,
    /// Another answer to its card, given while this one went in. It isn't
    /// typed: its card offers it once it is known what became of this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    also: Option<String>,
    /// An answer was given again while this one went in, and whoever gave it
    /// was told that it is answered, or that its words come back on the card.
    #[serde(default)]
    again: bool,
    /// This run types it now. (Never in the file: what a start finds there, nobody types any more.)
    #[serde(skip)]
    typing: bool,
    /// The user answered in the session's terminal while it was typed: should not a key of it have gone, it isn't sent.
    #[serde(skip)]
    moot: bool,
    /// When this run found it in the file: it is looked for from then on.
    #[serde(skip)]
    found_ms: u64,
}

impl Going {
    fn new(session: &str, reply: Reply, typed: String, typed_ms: u64) -> Going {
        Going { session: session.into(), reply, typed, typed_ms, from: vec![], beside: false, back_ms: None, told_ms: None, also: None, again: false, typing: false, moot: false, found_ms: 0 }
    }

    /// It is on its way in, as far as anybody knows.
    fn goes_in(&self, now: u64) -> bool {
        self.back_ms.is_none() && self.told_ms.is_none() && now.saturating_sub(self.typed_ms.max(self.found_ms)) < GOING_IN_MS
    }

    /// The tower's own answer to `set`.
    pub(super) fn is_own_to(&self, set: &str) -> bool {
        self.reply.own && self.reply.set == set
    }

    /// The last run stopped before it knew what became of this answer in
    /// words to `set`. (The same asked since then has none.)
    pub(super) fn leaves_open(&self, set: &QuestionSet) -> bool {
        self.reply.set == set.id && !self.dialog() && self.back_ms.is_none() && self.told_ms.is_none() && set.at_ms <= self.typed_ms
    }

    /// It is being typed to `set` at this moment.
    pub(super) fn is_typed_to(&self, set: &str) -> bool {
        self.typing && self.reply.set == set
    }

    /// Its question set and what is to be said there: this answer, and the one
    /// given since. (Of a tower's own nothing is: it has the place of nothing the user typed.)
    pub(super) fn said_on(&self) -> Vec<(String, String)> {
        let own = self.reply.own;
        [Some(&self.reply.text).filter(|_| !own), self.also.as_ref()].into_iter().flatten().map(|t| (self.reply.set.clone(), t.clone())).collect()
    }

    fn card(&self) -> Option<&QuestionSet> {
        self.reply.card.as_ref().map(|c| &c.set)
    }

    pub(super) fn is_to(&self, set: &str) -> bool {
        self.reply.set == set
    }

    /// The answer given since, which wasn't typed.
    pub(super) fn also(&self) -> Option<&str> {
        self.also.as_deref()
    }

    /// What stood on its card before it was given, and is with it since then. (Its card came back, so that is said by
    /// nobody else. It is in: that has the place of those.)
    pub(super) fn stood_with(&self) -> Vec<String> {
        let back = self.back_ms.is_some() && self.told_ms.is_none();
        self.card().filter(|_| back).map(|c| since_on(c, &[self.reply.text.as_str()])).unwrap_or_default()
    }

    /// Whose answer it is, as a sentence begins.
    fn whose(&self) -> &'static str {
        if self.reply.own { "The tower's own answer" } else { "Your answer" }
    }

    /// The same, to whoever gives another one.
    fn first(&self) -> &'static str {
        if self.reply.own { "The tower's own answer" } else { "Your first answer" }
    }

    fn who(&self) -> &str {
        if self.reply.name.is_empty() { &self.session } else { &self.reply.name }
    }

    /// Its question is a dialog's: answered with keys.
    fn dialog(&self) -> bool {
        self.card().is_some_and(|c| c.kind != "text")
    }

    /// The very same answer (its question may have been answered again).
    fn is(&self, other: &Going) -> bool {
        self.reply.set == other.reply.set && self.typed_ms == other.typed_ms
    }

    /// Its card came back a while ago, or says that it is there: nobody looks
    /// for it but the next answer to that card.
    fn rests(&self, now: u64) -> bool {
        self.told_ms.is_some() || self.back_ms.is_some_and(|at| now.saturating_sub(at) >= LATE.as_millis() as u64)
    }

    /// What was answered, on one line.
    fn said(&self) -> String {
        crate::gist::cut_at_word(&self.reply.text.split_whitespace().collect::<Vec<_>>().join(" "), 160)
    }
}

/// The answers a file has, but those of another shape: such a one costs itself, not every card.
pub(super) fn readable<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Going>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// Where the user's answer is looked for; tests give their own.
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub(super) struct Arrivals {
    /// Where a session's transcripts end now.
    pub places: Arc<dyn Fn(&str) -> Vec<Place> + Send + Sync>,
    /// Whether the words typed into a session are in its transcript behind there. None: nobody can tell.
    pub there: Arc<dyn Fn(&str, &str, &[Place]) -> Result<Option<bool>, NoWord> + Send + Sync>,
    /// What came in behind there in place of the answer.
    pub by_hand: Arc<dyn Fn(&str, &str, &[Place]) -> Option<Hand> + Send + Sync>,
    /// What a session said last, right before an answer is typed (`last_look`).
    pub said: Arc<dyn Fn(&Look) -> Latest + Send + Sync>,
    /// Whether the call a dialog stood for was answered since then. None: it has no result yet, or nobody can tell.
    pub result: Arc<dyn Fn(&QuestionSet, u64) -> Option<bool> + Send + Sync>,
    /// Reads a session's dialog again.
    pub look: Arc<dyn Fn(&Asks, &str) + Send + Sync>,
    pub within: Duration,
    pub late: Duration,
    pub read: Duration,
    /// How long a look that failed is made again while the user waits for it.
    pub insist: Duration,
    /// A card is opened for the user's other answer, or is over with the first: one whole after the other.
    pub settles: Arc<Mutex<()>>,
}

impl Default for Arrivals {
    fn default() -> Arrivals {
        let settles = Arc::default();
        if cfg!(test) {
            return Arrivals {
                settles,
                places: Arc::new(|_: &str| vec![]),
                there: Arc::new(|_: &str, _: &str, _: &[Place]| Ok(Some(true))),
                by_hand: Arc::new(|_: &str, _: &str, _: &[Place]| None),
                said: Arc::new(|look: &Look| Latest::Said(questions::message_of(look.asked).into())),
                result: Arc::new(|_: &QuestionSet, _: u64| None),
                look: Arc::new(|_: &Asks, _: &str| {}),
                within: Duration::ZERO,
                late: Duration::ZERO,
                read: READ,
                insist: arrived::INSIST,
            };
        }
        Arrivals {
            settles,
            places: Arc::new(arrived::places),
            there: Arc::new(arrived::arrived_behind),
            by_hand: Arc::new(arrived::by_hand),
            said: Arc::new(latest),
            result: Arc::new(|set: &QuestionSet, since: u64| {
                let path = withdrawn::transcript(&set.session, &Value::Null)?;
                match set.kind.as_str() {
                    // (A no is one that arrived, too: only Claude Code's own refusal isn't an answer.)
                    "claude-permission" if !set.command.is_empty() => crate::calls::refused(&path, &set.command, since).map(|refused| !refused),
                    "claude-ask" => crate::calls::answered(&path, since),
                    _ => None,
                }
            }),
            look: Arc::new(|me: &Asks, address: &str| {
                me.refresh(address);
            }),
            within: arrived::WITHIN,
            late: LATE,
            read: READ,
            insist: arrived::INSIST,
        }
    }
}

/// How an answer counts as in its session.
#[derive(Debug, Clone, Copy, PartialEq)]
enum In {
    There,
    /// Behind what stood in the input box already.
    Behind,
    /// Nobody can tell.
    Untold,
}

/// What becomes of the card whose answer is there.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Now {
    /// That was seen before.
    Done,
    /// It is over.
    In,
    /// It is open, for another answer the user gave since.
    Open,
}

impl In {
    fn of(said: Option<bool>) -> In {
        if said.is_some() { In::There } else { In::Untold }
    }
}

/// What became of an answer that was to be typed (`Asks::type_in`, `type_own`).
#[derive(Debug)]
pub(super) enum Went {
    /// It was typed. The user's is looked for next.
    In(Option<Going>),
    /// Not a key of it went: it waits, as for a session at work (`back_to_wait`).
    Waits,
    /// Not typed, and nothing more is to be done: it is answered.
    Not,
}

/// Not a key of an answer went, by the error it came to: a side question's panel is open there (from a phone nobody
/// can close it), its session began to work, or to be restarted, just then, somebody else is at its terminal, or what its
/// last turn said isn't known for a moment. (Never of one that was typed once: `until_in`.)
fn not_a_key(e: &anyhow::Error) -> bool {
    e.is::<crate::daemon::aside::InTheWay>() || e.is::<AtWork>() || e.is::<crate::hc::NotFree>() || e.is::<NotYet>()
}

/// What the user answered since, which stood on a card only, as its question is over.
pub(super) struct Left {
    set: String,
    session: String,
    name: String,
    words: Vec<String>,
}

impl Left {
    /// What stands so on the card `over` (`since_on`), and those noted beside its first answer (`also`), without those
    /// that were told already (`but`).
    pub(super) fn of(over: &QuestionSet, also: Vec<String>, but: &[&str]) -> Option<Left> {
        let words = each_once(since_on(over, but).into_iter().chain(also), but);
        let (set, session, name) = (over.id.clone(), over.session.clone(), over.name.clone());
        (!words.is_empty()).then_some(Left { set, session, name, words })
    }
}

impl Reply {
    /// For the note that this answer of the user's isn't in, and its question over: what they had answered since on its
    /// card before they gave this one, which had the place of it (but `also`, which that note has).
    pub(super) fn stood_before(&self, also: Option<&str>) -> String {
        let but: Vec<&str> = [Some(self.text.as_str()), also].into_iter().flatten().collect();
        let before = self.card.as_ref().map(|c| since_on(&c.set, &but)).unwrap_or_default();
        before.iter().map(|w| format!("\n\nOn its card before that: \"{}\"", w.trim())).collect()
    }

    /// `stood` (`Inner::stands_on`) is on the card that this answer keeps: said with it when it isn't in.
    pub(super) fn has_the_place_of(&mut self, stood: &[String]) {
        let Some(card) = self.card.as_mut().filter(|c| c.set.kind == "text" && c.set.tabs.len() == 1) else { return };
        for w in stood {
            if !since_on(&card.set, &[]).iter().any(|s| same_answer(s, w)) {
                stands_since(&mut card.set, w);
            }
        }
    }
}

impl Inner {
    /// What the user answered to the question `id` since their first answer, and nobody sent: on its card, or still with
    /// that answer (a moment before the card has it, or as the card offers those words anyway).
    fn stands_on(&self, id: &str) -> Vec<String> {
        let on_it = self.sets.iter().find(|s| s.id == id).map(|s| since_on(s, &[])).unwrap_or_default();
        let first = self.going.iter().find(|g| g.reply.set == id);
        let with_it = first.into_iter().flat_map(|g| g.stood_with().into_iter().chain(g.also.clone()));
        each_once(on_it.into_iter().chain(self.beside.get(id).cloned().unwrap_or_default()).chain(with_it), &[])
    }

    /// An answer is typed into `address` this moment, or isn't known to be in yet.
    pub(super) fn goes_into(&self, address: &str, now: u64) -> bool {
        self.going.iter().any(|g| g.session == address && (g.typing || g.goes_in(now)))
    }

    /// The answer that waits for `address`, or that waited and is typed this moment.
    pub(super) fn on_its_way(&self, address: &str) -> Option<Reply> {
        let typed = || self.going.iter().find(|g| g.session == address && g.typing && !g.beside).map(|g| &g.reply);
        self.replies.get(address).or_else(typed).cloned()
    }

    /// The question `over` is over by itself (as it stood until then): what the user answered since, which stood on its
    /// card only. (Dismissed, or answered since and that is in: that is their newer word. One that is on its way still
    /// has the place of it, `words_back`.)
    pub(super) fn left_on(&mut self, over: &QuestionSet) -> Option<Left> {
        let g = self.going.iter_mut().find(|g| g.reply.set == over.id);
        if over.state.answered_here() || g.as_ref().is_some_and(|g| g.back_ms.is_none() && g.told_ms.is_none()) {
            return None;
        }
        let mut also: Vec<String> = g.map(|g| g.stood_with().into_iter().chain(g.also.take()).collect()).unwrap_or_default();
        also.extend(self.beside.remove(&over.id).unwrap_or_default());
        Left::of(over, also, &[])
    }

    /// The user answered in the terminal of `address` what `r` is to answer, which is typed this moment. False: it isn't.
    pub(super) fn is_moot(&mut self, address: &str, r: &Reply) -> bool {
        let typed = self.going.iter_mut().find(|g| g.session == address && g.typing && g.reply.set == r.set && g.reply.at_ms == r.at_ms);
        typed.map(|g| g.moot = true).is_some()
    }
}

impl Asks {
    /// The user's answer `text` to `set` is the one that goes in now: `take`
    /// it, in the same moment as it is seen that no other does. Some: the very
    /// same one goes in already, and is answered with that. An error when
    /// another one does, or the card was answered meanwhile (`waited`: its
    /// card says so since this very answer was given).
    ///
    /// Another one isn't typed, whatever becomes of the first (`FirstThere`):
    /// its words wait with that, and stand on the card as soon as it is known.
    /// `take` has what stood there by then (`Reply::has_the_place_of`): `set`
    /// may have been read before that.
    pub(super) fn the_one(&self, set: &QuestionSet, text: &str, waited: bool, take: impl FnOnce(&mut Inner, &[String])) -> Result<Option<QuestionSet>> {
        let now = crate::history::now_ms();
        let first = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (The tower's own: over in a moment, one way or the other.)
            if i.going.iter().any(|g| g.reply.own && g.reply.set == set.id && g.goes_in(now)) {
                return Err(anyhow::Error::new(Refused::AlreadyGoingIn).context(set.id.clone()));
            }
            let Some(g) = i.going.iter_mut().find(|g| g.reply.set == set.id && g.goes_in(now)) else {
                let gone = || i.past.iter().rev().find(|p| p.id == set.id).is_some_and(|p| p.state.phase == Phase::Closed { why: CloseWhy::AnsweredHere });
                if !waited && i.sets.iter().find(|s| s.id == set.id).map_or_else(gone, |s| s.state.answered_here()) {
                    bail!(Late(format!("already answered: {} is answered already", set.id)));
                }
                let stood = i.stands_on(&set.id);
                i.beside.remove(&set.id);
                take(&mut i, &stood);
                return Ok(None);
            };
            g.also = Some(text.to_string()).filter(|t| words(t) != words(&g.reply.text));
            g.again = true;
            g.clone()
        };
        self.save();
        if first.also.is_none() {
            return Ok(Some(answered(set, &first.reply.text)));
        }
        bail!(FirstThere(format!("{FIRST} is still on its way into {}: “{}”{} Your new one comes back on the card; if it doesn't, say it again.", first.who(), first.said(), stop(&first.said()))))
    }

    /// Whether the user answered `set`, wherever that answer is: no tower
    /// answers it then. (Nor when a tower's own may be in there, its card open.)
    pub(super) fn users_by_now(&self, set: &QuestionSet) -> bool {
        set.answered_once || self.going(&set.id).is_some_and(|g| !g.reply.own || g.back_ms.is_some())
    }

    /// The first answer to `set` is there, and its card open for the other one the user gave.
    pub fn waits_for_another(&self, set: &str) -> bool {
        // (Not open: it has the other one by now.)
        self.going(set).is_some_and(|g| g.told_ms.is_some()) && self.get(set).is_some_and(|s| s.state.phase == Phase::Open)
    }

    /// Not a key of the answer `g` went (`not_a_key`): it waits for that, as one behind a turn does, taken out of
    /// what goes in and put into what waits in one step. Its question is looked at once more in that step (but for
    /// one that `waited` already, whose card says since then that it is answered): to find a panel there takes a
    /// while, and a session that began to work just then mostly did so on the user's answer in its terminal. The one
    /// given meanwhile counts, and this one comes too late. None: another one was given on its card, in other words;
    /// it is a lost one then, and the card has both.
    fn back_to_wait(&self, g: &Going, waited: bool, turn: Option<u64>) -> Result<Option<Went>> {
        let who = if g.reply.name.is_empty() { &g.session } else { &g.reply.name };
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(at) = i.going.iter().position(|o| o.is(g)) else { return Ok(Some(Went::Not)) };
        if i.going[at].also.is_some() {
            return Ok(None);
        }
        let moot = i.going.remove(at).moot;
        let mut over = None;
        let late = if waited {
            None
        } else if let Some(s) = i.sets.iter_mut().find(|s| s.id == g.reply.set) {
            // (On its card in the same step: from here on no other answer passes.)
            card::apply(s, &Ev::Reply { queued: true }).err().map(|e| match e {
                Refused::AnsweredAlready => anyhow::Error::new(Late(format!("already answered: {} is answered already", s.id))),
                e => anyhow::Error::new(e).context(s.id.clone()),
            })
        } else {
            i.past.iter().rev().find(|p| p.id == g.reply.set).and_then(|p| match &p.state.phase {
                Phase::Closed { why: why @ CloseWhy::AnsweredHere } => Some(anyhow::Error::new(Late(why.late(&g.reply.set, who)))),
                Phase::Closed { why } => {
                    over = Some(NotAsked::Over { id: g.reply.set.clone(), who: who.clone(), why: why.clone() });
                    None
                }
                _ => None,
            })
        };
        // (One waits for a session at a time: the answer that was given last. The other goes back, if it is to another question.)
        let mut other = None;
        if late.is_none() && over.is_none() && !moot {
            let mut goes = Reply { turn: g.reply.turn.max(turn), ..g.reply.clone() };
            if let Some(o) = i.replies.remove(&g.session) {
                let (last, first) = if o.at_ms > goes.at_ms { (o, goes) } else { (goes, o) };
                other = Some(first).filter(|f| f.set != last.set);
                goes = last;
            }
            i.replies.insert(g.session.clone(), goes);
        }
        drop(i);
        self.save();
        self.refresh_waiting();
        if let Some(e) = late {
            return Err(e);
        }
        if let Some(no) = over {
            return Err(self.not_sent(&g.session, &g.reply, &no));
        }
        if moot {
            self.answered_in_its_terminal(&g.session, &g.reply);
            return Ok(Some(Went::Not));
        }
        if let Some(old) = other {
            self.not_in(&g.session, &old, "an answer to its next question took its place");
        }
        Ok(Some(Went::Waits))
    }

    /// For the tests of what waits for an answer: one was typed into `address` a moment ago, and is looked for.
    #[cfg(test)]
    pub fn goes_in_test(&self, address: &str) {
        let (now, set) = (crate::history::now_ms(), QuestionSet { id: "q-goes-in".into(), session: address.into(), ..Default::default() });
        self.keep_going(Going::new(address, Reply::to(&set, "Yes.", None, &SessionStatus::Idle, true, now), "Yes.".into(), now));
    }

    /// The same: one that waited for `address` was taken out to be typed, and isn't noted as going in yet.
    #[cfg(test)]
    pub fn taken_out_test(&self, address: &str) {
        let (now, set) = (crate::history::now_ms(), QuestionSet { id: "q-taken-out".into(), session: address.into(), ..Default::default() });
        let r = Reply::to(&set, "Yes.", None, &SessionStatus::Idle, true, now);
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).taken.insert(address.into(), r);
    }

    /// Types `typed` into `address`, unless a restart of it on an update began since that was looked at. (Each says
    /// first what it does and looks for the other then: the restart for an answer on its way, this for a restart.)
    /// What it answers is looked at right before the keys (`last_look`): when other words stand there last, it is
    /// typed with its question's name, as one that waited is. (Noted so before its first key: `g` is looked for by what
    /// was typed.)
    fn types_in(&self, g: &mut Going, typed: &str, waited: bool) -> Result<()> {
        if crate::daemon::restart::holds(&g.session) {
            return Err(AtWork(g.session.clone()).into());
        }
        let named = g.reply.words();
        let types = |g: &Going, typed: &str| (self.types)(&g.session, typed, &|row: &Value| self.still_asked(&g.session, &g.reply, waited, typed == named, row));
        match types(g, typed) {
            Err(e) if e.is::<Bare>() => {
                g.typed = questions::clean_text(&named);
                if let Some(o) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.iter_mut().find(|o| o.is(g)) {
                    o.typed.clone_from(&g.typed);
                }
                self.save();
                types(g, &named)
            }
            went => went,
        }
    }

    /// Types the user's answer `r` into its session (`typed`: its words
    /// there; `t`: its terminal; `waited`: for its session's turn to end).
    /// It is looked for next (`look_first`), once its card says that it is
    /// answered.
    ///
    /// An answer that was typed and not taken (`NotStarted`) is a lost one
    /// like any other: it may come late.
    pub(super) fn type_in(&self, address: &str, mut r: Reply, typed: String, t: Option<&Value>, waited: bool) -> Result<Went> {
        let turn = std::mem::replace(&mut r.turn, t.and_then(turn_of));
        let (card, text) = (r.card.clone().map(|c| c.into_set()), r.text.clone());
        let mut g = Going::new(address, r, questions::clean_text(&typed), crate::history::now_ms());
        (g.from, g.beside) = ((self.arrivals.places)(address), !waited);
        let mut this = Going { typing: true, ..g.clone() };
        let set = card.unwrap_or_else(|| QuestionSet { id: g.reply.set.clone(), ..Default::default() });
        // (One that waited is in one of the two at any moment: what waits, or what goes in.)
        let noted = |i: &mut Inner, stood: &[String]| {
            if waited {
                i.taken.remove(&this.session);
            }
            this.reply.has_the_place_of(stood);
            g.reply.card.clone_from(&this.reply.card);
            keep(i, this);
        };
        let one = self.the_one(&set, &text, waited, noted);
        if waited && !matches!(one, Ok(None)) {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).taken.remove(address);
        }
        self.save();
        if one?.is_some() {
            return Ok(Went::Not);
        }
        let went = self.types_in(&mut g, &typed, waited);
        self.is_typed(&g);
        let Err(e) = went else { return Ok(Went::In(Some(g))) };
        if let Some(no) = e.downcast_ref::<NotAsked>() {
            return self.not_asked(&g, no, waited);
        }
        if not_a_key(&e)
            && let Some(went) = self.back_to_wait(&g, waited, turn)?
        {
            eprintln!("[questions] {address}: the answer to {} isn't typed yet: {e:#}", g.reply.set);
            return Ok(went);
        }
        let not_taken = e.is::<NotStarted>();
        // (An error may come after the text went in: then it is no lost one, and typed again it would be there twice.)
        if self.is_there(&g) == Ok(Some(true)) || not_taken && (self.arrivals.by_hand)(address, &g.typed, &g.from) == Some(Hand::Behind) {
            return Ok(Went::In(Some(g)));
        }
        // (One that waited: nobody sits there to read what went wrong. And one that was given again
        // meanwhile, in the same words or in others: whoever did so reads no error.)
        // (Seen and taken away in one step: one given in between was promised its place on the card.)
        let lost = |again: bool| not_taken || waited || again;
        if self.takes_going_if(&g, |k| !lost(k.again) || g.reply.card.is_none()) {
            // (Its question is over by now: whoever gave this one reads the error, and what stood on the card goes back.)
            if let Some(card) = g.card().filter(|c| self.get(&c.id).is_none())
                && let Some(left) = Left::of(card, vec![], &[&g.reply.text])
            {
                self.newer_back(&left, "its question is over");
            }
            return Err(e);
        }
        eprintln!("[questions] {address}: the answer to {} isn't in: {e:#}", g.reply.set);
        if self.not_there(&g) {
            self.look_for(&g, None);
        }
        // (The user has heard by now, unless it is there: whoever reads this says it no more, `heard`.)
        if waited { Ok(Went::Not) } else { Err(if not_taken { e } else { anyhow::anyhow!("{e:#} {TOLD}") }) }
    }

    /// Types the tower's own answer `r`, kept in the file from before the
    /// first key. False: another answer is on its way in, and nothing was
    /// typed. Once it is written down that it went in, `own_is_in`.
    pub(super) fn type_own(&self, address: &str, r: Reply, typed: &str) -> Result<Went> {
        let mut g = Going::new(address, r, questions::clean_text(typed), crate::history::now_ms());
        (g.from, g.typing) = ((self.arrivals.places)(address), true);
        let (free, waited) = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (Another answer went in while Herdr was asked. One that waited is its card's answer itself.)
            // (By its time: another one may be there that is only being told that it can't go in, `due_reply`.)
            let this = |w: &Reply| w.set == g.reply.set && w.at_ms == g.reply.at_ms;
            let waited = i.taken.values().any(this);
            let gone = || i.past.iter().rev().find(|p| p.id == g.reply.set).is_some_and(|p| p.state.phase == Phase::Closed { why: CloseWhy::AnsweredHere });
            let answered = !waited && i.sets.iter().find(|s| s.id == g.reply.set).map_or_else(gone, |s| s.state.answered_here());
            // (One that waited waits no more, whether it goes in or not.)
            i.taken.retain(|_, w| !this(w));
            let free = !answered && !i.going.iter().any(|o| o.reply.set == g.reply.set && o.goes_in(g.typed_ms));
            if free {
                keep(&mut i, g.clone());
            }
            (free, waited)
        };
        self.save();
        if !free {
            return Ok(Went::Not);
        }
        let Err(e) = self.types_in(&mut g, typed, waited) else { return Ok(Went::In(None)) };
        if not_a_key(&e)
            && let Some(went) = self.back_to_wait(&g, waited, None)?
        {
            eprintln!("[questions] {address}: the tower's own answer to {} isn't typed yet: {e:#}", g.reply.set);
            return Ok(went);
        }
        let moot = self.take_going(&g).is_some_and(|kept| kept.moot);
        // (Its question is over, or another one stands there: nothing for the user. One that can't be read is theirs.)
        match e.downcast_ref::<NotAsked>() {
            // (What the user typed in its terminal answers the same as this one, which waited: noted, and not said.)
            Some(_) if moot && waited => {
                self.answered_in_its_terminal(address, &g.reply);
                Ok(Went::Not)
            }
            Some(no) if !waited && !matches!(no, NotAsked::Unread { .. }) => Err(Late(no.to_string()).into()),
            _ => Err(e),
        }
    }

    /// Not a key of the user's answer `g` went, as its question isn't the last one any more, or nobody can tell (`no`,
    /// `last_look`): they have their words back, in a note, or on the card when that is still to be answered. Nobody
    /// reads that it is answered.
    fn not_asked(&self, g: &Going, no: &NotAsked, waited: bool) -> Result<Went> {
        let kept = self.takes_going(g);
        match &kept {
            // (What they typed in its terminal answers the same as the one that waited: that is noted, and not said.)
            Some(kept) if kept.moot && waited => self.answered_in_its_terminal(&g.session, &g.reply),
            Some(kept) if matches!(no, NotAsked::Unread { .. }) => {
                let what = "wasn't typed: what it said last can't be read, so nobody can tell whether it still asks this";
                let why = format!("{} wasn't typed, as what the session said last can't be read: \"{}\"", g.whose(), g.said());
                self.card_back(kept, kept.also.as_deref(), crate::history::now_ms(), &why, what, Reopened::Lost);
            }
            Some(kept) => self.words_back(kept, no.what(), &no.why()),
            None => {}
        }
        self.save();
        if waited { Ok(Went::Not) } else { Err(anyhow::anyhow!("{no} {TOLD}")) }
    }

    /// The answer `r` can't be sent, for `no`: what whoever gave it reads. The user has their words back in a note.
    pub(super) fn not_sent(&self, address: &str, r: &Reply, no: &NotAsked) -> anyhow::Error {
        if r.own {
            return Late(no.to_string()).into();
        }
        self.words_back(&Going::new(address, r.clone(), String::new(), crate::history::now_ms()), no.what(), &no.why());
        anyhow::anyhow!("{no} {TOLD}")
    }

    /// The typing of `g` is over, whatever came of it.
    fn is_typed(&self, g: &Going) {
        if let Some(o) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.iter_mut().find(|o| o.is(g)) {
            o.typing = false;
        }
    }

    /// The answer `g` was typed, and its card says so: is it there already? Else it is looked for.
    pub(super) fn look_first(&self, g: &Going) {
        match self.is_there(g) {
            Err(NoWord) => self.look_for(g, None),
            Ok(Some(false)) => self.look_for(g, Some(false)),
            Ok(said) => {
                self.is_in(g, In::of(said), None);
            }
        }
    }

    /// The user's answer to a dialog went in with keys (`text`: in words):
    /// its result is looked for.
    pub(super) fn keyed_in(&self, set: &QuestionSet, text: &str, since_ms: u64) {
        // (As its card has it, with its answers.)
        let card = self.get(&set.id);
        let reply = Reply::to(card.as_ref().unwrap_or(set), text, None, &SessionStatus::Blocked, true, since_ms);
        let g = Going::new(&set.session, reply, String::new(), since_ms);
        self.keep_going(g.clone());
        self.look_for(&g, None);
    }

    fn keep_going(&self, g: Going) {
        keep(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()), g);
        self.save();
    }

    fn going(&self, set: &str) -> Option<Going> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.iter().find(|g| g.reply.set == set).cloned()
    }

    /// Whether the answer `g` is in its session's transcript. None: nobody can tell.
    fn is_there(&self, g: &Going) -> Result<Option<bool>, NoWord> {
        (self.arrivals.there)(&g.session, &g.typed, &g.from)
    }

    /// `is_there`, for as long as one may take. A look that fails says
    /// nothing: the last one that worked counts (`last`: before these; none: nobody can tell).
    fn wait_for(&self, g: &Going, mut last: Option<bool>) -> Option<bool> {
        let from = Instant::now();
        loop {
            match self.is_there(g) {
                Ok(Some(false)) => last = Some(false),
                Ok(said) => return said,
                Err(NoWord) => {}
            }
            if from.elapsed() >= self.arrivals.within {
                return last;
            }
            std::thread::sleep(pause(from.elapsed()));
        }
    }

    /// `g` is looked for no longer: as it was kept. None: it wasn't any more.
    fn take_going(&self, g: &Going) -> Option<Going> {
        let gone = self.takes_going(g);
        if gone.is_some() {
            self.save();
        }
        gone
    }

    /// `g` is looked for no longer, if it is still so (`when`) in that step: whether it was.
    fn takes_going_if(&self, g: &Going, when: impl Fn(&Going) -> bool) -> bool {
        let gone = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match i.going.iter().position(|o| o.is(g) && o.told_ms.is_none()) {
                Some(at) if when(&i.going[at]) => {
                    i.going.remove(at);
                    true
                }
                Some(_) => return false,
                // (Not kept any more: what `lost` says of one nobody gave again.)
                None => return when(g),
            }
        };
        self.save();
        gone
    }

    /// `take_going`, still in the file: a stop before the user has heard of it looks for it again.
    fn takes_going(&self, g: &Going) -> Option<Going> {
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let at = i.going.iter().position(|o| o.is(g) && o.told_ms.is_none())?;
        Some(i.going.remove(at))
    }

    /// The answer `g` counts as there: it is looked for no longer, and kept
    /// only when its card stays open for another answer and says so (`told`:
    /// since when, or one was given while it went in). None: that was done.
    fn counts_as_there(&self, g: &Going, told: Option<u64>) -> Option<Going> {
        let now = crate::history::now_ms();
        let was = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let at = i.going.iter().position(|o| o.is(g) && o.told_ms.is_none())?;
            let told = told.or(i.going[at].also.as_ref().map(|_| now));
            if told.is_some() {
                (i.going[at].told_ms, i.going[at].back_ms) = (told, i.going[at].back_ms.or(told));
                i.going[at].clone()
            } else {
                i.going.remove(at)
            }
        };
        self.save();
        Some(was)
    }

    /// `g` is looked for no longer: its card is over, or its next answer comes now. That one has what they answered
    /// beside `g` (`Inner::stands_on`).
    fn drop_going(&self, g: &Going) {
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = i.going.iter().position(|o| o.is(g)) {
                let gone = i.going.remove(at);
                let open: Vec<String> = i.sets.iter().map(|s| s.id.clone()).collect();
                i.beside.retain(|id, _| open.contains(id));
                let with_it = gone.stood_with().into_iter().chain(gone.also).collect();
                i.beside.insert(gone.reply.set, with_it);
            }
        }
        self.save();
    }

    /// The answer `g` counts as in its session (`how`): the turn it starts is
    /// on the user's word, and their words are a request there from now on.
    /// Never before: a turn about something else would tick that off as it
    /// ends. `told`: its card stays open and says so since then.
    fn is_in(&self, g: &Going, how: In, told: Option<u64>) -> Now {
        let Some(was) = self.counts_as_there(g, told) else { return Now::Done };
        if !g.reply.own {
            crate::daemon::sessions::registry().given(&g.session, None, g.reply.turn);
        }
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).replied(&g.reply.set);
        if let Some(words) = &g.reply.request {
            (self.requested)(&g.session, words, g.typed_ms);
        }
        if g.beside && let (Some(d), Some(card)) = (self.decisions.get(), g.card()) {
            d.answered_its_question(&g.session, &g.reply.name, &asked_line(card), &g.reply.text);
        }
        match how {
            In::There => {}
            In::Behind => self.note_going(g, "delivered", &format!("The answer to {} went in behind what stood in its input box: \"{}\"", g.who(), g.said())),
            In::Untold => self.note_going(g, "unsure", &format!("Whether the answer to {} reached it can't be told there: \"{}\"", g.who(), g.said())),
        }
        match (was.also, was.told_ms) {
            (Some(new), Some(now)) => {
                self.first_is_there(g, &new, how, now);
                Now::Open
            }
            _ => Now::In,
        }
    }

    /// The card of `g` is open for the answer `new`, and says that the first is there.
    fn first_is_there(&self, g: &Going, new: &str, how: In, now: u64) {
        let id = &g.reply.set;
        let (said, who) = (g.said(), g.who());
        let end = stop(&said);
        let new_one = "Your new one isn't in: send it again if it should go in too.";
        let why = match how {
            In::Untold => format!("{} was typed into {who}, and nobody can tell there whether it arrived: \"{said}\"{end} {new_one} Typed", g.first()),
            _ => format!("{} reached {who} after all: \"{said}\"{end} {new_one} Seen", g.first()),
        };
        let more = |s: &mut QuestionSet| {
            s.answered_once = true;
            offer_again(s, new, SINCE);
        };
        let _one = self.arrivals.settles.lock().unwrap_or_else(|e| e.into_inner());
        let open = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (Not kept any more: they gave the first once more by now, and with that it is over.)
            if !i.going.iter().any(|k| k.is(g)) {
                return;
            }
            i.open_again(id, g.reply.card.clone(), true, Some(now), &more)
        };
        self.shown_again(id, open.as_ref(), &why, Some(now), Reopened::Another);
        self.note_going(g, "delivered", &format!("The answer to {who} is in; its card stays open, as the user has another answer: \"{said}\""));
    }

    /// A line in the record about the answer `g`. Nothing is said.
    fn note_going(&self, g: &Going, status: &str, text: &str) {
        self.note_words(&g.reply.set, &g.session, &g.reply.name, status, text);
    }

    fn note_words(&self, set: &str, session: &str, name: &str, status: &str, text: &str) {
        eprintln!("[questions] {set} ({session}): {text}");
        (self.record)(crate::history::Entry {
            kind: "queue".into(),
            session: Some(session.into()),
            name: Some(name.to_string()).filter(|n| !n.is_empty()),
            status: Some(status.into()),
            text: text.into(),
            record: true,
            ..Default::default()
        });
    }

    /// Looks for the answer `g` until it is there, for as long as one may
    /// take; what then becomes of it (the head of this file). `last`: what a
    /// look before these said. For `g` alone: the next answer to its question
    /// has a look of its own, once it is typed.
    pub(super) fn look_for(&self, g: &Going, last: Option<bool>) {
        self.looks_for(g, last, false);
    }

    /// `look_for`. `stopped`: the last run typed it, and stopped before it knew.
    fn looks_for(&self, g: &Going, last: Option<bool>, stopped: bool) {
        let (me, one) = (self.clone(), g.clone());
        std::thread::spawn(move || {
            let set = one.reply.set.clone();
            let Some(g) = me.going(&set).filter(|now| now.is(&one)) else { return };
            if g.dialog() {
                return me.look_at_dialog(&g);
            }
            let open = g.back_ms.is_some()
                || match me.wait_for(&g, last) {
                    Some(false) => me.not_there(&g),
                    None if stopped => me.may_be_there(&g),
                    said => {
                        me.came(&g, In::of(said));
                        false
                    }
                };
            if open {
                me.look_late(&g);
            } else if stopped {
                me.nobodys(&set);
            }
        });
    }

    /// `g` counts as in (`how`) after its card said that it was answered: the
    /// card goes, also one a restart left there. (A tower that stopped as it
    /// typed left it open: that one goes when `g` is there. The same question
    /// asked since then is another.)
    fn came(&self, g: &Going, how: In) {
        if self.is_in(g, how, None) == Now::Open {
            return;
        }
        if how != In::Untold && self.get(&g.reply.set).is_some_and(|s| !s.state.answered_here() && s.at_ms <= g.typed_ms) {
            return self.over_with(g);
        }
        self.close_where(&g.session, |s| s.id == g.reply.set && s.state.answered_here(), |_| CloseWhy::AnsweredHere, true);
    }

    /// The session at `address` is over. (Herdr saying nothing is no word on it.)
    fn has_ended(&self, address: &str) -> bool {
        arrived::insist(|| arrived::over(&(self.finds)(address)), self.arrivals.insist) == Ok(true)
    }

    /// The answer `g` isn't there as it was typed: its card is open again
    /// (true), unless it is there behind other words, or its question is over
    /// for another reason. Then no card says so, and the user has their words back.
    fn not_there(&self, g: &Going) -> bool {
        self.opens_again(g, true)
    }

    /// The last run stopped as it typed `g`, and nobody can tell whether it
    /// is there: its card is open and says so (true). Its question is over for
    /// another reason: it counts as there, as ever.
    fn may_be_there(&self, g: &Going) -> bool {
        self.opens_again(g, false)
    }

    /// `sure`: it isn't there; else nobody can tell.
    fn opens_again(&self, g: &Going, sure: bool) -> bool {
        let id = &g.reply.set;
        let hand = (self.arrivals.by_hand)(&g.session, &g.typed, &g.from);
        if hand == Some(Hand::Behind) {
            self.came(g, In::Behind);
            return false;
        }
        let asks_else = || self.list().iter().any(|s| s.session == g.session && s.kind == "text" && s.id != *id);
        // (In the record's words, and in those the user reads.)
        let over = if self.has_ended(&g.session) {
            Some(("the session has ended", ENDED))
        } else if hand == Some(Hand::Theirs) {
            Some(("the user typed there themselves", "you typed something else there meanwhile"))
        } else if asks_else() {
            Some(("the session asks something else by now", "it asks something else by now"))
        } else {
            None
        };
        if over.is_some() && !sure {
            self.came(g, In::Untold);
            return false;
        }
        if let Some((what, why)) = over {
            let Some(kept) = self.takes_going(g) else { return false };
            self.words_back(&kept, what, why);
            self.save();
            return false;
        }
        let now = crate::history::now_ms();
        let also = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (Answered again meanwhile, or over: nothing to bring back.)
            let Some(kept) = i.going.iter_mut().find(|k| k.is(g)) else { return false };
            kept.back_ms = Some(now);
            // (It stays noted: only the card has it now, `left_on`.)
            kept.also.clone()
        };
        let (why, what) = if sure {
            ("didn't reach the session", "didn't reach it")
        } else {
            ("may have gone in already, the tower stopped while it typed it. Look there before you answer again", "may have gone in already, the tower stopped while it typed it: look there before you answer again")
        };
        let how = if sure { Reopened::Lost } else { Reopened::Untold };
        self.card_back(g, also.as_deref(), now, &format!("{} {why}: \"{}\"", g.whose(), g.said()), what, how);
        true
    }

    /// What was looked for at a start settled nothing of the question `set` (it was asked anew
    /// meanwhile, say), and whoever decided it is gone: open still, it is the user's.
    fn nobodys(&self, set: &str) {
        if self.get(set).is_some_and(|s| s.state.phase == Phase::Open && s.state.decision != Decision::Escalated) {
            self.escalate(set, "the tower restarted before it could answer it");
        }
    }

    /// No card says that the answer `g` is lost, as its question is over
    /// (`what` for the record; `why`, of its session): the user has their
    /// words back, those they gave since, which were to stand on that card,
    /// and those they typed on it before, which this answer had the place of.
    /// (A tower its own, which has the place of nothing they typed.)
    fn words_back(&self, g: &Going, what: &str, why: &str) {
        self.note_going(g, "not-sent", &format!("The answer to {} didn't reach it, and its question is over ({what}): \"{}\"", g.who(), g.said()));
        if g.reply.own {
            return self.not_in(&g.session, &g.reply, if why == ENDED { ENDED } else { WENT_ON });
        }
        self.other_not_in(&g.reply.set, &format!("that one didn't reach {} either", g.who()));
        let since = g.also.as_ref().map(|new| format!("\n\nAnd since then: \"{}\"", new.trim())).unwrap_or_default();
        let before = g.reply.stood_before(g.also.as_deref());
        self.tell(&g.session, &format!("Your reply to {} didn't go in: {why}.\n\nYou wrote: \"{}\"{since}{before}", g.who(), g.reply.text.trim()));
    }

    /// The card that had the user's newer answer (`Inner::left_on`) went with its question (`why`): they have it back.
    pub(super) fn newer_back(&self, left: &Left, why: &str) {
        let who = if left.name.is_empty() { &left.session } else { &left.name };
        let words = left.words.iter().map(|w| format!("\"{}\"", w.trim())).collect::<Vec<_>>().join("\n\nAnd: ");
        let short = crate::gist::cut_at_word(words.trim_matches('"'), 160);
        self.note_words(&left.set, &left.session, &left.name, "not-sent", &format!("The newer answer to {who} stood on its card, and that question is over ({why}): \"{short}\""));
        self.tell(&left.session, &format!("Your new answer to {who} didn't go in: {why}.\n\nYou wrote: {words}"));
    }

    /// The card of the answer `g` is open again and says `why`; the user is
    /// told once (`what` became of the answer), on their phone too: they
    /// can't know. `also`: what they answered since. `how`: lost, or nobody can tell.
    fn card_back(&self, g: &Going, also: Option<&str>, now: u64, why: &str, what: &str, how: Reopened) {
        let id = &g.reply.set;
        if g.reply.own {
            return self.own_card_back(g, now, why, what);
        }
        let more = |s: &mut QuestionSet| {
            s.answered_once = true;
            offer_again(s, &g.reply.text, HAD);
            offer_again(s, also.unwrap_or(""), SINCE);
        };
        let set = self.inner.lock().unwrap_or_else(|e| e.into_inner()).open_again(id, g.reply.card.clone(), true, Some(now), &more);
        self.shown_again(id, set.as_ref(), why, Some(now), how);
        self.note_going(g, "not-sent", &format!("The answer to {} {what}; its card is open again: \"{}\"", g.who(), g.said()));
        self.tell(&g.session, &format!("Your answer to {} {what}. Its card is open again.\n\nYour answer: \"{}\"", g.who(), g.reply.text.trim()));
    }

    /// `card_back` for the tower's own answer: its question is the user's
    /// from now on, and they are told that as of any other.
    fn own_card_back(&self, g: &Going, now: u64, why: &str, what: &str) {
        let id = &g.reply.set;
        let more = |s: &mut QuestionSet| {
            s.reason = format!("the tower's own answer {what}");
            offer_again(s, &g.reply.text, "What the tower had answered.");
        };
        let set = self.inner.lock().unwrap_or_else(|e| e.into_inner()).open_again(id, g.reply.card.clone(), true, Some(now), &more);
        self.shown_again(id, set.as_ref(), why, Some(now), Reopened::Own);
        self.note_going(g, "not-sent", &format!("The tower's own answer to {} {what}; its card is the user's: \"{}\"", g.who(), g.said()));
        if let Some(set) = &set {
            self.tell_escalated(set);
        }
    }

    /// The card of `g` still asks what that answers. (The session may have
    /// asked the same again since then: that is a question of its own.)
    fn asks_still(&self, g: &Going) -> bool {
        self.get(&g.reply.set).is_none_or(|s| s.at_ms <= g.typed_ms)
    }

    /// The answer `g`, whose card came back, is in its session after all, and how.
    fn there_late(&self, g: &Going) -> Option<In> {
        if arrived::insist(|| self.is_there(g), self.arrivals.insist) == Ok(Some(true)) {
            return Some(In::There);
        }
        ((self.arrivals.by_hand)(&g.session, &g.typed, &g.from) == Some(Hand::Behind)).then_some(In::Behind)
    }

    /// Its card is open again: the answer `g` may still come, for a while.
    /// After that it is kept for the next answer to that card
    /// (`first_answer_first`), as long as the card is open.
    fn look_late(&self, g: &Going) {
        let id = &g.reply.set;
        let from = Instant::now();
        loop {
            // (Answered again: that one is looked for now.)
            if !self.going(id).is_some_and(|now| now.is(g)) {
                return;
            }
            let last = from.elapsed() >= self.arrivals.late;
            let how = if last { self.there_late(g) } else { (self.is_there(g) == Ok(Some(true))).then_some(In::There) };
            // (Asked after the look: the session may have asked the same again meanwhile.)
            if let Some(how) = how.filter(|_| self.asks_still(g)) {
                self.came_late(g, how);
                return;
            }
            if last {
                if self.get(id).is_none() {
                    self.take_going(g);
                }
                return;
            }
            std::thread::sleep(pause(from.elapsed()));
        }
    }

    /// The words `said` started turn `turn` of the session at `address`, and
    /// count as an answer the tower typed there (`whose`): when they are those
    /// of one that never arrived, its card is over. The user says it there
    /// themselves, or it came late. (By the words: whatever is typed there a
    /// moment after the tower did counts as the tower's, too.)
    pub fn said_there(&self, whose: &crate::daemon::typed::Whose, address: &str, said: &str, turn: Option<u64>, at_ms: u64) -> bool {
        if *whose != crate::daemon::typed::Whose::Tower("reply".into()) {
            return false;
        }
        // (One that waited was typed with its question before it. As `typed` compares them: more may stand beside it.)
        let says = |g: &Going| [&g.typed, &g.reply.text].iter().any(|t| crate::daemon::typed::same_words(&words(t), &words(said)));
        let of = |g: &Going| g.session == address && g.back_ms.is_some() && g.told_ms.is_none() && says(g);
        let Some(g) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.iter().find(|g| of(g)).cloned() else { return false };
        if !self.asks_still(&g) {
            return false;
        }
        // (It is this prompt that counts from now on: its turn, its time.)
        let g = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(kept) = i.going.iter_mut().find(|k| k.is(&g)) else { return false };
            (kept.typed_ms, kept.reply.turn) = (at_ms, turn);
            kept.clone()
        };
        self.came_late(&g, In::There)
    }

    /// `g` came while its card was open again: the card is over, answered with
    /// it. A newer answer of theirs that stands on the card keeps it open.
    /// False: that was seen before.
    fn came_late(&self, g: &Going, how: In) -> bool {
        match self.is_in(g, how, None) {
            Now::Done => return false,
            Now::Open => return true,
            Now::In => {}
        }
        self.over_with(g);
        self.note_going(g, "delivered", &format!("The answer to {} reached it late; its card is closed: \"{}\"", g.who(), g.said()));
        true
    }

    /// The card of `g` is over, answered with it.
    fn over_with(&self, g: &Going) {
        let _one = self.arrivals.settles.lock().unwrap_or_else(|e| e.into_inner());
        let id = &g.reply.set;
        if let Some(d) = self.decisions.get()
            && let Some(card) = d.answered_by(id)
        {
            d.note_answer(&card, g.reply.text.trim());
        }
        self.close_where(&g.session, |s| s.id == *id, |_| CloseWhy::AnsweredHere, true);
    }

    /// Before the open card `set` is answered again, however long after: its
    /// first answer may have come after all. None: it didn't, or nobody can
    /// tell, and this one is typed.
    ///
    /// - The same answer again: it is in its session, and nothing is typed.
    ///   Its card is over, and it is answered as any other (the set, answered).
    /// - Another one: nothing is typed either, and the card stays open and says
    ///   that the first is there (`FirstThere`). Once the user can have read
    ///   that, their next answer is their word on it, and is typed.
    ///
    /// One that is on its way in still is waited for (`the_one`).
    pub(super) fn first_answer_first(&self, set: &QuestionSet, answers: &[Answer]) -> Result<Option<QuestionSet>> {
        let Some(g) = self.going(&set.id) else { return Ok(None) };
        let text = questions::compose_reply(set, answers)?;
        if g.back_ms.is_none() {
            return self.the_one(set, &text, true, |_, _| {});
        }
        let there = if g.told_ms.is_some() { Some(In::There) } else { self.there_late(&g) };
        let Some(how) = there.filter(|_| self.asks_still(&g)) else {
            self.drop_going(&g);
            return Ok(None);
        };
        if words(&text) == words(&g.reply.text) {
            // (The same once more is their newest word: another one that stood on the card is over with it,
            // and so is one the card is just being opened for, `first_is_there`.)
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.retain_mut(|k| {
                let same = k.is(&g);
                if same {
                    k.also = None;
                }
                !same || k.told_ms.is_none()
            });
            if !self.came_late(&g, how) {
                self.over_with(&g);
            }
            return Ok(Some(answered(set, &g.reply.text)));
        }
        let now = crate::history::now_ms();
        let (said, who, first) = (g.said(), g.who(), if g.reply.own { "the tower's own answer" } else { "your first answer" });
        let end = stop(&said);
        if self.is_in(&g, how, Some(now)) != Now::Done {
            self.first_is_there(&g, &text, how, now);
        }
        // (As it is now: another answer may have been first.)
        match self.going(&set.id).filter(|k| k.is(&g)).map(|k| k.told_ms) {
            Some(Some(at)) if now.saturating_sub(at) >= self.arrivals.read.as_millis() as u64 => Ok(None),
            Some(_) => bail!(FirstThere(format!("{} reached {who} after all: “{said}”{end} Your new answer is still here. Send it again if it should go in too.", if g.reply.own { OWN_FIRST } else { FIRST }))),
            None => bail!(Late(format!("already answered: {first} reached {who} after all: \"{said}\""))),
        }
    }

    /// The first answer to `set` (`words`) is there by now, and its card came back before that.
    #[cfg(test)]
    pub(in crate::daemon) fn first_came_late(&self, set: &QuestionSet, words: &str) {
        let now = crate::history::now_ms();
        let reply = Reply::to(set, words, None, &SessionStatus::Idle, true, now);
        self.keep_going(Going { back_ms: Some(now), ..Going::new(&set.session, reply, words.into(), now) });
    }

    /// What became of the answer `g` to a dialog: its call has a result, or
    /// the dialog is gone (it runs, or nobody can tell: nothing is claimed),
    /// or it still stands there and its card is open again (also when Herdr
    /// said nothing all the while: it may stand there).
    fn look_at_dialog(&self, g: &Going) {
        let (Some(card), id) = (g.card(), &g.reply.set) else { return };
        let from = Instant::now();
        let answered = loop {
            match (self.arrivals.result)(card, g.typed_ms) {
                None if from.elapsed() < self.arrivals.within => std::thread::sleep(pause(from.elapsed())),
                said => break said,
            }
        };
        let stands = || self.get(id).is_some_and(|s| s.state.phase == Phase::Answered);
        // (Answered this moment: its screen is drawn anew.)
        if answered.is_some() {
            std::thread::sleep(Duration::from_millis(3 * self.waits.screen_ms));
        }
        // (Herdr saying nothing is no word on the dialog: it is looked at again, for a while.)
        let from = Instant::now();
        let unseen = loop {
            if !stands() {
                break false;
            }
            (self.arrivals.look)(self, &g.session);
            if answered.is_some() || !self.look_due(&g.session) {
                break false;
            }
            if from.elapsed() >= self.arrivals.late {
                break true;
            }
            std::thread::sleep(pause(from.elapsed()));
        };
        if self.take_going(g).is_none() {
            return;
        }
        if answered == Some(false) {
            self.note_going(g, "not-sent", &format!("The answer to {} came too late: its dialog was over already: \"{}\"", g.who(), g.said()));
        }
        if !stands() {
            if answered == Some(false) {
                self.refused_first(g);
            }
            return;
        }
        if answered.is_none() {
            let (why, what) = if unseen {
                ("Your answer may not have gone in, Herdr doesn't say what its session shows", "may not have gone in: Herdr doesn't say what its session shows")
            } else {
                ("Your answer didn't go in, and the dialog still stands there", "didn't go in, and its dialog still stands there")
            };
            return self.card_back(g, None, crate::history::now_ms(), &format!("{why}: \"{}\"", g.said()), what, Reopened::Lost);
        }
        // That call is over, and the session asks the very same once more: a question of its own.
        self.close_where(&g.session, |s| s.id == *id, |_| CloseWhy::AnsweredHere, true);
        (self.arrivals.look)(self, &g.session);
    }

    /// Whether the answer `g` came in before its session was over. None: nobody can tell.
    fn came_before_the_end(&self, g: &Going) -> Option<bool> {
        let there = if g.dialog() { None } else { arrived::left_behind(&g.typed, &g.from) };
        there.map(|there| there || (self.arrivals.by_hand)(&g.session, &g.typed, &g.from) == Some(Hand::Behind))
    }

    /// Claude Code had refused the command by itself when the user's answer
    /// `g` came: they hear so, for they said yes to something that was not
    /// done. A plain no asks for nothing more, and of a question nobody can
    /// tell why it is over: the record has those. Nor when its session's card
    /// says it already (`withdrawn::beside`).
    fn refused_first(&self, g: &Going) {
        let Some(card) = g.card().filter(|c| c.kind == "claude-permission") else { return };
        let no = card.tabs.iter().flat_map(|t| &t.options).any(|o| questions::plain_no(o) && words(&o.label) == words(&g.reply.text));
        // (A plain no is done as they meant it, so it has the place of what they typed before.)
        if no {
            return;
        }
        self.other_not_in(&g.reply.set, "that one came too late");
        if self.list().iter().any(|s| s.session == g.session && s.kind == "text" && s.context.contains(withdrawn::BEFORE)) {
            return;
        }
        let asked = crate::gist::cut_at_word(&card.title.split_whitespace().collect::<Vec<_>>().join(" "), 200);
        self.tell(&g.session, &format!("Your answer to {} came too late: Claude Code had refused the command by itself already.\n\nIt asked: \"{asked}\"\nYour answer: \"{}\"", g.who(), g.reply.text.trim()));
    }

    /// The answers the last run typed and didn't see arrive: looked for once
    /// more. When its session is over, what that left says at once whether
    /// one came; not there, the user has their words back.
    pub(super) fn going_on(&self, saved: Vec<Going>, same: &mut dyn FnMut(&str, Option<u64>) -> bool) {
        let now = crate::history::now_ms();
        let (stay, over): (Vec<Going>, Vec<Going>) = saved.into_iter().partition(|g| same(&g.session, g.reply.created_ms));
        for g in &over {
            match self.came_before_the_end(g) {
                // (Its card said so, and went with its session.)
                _ if g.back_ms.is_some() => {}
                Some(false) => {
                    self.words_back(g, "the session has ended", ENDED);
                    continue;
                }
                Some(true) => self.note_going(g, "delivered", &format!("The answer to {} reached it before it ended: \"{}\"", g.who(), g.said())),
                None => self.note_going(g, "not-sent", &format!("Whether the answer to {} reached it can't be told any more, its session has ended: \"{}\"", g.who(), g.said())),
            }
            // (Another one they gave meanwhile wasn't typed, that is sure: it was to stand on the card.)
            if let Some(new) = &g.also {
                self.tell(&g.session, &format!("Your new answer to {} didn't go in: {ENDED}.\n\nYou wrote: \"{}\"", g.who(), new.trim()));
            }
        }
        // (One whose card came back long ago and is over since then is looked for no longer.)
        let stay: Vec<Going> = stay.into_iter().filter(|g| !g.rests(now) || self.get(&g.reply.set).is_some()).map(|g| Going { found_ms: now, ..g }).collect();
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).going = stay.clone();
        self.save();
        for g in stay {
            self.looks_for(&g, None, true);
        }
    }
}

/// Whether two answers say the same.
pub(super) fn same_answer(a: &str, b: &str) -> bool {
    words(a) == words(b)
}

/// `g` is kept until it is known what became of it, in place of the card's one before.
fn keep(i: &mut Inner, g: Going) {
    // (One that waits for the next answer to a card that is over by now is of no more use.)
    i.going.retain(|o| o.reply.set != g.reply.set && (!o.rests(g.typed_ms) || i.sets.iter().any(|s| s.id == o.reply.set)));
    i.going.push(g);
}

/// `set` as whoever answered it with `text` has it back. (Its card goes by itself.)
pub(super) fn answered(set: &QuestionSet, text: &str) -> QuestionSet {
    let mut done = set.clone();
    let _ = card::apply(&mut done, &Ev::Reply { queued: false });
    done.answered_with = text.into();
    done
}

/// What ends a sentence that ends with `said`.
fn stop(said: &str) -> &'static str {
    if said.ends_with(['.', '!', '?']) { "" } else { "." }
}

/// Under an answer on a card: it was sent and isn't in, which was told.
const HAD: &str = "What you had answered.";
/// The user gave it since, and nobody sent it: it is on the card only.
const SINCE: &str = "What you answered since.";

/// The answers of the user's that stand on the card `set` only, but those in `but`.
fn since_on(set: &QuestionSet, but: &[&str]) -> Vec<String> {
    let options = set.recommendations.iter().flatten().flat_map(|t| &t.options).filter(|o| o.why == SINCE);
    options.filter_map(|o| o.choice["other"].as_str()).filter(|w| !but.iter().any(|b| same_answer(w, b))).map(String::from).collect()
}

/// Each of `words` once, without those that say the same as one in `but`.
fn each_once(words: impl Iterator<Item = String>, but: &[&str]) -> Vec<String> {
    words.fold(vec![], |mut all, w| {
        if !but.iter().any(|b| same_answer(&w, b)) && !all.iter().any(|a| same_answer(a, &w)) {
            all.push(w);
        }
        all
    })
}

/// What the user answered (`why`) stays on the card, one tap away, unless it
/// is one of its answers already. (A dialog has its own answers.)
fn offer_again(set: &mut QuestionSet, words: &str, why: &str) {
    let words = words.trim();
    if set.kind != "text" || set.tabs.len() != 1 || words.is_empty() {
        return;
    }
    let recs = set.recommendations.get_or_insert_default();
    if recs.is_empty() {
        recs.push(questions::TabRecs::default());
    }
    let is = |r: &questions::Rec| r.label.trim() == words || r.choice["other"].as_str().is_some_and(|o| o.trim() == words);
    let Some(t) = recs.iter_mut().find(|t| t.tab == 0) else { return };
    if let Some(there) = t.options.iter_mut().find(|r| is(r)) {
        // (Sent by now, and that it isn't in is told.)
        if there.why == SINCE {
            there.why = why.into();
        }
    } else {
        t.options.push(offered(words, why));
    }
}

#[allow(clippy::needless_update)] // (`Rec` may have more to say by then.)
fn offered(words: &str, why: &str) -> questions::Rec {
    questions::Rec { label: crate::gist::cut_at_word(words, 80), why: why.into(), choice: json!({ "other": words }), ..Default::default() }
}

/// `words` as an answer given since, also where `set` offers them itself. (Only on the card that an answer keeps.)
fn stands_since(set: &mut QuestionSet, words: &str) {
    let recs = set.recommendations.get_or_insert_default();
    if !recs.iter().any(|t| t.tab == 0) {
        recs.push(questions::TabRecs::default());
    }
    if let Some(t) = recs.iter_mut().find(|t| t.tab == 0) {
        t.options.push(offered(words.trim(), SINCE));
    }
}

#[cfg(test)]
mod tests {
    use super::super::command_tests::until;
    use super::super::tests::{deciding, tmp, types_with};
    use super::*;
    use crate::decisions::State;

    type Said = Arc<Mutex<Vec<String>>>;
    /// What the transcript says when it is asked (the last one stays).
    type There = Arc<Mutex<Vec<Option<bool>>>>;

    const ASKS: &str = "The boat list has two columns. Shall I sort it by name?";
    const NEXT: &str = "The oars are counted. Shall I delete the old list?";
    const YES: &str = "Yes, by name, and the small boats first.";
    const LOST: &str = "Your answer didn't reach the session: \"Yes, by name, and the small boats first.\"";

    struct Shed {
        a: Asks,
        d: crate::daemon::decisions::Decisions,
        user: Said,
        lines: Arc<Mutex<Vec<crate::history::Entry>>>,
        typed: Said,
        requests: Said,
    }

    /// A session's terminal, as Herdr has it.
    fn is(state: &str) -> hc::Lookup {
        hc::Lookup::Found(json!({ "state": "live", "status": state }))
    }

    /// Every session idle, what is typed kept, and `there` for every transcript.
    fn shed(there: &There) -> Shed {
        let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let (typed, requests, lines) = (Said::default(), Said::default(), Arc::new(Mutex::new(vec![])));
        let (t, r, l, says) = (typed.clone(), requests.clone(), lines.clone(), there.clone());
        a.types = types_with(move |_: &str, text: &str| {
            t.lock().unwrap().push(text.to_string());
            Ok(())
        });
        a.requested = Arc::new(move |_: &str, words: &str, _: u64| r.lock().unwrap().push(words.to_string()));
        a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap().push(e));
        a.finds = Arc::new(|_: &str| is("idle"));
        a.waits.card_ms = 60;
        // (As the real look: without a place noted before the typing, nobody can tell.)
        a.arrivals.places = Arc::new(|_: &str| vec![nothing_came()]);
        a.arrivals.there = Arc::new(move |_: &str, _: &str, from: &[Place]| {
            if from.is_empty() {
                return Ok(None);
            }
            let mut s = says.lock().unwrap();
            Ok(if s.len() > 1 { s.remove(0) } else { s[0] })
        });
        a.arrivals.within = Duration::from_millis(200);
        Shed { a, d, user, lines, typed, requests }
    }

    /// The end of a transcript in which nothing came in since: what a session that is over left.
    fn nothing_came() -> Place {
        static PLACE: std::sync::OnceLock<Place> = std::sync::OnceLock::new();
        PLACE.get_or_init(|| transcript("nothing").1).clone()
    }

    fn says(all: &[Option<bool>]) -> There {
        Arc::new(Mutex::new(all.to_vec()))
    }

    impl Shed {
        /// `session` asks `ASKS` at the end of its turn, and it is the user's: the question, its card.
        fn asked(&self, session: &str) -> (QuestionSet, String) {
            let mut q = questions::text_set(session, "boats", ASKS, "");
            (q.at_ms, q.created_ms) = (crate::history::now_ms(), Some(1));
            let q = self.a.asked_after(q, true);
            let card = self.d.for_question(&q.id)[0].clone();
            (q, card)
        }

        fn answer(&self, q: &QuestionSet, words: &str) -> Result<QuestionSet> {
            let free = json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 5, "created_ms": 1 });
            self.answer_in(q, words, free)
        }

        /// (As `Asks::answer`, with a terminal that is there.)
        fn answer_in(&self, q: &QuestionSet, words: &str, t: Value) -> Result<QuestionSet> {
            let set = self.a.get(&q.id).unwrap();
            match self.a.first_answer_first(&set, &own(words))? {
                Some(done) => Ok(done),
                None => self.a.reply_to(&set, &own(words), true, Some(t)),
            }
        }

        /// The card is open again with the question.
        fn back(&self, q: &QuestionSet, card: &str) -> bool {
            self.a.get(&q.id).is_some_and(|s| s.state.phase == Phase::Open) && self.d.get(card).unwrap().state == State::Open
        }

        fn over(&self, q: &QuestionSet, card: &str) -> bool {
            self.a.get(&q.id).is_none() && self.d.get(card).unwrap().closed_ms.is_some()
        }

        fn told(&self) -> usize {
            self.user.lock().unwrap().len()
        }

        fn looked_for(&self) -> usize {
            self.a.inner.lock().unwrap().going.len()
        }

        fn wrote(&self, what: &str) -> usize {
            self.lines.lock().unwrap().iter().filter(|e| e.text.contains(what)).count()
        }
    }

    /// The user's own words as an answer.
    fn own(words: &str) -> [Answer; 1] {
        [Answer { tab: 0, choice: json!({ "options": [], "other": words }), attachments: vec![] }]
    }

    fn nap(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    /// Herdr saw a turn start, and that turn was about something else: the
    /// card comes back, says so, keeps the answer one tap away, and the user
    /// is told once. Nothing is typed again by itself, and the words are no request.
    #[test]
    fn an_answer_that_isnt_there_brings_its_card_back_with_it() {
        let s = shed(&says(&[Some(false)]));
        let (q, card) = s.asked("tw-land1");
        let (before, told) = (s.d.get(&card).unwrap(), s.told());
        assert_eq!(s.answer(&q, YES).unwrap().state.phase, Phase::Answered);
        assert_eq!((s.requests.lock().unwrap().len(), s.looked_for()), (0, 1), "nothing hangs on it yet");
        // The turn about something else is seen first: the card goes, as ever.
        s.a.seen("tw-land1", &json!({ "turn": 5 }), &SessionStatus::Working);
        // (They are told last: all of the card is there then.)
        until(|| s.back(&q, &card) && s.told() == told + 1);
        let (set, now) = (s.a.get(&q.id).unwrap(), s.d.get(&card).unwrap());
        assert_eq!((set.state.decision, set.answered_with.as_str(), now.again.as_ref().unwrap().why.as_str()), (Decision::Escalated, "", LOST));
        assert_eq!((now.title.as_str(), now.count, now.answer.as_str()), (before.title.as_str(), before.count, ""));
        // Its answers are the ones the user saw, and what they had answered stands behind them.
        assert_eq!(now.options[..before.options.len()].iter().map(|o| &o.label).collect::<Vec<_>>(), before.options.iter().map(|o| &o.label).collect::<Vec<_>>());
        let last = &set.recommendations.as_ref().unwrap()[0].options.last().unwrap().choice;
        assert_eq!((last["other"].as_str(), now.options.len()), (Some(YES), before.options.len() + 1), "{:?}", now.options);
        let line = s.user.lock().unwrap().last().unwrap().clone();
        assert!(line.contains("Your answer to boats didn't reach it. Its card is open again.") && line.contains(YES), "{line}");
        // It stays, also when the session goes on with what it was about.
        nap(150);
        s.a.seen("tw-land1", &json!({ "turn": 5 }), &SessionStatus::Working);
        nap(50);
        assert!(s.back(&q, &card));
        assert_eq!((s.told(), s.typed.lock().unwrap().clone(), s.requests.lock().unwrap().len(), s.wrote("didn't reach it; its card is open again")), (told + 1, vec![YES.to_string()], 0, 1));
    }

    /// There at the first look, a moment later, or nobody can tell: no card
    /// comes back, nothing is said, and what hangs on it is done once.
    #[test]
    fn an_answer_that_arrived_never_brings_a_card_back() {
        for (n, (looks, unsure)) in [(vec![Some(true)], 0), (vec![Some(false), Some(false), Some(true)], 0), (vec![None], 1), (vec![Some(false), None], 1)].into_iter().enumerate() {
            let s = shed(&says(&looks));
            let session = format!("tw-land2{n}");
            let (q, card) = s.asked(&session);
            let told = s.told();
            s.answer(&q, YES).unwrap();
            until(|| s.over(&q, &card) && s.looked_for() == 0);
            nap(300);
            assert!(s.over(&q, &card), "{looks:?}");
            assert_eq!((s.told(), s.requests.lock().unwrap().clone(), s.typed.lock().unwrap().len()), (told, vec![YES.to_string()], 1), "{looks:?}");
            assert_eq!(s.wrote("can't be told there"), unsure, "{looks:?}");
            assert!(matches!(s.a.take_back(&q.id, &Word::Tap), Err(NotBack::WentIn(Some(_)))), "{looks:?}: it went in");
        }
    }

    /// Its question is over for another reason: no card, a line in the record, and the user has
    /// their words back, once.
    #[test]
    fn a_lost_answer_comes_back_in_words_when_its_question_is_over() {
        for (n, (why, said, typed_there)) in [
            ("the user typed there themselves", "you typed something else there meanwhile", true),
            ("the session has ended", "it has ended", false),
            ("the session asks something else by now", "it asks something else by now", false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = shed(&says(&[Some(false)]));
            let session = format!("tw-land3{n}");
            let (q, card) = s.asked(&session);
            if typed_there {
                s.a.arrivals.by_hand = Arc::new(|_: &str, text: &str, _: &[Place]| (text == YES).then_some(Hand::Theirs));
            } else if n == 1 {
                let answered = s.typed.clone();
                s.a.finds = Arc::new(move |_: &str| if answered.lock().unwrap().is_empty() { is("idle") } else { hc::Lookup::Gone });
            }
            let told = s.told();
            s.answer(&q, YES).unwrap();
            let mut open = 0;
            if n == 2 {
                s.a.seen(&session, &json!({ "turn": 5 }), &SessionStatus::Working);
                let mut other = questions::text_set(&session, "boats", "The oars are counted. Shall I list them as well?", "");
                other.at_ms = crate::history::now_ms();
                s.a.asked_after(other, true);
                open = 1;
            }
            until(|| s.wrote(why) == 1);
            nap(150);
            assert!(s.over(&q, &card), "{why}");
            assert_eq!((s.told(), s.looked_for(), s.a.list().len(), s.requests.lock().unwrap().len()), (told + 1, 0, open, 0), "{why}");
            assert!(s.user.lock().unwrap()[told].ends_with(&format!("Your reply to boats didn't go in: {said}.\n\nYou wrote: \"{YES}\"")), "{:?}", s.user.lock().unwrap());
        }
    }

    /// It is in the file until the user has their words back: a stop just before looks for it again.
    #[test]
    fn a_lost_answer_is_in_the_file_until_they_have_it_back() {
        let dir = std::env::temp_dir().join(format!("tower-land-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("questions.json");
        let mut s = shed(&says(&[Some(false)]));
        s.a = s.a.clone().stored_at(path.clone());
        let (kept, p) = (Arc::new(Mutex::new(vec![])), path.clone());
        let k = kept.clone();
        s.a.record = Arc::new(move |e: crate::history::Entry| {
            if e.text.contains("its question is over") {
                k.lock().unwrap().push(Saved::load(&p).going.len());
            }
        });
        let answered = s.typed.clone();
        s.a.finds = Arc::new(move |_: &str| if answered.lock().unwrap().is_empty() { is("idle") } else { hc::Lookup::Gone });
        let (q, _) = s.asked("tw-land-file");
        s.answer(&q, YES).unwrap();
        until(|| !kept.lock().unwrap().is_empty() && Saved::load(&path).going.is_empty());
        assert_eq!(*kept.lock().unwrap(), [1]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The user gave another answer while the first went in, and was told that it is on the card in
    /// a moment. The first is lost and its question over, so there is no card: both come back.
    #[test]
    fn another_answer_to_a_question_that_is_over_comes_back_too() {
        for refused in [false, true] {
            let mut s = shed(&says(&[Some(false)]));
            s.a.arrivals.by_hand = Arc::new(|_: &str, _: &str, _: &[Place]| Some(Hand::Theirs));
            let up = slow(&mut s);
            if refused {
                let types = s.a.types.clone();
                s.a.types = types_with(move |to: &str, text: &str| types(to, text, &|_: &Value| Ok(())).and_then(|()| bail!("its session is working now")));
            }
            let (q, card) = s.asked(&format!("tw-land150{refused}"));
            std::thread::scope(|t| {
                let first = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
                up.store(true, Ordering::SeqCst);
                assert_eq!(first.join().unwrap().is_err(), refused);
            });
            until(|| s.told() == 1);
            nap(150);
            assert_eq!((s.told(), s.looked_for(), s.typed.lock().unwrap().len(), s.d.get(&card).unwrap().again.is_some()), (1, 0, 1, false), "refused {refused}");
            assert!(s.user.lock().unwrap()[0].ends_with(&format!("You wrote: \"{YES}\"\n\nAnd since then: \"{NO}\"")), "{:?}", s.user.lock().unwrap());
        }
    }

    /// The tower stopped with one answer on its way and another one to stand on the card, and the
    /// session is gone at the next start: neither went in, and the words of both come back.
    #[test]
    fn a_restart_gives_the_other_answer_back_when_its_session_is_gone() {
        for other in [false, true] {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, _) = s.asked(&format!("tw-land151{other}"));
            s.answer(&q, YES).unwrap();
            if other {
                waits_on(s.a.the_one(&q, NO, false, |_, _| panic!("one goes in already")).unwrap_err());
            }
            let next = shed(&says(&[Some(false)]));
            restarted(&s, &next, Terminal::Gone);
            until(|| next.wrote("its question is over (the session has ended)") == 1);
            assert_eq!((next.told(), next.looked_for()), (1, 0));
            let since = if other { format!("\n\nAnd since then: \"{NO}\"") } else { String::new() };
            assert!(next.user.lock().unwrap()[0].ends_with(&format!("Your reply to boats didn't go in: it has ended.\n\nYou wrote: \"{YES}\"{since}")), "{:?}", next.user.lock().unwrap());
        }
    }

    /// One answer waits for a session at a time. One to its next question takes the place of one
    /// that waits still: whose that was hears so.
    #[test]
    fn an_answer_that_loses_its_place_comes_back_in_words() {
        let s = shed(&says(&[Some(true)]));
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        let (q, _) = s.asked("tw-land152");
        s.answer_in(&q, YES, at_work.clone()).unwrap();
        let mut next = questions::text_set("tw-land152", "boats", "The oars are counted. Shall I list them?", "");
        (next.at_ms, next.created_ms) = (crate::history::now_ms(), Some(1));
        let next = s.a.asked_after(next, true);
        let told = s.told();
        s.answer_in(&next, NO, at_work).unwrap();
        assert_eq!((s.told(), s.a.waiting_answers().len(), s.a.waiting_answers()[0]["answer"].as_str()), (told + 1, 1, Some(NO)));
        assert!(s.user.lock().unwrap()[told].ends_with(&format!("didn't go in: an answer to its next question took its place.\n\nYou wrote: \"{YES}\"")), "{:?}", s.user.lock().unwrap());
    }

    /// What the user typed on a card and nobody has yet, as each way leaves it.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Before {
        BeingRead,
        Refused,
        /// A question, and no tower could be asked.
        Unreached,
    }

    const OLDER: &str = "yes, why not, but leave the small boats out?";

    /// `OLDER` stands on `card` so, and what is given back is said into `s.user`.
    fn typed_before(s: &Shed, card: &str, how: Before) {
        let user = s.user.clone();
        s.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
        s.d.change(|b, now| {
            let at = b.read_words(card, OLDER, &[], now).unwrap();
            match how {
                Before::BeingRead => {}
                Before::Refused => {
                    b.words_read(card, at, true).unwrap();
                    b.not_in(card, at, "its dialog can't be read right now", now);
                }
                Before::Unreached => {
                    b.words_read(card, at, false).unwrap();
                    b.asked_nobody(card, at, "brain-absent", now);
                }
            }
        });
    }

    /// How often each was said since `told`: `OLDER`, and the answer after it.
    fn both_said(s: &Shed, told: usize) -> (usize, usize) {
        let now = s.user.lock().unwrap()[told..].to_vec();
        let has = |w: &str| now.iter().filter(|l| l.contains(&format!("You wrote: \"{w}\""))).count();
        assert!(now.iter().all(|l| !l.contains(OLDER) || l.contains("didn't go in: you gave another answer meanwhile, and that one didn't reach boats either.")), "{now:?}");
        (has(OLDER), has(NO))
    }

    /// The user typed on a card, that didn't go in, and they answered it otherwise. The very same is asked once more
    /// later, and a tower's own answer to that isn't in: what they typed back then stays answered, and is never
    /// given back. A tower's answer has the place of nothing they typed.
    #[test]
    fn a_towers_own_answer_that_isnt_in_opens_nothing_they_answered_since() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Own {
            /// It waited, and can't be typed.
            NotTyped,
            /// The tower stopped as it typed it: what the next one finds.
            Stopped(Option<bool>),
        }
        for (n, own_one) in [Own::NotTyped, Own::Stopped(Some(false)), Own::Stopped(None), Own::Stopped(Some(true))].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(true)]));
            let (q, card) = s.asked(&format!("tw-land90{n}"));
            typed_before(&s, &card, Before::Refused);
            let refused = |e: anyhow::Error| crate::daemon::decisions::Refused::Changed(format!("{e:#}"));
            crate::daemon::askback::instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || s.answer(&q, NO).map_err(refused)).unwrap();
            until(|| s.over(&q, &card) && s.looked_for() == 0);
            let mut again = questions::text_set(&q.session, "boats", ASKS, "");
            (again.at_ms, again.created_ms) = (crate::history::now_ms(), Some(1));
            let again = s.a.asked_after(again, false);
            let told = s.told();
            let after = match own_one {
                Own::NotTyped => {
                    let t = |state: &str, turn: u64| json!({ "terminal_id": "x", "state": "live", "status": { "state": state }, "turn": turn, "created_ms": 1 });
                    s.a.reply_to(&again, &own(YES), false, Some(t("working", 6))).unwrap();
                    s.a.types = types_with(|_: &str, _: &str| bail!("no terminal"));
                    s.a.seen(&q.session, &t("idle", 7), &SessionStatus::Idle);
                    s
                }
                Own::Stopped(there) => {
                    let now = crate::history::now_ms();
                    let r = Reply { created_ms: Some(1), turn: Some(6), ..Reply::to(&again, YES, None, &SessionStatus::Idle, false, now) };
                    s.a.keep_going(Going { from: vec![nothing_came()], ..Going::new(&q.session, r, YES.into(), now) });
                    let next = shed(&says(&[there]));
                    let kept = serde_json::to_string(&s.d.change(|b, _| b.clone())).unwrap();
                    next.d.change(|b, _| *b = serde_json::from_str(&kept).unwrap());
                    let user = next.user.clone();
                    next.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
                    next.d.noted_there(&s.a.noted());
                    restarted(&s, &next, live(SessionStatus::Idle));
                    next
                }
            };
            let told = if own_one == Own::NotTyped { told } else { 0 };
            if own_one == Own::Stopped(Some(true)) {
                until(|| after.a.get(&q.id).is_none());
                nap(50);
                assert!(after.d.get(&card).unwrap().closed_ms.is_some(), "{own_one:?}: it is in, and no card comes");
            } else {
                until(|| after.d.get(&card).is_some_and(|c| c.closed_ms.is_none()));
                assert!(after.d.get(&card).unwrap().unheard().is_empty(), "{own_one:?}");
                after.d.change(|b, now| b.close(&card, State::Stopped, now));
                nap(100);
            }
            assert!(after.user.lock().unwrap()[told..].iter().all(|l| !l.contains(OLDER)), "{own_one:?}: {:?}", after.user.lock().unwrap());
        }
    }

    /// The user typed something on a card that nobody has yet, then answers it otherwise. That one
    /// isn't in after all, and its question is over, so no card comes back: both are said, each once.
    #[test]
    fn an_answer_lost_with_its_question_gives_back_what_it_took_the_place_of() {
        use crate::daemon::askback::instead;
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        for (n, way) in ["its session has ended", "they typed there meanwhile", "it waited, and its session ended", "it waited, and the next question's answer came"].into_iter().enumerate() {
            for how in [Before::BeingRead, Before::Refused, Before::Unreached] {
                let mut s = shed(&says(&[Some(false)]));
                match n {
                    0 => {
                        let typed = s.typed.clone();
                        s.a.finds = Arc::new(move |_: &str| if typed.lock().unwrap().is_empty() { is("idle") } else { hc::Lookup::Gone });
                    }
                    1 => s.a.arrivals.by_hand = Arc::new(|_: &str, _: &str, _: &[Place]| Some(Hand::Theirs)),
                    _ => {}
                }
                let session = format!("tw-land180{n}{how:?}");
                let (q, card) = s.asked(&session);
                typed_before(&s, &card, how);
                let told = s.told();
                instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || {
                    if n < 2 { s.answer(&q, NO) } else { s.answer_in(&q, NO, at_work.clone()) }.map_err(|e| crate::daemon::decisions::Refused::Changed(format!("{e:#}")))
                })
                .unwrap();
                assert_eq!(both_said(&s, told).0, 0, "{way}, {how:?}: not before that one is lost");
                if n == 2 {
                    s.a.finds = Arc::new(|_: &str| hc::Lookup::Gone);
                    s.a.seen(&session, &json!({ "turn": 4, "created_ms": 1 }), &SessionStatus::Gone);
                }
                if n == 3 {
                    let mut next = questions::text_set(&session, "boats", "The oars are counted. Shall I list them?", "");
                    (next.at_ms, next.created_ms) = (crate::history::now_ms(), Some(1));
                    let next = s.a.asked_after(next, true);
                    s.answer_in(&next, YES, at_work.clone()).unwrap();
                }
                until(|| both_said(&s, told) == (1, 1));
                nap(60);
                assert_eq!((both_said(&s, told), s.d.get(&card).unwrap().closed_ms.is_some()), ((1, 1), true), "{way}, {how:?}: {:?}", s.user.lock().unwrap());
            }
        }
    }

    /// An answer that waited and can't go in any more is in the file until they heard so: a tower
    /// that stops in between says it at its start, with what it took the place of.
    #[test]
    fn a_waiting_answer_is_in_the_file_until_they_heard_that_it_is_lost() {
        let mut s = shed(&says(&[Some(false)]));
        let file = std::env::temp_dir().join(format!("tower-lost-waiting-{}.json", std::process::id()));
        s.a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
        let (q, card) = s.asked("tw-land182");
        let kept: Arc<Mutex<Vec<String>>> = Arc::default();
        let (k, f) = (kept.clone(), file.clone());
        s.d.on_back(move |_, _| k.lock().unwrap().push(std::fs::read_to_string(&f).unwrap()));
        s.d.change(|b, now| {
            let at = b.read_words(&card, OLDER, &[], now).unwrap();
            b.words_read(&card, at, true).unwrap();
            b.not_in(&card, at, "its dialog can't be read right now", now);
        });
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        crate::daemon::askback::instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || s.answer_in(&q, NO, at_work).map_err(|e| crate::daemon::decisions::Refused::Changed(format!("{e:#}")))).unwrap();
        s.d.change(|b, now| b.answered(&card, NO, now));
        s.a.seen("tw-land182", &json!({ "turn": 4, "created_ms": 1 }), &SessionStatus::Gone);
        assert_eq!((s.told(), kept.lock().unwrap().len()), (1, 1));
        let waits = |text: &str| serde_json::from_str::<Saved>(text).unwrap().replies.len();
        assert_eq!((waits(&kept.lock().unwrap()[0]), waits(&std::fs::read_to_string(&file).unwrap())), (1, 0));
        // Stopped right there: said at the start.
        let next = shed(&says(&[Some(false)]));
        next.a.restore_from(serde_json::from_str(&kept.lock().unwrap()[0]).unwrap(), &mut |_: &str| Terminal::Gone, &|_| false, crate::history::now_ms());
        assert!(matches!(&next.user.lock().unwrap()[..], [one] if one.contains(&format!("You wrote: \"{NO}\""))), "{:?}", next.user.lock().unwrap());
        let _ = std::fs::remove_file(file);
    }

    /// The same when the tower stopped while that answer was looked for, and its session is gone at
    /// the next start. The start after that says nothing any more.
    #[test]
    fn a_restart_gives_back_what_a_lost_answer_took_the_place_of() {
        for how in [Before::BeingRead, Before::Refused, Before::Unreached] {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, card) = s.asked(&format!("tw-land181{how:?}"));
            typed_before(&s, &card, how);
            crate::daemon::askback::instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || s.answer(&q, NO).map_err(|e| crate::daemon::decisions::Refused::Changed(format!("{e:#}")))).unwrap();
            s.d.change(|b, now| b.answered(&card, NO, now));
            let mut last = s;
            for (start, said) in [(1, (1, 1)), (2, (0, 1))] {
                let next = shed(&says(&[Some(false)]));
                // (The cards as their file has them.)
                let kept = serde_json::to_string(&last.d.change(|b, _| b.clone())).unwrap();
                next.d.change(|b, _| *b = serde_json::from_str(&kept).unwrap());
                let user = next.user.clone();
                next.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
                // (That answer is still in the questions' file: stopped before that was written.)
                restarted(&last, &next, Terminal::Gone);
                until(|| both_said(&next, 0).1 == 1);
                nap(60);
                assert_eq!(both_said(&next, 0), said, "{how:?}, start {start}: {:?}", next.user.lock().unwrap());
                next.a.inner.lock().unwrap().going = last.a.inner.lock().unwrap().going.clone();
                last = next;
            }
        }
    }

    /// The tower's own that loses its place so goes back to the tower: nothing of the user's was
    /// lost, and the question it was for is no card of theirs, as its session asks another by now.
    #[test]
    fn a_towers_own_answer_that_loses_its_place_is_its_own_to_hear() {
        let mut s = shed(&says(&[Some(true)]));
        let brain = Said::default();
        let b = brain.clone();
        s.a.brain = Arc::new(move |text: &str| b.lock().unwrap().push(text.to_string()));
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        let (q, card) = s.asked("tw-land155");
        s.a.reply_to(&s.a.get(&q.id).unwrap(), &own("Yes, by name."), false, Some(at_work.clone())).unwrap();
        let mut next = questions::text_set("tw-land155", "boats", "The oars are counted. Shall I list them?", "");
        (next.at_ms, next.created_ms) = (crate::history::now_ms(), Some(1));
        let next = s.a.asked_after(next, true);
        let told = s.told();
        s.answer_in(&next, NO, at_work).unwrap();
        let heard = brain.lock().unwrap().iter().filter(|t| t.contains("Yes, by name.") && t.contains("took its place") && t.contains("nothing for the user")).count();
        assert_eq!((s.told(), heard, s.back(&q, &card), s.a.waiting_answers().len()), (told, 1, false, 1), "{:?}", brain.lock().unwrap());
    }

    /// Where a stop of the tower and what the user typed before meet. The tower stopped as their
    /// answer went in, which had the place of words still being read: its card is open again, and
    /// those words come back with what is true of that answer. It isn't in, or nobody can tell.
    #[test]
    fn what_was_typed_before_an_answer_a_stop_cut_off_comes_back_with_what_is_true_of_it() {
        for (n, (is_there, says_so)) in [(Some(false), "and that one isn't in either (its card is open again)"), (None, "and nobody can tell whether that one went in (its card is open again)")].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, card) = s.asked(&format!("tw-land19{n}"));
            typed_before(&s, &card, Before::BeingRead);
            crate::daemon::askback::instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || s.answer(&q, NO).map_err(|e| crate::daemon::decisions::Refused::Changed(format!("{e:#}")))).unwrap();
            let next = shed(&says(&[is_there]));
            let kept = serde_json::to_string(&s.d.change(|b, _| b.clone())).unwrap();
            next.d.change(|b, _| *b = serde_json::from_str(&kept).unwrap());
            let user = next.user.clone();
            next.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
            // (As the daemon starts.)
            next.d.noted_there(&[(q.id.clone(), NO.to_string())]);
            restarted(&s, &next, live(SessionStatus::Idle));
            let back = |what: &str| next.user.lock().unwrap().iter().filter(|l| l.contains(OLDER) && l.contains(what)).count();
            until(|| next.back(&q, &card) && back("") == 1);
            nap(60);
            assert_eq!((back(""), back(says_so)), (1, 1), "{is_there:?}: {:?}", next.user.lock().unwrap());
            assert_eq!(next.d.get(&card).unwrap().back.is_some(), true, "{is_there:?}: their phone rings for it");
        }
    }

    /// A tower's own answer has the place of nothing the user typed. Theirs is one that went in and
    /// had such a place; the session asks the same again, the tower answers that itself, and its own
    /// is lost with the session: the tower hears, and nothing is said to the user of what is long over.
    #[test]
    fn a_towers_own_answer_that_is_lost_gives_nothing_of_the_users_back() {
        for by_user in [true, false] {
            let mut s = shed(&says(&[Some(true)]));
            let brain = Said::default();
            let b = brain.clone();
            s.a.brain = Arc::new(move |text: &str| b.lock().unwrap().push(text.to_string()));
            let (q, card) = s.asked(&format!("tw-land193{by_user}"));
            typed_before(&s, &card, Before::Refused);
            crate::daemon::askback::instead(&s.d, &card, &json!({ "other": NO, "by": "mac" }), true, || s.answer(&q, NO).map_err(|e| crate::daemon::decisions::Refused::Changed(format!("{e:#}")))).unwrap();
            s.d.change(|b, now| b.answered(&card, NO, now));
            let told = s.told();
            let reply = Reply::to(&q, YES, None, &SessionStatus::Idle, by_user, crate::history::now_ms());
            s.a.words_back(&Going::new(&q.session, reply, YES.into(), crate::history::now_ms()), "the session has ended", ENDED);
            until(|| s.told() + brain.lock().unwrap().len() > told);
            nap(60);
            let (user, brain) = (s.user.lock().unwrap()[told..].to_vec(), brain.lock().unwrap().clone());
            let older = user.iter().filter(|l| l.contains(OLDER)).count();
            assert_eq!((older, brain.len()), if by_user { (1, 0) } else { (0, 1) }, "by the user {by_user}: {user:?} {brain:?}");
        }
    }

    /// What the user reads when their answer is refused because the first is there after all: the
    /// card says it, so nothing says it once more (`heard`). Only their own first answer has the
    /// place of what they typed before that (`first_has_it`), not one of the tower's.
    #[test]
    fn a_first_answer_of_the_towers_is_heard_of_and_has_the_place_of_nothing() {
        for by_user in [true, false] {
            let s = shed(&says(&[Some(true)]));
            let (q, _) = s.asked(&format!("tw-land194{by_user}"));
            let now = crate::history::now_ms();
            let reply = Reply::to(&q, YES, None, &SessionStatus::Idle, by_user, now);
            s.a.keep_going(Going { back_ms: Some(now), from: vec![nothing_came()], ..Going::new(&q.session, reply, YES.into(), now) });
            let why = s.answer(&q, NO).unwrap_err().to_string();
            assert!(why.contains(if by_user { "your first answer reached" } else { "the tower's own answer reached" }), "{why}");
            assert_eq!((heard(&why), first_has_it(&why)), (true, by_user), "{why}");
            assert!(s.typed.lock().unwrap().is_empty(), "nothing is typed");
        }
    }

    /// At a start the cards drop what the questions' file says of an answer of the user's, going in
    /// or waiting. It says nothing of a tower's own: what they typed on the card stays theirs.
    #[test]
    fn a_start_reads_only_the_users_answers_for_their_cards() {
        let mut s = shed(&says(&[Some(false)]));
        let file = std::env::temp_dir().join(format!("tower-noted-{}.json", std::process::id()));
        s.a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
        s.a.arrivals.within = Duration::from_secs(30);
        let now = crate::history::now_ms();
        let mut want = vec![];
        for (n, by_user) in [(0, true), (1, false)] {
            let (goes, _) = s.asked(&format!("tw-land195{n}"));
            let (waits, _) = s.asked(&format!("tw-land196{n}"));
            let to = |q: &QuestionSet, words: &str| Reply::to(q, words, None, &SessionStatus::Working, by_user, now);
            s.a.keep_going(Going { also: by_user.then(|| "And another".to_string()), ..Going::new(&goes.session, to(&goes, YES), YES.into(), now) });
            s.a.inner.lock().unwrap().replies.insert(waits.session.clone(), to(&waits, NO));
            if by_user {
                want = vec![(waits.id, NO.to_string()), (goes.id.clone(), YES.to_string()), (goes.id, "And another".to_string())];
            }
        }
        s.a.save();
        assert_eq!(s.a.noted(), want);
        let _ = std::fs::remove_file(file);
    }

    /// A tower's own that waited and can't go in any more is in the file until that tower heard so,
    /// as the user's is. Meanwhile it is no answer that waited: the next one to its question, already
    /// answered by then, isn't typed on the strength of it.
    #[test]
    fn a_towers_own_waiting_answer_is_in_the_file_until_the_tower_heard_that_it_is_lost() {
        let mut s = shed(&says(&[Some(false)]));
        let file = std::env::temp_dir().join(format!("tower-lost-own-{}.json", std::process::id()));
        s.a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
        let kept = Said::default();
        let (k, f) = (kept.clone(), file.clone());
        s.a.brain = Arc::new(move |_: &str| k.lock().unwrap().push(std::fs::read_to_string(&f).unwrap()));
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        let (q, _) = s.asked("tw-land197");
        s.a.reply_to(&s.a.get(&q.id).unwrap(), &own(NO), false, Some(at_work)).unwrap();
        s.a.seen("tw-land197", &json!({ "turn": 4, "created_ms": 1 }), &SessionStatus::Gone);
        let waits = |text: &str| serde_json::from_str::<Saved>(text).unwrap().replies.len();
        let kept = kept.lock().unwrap().clone();
        assert_eq!((kept.len(), waits(&kept[0]), waits(&std::fs::read_to_string(&file).unwrap())), (1, 1, 0));
        let _ = std::fs::remove_file(file);
        // Being told of still, its question answered since.
        let (q, _) = s.asked("tw-land198");
        let now = crate::history::now_ms();
        let (told, new) = (Reply::to(&q, YES, None, &SessionStatus::Idle, false, now - 5_000), Reply::to(&q, NO, None, &SessionStatus::Idle, false, now));
        s.a.transition(&q.id, &Ev::Reply { queued: false }).unwrap();
        s.a.inner.lock().unwrap().taken.insert(q.session.clone(), told.clone());
        assert!(matches!(s.a.type_own(&q.session, new, NO), Ok(Went::Not)) && s.typed.lock().unwrap().is_empty());
        assert_eq!(s.a.inner.lock().unwrap().taken.len(), 1, "that one is told of still");
        // (The very one that waited goes in: its card says that it is answered since it was given.)
        assert!(matches!(s.a.type_own(&q.session, told, YES), Ok(Went::In(None))));
        assert!(s.a.inner.lock().unwrap().taken.is_empty());
    }

    /// The card is open again and has what the user answered in the same change of the book: whoever
    /// is told of it in that moment has both. (Another session's question stands on it: that one's answers do.)
    #[test]
    fn a_card_comes_back_with_the_words_on_it() {
        for another in [false, true] {
            let s = shed(&says(&[Some(true)]));
            let (q, card) = s.asked(&format!("tw-land153{another}"));
            let before = s.d.get(&card).unwrap().options.len();
            let mut open = q.clone();
            offer_again(&mut open, YES, "What you had answered.");
            if another {
                let who = crate::decisions::Who { question_id: Some("q0123".into()), ..crate::decisions::Who::new("tw-land154", "oars") };
                s.d.change(|b, _| b.open.iter_mut().find(|d| d.id == card).unwrap().sessions.insert(0, who.clone()));
            } else {
                s.answer(&q, YES).unwrap();
                until(|| s.over(&q, &card));
            }
            assert!(s.d.answer_back(&q.id, Some(&open), LOST, None, Reopened::Lost));
            let now = s.d.get(&card).unwrap();
            assert_eq!((now.state, now.again.unwrap().why.as_str()), (State::Open, LOST), "another {another}");
            assert_eq!((now.options.len(), now.options.last().is_some_and(|o| o.label == YES)), (before + usize::from(!another), !another), "another {another}");
        }
        // One too long for its button: the card says the rest of it in that moment too, and a press that shows
        // nothing of it doesn't send it.
        let s = shed(&says(&[Some(true)]));
        let (q, card) = s.asked("tw-land155");
        let long = format!("{YES} Then the ones with oars, and the ones without a name at the end of the list.");
        let mut open = q.clone();
        offer_again(&mut open, &long, "What you had answered.");
        s.answer(&q, &long).unwrap();
        until(|| s.over(&q, &card));
        assert!(s.d.answer_back(&q.id, Some(&open), LOST, None, Reopened::Lost));
        let now = s.d.get(&card).unwrap();
        let n = now.options.len() - 1;
        assert!(now.options[n].label.len() < long.len());
        assert_eq!(now.sends_now().iter().filter(|e| e.choice == Some(n)).map(|e| e.text.as_str()).collect::<Vec<_>>(), [long.as_str()]);
        assert!(now.sends_still(n, &json!(long)) && !now.sends_still(n, &json!("")));
    }

    /// It went in behind what stood in the input box: it is there. No card,
    /// nothing said, and what hangs on it is done once.
    #[test]
    fn an_answer_behind_other_words_is_there() {
        let mut s = shed(&says(&[Some(false)]));
        s.a.arrivals.by_hand = Arc::new(|_: &str, text: &str, _: &[Place]| (text == YES).then_some(Hand::Behind));
        let (q, card) = s.asked("tw-land21");
        let told = s.told();
        s.answer(&q, YES).unwrap();
        until(|| s.over(&q, &card) && s.looked_for() == 0 && s.wrote("went in behind what stood in its input box") == 1);
        nap(150);
        assert!(s.over(&q, &card));
        assert_eq!((s.told(), s.requests.lock().unwrap().clone(), s.typed.lock().unwrap().len(), s.wrote("didn't reach it")), (told, vec![YES.to_string()], 1, 0));
    }

    const NO: &str = "No, by length.";

    /// A card that is back since long, `YES` lost for all anybody knows: nobody looks for it any more.
    fn back_for_long(there: &There, session: &str) -> (Shed, QuestionSet, String) {
        let mut s = shed(there);
        s.a.arrivals.read = Duration::from_millis(400);
        let (q, card) = s.asked(session);
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card) && s.told() == 1);
        nap(100);
        (s, q, card)
    }

    /// However late: the same answer again is there already when the first one
    /// is. Nothing is typed, its card is over, and it is an answer like any other.
    #[test]
    fn the_same_answer_again_is_there_already() {
        for behind in [false, true] {
            let there = says(&[Some(false)]);
            let (mut s, q, card) = back_for_long(&there, &format!("tw-land43{behind}"));
            if behind {
                s.a.arrivals.by_hand = Arc::new(|_: &str, _: &str, _: &[Place]| Some(Hand::Behind));
            } else {
                *there.lock().unwrap() = vec![Some(true)];
            }
            nap(50);
            assert!(s.back(&q, &card), "nobody looks by itself");
            let done = s.a.answer(&q.id, &own("yes, by name, and  the small boats first."), true).unwrap();
            assert_eq!((done.id.as_str(), done.status.as_str()), (q.id.as_str(), "answered"));
            assert!(s.over(&q, &card));
            let now = s.d.get(&card).unwrap();
            assert_eq!((now.state, now.answer.as_str()), (State::Answered, YES));
            assert_eq!((s.typed.lock().unwrap().len(), s.requests.lock().unwrap().clone(), s.looked_for(), s.told()), (1, vec![YES.to_string()], 0, 1));
        }
    }

    /// Another answer, and the first one is there: nothing is typed, the card
    /// stays open and says so, with both answers one tap away. A press right
    /// behind it was made before that could be read. The next one is typed.
    #[test]
    fn another_answer_waits_until_the_user_knows_of_the_first() {
        let there = says(&[Some(false)]);
        let (s, q, card) = back_for_long(&there, "tw-land46");
        let before = s.d.get(&card).unwrap().again.unwrap();
        *there.lock().unwrap() = vec![Some(true)];
        let refused = |words: &str| {
            let e = s.a.answer(&q.id, &own(words), true).unwrap_err();
            assert!(e.downcast_ref::<FirstThere>().is_some(), "{e:#}");
            assert_eq!(e.to_string(), format!("Not sent: your first answer reached boats after all: “{YES}” Your new answer is still here. Send it again if it should go in too."));
        };
        refused(NO);
        refused(NO);
        assert!(s.back(&q, &card));
        let now = s.d.get(&card).unwrap();
        let again = now.again.clone().unwrap();
        assert_eq!(again.why, format!("Your first answer reached boats after all: \"{YES}\" Your new one isn't in: send it again if it should go in too. Seen"));
        assert!(again.at_ms > before.at_ms, "it asks anew");
        assert_eq!(now.options.iter().rev().take(2).map(|o| o.label.as_str()).collect::<Vec<_>>(), [NO, YES]);
        // What hangs on the first one is done, once; the card stays, whatever its session does with it.
        assert_eq!((s.typed.lock().unwrap().len(), s.requests.lock().unwrap().clone(), s.told()), (1, vec![YES.to_string()], 1));
        s.a.seen("tw-land46", &json!({ "turn": 6 }), &SessionStatus::Working);
        nap(500);
        assert!(s.back(&q, &card));
        // They have read it.
        assert_eq!(s.answer(&q, NO).unwrap().state.phase, Phase::Answered);
        until(|| s.over(&q, &card) && s.looked_for() == 0);
        assert_eq!((s.typed.lock().unwrap().clone(), s.requests.lock().unwrap().clone()), (vec![YES.to_string(), NO.to_string()], vec![YES.to_string(), NO.to_string()]));
    }

    /// The card says that the first answer is there: that one again closes it, and so does the user.
    #[test]
    fn a_card_that_says_its_first_answer_is_there_can_be_closed() {
        for dismissed in [false, true] {
            let there = says(&[Some(false)]);
            let (s, q, card) = back_for_long(&there, &format!("tw-land47{dismissed}"));
            *there.lock().unwrap() = vec![Some(true)];
            s.a.answer(&q.id, &own(NO), true).unwrap_err();
            // (It was there: that holds, though nobody could tell any more.)
            *there.lock().unwrap() = vec![None];
            if dismissed {
                s.a.dismiss(&q.id).unwrap();
            } else {
                assert_eq!(s.a.answer(&q.id, &own(YES), true).unwrap().status, "answered");
            }
            assert!(s.a.get(&q.id).is_none() && s.d.get(&card).unwrap().closed_ms.is_some());
            assert_eq!((s.typed.lock().unwrap().len(), s.requests.lock().unwrap().len()), (1, 1), "dismissed {dismissed}");
        }
    }

    /// The tower starts again in between: the card stays open under the user's
    /// words, though the first answer is there, and the next one is typed.
    #[test]
    fn a_restart_keeps_what_the_user_was_told_of_the_first_answer() {
        let there = says(&[Some(false)]);
        let (s, q, _) = back_for_long(&there, "tw-land48");
        *there.lock().unwrap() = vec![Some(true)];
        s.a.answer(&q.id, &own(NO), true).unwrap_err();
        let mut next = shed(&says(&[Some(true)]));
        (next.a.arrivals.late, next.a.arrivals.read) = (Duration::from_secs(20), Duration::from_millis(400));
        restarted(&s, &next, live(SessionStatus::Idle));
        nap(500);
        assert_eq!((next.a.get(&q.id).unwrap().state.phase, next.looked_for(), next.requests.lock().unwrap().len()), (Phase::Open, 1, 0));
        next.answer(&q, NO).unwrap();
        until(|| next.a.get(&q.id).is_none() && next.looked_for() == 0);
        assert_eq!((next.typed.lock().unwrap().clone(), next.requests.lock().unwrap().clone()), (vec![NO.to_string()], vec![NO.to_string()]));
    }

    /// The first answer isn't there, nobody can tell, or the session asked the
    /// same again since then: the next one is typed at once.
    #[test]
    fn another_answer_is_typed_when_the_first_isnt_known_to_be_there() {
        for (n, (looks, asked_again)) in [(Some(false), false), (None, false), (Some(true), true)].into_iter().enumerate() {
            let there = says(&[Some(false)]);
            let (s, q, _) = back_for_long(&there, &format!("tw-land49{n}"));
            *there.lock().unwrap() = vec![looks];
            if asked_again {
                s.a.inner.lock().unwrap().sets[0].at_ms = crate::history::now_ms() + 1;
            }
            assert_eq!(s.answer(&q, NO).unwrap().state.phase, Phase::Answered);
            assert_eq!(s.typed.lock().unwrap().clone(), [YES, NO], "{looks:?}");
            assert_eq!(s.requests.lock().unwrap().clone(), if looks == Some(false) { vec![] } else { vec![NO.to_string()] }, "{looks:?}");
        }
    }

    /// A first answer that waits for the next one outlives a restart with its
    /// card, and goes with the next answer elsewhere once that card is over.
    /// So does one whose card says that it is there.
    #[test]
    fn a_first_answer_is_kept_as_long_as_its_card() {
        for (over, told) in [(false, false), (true, false), (false, true), (true, true)] {
            let s = shed(&says(&[Some(false)]));
            let (q, card) = s.asked(&format!("tw-land44{over}{told}"));
            s.answer(&q, YES).unwrap();
            until(|| s.back(&q, &card) && s.told() == 1);
            {
                let mut i = s.a.inner.lock().unwrap();
                if told {
                    i.going[0].told_ms = Some(1);
                } else {
                    i.going[0].back_ms = Some(1);
                }
                if over {
                    i.sets.clear();
                }
            }
            let next = shed(&says(&[Some(false)]));
            restarted(&s, &next, live(SessionStatus::Idle));
            nap(80);
            assert_eq!(next.looked_for(), usize::from(!over), "over {over}, told {told}");
            // The next answer, to another session's question.
            let (other, card) = s.asked(&format!("tw-land45{over}{told}"));
            s.answer(&other, "By length.").unwrap();
            until(|| s.back(&other, &card));
            assert_eq!(s.looked_for(), if over { 1 } else { 2 }, "over {over}, told {told}");
        }
    }

    /// One that comes while its card is back closes it again, with the answer.
    #[test]
    fn an_answer_that_comes_late_closes_its_card_again() {
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.late = Duration::from_secs(20);
        let (q, card) = s.asked("tw-land42");
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card));
        *there.lock().unwrap() = vec![Some(true)];
        until(|| s.over(&q, &card) && s.wrote("reached it late; its card is closed") == 1);
        assert_eq!((s.d.get(&card).unwrap().answer.as_str(), s.typed.lock().unwrap().len(), s.requests.lock().unwrap().clone(), s.looked_for()), (YES, 1, vec![YES.to_string()], 0));
    }

    /// The session asks the very same again while its first answer is still
    /// looked for: that is a question of its own, and stays open.
    #[test]
    fn an_answer_that_comes_late_leaves_the_same_question_asked_again_open() {
        // (`during`: just while a look finds the first one.)
        for during in [false, true] {
            let there = says(&[Some(false)]);
            let mut s = shed(&there);
            s.a.arrivals.late = Duration::from_millis(300);
            let (a, first) = (s.a.clone(), there.clone());
            let again = move || a.inner.lock().unwrap().sets[0].at_ms = crate::history::now_ms() + 1;
            let asks = again.clone();
            s.a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| {
                let said = first.lock().unwrap()[0];
                if during && said == Some(true) {
                    asks();
                }
                Ok(said)
            });
            let (q, card) = s.asked(&format!("tw-land51{during}"));
            s.answer(&q, YES).unwrap();
            until(|| s.back(&q, &card));
            if !during {
                again();
            }
            *there.lock().unwrap() = vec![Some(true)];
            nap(400);
            assert!(s.back(&q, &card), "during {during}");
            assert_eq!((s.requests.lock().unwrap().len(), s.wrote("reached it late")), (0, 0), "during {during}");
        }
    }

    /// What is looked for is what was typed, behind where its transcript
    /// ended before the first key, also after a restart.
    #[test]
    fn it_is_looked_for_behind_where_its_transcript_ended() {
        let place: Vec<Place> = serde_json::from_value(json!([{ "path": "/tmp/boats.jsonl", "len": 4_000 }])).unwrap();
        let mut s = shed(&says(&[Some(false)]));
        let (typed, before) = (s.typed.clone(), place.clone());
        s.a.arrivals.places = Arc::new(move |_: &str| if typed.lock().unwrap().is_empty() { before.clone() } else { vec![] });
        let asked = |s: &mut Shed| {
            let all = Arc::new(Mutex::new(vec![]));
            let (a, b) = (all.clone(), all.clone());
            s.a.arrivals.there = Arc::new(move |_: &str, text: &str, from: &[Place]| {
                a.lock().unwrap().push((text.to_string(), from.to_vec()));
                Ok(Some(false))
            });
            s.a.arrivals.by_hand = Arc::new(move |_: &str, text: &str, from: &[Place]| {
                b.lock().unwrap().push((text.to_string(), from.to_vec()));
                None
            });
            all
        };
        let here = asked(&mut s);
        let (q, card) = s.asked("tw-land50");
        s.answer(&q, YES).unwrap();
        let mut next = shed(&says(&[Some(false)]));
        let there = asked(&mut next);
        restarted(&s, &next, live(SessionStatus::Idle));
        until(|| s.back(&q, &card) && next.told() == 1);
        for all in [here, there] {
            let all = all.lock().unwrap();
            assert!(all.len() > 1 && all.iter().all(|x| *x == (YES.to_string(), place.clone())), "{all:?}");
        }
    }

    /// The card is back, and the user answers it again: that one is looked for now, the first no more.
    #[test]
    fn a_second_answer_takes_the_first_ones_place() {
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.late = Duration::from_secs(20);
        let (q, card) = s.asked("tw-land5");
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card));
        // (Not there at the last look at the first one; there once the second is typed.)
        let typed = s.typed.clone();
        s.a.arrivals.there = Arc::new(move |_: &str, text: &str, _: &[Place]| Ok(Some(text == "By length." && typed.lock().unwrap().len() == 2)));
        s.answer(&q, "By length.").unwrap();
        until(|| s.over(&q, &card));
        nap(100);
        assert!(s.over(&q, &card));
        assert_eq!((s.typed.lock().unwrap().clone(), s.requests.lock().unwrap().clone(), s.looked_for()), (vec![YES.to_string(), "By length.".to_string()], vec!["By length.".to_string()], 0));
    }

    /// An answer that waited for its session's turn to end is looked for as well.
    #[test]
    fn an_answer_that_waited_is_looked_for_too() {
        for arrives in [true, false] {
            let s = shed(&says(&[Some(false), Some(arrives)]));
            let session = if arrives { "tw-land61" } else { "tw-land62" };
            let (q, card) = s.asked(session);
            let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
            assert_eq!(s.answer_in(&q, YES, at_work).unwrap().state.phase, Phase::Queued);
            assert_eq!(s.looked_for(), 0, "it isn't typed yet");
            let told = s.told();
            s.a.seen(session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            assert_eq!(s.typed.lock().unwrap().clone(), [format!("About \"{}\": {YES}", q.title)]);
            if arrives {
                until(|| s.looked_for() == 0 && s.over(&q, &card));
                assert_eq!((s.told(), s.requests.lock().unwrap().len()), (told, 1));
            } else {
                until(|| s.back(&q, &card));
                until(|| s.told() == told + 1);
                assert_eq!((s.d.get(&card).unwrap().again.unwrap().why.as_str(), s.requests.lock().unwrap().len()), (LOST, 0));
            }
        }
    }

    /// One that waited, and its session doesn't take it: the card again, or
    /// only its words back when that session has ended. (Herdr saying nothing
    /// is no word on the session.)
    #[test]
    fn an_answer_that_waited_and_isnt_taken_brings_its_card_back() {
        for (session, finds) in [("tw-land64", is("idle")), ("tw-land63", hc::Lookup::Gone), ("tw-land68", hc::Lookup::Unreachable("too slow".into()))] {
            let mut s = shed(&says(&[Some(false)]));
            let ended = matches!(finds, hc::Lookup::Gone);
            s.a.types = types_with(|_: &str, _: &str| bail!("its terminal didn't take the keys"));
            s.a.finds = Arc::new(move |_: &str| finds.clone());
            s.a.arrivals.insist = Duration::from_millis(200);
            let (q, card) = s.asked(session);
            let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
            s.answer_in(&q, YES, at_work).unwrap();
            s.a.seen(session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            until(|| s.told() == 1);
            nap(100);
            // (It may have gone in all the same: kept for the next answer to its card.)
            assert_eq!((s.back(&q, &card), s.looked_for(), s.requests.lock().unwrap().len()), (!ended, usize::from(!ended), 0), "{session}");
            assert!(s.user.lock().unwrap()[0].contains(YES), "{session}");
        }
    }

    /// A tower's own answer that waited and isn't taken: the question is the user's, and nothing of
    /// theirs was lost. Their phone doesn't ring, and the card is over like any other when its session
    /// goes on and nobody says on whose word.
    #[test]
    fn a_towers_own_answer_that_isnt_taken_is_no_lost_one_of_the_users() {
        let mut s = shed(&says(&[Some(false)]));
        s.a.types = types_with(|_: &str, _: &str| bail!("its terminal didn't take the keys"));
        s.a.waits.words_ms = 60;
        let (q, card) = s.asked("tw-land120");
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        s.a.reply_to(&s.a.get(&q.id).unwrap(), &own("Yes, by name."), false, Some(at_work)).unwrap();
        s.a.seen("tw-land120", &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
        until(|| s.back(&q, &card));
        let now = s.d.get(&card).unwrap();
        assert!(now.back.is_none() && now.again.as_ref().unwrap().why.starts_with("The tower's own answer to it didn't go in"), "{now:?}");
        assert!(!s.a.get(&q.id).unwrap().answered_once);
        s.a.seen("tw-land120", &json!({ "turn": 6, "created_ms": 1 }), &SessionStatus::Working);
        until(|| s.over(&q, &card));
    }

    /// An answer waited for the turn's end and couldn't be typed, or wasn't taken, and its question
    /// is over by then: no card says so, so the user has their words back. Nothing is said of one
    /// that is there behind other words, or that somebody else saw to in that moment.
    #[test]
    fn a_waited_answer_whose_question_is_over_comes_back_in_words() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Then {
            TypedThere,
            AsksElse,
            Behind,
            SeenTo,
            Open,
        }
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        for (n, (then, refused)) in [(Then::TypedThere, true), (Then::TypedThere, false), (Then::AsksElse, true), (Then::AsksElse, false), (Then::Behind, true), (Then::Behind, false), (Then::SeenTo, true), (Then::Open, true)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.types = types_with(move |_: &str, _: &str| if refused { bail!("the session works by now") } else { Err(anyhow::Error::new(NotStarted)) });
            let a = s.a.clone();
            s.a.arrivals.by_hand = Arc::new(move |_: &str, _: &str, _: &[Place]| match then {
                Then::TypedThere => Some(Hand::Theirs),
                Then::Behind => Some(Hand::Behind),
                Then::SeenTo => {
                    a.inner.lock().unwrap().going.clear();
                    Some(Hand::Theirs)
                }
                Then::AsksElse | Then::Open => None,
            });
            let session = format!("tw-land15{n}");
            let (q, card) = s.asked(&session);
            s.answer_in(&q, YES, at_work.clone()).unwrap();
            if then == Then::AsksElse {
                let mut other = questions::text_set(&session, "boats", "The oars are counted. Shall I list them?", "");
                (other.at_ms, other.created_ms) = (crate::history::now_ms(), Some(1));
                s.a.asked_after(other, true);
            }
            let told = s.told();
            s.a.seen(&session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            nap(150);
            let now: Vec<String> = s.user.lock().unwrap()[told..].to_vec();
            match then {
                Then::TypedThere | Then::AsksElse => {
                    assert!(now.len() == 1 && now[0].contains("Your reply to boats didn't go in") && now[0].contains(YES), "{then:?}, refused {refused}: {now:?}");
                    assert!(!s.back(&q, &card), "{then:?}, refused {refused}");
                }
                Then::Behind | Then::SeenTo => assert!(now.is_empty() && !s.back(&q, &card), "{then:?}: {now:?}"),
                Then::Open => assert!(now.len() == 1 && now[0].contains("Your answer to boats didn't reach it") && s.back(&q, &card), "{now:?}"),
            }
        }
    }

    /// The first answer is there, and the other one they gave waits for the turn's end: that one
    /// can be undone like any other, and the card is theirs again.
    #[test]
    fn another_answer_that_waits_can_be_undone() {
        let there = says(&[Some(false)]);
        let (mut s, q, card) = back_for_long(&there, "tw-land130");
        *there.lock().unwrap() = vec![Some(true)];
        assert!(s.answer(&q, NO).unwrap_err().to_string().starts_with("Not sent: your first answer reached boats after all"));
        assert!(s.a.waits_for_another(&q.id));
        nap(450);
        s.a.finds = Arc::new(|_: &str| is("working"));
        let carry = crate::daemon::decisions::Carry {
            asks: &s.a,
            send: &|_, _| bail!("nothing is queued for a question"),
            agenda: &|_| unreachable!(),
            reopen: &|_| unreachable!(),
            accounts: &|_| unreachable!(),
            plan: &|_, _, _| unreachable!(),
        };
        s.d.answer_with(&card, &json!({ "other": NO }), true, &carry).unwrap();
        assert_eq!((s.a.waiting_answers().len(), s.a.waits_for_another(&q.id)), (1, false));
        let v = s.d.take_back_with(&card, &super::super::Word::Tap, &s.a, &|_| panic!("nothing in the queue")).unwrap();
        assert_eq!((v["state"].as_str(), s.a.waiting_answers().len(), s.typed.lock().unwrap().clone()), (Some("open"), 0, vec![YES.to_string()]));
        assert!(s.back(&q, &card));
    }

    /// Herdr says nothing when it is asked whether the session of a lost answer is over: it is asked
    /// again, and saying nothing for good is no end. The card is there again.
    #[test]
    fn a_silent_herdr_ends_no_session() {
        for (n, (silent, over)) in [(1, false), (u64::MAX, false), (0, true), (1, true)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.arrivals.insist = Duration::from_millis(400);
            let asked = AtomicU64::new(0);
            s.a.finds = Arc::new(move |_: &str| match asked.fetch_add(1, Ordering::SeqCst) < silent {
                true => hc::Lookup::Unreachable("too slow".into()),
                false if over => hc::Lookup::Gone,
                false => is("idle"),
            });
            let (q, card) = s.asked(&format!("tw-land14{n}"));
            s.answer(&q, YES).unwrap();
            if over {
                until(|| s.wrote("the session has ended") == 1 && s.told() == 1);
                assert!(!s.back(&q, &card));
            } else {
                until(|| s.back(&q, &card) && s.told() == 1);
                assert_eq!(s.wrote("the session has ended"), 0);
            }
        }
    }

    /// From now on typing takes until the flag is up.
    fn slow(s: &mut Shed) -> Arc<std::sync::atomic::AtomicBool> {
        let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (typed, flag) = (s.typed.clone(), up.clone());
        s.a.types = types_with(move |_: &str, text: &str| {
            typed.lock().unwrap().push(text.to_string());
            until(|| flag.load(Ordering::SeqCst));
            Ok(())
        });
        up
    }

    fn waits_on(e: anyhow::Error) {
        assert!(e.downcast_ref::<FirstThere>().is_some(), "{e:#}");
        assert_eq!(e.to_string(), format!("Not sent: your first answer is still on its way into boats: “{YES}” Your new one comes back on the card; if it doesn't, say it again."));
    }

    /// The user answers again while their first answer is still being typed: nothing more is
    /// typed. The same again is answered. Another one waits on the card until it is known what
    /// became of the first, and is one tap away then: the card says which it was.
    #[test]
    fn a_second_answer_waits_while_the_first_goes_in() {
        for (n, (looks, says_so, choices)) in [
            (Some(true), format!("Your first answer reached boats after all: \"{YES}\" Your new one isn't in: send it again if it should go in too. Seen"), vec![NO]),
            (Some(false), LOST.to_string(), vec![YES, NO]),
            (None, format!("Your first answer was typed into boats, and nobody can tell there whether it arrived: \"{YES}\" Your new one isn't in: send it again if it should go in too. Typed"), vec![NO]),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = shed(&says(&[looks]));
            s.a.arrivals.read = Duration::from_millis(100);
            let up = slow(&mut s);
            let (q, card) = s.asked(&format!("tw-land70{n}"));
            // (Answered from "On hold": it doesn't go back there.)
            s.d.change(|b, now| b.hold(&card, "after the oars are counted", "mac", now)).unwrap();
            let before = s.d.get(&card).unwrap().options.len();
            std::thread::scope(|t| {
                let first = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                assert_eq!(s.a.answer(&q.id, &own("yes, by name,  and the small boats first."), true).unwrap().status, "answered");
                waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
                waits_on(s.answer(&q, NO).unwrap_err());
                assert!(s.back(&q, &card), "the card is as it was");
                up.store(true, Ordering::SeqCst);
                assert_eq!(first.join().unwrap().unwrap().status, "answered");
            });
            let line = || s.d.get(&card).unwrap().again.map(|a| a.why).unwrap_or_default();
            until(|| s.back(&q, &card) && line() == says_so);
            let now = s.d.get(&card).unwrap();
            let labels: Vec<String> = now.options[before..].iter().map(|o| o.label.clone()).collect();
            assert_eq!((now.held(), now.back.is_some()), (false, looks == Some(false)), "{looks:?}: only a lost one rings");
            assert!(s.a.get(&q.id).unwrap().answered_once, "{looks:?}: it is theirs");
            assert_eq!(labels, choices, "{looks:?}");
            assert_eq!((s.typed.lock().unwrap().len(), s.requests.lock().unwrap().len(), s.looked_for()), (1, usize::from(looks != Some(false)), 1), "{looks:?}");
            // It stays, and the other one is typed when they send it.
            nap(200);
            assert!(s.back(&q, &card), "{looks:?}");
            s.answer(&q, NO).unwrap();
            assert_eq!(s.typed.lock().unwrap().clone(), [YES, NO], "{looks:?}");
        }
    }

    /// The first one again after another: that is their answer, and the card is over with it.
    #[test]
    fn the_first_answer_again_takes_back_the_other_one() {
        let mut s = shed(&says(&[Some(true)]));
        let up = slow(&mut s);
        let (q, card) = s.asked("tw-land71");
        std::thread::scope(|t| {
            let first = t.spawn(|| s.answer(&q, YES));
            until(|| s.typed.lock().unwrap().len() == 1);
            waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
            assert_eq!(s.a.answer(&q.id, &own(YES), true).unwrap().status, "answered");
            up.store(true, Ordering::SeqCst);
            first.join().unwrap().unwrap();
        });
        until(|| s.over(&q, &card));
        nap(100);
        assert_eq!((s.over(&q, &card), s.looked_for(), s.typed.lock().unwrap().len()), (true, 0, 1));
    }

    /// Two answers in the very same moment, each past its first look: one is typed.
    #[test]
    fn of_two_answers_at_once_one_is_typed() {
        let mut s = shed(&says(&[Some(true)]));
        let both = Arc::new(std::sync::Barrier::new(2));
        s.a.arrivals.places = Arc::new(move |_: &str| {
            both.wait();
            vec![]
        });
        let up = slow(&mut s);
        let (q, _) = s.asked("tw-land72");
        let set = s.a.get(&q.id).unwrap();
        let free = || Some(json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 5, "created_ms": 1 }));
        std::thread::scope(|t| {
            let all = [YES, NO].map(|words| {
                let (a, set) = (&s.a, &set);
                t.spawn(move || a.reply_to(set, &own(words), true, free()))
            });
            until(|| all.iter().any(|h| h.is_finished()));
            up.store(true, Ordering::SeqCst);
            let ended: Vec<bool> = all.into_iter().map(|h| h.join().unwrap().is_ok()).collect();
            assert_eq!(ended.iter().filter(|ok| **ok).count(), 1);
        });
        assert_eq!(s.typed.lock().unwrap().len(), 1);
    }

    /// The first one was answered with by the time the second gets there: nothing is typed.
    #[test]
    fn an_answer_that_was_overtaken_isnt_typed() {
        for gone in [false, true] {
            let mut s = shed(&says(&[Some(true)]));
            s.a.waits.card_ms = if gone { 0 } else { 30_000 };
            let (q, card) = s.asked(&format!("tw-land73{gone}"));
            let set = s.a.get(&q.id).unwrap();
            let r = Reply::to(&set, NO, None, &SessionStatus::Idle, true, crate::history::now_ms());
            s.answer(&q, YES).unwrap();
            if gone {
                until(|| s.over(&q, &card));
            }
            assert!(s.a.type_in(&q.session, r, NO.into(), None, false).unwrap_err().downcast_ref::<Late>().is_some(), "gone {gone}");
            assert_eq!(s.typed.lock().unwrap().clone(), [YES], "gone {gone}");
        }
    }

    /// Its session works by then, on the first answer: the second doesn't wait for that turn's end either.
    #[test]
    fn a_second_answer_isnt_left_waiting_beside_the_first() {
        let s = shed(&says(&[Some(false)]));
        let (q, _) = s.asked("tw-land74");
        let set = s.a.get(&q.id).unwrap();
        let reply = Reply::to(&set, YES, None, &SessionStatus::Idle, true, crate::history::now_ms());
        s.a.keep_going(Going::new(&q.session, reply, YES.into(), crate::history::now_ms()));
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 6, "created_ms": 1 });
        waits_on(s.a.reply_to(&set, &own(NO), true, Some(at_work.clone())).unwrap_err());
        assert!(s.a.waiting_answers().is_empty());
        // One that hangs for minutes keeps nobody from answering.
        s.a.inner.lock().unwrap().going[0].typed_ms -= GOING_IN_MS;
        assert_eq!(s.a.reply_to(&set, &own(NO), true, Some(at_work)).unwrap().state.phase, Phase::Queued);
    }

    /// The tower starts again before it is known: the first one counts as on its way still.
    #[test]
    fn a_second_answer_waits_after_a_restart_too() {
        let mut s = shed(&says(&[Some(false)]));
        (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
        let (q, _) = s.asked("tw-land75");
        s.answer(&q, YES).unwrap();
        // (It stopped as it typed: the card is open.)
        s.a.inner.lock().unwrap().sets[0] = q.clone();
        let there = says(&[Some(false)]);
        let mut next = shed(&there);
        next.a.arrivals.within = Duration::from_secs(30);
        restarted(&s, &next, live(SessionStatus::Idle));
        waits_on(next.a.answer(&q.id, &own(NO), true).unwrap_err());
        assert_eq!(next.a.answer(&q.id, &own(YES), true).unwrap().status, "answered");
        waits_on(next.a.answer(&q.id, &own(NO), true).unwrap_err());
        *there.lock().unwrap() = vec![Some(true)];
        until(|| next.requests.lock().unwrap().len() == 1 && next.a.waits_for_another(&q.id));
        nap(100);
        assert_eq!((next.a.get(&q.id).unwrap().state.phase, next.typed.lock().unwrap().len()), (Phase::Open, 0));
    }

    /// The session is restarted on an update while it rests. An answer on its way there holds that off for as long
    /// as nobody knows that it is in; one that waits, too. Once it is in, or its card is open again, it doesn't.
    #[test]
    fn a_restart_waits_for_an_answer_on_its_way() {
        for (n, comes) in [true, false].into_iter().enumerate() {
            for towers in [false, true] {
                let what = format!("comes {comes}, the tower's own {towers}");
                let there = says(&[None]);
                let mut s = shed(&there);
                let at = format!("tw-land31{n}{towers}");
                let (q, _) = s.asked(&at);
                // Seen as it is typed: nothing waits for the turn to end, and yet something is on its way.
                let (seen, me) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(None::<Asks>)));
                let (n, m, a, said) = (seen.clone(), me.clone(), at.clone(), there.clone());
                s.a.types = types_with(move |_: &str, _: &str| {
                    let asks = m.lock().unwrap().clone().unwrap();
                    n.lock().unwrap().push((asks.answer_waits(&a), asks.answer_on_its_way(&a)));
                    // (From here on its transcript is read: not there yet.)
                    *said.lock().unwrap() = vec![Some(false)];
                    Ok(())
                });
                s.a.arrivals.within = Duration::from_millis(400);
                *me.lock().unwrap() = Some(s.a.clone());
                assert!(!s.a.answer_on_its_way(&at), "{what}");
                let free = json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 5, "created_ms": 1 });
                s.a.reply_to(&s.a.get(&q.id).unwrap(), &own(YES), !towers, Some(free)).unwrap();
                assert_eq!(*seen.lock().unwrap(), [(false, true)], "{what}");
                if !towers {
                    assert!(!s.a.answer_waits(&at) && s.a.answer_on_its_way(&at), "{what}: it is still looked for");
                }
                if comes {
                    *there.lock().unwrap() = vec![Some(true)];
                }
                until(|| !s.a.answer_on_its_way(&at));
                assert_eq!(s.a.get(&q.id).is_some_and(|q| q.state.phase == Phase::Open), !towers && !comes, "{what}: only a lost one is asked again");
                *me.lock().unwrap() = None;
            }
        }
    }

    /// The restart begins after the session was looked at, before the first key: nothing is typed into it, and the
    /// answer waits for the end of that, wherever it came from. Then it goes in, once.
    #[test]
    fn an_answer_waits_for_a_restart_that_begins_just_then() {
        use crate::daemon::restart::hold_in_test;
        for (n, (waited, towers)) in [(false, false), (false, true), (true, false), (true, true)].into_iter().enumerate() {
            let what = format!("waited {waited}, the tower's own {towers}");
            let mut s = shed(&says(&[Some(true)]));
            let at = format!("tw-land32{n}");
            let (q, _) = s.asked(&at);
            // (Read right before it is noted as going in.)
            let (a, once) = (at.clone(), std::sync::atomic::AtomicBool::new(true));
            s.a.arrivals.places = Arc::new(move |_: &str| {
                if once.swap(false, Ordering::SeqCst) {
                    hold_in_test(&a, true);
                }
                vec![nothing_came()]
            });
            let t = |state: &str, turn: u64| json!({ "terminal_id": "x", "state": "live", "status": { "state": state }, "turn": turn, "created_ms": 1, "status_ms": crate::history::now_ms() });
            let set = s.a.get(&q.id).unwrap();
            let done = s.a.reply_to(&set, &own(YES), !towers, Some(t(if waited { "working" } else { "idle" }, 5))).unwrap();
            assert_eq!(done.state.phase, if waited { done.state.phase.clone() } else { Phase::Queued }, "{what}");
            let turn = if waited { 6 } else { 5 };
            for _ in 0..3 {
                s.a.seen(&at, &t("idle", turn), &SessionStatus::Idle);
            }
            assert!(s.typed.lock().unwrap().is_empty() && s.a.answer_waits(&at), "{what}: it waits");
            // (Nor is anything on its screen put away for it: that would be a key into the restart.)
            let goes = || s.a.reply_goes(&at, &SessionStatus::Idle, Some(turn), Some(1), t("idle", turn)["status_ms"].as_u64(), crate::history::now_ms());
            assert!(!goes(), "{what}: not while it is restarted");
            hold_in_test(&at, false);
            assert!(goes(), "{what}: afterwards");
            for _ in 0..3 {
                s.a.seen(&at, &t("idle", turn), &SessionStatus::Idle);
            }
            assert_eq!(s.typed.lock().unwrap().len(), 1, "{what}: once");
            until(|| !s.a.answer_on_its_way(&at));
            assert_eq!(s.told(), 0, "{what}: nobody hears that it didn't go in");
        }
    }

    /// The card's own way: what the first press says of its answer isn't noted on a card that is open for another one by then.
    #[test]
    fn a_card_opened_again_meanwhile_isnt_noted_as_answered() {
        let mut s = shed(&says(&[Some(true)]));
        let up = slow(&mut s);
        let (q, card) = s.asked("tw-land76");
        std::thread::scope(|t| {
            let press = |words: &str| {
                let carry = crate::daemon::decisions::Carry {
                    asks: &s.a,
                    send: &|_, _| bail!("nothing is queued for a question"),
                    agenda: &|_| unreachable!(),
                    reopen: &|_| unreachable!(),
                    accounts: &|_| unreachable!(),
                    plan: &|_, _, _| unreachable!(),
                };
                s.d.answer_with(&card, &json!({ "other": words }), true, &carry)
            };
            let first = t.spawn(move || press(YES).is_ok());
            until(|| s.typed.lock().unwrap().len() == 1);
            waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
            up.store(true, Ordering::SeqCst);
            assert!(first.join().unwrap());
        });
        let now = s.d.get(&card).unwrap();
        assert_eq!((s.back(&q, &card), now.answer.as_str(), now.via.len(), now.options.last().unwrap().label.as_str()), (true, "", 0, NO));
    }

    /// Typed, and the session took it neither time: a lost answer like any other, also when it
    /// didn't wait. It is looked for from when it was typed first, and closes its card when it comes.
    #[test]
    fn an_answer_the_session_didnt_take_may_come_late() {
        let not_taken = || anyhow::Error::new(NotStarted).context("it was typed twice, and the session took neither");
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        for waited in [false, true] {
            let there = says(&[Some(false)]);
            let mut s = shed(&there);
            s.a.arrivals.late = Duration::from_secs(20);
            s.a.types = types_with(move |_: &str, _: &str| Err(not_taken()));
            let session = format!("tw-land77{waited}");
            let (q, card) = s.asked(&session);
            let from = crate::history::now_ms();
            if waited {
                s.answer_in(&q, YES, at_work.clone()).unwrap();
                s.a.seen(&session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            } else {
                assert!(format!("{:#}", s.answer(&q, YES).unwrap_err()).starts_with("it was typed twice"));
            }
            until(|| s.back(&q, &card) && s.told() == 1);
            assert_eq!((s.d.get(&card).unwrap().again.unwrap().why.as_str(), s.looked_for()), (LOST, 1), "waited {waited}");
            let g = s.a.going(&q.id).unwrap();
            assert!(g.typed_ms >= from && g.typed_ms <= g.back_ms.unwrap() && g.typed.contains(YES), "{g:?}");
            *there.lock().unwrap() = vec![Some(true)];
            until(|| s.over(&q, &card) && s.looked_for() == 0);
            assert_eq!((s.requests.lock().unwrap().clone(), s.told()), (vec![YES.to_string()], 1), "waited {waited}");
        }
        // It is there, behind what stood in the input box: in, like any other. The user typed there: over, and
        // they have their words back (whoever pressed reads an error, and its card goes with the next look).
        for (n, hand) in [Hand::Behind, Hand::Theirs].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.types = types_with(move |_: &str, _: &str| Err(not_taken()));
            s.a.arrivals.by_hand = Arc::new(move |_: &str, _: &str, _: &[Place]| Some(hand));
            let (q, card) = s.asked(&format!("tw-land78{n}"));
            assert_eq!(s.answer(&q, YES).is_ok(), hand == Hand::Behind);
            until(|| s.looked_for() == 0);
            nap(150);
            assert_eq!((s.told(), s.requests.lock().unwrap().len(), s.over(&q, &card)), (usize::from(hand == Hand::Theirs), usize::from(hand == Hand::Behind), hand == Hand::Behind), "{hand:?}");
        }
    }

    /// Nothing was typed: whoever pressed reads why, and the card is as it was. Unless they gave
    /// another answer meanwhile, which was to stand on the card, or the same one, which was called
    /// answered (a phone that sends again: nobody reads what became of the first).
    #[test]
    fn an_answer_that_was_never_typed_leaves_the_card_as_it_was() {
        for (n, again) in [None, Some(NO), Some(YES)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            let up = slow(&mut s);
            let types = s.a.types.clone();
            s.a.types = types_with(move |to: &str, text: &str| types(to, text, &|_: &Value| Ok(())).and_then(|()| bail!("its session is working now")));
            let (q, card) = s.asked(&format!("tw-land79{n}"));
            std::thread::scope(|t| {
                let first = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                match again {
                    Some(YES) => assert_eq!(s.a.answer(&q.id, &own(YES), true).unwrap().status, "answered"),
                    Some(new) => waits_on(s.a.answer(&q.id, &own(new), true).unwrap_err()),
                    None => {}
                }
                up.store(true, Ordering::SeqCst);
                assert!(first.join().unwrap().unwrap_err().to_string().contains("working now"));
            });
            nap(50);
            assert!(s.back(&q, &card));
            let now = s.d.get(&card).unwrap();
            assert_eq!((s.told(), s.looked_for(), now.again.is_some()), if again.is_some() { (1, 1, true) } else { (0, 0, false) }, "{again:?}");
            assert!(again.is_none_or(|new| now.options.iter().any(|o| o.label == new)), "{again:?}");
        }
    }

    /// Herdr reports an error, and the answer went in all the same: it is in, at once or after it
    /// waited. Nobody reads that it isn't, and nothing is typed twice. A look that fails, or finds
    /// nothing, leaves the error as it is.
    #[test]
    fn an_error_after_the_answer_went_in_is_no_lost_answer() {
        for (n, (waited, there)) in [(false, Ok(Some(true))), (true, Ok(Some(true))), (false, Err(NoWord)), (false, Ok(None))].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(true)]));
            let types = s.a.types.clone();
            s.a.types = types_with(move |to: &str, text: &str| types(to, text, &|_: &Value| Ok(())).and_then(|()| bail!("hc send: no answer in time")));
            s.a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| there);
            let session = format!("tw-land174{n}");
            let (q, card) = s.asked(&session);
            let told = s.told();
            if waited {
                s.answer_in(&q, YES, json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 })).unwrap();
                s.a.seen(&session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            } else {
                assert_eq!(s.answer(&q, YES).is_ok(), there == Ok(Some(true)), "{there:?}");
            }
            nap(100);
            let is_in = there == Ok(Some(true));
            assert_eq!((s.over(&q, &card), s.told() - told, s.looked_for(), s.typed.lock().unwrap().len()), (is_in, 0, 0, 1), "waited {waited}, {there:?}");
            assert_eq!(s.requests.lock().unwrap().len(), usize::from(is_in), "waited {waited}, {there:?}");
        }
    }

    /// The answer was lost, and the user gives the same one in the session's own terminal,
    /// minutes later: its words are still those of the tower's, and the card is over all the same.
    #[test]
    fn the_same_words_by_hand_close_the_card() {
        use crate::daemon::typed::Whose;
        let (tower, now) = (Whose::Tower("reply".into()), crate::history::now_ms());
        let (s, q, card) = back_for_long(&says(&[Some(false)]), "tw-land80");
        s.a.inner.lock().unwrap().going[0].back_ms = Some(now - 3 * 60_000);
        for (whose, session, words) in [
            (&tower, "tw-land80", "Something else."),
            (&tower, "tw-land99", YES),
            (&Whose::Tower("the queue, for tower-harbour".into()), "tw-land80", YES),
            (&Whose::User, "tw-land80", YES),
        ] {
            assert!(!s.a.said_there(whose, session, words, Some(9), now), "{whose:?} {session} {words}");
        }
        assert!(s.back(&q, &card));
        let asked = s.a.requested.clone();
        let when = Arc::new(AtomicU64::new(0));
        let w = when.clone();
        let mut a = s.a.clone();
        a.requested = Arc::new(move |to: &str, words: &str, at: u64| {
            w.store(at, Ordering::SeqCst);
            asked(to, words, at);
        });
        assert!(a.said_there(&tower, "tw-land80", "yes, by name, and the small boats first.", Some(9), now + 5));
        assert!(s.over(&q, &card));
        assert_eq!((s.d.get(&card).unwrap().answer.as_str(), s.requests.lock().unwrap().len(), s.looked_for(), when.load(Ordering::SeqCst)), (YES, 1, 0, now + 5));
        assert!(!s.a.said_there(&tower, "tw-land80", YES, Some(10), now + 9), "once");
        // One that waited was typed with its question before it: by hand it comes without.
        for by_hand in [false, true] {
            let session = format!("tw-land82{by_hand}");
            let (s, q, card) = back_for_long(&says(&[Some(false)]), &session);
            // (A short one: longer ones are found in one another.)
            let (yes, typed) = ("Yes", "About \"Shall I sort it by name?\": Yes");
            {
                let mut i = s.a.inner.lock().unwrap();
                (i.going[0].typed, i.going[0].reply.text) = (typed.into(), yes.into());
            }
            assert!(s.a.said_there(&tower, &session, if by_hand { yes } else { typed }, Some(9), crate::history::now_ms()));
            assert!(s.over(&q, &card), "by hand {by_hand}");
        }
        // One that goes in as ever, and one whose card says that it is there: nothing of this.
        let (s, q, card) = back_for_long(&says(&[Some(false)]), "tw-land90");
        for (back_ms, told_ms) in [(None, None), (Some(now), Some(now))] {
            {
                let mut i = s.a.inner.lock().unwrap();
                (i.going[0].back_ms, i.going[0].told_ms) = (back_ms, told_ms);
            }
            assert!(!s.a.said_there(&tower, "tw-land90", YES, Some(9), now + 5), "{back_ms:?}");
        }
        assert!(s.back(&q, &card) && s.a.take_going(&s.a.going(&q.id).unwrap()).is_none(), "it is kept for the next answer");
        // As the tower tells its own typing from the user's: the same words count as its reply for
        // some minutes, also with more beside them, and as the user's own prompt after that.
        for (n, (minutes, said, whose)) in [
            (3, "Yes, by name, and the small boats first.", [&tower, &tower]),
            // (Behind its question it isn't found with more beside it: the user's own prompt then.)
            (3, "Yes, by name, and the small boats first. Then paint the pier.", [&tower, &Whose::User]),
            (3, "Paint the pier.", [&Whose::User; 2]),
            (30, YES, [&Whose::User; 2]),
        ]
        .into_iter()
        .enumerate()
        {
            for waited in [false, true] {
                let session = format!("tw-land89{n}{waited}");
                let (s, q, card) = back_for_long(&says(&[Some(false)]), &session);
                let typed = if waited { format!("About \"Shall I sort it by name?\": {YES}") } else { YES.to_string() };
                s.a.inner.lock().unwrap().going[0].typed = typed.clone();
                let mut log = crate::daemon::typed::Log::default();
                let (at, now) = (crate::history::now_ms() - minutes * 60_000, crate::history::now_ms());
                let id = log.note(&session, &typed, "reply", at);
                log.done(id, true, at + 900);
                let whose = whose[usize::from(waited)];
                assert_eq!(log.whose(&session, said, None, now), *whose, "{minutes} {said}, waited {waited}");
                let closed = if *whose == Whose::User { s.a.typed_there(&session, said, now) } else { s.a.said_there(whose, &session, said, Some(9), now) };
                assert!(closed && s.over(&q, &card), "{minutes} {said}, waited {waited}");
            }
        }
        // The same asked again since then is a question of its own.
        let (s, q, card) = back_for_long(&says(&[Some(false)]), "tw-land81");
        s.a.inner.lock().unwrap().sets[0].at_ms = crate::history::now_ms() + 1;
        assert!(!s.a.said_there(&tower, "tw-land81", YES, Some(9), crate::history::now_ms() + 5));
        assert!(s.back(&q, &card));
    }

    /// A look that fails says nothing: the next one does. Only when none works, nobody can tell.
    #[test]
    fn one_failed_look_decides_nothing() {
        type Look = Result<Option<bool>, NoWord>;
        let looks = |s: &mut Shed, all: &[Look]| {
            let all = Mutex::new(all.to_vec());
            s.a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| {
                let mut all = all.lock().unwrap();
                if all.len() > 1 { all.remove(0) } else { all[0] }
            });
        };
        let failed: Look = Err(NoWord);
        for (n, (all, back, unsure)) in [
            (vec![failed, Ok(Some(true))], false, 0),
            (vec![Ok(Some(false)), failed, failed, Ok(Some(true))], false, 0),
            (vec![failed, Ok(Some(false))], true, 0),
            (vec![Ok(Some(false)), failed], true, 0),
            (vec![failed], false, 1),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = shed(&says(&[Some(false)]));
            looks(&mut s, &all);
            s.a.arrivals.insist = Duration::ZERO;
            let (q, card) = s.asked(&format!("tw-land82{n}"));
            s.answer(&q, YES).unwrap();
            until(|| if back { s.back(&q, &card) && s.told() == 1 } else { s.over(&q, &card) && s.looked_for() == 0 });
            nap(50);
            assert_eq!((s.back(&q, &card), s.wrote("can't be told there")), (back, unsure), "{all:?}");
        }
        // At the next answer: the user waits for it, so it is made again at once.
        let (mut s, q, card) = back_for_long(&says(&[Some(false)]), "tw-land83");
        looks(&mut s, &[failed, failed, Ok(Some(true))]);
        assert_eq!(s.a.answer(&q.id, &own(YES), true).unwrap().status, "answered");
        assert!(s.over(&q, &card) && s.typed.lock().unwrap().len() == 1);
    }

    /// What counts as on its way in: until it is known that it isn't there, or that it is, and for some minutes at most.
    #[test]
    fn an_answer_is_on_its_way_for_a_while() {
        let now = crate::history::now_ms();
        let q = questions::text_set("tw-land91", "boats", ASKS, "");
        let g = Going::new("tw-land91", Reply::to(&q, YES, None, &SessionStatus::Idle, true, now), YES.into(), now);
        assert!(g.goes_in(now) && g.goes_in(now + GOING_IN_MS - 1) && !g.goes_in(now + GOING_IN_MS));
        assert!(!Going { back_ms: Some(now), ..g.clone() }.goes_in(now) && !Going { told_ms: Some(now), ..g }.goes_in(now));
    }

    /// The looks get rarer: each of them asks Herdr, on just the Mac that is busy.
    #[test]
    fn the_looks_get_rarer() {
        assert_eq!((pause(Duration::ZERO), pause(EVERY * 80), pause(EVERY * 4_000)), (EVERY, EVERY * 10, EVERY * 24));
    }

    /// A tower was asked first and had no word in time, so the user answered, and that answer was
    /// lost: the card is theirs. That tower's late word isn't typed over it, takes nothing back and
    /// settles nothing. Nor while their answer goes in.
    #[test]
    fn a_towers_late_word_never_answers_over_the_user() {
        let v = json!([{ "question": "Sort it by name?", "options": [{ "label": "By length", "why": "it fits", "choice": { "other": NO } }] }]);
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.late = Duration::from_secs(20);
        s.a.relays = Arc::new(|_: &str, _: &str, _: &str, _: &str| Ok(true));
        s.a.answers = Arc::new(|a: &Asks, id: &str| {
            let set = a.get(id).unwrap();
            let _ = a.reply_to(&set, &own(NO), false, Some(json!({ "state": "live", "status": { "state": "idle" }, "turn": 7 })));
        });
        let asked_first = |q: &QuestionSet| {
            let mut i = s.a.inner.lock().unwrap();
            let set = i.sets.iter_mut().find(|x| x.id == q.id).unwrap();
            (set.asks_tower, set.reason) = ("tower-harbour".into(), questions::NO_WORD.into());
        };
        let word = |id: &str, none: bool| s.a.recommend_from(Some("tower-harbour"), id, if none { &Value::Null } else { &v }, (!none).then_some("auto"), "", none, &questions::Said::default());
        let (q, card) = s.asked("tw-land84");
        asked_first(&q);
        assert!(late(&s.a.get(&q.id).unwrap()), "that tower could still answer it");
        let stays = |when: &str| {
            for none in [false, true] {
                let e = word(&q.id, none).unwrap_err().to_string();
                assert!(e.contains("theirs"), "{when}: {e}");
            }
            assert!(s.a.told_by_tower("tower-harbour", "tw-land84", "By length, please.").is_empty(), "{when}");
            assert_eq!((s.back(&q, &card), s.typed.lock().unwrap().iter().filter(|t| *t == NO).count()), (true, 0), "{when}");
        };
        let reply = Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, crate::history::now_ms());
        let g = Going::new("tw-land84", reply, YES.into(), crate::history::now_ms());
        s.a.keep_going(g.clone());
        stays("it goes in");
        s.a.take_going(&g);
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card) && s.told() == 1);
        stays("it was lost");
        // Also when nobody has a card of it any more, and nothing is looked for.
        s.a.inner.lock().unwrap().going.clear();
        stays("later");
        // Undecided still, or decided a moment ago: the same.
        s.a.inner.lock().unwrap().sets[0].state.decision = Decision::Deciding;
        assert!(s.a.told_by_tower("tower-harbour", "tw-land84", "By length, please.").is_empty());
        assert!(word(&q.id, false).unwrap_err().to_string().contains("theirs"));
        let e = s.a.reply_to(&s.a.get(&q.id).unwrap(), &own(NO), false, Some(json!({ "state": "live", "status": { "state": "idle" } }))).unwrap_err();
        assert!(e.downcast_ref::<Late>().is_some(), "{e:#}");
        assert_eq!(s.typed.lock().unwrap().clone(), [YES]);
    }

    /// The tower starts again while the session of a card that came back is at work: the card
    /// stays, however long that turn takes. So does one nobody answered.
    #[test]
    fn a_restart_leaves_a_card_that_came_back() {
        for answered in [true, false] {
            let session = format!("tw-land85{answered}");
            let s = shed(&says(&[Some(false)]));
            let (q, card) = s.asked(&session);
            if answered {
                s.answer(&q, YES).unwrap();
                until(|| s.back(&q, &card) && s.told() == 1);
            }
            let mut next = shed(&says(&[Some(false)]));
            next.a.waits.words_ms = 60;
            restarted(&s, &next, live(SessionStatus::Working));
            next.a.seen(&session, &json!({ "turn": 6, "created_ms": 1 }), &SessionStatus::Working);
            nap(300);
            next.a.seen(&session, &json!({ "turn": 6, "created_ms": 1 }), &SessionStatus::Working);
            nap(150);
            assert!(next.a.get(&q.id).is_some_and(|s| s.state.phase == Phase::Open && s.answered_once == answered));
            assert_eq!(next.a.list().len(), 1);
            // As the next answer to it keeps it, too, when that is taken back.
            assert!(next.a.list().iter().all(|c| SavedSet::of(c).into_set().answered_once == answered));
        }
    }

    /// An answer the user took back never went in: its card is as it was, also for the tower that was asked first, and on hold when it was.
    #[test]
    fn a_card_whose_answer_was_taken_back_is_as_it_was() {
        let s = shed(&says(&[Some(false)]));
        let (q, card) = s.asked("tw-land87");
        s.d.change(|b, now| b.hold(&card, "after the oars are counted", "mac", now)).unwrap();
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 6, "created_ms": 1 });
        s.answer_in(&q, YES, at_work).unwrap();
        s.a.take_back(&q.id, &Word::Tap).unwrap();
        let (set, now) = (s.a.get(&q.id).unwrap(), s.d.get(&card).unwrap());
        assert!(s.back(&q, &card) && !set.answered_once && !s.a.users_by_now(&set));
        assert!(now.held() && now.back.is_none() && now.again.is_some());
    }

    /// The first answer was lost, and another one waits for the turn's end. The first comes after
    /// all: the other one is still the user's word, and goes in.
    #[test]
    fn an_answer_that_waits_goes_in_beside_a_late_first() {
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.late = Duration::from_secs(20);
        let (q, card) = s.asked("tw-land88");
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card) && s.told() == 1);
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 6, "created_ms": 1 });
        s.answer_in(&q, NO, at_work).unwrap();
        *there.lock().unwrap() = vec![Some(true)];
        nap(150);
        assert_eq!((s.a.waiting_answers().len(), s.looked_for(), s.requests.lock().unwrap().len()), (1, 0, 0));
        s.a.seen("tw-land88", &json!({ "turn": 7, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
        until(|| s.over(&q, &card));
        let typed = s.typed.lock().unwrap().clone();
        assert!(typed.len() == 2 && typed[1].ends_with(NO) && s.requests.lock().unwrap().clone() == [NO], "{typed:?}");
    }

    /// The user can't know that an answer was lost: their phone rings for it, which it does for
    /// `back`. It does nothing else: the card is open, not on hold, also when it was answered from
    /// there. That the first one is there after all is said to whoever is at it: no ring.
    #[test]
    fn a_lost_answer_rings_the_phone_and_leaves_no_hold() {
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.read = Duration::from_millis(400);
        let (q, card) = s.asked("tw-land86");
        s.d.change(|b, now| b.hold(&card, "after the oars are counted", "mac", now)).unwrap();
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card) && s.told() == 1);
        let now = s.d.get(&card).unwrap();
        assert!(!now.held() && now.back == now.again && now.back.as_ref().unwrap().why == LOST, "{now:?}");
        let list = s.d.list(None, false);
        assert_eq!((list["decisions"].as_array().unwrap().len(), list["decisions"][0]["back"]["why"].as_str(), list["decisions"][0]["hold"].is_null()), (1, Some(LOST), true));
        assert!(s.d.change(|b, _| b.came_back.is_empty()), "no rule for held cards has a part in it");
        *there.lock().unwrap() = vec![Some(true)];
        s.a.answer(&q.id, &own(NO), true).unwrap_err();
        let now = s.d.get(&card).unwrap();
        assert!(now.back.is_none() && now.again.unwrap().why.starts_with("Your first answer reached"));
    }

    /// The tower's own answer isn't the user's: nothing comes back to them.
    #[test]
    fn the_towers_own_answer_is_not_looked_for() {
        let s = shed(&says(&[Some(false)]));
        let (q, _) = s.asked("tw-land7");
        let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": YES }), attachments: vec![] }];
        s.a.reply_to(&q, &answer, false, Some(json!({ "state": "live", "status": { "state": "idle" }, "turn": 5 }))).unwrap();
        assert_eq!((s.looked_for(), s.typed.lock().unwrap().len()), (0, 1));
    }

    /// What `questions.json` keeps of `s`, read by the next tower (`next`), whose sessions are as `look` says.
    fn restarted(s: &Shed, next: &Shed, look: Terminal) {
        let kept = {
            let i = s.a.inner.lock().unwrap();
            Saved { sets: i.sets.iter().map(SavedSet::of).collect(), going: i.going.clone(), ready_checked: true, ..Default::default() }
        };
        let kept: Saved = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
        next.a.restore_from(kept, &mut |_: &str| look.clone(), &|_| false, crate::history::now_ms());
    }

    fn live(status: SessionStatus) -> Terminal {
        Terminal::Live { created_ms: Some(1), status, turn: None }
    }

    /// A session's transcript in a file of its own, and where it ended before the answer.
    fn transcript(name: &str) -> (std::path::PathBuf, Place) {
        let p = std::env::temp_dir().join(format!("tower-left-{}-{name}.jsonl", std::process::id()));
        std::fs::write(&p, "{\"type\":\"summary\"}\n").unwrap();
        (p.clone(), Place::of(&p, true))
    }

    /// `text` came in there, said by a person.
    fn came_in(p: &std::path::Path, text: &str) {
        use std::io::Write;
        let line = json!({ "type": "user", "origin": { "kind": "human" }, "timestamp": "2027-03-01T10:00:00.000Z", "message": { "role": "user", "content": text } });
        writeln!(std::fs::OpenOptions::new().append(true).open(p).unwrap(), "{line}").unwrap();
    }

    /// The session ends as its answer goes in, gone from Herdr or finished and still listed. Asked
    /// as it really is, by what Herdr says of it and what its transcript has.
    #[test]
    fn a_session_that_ended_says_by_its_transcript_whether_the_answer_came() {
        for (n, (finished, there)) in [(false, false), (false, true), (true, false), (true, true)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            let (p, from) = transcript(&format!("ends{n}"));
            let look = move |_: &str| if finished { crate::hc::Lookup::Found(json!({ "state": "finished", "status": null })) } else { crate::hc::Lookup::Gone };
            s.a.arrivals.places = Arc::new(move |_: &str| vec![from.clone()]);
            s.a.arrivals.there = Arc::new(move |a: &str, text: &str, from: &[Place]| arrived::behind_by(&look, a, text, from));
            let answered = s.typed.clone();
            s.a.finds = Arc::new(move |a: &str| if answered.lock().unwrap().is_empty() { is("idle") } else { look(a) });
            let (types, file) = (s.a.types.clone(), p.clone());
            s.a.types = types_with(move |to: &str, text: &str| {
                if there {
                    came_in(&file, text);
                }
                types(to, text, &|_: &Value| Ok(()))
            });
            let (q, card) = s.asked(&format!("tw-land170{n}"));
            let told = s.told();
            s.answer(&q, YES).unwrap();
            until(|| s.looked_for() == 0);
            nap(120);
            let at = format!("finished {finished}, there {there}");
            assert_eq!((s.over(&q, &card), s.told() - told, s.requests.lock().unwrap().len()), (true, usize::from(!there), usize::from(there)), "{at}");
            assert_eq!((s.wrote("the session has ended"), s.wrote("can't be told")), (usize::from(!there), 0), "{at}");
            assert!(there || s.user.lock().unwrap()[told].ends_with(&format!("Your reply to boats didn't go in: it has ended.\n\nYou wrote: \"{YES}\"")), "{at}: {:?}", s.user.lock().unwrap());
            let _ = std::fs::remove_file(p);
        }
    }

    /// The tower stopped with an answer on its way, and its session is over at the next start: what
    /// that left says whether it came, also when another session has its address by now. Told once.
    #[test]
    fn a_session_that_is_over_after_a_restart_says_whether_the_answer_came() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Left {
            /// Nothing of the answer.
            Nothing,
            /// The answer.
            It,
            /// The answer behind what stood in the input box.
            Behind,
            /// A transcript that wasn't surely its own.
            Unsure,
        }
        let another = || Terminal::Live { created_ms: Some(2), status: SessionStatus::Idle, turn: None };
        let mut n = 0;
        for (left, looks, other, back) in [
            (Left::Nothing, Terminal::Gone, false, false),
            (Left::Nothing, another(), false, false),
            (Left::Nothing, Terminal::Gone, true, false),
            (Left::Nothing, Terminal::Gone, false, true),
            (Left::It, Terminal::Gone, false, false),
            (Left::It, another(), true, false),
            (Left::Behind, Terminal::Gone, false, false),
            (Left::Unsure, Terminal::Gone, false, false),
        ] {
            n += 1;
            let mut s = shed(&says(&[Some(false)]));
            let (p, from) = transcript(&format!("restart{n}"));
            let from = if left == Left::Unsure { Place::of(&p, false) } else { from };
            s.a.arrivals.places = Arc::new(move |_: &str| vec![from.clone()]);
            // (Its card is back before the stop, or it is looked for still.)
            s.a.arrivals.within = if back { Duration::from_millis(50) } else { Duration::from_secs(30) };
            (s.a.arrivals.late, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, card) = s.asked(&format!("tw-land171{n}"));
            s.answer(&q, YES).unwrap();
            if other {
                waits_on(s.a.the_one(&q, NO, false, |_, _| panic!("one goes in already")).unwrap_err());
            }
            if back {
                until(|| s.back(&q, &card));
            }
            match left {
                Left::It => came_in(&p, YES),
                Left::Behind => came_in(&p, &format!("and then {YES}")),
                Left::Nothing | Left::Unsure => {}
            }
            let mut next = shed(&says(&[Some(false)]));
            next.a.arrivals.by_hand = Arc::new(arrived::by_hand);
            restarted(&s, &next, looks.clone());
            nap(120);
            let at = format!("{left:?} {looks:?} other {other} back {back}");
            let lost = left == Left::Nothing && !back;
            assert_eq!((next.told(), next.looked_for(), next.a.list().len()), (usize::from(lost || other), 0, 0), "{at}: {:?}", next.user.lock().unwrap());
            let what = (next.wrote("the session has ended"), next.wrote("reached it before it ended"), next.wrote("can't be told any more"));
            assert_eq!(what, (usize::from(lost), usize::from(matches!(left, Left::It | Left::Behind)), usize::from(left == Left::Unsure)), "{at}");
            let end = match (lost, other) {
                (true, false) => format!("Your reply to boats didn't go in: it has ended.\n\nYou wrote: \"{YES}\""),
                (true, true) => format!("You wrote: \"{YES}\"\n\nAnd since then: \"{NO}\""),
                (false, true) => format!("Your new answer to boats didn't go in: it has ended.\n\nYou wrote: \"{NO}\""),
                (false, false) => String::new(),
            };
            assert!(next.user.lock().unwrap().iter().all(|said| said.ends_with(&end)), "{at}: {:?}", next.user.lock().unwrap());
            let _ = std::fs::remove_file(p);
        }
    }

    /// The tower stops before it knew: the next one looks again. Lost, or
    /// nobody can tell: a card. There: none. Its session over, or another in
    /// its place, and it isn't in what that left: no card, their words back.
    #[test]
    fn a_restart_in_between_looks_again() {
        for (n, (looks, terminal, back)) in [
            (Some(false), live(SessionStatus::Working), true),
            (Some(false), live(SessionStatus::Idle), true),
            (Some(true), live(SessionStatus::Working), false),
            (Some(true), live(SessionStatus::Idle), false),
            (None, live(SessionStatus::Idle), true),
            (Some(false), Terminal::Gone, false),
            (Some(false), Terminal::Live { created_ms: Some(2), status: SessionStatus::Idle, turn: None }, false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, _) = s.asked(&format!("tw-land8{n}"));
            s.answer(&q, YES).unwrap();
            let next = shed(&says(&[looks]));
            restarted(&s, &next, terminal.clone());
            let over = !matches!(terminal, Terminal::Live { created_ms: Some(1), .. });
            // (One whose card came back is kept for the next answer to it.)
            until(|| (next.looked_for(), next.a.list().len(), next.told()) == (usize::from(back), usize::from(back), usize::from(back || over)));
            nap(80);
            assert_eq!(next.a.get(&q.id).is_some_and(|s| s.state.phase == Phase::Open), back, "{looks:?} {terminal:?}");
            let at = format!("{looks:?} {terminal:?}");
            assert_eq!((next.a.list().len(), next.told(), next.typed.lock().unwrap().len()), (usize::from(back), usize::from(back || over), 0), "{at}");
            assert_eq!(next.wrote("its question is over (the session has ended)"), usize::from(over), "{at}");
            assert_eq!(next.requests.lock().unwrap().len(), usize::from(looks == Some(true)), "{at}");
            if back {
                assert_eq!(next.d.list(None, false)["decisions"].as_array().unwrap().len(), 1, "{at}: one card");
            }
        }
    }

    /// The tower stopped as it typed: its card is still open at the next
    /// start. It goes when the answer is there, and stays, saying so, when it
    /// isn't. The same question asked again since then stays as it is.
    #[test]
    fn a_tower_that_stopped_as_it_typed_leaves_no_answered_card_open() {
        for (n, (looks, asked_since, open)) in [(Some(true), false, false), (Some(false), false, true), (Some(true), true, true)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, _) = s.asked(&format!("tw-land10{n}"));
            s.answer(&q, YES).unwrap();
            {
                let mut i = s.a.inner.lock().unwrap();
                i.sets[0] = q.clone();
                if asked_since {
                    i.sets[0].at_ms = crate::history::now_ms() + 5;
                }
            }
            let next = shed(&says(&[looks]));
            restarted(&s, &next, live(SessionStatus::Idle));
            let lost = usize::from(looks == Some(false));
            until(|| (next.looked_for(), next.a.list().len(), next.told()) == (lost, usize::from(open), lost));
            nap(80);
            let at = format!("{looks:?} asked since {asked_since}");
            assert_eq!((next.a.list().len(), next.told()), (usize::from(open), lost), "{at}");
            assert_eq!(next.d.list(None, false)["decisions"].as_array().unwrap().len(), usize::from(open), "{at}: one card at most");
        }
    }

    /// A dialog the user answered with keys, its session blocked.
    fn dialog(s: &Shed, session: &str) -> (QuestionSet, String) {
        let mut set = super::super::command_tests::prompt(session, "node scripts/count.js boats");
        set.at_ms = crate::history::now_ms();
        let set = s.a.upsert(set);
        s.a.escalate(&set.id, "the user's to say");
        let card = s.d.for_question(&set.id)[0].clone();
        s.a.transition(&set.id, &Ev::Answer { by: Answerer::User }).unwrap();
        s.a.transition(&set.id, &Ev::Submitted).unwrap();
        (s.a.get(&set.id).unwrap(), card)
    }

    /// Herdr says nothing as the dialog is looked at again: that is no word on it, so the next look
    /// decides. Only when none has one for a while, the card is open again and says just that.
    #[test]
    fn a_dialog_nobody_could_look_at_is_not_said_to_stand_there() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Then {
            Stands,
            Gone,
            Silent,
            /// Silent, and the dialog's call has its result: nobody needs to look.
            Answered,
        }
        for (n, then) in [Then::Stands, Then::Gone, Then::Silent, Then::Answered].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.arrivals.late = Duration::from_millis(if then == Then::Silent { 60 } else { 20_000 });
            s.a.arrivals.look = Arc::new(|a: &Asks, address: &str| drop(a.refresh(address)));
            s.a.arrivals.result = Arc::new(move |_: &QuestionSet, _: u64| (then == Then::Answered).then_some(true));
            let session = format!("tw-land11{n}");
            let (set, card) = dialog(&s, &session);
            let (looks, shows) = (AtomicU64::new(0), set.clone());
            s.a.looks = Arc::new(move |_: &str| match then {
                Then::Stands if looks.fetch_add(1, Ordering::SeqCst) > 1 => Shown::Dialog(Box::new(shows.clone())),
                Then::Gone if looks.fetch_add(1, Ordering::SeqCst) > 1 => Shown::Nothing,
                _ => Shown::Unknown("too slow".into()),
            });
            let told = s.told();
            s.a.keyed_in(&set, "Yes", crate::history::now_ms());
            until(|| s.looked_for() == 0);
            nap(100);
            if matches!(then, Then::Gone | Then::Answered) {
                assert!(s.over(&set, &card) && s.told() == told, "{then:?}: nothing is claimed");
                continue;
            }
            until(|| s.told() > told);
            let why = if then == Then::Stands { "Your answer didn't go in, and the dialog still stands there: \"Yes\"" } else { "Your answer may not have gone in, Herdr doesn't say what its session shows: \"Yes\"" };
            assert!(s.back(&set, &card), "{then:?}");
            assert_eq!((s.d.get(&card).unwrap().again.unwrap().why.as_str(), s.told()), (why, told + 1), "{then:?}");
        }
    }

    /// A dialog is judged by its result. It still stands there without one:
    /// its card is open again. It is gone, and has none yet (the command
    /// runs): nothing is claimed.
    #[test]
    fn a_dialog_is_judged_by_its_result() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Now {
            Stands,
            Gone,
        }
        for (n, (result, now)) in [(None, Now::Stands), (None, Now::Gone), (Some(true), Now::Gone), (Some(false), Now::Gone), (Some(true), Now::Stands), (Some(false), Now::Stands)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            let looks = Arc::new(AtomicU64::new(0));
            let l = looks.clone();
            s.a.arrivals.result = Arc::new(move |_: &QuestionSet, _: u64| result);
            s.a.arrivals.look = Arc::new(move |a: &Asks, address: &str| {
                l.fetch_add(1, Ordering::SeqCst);
                if now == Now::Stands {
                    // (Read again: a dialog that was closed as answered is a new one.)
                    let mut set = super::super::command_tests::prompt(address, "node scripts/count.js boats");
                    set.at_ms = crate::history::now_ms();
                    a.upsert(set);
                }
            });
            let session = format!("tw-land9{n}");
            let (set, card) = dialog(&s, &session);
            let told = s.told();
            if now == Now::Gone {
                s.a.seen(&session, &Value::Null, &SessionStatus::Working);
            }
            s.a.keyed_in(&set, "Yes", crate::history::now_ms());
            until(|| s.looked_for() == 0);
            nap(150);
            let at = format!("{result:?} {now:?}");
            match (result, now) {
                (None, Now::Stands) => {
                    assert!(s.back(&set, &card), "{at}");
                    assert_eq!((s.d.get(&card).unwrap().again.unwrap().why.as_str(), s.told()), ("Your answer didn't go in, and the dialog still stands there: \"Yes\"", told + 1), "{at}");
                    assert_eq!(s.a.get(&set.id).unwrap().recommendations, set.recommendations, "{at}: a dialog has its own answers");
                }
                // The very same asked once more is a question of its own.
                (Some(_), Now::Stands) => assert_eq!((s.a.get(&set.id).unwrap().state.phase.clone(), s.d.get(&card).unwrap().closed_ms.is_some()), (Phase::Open, true), "{at}"),
                _ => {
                    assert!(s.over(&set, &card), "{at}");
                    let late = usize::from(result == Some(false));
                    assert_eq!((s.told() - told, s.wrote("came too late: its dialog was over already")), (late, late), "{at}");
                }
            }
        }
    }

    /// The tower stops while an answer that waited is taken out to be typed (Herdr may take seconds
    /// to say where its transcript ends, and the file is written meanwhile for another session): it
    /// waits still in the file, and is typed once after the start. Stopped with the first key, it
    /// is noted as going in, and only looked for. A tower's own as well.
    #[test]
    fn an_answer_that_waited_is_in_the_file_until_it_is_noted_as_going_in() {
        for own in [false, true] {
            let mut s = shed(&says(&[Some(true)]));
            let session = format!("tw-land172{own}");
            let file = std::env::temp_dir().join(format!("tower-waited-{}-{own}.json", std::process::id()));
            s.a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
            let kept: Arc<Mutex<Vec<String>>> = Arc::default();
            let stop = |a: &Asks, k: &Arc<Mutex<Vec<String>>>, f: &std::path::Path| {
                a.save();
                k.lock().unwrap().push(std::fs::read_to_string(f).unwrap());
            };
            let (a, k, f) = (s.a.clone(), kept.clone(), file.clone());
            s.a.arrivals.places = Arc::new(move |_: &str| {
                stop(&a, &k, &f);
                vec![nothing_came()]
            });
            let (a, k, f) = (s.a.clone(), kept.clone(), file.clone());
            s.a.types = types_with(move |_: &str, _: &str| {
                stop(&a, &k, &f);
                Ok(())
            });
            let (q, _) = s.asked(&session);
            if own {
                // (Its card is over by then, and only the answer has the question.)
                s.a.inner.lock().unwrap().sets.clear();
                let r = Reply { created_ms: Some(1), turn: Some(4), ..Reply::to(&q, YES, None, &SessionStatus::Working, false, crate::history::now_ms()) };
                s.a.inner.lock().unwrap().replies.insert(session.clone(), r);
            } else {
                s.answer_in(&q, YES, json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 })).unwrap();
            }
            let ends = |a: &Asks| a.seen(&session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            ends(&s.a);
            assert!(s.a.inner.lock().unwrap().taken.is_empty() && !std::fs::read_to_string(&file).unwrap().contains(&format!("\"replies\":{{\"{session}")), "it waits no more");
            let kept: Vec<Saved> = kept.lock().unwrap().iter().map(|k| serde_json::from_str(k).unwrap()).collect();
            let places: Vec<_> = kept.iter().map(|k| (k.replies.len(), k.going.len())).collect();
            assert_eq!(places, vec![(1, 0), (0, 1)], "own {own}");
            for (n, kept) in kept.into_iter().enumerate() {
                let next = shed(&says(&[Some(true)]));
                next.a.restore_from(kept, &mut |_: &str| live(SessionStatus::Idle), &|_| false, crate::history::now_ms());
                assert_eq!(next.a.waiting_answers().len(), usize::from(n == 0), "stopped at {n}");
                ends(&next.a);
                until(|| next.looked_for() == 0);
                nap(60);
                let typed = next.typed.lock().unwrap().clone();
                assert!(typed.len() == usize::from(n == 0) && typed.iter().all(|t| t.ends_with(YES)), "stopped at {n}: {typed:?}");
                assert!(next.told() == 0 && next.a.get(&q.id).is_none_or(|s| s.state.phase != Phase::Open), "stopped at {n}: answered");
            }
            let _ = std::fs::remove_file(file);
        }
    }

    /// One that waited and isn't the one that goes in any more waits no longer either.
    #[test]
    fn an_answer_that_waited_and_is_not_typed_waits_no_more() {
        let s = shed(&says(&[Some(true)]));
        let (q, _) = s.asked("tw-land173");
        s.answer_in(&q, YES, json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 })).unwrap();
        // The same words went in by another way in that moment.
        let r = s.a.inner.lock().unwrap().replies["tw-land173"].clone();
        s.a.keep_going(Going::new("tw-land173", r, YES.into(), crate::history::now_ms()));
        s.a.seen("tw-land173", &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
        let i = s.a.inner.lock().unwrap();
        assert_eq!((i.taken.len(), i.replies.len(), s.typed.lock().unwrap().len()), (0, 0, 0));
    }

    /// Claude Code had refused the command by itself when their yes came: they hear that it was
    /// not done, and what it was. Not after a no, not of a question (nobody can tell why that is
    /// over), and not when its session's card says so already.
    #[test]
    fn a_yes_that_came_after_claude_code_refused_is_told() {
        for (n, (words, kind, card_says, told)) in [("Yes", "claude-permission", false, 1), ("No", "claude-permission", false, 0), ("No, count the oars instead", "claude-permission", false, 1), ("Yes", "claude-ask", false, 0), ("Yes", "claude-permission", true, 0)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.arrivals.result = Arc::new(|_: &QuestionSet, _: u64| Some(false));
            s.a.arrivals.look = Arc::new(|_: &Asks, _: &str| {});
            let session = format!("tw-land16{n}");
            let (set, card) = dialog(&s, &session);
            s.a.inner.lock().unwrap().sets[0].kind = kind.into();
            // (Something of theirs stood on it still, which this answer took the place of.)
            let back = Said::default();
            let b = back.clone();
            s.d.on_back(move |_, line| b.lock().unwrap().push(line.to_string()));
            s.d.change(|b, now| {
                let at = b.read_words(&card, OLDER, &[], now).unwrap();
                b.words_read(&card, at, true).unwrap();
                b.not_in(&card, at, "its dialog can't be read right now", now);
                b.answers_else(&card, now);
                b.answers_in(&card);
            });
            // (Known by its card, which is gone by the time it is looked at.)
            let g = Going::new(&session, Reply::to(&s.a.get(&set.id).unwrap(), words, None, &SessionStatus::Blocked, true, crate::history::now_ms()), String::new(), crate::history::now_ms());
            s.a.seen(&session, &Value::Null, &SessionStatus::Working);
            if card_says {
                let mut stopped = questions::text_set(&session, "boats", ASKS, "");
                (stopped.at_ms, stopped.created_ms, stopped.context) = (crate::history::now_ms(), Some(1), format!("Counting; {}: Count the boats", withdrawn::BEFORE));
                s.a.asked_after(stopped, true);
            }
            let before = s.told();
            s.a.keep_going(g.clone());
            s.a.look_at_dialog(&g);
            let now: Vec<String> = s.user.lock().unwrap()[before..].to_vec();
            assert_eq!(now.len(), told, "{words}, {kind}, {card_says}: {now:?}");
            assert!(now.iter().all(|l| l.contains("came too late: Claude Code had refused the command by itself already") && l.contains(&set.title) && l.ends_with(&format!("Your answer: \"{words}\""))), "{now:?}");
            // Theirs again wherever that answer came too late, also when its session's card says so.
            let back = back.lock().unwrap().clone();
            assert_eq!(back.len(), usize::from(told == 1 || card_says), "{words}, {kind}, {card_says}: {back:?}");
            assert!(back.iter().all(|l| l.contains("you gave another answer meanwhile, and that one came too late") && l.ends_with(&format!("You wrote: \"{OLDER}\""))), "{back:?}");
        }
    }

    /// Words that were read on a card first, and then typed and not taken: the card is open again
    /// with the line that says so, and they hear of it once.
    #[test]
    fn words_read_first_and_not_taken_are_told_once() {
        for (n, words) in [YES.to_string(), format!("yes, why not? {} and the oars last", "Paint the pier, then count the boats. ".repeat(8))].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            s.a.types = types_with(|_: &str, _: &str| Err(anyhow::Error::new(NotStarted)));
            let session = format!("tw-land18{n}");
            let (q, card) = s.asked(&session);
            let body = json!({ "other": words, "by": "mac" });
            let (a, d, c, b) = (s.a.clone(), s.d.clone(), card.clone(), body.clone());
            let answer = move || {
                let carry = crate::daemon::decisions::Carry {
                    asks: &a,
                    send: &|_, _| bail!("nothing is queued for a question"),
                    agenda: &|_| unreachable!(),
                    reopen: &|_| unreachable!(),
                    accounts: &|_| unreachable!(),
                    plan: &|_, _, _| unreachable!(),
                };
                d.answer_with(&c, &b, true, &carry)
            };
            // (What is told of a card and what of an answer: both are the user's.)
            let user = s.user.clone();
            s.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
            let told = s.told();
            let reads: crate::daemon::askback::Reads = Arc::new(|_: &str, _: &str| Ok(true));
            let then = crate::daemon::askback::Then { answer: Box::new(answer), ask: Box::new(|_, _| panic!("it asks nothing")) };
            let read = crate::daemon::askback::first(&s.d, &card, &body, true, reads.clone(), then);
            if read.is_none() {
                assert_eq!(words, YES, "only a plain answer isn't read first");
                continue;
            }
            until(|| Arc::strong_count(&reads) == 1);
            nap(150);
            let now: Vec<String> = s.user.lock().unwrap()[told..].to_vec();
            assert!(s.back(&q, &card), "{now:?}");
            let line = s.d.get(&card).unwrap().again.unwrap().why;
            assert!(now.len() == 1 && now[0].contains("didn't reach it") && line.contains("Your answer didn't reach the session"), "{line:?}: {now:?}");
        }
    }

    /// Words read first; while they are typed the same come once more (a phone that sends twice),
    /// and Herdr reports an error that may mean anything: they hear of it once.
    #[test]
    fn words_given_twice_and_an_error_are_told_once() {
        for twice in [false, true] {
            let words = format!("yes, why not? {} and the oars last", "Paint the pier, then count the boats. ".repeat(8));
            let mut s = shed(&says(&[Some(false)]));
            let (q, card) = s.asked(&format!("tw-land19{twice}"));
            let me: Arc<Mutex<Option<Asks>>> = Arc::default();
            let (m, set, w, typed) = (me.clone(), q.id.clone(), words.clone(), Arc::new(Mutex::new(0)));
            s.a.types = types_with(move |_: &str, _: &str| {
                *typed.lock().unwrap() += 1;
                if twice && *typed.lock().unwrap() == 1 {
                    let a = m.lock().unwrap().clone().unwrap();
                    a.answer(&set, &own(&w), true).ok();
                }
                bail!("hc send: no answer in time")
            });
            *me.lock().unwrap() = Some(s.a.clone());
            let user = s.user.clone();
            s.d.on_back(move |_, line| user.lock().unwrap().push(line.to_string()));
            let body = json!({ "other": words, "by": "phone:1" });
            let (a, d, c, b) = (s.a.clone(), s.d.clone(), card.clone(), body.clone());
            let answer = move || {
                let carry = crate::daemon::decisions::Carry {
                    asks: &a,
                    send: &|_, _| bail!("nothing is queued for a question"),
                    agenda: &|_| unreachable!(),
                    reopen: &|_| unreachable!(),
                    accounts: &|_| unreachable!(),
                    plan: &|_, _, _| unreachable!(),
                };
                d.answer_with(&c, &b, true, &carry)
            };
            let told = s.told();
            let reads: crate::daemon::askback::Reads = Arc::new(|_: &str, _: &str| Ok(true));
            let then = crate::daemon::askback::Then { answer: Box::new(answer), ask: Box::new(|_, _| panic!("it asks nothing")) };
            crate::daemon::askback::first(&s.d, &card, &body, true, reads.clone(), then).unwrap();
            until(|| Arc::strong_count(&reads) == 1);
            nap(150);
            let now: Vec<String> = s.user.lock().unwrap()[told..].to_vec();
            assert!(now.len() == 1 && now[0].contains("and the oars last") && s.back(&q, &card), "twice {twice}: {now:?}");
        }
    }

    /// A newer answer that stands on its card only, as the first one is there or was lost: the session asks
    /// something else, or ends, or the PR it asked about is merged, and the card goes. The user has that answer back,
    /// once. Not when they answered that card since, or dismissed it.
    #[test]
    fn a_newer_answer_that_only_its_card_had_comes_back_with_it() {
        for (n, (first, then)) in [Some(true), Some(false)].into_iter().flat_map(|f| ["asks", "ends", "settled", "answered", "dismissed"].map(|t| (f, t))).enumerate() {
            let mut s = shed(&says(&[first]));
            s.a.arrivals.read = Duration::ZERO;
            let up = slow(&mut s);
            let session = format!("tw-land190{n}");
            let (q, card) = s.asked(&session);
            std::thread::scope(|t| {
                let one = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
                up.store(true, Ordering::SeqCst);
                one.join().unwrap().unwrap();
            });
            until(|| s.back(&q, &card) && s.d.get(&card).unwrap().options.iter().any(|o| o.label == NO) && s.told() == usize::from(first == Some(false)));
            let told = s.told();
            let gone = json!({ "turn": 9, "created_ms": 1 });
            match then {
                "answered" => drop(s.answer(&q, "By length, then.").unwrap()),
                "dismissed" => drop(s.a.dismiss(&q.id).unwrap()),
                _ => {}
            }
            if then == "ends" {
                s.a.seen(&session, &gone, &SessionStatus::Gone);
            } else if then == "settled" {
                s.a.settle(&session, &q.id, "PR #12 was merged on GitHub");
            } else {
                let mut other = questions::text_set(&session, "boats", "The oars are counted. Shall I list them as well?", "");
                (other.at_ms, other.created_ms) = (crate::history::now_ms(), Some(1));
                s.a.asked_after(other, true);
            }
            until(|| s.over(&q, &card));
            nap(120);
            let line = format!("Your new answer to boats didn't go in: {}.\n\nYou wrote: \"{NO}\"", match then {
                "ends" => "it has ended",
                "settled" => "its question is over (PR #12 was merged on GitHub)",
                _ => "it asks something else by now",
            });
            let notes = s.user.lock().unwrap().iter().filter(|l| l.ends_with(&line)).count();
            assert_eq!(notes, usize::from(["asks", "ends", "settled"].contains(&then)), "{first:?} {then}: {:?}", &s.user.lock().unwrap()[told..]);
            s.a.seen(&session, &gone, &SessionStatus::Gone);
            assert_eq!(s.user.lock().unwrap().iter().filter(|l| l.ends_with(&line)).count(), notes, "{first:?} {then}: once");
        }
    }

    /// They answered the card since, on which a newer answer of theirs stands, and that one isn't in either: not taken, or
    /// refused before a key, or the question is over by then. The session goes on by itself: they have the one that stood on
    /// the card back as well, once.
    #[test]
    fn a_newer_answer_comes_back_when_the_one_after_it_isnt_in_either() {
        const THIRD: &str = "Leave it as it is.";
        let ways = ["not taken", "refused", "over meanwhile", "refused, over meanwhile", "waits, over by then", "is in", "the same, not taken", "the same, over meanwhile", "not taken, a third"];
        for (n, (way, then)) in ways.into_iter().flat_map(|w| ["asks", "ends", "settled"].map(|t| (w, t))).enumerate() {
            let what = format!("{way}, {then}");
            let last = if way.starts_with("the same") { NO } else { "By length, then." };
            let mut s = shed(&says(&[Some(false)]));
            s.a.arrivals.read = Duration::ZERO;
            let up = slow(&mut s);
            let session = format!("tw-land195{n}");
            let (q, card) = s.asked(&session);
            std::thread::scope(|t| {
                let one = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
                up.store(true, Ordering::SeqCst);
                one.join().unwrap().unwrap();
            });
            until(|| s.back(&q, &card) && s.d.get(&card).unwrap().options.iter().any(|o| o.label == NO) && s.told() == 1);
            let gone = json!({ "turn": 9, "created_ms": 1 });
            let goes_on = {
                let (a, session, q, gone) = (s.a.clone(), session.clone(), q.clone(), gone.clone());
                move || match then {
                    "ends" => a.seen(&session, &gone, &SessionStatus::Gone),
                    "settled" => a.settle(&session, &q.id, "PR #12 was merged on GitHub"),
                    _ => {
                        let mut other = questions::text_set(&session, "boats", NEXT, "");
                        (other.at_ms, other.created_ms) = (crate::history::now_ms(), Some(1));
                        a.asked_after(other, true);
                    }
                }
            };
            let (first, a, id) = (goes_on.clone(), s.a.clone(), q.id.clone());
            s.a.types = types_with(move |_: &str, _: &str| {
                if way.ends_with("over meanwhile") {
                    first();
                }
                if way.ends_with("a third") {
                    assert!(a.answer(&id, &own(THIRD), true).unwrap_err().is::<FirstThere>());
                }
                if way.starts_with("refused") { bail!("Herdr stopped answering") }
                if way == "is in" { Ok(()) } else { Err(anyhow::Error::new(NotStarted)) }
            });
            if way == "is in" {
                s.a.arrivals.there = Arc::new(|_: &str, _: &str, _: &[Place]| Ok(Some(true)));
            }
            if way.starts_with("waits") {
                let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 5, "created_ms": 1 });
                assert_eq!(s.answer_in(&q, last, at_work).unwrap().state.phase, Phase::Queued, "{what}");
            } else {
                let _ = s.answer(&q, last);
            }
            nap(60);
            goes_on();
            nap(120);
            s.a.seen(&session, &gone, &SessionStatus::Gone);
            nap(60);
            let told = s.user.lock().unwrap().clone();
            let times = |words: &str| told.iter().map(|l| l.matches(words).count()).sum::<usize>();
            assert_eq!((times(NO), times(THIRD)), (usize::from(way != "is in"), usize::from(way.ends_with("a third"))), "{what}: {told:#?}");
        }
    }

    /// An answer was lost, and the look for it begins only as the next one is typed: that look is for the first one. The
    /// next one is there, a third stood beside it, and the card is open for that.
    #[test]
    fn a_look_for_one_answer_never_takes_the_next_one() {
        let mut s = shed(&says(&[Some(true)]));
        s.a.arrivals.read = Duration::ZERO;
        let (q, card) = s.asked("tw-land198");
        let now = crate::history::now_ms();
        let first = Going { back_ms: Some(now), ..Going::new(&q.session, Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, now), YES.into(), now - 1_000) };
        let (a, id) = (s.a.clone(), q.id.clone());
        s.a.types = types_with(move |_: &str, _: &str| {
            assert!(a.answer(&id, &own(NO), true).unwrap_err().is::<FirstThere>());
            a.look_for(&first, None);
            nap(60);
            Ok(())
        });
        s.answer(&q, "By length, then.").unwrap();
        until(|| s.back(&q, &card));
        nap(60);
        assert!(s.back(&q, &card) && s.d.get(&card).unwrap().options.iter().any(|o| o.label == NO), "{:?}", s.d.get(&card));
    }

    /// A newer answer in the words that the card offers already is their word all the same, and comes back.
    #[test]
    fn a_newer_answer_in_the_cards_own_words_comes_back_too() {
        let s = shed(&says(&[Some(false)]));
        let (q, _) = s.asked("tw-land197");
        let offered = "Go ahead with what you proposed.";
        s.a.inner.lock().unwrap().sets.iter_mut().for_each(|x| offer_again(x, offered, "it is the usual way"));
        let now = crate::history::now_ms();
        let g = Going::new(&q.session, Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, now), YES.into(), now);
        let g = Going { also: Some(offered.into()), back_ms: Some(now), ..g };
        keep(&mut s.a.inner.lock().unwrap(), g.clone());
        s.a.card_back(&g, Some(offered), now, "didn't reach the session", "didn't reach it", Reopened::Lost);
        s.a.settle(&q.session, &q.id, "PR #12 was merged on GitHub");
        let told = s.user.lock().unwrap().clone();
        assert_eq!(told.iter().filter(|l| l.ends_with(&format!("You wrote: \"{offered}\""))).count(), 1, "{told:#?}");
    }

    /// They answer from a card as it was a moment before the newer answer stood on it, or before it was even open again, or
    /// from one that offers those words by itself: the newer one goes with that answer all the same, and comes back once
    /// when it isn't in and the question is over. With one more answer in between, both do.
    #[test]
    fn what_stood_beside_an_answer_goes_with_the_next_one() {
        const OFFERED: &str = "Go ahead with what you proposed.";
        // ("straight": given before the first one was, so that nobody looks for that one before this goes in.)
        let ways = [
            "waits",
            "not taken",
            "not taken, straight",
            "over meanwhile",
            "refused, over meanwhile",
            "at work by then",
            "not taken twice",
            "not taken twice, straight",
            "over at the next start",
            "never given",
        ];
        for (n, (way, card)) in ways.into_iter().flat_map(|w| ["read before", "not open yet", "offers it", "has it alone"].map(|c| (w, c))).enumerate() {
            let what = format!("{way}, {card}");
            let newer = if card == "offers it" { OFFERED } else { NO };
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.read, s.a.arrivals.within) = (Duration::ZERO, Duration::from_millis(20));
            let session = format!("tw-land199{n}");
            let (q, _) = s.asked(&session);
            if card == "offers it" {
                s.a.inner.lock().unwrap().sets.iter_mut().for_each(|x| offer_again(x, OFFERED, "it is the usual way"));
            }
            let read = s.a.get(&q.id).unwrap();
            let now = crate::history::now_ms();
            let g = Going::new(&session, Reply::to(&read, YES, None, &SessionStatus::Idle, true, now), YES.into(), now);
            let g = Going { also: Some(newer.into()), back_ms: Some(now), ..g };
            keep(&mut s.a.inner.lock().unwrap(), g.clone());
            if card != "not open yet" {
                s.a.card_back(&g, Some(newer), now, "didn't reach the session", "didn't reach it", Reopened::Lost);
            }
            if card == "has it alone" {
                s.a.inner.lock().unwrap().going.clear();
            }
            let goes_on = {
                let (a, session) = (s.a.clone(), session.clone());
                move || {
                    let mut other = questions::text_set(&session, "boats", NEXT, "");
                    (other.at_ms, other.created_ms) = (crate::history::now_ms(), Some(1));
                    a.asked_after(other, true);
                }
            };
            let over = goes_on.clone();
            s.a.types = types_with(move |_: &str, _: &str| {
                if way.ends_with("over meanwhile") {
                    over();
                }
                match way {
                    "at work by then" => Err(AtWork("boats".into()).into()),
                    "refused, over meanwhile" => bail!("Herdr stopped answering"),
                    _ => Err(anyhow::Error::new(NotStarted)),
                }
            });
            let answer = |words: &str| {
                if !way.ends_with("straight") {
                    assert!(s.a.first_answer_first(&read, &own(words)).unwrap().is_none(), "{what}");
                }
                if way == "never given" {
                    return;
                }
                let state = if way == "waits" { "working" } else { "idle" };
                let _ = s.a.reply_to(&read, &own(words), true, Some(json!({ "terminal_id": "x", "state": "live", "status": { "state": state }, "turn": 5, "created_ms": 1 })));
            };
            answer("By length, then.");
            if way.contains("twice") {
                until(|| s.a.get(&q.id).is_some_and(|s| s.state.phase == Phase::Open));
                answer("Leave it as it is.");
            }
            nap(60);
            let next = shed(&says(&[Some(false)]));
            if way.ends_with("start") {
                restarted(&s, &next, Terminal::Gone);
            } else {
                goes_on();
                nap(60);
                s.a.seen(&session, &json!({ "turn": 9, "created_ms": 1 }), &SessionStatus::Gone);
            }
            nap(120);
            let told = [s.user.lock().unwrap().clone(), next.user.lock().unwrap().clone()].concat();
            let times = |words: &str| told.iter().map(|l| l.matches(words).count()).sum::<usize>();
            assert_eq!(times(newer), 1, "{what}: {told:#?}");
            // (One that is refused with an error is still in the field it was typed in.)
            assert!(way == "never given" || way.starts_with("refused") || times("By length, then.") > 0, "{what}: {told:#?}");
            assert!(!way.contains("twice") || times("Leave it as it is.") > 0, "{what}: {told:#?}");
        }
    }

    /// What an answer has the place of is said with it, or once its card came back; not once it is in. At a start it is
    /// said once as well when they gave those very words again since.
    #[test]
    fn what_an_answer_had_the_place_of_is_said_once() {
        let s = shed(&says(&[Some(false)]));
        let (q, _) = s.asked("tw-land200");
        let now = crate::history::now_ms();
        let mut r = Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, now);
        r.has_the_place_of(&[NO.into(), YES.into(), NO.into()]);
        let g = Going::new(&q.session, r, YES.into(), now);
        let back = Going { back_ms: Some(now), ..g.clone() };
        assert_eq!((g.stood_with().len(), back.stood_with()), (0, vec![NO.to_string()]));
        assert_eq!(Going { told_ms: Some(now), ..back.clone() }.stood_with().len(), 0);
        keep(&mut s.a.inner.lock().unwrap(), Going { also: Some(NO.into()), ..back });
        let next = shed(&says(&[Some(false)]));
        restarted(&s, &next, Terminal::Gone);
        nap(120);
        let told = next.user.lock().unwrap().clone();
        assert_eq!(told.iter().map(|l| l.matches(NO).count()).sum::<usize>(), 1, "{told:#?}");
    }

    /// The same over a restart, when the session is gone by then: what stood on the card comes back, once, whether the
    /// answer before it is still noted or not. With an answer on its way that isn't there either, one note has both.
    #[test]
    fn a_start_gives_back_what_stood_on_a_card_whose_session_is_gone() {
        for (n, how) in ["noted", "no more", "answered, on its way"].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            (s.a.arrivals.within, s.a.waits.card_ms) = (Duration::from_secs(30), 30_000);
            let (q, _) = s.asked(&format!("tw-land196{n}"));
            let now = crate::history::now_ms();
            let g = Going::new(&q.session, Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, now), YES.into(), now);
            let g = Going { also: Some(NO.into()), back_ms: Some(now), ..g };
            keep(&mut s.a.inner.lock().unwrap(), g.clone());
            s.a.card_back(&g, Some(NO), now, "didn't reach the session", "didn't reach it", Reopened::Lost);
            if how == "no more" {
                s.a.drop_going(&g);
            } else if how.starts_with("answered") {
                s.answer(&q, "By length, then.").unwrap();
            }
            let next = shed(&says(&[Some(false)]));
            restarted(&s, &next, Terminal::Gone);
            nap(150);
            let told = next.user.lock().unwrap().clone();
            let line = if how.starts_with("answered") {
                format!("Your reply to boats didn't go in: it has ended.\n\nYou wrote: \"By length, then.\"\n\nOn its card before that: \"{NO}\"")
            } else {
                format!("Your new answer to boats didn't go in: it has ended.\n\nYou wrote: \"{NO}\"")
            };
            assert!(told.len() == 1 && told[0].ends_with(&line), "{how}: {told:#?}");
        }
    }

    /// The first answer was lost, and comes late while a newer one stands on its card (the tower sees it there, or
    /// its session says that it works on those words): that stays open for the newer one. The first one given once
    /// more is their newest word: the card is over.
    /// The first answer is seen there, and before its card is open for the newer one the user gives the first once
    /// more: that is their newest word. The card is over, and stays so.
    #[test]
    fn the_first_answer_given_again_as_it_is_found_is_the_last_word() {
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        (s.a.arrivals.late, s.a.arrivals.read) = (Duration::from_secs(20), Duration::ZERO);
        let up = slow(&mut s);
        type Then = Box<dyn FnOnce() + Send>;
        let (then, asked): (Arc<Mutex<Option<Then>>>, _) = (Arc::default(), s.a.requested.clone());
        let t = then.clone();
        // (Between the two steps of the look that finds it.)
        s.a.requested = Arc::new(move |to: &str, words: &str, at: u64| {
            asked(to, words, at);
            let then = t.lock().unwrap().take();
            then.into_iter().for_each(|f| f());
        });
        let (q, card) = s.asked("tw-land210");
        std::thread::scope(|t| {
            let one = t.spawn(|| s.answer(&q, YES));
            until(|| s.typed.lock().unwrap().len() == 1);
            waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
            up.store(true, Ordering::SeqCst);
            one.join().unwrap().unwrap();
        });
        until(|| s.back(&q, &card));
        let (a, id, said) = (s.a.clone(), q.id.clone(), Arc::new(Mutex::new(None)));
        let to = said.clone();
        *then.lock().unwrap() = Some(Box::new(move || *to.lock().unwrap() = Some(a.answer(&id, &own(YES), true).is_ok())));
        *there.lock().unwrap() = vec![Some(true)];
        until(|| said.lock().unwrap().is_some());
        nap(100);
        assert_eq!((*said.lock().unwrap(), s.over(&q, &card), s.typed.lock().unwrap().clone()), (Some(true), true, vec![YES.to_string()]));
    }

    #[test]
    fn a_late_first_answer_leaves_the_card_open_for_the_newer_one() {
        for how in ["seen", "said", "again"] {
            let there = says(&[Some(false)]);
            let mut s = shed(&there);
            (s.a.arrivals.late, s.a.arrivals.read) = (Duration::from_secs(20), Duration::ZERO);
            let up = slow(&mut s);
            let session = format!("tw-land200{how}");
            let (q, card) = s.asked(&session);
            std::thread::scope(|t| {
                let one = t.spawn(|| s.answer(&q, YES));
                until(|| s.typed.lock().unwrap().len() == 1);
                waits_on(s.a.answer(&q.id, &own(NO), true).unwrap_err());
                up.store(true, Ordering::SeqCst);
                one.join().unwrap().unwrap();
            });
            until(|| s.back(&q, &card) && s.told() == 1);
            if how != "seen" {
                // (Whoever looks for it sees nothing: it is heard of otherwise.)
                nap(50);
            }
            match how {
                "seen" => *there.lock().unwrap() = vec![Some(true)],
                "said" => assert!(s.a.said_there(&crate::daemon::typed::Whose::Tower("reply".into()), &session, YES, Some(6), crate::history::now_ms())),
                _ => {
                    *there.lock().unwrap() = vec![Some(true)];
                    s.answer(&q, YES).unwrap();
                    until(|| s.over(&q, &card));
                    nap(100);
                    assert_eq!((s.typed.lock().unwrap().clone(), s.told()), (vec![YES.to_string()], 1), "nothing is typed twice, nor given back");
                    continue;
                }
            }
            until(|| s.requests.lock().unwrap().len() == 1 && s.a.waits_for_another(&q.id));
            nap(100);
            assert!(s.back(&q, &card) && s.d.get(&card).unwrap().options.iter().any(|o| o.label == NO), "{how}");
            s.answer(&q, NO).unwrap();
            assert_eq!(s.typed.lock().unwrap().clone(), [YES, NO], "{how}");
        }
    }

    /// Two answers in the same moment, from two places, and the session is at work: one waits for it. The other
    /// was told that it waits as well, and comes back to them.
    #[test]
    fn two_answers_that_wait_at_once_lose_neither() {
        for (n, (second, back)) in [(NO, 1), ("yes, by name,  and the small boats first.", 0)].into_iter().enumerate() {
            let s = shed(&says(&[Some(true)]));
            let session = format!("tw-land210{n}");
            let (q, _) = s.asked(&session);
            let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
            // (The first one waits already, and its card doesn't say so yet.)
            let first = Reply::to(&s.a.get(&q.id).unwrap(), YES, Some(&at_work), &SessionStatus::Working, true, crate::history::now_ms());
            s.a.inner.lock().unwrap().replies.insert(session.clone(), first);
            assert_eq!(s.answer_in(&q, second, at_work).unwrap().state.phase, Phase::Queued);
            assert_eq!(s.told(), back);
            if back == 1 {
                assert!(s.user.lock().unwrap()[0].ends_with(&format!("Your reply to boats didn't go in: another answer to the same question took its place.\n\nYou wrote: \"{YES}\"")), "{:?}", s.user.lock().unwrap());
            }
            assert_eq!(s.a.waiting_answers().len(), 1);
        }
    }

    /// `session` asks `NEXT` at the end of another turn; `card`: its card is up already.
    fn asks_next(a: &Asks, session: &str, card: bool, last: &Mutex<String>) {
        *last.lock().unwrap() = NEXT.into();
        if card {
            let mut o = questions::text_set(session, "boats", NEXT, "");
            (o.at_ms, o.created_ms) = (crate::history::now_ms(), Some(1));
            a.asked_after(o, true);
        }
    }

    /// A session whose last message is `last`, whatever the cards say.
    fn said_by(s: &mut Shed, first: &str) -> Arc<Mutex<String>> {
        let last = Arc::new(Mutex::new(first.to_string()));
        let l = last.clone();
        s.a.arrivals.said = Arc::new(move |_: &Look| match l.lock().unwrap().as_str() {
            "" => Latest::Unread,
            "…" => Latest::NotYet,
            said => Latest::Said(said.into()),
        });
        last
    }

    /// The session asks its next question while the answer to this one is on its way, whether that has a card already
    /// or not: not a key goes in. The user has their words back and reads why, never that it is answered; the next
    /// question stays theirs. The same for a tower's own answer, which is nothing for the user.
    #[test]
    fn an_answer_never_goes_in_under_the_next_question() {
        let places = ["as its terminal is looked at", "as its transcript's end is noted", "as its terminal is waited for", "at work by then"];
        for (n, place) in places.into_iter().enumerate() {
            for (card, theirs) in [(true, true), (false, true), (true, false), (false, false)] {
                // (One that is to wait is held against the cards; what its session says then is looked at when it goes in.)
                if n == 3 && !card {
                    continue;
                }
                let what = format!("{place}, its card up: {card}, the user's: {theirs}");
                let mut s = shed(&says(&[Some(true)]));
                let last = said_by(&mut s, ASKS);
                let session = format!("tw-next{n}{card}{theirs}");
                let slot: Arc<Mutex<Option<Asks>>> = Arc::default();
                let next = {
                    let (slot, session) = (slot.clone(), session.clone());
                    move || {
                        if let Some(a) = slot.lock().unwrap().take() {
                            asks_next(&a, &session, card, &last);
                        }
                    }
                };
                match n {
                    0 | 3 => {
                        s.a.finds = Arc::new(move |_: &str| {
                            next();
                            is(if n == 0 { "idle" } else { "working" })
                        })
                    }
                    1 => {
                        s.a.arrivals.places = Arc::new(move |_: &str| {
                            next();
                            vec![nothing_came()]
                        })
                    }
                    _ => {
                        let typed = s.typed.clone();
                        s.a.types = Arc::new(move |_: &str, text: &str, still: Still| {
                            next();
                            still(&Value::Null)?;
                            typed.lock().unwrap().push(text.into());
                            Ok(())
                        })
                    }
                }
                let (q, _) = s.asked(&session);
                let told = s.told();
                *slot.lock().unwrap() = Some(s.a.clone());
                let set = s.a.get(&q.id).unwrap();
                let e = if theirs { s.a.answer(&q.id, &own(YES), true) } else { s.a.reply(&set, &own(YES), false) };
                let e = e.map(|set| set.state.phase).expect_err(&what);
                assert!(slot.lock().unwrap().is_none(), "{what}: this test shows nothing");
                assert!(s.typed.lock().unwrap().is_empty(), "{what}: {:?}", s.typed.lock().unwrap());
                let read = format!("{e:#}");
                assert!(read.starts_with("Nothing was typed: ") && read.contains("boats asks something else by now") && !read.contains("answered"), "{what}: {read}");
                assert_eq!((heard(&read), e.is::<Late>()), (theirs, !theirs), "{what}: {read}");
                let now: Vec<String> = s.user.lock().unwrap()[told..].iter().filter(|t| t.contains(YES)).cloned().collect();
                assert_eq!(now.len(), usize::from(theirs), "{what}: {now:?}");
                assert!(now.iter().all(|t| t.contains("Your reply to boats didn't go in: it asks something else by now.")), "{what}: {now:?}");
                // Nothing of it is left to go in later, and the next question is as it was.
                nap(60);
                assert_eq!((s.looked_for(), s.a.waiting_answers().len(), s.requests.lock().unwrap().len()), (0, 0, 0), "{what}");
                if card {
                    let open: Vec<_> = s.a.list().iter().map(|x| (x.detail.clone(), x.state.phase.clone())).collect();
                    assert_eq!(open, [(NEXT.to_string(), Phase::Open)], "{what}");
                }
            }
        }
    }

    /// An answer that waited for its session's turn to end: goes in when that turn asked nothing, and not under
    /// another question, whoever's it is; whoever gave it has the words back. While what the turn said isn't known,
    /// it waits on; when nobody can tell, its card is open again with the words.
    #[test]
    fn an_answer_that_waited_is_held_against_what_the_turn_said() {
        let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
        let rests = || json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() });
        for (n, (said, card)) in [("The oars are counted.", false), (NEXT, false), (NEXT, true), ("", false), ("…", false), (ASKS, false)].into_iter().enumerate() {
            for theirs in [true, false] {
                let what = format!("\"{said}\", its card up: {card}, the user's: {theirs}");
                let mut s = shed(&says(&[Some(true)]));
                let last = said_by(&mut s, ASKS);
                let towers: Said = Arc::default();
                let t = towers.clone();
                s.a.brain = Arc::new(move |line: &str| t.lock().unwrap().push(line.into()));
                let session = format!("tw-wnext{n}{theirs}");
                let (q, card_id) = s.asked(&session);
                assert_eq!(s.a.reply_to(&s.a.get(&q.id).unwrap(), &own(YES), theirs, Some(at_work.clone())).unwrap().state.phase, Phase::Queued, "{what}");
                (*last.lock().unwrap()) = said.into();
                if card {
                    asks_next(&s.a, &session, true, &last);
                }
                let (told, heard) = (s.told(), towers.lock().unwrap().len());
                s.a.seen(&session, &rests(), &SessionStatus::Idle);
                nap(60);
                let typed = s.typed.lock().unwrap().clone();
                let to_user: Vec<String> = s.user.lock().unwrap()[told..].iter().filter(|t| t.contains(YES)).cloned().collect();
                let to_tower: Vec<String> = towers.lock().unwrap()[heard..].iter().filter(|t| t.contains(YES)).cloned().collect();
                let waits = s.a.waiting_answers().len();
                match said {
                    NEXT => {
                        assert_eq!((typed.len(), waits, to_user.len(), to_tower.len()), (0, 0, usize::from(theirs), usize::from(!theirs)), "{what}: {to_user:?} {to_tower:?}");
                        assert!(to_user.iter().chain(&to_tower).all(|t| t.contains("it asks something else by now")), "{what}: {to_user:?} {to_tower:?}");
                        assert!(!s.back(&q, &card_id), "{what}");
                    }
                    "" => {
                        assert_eq!((typed.len(), waits), (0, 0), "{what}");
                        assert!(s.back(&q, &card_id), "{what}: its card isn't open again");
                        assert_eq!((to_user.len(), to_tower.len()), (usize::from(theirs), usize::from(!theirs)), "{what}: {to_user:?} {to_tower:?}");
                    }
                    "…" => {
                        assert_eq!((typed.len(), waits, to_user.len() + to_tower.len()), (0, 1, 0), "{what}");
                        *last.lock().unwrap() = "The oars are counted.".into();
                        s.a.seen(&session, &rests(), &SessionStatus::Idle);
                        nap(60);
                        assert_eq!((s.typed.lock().unwrap().len(), s.a.waiting_answers().len()), (1, 0), "{what}");
                    }
                    _ => assert_eq!((typed, waits, to_user.len() + to_tower.len()), (vec![format!("About \"{}\": {YES}", q.title)], 0, 0), "{what}"),
                }
            }
        }
    }

    /// Its session said something else since, and no rule of words sees a question in that. The answer goes in at once,
    /// and says what it answers: a yes alone would be one to what stands there last. Whatever it says, whoever gave it;
    /// a command stays one, and one under its own question goes in as it is. It is looked for as it was typed, and is
    /// in the file so before its first key.
    #[test]
    fn an_answer_names_its_question_when_other_words_stand_last() {
        let row = "The table has a row for each boat, with its length and its colour. ".repeat(14);
        let far_up = format!("The oars are counted. Shall I delete the old list?\n\n{row}");
        // (None of these is a question by the rules. Should one be some day, its answer is refused, and another belongs here.)
        let others = [
            "The oars are counted.",
            "The oars are counted. Say yes, and I delete the old list.",
            "The oars are counted. With a yes from here the old list goes.",
            "The oars are counted. Type yes to delete the old list.",
            "Die Ruder sind gezählt. Bei Ja lösche ich die alte Liste.",
            far_up.as_str(),
        ];
        let named = |words: &str| format!("About \"Shall I sort it by name?\": {words}");
        let by_length = json!({ "options": [], "other": "By length, the small ones first." });
        let answers = [json!({ "options": [], "other": "Yes" }), by_length, json!({ "options": [], "other": "/compact" })];
        for (n, last) in others.into_iter().chain([ASKS]).enumerate() {
            for (k, choice) in answers.iter().enumerate() {
                for theirs in [true, false] {
                    let words = choice["other"].as_str().unwrap();
                    let what = format!("{words:?} after {:?}, the user's: {theirs}", last.chars().take(80).collect::<String>());
                    let mut s = shed(&says(&[Some(true)]));
                    let _last = said_by(&mut s, last);
                    let looked: Said = Arc::default();
                    let l = looked.clone();
                    s.a.arrivals.there = Arc::new(move |_: &str, typed: &str, _: &[Place]| {
                        l.lock().unwrap().push(typed.to_string());
                        Ok(Some(true))
                    });
                    let dir = tmp("names-it");
                    let file = dir.0.join("questions.json");
                    s.a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
                    let (kept, typed) = (Said::default(), s.typed.clone());
                    let in_file = kept.clone();
                    s.a.types = Arc::new(move |_: &str, text: &str, still: Still| {
                        still(&Value::Null)?;
                        in_file.lock().unwrap().extend(Saved::load(&file).going.iter().map(|g| g.typed.clone()));
                        typed.lock().unwrap().push(text.into());
                        Ok(())
                    });
                    let (q, _) = s.asked(&format!("tw-names{n}{k}{theirs}"));
                    let told = s.told();
                    let answer = [Answer { tab: 0, choice: choice.clone(), attachments: vec![] }];
                    let done = if theirs { s.a.answer(&q.id, &answer, true) } else { s.a.reply(&s.a.get(&q.id).unwrap(), &answer, false) };
                    assert_eq!(done.map(|d| (d.state.phase, d.answered_with)).map_err(|e| format!("{e:#}")), Ok((Phase::Answered, words.to_string())), "{what}");
                    let goes = if last == ASKS || words.starts_with('/') { words.to_string() } else { named(words) };
                    assert_eq!((s.typed.lock().unwrap().clone(), kept.lock().unwrap().clone()), (vec![goes.clone()], vec![goes.clone()]), "{what}");
                    until(|| s.looked_for() == 0);
                    assert!(looked.lock().unwrap().iter().all(|t| *t == goes) && looked.lock().unwrap().is_empty() != theirs, "{what}: {:?}", looked.lock().unwrap());
                    assert_eq!(s.told(), told, "{what}");
                }
            }
        }
    }

    /// The question still stands there: its answer goes in at once, on one look. (On two when background work reported
    /// back since: it says what it answers then.) When nobody can tell what stands there, nothing is typed: the card is
    /// open with the words, and says so once. While the turn's end isn't known yet, the answer waits for that by itself.
    #[test]
    fn an_answer_goes_in_at_once_while_its_question_stands_there() {
        for (n, said) in [ASKS, "The oars are counted.", "", "…"].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(true)]));
            let _last = said_by(&mut s, said);
            let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (l, look) = (looks.clone(), s.a.arrivals.said.clone());
            s.a.arrivals.said = Arc::new(move |x: &Look| {
                l.fetch_add(1, Ordering::SeqCst);
                look(x)
            });
            let (q, card) = s.asked(&format!("tw-stands{n}"));
            let told = s.told();
            let r = s.a.answer(&q.id, &own(YES), true).map(|set| set.state.phase).map_err(|e| format!("{e:#}"));
            assert_eq!(looks.load(Ordering::SeqCst), if said == "The oars are counted." { 2 } else { 1 }, "{said}");
            if said.is_empty() {
                // (A tower's own then: its question is the user's from now on.)
                let (q, card) = s.asked("tw-stands-own");
                let e = s.a.reply(&s.a.get(&q.id).unwrap(), &own(YES), false).unwrap_err();
                assert!(!e.is::<Late>() && format!("{e:#}").contains("can't be read"), "{e:#}");
                assert_eq!(s.d.get(&card).unwrap().state, crate::decisions::State::Open);
            }
            let typed = s.typed.lock().unwrap().len();
            match said {
                "" => {
                    let e = r.unwrap_err();
                    assert!(typed == 0 && heard(&e) && e.contains("what boats said last can't be read") && !e.contains("answered"), "{e}");
                    until(|| s.back(&q, &card) && s.told() == told + 1);
                    let now = s.d.get(&card).unwrap();
                    assert!(now.options.iter().any(|o| o.label == YES) && now.again.as_ref().unwrap().why.contains("can't be read"), "{:?} {:?}", now.options, now.again);
                }
                "…" => assert_eq!((r, typed, s.a.waiting_answers().len(), s.told()), (Ok(Phase::Queued), 0, 1, told)),
                _ => assert_eq!((r, typed, s.told()), (Ok(Phase::Answered), 1, told), "{said}"),
            }
        }
    }

    /// Nobody can tell what stands there, and the user answered once more on the card meanwhile: it is open with both.
    #[test]
    fn both_answers_are_on_the_card_when_nobody_can_tell_what_stands_there() {
        let s = shed(&says(&[Some(true)]));
        let (q, card) = s.asked("tw-both");
        let now = crate::history::now_ms();
        let reply = Reply::to(&s.a.get(&q.id).unwrap(), YES, None, &SessionStatus::Idle, true, now);
        let g = Going { also: Some("Oil them as well.".into()), typing: true, ..Going::new("tw-both", reply, YES.into(), now) };
        keep(&mut s.a.inner.lock().unwrap(), g.clone());
        let told = s.told();
        assert!(s.a.not_asked(&g, &NotAsked::Unread { who: "boats".into() }, false).is_err());
        let now = s.d.get(&card).unwrap();
        assert!(s.back(&q, &card) && [YES, "Oil them as well."].iter().all(|w| now.options.iter().any(|o| o.label == *w)), "{:?}", now.options);
        assert_eq!(s.told(), told + 1);
    }

    /// What the user typed is somewhere, whatever happens at once: in its session, on an open card, waiting, or told
    /// back to them; or whoever sent it reads that it isn't in. Many orders: answers from two places, the session at work
    /// and at rest, a typing that isn't taken or fails, looks that say nothing, a take-back, another question, the end.
    #[test]
    fn every_word_of_the_users_is_somewhere() {
        let seeds = std::env::var("HERDER_TOWER_STORM").ok().and_then(|s| s.parse().ok()).unwrap_or(48u64);
        let from = std::env::var("HERDER_TOWER_STORM_FROM").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
        let all: Vec<u64> = (from..from + seeds).collect();
        let lost: Mutex<Vec<String>> = Mutex::new(vec![]);
        std::thread::scope(|t| {
            for part in all.chunks(all.len().div_ceil(12)) {
                let lost = &lost;
                t.spawn(move || part.iter().for_each(|n| lost.lock().unwrap().extend(storm(*n))));
            }
        });
        let lost = lost.into_inner().unwrap();
        assert!(lost.is_empty(), "{} of {seeds}:\n{}", lost.len(), lost.join("\n"));
    }

    /// Orders in which a second answer stands on the card, the one after it isn't in either, and the question is over (the
    /// first three); in which the next answer is given as the look for the first begins (two); and in which a third one is
    /// given from the card as it was before the second stood on it (four). (Each kind has a test that forces it, too.)
    #[test]
    fn these_orders_lose_no_word() {
        let lost: Vec<String> = std::thread::scope(|t| {
            let runs: Vec<_> = [410, 683, 1078, 2855, 4125, 9199, 10147, 10427, 10822].map(|seed| t.spawn(move || (0..3).flat_map(|_| storm(seed)).collect::<Vec<_>>())).into();
            runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
        });
        assert!(lost.is_empty(), "{}", lost.join("\n"));
    }

    /// A small random order, the same for the same seed.
    struct Dice(Mutex<u64>);

    impl Dice {
        fn below(&self, n: u64) -> u64 {
            let mut x = self.0.lock().unwrap();
            *x ^= *x << 13;
            *x ^= *x >> 7;
            *x ^= *x << 17;
            (*x >> 11) % n
        }
    }

    thread_local! {
        /// Whether the last look of this thread found other words than the question, that ask nothing.
        static OTHER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// One order of things; what was lost in it.
    fn storm(seed: u64) -> Vec<String> {
        let dice = |n: u64| Dice(Mutex::new((seed * 1_000 + n).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1));
        let mut s = shed(&says(&[Some(false)]));
        let session = format!("tw-storm{seed}");
        let (working, over) = (Arc::new(std::sync::atomic::AtomicBool::new(seed % 2 == 0)), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let arrived: Said = Arc::default();
        let log: Said = Arc::default();
        // Whether it asks something else by now; and what was typed although it did so before the last look at it, or
        // typed bare after other words.
        let (asks_else, under_another) = (Arc::new(std::sync::atomic::AtomicBool::new(false)), Said::default());
        let note = |l: &Said, what: String| l.lock().unwrap().push(what);
        (s.a.arrivals.within, s.a.arrivals.late, s.a.arrivals.insist, s.a.waits.card_ms) = (Duration::from_millis(30), Duration::from_millis(60), Duration::from_millis(20), 8);
        {
            let (d, a, t, w, l) = (dice(1), arrived.clone(), s.typed.clone(), working.clone(), log.clone());
            let (asks, bad) = (asks_else.clone(), under_another.clone());
            s.a.types = Arc::new(move |_: &str, text: &str, still: Still| {
                nap(d.below(6));
                let before = asks.load(Ordering::SeqCst);
                if let Err(e) = still(&Value::Null) {
                    note(&l, format!("not typed, {e:#}: {text}"));
                    return Err(e);
                }
                if before || OTHER.get() && !text.starts_with("About \"") {
                    bad.lock().unwrap().push(text.to_string());
                }
                if w.load(Ordering::SeqCst) && d.below(3) > 0 {
                    note(&l, format!("not typed, at work: {text}"));
                    return Err(AtWork("x".into()).into());
                }
                t.lock().unwrap().push(text.to_string());
                let what = d.below(10);
                note(&l, format!("typed ({what}): {text}"));
                match what {
                    0 | 1 => Ok(()),
                    2 => Err(anyhow::Error::new(NotStarted).context("the session took neither")),
                    3 => bail!("Herdr stopped answering"),
                    n => {
                        a.lock().unwrap().push(text.to_string());
                        w.store(true, Ordering::SeqCst);
                        if n == 4 { bail!("Herdr stopped answering after it") } else { Ok(()) }
                    }
                }
            });
            let (d, a) = (dice(2), arrived.clone());
            s.a.arrivals.there = Arc::new(move |_: &str, text: &str, _: &[Place]| {
                nap(d.below(3));
                if d.below(12) == 0 { Err(NoWord) } else { Ok(Some(a.lock().unwrap().iter().any(|x| x == text))) }
            });
            let (d, asks) = (dice(3), asks_else.clone());
            s.a.arrivals.said = Arc::new(move |_: &Look| {
                let n = d.below(8);
                OTHER.set(n >= 4);
                match n {
                    0 => Latest::NotYet,
                    _ if asks.load(Ordering::SeqCst) => Latest::Said(NEXT.into()),
                    n => Latest::Said(if n < 4 { ASKS } else { "The oars are counted." }.into()),
                }
            });
            let (w, o) = (working.clone(), over.clone());
            s.a.finds = Arc::new(move |_: &str| match () {
                _ if o.load(Ordering::SeqCst) => hc::Lookup::Gone,
                _ => hc::Lookup::Found(json!({ "terminal_id": "x", "state": "live", "status": { "state": if w.load(Ordering::SeqCst) { "working" } else { "idle" } }, "turn": 5, "created_ms": 1 })),
            });
        }
        let (q, card) = s.asked(&session);
        // Each answer, when it was given, and what its sender read (None: it is taken).
        let sent: Mutex<Vec<(u64, String, Option<String>)>> = Mutex::new(vec![]);
        let order = std::sync::atomic::AtomicU64::new(0);
        let back: Said = Arc::default();
        std::thread::scope(|t| {
            for place in 0..2u64 {
                let (s, q, sent, order, log, d) = (&s, &q, &sent, &order, &log, dice(10 + place));
                t.spawn(move || {
                    for n in 0..1 + d.below(2) {
                        nap(d.below(12));
                        let words = format!("Answer {place}{n} of the harbour");
                        let at = order.fetch_add(1, Ordering::SeqCst);
                        let r = s.a.answer(&q.id, &own(&words), true);
                        let said = r.as_ref().err().map(|e| format!("{e:#}"));
                        note(log, format!("answered: {words}: {said:?}"));
                        sent.lock().unwrap().push((at, words, said));
                    }
                });
            }
            let (s, session, w, o, asks, log, d) = (&s, &session, &working, &over, &asks_else, &log, dice(20));
            t.spawn(move || {
                for turn in 5..5 + 3 + d.below(3) {
                    nap(d.below(10));
                    let is = |state: &str| json!({ "turn": turn, "created_ms": 1, "status_ms": crate::history::now_ms(), "status": { "state": state } });
                    if d.below(2) == 0 {
                        w.store(true, Ordering::SeqCst);
                        note(log, format!("works, turn {turn}"));
                        s.a.seen(session, &is("working"), &SessionStatus::Working);
                        nap(d.below(6));
                    }
                    w.store(false, Ordering::SeqCst);
                    note(log, format!("rests, turn {turn}"));
                    s.a.seen(session, &is("idle"), &SessionStatus::Idle);
                }
                match d.below(6) {
                    0 => {
                        note(log, "asks something else".into());
                        asks.store(true, Ordering::SeqCst);
                        nap(d.below(6));
                        let mut other = questions::text_set(session, "boats", NEXT, "");
                        (other.at_ms, other.created_ms) = (crate::history::now_ms(), Some(1));
                        s.a.asked_after(other, true);
                    }
                    1 => {
                        note(log, "ends".into());
                        o.store(true, Ordering::SeqCst);
                        s.a.seen(session, &json!({ "turn": 9, "created_ms": 1 }), &SessionStatus::Gone);
                    }
                    _ => {}
                }
            });
            if seed % 5 == 0 {
                let (s, q, back, log, d) = (s, &q, &back, log, dice(30));
                t.spawn(move || {
                    nap(d.below(20));
                    if let Ok(p) = s.a.take_back(&q.id, &Word::Tap) {
                        note(log, format!("taken back: {}", p.text));
                        back.lock().unwrap().push(p.text);
                    }
                });
            }
        });
        // At rest: what still waits goes in, what is looked for is known.
        for turn in 20..24 {
            nap(40);
            working.store(false, Ordering::SeqCst);
            if !over.load(Ordering::SeqCst) {
                s.a.seen(&session, &json!({ "turn": turn, "created_ms": 1, "status_ms": crate::history::now_ms(), "status": { "state": "idle" } }), &SessionStatus::Idle);
            }
        }
        nap(150);
        let on_cards = {
            let i = s.a.inner.lock().unwrap();
            format!("{:?} {:?} {:?}", i.sets.iter().filter(|x| x.state.phase == Phase::Open).map(|x| &x.recommendations).collect::<Vec<_>>(), i.replies.values().map(|r| &r.text).collect::<Vec<_>>(), i.going.iter().filter(|g| g.goes_in(crate::history::now_ms())).map(|g| g.said_on()).collect::<Vec<_>>())
        };
        let (arrived, told, back) = (arrived.lock().unwrap().join(" | "), s.user.lock().unwrap().join(" | "), back.lock().unwrap().join(" | "));
        let mut lost = vec![];
        for words in under_another.lock().unwrap().iter() {
            lost.push(format!("seed {seed}: \"{words}\" went in under another question, or bare after other words.\n  {}", log.lock().unwrap().join("\n  ")));
        }
        let sent = sent.into_inner().unwrap();
        // (One that was refused is still in the field it was typed in, unless its sender read that it is on its card.)
        let taken = |said: &Option<String>| said.as_deref().is_none_or(|e| e.contains("comes back on the card") || e.contains(TOLD));
        for (at, words, said) in &sent {
            // (Of those that were to stand on the card the newest one counts, and one that came after it and arrived: that is
            // their word by then. One that came after it and isn't in either has the place of nothing.)
            let on_the_card = |said: &Option<String>| said.as_deref().is_some_and(|e| e.contains("comes back on the card"));
            let newer = said.is_some() && sent.iter().any(|(later, w, said)| later > at && (on_the_card(said) || arrived.contains(w.as_str())));
            if taken(said) && !newer && ![&arrived, &told, &back, &on_cards].iter().any(|all| all.contains(words.as_str())) {
                lost.push(format!("seed {seed}: \"{words}\" ({said:?}) is nowhere.\n  {}\n  on cards: {on_cards}\n  told: {told}\n  its card: {:?}", log.lock().unwrap().join("\n  "), s.d.get(&card).map(|d| (d.state, d.answer))));
            }
        }
        lost
    }
}
