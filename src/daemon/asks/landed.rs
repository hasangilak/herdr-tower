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
//!   something else, it ended), there is no card, only a line in the record.
//!   One that comes late after all closes its card again: it is looked for
//!   a while longer, and once more before the card is answered again
//!   (`Asks::first_answer_first`).
//!
//! It is looked for behind where the transcript ended before the first key,
//! whatever the lines say of their time. A session that writes another
//! transcript by then (`/clear`, a move to another account) can't be asked.
//!
//! A dialog is answered with keys: the result of its call says whether it was
//! (`Arrivals::result`), and one that still stands there has no answer.
//!
//! Kept in `questions.json` from before the first key, so that a tower that
//! starts again looks once more.

use std::time::{Duration, Instant};

use super::*;
use crate::daemon::arrived::{self, Hand, Place};
use crate::daemon::typed::words;

/// How long an answer that wasn't there in time is still looked for, its card
/// open again: it may come late.
const LATE: Duration = Duration::from_secs(60);
/// Between two looks then.
const EVERY: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 500 });

/// A card says that the first answer to it is there after all: how long that
/// has to stand there until the user has read it. An answer before that was
/// on its way already.
const READ: Duration = Duration::from_secs(2);

/// An answer of the user's that was typed, until it is known to be in its session.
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
}

impl Going {
    fn card(&self) -> Option<&QuestionSet> {
        self.reply.card.as_ref().map(|c| &c.set)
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

/// Where the user's answer is looked for; tests give their own.
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub(super) struct Arrivals {
    /// Where a session's transcripts end now.
    pub places: Arc<dyn Fn(&str) -> Vec<Place> + Send + Sync>,
    /// Whether the words typed into a session are in its transcript behind there. None: nobody can tell.
    pub there: Arc<dyn Fn(&str, &str, &[Place]) -> Option<bool> + Send + Sync>,
    /// What came in behind there in place of the answer.
    pub by_hand: Arc<dyn Fn(&str, &str, &[Place]) -> Option<Hand> + Send + Sync>,
    /// Whether the call a dialog stood for was answered since then. None: it has no result yet, or nobody can tell.
    pub result: Arc<dyn Fn(&QuestionSet, u64) -> Option<bool> + Send + Sync>,
    /// Reads a session's dialog again.
    pub look: Arc<dyn Fn(&Asks, &str) + Send + Sync>,
    pub within: Duration,
    pub late: Duration,
    pub read: Duration,
}

impl Default for Arrivals {
    fn default() -> Arrivals {
        if cfg!(test) {
            return Arrivals {
                places: Arc::new(|_: &str| vec![]),
                there: Arc::new(|_: &str, _: &str, _: &[Place]| Some(true)),
                by_hand: Arc::new(|_: &str, _: &str, _: &[Place]| None),
                result: Arc::new(|_: &QuestionSet, _: u64| None),
                look: Arc::new(|_: &Asks, _: &str| {}),
                within: Duration::ZERO,
                late: Duration::ZERO,
                read: READ,
            };
        }
        Arrivals {
            places: Arc::new(arrived::places),
            there: Arc::new(arrived::arrived_behind),
            by_hand: Arc::new(arrived::by_hand),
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

impl In {
    fn of(said: Option<bool>) -> In {
        if said.is_some() { In::There } else { In::Untold }
    }
}

impl Asks {
    /// Types the user's answer `r` into its session (`typed`: its words
    /// there; `t`: its terminal), and looks whether it is there. False: not
    /// yet (`look_for` it, once its card says that it is answered).
    pub(super) fn type_in(&self, address: &str, mut r: Reply, typed: String, t: Option<&Value>, beside: bool) -> Result<bool> {
        r.turn = t.and_then(turn_of);
        let from = (self.arrivals.places)(address);
        let g = Going { session: address.into(), typed_ms: crate::history::now_ms(), from, reply: r, typed: questions::clean_text(&typed), beside, back_ms: None, told_ms: None };
        self.keep_going(g.clone());
        if let Err(e) = (self.types)(address, &typed) {
            self.take_going(&g);
            return Err(e);
        }
        match self.is_there(&g) {
            Some(false) => Ok(false),
            said => {
                self.is_in(&g, In::of(said), None);
                Ok(true)
            }
        }
    }

    /// The user's answer to a dialog went in with keys (`text`: in words):
    /// its result is looked for.
    pub(super) fn keyed_in(&self, set: &QuestionSet, text: &str, since_ms: u64) {
        // (As its card has it, with its answers.)
        let card = self.get(&set.id);
        let reply = Reply::to(card.as_ref().unwrap_or(set), text, None, &SessionStatus::Blocked, true, since_ms);
        self.keep_going(Going { session: set.session.clone(), typed_ms: since_ms, from: vec![], reply, typed: String::new(), beside: false, back_ms: None, told_ms: None });
        self.look_for(&set.id);
    }

    fn keep_going(&self, g: Going) {
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let i = &mut *i;
            // (One that waits for the next answer to a card that is over by now is of no more use.)
            i.going.retain(|o| o.reply.set != g.reply.set && (!o.rests(g.typed_ms) || i.sets.iter().any(|s| s.id == o.reply.set)));
            i.going.push(g);
        }
        self.save();
    }

    fn going(&self, set: &str) -> Option<Going> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.iter().find(|g| g.reply.set == set).cloned()
    }

    /// Whether the answer `g` is in its session's transcript. None: nobody can tell.
    fn is_there(&self, g: &Going) -> Option<bool> {
        (self.arrivals.there)(&g.session, &g.typed, &g.from)
    }

    /// `g` is looked for no longer. False: it wasn't any more.
    fn take_going(&self, g: &Going) -> bool {
        self.settle_going(g, None)
    }

    /// `take_going`; `told`: it is kept, as its card says since then that it is there.
    fn settle_going(&self, g: &Going, told: Option<u64>) -> bool {
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(at) = i.going.iter().position(|o| o.is(g) && o.told_ms.is_none()) else { return false };
            if told.is_some() {
                i.going[at].told_ms = told;
            } else {
                i.going.remove(at);
            }
        }
        self.save();
        true
    }

    /// Nothing of `g` is kept: its card is over, or its next answer is typed.
    fn drop_going(&self, g: &Going) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).going.retain(|o| !o.is(g));
        self.save();
    }

    /// The answer `g` counts as in its session (`how`): the turn it starts is
    /// on the user's word, and their words are a request there from now on.
    /// Never before: a turn about something else would tick that off as it
    /// ends. `told`: its card stays open and says so since then. False: that was done.
    fn is_in(&self, g: &Going, how: In, told: Option<u64>) -> bool {
        if !self.settle_going(g, told) {
            return false;
        }
        crate::daemon::sessions::registry().given(&g.session, None, g.reply.turn);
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
        true
    }

    /// A line in the record about the answer `g`. Nothing is said.
    fn note_going(&self, g: &Going, status: &str, text: &str) {
        eprintln!("[questions] {} ({}): {text}", g.reply.set, g.session);
        (self.record)(crate::history::Entry {
            kind: "queue".into(),
            session: Some(g.session.clone()),
            name: Some(g.reply.name.clone()).filter(|n| !n.is_empty()),
            status: Some(status.into()),
            text: text.into(),
            record: true,
            ..Default::default()
        });
    }

    /// Looks for the answer to `set` until it is there, for as long as one
    /// may take; what then becomes of it (the head of this file).
    pub(super) fn look_for(&self, set: &str) {
        let (me, set) = (self.clone(), set.to_string());
        std::thread::spawn(move || {
            let Some(g) = me.going(&set) else { return };
            if g.dialog() {
                return me.look_at_dialog(&g);
            }
            if g.back_ms.is_none() {
                match arrived::wait(|| me.is_there(&g), me.arrivals.within) {
                    Some(false) if me.not_there(&g) => {}
                    Some(false) => return,
                    said => return me.came(&g, In::of(said)),
                }
            }
            me.look_late(&g);
        });
    }

    /// `g` counts as in (`how`) after its card said that it was answered: the
    /// card goes, also one a restart left there. (A tower that stopped as it
    /// typed left it open: that one goes when `g` is there. The same question
    /// asked since then is another.)
    fn came(&self, g: &Going, how: In) {
        self.is_in(g, how, None);
        let its = |s: &QuestionSet| s.id == g.reply.set && (s.state.answered_here() || how != In::Untold && s.at_ms <= g.typed_ms);
        self.close_where(&g.session, its, |_| CloseWhy::AnsweredHere, true);
    }

    /// The answer `g` isn't there as it was typed: its card is open again.
    /// False: it is there behind other words, or its question is over for
    /// another reason.
    fn not_there(&self, g: &Going) -> bool {
        let id = &g.reply.set;
        let hand = (self.arrivals.by_hand)(&g.session, &g.typed, &g.from);
        if hand == Some(Hand::Behind) {
            self.came(g, In::Behind);
            return false;
        }
        let asks_else = || self.list().iter().any(|s| s.session == g.session && s.kind == "text" && s.id != *id);
        let over = if (self.status_of)(&g.session).ended() {
            Some("the session has ended")
        } else if hand == Some(Hand::Theirs) {
            Some("the user typed there themselves")
        } else if asks_else() {
            Some("the session asks something else by now")
        } else {
            None
        };
        if let Some(why) = over {
            if self.take_going(g) {
                self.note_going(g, "not-sent", &format!("The answer to {} didn't reach it, and its question is over ({why}): \"{}\"", g.who(), g.said()));
            }
            return false;
        }
        let now = crate::history::now_ms();
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (Answered again meanwhile, or over: nothing to bring back.)
            let Some(kept) = i.going.iter_mut().find(|k| k.is(g)) else { return false };
            kept.back_ms = Some(now);
        }
        self.card_back(g, now, &format!("Your answer didn't reach the session: \"{}\"", g.said()), "didn't reach it");
        true
    }

    /// The user's answer `r` waited, and its session didn't take it: its card
    /// is open again. False: the session has ended.
    pub(super) fn not_taken(&self, address: &str, r: &Reply) -> bool {
        if (self.status_of)(address).ended() || r.card.is_none() {
            return false;
        }
        let now = crate::history::now_ms();
        let g = Going { session: address.into(), typed_ms: now, from: vec![], reply: r.clone(), typed: String::new(), beside: false, back_ms: None, told_ms: None };
        self.card_back(&g, now, &format!("Your answer didn't reach the session: \"{}\"", g.said()), "didn't reach it");
        true
    }

    /// The card of the answer `g` is open again and says `why`; the user is
    /// told once (`what` became of the answer).
    fn card_back(&self, g: &Going, now: u64, why: &str, what: &str) {
        let id = &g.reply.set;
        let set = self.inner.lock().unwrap_or_else(|e| e.into_inner()).open_again(id, g.reply.card.clone(), true, Some(now), &|s| offer_again(s, &g.reply.text, "What you had answered."));
        self.shown_again(id, set.as_ref(), why, Some(now));
        self.note_going(g, "not-sent", &format!("The answer to {} {what}; its card is open again: \"{}\"", g.who(), g.said()));
        self.tell(&g.session, &format!("Your answer to {} {what}. Its card is open again.\n\nYour answer: \"{}\"", g.who(), g.reply.text.trim()));
    }

    /// The card of `g` still asks what that answers. (The session may have
    /// asked the same again since then: that is a question of its own.)
    fn asks_still(&self, g: &Going) -> bool {
        self.get(&g.reply.set).is_none_or(|s| s.at_ms <= g.typed_ms)
    }

    /// The answer `g`, whose card came back, is in its session after all, and how.
    fn there_late(&self, g: &Going) -> Option<In> {
        if self.is_there(g) == Some(true) {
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
            let how = if !self.asks_still(g) {
                None
            } else if last {
                self.there_late(g)
            } else {
                (self.is_there(g) == Some(true)).then_some(In::There)
            };
            if let Some(how) = how {
                self.came_late(g, how);
                return;
            }
            if last {
                if self.get(id).is_none() {
                    self.take_going(g);
                }
                return;
            }
            std::thread::sleep(EVERY);
        }
    }

    /// `g` came while its card was open again: the card is over, answered with
    /// it. False: that was seen before.
    fn came_late(&self, g: &Going, how: In) -> bool {
        if !self.is_in(g, how, None) {
            return false;
        }
        self.over_with(g);
        self.note_going(g, "delivered", &format!("The answer to {} reached it late; its card is closed: \"{}\"", g.who(), g.said()));
        true
    }

    /// The card of `g` is over, answered with it.
    fn over_with(&self, g: &Going) {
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
    pub(super) fn first_answer_first(&self, set: &QuestionSet, answers: &[Answer]) -> Result<Option<QuestionSet>> {
        let Some(g) = self.going(&set.id).filter(|g| g.back_ms.is_some()) else { return Ok(None) };
        let there = if g.told_ms.is_some() { Some(In::There) } else { self.there_late(&g) };
        let Some(how) = there.filter(|_| self.asks_still(&g)) else {
            self.drop_going(&g);
            return Ok(None);
        };
        let text = questions::compose_reply(set, answers)?;
        if words(&text) == words(&g.reply.text) {
            if !self.came_late(&g, how) {
                self.drop_going(&g);
                self.over_with(&g);
            }
            let mut done = set.clone();
            let _ = card::apply(&mut done, &Ev::Reply { queued: false });
            done.answered_with = g.reply.text.clone();
            return Ok(Some(done));
        }
        let now = crate::history::now_ms();
        let (said, who) = (g.said(), g.who());
        let end = if said.ends_with(['.', '!', '?']) { "" } else { "." };
        if self.is_in(&g, how, Some(now)) {
            let more = |s: &mut QuestionSet| offer_again(s, &text, "What you answered since.");
            let open = self.inner.lock().unwrap_or_else(|e| e.into_inner()).open_again(&set.id, g.reply.card.clone(), true, Some(now), &more);
            let why = format!("Your first answer reached {who} after all: \"{said}\"{end} Your new one isn't in: send it again if it should go in too. Seen");
            self.shown_again(&set.id, open.as_ref(), &why, Some(now));
            self.note_going(&g, "delivered", &format!("The answer to {} reached it late; its card stays open, as the user has another answer: \"{}\"", g.who(), g.said()));
        }
        // (As it is now: another answer may have been first.)
        match self.going(&set.id).filter(|k| k.is(&g)).map(|k| k.told_ms) {
            Some(Some(at)) if now.saturating_sub(at) >= self.arrivals.read.as_millis() as u64 => Ok(None),
            Some(_) => bail!(FirstThere(format!("Not sent: your first answer reached {who} after all: “{said}”{end} Your new answer is still here. Send it again if it should go in too."))),
            None => bail!(Late(format!("already answered: your first answer reached {who} after all: \"{said}\""))),
        }
    }

    /// The first answer to `set` (`words`) is there by now, and its card came back before that.
    #[cfg(test)]
    pub(in crate::daemon) fn first_came_late(&self, set: &QuestionSet, words: &str) {
        let now = crate::history::now_ms();
        let reply = Reply::to(set, words, None, &SessionStatus::Idle, true, now);
        self.keep_going(Going { session: set.session.clone(), typed_ms: now, from: vec![], reply, typed: words.into(), beside: false, back_ms: Some(now), told_ms: None });
    }

    /// What became of the answer `g` to a dialog: its call has a result, or
    /// the dialog is gone (it runs, or nobody can tell: nothing is claimed),
    /// or it still stands there and its card is open again.
    fn look_at_dialog(&self, g: &Going) {
        let (Some(card), id) = (g.card(), &g.reply.set) else { return };
        let from = Instant::now();
        let answered = loop {
            match (self.arrivals.result)(card, g.typed_ms) {
                None if from.elapsed() < self.arrivals.within => std::thread::sleep(EVERY),
                said => break said,
            }
        };
        let stands = || self.get(id).is_some_and(|s| s.state.phase == Phase::Answered);
        // (Answered this moment: its screen is drawn anew.)
        if answered.is_some() {
            std::thread::sleep(Duration::from_millis(3 * self.waits.screen_ms));
        }
        if stands() {
            (self.arrivals.look)(self, &g.session);
        }
        if !self.take_going(g) {
            return;
        }
        if answered == Some(false) {
            self.note_going(g, "not-sent", &format!("The answer to {} came too late: its dialog was over already: \"{}\"", g.who(), g.said()));
        }
        if !stands() {
            return;
        }
        if answered.is_none() {
            let why = format!("Your answer didn't go in, and the dialog still stands there: \"{}\"", g.said());
            return self.card_back(g, crate::history::now_ms(), &why, "didn't go in, and its dialog still stands there");
        }
        // That call is over, and the session asks the very same once more: a question of its own.
        self.close_where(&g.session, |s| s.id == *id, |_| CloseWhy::AnsweredHere, true);
        (self.arrivals.look)(self, &g.session);
    }

    /// The answers the last run typed and didn't see arrive: looked for once
    /// more. One whose session is another by now is only written down.
    pub(super) fn going_on(&self, saved: Vec<Going>, same: &mut dyn FnMut(&str, Option<u64>) -> bool) {
        let now = crate::history::now_ms();
        let (stay, over): (Vec<Going>, Vec<Going>) = saved.into_iter().partition(|g| same(&g.session, g.reply.created_ms));
        for g in &over {
            self.note_going(g, "not-sent", &format!("Whether the answer to {} reached it can't be told any more, its session has ended: \"{}\"", g.who(), g.said()));
        }
        // (One whose card came back long ago and is over since then is looked for no longer.)
        let stay: Vec<Going> = stay.into_iter().filter(|g| !g.rests(now) || self.get(&g.reply.set).is_some()).collect();
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).going = stay.clone();
        self.save();
        for g in stay {
            self.look_for(&g.reply.set);
        }
    }
}

/// What the user answered (`why`) stays on the card, one tap away, unless it
/// is one of its answers already. (A dialog has its own answers.)
#[allow(clippy::needless_update)] // (`Rec` may have more to say by then.)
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
    if let Some(t) = recs.iter_mut().find(|t| t.tab == 0).filter(|t| !t.options.iter().any(is)) {
        t.options.push(questions::Rec { label: crate::gist::cut_at_word(words, 80), why: why.into(), choice: json!({ "other": words }), ..Default::default() });
    }
}

#[cfg(test)]
mod tests {
    use super::super::command_tests::until;
    use super::super::tests::deciding;
    use super::*;
    use crate::decisions::State;

    type Said = Arc<Mutex<Vec<String>>>;
    /// What the transcript says when it is asked (the last one stays).
    type There = Arc<Mutex<Vec<Option<bool>>>>;

    const ASKS: &str = "The boat list has two columns. Shall I sort it by name?";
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

    /// Every session idle, what is typed kept, and `there` for every transcript.
    fn shed(there: &There) -> Shed {
        let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let (typed, requests, lines) = (Said::default(), Said::default(), Arc::new(Mutex::new(vec![])));
        let (t, r, l, says) = (typed.clone(), requests.clone(), lines.clone(), there.clone());
        a.types = Arc::new(move |_: &str, text: &str| {
            t.lock().unwrap().push(text.to_string());
            Ok(())
        });
        a.requested = Arc::new(move |_: &str, words: &str, _: u64| r.lock().unwrap().push(words.to_string()));
        a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap().push(e));
        a.status_of = Arc::new(|_: &str| SessionStatus::Idle);
        a.waits.card_ms = 60;
        a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| {
            let mut s = says.lock().unwrap();
            if s.len() > 1 { s.remove(0) } else { s[0] }
        });
        a.arrivals.within = Duration::from_millis(200);
        Shed { a, d, user, lines, typed, requests }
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

    /// Its question is over for another reason: no card, a line in the record.
    #[test]
    fn a_lost_answer_brings_no_card_back_when_its_question_is_over() {
        for (n, (why, typed_there)) in [("the user typed there themselves", true), ("the session has ended", false), ("the session asks something else by now", false)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            let session = format!("tw-land3{n}");
            let (q, card) = s.asked(&session);
            if typed_there {
                s.a.arrivals.by_hand = Arc::new(|_: &str, text: &str, _: &[Place]| (text == YES).then_some(Hand::Theirs));
            } else if n == 1 {
                let answered = s.typed.clone();
                s.a.status_of = Arc::new(move |_: &str| if answered.lock().unwrap().is_empty() { SessionStatus::Idle } else { SessionStatus::Exited });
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
            assert_eq!((s.told(), s.looked_for(), s.a.list().len(), s.requests.lock().unwrap().len()), (told, 0, open, 0), "{why}");
        }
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
        let there = says(&[Some(false)]);
        let mut s = shed(&there);
        s.a.arrivals.late = Duration::from_millis(300);
        let (q, card) = s.asked("tw-land51");
        s.answer(&q, YES).unwrap();
        until(|| s.back(&q, &card));
        s.a.inner.lock().unwrap().sets[0].at_ms = crate::history::now_ms() + 1;
        *there.lock().unwrap() = vec![Some(true)];
        nap(400);
        assert!(s.back(&q, &card));
        assert_eq!((s.requests.lock().unwrap().len(), s.wrote("reached it late")), (0, 0));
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
                Some(false)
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
        s.a.arrivals.there = Arc::new(move |_: &str, text: &str, _: &[Place]| Some(text == "By length." && typed.lock().unwrap().len() == 2));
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
    /// only its words back when that session has ended.
    #[test]
    fn an_answer_that_waited_and_isnt_taken_brings_its_card_back() {
        for ended in [false, true] {
            let mut s = shed(&says(&[Some(false)]));
            s.a.types = Arc::new(|_: &str, _: &str| bail!("it was typed twice, and the session took neither"));
            s.a.status_of = Arc::new(move |_: &str| if ended { SessionStatus::Exited } else { SessionStatus::Idle });
            let session = if ended { "tw-land63" } else { "tw-land64" };
            let (q, card) = s.asked(session);
            let at_work = json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": 4, "created_ms": 1 });
            s.answer_in(&q, YES, at_work).unwrap();
            s.a.seen(session, &json!({ "turn": 5, "created_ms": 1, "status_ms": crate::history::now_ms() }), &SessionStatus::Idle);
            until(|| s.told() == 1);
            nap(100);
            assert_eq!((s.back(&q, &card), s.looked_for(), s.requests.lock().unwrap().len()), (!ended, 0, 0), "ended {ended}");
            assert!(s.user.lock().unwrap()[0].contains(YES), "ended {ended}");
        }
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
        Terminal::Live { created_ms: Some(1), status }
    }

    /// The tower stops before it knew: the next one looks again. Lost: a
    /// card. There, or nobody can tell: none. In another terminal: only a line.
    #[test]
    fn a_restart_in_between_looks_again() {
        for (n, (looks, terminal, back)) in [
            (Some(false), live(SessionStatus::Working), true),
            (Some(false), live(SessionStatus::Idle), true),
            (Some(true), live(SessionStatus::Working), false),
            (Some(true), live(SessionStatus::Idle), false),
            (None, live(SessionStatus::Idle), false),
            (Some(false), Terminal::Gone, false),
            (Some(false), Terminal::Live { created_ms: Some(2), status: SessionStatus::Idle }, false),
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
            // (One whose card came back is kept for the next answer to it.)
            until(|| (next.looked_for(), next.a.list().len(), next.told()) == (usize::from(back), usize::from(back), usize::from(back)));
            nap(80);
            assert_eq!(next.a.get(&q.id).is_some_and(|s| s.state.phase == Phase::Open), back, "{looks:?} {terminal:?}");
            let at = format!("{looks:?} {terminal:?}");
            assert_eq!((next.a.list().len(), next.told(), next.typed.lock().unwrap().len()), (usize::from(back), usize::from(back), 0), "{at}");
            assert_eq!(next.requests.lock().unwrap().len(), usize::from(looks != Some(false)), "{at}");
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
                    assert_eq!((s.told(), s.wrote("came too late: its dialog was over already")), (told, usize::from(result == Some(false))), "{at}");
                }
            }
        }
    }
}
