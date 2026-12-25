//! Whose word an answer is. Answering what waits for the user, taking it off
//! and putting it on hold are theirs: pressed on the Mac or the phone, or run
//! in a shell of their own in Herdr. A tower or a session does it for them
//! only on what they said to it since the thing came up: it works on those
//! words now, or it gives them (`--user-said`) and they are among what it
//! heard. Else it is refused, in one sentence, and what waits stays as it was.
//! What a session or a tower has `tower ask` say is its own message, none of
//! theirs (`asked_by_another`), and a plan's question on their card is
//! answered (`tower plan answer`) by the same rule.
//!
//! The phone never comes through here (its requests are the daemon's own,
//! `desk`), nor does `tower recommend`: its own rules decide what the tower
//! answers itself.

use serde_json::Value;

use super::{Daemon, brains, typed};
use crate::brain;
use crate::peers::{self, Caller};
use crate::protocol::{Request, Response};

/// What is asked for, in the words a refusal begins with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Answer,
    Dismiss,
    Hold,
    Unhold,
    /// `tower pr unhold`: the PR goes in by itself again, so that is their word too, whatever a tower sees done.
    LetIn,
}

impl Act {
    fn not_done(self) -> &'static str {
        match self {
            Act::Answer => "Not answered",
            Act::Dismiss => "Not dismissed",
            Act::Hold => "Not put on hold",
            Act::Unhold | Act::LetIn => "Not let go from hold",
        }
    }

    /// Since when the user's words count, and what becomes of it without them.
    fn else_(self) -> (&'static str, &'static str) {
        match self {
            Act::Unhold | Act::LetIn => ("it was put on hold", "it stays on hold"),
            _ => ("this came up", "it still waits for the user"),
        }
    }
}

/// What a tower or a session can show of the user's word.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Word {
    /// It, as a refusal names it.
    pub who: String,
    /// It works on the user's words now, not on a note.
    pub on_it: bool,
    /// What the user said to it lately, and when, oldest first.
    pub heard: Vec<(u64, String)>,
}

/// Whether `caller` may do `act` for the user, to what came up at `since`.
/// `said`: the user's words, as it gives them (may be empty). The words it
/// goes by (None: the user did it), or why not, as one sentence.
pub fn may(act: Act, caller: &Caller, word: &Word, since: u64, said: &str) -> Result<Option<String>, String> {
    let (no, who, said) = (act.not_done(), &word.who, said.trim());
    let (since_when, stays) = act.else_();
    match caller {
        Caller::User => return Ok(None),
        Caller::Unknown => {
            return Err(format!("{no}: the tower can't tell whose terminal this comes from, so the user does it on the card, tells their tower, or runs it in a shell of their own in Herdr."));
        }
        Caller::Brain(_) | Caller::Note(_) | Caller::Session(_) => {}
    }
    let mut lately = word.heard.iter().rev().filter(|(at, _)| *at > since).map(|(_, w)| w);
    if !said.is_empty() {
        return match lately.find(|w| says(w, said)) {
            Some(w) => Ok(Some(w.clone())),
            None => Err(format!("{no}: those words aren't a whole sentence of what the user said to {who} since {since_when}, so {stays}.")),
        };
    }
    match lately.next() {
        None => Err(format!("{no}: the user has said nothing to {who} since {since_when}, so {stays}.")),
        Some(_) if !word.on_it => {
            let how = match act {
                Act::Answer | Act::Dismiss => "if they did decide it since it came up, give the whole sentence with --user-said \"<what they said>\"",
                Act::Hold => "if they did say to wait, give their words as they said them with --reason",
                Act::Unhold => "if what it waited for is done, a tower says so with --why",
                Act::LetIn => "if they did say that it may go in, give the whole sentence with --reason \"<what they said>\"",
            };
            Err(format!("{no}: {who} isn't working on the user's words now, so {stays}; {how}."))
        }
        Some(w) => Ok(Some(w.clone())),
    }
}

/// `may`, for a hold: its reason is the user's words, and they may have been
/// said before the card came up ("hold the release until Monday").
pub fn may_hold(caller: &Caller, word: &Word, since: u64, reason: &str) -> Result<Option<String>, String> {
    match word.heard.iter().rev().find(|(_, w)| quotes(w, reason)) {
        Some((_, w)) if !matches!(caller, Caller::User | Caller::Unknown) => Ok(Some(w.clone())),
        _ => may(Act::Hold, caller, word, since, ""),
    }
}

/// `may`, for letting go what was put on hold at `held`: a tower does it by
/// itself when what it waited for is done, and says so (`why`): it only
/// brings the card back to the user.
pub fn may_unhold(caller: &Caller, word: &Word, held: u64, why: &str) -> Result<Option<String>, String> {
    match caller {
        Caller::Brain(_) | Caller::Note(_) if !why.trim().is_empty() => Ok(None),
        _ => may(Act::Unhold, caller, word, held, ""),
    }
}

/// The words of `s`, case and signs aside.
fn plain(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whether `words` are one or more whole sentences in a row of what the user
/// `said`, word for word (case and signs aside). A piece of one may say the
/// opposite ("not the second one"), or leave out what it hangs on ("once the
/// build is green").
fn says(said: &str, words: &str) -> bool {
    let mut sentences = vec![vec![]];
    for line in said.lines() {
        for word in line.split_whitespace() {
            sentences.last_mut().unwrap().extend(plain(word));
            if word.trim_end_matches(['"', '\'', ')', '”', '’', '»']).ends_with(['.', '!', '?', '…']) {
                sentences.push(vec![]);
            }
        }
        sentences.push(vec![]);
    }
    sentences.retain(|s| !s.is_empty());
    let words = plain(words);
    !words.is_empty() && (0..sentences.len()).any(|i| (i + 1..=sentences.len()).any(|j| sentences[i..j].concat() == words))
}

/// Whether `words` stand in what the user `said`, word for word (case and
/// signs aside): two or more in a row, or all they said.
fn quotes(said: &str, words: &str) -> bool {
    let (said, words) = (plain(said), plain(words));
    !words.is_empty() && (said == words || words.len() > 1 && said.windows(words.len()).any(|w| w == words))
}

/// Who runs a command in the terminal `from`, and what it can show of the
/// user's word. A terminal is a tower by the daemon's own list, not by its
/// name alone: a session may take one. Only while the list has no tower of
/// that name (just after a start) it is the terminal Herdr has under it,
/// where the user's words to that tower go.
fn giver(from: Option<&str>) -> (Caller, Word) {
    if peers::by_button(from) {
        return (Caller::User, Word::default());
    }
    match peers::who(from) {
        Caller::Brain(b) | Caller::Note(b) => {
            let here = from.and_then(|f| crate::hc::get(f.trim())).and_then(|t| t["address"].as_str().map(String::from));
            let the_tower = |here: &str| brains::is_brain_address(here) || (brains::name_at(&b).is_none() && crate::hc::get(&b).is_some_and(|t| t["address"] == here));
            if !here.as_deref().is_some_and(the_tower) {
                return (Caller::Unknown, Word::default());
            }
            let turn = brain::turn_of(&b);
            let on_a_note = Daemon::brain_tag(from, None).is_none_or(|t| t.relay);
            let on_it = turn.took || (turn.user == Some(true) && !on_a_note);
            let word = Word { who: b.clone(), on_it, heard: brain::heard(&b) };
            (if on_it { Caller::Brain(b) } else { Caller::Note(b) }, word)
        }
        Caller::Session(a) => {
            let word = Word { who: a.clone(), on_it: typed::users_turn(&a), heard: brain::heard(&a) };
            (Caller::Session(a), word)
        }
        // A shell of the user's own: not one an agent has just been started in, before Herdr says so.
        Caller::User if from.and_then(|f| crate::hc::get(f.trim())).is_none_or(|t| runs_an_agent(&t)) => (Caller::Unknown, Word::default()),
        c => (c, Word::default()),
    }
}

/// An agent is what this terminal was started with, or what runs in it now.
fn runs_an_agent(t: &Value) -> bool {
    let agent = |a: &Value| a.as_str().is_some_and(|a| ["claude", "cca", "codex"].contains(&a.rsplit('/').next().unwrap_or("")));
    let argv = |v: &Value, first: usize| v.as_array().is_some_and(|a| a.iter().take(first).any(agent));
    argv(&t["argv"], usize::MAX) || argv(&t["foreground"]["argv"], 2)
}

/// A plan's question answered by a command, as the answer to its card that it
/// is. None: anything else, or a question that isn't on a card (`card`).
fn plan_answer(req: &Request, card: &dyn Fn(&str, &str) -> Option<String>) -> Option<Request> {
    let Request::Plan { action, id, body: Some(b), .. } = req else { return None };
    let word = |k: &str| b[k].as_str().map(String::from);
    let target = (action == "answer").then(|| card(id, &word("question")?)).flatten()?;
    Some(Request::Answer { target, answers: Value::Null, submit: true, from: word("from"), said: word("said").unwrap_or_default() })
}

/// What waits for the user under a name, and since when it asks what it asks now.
#[derive(Debug, Clone, PartialEq)]
enum Waits {
    /// A decision; `held`: since when it is on hold (else the same).
    Decision { since: u64, held: u64 },
    /// A question set, by its id.
    Set { id: String, since: u64 },
    /// It is over, or was never there: the one who carries it out says so, and nothing is done to it.
    Over,
    /// A session with no question the tower knows of.
    Nothing,
}

/// `req`, as it may be carried out when `caller` gives it. A question named
/// by its session is the one the user could see there. Err: why not.
fn as_theirs(req: Request, caller: &Caller, word: &Word, waits: &dyn Fn(&str) -> Waits) -> Result<Request, String> {
    let (act, target) = match &req {
        Request::Answer { target, .. } => (Act::Answer, target),
        Request::Dismiss { id, .. } => (Act::Dismiss, id),
        Request::Hold { id, unhold: false, .. } => (Act::Hold, id),
        Request::Hold { id, .. } => (if crate::decisions::is_id(id) { Act::Unhold } else { Act::LetIn }, id),
        _ => return Ok(req),
    };
    if *caller == Caller::User {
        return Ok(req);
    }
    let (since, held, set) = match waits(target) {
        Waits::Decision { since, held } => (since, held, None),
        Waits::Set { id, since } => (since, since, Some(id)),
        Waits::Over => return Ok(req),
        Waits::Nothing => return Err(format!("{}: the tower knows no dialog open in {target}; tower questions lists what is asked, by its id.", act.not_done())),
    };
    let done = match &req {
        Request::Answer { said, .. } | Request::Dismiss { said, .. } => may(act, caller, word, since, said),
        Request::Hold { reason, unhold: false, .. } => may_hold(caller, word, since, reason),
        Request::Hold { reason, .. } if act == Act::LetIn => may(act, caller, word, held, reason),
        Request::Hold { reason, .. } => may_unhold(caller, word, held, reason),
        _ => return Ok(req),
    };
    match done {
        Ok(words) => {
            let words = words.map_or("(none needed)".into(), |w| format!("\"{}\"", crate::agenda::clip(&w, 120)));
            eprintln!("[word] {act:?} {target} by {}, on the user's words: {words}", caller.name());
        }
        Err(mut why) => {
            // What a tower would answer a session itself has its own way in.
            if set.is_some() && act == Act::Answer && matches!(caller, Caller::Brain(_) | Caller::Note(_)) {
                why = format!("{} (your own pick for it goes in with tower recommend).", why.trim_end_matches('.'));
            }
            if act == Act::Dismiss && matches!(caller, Caller::Brain(_) | Caller::Note(_)) && set.is_none() {
                why = format!("{} (a raise of your own that is moot goes with tower take-back).", why.trim_end_matches('.'));
            }
            eprintln!("[word] {act:?} {target} by {} refused: {why}", caller.name());
            return Err(why);
        }
    }
    Ok(match (req, set) {
        (Request::Answer { answers, submit, from, said, .. }, Some(target)) => Request::Answer { target, answers, submit, from, said },
        (req, _) => req,
    })
}

/// Who raises something from the terminal `from`, for `Decision::raised_by`:
/// a tower by its name, a session by its address.
pub fn raiser(from: Option<&str>) -> String {
    match giver(from).0 {
        Caller::Brain(b) | Caller::Note(b) => b,
        Caller::Session(a) => a,
        Caller::User => "the user".into(),
        Caller::Unknown => "someone the tower doesn't know".into(),
    }
}

/// Which tower `caller` is, for taking back what it raised. Err: it is none.
fn tower_of(caller: &Caller) -> Result<&str, String> {
    match caller {
        Caller::Brain(b) | Caller::Note(b) => Ok(b),
        Caller::User => Err("Not taken back: this is a tower's way to take back what it raised itself; tower dismiss takes a card off for the user.".into()),
        Caller::Session(_) | Caller::Unknown => Err("Not taken back: only the tower that raised it takes it back.".into()),
    }
}

/// Whose `tower ask` is, when it isn't the user's own.
#[derive(Debug, PartialEq)]
enum Asker {
    /// A session, or a tower: a message of its own.
    Another,
    /// The tower it is meant for.
    Itself,
    /// A terminal is named, and it can't be told whose.
    Unknown,
}

/// Who has `tower ask` say something to the tower called `to`. None: the
/// user, in a window, in a shell of their own, or in one outside Herdr
/// (`from`: none), as they always could.
fn asker(caller: &Caller, from: Option<&str>, to: &str) -> Option<Asker> {
    match caller {
        Caller::User => None,
        Caller::Unknown => from.is_some_and(|f| !f.trim().is_empty()).then_some(Asker::Unknown),
        Caller::Brain(b) | Caller::Note(b) if b == to => Some(Asker::Itself),
        Caller::Brain(_) | Caller::Note(_) | Caller::Session(_) => Some(Asker::Another),
    }
}

/// What waits under the decision `id`. (One that is over waits for nothing. But a merge card that went is back when it
/// is put on hold, and dismissed it still says that its PR waits: `late`, it goes by the user's word as an open one does.)
fn waits_at(decisions: &super::decisions::Decisions, id: &str, late: bool) -> Waits {
    let gone = || decisions.gone_since(id).filter(|_| late).map(|at| (at, at));
    decisions.asked_since(id).or_else(gone).map_or(Waits::Over, |(since, held)| Waits::Decision { since, held })
}

/// The same for a PR that is held by its name: since it is known, and since it is held.
fn pr_waits(p: &crate::prs::Pr) -> Waits {
    if p.open() { Waits::Decision { since: p.found_ms, held: p.held_ms.unwrap_or(p.found_ms) } } else { Waits::Over }
}

/// The same for a PR that the tower doesn't know yet: since they held it (`ahead`), or, before that, anything they said
/// may be meant for it. Whose word it is counts as for any other.
fn ahead_waits(ahead: Option<crate::decisions::Ahead>) -> Waits {
    let held = ahead.map_or(0, |a| a.since_ms);
    Waits::Decision { since: 0, held }
}

/// `req` counts on a card that is over too (`waits_at`).
fn late(decisions: &super::decisions::Decisions, req: &Request) -> bool {
    match req {
        Request::Hold { unhold, .. } => !unhold,
        Request::Dismiss { id, .. } => decisions.get(id).is_some_and(|d| d.kind == crate::decisions::Kind::Merge),
        _ => false,
    }
}

impl Daemon {
    /// `tower take-back <id> --why`: a tower takes back its own raise that is
    /// moot. It needs no word of the user's: nothing is answered or sent.
    pub(super) fn take_back_raise(&self, id: &str, why: &str, from: Option<&str>) -> Response {
        let caller = giver(from).0;
        match tower_of(&caller).and_then(|who| self.decisions.take_back_raise(id.trim(), who, why)) {
            Ok(d) => Response { ok: true, error: None, state: Some(serde_json::json!({ "id": d.id, "state": d.state.word(), "title": d.title, "by": d.by, "why": d.answer })) },
            Err(e) => {
                eprintln!("[word] take-back {id} by {}: {e}", caller.name());
                Response::err(e)
            }
        }
    }

    /// `tower ask` run by a session or a tower: its message, as `tower queue`
    /// sends it, and never something the user said. None: the user's own.
    pub(super) fn asked_by_another(&self, text: &str, space: Option<&str>, from: Option<&str>) -> Option<Response> {
        let space = space.map(str::trim).filter(|s| !s.is_empty()).map(|s| brains::space_named(&self.shared, s));
        let to = brains::target(space.as_deref());
        Some(match asker(&giver(from).0, from, &to.name)? {
            Asker::Another => {
                // Its space has no tower of its own: the main one gets it, with the space named.
                let text = space.as_deref().filter(|_| to.space.is_none()).map_or(text.to_string(), |s| brains::in_space(s, text));
                self.queue("add", &to.terminal, &text, None, &[], None, from)
            }
            Asker::Itself => Response::err("tower ask is for the user: you are the tower it would ask"),
            Asker::Unknown => Response::err("the tower can't tell whose terminal this comes from: tower queue <a session, or tower> \"<text>\" sends a message"),
        })
    }

    /// `req`, as it may be carried out: what only the user decides comes from
    /// them, or on their word (`as_theirs`). Err: why not, for who asked.
    pub(super) fn on_their_word(&self, req: Request) -> Result<Request, String> {
        // A plan's question that is on a card of theirs is answered as the card is.
        if let Some(card) = plan_answer(&req, &|plan, q| self.decisions.plan_card(plan, q)) {
            return self.on_their_word(card).map(|_| req);
        }
        let (Request::Answer { from, .. } | Request::Dismiss { from, .. } | Request::Hold { from, .. }) = &req else { return Ok(req) };
        let (caller, word) = giver(from.as_deref());
        let late = late(&self.decisions, &req);
        let of_pr = matches!(&req, Request::Hold { id, .. } if !crate::decisions::is_id(id));
        as_theirs(req, &caller, &word, &|target| {
            if crate::decisions::is_id(target) {
                return waits_at(&self.decisions, target, late);
            }
            // (A PR by its key: `Daemon::hold_prs`.)
            if of_pr {
                return self.prs.get(target).map_or_else(|| ahead_waits(self.decisions.ahead(target)), |p| pr_waits(&p));
            }
            match self.asks.asked_since(target) {
                Some((id, since)) => Waits::Set { id, since },
                None if super::asks::is_set_id(target) => Waits::Over,
                None => Waits::Nothing,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: u64 = 1_000;

    fn word(on_it: bool, heard: &[(u64, &str)]) -> Word {
        Word { who: "tower-shop".into(), on_it, heard: heard.iter().map(|(at, w)| (*at, w.to_string())).collect() }
    }

    fn tower(on_it: bool) -> Caller {
        if on_it { Caller::Brain("tower-shop".into()) } else { Caller::Note("tower-shop".into()) }
    }

    #[test]
    fn a_tower_on_a_note_never_decides_for_the_user() {
        for act in [Act::Answer, Act::Dismiss, Act::Unhold] {
            // They said nothing at all, or only before it came up, or something else since.
            for heard in [&[][..], &[(UP - 1, "yes, the second one")], &[(UP, "yes, the second one")], &[(UP + 5, "what is running?")]] {
                let e = may(act, &tower(false), &word(false, heard), UP, "").unwrap_err();
                assert!(e.starts_with(act.not_done()) && e.contains(act.else_().1), "{e}");
                // Nor with words they never said since.
                assert!(may(act, &tower(false), &word(false, heard), UP, "yes, the second one").is_err(), "{heard:?}");
            }
        }
    }

    #[test]
    fn the_users_words_to_a_tower_go_through() {
        let said = |w: &str| Ok(Some(w.to_string()));
        // The daily case: they say it, and the tower works on it.
        for words in ["yes, the second one", "Yes.", "drop it", "ja, mach das"] {
            for act in [Act::Answer, Act::Dismiss] {
                assert_eq!(may(act, &tower(true), &word(true, &[(UP + 5, words)]), UP, ""), said(words));
            }
        }
        // They said it, and a note came in before the tower was done: it gives their words.
        let later = word(false, &[(UP + 5, "Yes, the second one, once the build is green."), (UP + 9, "and what else?")]);
        assert_eq!(may(Act::Answer, &tower(false), &later, UP, "yes, the second one, once the build is green"), said("Yes, the second one, once the build is green."));
        // A piece of it leaves out what it hangs on.
        assert!(may(Act::Answer, &tower(false), &later, UP, "the second one").is_err());
        // One word is a quote only when it is all they said.
        assert!(may(Act::Answer, &tower(false), &later, UP, "yes").is_err());
        assert_eq!(may(Act::Answer, &tower(false), &word(false, &[(UP + 5, "Yes!")]), UP, "yes"), said("Yes!"));
        // Words given have to be theirs on their own turn too.
        assert!(may(Act::Answer, &tower(true), &word(true, &[(UP + 5, "not yet")]), UP, "yes, go ahead").is_err());
    }

    #[test]
    fn what_they_said_before_it_came_up_is_no_answer_to_it() {
        // The turn is the user's, and began before the card was there (the tower raised it itself, or it was asked again).
        let e = may(Act::Answer, &tower(true), &word(true, &[(UP - 1, "yes, do it")]), UP, "").unwrap_err();
        assert!(e.contains("said nothing to tower-shop since this came up"), "{e}");
    }

    #[test]
    fn a_session_needs_what_the_user_typed_there() {
        let s = Caller::Session("t5".into());
        let w = |on_it, heard: &[(u64, &str)]| Word { who: "t5".into(), ..word(on_it, heard) };
        assert!(may(Act::Answer, &s, &w(false, &[]), UP, "").is_err());
        assert!(may_unhold(&s, &w(false, &[]), UP, "the build is green").is_err(), "a tower's to say");
        assert!(may(Act::Answer, &s, &w(true, &[(UP + 5, "answer the tower's card: yes")]), UP, "").is_ok());
    }

    /// A merge card that went is back when it is put on hold, so that goes by the user's word as on an open one. Anything
    /// else on it changes nothing, and is told that it is over.
    #[test]
    fn a_hold_on_a_card_that_went_goes_by_their_word() {
        let d = super::super::decisions::Decisions::new(super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test")));
        d.sync_prs(&[crate::prs::Pr { repo: "o/app".into(), number: 7, base: "dev".into(), state: "open".into(), waiting: true, found_ms: UP, ..Default::default() }]);
        let id = d.merge_card();
        assert_eq!(waits_at(&d, &id, true), waits_at(&d, &id, false));
        d.sync_prs(&[]);
        assert_eq!((waits_at(&d, &id, true), waits_at(&d, &id, false), waits_at(&d, CARD, true)), (Waits::Decision { since: UP, held: UP }, Waits::Over, Waits::Over));
        let hold = |word: &Word| as_theirs(Request::Hold { id: id.clone(), reason: String::new(), unhold: false, by: String::new(), from: Some("t1".into()) }, &tower(true), word, &|t| waits_at(&d, t, true));
        assert!(hold(&word(true, &[(UP - 1, "merge what is ready")])).is_err() && hold(&word(true, &[(UP + 5, "not now")])).is_ok());
        // Dismissed late, it still says that its PR waits: so does that. (Another card that is over is only told so.)
        assert!(late(&d, &dismiss(&id, "")) && !late(&d, &dismiss(CARD, "")) && !late(&d, &answer(&id, Value::Null, "")));
        assert!(as_theirs(dismiss(&id, ""), &tower(false), &word(false, &[]), &|t| waits_at(&d, t, true)).is_err());
    }

    /// One the tower doesn't know yet goes by the same rule: whoever asks has it from the user. What they said before there
    /// was any such PR may be meant for it; to let it in again counts only what they said since it was held.
    #[test]
    fn a_pr_not_known_yet_is_held_and_let_in_by_their_word() {
        let ask = |caller: &Caller, word: &Word, unhold: bool, reason: &str, held: Option<u64>| {
            let req = Request::Hold { id: "o/app#8".into(), reason: reason.into(), unhold, by: String::new(), from: Some("t1".into()) };
            as_theirs(req, caller, word, &|_| ahead_waits(held.map(|since_ms| crate::decisions::Ahead { since_ms, ..Default::default() }))).map(drop)
        };
        let said = &[(UP, "open the PR, but don't merge it yet")][..];
        for caller in [tower(false), Caller::Session("t5".into())] {
            assert!(ask(&caller, &word(false, said), false, "don't merge it yet", None).is_ok());
            assert!(ask(&caller, &word(false, said), false, "wait for Jo", None).is_err() && ask(&caller, &word(false, &[]), false, "don't merge it yet", None).is_err());
        }
        assert!(ask(&tower(true), &word(true, said), false, "leave it", None).is_ok());
        assert!(ask(&Caller::Unknown, &word(false, said), false, "don't merge it yet", None).is_err());
        assert!(ask(&Caller::User, &Word::default(), false, "", None).is_ok());
        let go = "It can go in now.";
        for (at, may) in [(UP + 50, false), (UP + 150, true)] {
            let r = ask(&tower(false), &word(false, &[(at, go)]), true, go, Some(UP + 100));
            assert_eq!(r.is_ok(), may, "{r:?}");
        }
        assert!(ask(&tower(false), &word(false, &[(UP + 150, go)]), true, "the build is green", Some(UP + 100)).is_err());
    }

    /// A PR is put on hold by its name, and may go in again, on the user's word alone: a tower that sees for itself what it
    /// waited for done doesn't let it in, for then it is merged without them.
    #[test]
    fn a_pr_is_held_and_let_in_by_their_word() {
        let pr = |held_ms| crate::prs::Pr { repo: "o/app".into(), number: 7, state: "open".into(), found_ms: UP, held_ms, ..Default::default() };
        let ask = |caller: &Caller, word: &Word, unhold: bool, reason: &str, p: &crate::prs::Pr| {
            let req = Request::Hold { id: "o/app#7".into(), reason: reason.into(), unhold, by: String::new(), from: Some("t1".into()) };
            as_theirs(req, caller, word, &|_| pr_waits(p)).map(drop)
        };
        let (open, held) = (pr(None), pr(Some(UP + 100)));
        assert_eq!((pr_waits(&open), pr_waits(&held)), (Waits::Decision { since: UP, held: UP }, Waits::Decision { since: UP, held: UP + 100 }));
        assert_eq!(pr_waits(&crate::prs::Pr { state: "merged".into(), ..held.clone() }), Waits::Over, "whoever carries it out says how it ended");
        let session = Caller::Session("t5".into());
        // On hold: they say it now, or they said it, before the PR was there too, and it is quoted.
        let early = &[(UP - 1, "open the PR, but don't merge it yet")][..];
        for caller in [tower(false), session.clone()] {
            assert!(ask(&caller, &word(false, early), false, "don't merge it yet", &open).is_ok());
            assert!(ask(&caller, &word(false, early), false, "wait for Jo", &open).is_err());
            assert!(ask(&caller, &word(false, &[]), false, "don't merge it yet", &open).is_err());
        }
        assert!(ask(&tower(true), &word(true, &[(UP + 5, "leave #7 for now")]), false, "leave it", &open).is_ok());
        // To go in: only what they said since it was held, on their words now or as a whole sentence of theirs.
        let go = &[(UP + 105, "#7 can go in now. And what else is there?")][..];
        for caller in [tower(true), tower(false), session, Caller::Unknown] {
            let on_it = matches!(caller, Caller::Brain(_));
            for (heard, reason, may) in [(go, "", on_it), (go, "#7 can go in now.", true), (go, "the build is green", false), (&[(UP + 5, "#7 can go in now.")][..], "#7 can go in now.", false)] {
                let r = ask(&caller, &word(on_it, heard), true, reason, &held);
                assert_eq!(r.is_ok(), may && caller != Caller::Unknown, "{caller:?} {reason}: {r:?}");
                assert!(r.is_ok() || r.unwrap_err().starts_with("Not let go from hold: "));
            }
        }
        assert!(ask(&tower(false), &word(false, go), true, "", &held).unwrap_err().contains("--reason"));
        assert!(ask(&Caller::User, &Word::default(), true, "", &held).is_ok());
    }

    const CARD: &str = "d0123456789ab";
    const SET: &str = "q0123456789ab";

    /// An open card, an open question set of t5's, and what is over or unknown.
    fn waits(target: &str) -> Waits {
        match target {
            CARD => Waits::Decision { since: UP, held: UP + 100 },
            SET | "t5" => Waits::Set { id: SET.into(), since: UP },
            "t6" => Waits::Nothing,
            _ => Waits::Over,
        }
    }

    fn answer(target: &str, answers: Value, said: &str) -> Request {
        Request::Answer { target: target.into(), answers, submit: true, from: Some("t1".into()), said: said.into() }
    }

    fn dismiss(id: &str, said: &str) -> Request {
        Request::Dismiss { id: id.into(), from: Some("t1".into()), said: said.into(), shown: vec![] }
    }

    fn hold(id: &str, reason: &str, unhold: bool) -> Request {
        Request::Hold { id: id.into(), reason: reason.into(), unhold, by: String::new(), from: Some("t1".into()) }
    }

    /// Each way to do it, by a card's id, a question's and its session's.
    fn each_way(said: &str) -> Vec<Request> {
        use serde_json::json;
        let mut all = vec![hold(CARD, said, false), hold(CARD, "", true)];
        for target in [CARD, SET, "t5"] {
            for body in [json!({ "choice": 1 }), json!({ "other": "do it" }), json!([{ "tab": 0, "choice": 1 }]), json!([{ "tab": 0, "choice": { "other": "do it" } }])] {
                all.push(answer(target, body, said));
            }
            all.push(dismiss(target, said));
        }
        all
    }

    #[test]
    fn every_way_to_do_it_asks_for_the_users_word() {
        let session = (Caller::Session("t5".into()), Word { who: "t5".into(), ..Word::default() });
        let on_a_note = (tower(false), word(false, &[(UP + 200, "what is running?")]));
        let too_early = (tower(true), word(true, &[(UP - 1, "yes, the second one")]));
        for (caller, word) in [session, on_a_note, too_early, (Caller::Unknown, Word::default())] {
            for req in each_way("").into_iter().chain([answer(CARD, serde_json::json!({ "choice": 1 }), "yes, all of it"), dismiss(SET, "yes, all of it")]) {
                let asked = format!("{caller:?} {req:?}");
                assert!(as_theirs(req, &caller, &word, &waits).is_err_and(|e| e.starts_with("Not ")), "{asked}");
            }
        }
        // They said it: each goes through, on their turn, and on a later note with their words.
        let theirs = [(UP + 200, "yes, the second one")];
        for (caller, word, said) in [(tower(true), word(true, &theirs), ""), (tower(false), word(false, &theirs), "yes, the second one"), (Caller::User, Word::default(), "")] {
            for req in each_way(said) {
                let (asked, bare_unhold) = (format!("{caller:?} {req:?}"), matches!(&req, Request::Hold { unhold: true, .. }));
                let r = as_theirs(req, &caller, &word, &waits);
                assert_eq!(r.is_ok(), !(bare_unhold && matches!(caller, Caller::Note(_))), "{asked}: {r:?}");
            }
        }
        // They said to wait, and the same words don't let it go again.
        assert!(as_theirs(hold(CARD, "", true), &tower(true), &word(true, &[(UP + 50, "not now")]), &waits).is_err());
    }

    #[test]
    fn words_given_are_whole_sentences_of_theirs() {
        let heard = "No, not the second one. Take the first!\nAnd what is running on v1.2? Don’t deploy it (yet).";
        for given in ["no, not the second one", "Take the first", "No, not the second one. Take the first!", "and what is running on v1.2", "Don't deploy it yet.", "Take the first! And what is running on v1.2?"] {
            assert!(says(heard, given), "{given}");
        }
        for given in ["the second one", "deploy it", "deploy it yet", "what is running", "take", "2", "", "…"] {
            assert!(!says(heard, given), "{given}");
        }
        // Dictated, without a sign: all of it.
        assert!(says("yes the second one but not today", "Yes, the second one, but not today."));
        assert!(!says("yes the second one but not today", "yes the second one"));
        // On a note, a question of theirs about something else is no answer in pieces.
        assert!(may(Act::Answer, &tower(false), &word(false, &[(UP + 5, "what is running on the shop?")]), UP, "what is running").is_err());
    }

    /// What a session has `tower ask` say is its own message: the tower heard it as the user's, and dismissed a card on it.
    #[test]
    fn a_session_that_asks_the_tower_is_not_the_user() {
        let session = Caller::Session("t5".into());
        assert_eq!(asker(&session, Some("t5"), "tower"), Some(Asker::Another));
        assert_eq!(asker(&tower(false), Some("t2"), "tower"), Some(Asker::Another), "a space's to the main one");
        assert_eq!((asker(&tower(true), Some("t2"), "tower-shop"), asker(&tower(false), Some("t2"), "tower-shop")), (Some(Asker::Itself), Some(Asker::Itself)));
        assert_eq!(asker(&Caller::Unknown, Some("t98"), "tower"), Some(Asker::Unknown));
        // The user: in a shell of their own, in a window or a shell outside Herdr (no terminal).
        for (caller, from) in [(Caller::User, Some("t1")), (Caller::Unknown, None), (Caller::Unknown, Some(" "))] {
            assert_eq!(asker(&caller, from, "tower"), None, "{caller:?}");
        }
        let source = include_str!("mod.rs");
        let ask = &source[source.find("Request::Ask {").unwrap()..];
        assert!(ask.find("self.asked_by_another(").unwrap() < ask.find("stt::deliver_to(").unwrap(), "before it is heard as theirs");
        assert!(include_str!("../orb/panel/cli.rs").contains("env_remove(\"HC_TERMINAL_ID\")"), "a window's is the user's");
    }

    #[test]
    fn a_plans_question_on_their_card_is_answered_as_the_card() {
        use serde_json::json;
        let plan = |action: &str, body: Value| -> Request { serde_json::from_value(json!({ "cmd": "plan", "action": action, "id": "p9", "body": body })).unwrap() };
        let card = |plan: &str, q: &str| (plan == "p9" && q == "q6").then(|| CARD.to_string());
        let given = json!({ "question": "q6", "answer": "its own call", "by": "you", "from": "t1", "said": "yes, its own call" });
        let as_card = plan_answer(&plan("answer", given.clone()), &card).unwrap();
        assert!(matches!(&as_card, Request::Answer { target, from: Some(f), said, .. } if target == CARD && f == "t1" && said == "yes, its own call"), "{as_card:?}");
        // On a note it is refused; on their words it goes through.
        assert!(as_theirs(as_card.clone(), &tower(false), &word(false, &[]), &waits).is_err());
        assert!(as_theirs(as_card, &tower(false), &word(false, &[(UP + 5, "Yes, its own call.")]), &waits).is_ok());
        // One that isn't on a card is the tower's to answer (90/10), and nothing else of a plan's is asked.
        assert!(plan_answer(&plan("answer", json!({ "question": "q7", "answer": "yes", "by": "tower" })), &card).is_none());
        assert!(plan_answer(&plan("ask", given), &card).is_none());
        assert!(plan_answer(&plan("show", Value::Null), &card).is_none());
    }

    #[test]
    fn a_question_named_by_its_session_is_the_one_they_saw() {
        let w = word(true, &[(UP + 5, "tell it yes")]);
        let body = serde_json::json!([{ "tab": 0, "choice": 0 }]);
        let r = as_theirs(answer("t5", body.clone(), ""), &tower(true), &w, &waits).unwrap();
        assert!(matches!(r, Request::Answer { ref target, submit: true, .. } if target == SET), "{r:?}");
        // The user's own request stays as they gave it.
        let r = as_theirs(answer("t5", body.clone(), ""), &Caller::User, &Word::default(), &waits).unwrap();
        assert!(matches!(r, Request::Answer { ref target, .. } if target == "t5"), "{r:?}");
        assert!(as_theirs(answer("t6", body.clone(), ""), &tower(true), &w, &waits).unwrap_err().contains("no dialog open in t6"));
        // One that is over says so itself; everything else passes by.
        assert!(as_theirs(answer("qffffffffffff", body, ""), &tower(false), &word(false, &[]), &waits).is_ok());
        assert!(as_theirs(Request::Status, &Caller::Unknown, &Word::default(), &waits).is_ok());
        // A tower that answers a session's question itself is told its way.
        let e = as_theirs(answer(SET, serde_json::json!([]), ""), &tower(false), &word(false, &[]), &waits).unwrap_err();
        assert!(e.contains("tower recommend") && e.matches('.').count() == 1, "{e}");
    }

    /// The daemon asks before it does anything (no daemon runs in a test: its source is read).
    #[test]
    fn the_daemon_asks_whose_word_it_is_first() {
        let source = include_str!("mod.rs");
        let handle = &source[source.find("fn handle(&self, req: Request)").unwrap()..];
        let asked = handle.find("self.on_their_word(req)").unwrap();
        assert!(asked < handle.find("\n        match req {").unwrap());
        // Before that only a hold by a PR's name goes its own way, and it asks for each PR it means.
        assert_eq!(handle[..asked].matches("return ").count(), 1);
        assert!(handle[..asked].contains("return self.hold_prs("));
        let by_name = &source[source.find("fn hold_prs(").unwrap()..];
        assert!(by_name.find("self.on_their_word(one)").unwrap() < by_name.find("hold_named(").unwrap());
    }

    #[test]
    fn a_shell_with_an_agent_in_it_is_not_the_users_own() {
        use serde_json::json;
        let shell = |argv: Value, now: Value| json!({ "address": "t1", "argv": argv, "foreground": { "argv": now } });
        assert!(!runs_an_agent(&shell(json!(["/bin/zsh", "-l"]), json!(["/bin/zsh", "-l"]))));
        assert!(!runs_an_agent(&shell(json!(["/bin/zsh", "-l"]), json!(["tower", "answer", "d0123456789ab", "--other", "claude"]))), "their words name one");
        assert!(runs_an_agent(&shell(json!(["/bin/zsh", "-l"]), json!(["/opt/bin/claude", "--resume", "x"]))));
        assert!(runs_an_agent(&shell(json!(["/bin/zsh", "-l"]), json!(["node", "/opt/bin/codex"]))));
        assert!(runs_an_agent(&shell(json!(["/bin/zsh", "-lic", "exec \"$@\"", "/bin/zsh", "claude", "-n", "web"]), Value::Null)), "just started");
    }

    #[test]
    fn a_terminal_nobody_knows_is_nobodys_word() {
        let w = word(true, &[(UP + 5, "yes")]);
        assert!(may(Act::Answer, &Caller::Unknown, &w, UP, "yes").is_err());
        assert!(may_hold(&Caller::Unknown, &w, UP, "yes").is_err());
        assert!(may_unhold(&Caller::Unknown, &w, UP, "it is done").is_err());
        assert_eq!(may(Act::Answer, &Caller::User, &Word::default(), UP, ""), Ok(None));
    }

    #[test]
    fn a_hold_is_in_the_users_words_and_a_tower_lets_go_what_is_done() {
        let early = word(false, &[(UP - 500, "hold the release until the filters are in")]);
        assert!(may_hold(&tower(false), &early, UP, "until the filters are in").is_ok(), "said before its card was there");
        assert!(may_hold(&tower(false), &early, UP, "it looks risky to me").is_err());
        assert!(may_hold(&tower(false), &early, UP, "").is_err());
        assert!(may_hold(&tower(true), &word(true, &[(UP + 5, "not now")]), UP, "the user wants to wait").is_ok());
        assert!(may_unhold(&tower(false), &early, UP, "the filters are merged").is_ok());
        assert!(may_unhold(&tower(false), &early, UP, " ").is_err());
        assert!(may_unhold(&tower(true), &word(true, &[(UP + 5, "go ahead with it")]), UP, "").is_ok());
    }

    /// Taking back a raise is a tower's, on a note as well as on the user's words; nobody else's.
    #[test]
    fn only_a_tower_takes_back_a_raise() {
        for c in [Caller::Brain("tower-shop".into()), Caller::Note("tower-shop".into())] {
            assert_eq!(tower_of(&c), Ok("tower-shop"));
        }
        assert!(tower_of(&Caller::User).unwrap_err().contains("tower dismiss"));
        for c in [Caller::Session("t5".into()), Caller::Unknown] {
            assert!(tower_of(&c).unwrap_err().contains("only the tower that raised it"), "{c:?}");
        }
    }
}
