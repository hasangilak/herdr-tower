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
//!   something else, it ended, its conversation was started anew), there is no card, only a line in the record.
//!   One that comes late after all closes its card again: it is looked for
//!   a while longer, and once more before the card is answered again.
//!
//! A dialog is answered with keys: the result of its call says whether it was
//! (`Arrivals::result`), and one that still stands there has no answer.
//!
//! Kept in `questions.json` from before the first key, so that a tower that
//! starts again looks once more.

use std::time::{Duration, Instant};

use super::*;
use crate::daemon::arrived::{self, Hand};

/// How long an answer that wasn't there in time is still looked for, its card
/// open again: it may come late.
const LATE: Duration = Duration::from_secs(60);
/// Between two looks then.
const EVERY: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 500 });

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
    /// A card beside it that the answer settles too is still to be looked at.
    #[serde(default)]
    beside: bool,
    /// It wasn't there in time: since when its card is open again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back_ms: Option<u64>,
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

    /// Its card came back a while ago: nobody looks for it but the next answer to that card.
    fn rests(&self, now: u64) -> bool {
        self.back_ms.is_some_and(|at| now.saturating_sub(at) >= LATE.as_millis() as u64)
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
    /// Whether the words typed into a session since then are in its transcript. None: nobody can tell.
    pub there: Arc<dyn Fn(&str, &str, u64) -> Option<bool> + Send + Sync>,
    /// What came in there since then in place of the answer.
    pub by_hand: Arc<dyn Fn(&str, &str, u64) -> Option<Hand> + Send + Sync>,
    /// Whether its conversation was started anew since then.
    pub anew: Arc<dyn Fn(&str, u64) -> bool + Send + Sync>,
    /// Whether the call a dialog stood for was answered since then. None: it has no result yet, or nobody can tell.
    pub result: Arc<dyn Fn(&QuestionSet, u64) -> Option<bool> + Send + Sync>,
    /// Reads a session's dialog again.
    pub look: Arc<dyn Fn(&Asks, &str) + Send + Sync>,
    pub within: Duration,
    pub late: Duration,
}

impl Default for Arrivals {
    fn default() -> Arrivals {
        if cfg!(test) {
            return Arrivals {
                there: Arc::new(|_: &str, _: &str, _: u64| Some(true)),
                by_hand: Arc::new(|_: &str, _: &str, _: u64| None),
                anew: Arc::new(|_: &str, _: u64| false),
                result: Arc::new(|_: &QuestionSet, _: u64| None),
                look: Arc::new(|_: &Asks, _: &str| {}),
                within: Duration::ZERO,
                late: Duration::ZERO,
            };
        }
        Arrivals {
            there: Arc::new(arrived::arrived),
            by_hand: Arc::new(arrived::by_hand),
            anew: Arc::new(arrived::anew),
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
        let g = Going { session: address.into(), typed_ms: crate::history::now_ms(), reply: r, typed: questions::clean_text(&typed), beside, back_ms: None };
        self.keep_going(g.clone());
        if let Err(e) = (self.types)(address, &typed) {
            self.take_going(&g);
            return Err(e);
        }
        match (self.arrivals.there)(address, &g.typed, g.typed_ms) {
            Some(false) => Ok(false),
            said => {
                self.is_in(&g, In::of(said));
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
        self.keep_going(Going { session: set.session.clone(), typed_ms: since_ms, reply, typed: String::new(), beside: false, back_ms: None });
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

    /// `g` is looked for no longer. False: it wasn't any more.
    fn take_going(&self, g: &Going) -> bool {
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(at) = i.going.iter().position(|o| o.is(g)) else { return false };
            i.going.remove(at);
        }
        self.save();
        true
    }

    /// The answer `g` counts as in its session (`how`): the turn it starts is
    /// on the user's word, and their words are a request there from now on.
    /// Never before: a turn about something else would tick that off as it
    /// ends. False: that was done.
    fn is_in(&self, g: &Going, how: In) -> bool {
        if !self.take_going(g) {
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
                let there = || (me.arrivals.there)(&g.session, &g.typed, g.typed_ms);
                match arrived::wait(there, me.arrivals.within) {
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
        self.is_in(g, how);
        let its = |s: &QuestionSet| s.id == g.reply.set && (s.state.answered_here() || how != In::Untold && s.at_ms <= g.typed_ms);
        self.close_where(&g.session, its, |_| CloseWhy::AnsweredHere, true);
    }

    /// The answer `g` isn't there as it was typed: its card is open again.
    /// False: it is there behind other words, or its question is over for
    /// another reason.
    fn not_there(&self, g: &Going) -> bool {
        let id = &g.reply.set;
        // (It may have been in the conversation that is gone: nothing is claimed.)
        if (self.arrivals.anew)(&g.session, g.typed_ms) {
            if self.take_going(g) {
                self.note_going(g, "unsure", &format!("Whether the answer to {} reached it can't be told any more, its conversation was started anew: \"{}\"", g.who(), g.said()));
            }
            return false;
        }
        let hand = (self.arrivals.by_hand)(&g.session, &g.typed, g.typed_ms);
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
        let g = Going { session: address.into(), typed_ms: now, reply: r.clone(), typed: String::new(), beside: false, back_ms: None };
        self.card_back(&g, now, &format!("Your answer didn't reach the session: \"{}\"", g.said()), "didn't reach it");
        true
    }

    /// The card of the answer `g` is open again and says `why`; the user is
    /// told once (`what` became of the answer).
    fn card_back(&self, g: &Going, now: u64, why: &str, what: &str) {
        let id = &g.reply.set;
        let set = self.inner.lock().unwrap_or_else(|e| e.into_inner()).open_again(id, g.reply.card.clone(), true, Some(now), &|s| offer_again(s, &g.reply.text));
        self.shown_again(id, set.as_ref(), why, Some(now));
        self.note_going(g, "not-sent", &format!("The answer to {} {what}; its card is open again: \"{}\"", g.who(), g.said()));
        self.tell(&g.session, &format!("Your answer to {} {what}. Its card is open again.\n\nYour answer: \"{}\"", g.who(), g.reply.text.trim()));
    }

    /// The answer `g`, whose card came back, is in its session after all. (Not
    /// when that asked the same again since then: that is a question of its own.)
    fn there_late(&self, g: &Going) -> bool {
        self.get(&g.reply.set).is_none_or(|s| s.at_ms <= g.typed_ms) && (self.arrivals.there)(&g.session, &g.typed, g.typed_ms) == Some(true)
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
            if self.there_late(g) {
                return self.came_late(g);
            }
            if from.elapsed() >= self.arrivals.late {
                if self.get(id).is_none() {
                    self.take_going(g);
                }
                return;
            }
            std::thread::sleep(EVERY);
        }
    }

    /// `g` came while its card was open again: the card is over, answered with it.
    fn came_late(&self, g: &Going) {
        let id = &g.reply.set;
        if !self.is_in(g, In::There) {
            return;
        }
        if let Some(d) = self.decisions.get()
            && let Some(card) = d.answered_by(id)
        {
            d.note_answer(&card, g.reply.text.trim());
        }
        self.close_where(&g.session, |s| s.id == *id, |_| CloseWhy::AnsweredHere, true);
        self.note_going(g, "delivered", &format!("The answer to {} reached it late; its card is closed: \"{}\"", g.who(), g.said()));
    }

    /// Before the open card `set` is answered again, however long after: its
    /// first answer may have come after all (an error that says so).
    pub(super) fn first_answer_first(&self, set: &QuestionSet) -> Result<()> {
        let Some(g) = self.going(&set.id).filter(|g| g.back_ms.is_some()) else { return Ok(()) };
        if self.there_late(&g) {
            self.came_late(&g);
            bail!(Late(format!("already answered: your first answer reached {} after all: \"{}\"", g.who(), g.said())));
        }
        self.take_going(&g);
        Ok(())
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

/// What the user had answered stays on the card, one tap away, unless it is
/// one of its answers already. (A dialog has its own answers.)
#[allow(clippy::needless_update)] // (`Rec` may have more to say by then.)
fn offer_again(set: &mut QuestionSet, words: &str) {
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
        t.options.push(questions::Rec { label: crate::gist::cut_at_word(words, 80), why: "What you had answered.".into(), choice: json!({ "other": words }), ..Default::default() });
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
        a.arrivals.there = Arc::new(move |_: &str, _: &str, _: u64| {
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

        fn answer_in(&self, q: &QuestionSet, words: &str, t: Value) -> Result<QuestionSet> {
            let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": words }), attachments: vec![] }];
            self.a.reply_to(&self.a.get(&q.id).unwrap(), &answer, true, Some(t))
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
        for (n, (why, typed_there)) in [("the user typed there themselves", true), ("the session has ended", false), ("the session asks something else by now", false), ("its conversation was started anew", true)].into_iter().enumerate() {
            let mut s = shed(&says(&[Some(false)]));
            let session = format!("tw-land3{n}");
            let (q, card) = s.asked(&session);
            if typed_there {
                s.a.arrivals.by_hand = Arc::new(|_: &str, text: &str, _: u64| (text == YES).then_some(Hand::Theirs));
                // (Cleared, and typed there after that: what came before can't be told.)
                s.a.arrivals.anew = Arc::new(move |_: &str, since: u64| n == 3 && since > 0);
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
        s.a.arrivals.by_hand = Arc::new(|_: &str, text: &str, _: u64| (text == YES).then_some(Hand::Behind));
        let (q, card) = s.asked("tw-land21");
        let told = s.told();
        s.answer(&q, YES).unwrap();
        until(|| s.over(&q, &card) && s.looked_for() == 0 && s.wrote("went in behind what stood in its input box") == 1);
        nap(150);
        assert!(s.over(&q, &card));
        assert_eq!((s.told(), s.requests.lock().unwrap().clone(), s.typed.lock().unwrap().len(), s.wrote("didn't reach it")), (told, vec![YES.to_string()], 1, 0));
    }

    /// The card is back for long, and nobody looks for the first answer any
    /// more: the next one does, before it is typed. Not when the session asked
    /// the same again since then.
    #[test]
    fn the_next_answer_looks_for_the_first_one_however_late() {
        for (n, asked_again) in [false, true].into_iter().enumerate() {
            let there = says(&[Some(false)]);
            let s = shed(&there);
            let (q, card) = s.asked(&format!("tw-land43{n}"));
            s.answer(&q, YES).unwrap();
            until(|| s.back(&q, &card));
            nap(100);
            *there.lock().unwrap() = vec![Some(true)];
            nap(50);
            assert!(s.back(&q, &card), "nobody looks by itself");
            if asked_again {
                s.a.inner.lock().unwrap().sets[0].at_ms = crate::history::now_ms() + 1;
                assert_eq!(s.answer(&q, "No, by length.").unwrap().state.phase, Phase::Answered);
                until(|| s.typed.lock().unwrap().len() == 2);
                assert_eq!((s.requests.lock().unwrap().clone(), s.looked_for()), (vec!["No, by length.".to_string()], 0));
            } else {
                assert!(s.answer(&q, "No, by length.").unwrap_err().to_string().starts_with("already answered: your first answer reached boats after all"));
                assert!(s.over(&q, &card));
                assert_eq!((s.typed.lock().unwrap().len(), s.requests.lock().unwrap().clone(), s.looked_for()), (1, vec![YES.to_string()], 0));
            }
        }
    }

    /// A first answer that waits for the next one outlives a restart with its
    /// card, and goes with the next answer elsewhere once that card is over.
    #[test]
    fn a_first_answer_is_kept_as_long_as_its_card() {
        for over in [false, true] {
            let s = shed(&says(&[Some(false)]));
            let (q, card) = s.asked(&format!("tw-land44{over}"));
            s.answer(&q, YES).unwrap();
            until(|| s.back(&q, &card) && s.told() == 1);
            {
                let mut i = s.a.inner.lock().unwrap();
                i.going[0].back_ms = Some(1);
                if over {
                    i.sets.clear();
                }
            }
            let next = shed(&says(&[Some(false)]));
            restarted(&s, &next, live(SessionStatus::Idle));
            nap(80);
            assert_eq!(next.looked_for(), usize::from(!over), "over {over}");
            // The next answer, to another session's question.
            let (other, card) = s.asked(&format!("tw-land45{over}"));
            s.answer(&other, "By length.").unwrap();
            until(|| s.back(&other, &card));
            assert_eq!(s.looked_for(), if over { 1 } else { 2 }, "over {over}");
        }
    }

    /// One that comes while its card is back closes it again, with the
    /// answer; and a second answer is never typed beside it.
    #[test]
    fn an_answer_that_comes_late_closes_its_card_again() {
        for by_tap in [false, true] {
            let there = says(&[Some(false)]);
            let mut s = shed(&there);
            s.a.arrivals.late = Duration::from_secs(20);
            let (q, card) = s.asked(if by_tap { "tw-land41" } else { "tw-land42" });
            s.answer(&q, YES).unwrap();
            until(|| s.back(&q, &card));
            if by_tap {
                // (Nobody looks but the second answer, before it is typed.)
                s.a.arrivals.there = Arc::new(|_: &str, _: &str, _: u64| Some(true));
                let e = s.answer(&q, "No, by length.").unwrap_err();
                assert!(e.to_string().starts_with("already answered: your first answer reached boats after all"), "{e}");
            } else {
                *there.lock().unwrap() = vec![Some(true)];
            }
            until(|| s.over(&q, &card));
            assert_eq!((s.d.get(&card).unwrap().answer.as_str(), s.typed.lock().unwrap().len(), s.requests.lock().unwrap().clone(), s.looked_for()), (YES, 1, vec![YES.to_string()], 0));
            assert_eq!(s.wrote("reached it late; its card is closed"), 1);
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
        s.a.arrivals.there = Arc::new(move |_: &str, text: &str, _: u64| Some(text == "By length." && typed.lock().unwrap().len() == 2));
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
