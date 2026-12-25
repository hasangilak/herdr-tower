//! The last look before an answer in words is typed.
//!
//! An answer belongs to the question it was given to. Between the press and
//! the first key its session's terminal is looked at, a side question's panel
//! is closed, somebody else at the terminal is waited for; an answer that
//! waits for a turn's end has that whole turn in between. So right before the
//! keys, in the step that sees whether the session is at rest, it is looked at
//! whether that question is still the last one, open, and the same by its id
//! and its words (`Asks::still_asked`). If not, nothing is typed (`NotAsked`):
//! the words go back to whoever gave them, and nobody reads that it is
//! answered.
//!
//! The cards alone can't say it: a turn's last message is on one only a few
//! seconds after its end. So the session itself is asked what it said last
//! (`latest`): by its transcript, by its hooks, by the turn count since the
//! last end that was read, else by its screen. Right after a turn's end that
//! may be unknown for a moment: the answer waits for it (`NotYet`), as for a
//! session at work.
//!
//! A turn that asks nothing (background work that came back) leaves the
//! question open: its answer goes in, and names it (`Bare`). No rule of words
//! can tell for sure that a message asks nothing, and a "Yes" alone is read
//! as the answer to what was said last.

use super::*;

/// How long after a turn's end what it said may not be written down yet
/// (`turn_message` waits for it, too).
const SETTLED_MS: u64 = 4_000;
/// How much earlier than Herdr's word of a turn's end its message may be noted.
const EARLY_MS: u64 = 5_000;
/// The part of a message that is read from a screen says which it is from this many characters on.
const TELLS: usize = 40;

/// Looks at what a session asks now (its terminal as Herdr has it this moment): an error, and nothing is typed.
pub(super) type Still<'a> = &'a dyn Fn(&Value) -> Result<()>;

/// Not a key of an answer went: its question isn't the last one any more, or nobody can tell.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum NotAsked {
    /// Another one stands there.
    Else { who: String },
    /// It is over.
    Over { id: String, who: String, why: CloseWhy },
    /// What its session said last can't be read.
    Unread { who: String },
}

/// Why, of its session, "it".
pub(super) const ASKS_ELSE: &str = "it asks something else by now";
pub(super) const IS_OVER: &str = "its question is over";
const UNREAD: &str = "what it said last can't be read, so nobody can tell whether it still asks this";

impl NotAsked {
    /// For the tower whose own answer it was.
    pub fn what(&self) -> &'static str {
        match self {
            NotAsked::Else { .. } => ASKS_ELSE,
            NotAsked::Over { .. } => IS_OVER,
            NotAsked::Unread { .. } => UNREAD,
        }
    }

    /// For the user whose words it had.
    pub fn why(&self) -> String {
        match self {
            NotAsked::Over { id, why, .. } => over_line(why, id, "it"),
            _ => self.what().into(),
        }
    }
}

/// Why a question is over, without the "already answered" an answer that came too late begins with: this one isn't in.
fn over_line(why: &CloseWhy, id: &str, who: &str) -> String {
    match why {
        CloseWhy::Dismissed => "the question was dismissed".into(),
        CloseWhy::NothingAsked => "it turned out to ask nothing".into(),
        _ => why.late(id, who).trim_start_matches("already answered: ").to_string(),
    }
}

impl std::fmt::Display for NotAsked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotAsked::Else { who } => write!(f, "Nothing was typed: the question changed, {who} asks something else by now"),
            NotAsked::Over { id, who, why } => write!(f, "Nothing was typed: {}", over_line(why, id, who)),
            NotAsked::Unread { who } => write!(f, "Nothing was typed: what {who} said last can't be read, so nobody can tell whether it still asks this"),
        }
    }
}

impl std::error::Error for NotAsked {}

/// Not a key of it went: its session's turn ended just now, and what that said isn't known yet.
#[derive(Debug)]
pub(super) struct NotYet(String);

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "what {} said at the end of its turn isn't known yet", self.0)
    }
}

impl std::error::Error for NotYet {}

/// Not a key of it went: other words than its question were said last, and it doesn't name what it answers.
#[derive(Debug)]
pub(super) struct Bare(String);

impl std::fmt::Display for Bare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} said something else since it asked this", self.0)
    }
}

impl std::error::Error for Bare {}

/// What a session said last.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Latest {
    Said(String),
    /// As far as its screen shows it: maybe only the end.
    Shown(String),
    /// Its turn ended a moment ago, and what it said isn't known yet.
    NotYet,
    Unread,
}

/// The last turn's end the tower read (`Asks::finished`): what it said. Kept over a restart for a session whose question
/// is open or whose answer waits (`Asks::ends_that_count`): for one without hooks and transcript here (Codex, another
/// machine) its screen alone would have to say it then.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct End {
    pub turn: Option<u64>,
    pub created_ms: Option<u64>,
    pub at_ms: u64,
    pub said: String,
}

/// What `latest` is asked.
pub(super) struct Look<'a> {
    pub address: &'a str,
    /// Its terminal, as Herdr has it now.
    pub row: &'a Value,
    /// The question an answer is for.
    pub asked: &'a QuestionSet,
    pub end: Option<End>,
}

/// What the session of `look` said last.
pub(super) fn latest(look: &Look) -> Latest {
    let (address, t) = (look.address, look.row);
    let here = hc::agent_app(t).as_deref() == Some("claude-code") && !address.contains('/');
    let pid = t["foreground"]["pid"].as_u64().filter(|_| here);
    let written = pid.and_then(|p| questions::transcript_of(p as u32)).filter(|j| !questions::stopped_by_user(j)).and_then(|j| questions::last_assistant_text(&j));
    let hook = crate::daemon::sessions::registry().get(address).filter(|s| !s.said.is_empty()).map(|s| Hook { over: s.said_ms >= s.prompt_ms, said: s.said, at_ms: s.said_ms });
    let known = Known { written, hook, end: look.end.clone(), turn: turn_of(t), created_ms: hc::created_ms(t), since_ms: t["status_ms"].as_u64(), now_ms: crate::history::now_ms() };
    known.latest(look.asked, || last_message(address, t))
}

/// What a session's hooks said at a turn's end last, and when.
#[derive(Debug, Clone)]
struct Hook {
    said: String,
    at_ms: u64,
    /// No prompt came since.
    over: bool,
}

/// What is known of a session's last message, and from where.
#[derive(Debug, Clone, Default)]
struct Known {
    /// Its transcript's last message, with no prompt behind it.
    written: Option<String>,
    hook: Option<Hook>,
    end: Option<End>,
    /// Herdr's turn count, when its terminal was made, since when it is at rest.
    turn: Option<u64>,
    created_ms: Option<u64>,
    since_ms: Option<u64>,
    now_ms: u64,
}

impl Known {
    fn latest(self, asked: &QuestionSet, screen: impl FnOnce() -> Option<String>) -> Latest {
        // (Its question is the transcript's last word, and no prompt came since: nothing did.)
        if let Some(w) = self.written.as_ref().filter(|w| same_words(asked, w)) {
            return Latest::Said(w.clone());
        }
        let settled = self.since_ms.is_none_or(|t| self.now_ms.saturating_sub(t) > SETTLED_MS);
        // (The hook's word comes with the turn's end, the transcript's last line maybe a moment later.)
        if let Some(h) = self.hook.as_ref().filter(|h| h.over && self.since_ms.is_some_and(|t| h.at_ms + EARLY_MS >= t)) {
            return Latest::Said(h.said.clone());
        }
        // No turn ended since the last one that was read, and it is at rest since then, or long enough for a new one to be known.
        // (Herdr doesn't count one that leaves background work running.)
        let same = |a: Option<u64>, b: Option<u64>| a.is_none() || b.is_none() || a == b;
        if let Some(e) = self.end.filter(|e| e.turn.is_some() && e.turn == self.turn && same(e.created_ms, self.created_ms))
            && (settled || self.since_ms.is_none_or(|t| t <= e.at_ms))
        {
            return Latest::Said(e.said);
        }
        if !settled {
            return Latest::NotYet;
        }
        // (With no prompt since, it is the whole message; the transcript has one in several parts, and the last is one of them.)
        if let Some(h) = self.hook.as_ref().filter(|h| h.over && h.at_ms + EARLY_MS >= asked.at_ms) {
            return Latest::Said(h.said.clone());
        }
        if let Some(w) = self.written {
            return Latest::Said(w);
        }
        // (A prompt of its own there that said nothing: `!` commands, a turn stopped with Esc.)
        if let Some(h) = self.hook.filter(|h| h.at_ms + EARLY_MS >= asked.at_ms) {
            return Latest::Said(h.said);
        }
        screen().map_or(Latest::Unread, Latest::Shown)
    }
}

/// `s` without its white space: a screen breaks lines anew.
fn solid(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `said` is the message that asks `set`, all of it.
fn same_words(set: &QuestionSet, said: &str) -> bool {
    // (Its end is what a set keeps, and what its id is made of.)
    let end = questions::text_set("", "", said, "").detail;
    !set.detail.trim().is_empty() && solid(&end) == solid(&set.detail)
}

/// `shown`, read from a screen, is that message or the end of it. (By its letters and numbers: a screen draws its marks,
/// lists and tables in its own way.)
fn shows_the_same(set: &QuestionSet, shown: &str) -> bool {
    let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (its, shown) = (letters(&set.detail), letters(shown));
    let part = |all: &str, end: &str| end.chars().count() >= TELLS && all.ends_with(end);
    !its.is_empty() && (its == shown || part(&its, &shown) || part(&shown, &its))
}

/// A message at a turn's end that asks the user something, or may (as `Asks::ended` reads it).
fn asks(message: &str) -> bool {
    !questions::ready_only(message) && (questions::waits_for_user(message).is_some() || questions::turn_question("", "", message, "").is_some())
}

fn who_of(address: &str, r: &Reply) -> String {
    if r.name.is_empty() { address } else { &r.name }.to_string()
}

impl Asks {
    /// The question `r` answers is the last one its session asked, open and
    /// the same, by its id and its words. An error when it isn't, or nobody
    /// can tell: then nothing may be typed. `row`: its terminal now. `named`:
    /// what is typed says what it answers; it has to when the session's last
    /// words are any but the question's (`Bare`).
    pub(super) fn still_asked(&self, address: &str, r: &Reply, waited: bool, named: bool, row: &Value) -> Result<()> {
        let who = who_of(address, r);
        let Some(asked) = self.open_on_its_card(address, r, waited)? else { return Err(NotAsked::Unread { who }.into()) };
        let end = self.last_end(address, &asked, row);
        let (same, words) = match (self.arrivals.said)(&Look { address, row, asked: &asked, end }) {
            Latest::NotYet => return Err(NotYet(who).into()),
            Latest::Unread => return Err(NotAsked::Unread { who }.into()),
            Latest::Said(words) => (same_words(&asked, &words), words),
            Latest::Shown(words) => (shows_the_same(&asked, &words), words),
        };
        match same {
            true => Ok(()),
            false if asks(&words) => Err(NotAsked::Else { who }.into()),
            false if named => Ok(()),
            false => Err(Bare(who).into()),
        }
    }

    /// The last turn's end of `address` that was read. The file of an older tower has none, only the turn it looked at
    /// last: when that look was a while after the turn's end, and `asked` was open then, it was the last question.
    fn last_end(&self, address: &str, asked: &QuestionSet, row: &Value) -> Option<End> {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let looked = || {
            let l = i.turns_at_start.get(address).filter(|l| asked.at_ms <= l.at_ms)?;
            let read = row["status_ms"].as_u64().is_some_and(|t| t + SETTLED_MS <= l.at_ms);
            read.then(|| End { turn: Some(l.turn), created_ms: l.created_ms, at_ms: l.at_ms, said: questions::message_of(asked).into() })
        };
        i.ends.get(address).cloned().or_else(looked)
    }

    /// The question `r` answers, as the tower's cards have it (None: nobody
    /// has it any more). An error when it is over, or another one stands there.
    pub(super) fn open_on_its_card(&self, address: &str, r: &Reply, waited: bool) -> Result<Option<QuestionSet>, NotAsked> {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if i.sets.iter().any(|s| s.session == address && s.kind == "text" && s.id != r.set) {
            return Err(NotAsked::Else { who: who_of(address, r) });
        }
        if let Some(s) = i.sets.iter().find(|s| s.id == r.set) {
            return Ok(Some(s.clone()));
        }
        let past = i.past.iter().rev().find(|s| s.id == r.set);
        if let Some(Phase::Closed { why }) = past.map(|p| &p.state.phase) {
            // (The answer that waited closed it itself, and the user may have put its card away.)
            let its_own = *why == CloseWhy::AnsweredHere || waited && *why == CloseWhy::Dismissed;
            if !its_own {
                return Err(NotAsked::Over { id: r.set.clone(), who: who_of(address, r), why: why.clone() });
            }
        }
        Ok(past.cloned().or_else(|| r.card.as_ref().map(|c| c.set.clone())))
    }

    /// The turns' ends that an answer may still be held against (`End`), for the file.
    pub(super) fn ends_that_count(i: &Inner) -> HashMap<String, End> {
        let counts = |a: &str| i.replies.contains_key(a) || i.sets.iter().any(|s| s.session == a && s.kind == "text");
        i.ends.iter().filter(|(a, _)| counts(a)).map(|(a, e)| (a.clone(), e.clone())).collect()
    }

    /// A turn's end was read: what its session said (None: it couldn't be).
    pub(super) fn turn_said(&self, address: &str, t: &Value, said: Option<&str>) {
        let end = said.map(|said| End { turn: turn_of(t), created_ms: hc::created_ms(t), at_ms: crate::history::now_ms(), said: said.into() });
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match end {
            Some(e) => i.ends.insert(address.to_string(), e),
            None => i.ends.remove(address),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKS: &str = "The boat list has two columns. Shall I sort it by name?";
    const NEXT: &str = "The oars are counted. Shall I delete the old list?";

    /// What a session said last, by what is known of it.
    #[test]
    fn what_a_session_said_last_is_told_by_what_is_known_of_it() {
        let asked = QuestionSet { at_ms: 100_000, ..questions::text_set("t5", "boats", ASKS, "") };
        let hook = |said: &str, at_ms: u64, over: bool| Some(Hook { said: said.into(), at_ms, over });
        let end = |turn: u64, at_ms: u64| Some(End { turn: Some(turn), created_ms: Some(1), at_ms, said: ASKS.into() });
        let said = |s: &str| Latest::Said(s.into());
        // At rest since the question was asked, a minute ago.
        let rests = || Known { turn: Some(5), created_ms: Some(1), since_ms: Some(100_000), now_ms: 160_000, ..Default::default() };
        // A turn ended a second ago.
        let just = || Known { turn: Some(6), since_ms: Some(159_000), ..rests() };
        let screen = Some("What its screen shows.");
        for (what, known, on_screen, latest) in [
            ("its transcript ends with the question", Known { written: Some(ASKS.into()), ..just() }, None, said(ASKS)),
            ("the hooks have the turn's end, the transcript not yet", Known { written: Some("I look at the oars.".into()), hook: hook(NEXT, 159_000, true), ..just() }, None, said(NEXT)),
            ("neither has it", Known { written: Some("I look at the oars.".into()), hook: hook(ASKS, 100_000, false), end: end(5, 100_100), ..just() }, screen, Latest::NotYet),
            ("a short turn: the hooks' word is of the one before", Known { hook: hook(ASKS, 158_000, false), end: end(5, 158_100), ..just() }, screen, Latest::NotYet),
            ("only the transcript has it, a while later", Known { written: Some(NEXT.into()), hook: hook(ASKS, 100_000, false), now_ms: 170_000, ..just() }, None, said(NEXT)),
            ("a message in two parts, seen in its terminal since", Known { written: Some("Shall I sort it by name?".into()), hook: hook(ASKS, 100_000, true), since_ms: Some(150_000), ..rests() }, None, said(ASKS)),
            ("no turn since the one that was read", Known { end: end(5, 100_100), ..rests() }, None, said(ASKS)),
            ("as many turns, and it came to rest a moment ago", Known { end: end(5, 100_100), since_ms: Some(159_000), ..rests() }, screen, Latest::NotYet),
            ("the same, a while later", Known { end: end(5, 100_100), since_ms: Some(150_000), ..rests() }, screen, said(ASKS)),
            ("another terminal has its address", Known { end: end(5, 100_100), created_ms: Some(2), ..rests() }, screen, Latest::Shown("What its screen shows.".into())),
            ("a turn more than was read", Known { end: end(5, 100_100), turn: Some(6), ..rests() }, screen, Latest::Shown("What its screen shows.".into())),
            ("a command at its prompt since", Known { hook: hook(ASKS, 100_000, false), turn: Some(6), ..rests() }, None, said(ASKS)),
            ("its hooks' last word is older than the question", Known { hook: hook(NEXT, 50_000, true), since_ms: None, ..rests() }, None, Latest::Unread),
            ("nothing", rests(), None, Latest::Unread),
        ] {
            assert_eq!(known.latest(&asked, || on_screen.map(String::from)), latest, "{what}");
        }
    }

    /// A new start knows still what a session with an open question said last: for one whose screen can't be read it is
    /// all there is. A turn since then counts, and so does another terminal.
    #[test]
    fn a_new_start_knows_what_was_said_last() {
        let file = std::env::temp_dir().join(format!("tower-last-look-{}.json", std::process::id()));
        let (mut a, _) = super::super::tests::asks();
        a.store = Some(Arc::new((file.clone(), Mutex::new(()))));
        let row = |turn: u64| json!({ "turn": turn, "created_ms": 1 });
        let q = a.asked_after(QuestionSet { created_ms: Some(1), ..questions::text_set("tw-kept1", "boats", ASKS, "") }, true);
        a.turn_said("tw-kept1", &row(5), Some(ASKS));
        a.turn_said("tw-kept2", &row(3), Some("The yard is swept."));
        let kept = {
            a.inner.lock().unwrap().turns.insert("tw-kept1".into(), Looked { created_ms: Some(1), turn: 5, at_ms: q.at_ms + 60_000 });
            a.save();
            let kept = std::fs::read_to_string(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            kept
        };
        assert!(!kept.contains("tw-kept2"), "only one that is asked something: {kept}");
        let (next, _) = super::super::tests::asks();
        next.restore_from(serde_json::from_str(&kept).unwrap(), &mut |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::Idle, turn: Some(5) }, &|_| false, crate::history::now_ms());
        let end = next.inner.lock().unwrap().ends.get("tw-kept1").cloned();
        let asked = next.get(&q.id).unwrap();
        let now = |turn: u64, created_ms: u64| Known { end: end.clone(), turn: Some(turn), created_ms: Some(created_ms), since_ms: Some(1), now_ms: 100_000, ..Default::default() }.latest(&asked, || None);
        assert_eq!((now(5, 1), now(6, 1), now(5, 2)), (Latest::Said(ASKS.into()), Latest::Unread, Latest::Unread));
        // An older tower's file has none, only its last look: long enough after the turn's end, with the question open.
        next.inner.lock().unwrap().ends.clear();
        let looked = |since_ms: u64, at_ms: u64| next.last_end("tw-kept1", &QuestionSet { at_ms, ..asked.clone() }, &json!({ "status_ms": since_ms }));
        let end = looked(q.at_ms, q.at_ms).unwrap();
        assert_eq!((end.turn, end.created_ms, end.said.as_str()), (Some(5), Some(1), ASKS));
        assert!(looked(q.at_ms + 59_000, q.at_ms).is_none(), "its turn ended just before that look");
        assert!(looked(q.at_ms, q.at_ms + 61_000).is_none(), "asked after that look");
    }

    /// Whether the question of an answer is open, by the cards; and with what its session said last, whether it may go in.
    #[test]
    fn an_answer_is_held_against_the_cards_and_the_session() {
        let (mut a, _) = super::super::tests::asks();
        let q = a.asked_after(questions::text_set("tw-open1", "boats", ASKS, ""), true);
        let r = Reply::to(&a.get(&q.id).unwrap(), "Yes.", None, &SessionStatus::Idle, true, 1);
        let card = |a: &Asks, r: &Reply, waited: bool| a.open_on_its_card("tw-open1", r, waited);
        assert_eq!(card(&a, &r, false).unwrap().unwrap().id, q.id);
        // By what its session said last, as far as its screen shows it. (Other words that ask nothing by any rule: it goes
        // in when it names its question.)
        for (shown, goes) in [("he boat list has two columns. Shall I sort it by name?", [true, true]), (NEXT, [false, false]), ("The oars are counted.", [false, true])] {
            a.arrivals.said = Arc::new(move |_: &Look| Latest::Shown(shown.into()));
            let look = |named: bool| a.still_asked("tw-open1", &r, false, named, &Value::Null);
            assert_eq!([look(false).is_ok(), look(true).is_ok()], goes, "{shown}");
            assert_eq!(look(false).is_err_and(|e| e.is::<Bare>()), goes == [false, true], "{shown}");
        }
        // Over, and why. (An answer that waited closed it itself, and its card may have been put away since.)
        let over = |why: CloseWhy| {
            let mut i = a.inner.lock().unwrap();
            let mut set = i.sets.pop().or_else(|| i.past.pop()).unwrap();
            set.state.phase = Phase::Closed { why };
            i.past.push(set);
        };
        for (why, waited, goes) in [
            (CloseWhy::AnsweredHere, true, true),
            (CloseWhy::Dismissed, true, true),
            (CloseWhy::Dismissed, false, false),
            (CloseWhy::Unblocked, true, false),
            (CloseWhy::Settled { what: "PR #41 was merged on GitHub".into() }, false, false),
        ] {
            over(why.clone());
            assert_eq!(card(&a, &r, waited).is_ok(), goes, "{why:?}, waited {waited}");
        }
        // No card knows it any more: the answer has it itself. Without that nobody can tell.
        a.inner.lock().unwrap().past.clear();
        assert_eq!(card(&a, &r, true).unwrap().unwrap().id, q.id);
        let bare = Reply { card: None, ..r.clone() };
        let no = a.still_asked("tw-open1", &bare, true, true, &Value::Null).unwrap_err();
        assert_eq!(no.downcast_ref::<NotAsked>(), Some(&NotAsked::Unread { who: "boats".into() }));
        a.asked_after(questions::text_set("tw-open1", "boats", NEXT, ""), true);
        assert_eq!(card(&a, &r, true), Err(NotAsked::Else { who: "boats".into() }));
    }

    /// A Codex session has no hooks and no transcript here: its last turn's end says what it asks, and its screen isn't
    /// needed. Its question gets its answer at once, short as it is; the next one doesn't.
    #[test]
    fn a_codex_session_is_answered_under_its_own_question() {
        let (mut a, _) = super::super::tests::asks();
        a.arrivals.said = Arc::new(latest);
        let screen = |said: &str| format!("› Fix the fence.\n\n• Ran cargo test\n\n• {said}\n\n› Ask Codex to do anything\n");
        let row = |turn: u64, ended_ms: u64| json!({ "address": "tw-codex1", "status": { "app": "codex", "state": "idle" }, "state": "live", "turn": turn, "created_ms": 1, "status_ms": ended_ms });
        let read = |said: &str| questions::message_from_screen(&screen(said)).unwrap();
        let (now, short) = (crate::history::now_ms(), "Fixed. Shall I paint it?");
        a.turn_said("tw-codex1", &row(3, now), Some(&read(short)));
        let q = a.asked_after(questions::text_set("tw-codex1", "fence", &read(short), ""), true);
        let r = Reply::to(&a.get(&q.id).unwrap(), "Yes.", None, &SessionStatus::Idle, true, now);
        let goes = |row: &Value| a.still_asked("tw-codex1", &r, false, false, row);
        assert!(goes(&row(3, now)).is_ok());
        // Its next turn ended: not known at first, then it asks something else.
        assert!(goes(&row(4, now)).unwrap_err().is::<NotYet>());
        a.turn_said("tw-codex1", &row(4, now), Some(&read("Painted. Shall I delete the old brush?")));
        assert_eq!(goes(&row(4, now)).unwrap_err().downcast_ref::<NotAsked>(), Some(&NotAsked::Else { who: "fence".into() }));
        // By its screen alone.
        assert!(shows_the_same(&q, &read(short)) && !shows_the_same(&q, &read("Shall I paint it?")));
    }

    /// The same message is the same, however a screen breaks it; one that ends on the same question is another. A part
    /// that a screen shows has to be long enough to tell.
    #[test]
    fn a_question_is_the_same_by_all_its_words() {
        let set = questions::text_set("t5", "boats", ASKS, "");
        let long = format!("{}{ASKS}", "One more boat is in the harbour. ".repeat(80));
        assert!(same_words(&set, ASKS) && same_words(&set, "The boat list has two\n  columns. Shall I sort it by name?\n"));
        assert!(same_words(&questions::text_set("t5", "boats", &long, ""), &long));
        for other in [NEXT, "The oars are counted. Shall I sort it by name?", "Shall I sort it by name?", ""] {
            assert!(!same_words(&set, other), "{other}");
        }
        assert!(!same_words(&QuestionSet::default(), ""), "a set without words is like nothing");
        assert!(shows_the_same(&set, "The boat list has two\ncolumns. Shall I sort it by name?"));
        assert!(shows_the_same(&set, "he boat list has two columns. Shall I sort it by name?"));
        assert!(shows_the_same(&questions::text_set("t5", "boats", "- The **boat list** has `two` columns.\n\nShall I sort it by name?", ""), "• The boat list has two columns.\n  Shall I sort it by name?"));
        assert!(!shows_the_same(&set, "Shall I sort it by name?") && !shows_the_same(&set, NEXT));
    }

    /// The keys go only to a session at rest that still asks: looked at in this order, with its terminal as it is then.
    #[test]
    fn the_last_look_is_right_before_the_keys() {
        let row = |state: &str| hc::Lookup::Found(json!({ "state": "live", "status": { "state": state }, "turn": 7 }));
        let asked = std::cell::Cell::new(0);
        let still = |ok: bool| {
            let asked = &asked;
            move |t: &Value| {
                asked.set(asked.get() + 1);
                assert_eq!(turn_of(t), Some(7));
                if ok { Ok(()) } else { Err(NotAsked::Else { who: "boats".into() }.into()) }
            }
        };
        assert!(may_go("t5", "Yes.", row("idle"), &still(true)).unwrap().contains(&"Yes.".to_string()));
        assert!(may_go("t5", "Yes.", row("idle"), &still(false)).unwrap_err().is::<NotAsked>());
        assert_eq!(asked.get(), 2);
        assert!(may_go("t5", "Yes.", row("working"), &still(true)).unwrap_err().is::<AtWork>());
        assert!(may_go("t5", "Yes.", hc::Lookup::Gone, &still(true)).is_err() && may_go("t5", "Yes.", hc::Lookup::Unreachable("busy".into()), &still(true)).is_err());
        assert_eq!(asked.get(), 2, "nothing is looked at there");
    }

    /// Whoever's answer it was reads why nothing was typed, and never that it is answered.
    #[test]
    fn why_nothing_was_typed_never_says_answered() {
        let over = |why: CloseWhy| NotAsked::Over { id: "q-1".into(), who: "boats".into(), why };
        for (no, reads, back) in [
            (NotAsked::Else { who: "boats".into() }, "the question changed, boats asks something else by now", ASKS_ELSE),
            (over(CloseWhy::Unblocked), "boats isn't asking this any more", "it isn't asking this any more"),
            (over(CloseWhy::SessionGone), "boats isn't there any more", "it isn't there any more"),
            (over(CloseWhy::Settled { what: "PR #41 was merged on GitHub".into() }), "PR #41 was merged on GitHub", "PR #41 was merged on GitHub"),
            (over(CloseWhy::Dismissed), "the question was dismissed", "the question was dismissed"),
            (NotAsked::Unread { who: "boats".into() }, "what boats said last can't be read", UNREAD),
        ] {
            let read = no.to_string();
            assert!(read.starts_with("Nothing was typed: ") && read.contains(reads) && !read.contains("already answered"), "{read}");
            assert!(no.why().starts_with(back), "{}", no.why());
        }
    }
}
