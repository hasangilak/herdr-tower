//! The question sets open now (see `questions`), one per session: a blocked
//! session's dialog (found when it blocks), or a question its last message
//! asks in plain text (found when it finishes a turn). Published in the
//! state (`questions`, each agent's `question`), pushed to the phones (a
//! `question` event), handed to the brain (`[question] …`,
//! `[question-text] …`), which recommends three answers per question and
//! decides: `auto` (the tower answers with recommendation 1, once, and logs
//! it) or `escalate` (the user is told what is asked and what the tower
//! would pick). The 90/10 rule (`questions::must_escalate`), the menu check
//! (`questions::safe_auto`: only a plain one-time yes) and the user's policy
//! override the brain; both are checked again on the screen right before an
//! answer is typed for the user.
//!
//! A set that is the user's is a decision (`decisions`): the same thing
//! asked by several sessions of a space is one, told once.

use std::collections::{HashMap, HashSet}; use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::arrived::NotStarted;
use crate::decisions::Reopened;
use super::card::{self, Answerer, CloseWhy, Decision, Ev, Phase, Refused};
use super::lan::hub::Hub;
use super::state::Shared;
use crate::hc::{self, SessionStatus};
use crate::questions::{self, Answer, QuestionSet};

mod landed;
#[cfg(test)]
mod stopped;
mod withdrawn;
#[cfg(test)]
mod question_tests;

use landed::Went;

type Notify = Box<dyn Fn(&str, &str) + Send + Sync>;
type Note = Arc<dyn Fn(&str) + Send + Sync>;
/// A session's screen as it is now (None: it couldn't be read).
type Screen = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// What Herdr says of a session now, what its terminal shows, and a reply typed into it.
type Finds = Arc<dyn Fn(&str) -> hc::Lookup + Send + Sync>;
type Looks = Arc<dyn Fn(&str) -> Shown + Send + Sync>;
type Types = Arc<dyn Fn(&str, &str) -> Result<()> + Send + Sync>;
/// A session's terminal, for the keys that answer its dialog.
type Keys = Arc<dyn Fn(&str) -> Box<dyn questions::Term> + Send + Sync>;
/// Writes a line in the history.
type Record = Arc<dyn Fn(crate::history::Entry) + Send + Sync>;
/// The user's own words in an answer became a request in a session (its
/// address, the words, when they went in): `agendas::answered_on_card`.
type Requested = Arc<dyn Fn(&str, &str, u64) + Send + Sync>;
/// Whether what the user typed in a session (its name, their words) answers
/// what the reply the tower holds for it answers (that reply): then the
/// reply is moot (`covered::answers_held`; tests give their own).
type Covers = Arc<dyn Fn(&str, &str, &str) -> Result<bool> + Send + Sync>;
/// A card's own buttons, read from what its session said (`crate::choices`):
/// (its name, its message, what it waits for).
type Choices = Arc<dyn Fn(&str, &str, &str) -> Result<Vec<questions::Rec>> + Send + Sync>;
/// Whether a message the tower passed on answers a question: (the session's
/// name, what it asked, the user's words to the tower, the message).
type Relays = Arc<dyn Fn(&str, &str, &str, &str) -> Result<bool> + Send + Sync>;

/// Reads a shell command a prompt asks to run (`crate::command::question`):
/// what the model answers. Tests give their own.
type Reader = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;

/// A queued reply drops this long after the turn it waited for ended (the
/// tower wasn't there to type it): its question is stale by then.
const REPLY_TTL_MS: u64 = 30 * 60 * 1000;

/// A reply to a text question, waiting for its session to stop working.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Reply {
    /// The question set it answers.
    set: String,
    text: String,
    at_ms: u64,
    /// The session's turn count then (herdr-core's `turn`; it goes up each
    /// time the session stops working, for a dialog too), when it says;
    /// raised by one for each dialog it shows meanwhile.
    turn: Option<u64>,
    /// The session's status when last seen.
    last: SessionStatus,
    /// When the session's terminal was made: the reply is for that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_ms: Option<u64>,
    /// The session's name, to tell the user if it doesn't go in.
    #[serde(default)]
    name: String,
    /// What it answers, as its card said it.
    #[serde(default)]
    asked: String,
    /// The tower's own answer, not the user's.
    #[serde(default)]
    own: bool,
    /// Its card, to put back when it is taken back (`Asks::take_back`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<Box<SavedSet>>,
    /// The user's own words in it: their request in that session once it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<String>,
}

/// An answer that was still on its way, taken back.
#[derive(Debug, Clone, PartialEq)]
pub struct Pulled {
    pub session: String,
    pub name: String,
    /// What it said.
    pub text: String,
    /// The tower's own, not the user's.
    pub own: bool,
}

/// On whose word an answer is taken back.
#[derive(Debug, Clone, PartialEq)]
pub enum Word {
    /// Nobody's of the user's: a session on its own, or a terminal (whoever
    /// types there). Only what is the tower's own.
    Tower,
    /// The user's own tap, on the Mac or the phone.
    Tap,
    /// A session (`who`) says the user told it so, in `words` (whole
    /// sentences of theirs: `in_full`); `heard`: what the user said to it
    /// lately, and when.
    Said { who: String, words: String, heard: Vec<(u64, String)> },
}

impl Word {
    /// Whether an answer given at `at_ms` may be taken back on it (`own`: the
    /// tower's). The user's words must be theirs, said since they answered.
    pub fn allows(&self, own: bool, at_ms: u64) -> Result<(), NotBack> {
        match self {
            _ if own => Ok(()),
            Word::Tap => Ok(()),
            Word::Tower => Err(NotBack::TheUsers),
            Word::Said { words, heard, .. } if since(heard, at_ms).any(|said| whole(said, words)) => Ok(()),
            Word::Said { .. } => Err(NotBack::NotTheirWords),
        }
    }

    /// Since when the card that is open again asks anew (`asked_since`): their
    /// earlier words were for the answer given at `at_ms`, which they took
    /// back. What they said as they did so counts. None: the tower's own doing.
    pub(super) fn anew(&self, at_ms: u64) -> Option<u64> {
        match self {
            Word::Tower => None,
            Word::Tap => Some(crate::history::now_ms()),
            Word::Said { words, heard, .. } => heard.iter().filter(|(at, said)| *at >= at_ms && whole(said, words)).map(|(at, _)| at.saturating_sub(1)).max(),
        }
    }

    /// The user's act or word, not the tower's own doing.
    fn theirs(&self) -> bool {
        *self != Word::Tower
    }

    /// What the card says of the user's answer `text`: that it was taken
    /// back, and by whom with which words, unless it was their own tap.
    pub fn why(&self, text: &str) -> String {
        let text = crate::gist::cut_at_word(text.trim(), 160);
        match self {
            Word::Said { who, words, .. } => format!("Your answer was taken back before it went in: \"{text}\". By {who}, as you told it: \"{}\"", crate::gist::cut_at_word(words.trim(), 300)),
            _ => format!("Your answer was taken back before it went in: \"{text}\""),
        }
    }
}

/// What they said since `at_ms`, the latest first.
fn since(heard: &[(u64, String)], at_ms: u64) -> impl Iterator<Item = &str> {
    let mut said: Vec<&(u64, String)> = heard.iter().filter(|(at, _)| *at >= at_ms).collect();
    said.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    said.into_iter().map(|(_, s)| s.as_str())
}

/// The words of `s`, case and signs aside.
fn plain(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// The sentences of what somebody said.
fn sentences(said: &str) -> Vec<&str> {
    let (mut all, mut from) = (vec![], 0);
    for (i, c) in said.char_indices() {
        let end = i + c.len_utf8();
        if c == '\n' || matches!(c, '.' | '!' | '?' | '…' | ';' | '؟') && said[end..].chars().next().is_none_or(char::is_whitespace) {
            all.push(&said[from..end]);
            from = end;
        }
    }
    all.push(&said[from..]);
    all.into_iter().map(str::trim).filter(|s| !plain(s).is_empty()).collect()
}

/// The sentences of `said` that `words` stand in, word for word and whole:
/// a piece of one may say the opposite ("don't take that answer back"). One
/// word alone has to be a sentence of its own.
fn in_full(said: &str, words: &str) -> Option<String> {
    let (words, all) = (plain(words), sentences(said));
    let each: Vec<(usize, String)> = all.iter().enumerate().flat_map(|(n, s)| plain(s).into_iter().map(move |w| (n, w))).collect();
    let at = |i: usize| each[i..i + words.len()].iter().map(|(_, w)| w).eq(words.iter());
    (0..=each.len().checked_sub(words.len())?).filter(|_| !words.is_empty()).filter(|i| at(*i)).find_map(|i| {
        let full = all[each[i].0..=each[i + words.len() - 1].0].join(" ");
        (words.len() > 1 || plain(&full) == words).then_some(full)
    })
}

/// Whether `words` are whole sentences of what the user `said`.
fn whole(said: &str, words: &str) -> bool {
    in_full(said, words).is_some_and(|full| plain(&full) == plain(words))
}

/// Whether `words` might not be the wish to have an answer back: all but a
/// few plain ways to say it. A model reads them then (`Asks::meant`).
fn doubtful(words: &str) -> bool {
    const ASIDE: [&str; 13] = ["please", "hm", "hmm", "wait", "ok", "okay", "oh", "sorry", "now", "bitte", "moment", "halt", "doch"];
    const WISH: [&str; 14] = [
        "take it back", "take that back", "take this back", "take that answer back", "take the answer back", "take my answer back", "take back that answer", "take back my answer", "undo that answer", "undo my answer", "nimm das zurück",
        "nimm die antwort zurück", "nimm diese antwort zurück", "nimm meine antwort zurück",
    ];
    let said: Vec<String> = plain(words).into_iter().filter(|w| !ASIDE.contains(&w.as_str())).collect();
    words.contains(['?', '؟']) || !WISH.contains(&said.join(" ").as_str())
}

/// Whether what the user said (whole) asks for their answer back: (the answer, what they said).
type WantsBack<'a> = &'a dyn Fn(&str, &str) -> Result<bool>;

/// Why an answer can't be taken back.
#[derive(Debug, Clone, PartialEq)]
pub enum NotBack {
    /// It went in already: when, where that is still known.
    WentIn(Option<u64>),
    /// It is the user's, and a session asked without their word.
    TheUsers,
    /// The words a session gave aren't the user's, or not since they answered.
    NotTheirWords,
    /// They are, and they don't ask for it (or nobody could say so).
    NotMeant(String),
}

impl NotBack {
    /// As a sentence about `id`.
    pub fn say(&self, id: &str) -> String {
        match self {
            NotBack::WentIn(Some(at)) => format!("Not taken back: the answer to {id} went in already, at {}", crate::spaces::chrono_hm(*at)),
            NotBack::WentIn(None) => format!("Not taken back: no answer to {id} waits to go in. If it was answered, the answer went in already"),
            NotBack::TheUsers => format!("Not taken back: the answer to {id} is the user's own. They have Undo on its card; a session takes it back only when they say so, with their words: --user-said \"…\""),
            NotBack::NotTheirWords => format!(
                "Not taken back: the answer to {id} is the user's own, and those words aren't in what they told you since they gave it. Quote them as they said it (--user-said \"…\"), or leave it: they have Undo on its card"
            ),
            NotBack::NotMeant(said) => format!("Not taken back: the answer to {id} is the user's own, and \"{}\" doesn't clearly ask for it back. Leave it: they have Undo on its card", crate::gist::cut_at_word(said.trim(), 200)),
        }
    }
}

/// What became of its session.
const ENDED: &str = "it has ended";
const REPLACED: &str = "it has ended, and another session is in its place";
const WENT_ON: &str = "it stopped and went on without your answer in the meantime";

impl Reply {
    /// An answer pressed before an update that still waits for its session: what
    /// goes in is what it sends on its card by now (`choices::labelled`), each
    /// question's own. What the user typed themselves, a tower's own answer, and
    /// one whose label was cut (its button has all of it now) go in as they are.
    fn labelled(&mut self) {
        let Some(card) = self.card.as_deref_mut() else { return };
        let answers = |c: &SavedSet, tab: usize| c.set.recommendations.iter().flatten().filter(|t| t.tab == tab).flat_map(|t| t.options.clone()).collect::<Vec<_>>();
        let tabs = card.set.tabs.len().max(1);
        let had: Vec<_> = (0..tabs).map(|t| answers(card, t)).collect();
        card.labelled();
        if self.own {
            return;
        }
        // As `questions::compose_reply` put it together: with several questions, each answer behind its number.
        let head = |t: usize| if tabs > 1 { format!("{}. ", t + 1) } else { String::new() };
        let (mut said, mut at) = (vec![], 0);
        for (t, had) in had.iter().enumerate() {
            let Some(rest) = self.text[at..].strip_prefix(&head(t)) else { continue };
            let next = |at: usize| rest[at..].is_empty() || (t + 1..tabs).any(|k| rest[at..].starts_with(&format!("\n{}", head(k))));
            let now = answers(card, t);
            let pressed = had.iter().zip(&now).find_map(|(was, now)| {
                let sent = was.choice["other"].as_str()?.trim();
                (rest.starts_with(sent) && next(sent.len())).then(|| (sent, if was.label == now.label { now.choice["other"].as_str().unwrap_or(sent) } else { sent }))
            });
            let (was, now) = pressed.unwrap_or_else(|| {
                let end = rest.char_indices().map(|(i, _)| i).find(|i| next(*i)).unwrap_or(rest.len());
                (&rest[..end], &rest[..end])
            });
            said.push((t, now.to_string()));
            at = (at + head(t).len() + was.len() + 1).min(self.text.len());
        }
        let text = said.iter().map(|(t, s)| head(*t) + s).collect::<Vec<_>>().join("\n");
        if at == self.text.len() && text != self.text {
            self.request = self.request.take().map(|_| said.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join("\n"));
            self.text = text;
        }
    }

    /// `text` in answer to `set`, for its session as it is now (`t`, `hc get`).
    fn to(set: &QuestionSet, text: &str, t: Option<&Value>, status: &SessionStatus, by_user: bool, now_ms: u64) -> Reply {
        Reply {
            set: set.id.clone(),
            text: text.into(),
            at_ms: now_ms,
            turn: t.and_then(turn_of),
            last: status.clone(),
            created_ms: t.and_then(hc::created_ms).or(set.created_ms),
            name: set.name.clone(),
            asked: set.title.clone(),
            own: !by_user,
            card: Some(Box::new(SavedSet::of(set))),
            request: None,
        }
    }

    /// What is typed. It waited through a turn of its own, which may have
    /// ended with another question, so it says what it answers, as an answer
    /// that goes through the queue does. (A command stays one.)
    fn words(&self) -> String {
        let asked = self.asked.split_whitespace().collect::<Vec<_>>().join(" ");
        // (`/compact`, `/plugin:do-it now`; not a path: `/var/data`.)
        // (It may start with the question already: `labelled`.)
        if asked.is_empty() || super::arrived::a_command(&self.text) || self.text.starts_with(&asked) {
            return self.text.clone();
        }
        format!("About \"{}\": {}", clip(&asked, 200), self.text)
    }

    /// Whether this look can't say if it is too old: it says nothing of
    /// since when the session is idle (`since`; a row of `hc ls` doesn't), and
    /// counted from the answer it would be. The next look says.
    fn unsure(&self, now_ms: u64, since: Option<u64>) -> bool {
        self.turn.is_some() && since.is_none() && now_ms.saturating_sub(self.at_ms) > REPLY_TTL_MS
    }

    /// What becomes of it now that its session is `status`.
    fn due(&self, status: &SessionStatus, turn: Option<u64>, created_ms: Option<u64>, since: Option<u64>, now_ms: u64) -> Due {
        let other = matches!((self.created_ms, created_ms), (Some(a), Some(b)) if a != b);
        let why = if other {
            Some(REPLACED)
        } else if status.ended() {
            Some(ENDED)
        } else {
            self.stale(now_ms, turn, status, since)
        };
        match why {
            Some(why) => Due::Over(why),
            None if status.ready() && !self.unsure(now_ms, since) => Due::Now,
            None => Due::Later,
        }
    }

    /// Why it no longer goes in: the session has stopped and started again on
    /// its own since it was queued (a new turn), or the turn it waited for
    /// ended long ago. `since`: when `status` began, as Herdr says. In that
    /// turn it never gets too old: one of an hour is nothing unusual.
    fn stale(&self, now_ms: u64, turn: Option<u64>, status: &SessionStatus, since: Option<u64>) -> Option<&'static str> {
        if let (Some(then), Some(now)) = (self.turn, turn) {
            // One stop is the one it waits for; working again after it, or a second stop, is a turn of its own.
            if now > then + 1 || (now > then && *status == SessionStatus::Working) {
                return Some(WENT_ON);
            }
            if !status.ready() {
                return None;
            }
        }
        if self.unsure(now_ms, since) {
            return None;
        }
        let from = since.filter(|t| status.ready() && *t <= now_ms).map_or(self.at_ms, |t| t.max(self.at_ms));
        (now_ms.saturating_sub(from) > REPLY_TTL_MS).then_some("the tower could only have typed it more than half an hour late")
    }
}

/// What becomes of a waiting reply (`Reply::due`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Due {
    Now,
    Later,
    /// It doesn't go in any more: why.
    Over(&'static str),
}

/// herdr-core's turn count for a terminal.
fn turn_of(t: &Value) -> Option<u64> {
    t["turn"].as_u64().or_else(|| t["status"]["turn"].as_u64())
}

/// How long a prompt that comes up is given to be drawn before it is read.
pub(super) const DRAWN: std::time::Duration = std::time::Duration::from_millis(400);

/// Why an answer the tower would give by itself goes to the user after all
/// (the screen, read again right before typing, fails the rule or the menu check).
#[derive(Debug)]
struct Held(String);

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Held {}

/// The user is answering the dialog in its terminal (a tab is answered
/// there, or it is on another tab than it opened on): the tower types
/// nothing of its own into it, and it is the user's card, quietly.
#[derive(Debug)]
struct Busy(String);

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Busy {}

/// An answer that comes too late: the question was answered (or closed, or
/// read again) meanwhile. Nothing was typed; the tower doesn't take it to
/// the user as a failure.
#[derive(Debug)]
struct Late(String);

impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Late {}

/// The first answer to a card is in its session after all, or on its way
/// there, and the user gave another one: nothing was typed, and the card is
/// open still (`landed`). What they read of it.
#[derive(Debug)]
pub struct FirstThere(pub String);

impl std::fmt::Display for FirstThere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FirstThere {}

/// How what they read of it begins.
const FIRST: &str = "Not sent: your first answer";

/// The same when a tower's own answer is there first (one that a stop cut off, its card the user's since).
const OWN_FIRST: &str = "Not sent: the tower's own answer";

/// How the refusal of an answer ends when the user hears of it anyway.
const TOLD: &str = "(its card or a note says so)";

/// Whether the user hears of an answer that was refused with `why` anyway, on
/// its card or in a note (`landed`): it was typed and not taken, or another
/// one, of theirs or a tower's own, is there first.
pub(super) fn heard(why: &str) -> bool {
    why.starts_with(FIRST) || why.starts_with(OWN_FIRST) || why.contains(&NotStarted.to_string()) || why.ends_with(TOLD)
}

/// Whether `why` refuses an answer because an earlier one of the user's has the question.
/// (A tower's own never has the place of what they typed before.)
pub(super) fn first_has_it(why: &str) -> bool {
    why.starts_with(FIRST)
}

/// Closed sets remembered, so a late action on one hears how it ended.
const KEEP_PAST: usize = 100;
/// A prompt that was looked at longer ago than this is looked at again before a key goes in (`Asks::stands_still`).
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(500);

/// So often a prompt is read again whose command was known and isn't found, half of `LOOK_AGAIN` apart.
const FIND_AGAIN: usize = 4;

/// Sets answered in their session's own terminal are remembered this long:
/// a prompt hook that comes after the radar finds its set, and a screen read
/// before the answer can't bring the card back.
const THERE_KEEP_MS: u64 = 60_000;

/// A set its session stopped showing without the tower answering it: the
/// user answered it in the session's own terminal (for a text question, the
/// prompt hook says whether it was the user who went on, and with what
/// words). Its card and its decision went at once; its line in the record
/// waits a moment for what was chosen.
#[derive(Debug, Clone)]
struct There {
    set: QuestionSet,
    /// The decision it stood in, when it was the user's.
    decision: Option<String>,
    /// That decision closed with it (nobody else asks the same).
    over: bool,
    closed_ms: u64,
    /// What the user typed there: a text question's answer.
    words: Option<String>,
    /// The next prompt was the tower's (or another terminal's), not the user's.
    not_users: bool,
    /// Its line is in the record.
    recorded: bool,
}

/// How long the record line of a set answered in its terminal waits: for
/// its screen to show what was chosen, and for a text question's words to
/// come with the prompt hook.
#[derive(Debug, Clone, Copy)]
struct Waits {
    screen_ms: u64,
    words_ms: u64,
    /// A question at the end of a turn that the brain didn't decide on in
    /// this long goes to the user as it is (a dialog waits `DIALOG_MS`).
    brain_ms: u64,
    /// How long the brain has to put a card's words another way.
    reword_ms: u64,
    /// One put to the tower whose instruction its turn was on, that this
    /// tower didn't answer in this long, goes to the user as well.
    tower_ms: u64,
    /// An answered card is there this long, then it goes.
    card_ms: u64,
    /// A card whose answers are still being read comes after this long as it is.
    own_ms: u64,
}

impl Default for Waits {
    fn default() -> Waits {
        Waits { screen_ms: 700, words_ms: 6_000, brain_ms: TEXT_BRAIN_MS, reword_ms: REWORD_MS, tower_ms: TOWER_MS, card_ms: 3_000, own_ms: OWN_MS }
    }
}

/// How long the tower whose instruction started a turn has to answer what
/// the session asks at its end, before the user is asked.
const TOWER_MS: u64 = 10 * 60_000;

/// How long a card waits for answers of its own before it comes with the
/// generic ones. (Its reader takes seconds; it may take a minute.)
const OWN_MS: u64 = 15_000;

/// The time the waits here go by: the Mac's, or one that a test sets forward
/// itself, so that nothing in it depends on how busy the Mac is.
#[derive(Debug, Clone, Default)]
struct Clock(Option<Arc<AtomicU64>>);

impl Clock {
    fn now(&self) -> u64 {
        self.0.as_ref().map_or_else(crate::history::now_ms, |t| t.load(Ordering::SeqCst))
    }

    /// Until `until` (a time of its own `now`).
    fn wait(&self, until: u64) {
        let nap = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        let Some(t) = &self.0 else { return nap(until.saturating_sub(self.now())) };
        let began = std::time::Instant::now();
        // (Its test is over long since: nobody sets it forward any more.)
        while t.load(Ordering::SeqCst) < until && began.elapsed().as_secs() < 120 {
            nap(2);
        }
    }

    /// One that stands still until it is set `forward`.
    #[cfg(test)]
    fn still() -> Clock {
        Clock(Some(Arc::new(AtomicU64::new(crate::history::now_ms()))))
    }

    #[cfg(test)]
    fn forward(&self, ms: u64) {
        self.0.as_ref().expect("a clock that stands still").fetch_add(ms, Ordering::SeqCst);
    }
}

/// How long a dialog waits for the brain's recommendation before it goes to the user.
const DIALOG_MS: u64 = 40_000;
/// How long a command's reader has before the brain is asked as for any
/// other prompt (Claude Code blocks a prompt nobody answers after two minutes).
const READER_MS: u64 = 20_000;
/// So many commands' readings are kept: the same one asked again (its
/// session started anew, its prompt drawn again) costs no second call.
const READINGS: usize = 60;
/// The same for a question at the end of a turn: the brain reads a whole
/// message, and may be busy with the user. Never longer: a question nobody
/// decides on is the user's, never nothing (14 Nov: some waited for hours).
const TEXT_BRAIN_MS: u64 = 120_000;
/// How long the brain has to put a card's words another way
/// (`crate::codes`) before its first ones stand: with the waits before it
/// still less than the two minutes Claude Code gives a prompt.
const REWORD_MS: u64 = 30_000;
/// A turn that ended while the tower was down is looked at when it starts,
/// if the tower last looked at that session no longer ago than this.
const MISSED_TURN_MS: u64 = 2 * 60 * 60_000;

/// A prompt this soon after the tower typed into a session is taken to be
/// the tower's, for a question it asked at the end of its turn.
const TYPED_MS: u64 = 20_000;

/// A session working again while its question at the end of a turn is open.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WentOn {
    /// On a prompt that isn't the user's: the question stays open.
    Kept,
    /// Whose prompt it is, its hook is still to say (since when it was seen working).
    Waiting(u64),
}

/// The session is in a turn.
fn at_work(s: &SessionStatus) -> bool {
    matches!(s, SessionStatus::Working | SessionStatus::Starting)
}

/// Why a session's set is over when the session stops showing it.
fn over_why(s: &QuestionSet, gone: bool) -> CloseWhy {
    if gone {
        CloseWhy::SessionGone
    } else if s.state.answered_here() {
        CloseWhy::AnsweredHere
    } else {
        CloseWhy::Unblocked
    }
}

/// What the brain's words for a card are: its first, or its second after they
/// went back to it, joined with the first (`codes::reword`; None: no others
/// came, or not for the same card, and the first ones stand).
enum Words {
    First,
    Second(Option<(Vec<questions::Tab>, Vec<questions::TabRecs>)>),
}

/// What the brain's answers `v` for `set` ask (None: a dialog asks in its own
/// words) and recommend.
fn given_words(set: &QuestionSet, v: &Value) -> Result<(Option<Vec<questions::Tab>>, Vec<questions::TabRecs>)> {
    if set.kind == "text" {
        let (tabs, recs) = questions::text_recs(v)?;
        return Ok((Some(tabs), recs));
    }
    Ok((None, questions::parse_recs(v, set)?))
}

/// A question as it is said, whole (`codes::aloud`).
fn asked_aloud(t: &questions::Tab) -> String {
    crate::codes::aloud(&t.question, &t.was, &t.also)
}

#[derive(Default)]
struct Inner {
    sets: Vec<QuestionSet>,
    /// How many questions were asked since the start (`QuestionSet::asking`).
    asked: u64,
    /// Replies to text questions waiting for their session to stop working, by session.
    replies: HashMap<String, Reply>,
    /// Those of them that are taken out, by session, until each is noted as
    /// going in (`going`), or whoever gave it heard that it can't.
    taken: HashMap<String, Reply>,
    /// The questions whose replies went in lately, and when.
    went_in: Vec<(String, u64)>,
    /// `normal`, `keep-moving` or `ask-everything`.
    policy: String,
    /// The status line herdr-core last gave per session: a new one means a new screen to read.
    msgs: HashMap<String, String>,
    /// Sessions whose dialog couldn't be looked at: the radar's next round does (`Asks::look_due`).
    look_again: HashSet<String>,
    /// Sessions whose card is about a prompt that a side chat hides: read as soon as it shows (`Asks::look_again`).
    hidden: HashSet<String>,
    /// Sets the brain was told about. A set's id leaves when the session
    /// stops showing it (answered, gone), so the same dialog asked again is
    /// told again.
    noted: Vec<String>,
    /// When each set first showed what it asks now, by its id (`at_ms` is when
    /// it was last read); none: before this run.
    came: HashMap<String, u64>,
    /// Dialogs the user dismissed (session, id): not shown again while the
    /// session still shows them.
    dismissed: Vec<(String, String)>,
    /// Sets that are over (closed, or dismissed while still up), newest
    /// last, in their last state: what a late answer to one is told.
    past: Vec<QuestionSet>,
    /// Those of the last run that showed only their end, with their command known: the id of their lines, and the one
    /// by that command (`own_id_of`). The next prompt can show the same lines, and is none of them.
    past_ends: Vec<(String, String)>,
    /// Sessions whose dialog is being read (the status line it was read
    /// for): one reader per screen.
    reading: HashMap<String, String>,
    /// Sets answered in their terminal lately (`There`).
    there: Vec<There>,
    /// What the user typed in a session's terminal while its text question
    /// was open, by session (and when): that question's answer.
    typed_words: HashMap<String, (String, u64)>,
    /// Sessions working again with a question at the end of a turn open, by
    /// session, until they stop: on a prompt that isn't the user's, or one
    /// whose hook is still to say whose it is (`Asks::went_on`).
    went_on: HashMap<String, WentOn>,
    /// The latest prompt each session's hook said was not the user's: when,
    /// and at which turn count.
    not_users: HashMap<String, (u64, Option<u64>)>,
    /// The last turn the tower looked at, per session (kept: `Saved::turns`).
    turns: HashMap<String, Looked>,
    /// The same as the last run left it: what `missed_turn` compares with.
    turns_at_start: HashMap<String, Looked>,
    /// What Claude Code refused by itself (kept: `Saved::withdrawn`).
    withdrawn: Vec<withdrawn::Withdrawn>,
    /// The answers that were typed, until each is known to be in its session (kept: `Saved::going`).
    going: Vec<landed::Going>,
}

impl Inner {
    /// The replies that wait, as the file has them: one that is taken out
    /// waits there until it is noted as going in, however often the file is
    /// written in between. A tower that stops then has it still.
    fn waiting(&self) -> HashMap<String, Reply> {
        let mut all = self.taken.clone();
        all.extend(self.replies.clone());
        all
    }

    /// The reply to the question `set` is in its session.
    fn replied(&mut self, set: &str) {
        self.went_in.push((set.to_string(), crate::history::now_ms()));
        let over = self.went_in.len().saturating_sub(KEEP_PAST);
        self.went_in.drain(..over);
    }

    /// The tower's own answer to `set` was typed: nothing is looked for (`landed`).
    fn own_is_in(&mut self, set: &str) {
        self.going.retain(|g| !g.is_own_to(set));
        self.replied(set);
    }

    /// `set` leaves the list, answered in its session's own terminal: kept
    /// with the words the user typed there, if they came already. A word that
    /// the prompt wasn't the user's counts from the last look (`since`) on.
    fn went_there(&mut self, set: &QuestionSet, now: u64, since: u64) {
        self.there.retain(|x| now.saturating_sub(x.closed_ms) < THERE_KEEP_MS && x.set.id != set.id);
        self.typed_words.retain(|_, (_, at)| now.saturating_sub(*at) < THERE_KEEP_MS);
        let words = if set.kind == "text" { self.typed_words.remove(&set.session).map(|(w, _)| w) } else { None };
        let not_users = set.kind == "text" && words.is_none() && self.not_users.get(&set.session).is_some_and(|(at, _)| *at >= since);
        self.there.push(There { set: set.clone(), decision: None, over: false, closed_ms: now, words, not_users, recorded: false });
    }

    /// The question `id` waits for its answer again: as it is there still,
    /// over since its session was seen at work, or (after a restart) as its
    /// answer kept it (`card`). The user's (`theirs`), as they saw it if they
    /// had it; else undecided, as when it came. `more`: what else changes on it.
    fn opened_again(&mut self, id: &str, card: Option<Box<SavedSet>>, theirs: bool, more: &dyn Fn(&mut QuestionSet)) -> Option<QuestionSet> {
        let at = self.sets.iter().position(|s| s.id == id);
        let old = self.past.iter().position(|s| s.id == id);
        let mut s = match (at, old) {
            (Some(n), _) => self.sets.remove(n),
            (None, Some(n)) => self.past.remove(n),
            (None, None) => card?.into_set(),
        };
        if card::apply(&mut s, &Ev::TakenBack { theirs }).is_err() {
            s.state = card::SetState { phase: Phase::Open, decision: if theirs { Decision::Escalated } else { Decision::Deciding } };
            card::sync(&mut s);
        }
        // (Answered before its card had come: it is there from now on.)
        if s.coming.take().is_some() {
            with_answers(&mut s, None);
        }
        // (A tower's late answer: the card is the one they saw.)
        if theirs {
            as_seen_before(&mut s);
        }
        s.answered_with.clear();
        more(&mut s);
        self.sets.push(s.clone());
        Some(s)
    }

    /// `opened_again`, asked anew since `anew`, whatever its session does now.
    fn open_again(&mut self, id: &str, card: Option<Box<SavedSet>>, theirs: bool, anew: Option<u64>, more: &dyn Fn(&mut QuestionSet)) -> Option<QuestionSet> {
        let s = self.opened_again(id, card, theirs, more)?;
        if let Some(since) = anew {
            self.came.insert(s.id.clone(), since);
        }
        // Its session is still at work, on what it was: the question stays open.
        if s.kind == "text" {
            self.went_on.insert(s.session.clone(), WentOn::Kept);
        }
        Some(s)
    }

    /// The id `set` goes by, when it isn't the one its lines gave it
    /// (`questions::id_of`). A prompt too tall for its terminal shows only its
    /// end, and the next one can end the same: with another command it has an
    /// id of its own, so nothing said about the first counts for it. It keeps
    /// that when it is read again, also when its command isn't found then. (So
    /// does one that nobody could tell from the first: `own_id_of` no command.)
    fn own_id(&self, set: &QuestionSet) -> Option<String> {
        let own = |command: &str| own_id_of(&set.id, command);
        let again = self.sets.iter().find(|s| !questions::another_command(s, set) && (s.id == own(&s.command) || s.id == own("")));
        let open_here = || self.sets.iter().any(|s| s.id == set.id);
        let taken = || {
            self.sets.iter().chain(&self.past).any(|s| s.id == set.id && questions::another_command(s, set))
                || !set.command.is_empty() && !open_here() && self.past_ends.iter().any(|(lines, its)| *lines == set.id && *its != own(&set.command))
        };
        again.map(|s| s.id.clone()).or_else(|| taken().then(|| own(&set.command)))
    }

    /// `past_ends`, and those that are over since.
    fn ends_so_far(&self) -> Vec<(String, String)> {
        // (One with an id of its own is told from the next by the one that had that of the lines.)
        let now = self.past.iter().filter(|s| s.cut && !s.command.is_empty()).map(|s| (s.id.clone(), own_id_of(&s.id, &s.command)));
        let mut all: Vec<(String, String)> = self.past_ends.iter().cloned().chain(now).collect();
        let over = all.len().saturating_sub(KEEP_PAST);
        all.drain(..over);
        all
    }

    fn remember(&mut self, set: QuestionSet) {
        self.past.retain(|p| p.id != set.id);
        self.past.push(set);
        if self.past.len() > KEEP_PAST {
            self.past.remove(0);
        }
    }
}

/// What `questions.json` keeps (in the state folder), so a restart picks
/// the cards up where they were: the open sets in their state (as their
/// wire words), the dialogs dismissed, the replies waiting, and which sets
/// the brain was told about.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    sets: Vec<SavedSet>,
    dismissed: Vec<(String, String)>,
    replies: HashMap<String, Reply>,
    noted: Vec<String>,
    /// Kept by a tower that makes no card of a turn that only says its
    /// session is ready (false: an older one's file, looked through once).
    ready_checked: bool,
    /// Kept by a tower whose buttons send no more than their card shows
    /// (false: an older one's file, whose answers send their labels from now on).
    labels: bool,
    /// The last turn the tower looked at, per session (`Asks::turn_looked`).
    turns: HashMap<String, Looked>,
    /// What Claude Code refused by itself, the latest last (`withdrawn`).
    withdrawn: Vec<withdrawn::Withdrawn>,
    /// The answers that were typed and not seen in their session yet (`landed`).
    #[serde(deserialize_with = "landed::readable")]
    going: Vec<landed::Going>,
    /// Kept by a tower that has its own answers there too (false: an older one's file, which says nothing of those).
    own_going: bool,
    /// The prompts that are over and showed only their end (`Inner::past_ends`), the latest last.
    past_ends: Vec<(String, String)>,
}

/// A session's last turn looked at: its terminal (created), its turn count, when.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    pub created_ms: Option<u64>,
    pub turn: u64,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedSet {
    #[serde(flatten)]
    set: QuestionSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    space: Option<String>,
    /// Its card hadn't come yet (`QuestionSet::coming`): at the next start it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coming: Option<questions::Coming>,
    /// `QuestionSet::seen`: a late answer may wait for its session's turn to end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<Box<questions::Seen>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    answered_once: bool,
}

impl SavedSet {
    fn of(s: &QuestionSet) -> SavedSet {
        SavedSet { set: s.clone(), created_ms: s.created_ms, space: s.space.clone(), coming: s.coming.clone(), seen: s.seen.clone(), answered_once: s.answered_once }
    }

    /// Its answers send what the card says (`choices::labelled`).
    fn labelled(&mut self) {
        if self.set.kind == "text" {
            let message = questions::message_of(&self.set).to_string();
            for t in self.set.recommendations.iter_mut().flatten() {
                let question = self.set.tabs.get(t.tab).map(|q| q.question.as_str()).filter(|q| !questions::in_its_own_words(&message, q));
                t.options = crate::choices::labelled(std::mem::take(&mut t.options), question);
            }
        }
    }

    /// The card again, open and undecided.
    fn into_set(self) -> QuestionSet {
        let mut set = self.set;
        (set.created_ms, set.space, set.coming, set.seen, set.answered_once) = (self.created_ms, self.space, self.coming, self.seen, self.answered_once);
        set.state = card::SetState::default();
        card::sync(&mut set);
        set
    }
}

impl Saved {
    fn load(path: &std::path::Path) -> Saved {
        let Ok(text) = std::fs::read_to_string(path) else { return Saved::default() };
        let mut saved: Saved = serde_json::from_str(&text).unwrap_or_else(|e| {
            let aside = path.with_extension(format!("bad-{}.json", crate::history::now_ms()));
            let _ = std::fs::copy(path, &aside);
            eprintln!("[questions] {} unreadable ({e}); kept as {}", path.display(), aside.display());
            Saved::default()
        });
        if !saved.labels {
            saved.sets.iter_mut().for_each(SavedSet::labelled);
            saved.replies.values_mut().for_each(Reply::labelled);
        }
        saved
    }

    fn write(&self, path: &std::path::Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        crate::kept::make_way(path)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// A session's terminal as Herdr has it, for settling what a restart left.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminal {
    /// `turn`: how many turns the agent in it has taken.
    Live { created_ms: Option<u64>, status: SessionStatus, turn: Option<u64> },
    /// The terminal is there; its program ended.
    Ended,
    Gone,
    /// hc couldn't say.
    Unknown,
}

impl Terminal {
    fn of(address: &str) -> Terminal {
        match hc::lookup(address) {
            hc::Lookup::Found(t) if t["state"] == "live" => Terminal::Live { created_ms: hc::created_ms(&t), status: hc::status(&t), turn: hc::turn(&t) },
            hc::Lookup::Found(_) => Terminal::Ended,
            hc::Lookup::Gone => Terminal::Gone,
            hc::Lookup::Unreachable(_) => Terminal::Unknown,
        }
    }

    /// Still the terminal `created_ms` says (when both say).
    fn same(&self, created_ms: Option<u64>) -> bool {
        match self {
            Terminal::Live { created_ms: now, .. } => !matches!((created_ms, *now), (Some(a), Some(b)) if a != b),
            Terminal::Unknown => true,
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Asks {
    inner: Arc<Mutex<Inner>>,
    /// The user's answers by kind of question, and where they are kept
    /// (`learning.json` beside `questions.json`): what moves the confidence.
    learning: Arc<Mutex<(crate::scoring::Learned, Option<std::path::PathBuf>)>>,
    /// `questions.json`, when the cards are kept (the daemon's; tests keep none).
    store: Option<Arc<(std::path::PathBuf, Mutex<()>)>>,
    shared: Shared,
    hub: Arc<Hub>,
    /// Tells the user (address, one sentence): the radar's alert, held for other spaces as usual.
    notify: Arc<std::sync::OnceLock<Notify>>,
    /// Tells the brain (`[question] …`); tests keep what it would have been told.
    brain: Note,
    /// Hands a note to one tower, by its name (an error: it isn't there, or can't take one).
    towers: Arc<dyn Fn(&str, &str) -> Result<()> + Send + Sync>,
    /// What needs the user, one decision per key: the sets that are theirs
    /// go there (none: tests that keep no decisions).
    decisions: Arc<std::sync::OnceLock<super::decisions::Decisions>>,
    /// A session's screen as it is now (`hc read`); tests give their own.
    screen: Screen,
    /// A session's dialog, looked at once; tests give their own.
    looks: Looks,
    /// A reply's way into its session; tests give their own.
    finds: Finds,
    types: Types,
    keys: Keys,
    /// Writes a line in the history (tests keep what it would have been).
    record: Record,
    /// What of an answer is a request there; tests keep it.
    requested: Requested,
    waits: Waits,
    clock: Clock,
    covers: Covers,
    /// The buttons of a card that is the user's with nothing to tap (`give_buttons`).
    /// None: nobody reads any, and the card comes at once.
    choices: Option<Choices>,
    /// Whether a message a brain passed on answers a session's question (`relayed`).
    relays: Relays,
    /// Where a session's PR would go (`questions::open_pr_yes`): its
    /// branch, its plan's base or dev, its default branch (tests give their own).
    pr_place: PrPlaceOf,
    /// What the tower's records say of a dev deploy a session asks for
    /// (`deploys::read`): its PRs, the migrations waiting, the repos (tests
    /// give their own).
    deploy_place: DeployPlaceOf,
    /// The user's answers by what is asked, and what they said to always do
    /// (`crate::standing`), with its file (none: tests).
    standing: Arc<Mutex<(crate::standing::Standing, Option<std::path::PathBuf>)>>,
    /// Writes a standing rule as a behavior, and says whether one still stands (tests give their own).
    rules: Rules,
    /// Where the user's "wait" with dev deploys is kept (`deploys::Holds`; none: tests).
    holds: Option<std::path::PathBuf>,
    /// Sessions the tower told to deploy dev (or add the label) lately, and when:
    /// a brain that raises the same thing meanwhile gets it told once.
    deploys_told: Arc<Mutex<HashMap<String, DeployTold>>>,
    /// Answers a set the tower decided to answer itself (`auto_answer`,
    /// in a thread of its own); tests keep which ones it would have.
    answers: Auto,
    /// What a command does (`read_command`), and what was read so far: by
    /// the whole question (its command, its scripts, its folder), so that
    /// another text of any of them is another reading.
    reader: Reader,
    readings: Arc<Mutex<Vec<(String, crate::command::Says)>>>,
    /// What a session's transcript says of a command Claude Code refused by itself.
    transcripts: withdrawn::Transcripts,
    /// Whether an answer of the user's is in its session (`landed`).
    arrivals: landed::Arrivals,
    /// What a tower wrote to a session since then (`sendq::wrote`): tests give their own.
    wrote: Wrote,
    /// Two threads can publish at once, and the one with the older sets be
    /// the last to write them: the turns taken, the latest one in the
    /// state, the latest one in the decisions.
    turns: Arc<[AtomicU64; 3]>,
}

/// Which tower, to which session, since when.
type Wrote = Arc<dyn Fn(&str, &str, u64) -> Vec<String> + Send + Sync>;

/// How the tower goes on to answer a set it decided to answer itself.
type Auto = Arc<dyn Fn(&Asks, &str) + Send + Sync>;

/// Where a session's PR would go, read from its folder and its plan.
type PrPlaceOf = Arc<dyn Fn(&QuestionSet) -> Option<questions::PrPlace> + Send + Sync>;

/// What the tower's records say of a dev deploy a set asks for.
type DeployPlaceOf = Arc<dyn Fn(&QuestionSet) -> crate::deploys::Place + Send + Sync>;

/// The behaviors a standing rule is kept as.
#[derive(Clone)]
struct Rules {
    /// Adds one (title, summary, text): its id.
    #[allow(clippy::type_complexity)]
    add: Arc<dyn Fn(&str, &str, &str) -> Result<String> + Send + Sync>,
    /// It is there and on.
    live: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules {
            add: Arc::new(|title: &str, summary: &str, text: &str| {
                if cfg!(test) {
                    bail!("tests write no behavior");
                }
                let op = crate::behaviors::Op::Add { title: title.into(), category: "Questions 90/10".into(), summary: summary.into(), text: text.into() };
                let (b, c) = crate::behaviors::apply(op, "user")?;
                // (From a thread of its own: this one may be answering for the daemon.)
                let change = c.view();
                std::thread::spawn(move || crate::protocol::send(&crate::protocol::Request::BehaviorsChanged { by: "user".into(), change, from: None }));
                b.map(|b| b.id).ok_or_else(|| anyhow::anyhow!("the behavior wasn't kept"))
            }),
            live: Arc::new(|id: &str| crate::standing::live(id)),
        }
    }
}

/// How long a dev deploy the tower said yes to counts as told: a brain's
/// raise about it in that time sends nothing again.
const DEPLOY_TOLD_MS: u64 = 15 * 60_000;

/// A dev deploy the tower said yes to: when, at which turn of the session's, and what asked for it.
#[derive(Debug, Clone, Default)]
struct DeployTold {
    at_ms: u64,
    turn: Option<u64>,
    text: String,
}

/// Why the tower said yes itself to a prompt that only writes Claude's memory.
pub const MEMORY_YES: &str = "it only writes Claude's own memory, notes or files in its own folder (a plain yes, this once)";

/// Why the tower said yes itself to a shell command (what it does follows).
pub const COMMAND_YES: &str = "a harmless command (a plain yes, this once)";

impl Asks {
    pub fn new(shared: Shared, hub: Arc<Hub>, policy: &str) -> Asks {
        // To the brain of the asking session's space, when it has one (the note names the session).
        let brain: Note = Arc::new(|text: &str| {
            // (News of a session, unlike a question, is told as the user chose to hear of them.)
            let level = crate::tell::level();
            let news = text.starts_with("[watch] ");
            super::brains::note_about_or_later(&if news { crate::tell::note_at(level, text) } else { text.to_string() }, news && level.quiet());
        });
        let plans = shared.clone();
        let tracks = shared.clone();
        let me = Asks {
            deploy_place: Arc::new(move |set: &QuestionSet| deploy_place_of(set, &tracks.with(|s| s.releases.clone()))),
            standing: Arc::default(),
            rules: Rules::default(),
            holds: None,
            transcripts: withdrawn::Transcripts::default(),
            arrivals: landed::Arrivals::default(),
            wrote: Arc::new(|tower: &str, session: &str, since: u64| if cfg!(test) { vec![] } else { super::sendq::wrote(tower, session, since) }),
            deploys_told: Arc::default(),
            pr_place: Arc::new(move |set: &QuestionSet| pr_place_of(set, &plans.with(|s| s.plans_live.clone()))),
            inner: Arc::new(Mutex::new(Inner::default())),
            learning: Arc::new(Mutex::new((crate::scoring::Learned::default(), None))),
            store: None,
            shared,
            hub,
            notify: Arc::new(std::sync::OnceLock::new()),
            brain,
            towers: Arc::new(|tower: &str, text: &str| super::brains::note_named(tower, text)),
            decisions: Arc::default(),
            screen: Arc::new(|address: &str| hc::screen(address).ok().filter(|o| o.code == 0).map(|o| o.stdout)),
            looks: Arc::new(look),
            finds: Arc::new(hc::lookup),
            types: Arc::new(type_into),
            keys: Arc::new(|address: &str| Box::new(questions::Hc { address: address.into() })),
            record: Arc::new(|e: crate::history::Entry| {
                // Tests never write the history.
                if !cfg!(test) {
                    crate::history::later(move || crate::history::append(e));
                }
            }),
            requested: Arc::new(super::agendas::answered_on_card),
            waits: Waits::default(),
            clock: Clock::default(),
            covers: Arc::new(crate::covered::answers_held),
            // (Tests never ask the model: they give their own reader, else a card comes with the generic buttons.)
            choices: (!cfg!(test)).then(|| Arc::new(crate::choices::derive) as Choices),
            relays: Arc::new(crate::covered::answers_question),
            reader: if cfg!(test) { Arc::new(|_: &str| -> Result<String> { bail!("no model in tests") }) } else { Arc::new(|q: &str| crate::covered::ask_in(q, std::time::Duration::from_millis(READER_MS))) },
            readings: Arc::default(),
            turns: Arc::default(),
            answers: Arc::new(|a: &Asks, id: &str| {
                let (me, id) = (a.clone(), id.to_string());
                std::thread::spawn(move || me.auto_answer(&id));
            }),
        };
        me.set_policy(policy);
        me
    }

    /// Keeps the cards in `path` from now on (`restore` reads them back).
    pub fn stored_at(mut self, path: std::path::PathBuf) -> Asks {
        let learned_at = path.with_file_name("learning.json");
        let learned: crate::scoring::Learned = std::fs::read_to_string(&learned_at).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let standing_at = path.with_file_name("standing.json");
        self.standing = Arc::new(Mutex::new((crate::standing::Standing::load(&standing_at, &learned), Some(standing_at))));
        self.learning = Arc::new(Mutex::new((learned, Some(learned_at))));
        self.holds = Some(path.with_file_name("deploys.json"));
        self.store = Some(Arc::new((path, Mutex::new(()))));
        self
    }

    /// The user's answers by kind of question (`tower scoring`).
    pub fn learned(&self) -> crate::scoring::Learned {
        self.learning.lock().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    /// The user answered `set` (`answers`) on its card: with the tower's
    /// first pick (agreed), or another (overrode it). Kept by its kind.
    fn learn(&self, set: &QuestionSet, answers: &[Answer]) {
        let first = set.recommendations.as_ref().and_then(|_| questions::first_picks(set));
        let agreed = first.is_some_and(|first| answers.iter().all(|a| first.iter().any(|f| f.tab == a.tab && f.choice == a.choice)));
        // By what it asks, in any space: five the same in a row, and the user is asked once.
        // (A permission prompt is asked each time; several questions at once are no one kind.)
        // Counted too when they answered before the brain recommended anything.
        if set.tabs.len() == 1 && set.kind != "claude-permission" && set.target.is_empty() && set.scores.as_ref().is_none_or(|s| s.risk != crate::scoring::Risk::High) {
            self.answered_so(&set.tabs[0].question, &set.asks, &chosen(set, answers).join("; "), agreed);
        }
        if set.recommendations.is_none() || questions::first_picks(set).is_none() {
            return;
        }
        let recommended = questions::picked_line(set);
        let chose = answers
            .iter()
            .map(|a| set.tabs.get(a.tab).and_then(|t| a.choice.as_u64().and_then(|n| t.options.get(n as usize)).map(|o| o.label.clone())).unwrap_or_else(|| a.choice.to_string()))
            .collect::<Vec<_>>()
            .join("; ");
        let key = set.scores.as_ref().map(|s| s.kind.clone()).filter(|k| !k.is_empty()).unwrap_or_else(|| questions::learn_key(set));
        let seen = crate::scoring::Seen { at_ms: crate::history::now_ms(), agreed, question: crate::agenda::clip(&set.title, 160), recommended, chose };
        eprintln!("[questions] {}: the user {} the tower's pick ({key})", set.id, if agreed { "chose" } else { "overrode" });
        {
            let mut l = self.learning.lock().unwrap_or_else(|e| e.into_inner());
            l.0.learn(&key, seen);
            if let Some(p) = l.1.clone() {
                let _ = crate::save::whole(&p, serde_json::to_string_pretty(&l.0).unwrap_or_default());
            }
        }
    }

    /// The user answered `question` (`asks`: what it asks, as the brain
    /// named it) with `answer`: kept by what is asked, and "always do this?"
    /// offered when it was the fifth in a row that means the same.
    pub fn answered_so(&self, question: &str, asks: &str, answer: &str, agreed: bool) {
        let now = crate::history::now_ms();
        let offer = {
            let mut s = self.standing.lock().unwrap_or_else(|e| e.into_inner());
            let Some(key) = s.0.learn(question, asks, answer, agreed, now) else { return };
            let offer = s.0.ripe(&key).map(|said| crate::standing::card(&key, &s.0.kinds[&key], said));
            keep_standing(&s);
            offer.map(|c| (key, c))
        };
        let (Some((key, card)), Some(d)) = (offer, self.decisions.get()) else { return };
        if let Some(id) = d.offer_always(&key, card) {
            eprintln!("[questions] {id}: five answers the same in a row to \"{key}\": always do this?");
            let mut s = self.standing.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = s.0.kinds.get_mut(&key) {
                r.offered_ms = now;
            }
            keep_standing(&s);
        }
    }

    /// The user's answer to "always do this?" for `key`: a behavior that
    /// says so (its id), and the tower answers that kind from now on; or
    /// nothing, and they aren't asked again.
    pub fn always(&self, key: &str, yes: bool) -> Result<Value> {
        let Some(row) = self.standing.lock().unwrap_or_else(|e| e.into_inner()).0.kinds.get(key).cloned() else { bail!("the tower no longer keeps your answers to that") };
        if !yes {
            return Ok(Value::Null);
        }
        let Some(said) = row.last.iter().rev().find(|s| !s.meaning.is_empty() && !s.theirs) else { bail!("the tower no longer keeps your answers to that") };
        let (title, summary, text) = crate::standing::behavior(key, &row, said);
        let id = (self.rules.add)(&title, &summary, &text)?;
        let mut s = self.standing.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = s.0.kinds.get_mut(key) {
            (r.behavior, r.meaning) = (id.clone(), said.meaning.clone());
        }
        keep_standing(&s);
        eprintln!("[questions] the user said to always do this: {title} ({id})");
        Ok(json!(id))
    }

    /// The user's standing answer to `set` is the tower's first pick too, and
    /// nothing about it is always theirs: why the tower answers it itself.
    fn standing_yes(&self, set: &QuestionSet, scores: &crate::scoring::Scores) -> Option<String> {
        if set.tabs.len() != 1 || set.kind == "claude-permission" || !set.target.is_empty() || scores.risk == crate::scoring::Risk::High || questions::must_escalate(set).is_some() {
            return None;
        }
        let pick = set.recommendations.as_ref()?.first()?.options.first()?;
        let question = &set.tabs[0].question;
        let reply = pick.choice["other"].as_str().unwrap_or("");
        if [question.as_str(), &set.asks, &pick.label, reply].iter().any(|t| crate::standing::theirs(t)) {
            return None;
        }
        let s = self.standing.lock().unwrap_or_else(|e| e.into_inner());
        let (key, row) = s.0.rule(question, &set.asks)?;
        if crate::standing::meaning(&key, &pick.label, true).as_deref() != Some(row.meaning.as_str()) || !(self.rules.live)(&row.behavior) {
            return None;
        }
        Some(format!("you said to always do this: {}", crate::standing::said_as(&key, row)))
    }

    pub fn path() -> std::path::PathBuf {
        crate::config::state_dir().join("questions.json")
    }

    /// `path`, for the daemon's start: a file it can't read is put aside before the first look at it.
    pub fn path_at_start() -> std::path::PathBuf {
        crate::kept::or_aside::<Saved>(&Self::path(), "the questions that were open and your answers that waited");
        Self::path()
    }

    /// Tells no brain anything (tests outside this file: nothing reaches a real session).
    #[cfg(test)]
    pub fn telling_no_brain(mut self) -> Asks {
        self.brain = Arc::new(|_: &str| ());
        self
    }

    /// What Herdr says of a session, as a test outside this file has it.
    #[cfg(test)]
    pub fn finding(mut self, finds: impl Fn(&str) -> hc::Lookup + Send + Sync + 'static) -> Asks {
        self.finds = Arc::new(finds);
        self
    }

    /// The sets that are the user's become decisions there, from now on.
    pub fn with_decisions(self, decisions: super::decisions::Decisions) -> Asks {
        let _ = self.decisions.set(decisions);
        self
    }

    /// Whether the user is told of a set that is theirs now. It is one
    /// decision per key: told when the decision first appears, and the same
    /// thing asked again says nothing; unless the tower tells everything,
    /// when it is told as it was before (`loud`). Never from a muted space.
    fn tells(&self, set: &str, loud: bool) -> bool {
        match self.decisions.get() {
            Some(d) => d.tells(&d.for_question(set), loud),
            None => loud,
        }
    }

    /// Writes what a restart needs (every change to the cards ends here).
    fn save(&self) {
        let Some(store) = &self.store else { return };
        let _one = store.1.lock().unwrap_or_else(|e| e.into_inner());
        let saved = {
            let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            Saved {
                sets: i.sets.iter().map(SavedSet::of).collect(),
                dismissed: i.dismissed.clone(),
                replies: i.waiting(),
                noted: i.noted.clone(),
                ready_checked: true,
                labels: true,
                turns: i.turns.clone(),
                withdrawn: i.withdrawn.clone(),
                going: i.going.clone(),
                own_going: true,
                past_ends: i.ends_so_far(),
            }
        };
        if let Err(e) = saved.write(&store.0) {
            eprintln!("[questions] can't keep the cards in {}: {e:#}", store.0.display());
        }
    }

    /// The user's answers that the last run noted as going in, or as waiting
    /// for their session: each question set, and what is to be said there.
    /// (Not a tower's own: it has the place of nothing they typed.)
    pub fn noted(&self) -> Vec<(String, String)> {
        let Some(store) = &self.store else { return vec![] };
        let saved = Saved::load(&store.0);
        let waits = saved.replies.values().filter(|r| !r.own).map(|r| (r.set.clone(), r.text.clone()));
        waits.chain(saved.going.iter().flat_map(landed::Going::said_on)).collect()
    }

    /// At start, before the radar's first look: the cards the last run left,
    /// settled against Herdr. A set whose session still shows it on the same
    /// terminal comes back as it was (decision, recommendations, dismissal),
    /// so the brain isn't told again nor the user asked again; the radar's
    /// first read then keeps it, or replaces it when it reads differently.
    /// The rest is over: dropped quietly. A waiting reply whose session is
    /// still there waits again; otherwise the user hears it didn't go in.
    pub fn restore(&self) {
        let Some(store) = &self.store else { return };
        let saved = Saved::load(&store.0);
        if saved.sets.is_empty() && saved.replies.is_empty() && saved.dismissed.is_empty() && saved.going.is_empty() {
            // No card is left: a decision that stood for one is over. The turns looked at
            // are kept all the same (a turn that ended while the tower was down: `missed_turn`).
            {
                let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                i.turns_at_start = saved.turns.clone();
                i.turns = saved.turns;
                i.withdrawn = saved.withdrawn;
                i.past_ends = saved.past_ends;
            }
            self.publish();
            return;
        }
        let mut looked: HashMap<String, Terminal> = HashMap::new();
        let mut look = |a: &str| looked.entry(a.to_string()).or_insert_with(|| Terminal::of(a)).clone();
        // What was asked of a session, as the ledger's file says (the queue and the ledger start after this).
        let now = crate::history::now_ms();
        let ledger = crate::agenda::Ledger::load_from(&crate::agenda::path());
        let asked = |a: &str| ledger.at_work_on(a, now, 60_000).is_some_and(|t| !questions::ready_only(&t.instruction));
        self.restore_from(saved, &mut look, &asked, now);
    }

    /// `asked`: something was asked of that session (`has_work`, as far as the files say).
    fn restore_from(&self, saved: Saved, look: &mut dyn FnMut(&str) -> Terminal, asked: &dyn Fn(&str) -> bool, now_ms: u64) {
        let mut kept: Vec<QuestionSet> = vec![];
        let mut over: Vec<QuestionSet> = vec![];
        // An older tower made a "waits for you" card of a turn that only said its session was ready.
        // This one never does, so its own cards are never looked through for that.
        let older = !saved.ready_checked;
        for s in saved.sets {
            let mut set = s.set;
            set.created_ms = s.created_ms;
            set.space = s.space;
            set.answered_once = s.answered_once;
            set.state = card::SetState::from_wire(&set.status, set.decision.as_deref(), set.error.as_deref());
            set.seen = s.seen;
            if s.coming.is_some() {
                (set.state.decision, set.coming) = (Decision::Escalated, s.coming);
            }
            card::sync(&mut set);
            // (A prompt's buttons may be from before they said what they do.)
            set.recommendations = set.recommendations.take().map(|r| questions::plainly(&set, r));
            let t = look(&set.session);
            let why = match &t {
                _ if !t.same(set.created_ms) => Some(CloseWhy::SessionGone),
                // Idle is not blocked: a card that only said its session was ready (an older tower made those).
                // By the whole message it kept, not the one sentence in its title: "The build failed.
                // I'm waiting for your instructions." is a real wait.
                _ if older && questions::is_wait(&set.reason) && questions::ready_only(if set.detail.trim().is_empty() { &set.title } else { &set.detail }) && !asked(&set.session) => {
                    Some(CloseWhy::NothingAsked)
                }
                Terminal::Live { status, .. } if set.kind != "text" && *status != SessionStatus::Blocked => Some(over_why(&set, false)),
                // Answered here, and its session is at work on it.
                Terminal::Live { status, .. } if set.kind == "text" && set.state.answered_here() && at_work(status) => Some(over_why(&set, false)),
                // An older tower's own answer went in, and it kept no note of that: the session has taken a turn since.
                Terminal::Live { turn: Some(now), .. }
                    if set.kind == "text" && set.state.decision == Decision::Auto && !saved.own_going && saved.turns.get(&set.session).is_some_and(|l| *now > l.turn) =>
                {
                    Some(over_why(&set, false))
                }
                // (A session at work says nothing of a question nobody answered: see `in_a_turn`.)
                _ => None,
            };
            match why {
                Some(why) => {
                    let _ = card::apply(&mut set, &Ev::Close(why));
                    over.push(set);
                }
                None => kept.push(set),
            }
        }
        let mut dropped: Vec<(String, Reply, &str)> = vec![];
        let mut replies = HashMap::new();
        for (a, r) in saved.replies {
            // (Whether it is still in time, the first look at its session says: that knows its turns.)
            let there = look(&a);
            if there.same(r.created_ms) {
                replies.insert(a, r);
            } else {
                let why = if matches!(there, Terminal::Live { .. }) { REPLACED } else { ENDED };
                dropped.push((a, r, why));
            }
        }
        let dismissed: Vec<(String, String)> =
            saved.dismissed.into_iter().filter(|(a, _)| matches!(look(a), Terminal::Live { status: SessionStatus::Blocked, .. }) || look(a) == Terminal::Unknown).collect();
        // What a session works on at the start is no answer to what it asked before: whose prompt that is, the
        // last run knew, or its hook found no tower. So the question stays open while that turn runs, as beside
        // any prompt that isn't the user's (`went_on`).
        let in_a_turn: Vec<(String, Option<u64>)> = kept
            .iter()
            .filter(|s| s.kind == "text")
            .filter_map(|s| match look(&s.session) {
                Terminal::Live { status, turn, .. } if at_work(&status) || status == SessionStatus::Blocked => Some((s.session.clone(), turn)),
                Terminal::Unknown => Some((s.session.clone(), None)),
                _ => None,
            })
            .collect();
        eprintln!("[questions] start: {} card(s) back, {} over, {} reply(ies) waiting, {} dropped", kept.len(), over.len(), replies.len(), dropped.len());
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.sets = kept.clone();
            i.replies = replies;
            i.dismissed = dismissed;
            i.noted = saved.noted;
            i.turns_at_start = saved.turns.clone();
            i.turns = saved.turns;
            i.withdrawn = saved.withdrawn;
            i.going = saved.going.clone();
            i.past_ends = saved.past_ends;
            let now = self.clock.now();
            for (address, turn) in in_a_turn {
                i.went_on.insert(address.clone(), WentOn::Kept);
                i.not_users.insert(address, (now, turn));
            }
            for o in over {
                i.noted.retain(|n| *n != o.id);
                i.remember(o);
            }
        }
        self.publish();
        for (a, r, why) in dropped {
            self.not_in(&a, &r, why);
        }
        let left = saved.going.clone();
        self.going_on(saved.going, &mut |a: &str, created_ms: Option<u64>| look(a).same(created_ms));
        // Whoever read its answers is gone with the last run: it comes as it is.
        for set in kept.iter().filter(|s| s.coming.is_some()) {
            self.comes(&set.id, None);
        }
        // (Failed: the last run stopped while it typed the answer. The user's own is on its card already.)
        // (One whose answer is looked for: what that finds decides.)
        for set in kept.into_iter().filter(|s| matches!(s.state.phase, Phase::Open | Phase::Failed { .. }) && !left.iter().any(|g| g.leaves_open(s))) {
            let wait = self.word_ms(&set).saturating_sub(now_ms.saturating_sub(set.at_ms)).max(5_000);
            if self.is_put_to(&set, &set.asks_tower) && !set.asks_tower.is_empty() {
                let wrote = (self.wrote)(&set.asks_tower, &set.session, set.at_ms);
                if !wrote.is_empty() {
                    let me = self.clone();
                    std::thread::spawn(move || me.read_again(&set.id, &wrote, wait));
                    continue;
                }
            }
            match set.state.decision {
                // The brain was told, and may never answer now: the usual wait, from when it was read.
                // A question at the end of a turn too: never left with nobody to decide it.
                Decision::Deciding => self.left_to_the_user(&set, wait),
                // The tower was to answer it, and stopped first: not typed after a
                // restart without a look; it goes to the user.
                Decision::Auto => {
                    let (me, id) = (self.clone(), set.id.clone());
                    let until = self.clock.now() + 5_000;
                    std::thread::spawn(move || {
                        me.clock.wait(until);
                        if me.get(&id).is_some_and(|s| matches!(s.state.phase, Phase::Open | Phase::Failed { .. }) && s.state.decision == Decision::Auto) {
                            me.escalate(&id, "the tower restarted before it could answer it");
                        }
                    });
                }
                Decision::Escalated => {}
            }
        }
    }

    pub fn set_notify(&self, f: impl Fn(&str, &str) + Send + Sync + 'static) {
        let _ = self.notify.set(Box::new(f));
    }

    /// The waiting reply `r` can't go in any more, for `why` (what became of
    /// its session, "it"). The user's comes back to them with their words,
    /// so that nothing is lost; the tower's own goes back to the tower.
    fn not_in(&self, address: &str, r: &Reply, why: &str) {
        eprintln!("[questions] {address}: the waiting reply to {} ({}) is dropped: {why}", r.set, if r.own { "the tower's own" } else { "the user's" });
        let who = if r.name.is_empty() { address } else { &r.name };
        let words = r.text.trim();
        if r.own {
            let asked = if r.asked.trim().is_empty() { String::new() } else { format!(" to \"{}\"", clip(&r.asked, 200)) };
            // Its session still waits for an answer, and has none.
            let theirs = ![ENDED, REPLACED, WENT_ON].contains(&why) && self.unanswered_after_all(address, r, why);
            let now = if theirs { "It is the user's card now: leave it to them." } else { "That is nothing for the user. If it still matters, queue it again." };
            let why = why.replace("your answer", "it");
            return (self.brain)(&format!("[queue] {address} ({who}) didn't get your own answer{asked}: {why}. {now} It said: \"{words}\"."));
        }
        self.other_not_in(&r.set, &format!("that one didn't reach {who} either"));
        self.tell(address, &format!("Your reply to {who} didn't go in: {why}.\n\nYou wrote: \"{words}\""));
    }

    /// The user's answer to `set` isn't in, and its question is over: what they
    /// typed on its card before that is theirs again (`how`: see `Book::other_not_in`).
    fn other_not_in(&self, set: &str, how: &str) {
        if let Some(d) = self.decisions.get() {
            d.other_not_in(set, how);
        }
    }

    /// The tower's own answer `r` didn't go in, for `why`, and its question is
    /// still open: the user's card, as they saw it if they had it. Whether it is
    /// (not when its session has asked something else since).
    fn unanswered_after_all(&self, address: &str, r: &Reply, why: &str) -> bool {
        let set = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if i.sets.iter().any(|s| s.session == address && s.kind == "text" && s.id != r.set) {
                return false;
            }
            let more = |s: &mut QuestionSet| s.reason = format!("answering it didn't work: {why}");
            let Some(set) = i.opened_again(&r.set, r.card.clone(), true, &more) else { return false };
            set
        };
        eprintln!("[questions] {} goes to the user: {}", set.id, set.reason);
        self.shown_again(&set.id, Some(&set), &format!("The tower's own answer to it didn't go in: {why}"), None, Reopened::Own);
        self.tell_escalated(&set);
        true
    }

    fn tell(&self, address: &str, text: &str) {
        match self.notify.get() {
            Some(f) => f(address, text),
            None => eprintln!("[questions] (nobody to tell) {text}"),
        }
    }

    pub fn policy(&self) -> String {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).policy.clone()
    }

    pub fn set_policy(&self, policy: &str) {
        let p = if ["normal", "keep-moving", "ask-everything"].contains(&policy) { policy } else { "normal" };
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).policy = p.to_string();
        let p = p.to_string();
        self.shared.update(|s| s.question_policy = p);
    }

    /// A turn of `address` that ended while the tower was down: the last
    /// turn the last run looked at was this terminal's, at a lower count, and
    /// lately enough (`MISSED_TURN_MS`). Nothing known of it: no.
    pub fn missed_turn(&self, address: &str, created_ms: Option<u64>, turn: u64, now_ms: u64) -> bool {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let start = &i.turns_at_start;
        // A look that doesn't say when its terminal was made (a row of `hc ls`) is taken to be the same terminal.
        let same = |l: &Looked| l.created_ms.is_none() || created_ms.is_none() || l.created_ms == created_ms;
        start.get(address).is_some_and(|l| same(l) && turn > l.turn && now_ms.saturating_sub(l.at_ms) <= MISSED_TURN_MS)
    }

    /// The tower looked at `address` at turn count `turn` (kept across restarts: `missed_turn`).
    pub fn looked_turn(&self, address: &str, created_ms: Option<u64>, turn: u64, now_ms: u64) {
        let changed = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let was = i.turns.get(address).copied();
            // A look that doesn't say when its terminal was made keeps what an earlier one said.
            let created_ms = created_ms.or_else(|| was.and_then(|w| w.created_ms));
            let now = Looked { created_ms, turn, at_ms: now_ms };
            // Kept fresh at most once a minute when nothing moved (its time says the tower looked lately).
            let moved = was.is_none_or(|w| w.created_ms != created_ms || w.turn != turn || now_ms.saturating_sub(w.at_ms) > 60_000);
            if moved {
                i.turns.insert(address.to_string(), now);
            }
            moved
        };
        if changed {
            self.save();
        }
    }

    /// Forgets a session that ended.
    pub fn forget_turn(&self, address: &str) {
        let had = self.inner.lock().unwrap_or_else(|e| e.into_inner()).turns.remove(address).is_some();
        if had {
            self.save();
        }
    }

    pub fn list(&self) -> Vec<QuestionSet> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).sets.clone()
    }

    /// Its dialog couldn't be looked at the last time: once more, though nothing about it has changed.
    pub fn look_due(&self, address: &str) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).look_again.contains(address)
    }

    /// An answer waits for the turn of this session to end.
    pub fn answer_waits(&self, address: &str) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.contains_key(address)
    }

    /// An answer is on its way into this session: it waits for that, it is typed this moment, or it is still looked
    /// for there. (Nothing restarts the session meanwhile, `restart`.)
    pub fn answer_on_its_way(&self, address: &str) -> bool {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        i.replies.contains_key(address) || i.taken.contains_key(address) || i.goes_into(address, crate::history::now_ms())
    }

    /// The session waits for the user to act (an open wait card: `waiting`).
    pub fn waits_on(&self, address: &str) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).sets.iter().any(|s| s.session == address && questions::is_wait(&s.reason))
    }

    pub fn get(&self, id: &str) -> Option<QuestionSet> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).sets.iter().find(|s| s.id == id).cloned()
    }

    /// The set `target` names (its id, or a session's address: the dialog open
    /// there), and since when it asks what it asks now.
    pub fn asked_since(&self, target: &str) -> Option<(String, u64)> {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let named = i.sets.iter().chain(i.past.iter().rev()).find(|s| s.id == target);
        let set = named.or_else(|| i.sets.iter().find(|s| s.session == target && s.kind != "text"))?;
        Some((set.id.clone(), i.came.get(&set.id).copied().unwrap_or(set.at_ms)))
    }

    /// A set that is over (or dismissed), as it ended.
    fn past(&self, id: &str) -> Option<QuestionSet> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).past.iter().rev().find(|s| s.id == id).cloned()
    }

    fn publish(&self) {
        self.save();
        let [taken, in_state, in_decisions] = &*self.turns;
        let (sets, past, turn) = {
            let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let past: Vec<(String, crate::decisions::State)> = i.past.iter().map(|p| (p.id.clone(), ended_as(p))).collect();
            (i.sets.clone(), past, taken.fetch_add(1, Ordering::SeqCst) + 1)
        };
        // (Asked where they are written, under its lock: nothing newer is there.)
        let newest = |of: &AtomicU64| of.fetch_max(turn, Ordering::SeqCst) < turn;
        let by_session: HashMap<String, String> = sets.iter().map(|s| (s.session.clone(), s.id.clone())).collect();
        self.shared.update(|st| {
            if !newest(in_state) {
                return;
            }
            st.questions = sets.iter().map(|s| serde_json::to_value(s).unwrap_or_default()).collect();
            for a in st.agents.iter_mut() {
                a.question = by_session.get(&a.address).cloned();
            }
        });
        self.refresh_waiting();
        // The sets that are the user's, as decisions: one per key.
        if let Some(d) = self.decisions.get() {
            d.sync_questions(&sets, &|id| past.iter().rev().find(|(p, _)| p == id).map(|(_, s)| *s).unwrap_or(crate::decisions::State::Stopped), &|| newest(in_decisions));
        }
    }

    fn event(&self, op: &str, set: Option<&QuestionSet>, id: &str) {
        let data = match set {
            Some(s) => json!({ "op": op, "id": id, "question": s }),
            None => json!({ "op": op, "id": id }),
        };
        self.hub.broadcast("question", data);
    }

    /// Moves the set `id` by `ev` (`card::SetState::next`), and tells
    /// everyone. None: the tower doesn't track it.
    fn transition(&self, id: &str, ev: &Ev) -> Result<Option<QuestionSet>, Refused> {
        let set = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(s) = i.sets.iter_mut().find(|s| s.id == id) else { return Ok(None) };
            card::apply(s, ev)?;
            s.clone()
        };
        if matches!(ev, Ev::Filled | Ev::Submitted) && let Some(d) = self.decisions.get() {
            d.went_in(id);
        }
        self.publish();
        self.event("update", Some(&set), id);
        Ok(Some(set))
    }

    /// A session's status as the radar sees it (Gone or Exited when it is
    /// over). Blocked with a new status line: its dialog is read (on a
    /// thread). Not blocked: its dialog's set closes. Working (or over): a
    /// question its last message asked is stale. Idle or done: a reply
    /// waiting for it goes in.
    pub fn seen(&self, address: &str, t: &Value, status: &SessionStatus) {
        let blocked = *status == SessionStatus::Blocked;
        if t["behind_panel"] == true {
            self.held_up(address, turn_of(t), Some(SessionStatus::Blocked));
        } else {
            self.reply_sees(address, status);
        }
        if !blocked {
            {
                let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                i.look_again.remove(address);
                i.hidden.remove(address);
            }
            let gone = status.ended();
            self.close_where(address, |s| s.kind != "text", |s| over_why(s, gone), true);
            if gone {
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).went_on.remove(address);
                self.close_where(address, |s| s.kind == "text", |s| over_why(s, gone), true);
            } else if *status == SessionStatus::Working {
                self.went_on(address, turn_of(t));
            } else {
                // It stopped: when it works again, that is looked at anew.
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).went_on.remove(address);
            }
            let now = crate::history::now_ms();
            let (turn, created_ms, since) = (turn_of(t), hc::created_ms(t), t["status_ms"].as_u64());
            // Something on its screen would take the answer (a side question's panel): it waits on, and the next
            // round looks again. (One that is over, or too old, is taken out below all the same.)
            if self.reply_goes(address, status, turn, created_ms, since, now)
                && let Err(why) = super::aside::make_way(address)
            {
                eprintln!("[questions] {address}: the waiting reply isn't typed yet: {why}");
                self.held_up(address, turn, None);
                return;
            }
            if let Some(r) = self.due_reply(address, status, turn, created_ms, since, now) {
                // (The user's is looked for in its session: `landed`.)
                match if r.own { self.type_own(address, r.clone(), &r.words()) } else { self.type_in(address, r.clone(), r.words(), Some(t), true) } {
                    Ok(Went::In(g)) => {
                        eprintln!("[questions] {address}: the waiting reply to {} was typed", r.set);
                        if r.own {
                            self.inner.lock().unwrap_or_else(|e| e.into_inner()).own_is_in(&r.set);
                            self.save();
                        } else if let Some(g) = g {
                            self.look_first(&g);
                        }
                    }
                    // A panel came up in between, closing one let its session go on, or somebody else is at its terminal:
                    // it waits on as above.
                    Ok(Went::Waits) => self.held_up(address, turn, None),
                    Ok(Went::Not) => eprintln!("[questions] {address}: the waiting reply to {} is not typed any more: another answer has its place", r.set),
                    // (The user's own is on its card again when that can be: `landed`.)
                    Err(e) => {
                        eprintln!("[questions] {address}: typing it failed: {e:#}");
                        self.not_in(address, &r, "it could not be typed into its terminal");
                    }
                }
            }
            return;
        }
        let msg = t["status"]["msg"].as_str().unwrap_or("").to_string();
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let showing = i.sets.iter().any(|s| s.session == address) || i.dismissed.iter().any(|(a, _)| a == address);
            if i.msgs.get(address) == Some(&msg) && showing {
                return;
            }
            // Being read for this very screen already.
            if i.reading.get(address) == Some(&msg) {
                return;
            }
            i.msgs.insert(address.to_string(), msg.clone());
            i.reading.insert(address.to_string(), msg.clone());
        }
        let (me, address) = (self.clone(), address.to_string());
        std::thread::spawn(move || {
            // Let the dialog finish drawing.
            std::thread::sleep(DRAWN);
            // Claude Code writes the questions to its transcript a moment after it
            // draws them: until then only the tab on screen is known (the others
            // have no question), and the set's id changes once the rest is. It
            // isn't shown, nor given to the brain, until it is whole (or after a
            // few seconds, as much as there is).
            // (Nor while the screen doesn't show the question there is: half drawn, or a look the tower
            // doesn't know. That one goes to the user and stays theirs, so it is no rash word.)
            for _ in 0..10 {
                let soon = match (me.looks)(&address) {
                    Shown::Dialog(s) => s.kind == "claude-ask" && (!s.exact || questions::only_there(&s)),
                    Shown::Unread(t) => asks_a_question(&t["status"]),
                    _ => false,
                };
                if !soon {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
            me.refresh(&address);
            let mut i = me.inner.lock().unwrap_or_else(|e| e.into_inner());
            if i.reading.get(&address) == Some(&msg) {
                i.reading.remove(&address);
            }
        });
    }

    /// The session works again while a question it asked at the end of its
    /// turn is open. One answered here (its reply is what went in) is over.
    /// Any other stays the user's unless the prompt it works on is theirs:
    /// one the tower typed (an instruction, a message from another session,
    /// an introduction, also one typed in while it worked and sent as it
    /// stopped), another terminal's, or the session's own (its background
    /// work reporting back) leaves it open, and its decision with it; the
    /// user's words close it, with them (`typed_there`). The prompt hook says
    /// whose it is, and the radar can be first: it is waited for a moment,
    /// and with no word from it the question was answered in the terminal,
    /// as before.
    fn went_on(&self, address: &str, turn: Option<u64>) {
        self.close_where(address, |s| s.kind == "text" && s.state.answered_here(), |s| over_why(s, false), true);
        if !self.list().iter().any(|s| s.session == address && s.kind == "text") {
            return;
        }
        let seen_ms = self.clock.now();
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if i.went_on.contains_key(address) {
                return;
            }
            if not_the_users(&i, address, turn, seen_ms) {
                i.went_on.insert(address.to_string(), WentOn::Kept);
                eprintln!("[questions] {address} works on a prompt that isn't the user's: its question stays open");
                return;
            }
            i.went_on.insert(address.to_string(), WentOn::Waiting(seen_ms));
        }
        let (me, address) = (self.clone(), address.to_string());
        std::thread::spawn(move || {
            let until = seen_ms + me.waits.words_ms;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let open = me.list().iter().any(|s| s.session == address && s.kind == "text" && s.at_ms <= seen_ms);
                let mut i = me.inner.lock().unwrap_or_else(|e| e.into_inner());
                let mine = i.went_on.get(&address) == Some(&WentOn::Waiting(seen_ms));
                if i.went_on.get(&address) == Some(&WentOn::Kept) || (!mine && i.went_on.contains_key(&address)) {
                    return;
                }
                if !open {
                    if mine {
                        i.went_on.remove(&address);
                    }
                    return;
                }
                let now = me.clock.now();
                if not_the_users(&i, &address, turn, now) {
                    i.went_on.insert(address.clone(), WentOn::Kept);
                    eprintln!("[questions] {address} works on a prompt that isn't the user's: its question stays open");
                    return;
                }
                if now >= until {
                    if mine {
                        i.went_on.remove(&address);
                    }
                    drop(i);
                    // No word whose prompt it was: the session went on, so it was answered there.
                    me.close_since(&address, |s| s.kind == "text" && s.at_ms <= seen_ms, |s| over_why(s, false), true, now);
                    return;
                }
            }
        });
    }

    /// From now on (the daemon's): every open tabbed dialog is looked at
    /// again about every 1.5 seconds while its session shows it. The user
    /// may be answering it in the terminal, tab by tab, which changes nothing
    /// in Herdr's status: when its screen shows another tab, or other tabs
    /// answered, it is read again whole, and its card (the Mac's, the
    /// phone's, its decision's) follows.
    pub fn follow(&self) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name("questions-follow".into()).spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(1_500));
                me.look_again();
            }
        });
    }

    /// One look at every open tabbed dialog (one `hc read` each), and at every prompt a side chat hides: Herdr says
    /// the same of it before and after it shows.
    fn look_again(&self) {
        let hidden: Vec<String> = self.inner.lock().unwrap_or_else(|e| e.into_inner()).hidden.iter().cloned().collect();
        for address in hidden {
            if super::aside::screen_of(&address).is_none_or(|s| behind_a_line(&s)) {
                continue;
            }
            {
                let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                i.hidden.remove(&address);
                i.msgs.remove(&address);
            }
            self.refresh(&address);
        }
        let open: Vec<QuestionSet> = {
            let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.sets
                .iter()
                // Being typed into (the driver reads it itself), or being read: not now.
                .filter(|s| s.kind == "claude-ask" && !s.session.contains('/') && matches!(s.state.phase, Phase::Open | Phase::Failed { .. }))
                .filter(|s| !i.reading.contains_key(&s.session))
                .cloned()
                .collect()
        };
        for set in open {
            let Ok(out) = hc::run(&["read", &set.session]) else { continue };
            if questions::moved_on(&set, &out.stdout) {
                eprintln!("[questions] {} ({}): its dialog moved on in the terminal; reading it again", set.id, set.session);
                self.refresh(&set.session);
            }
        }
    }

    /// A waiting reply's session has `status` now: stopping for a dialog
    /// isn't the turn's end the reply waits for (its count goes up by one).
    fn reply_sees(&self, address: &str, status: &SessionStatus) {
        let changed = match self.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.get_mut(address) {
            Some(r) if r.last != *status => {
                if *status == SessionStatus::Blocked {
                    r.turn = r.turn.map(|n| n + 1);
                }
                r.last = status.clone();
                true
            }
            _ => false,
        };
        if changed {
            self.save();
        }
    }

    /// The reply waiting for `address` is held up at turn count `turn`, by a
    /// side question's panel or what stands behind one: that isn't the turn's
    /// end it waits for. It is the next one, or its session at rest then.
    fn held_up(&self, address: &str, turn: Option<u64>, last: Option<SessionStatus>) {
        let changed = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.replies.get_mut(address).is_some_and(|r| {
                let was = (r.turn, r.last.clone());
                r.turn = r.turn.map(|then| turn.map_or(then, |now| then.max(now)));
                r.last = last.unwrap_or_else(|| r.last.clone());
                was != (r.turn, r.last.clone())
            })
        };
        if changed {
            self.save();
        }
    }

    /// Whether a reply waits for `address` that `due_reply` would take now.
    fn reply_goes(&self, address: &str, status: &SessionStatus, turn: Option<u64>, created_ms: Option<u64>, since: Option<u64>, now_ms: u64) -> bool {
        let due = |r: &Reply| r.due(status, turn, created_ms, since, now_ms) == Due::Now;
        !super::restart::holds(address) && self.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.get(address).is_some_and(due)
    }

    /// A reply waiting for `address`, taken when it may go in now (`status`
    /// idle or done, since `since`). Dropped when the session is gone (or
    /// another terminal is at its address now), the session moved on without
    /// it, or it is too old: logged, and whose answer it was hears so (`not_in`).
    fn due_reply(&self, address: &str, status: &SessionStatus, turn: Option<u64>, created_ms: Option<u64>, since: Option<u64>, now_ms: u64) -> Option<Reply> {
        // Being restarted on an update: it goes in afterwards.
        if super::restart::holds(address) {
            return None;
        }
        let (taken, dropped) = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let why = match i.replies.get(address)?.due(status, turn, created_ms, since, now_ms) {
                Due::Over(why) => Some(why),
                Due::Now => None,
                Due::Later => return None,
            };
            let r = i.replies.remove(address)?;
            // (The tower's own too: its note keeps it from being typed twice, `landed`.)
            i.taken.insert(address.to_string(), r.clone());
            match why {
                Some(why) => (None, Some((r, why))),
                None => (Some(r), None),
            }
        };
        self.save();
        // (Before it is typed, too: from here on nobody can take it back.)
        self.refresh_waiting();
        if let Some((r, why)) = dropped {
            self.not_in(address, &r, why);
            // (Until now it was in the file: a tower that stops before it is heard of, by the user or by the
            // tower whose own it was, says it at its start.)
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).taken.remove(address);
            self.save();
        }
        taken
    }

    /// What a session says of the user's words, weighed before an answer goes
    /// back on them (`id`: a question set's or a decision's): the whole
    /// sentences its quote stands in, and only when they ask for that. Words
    /// that may not are read by a model (`wants_back`: a "don't", a "yes" to
    /// something else); one that can't say leaves the answer where it is, and
    /// the user has Undo. (No lock is held: the answer may go in meanwhile.)
    pub fn meant(&self, id: &str, word: Word, wants_back: WantsBack) -> Result<Word, NotBack> {
        let Word::Said { who, words, heard } = word else { return Ok(word) };
        let waits = self.waiting_answers().into_iter().find(|w| w["question"] == id || w["decision"] == id);
        let card = self.decisions.get().and_then(|d| d.get(id));
        let (own, at_ms, answer) = match (&waits, &card) {
            (Some(w), _) => (w["own"] == true, w["at_ms"].as_u64().unwrap_or(0), w["answer"].as_str().unwrap_or_default().to_string()),
            // (Typed on it and still being read, or over with its answer in the queue.)
            (None, Some(d)) => d.being_read().map_or_else(|| (false, d.closed_ms.unwrap_or(0), d.answer.clone()), |(at, words)| (false, at, words)),
            (None, None) => (false, 0, String::new()),
        };
        let Some((said, full)) = since(&heard, at_ms).find_map(|said| Some((said.to_string(), in_full(said, &words)?))).filter(|_| !own) else {
            return Ok(Word::Said { who, words, heard });
        };
        if doubtful(&full) {
            let read = wants_back(&answer, &said);
            if !matches!(read, Ok(true)) {
                eprintln!("[questions] {id}: \"{}\" takes no answer back ({read:?})", clip(&full, 120));
                return Err(NotBack::NotMeant(full));
            }
        }
        Ok(Word::Said { who, words: full, heard })
    }

    /// The answer to the question `id` that still waits for its session's
    /// turn to end is taken back: it never goes in, and its card is open
    /// again, saying so. The user's own only on their `word`; the tower may
    /// take back its own, and decide it anew (else it is the user's, as ever
    /// when no word comes in time). When it wasn't their own tap, the card says
    /// who did it, and they are told.
    /// One look and one step with `due_reply`: it goes in or it is taken back.
    pub fn take_back(&self, id: &str, word: &Word) -> Result<Pulled, NotBack> {
        let p = self.pull(id, word)?;
        if !p.own {
            self.told_back(word, &p.session, if p.name.is_empty() { &p.session } else { &p.name }, &p.text);
        }
        Ok(p)
    }

    /// The user's answer `text` was taken back, and not by their own tap:
    /// they are told, once for a card whoever it went to (`to`).
    pub(super) fn told_back(&self, word: &Word, address: &str, to: &str, text: &str) {
        if let Word::Said { who, words, .. } = word {
            let (words, text) = (crate::gist::cut_at_word(words.trim(), 300), text.trim());
            self.tell(address, &format!("Your answer to {to} was taken back by {who} before it went in, as you told it: \"{words}\". Its card is open again.\n\nYou wrote: \"{text}\""));
        }
    }

    /// `take_back`, without telling anyone: a decision's answer may have gone to several sessions.
    pub(super) fn pull(&self, id: &str, word: &Word) -> Result<Pulled, NotBack> {
        let theirs = word.theirs();
        let (r, address, set, anew) = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some((address, own, at_ms)) = i.replies.iter().find(|(_, r)| r.set == id).map(|(a, r)| (a.clone(), r.own, r.at_ms)) else {
                return Err(NotBack::WentIn(i.went_in.iter().rev().find(|(s, _)| s == id).map(|(_, at)| *at)));
            };
            word.allows(own, at_ms)?;
            let anew = word.anew(at_ms);
            let Some(mut r) = i.replies.remove(&address) else { return Err(NotBack::WentIn(None)) };
            let set = i.open_again(id, r.card.take(), theirs, anew, &|_| {});
            (r, address, set, anew)
        };
        eprintln!("[questions] {address}: the waiting reply to {id} is taken back ({}; {word:?})", if r.own { "the tower's own" } else { "the user's" });
        let why = if r.own { format!("The tower's answer was taken back before it went in: \"{}\"", clip(r.text.trim(), 160)) } else { word.why(&r.text) };
        self.shown_again(id, set.as_ref(), &why, anew, Reopened::AsItWas);
        if let Some(s) = set.filter(|s| s.state.decision == Decision::Deciding) {
            self.left_to_the_user(&s, self.word_ms(&s));
        }
        (self.record)(crate::history::Entry {
            kind: "queue".into(),
            session: Some(address.clone()),
            name: Some(r.name.clone()).filter(|n| !n.is_empty()),
            status: Some("not-sent".into()),
            text: format!("Taken back before it went in: \"{}\"", clip(r.text.trim(), 200)),
            record: true,
            ..Default::default()
        });
        Ok(Pulled { session: address, name: r.name, text: r.text, own: r.own })
    }

    /// The question `id` is open again (`set`): so is the decision it was
    /// answered with, which says `why`, asked anew since `anew`.
    /// `how`: what became of that answer.
    fn shown_again(&self, id: &str, set: Option<&QuestionSet>, why: &str, anew: Option<u64>, how: Reopened) {
        let back = || self.decisions.get().is_some_and(|d| d.answer_back(id, set, why, anew, how));
        let there = back();
        self.publish();
        if !there {
            back();
        }
        self.event("update", set, id);
    }

    /// The answers that wait for their session's turn to end, as the state
    /// and the phone have them, oldest first. Each can be taken back.
    pub fn waiting_answers(&self) -> Vec<Value> {
        let mut all: Vec<(String, Reply)> = self.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.iter().map(|(a, r)| (a.clone(), r.clone())).collect();
        all.sort_by_key(|(_, r)| r.at_ms);
        all.iter()
            .map(|(a, r)| {
                json!({
                    "question": r.set, "decision": self.decisions.get().and_then(|d| d.answered_by(&r.set)), "session": a, "name": r.name,
                    "space": r.card.as_ref().and_then(|c| c.space.clone()), "title": r.asked, "answer": r.text, "own": r.own, "at_ms": r.at_ms,
                })
            })
            .collect()
    }

    /// Which decision each of them answers is known now: the state has them so.
    pub fn refresh_waiting(&self) {
        let waiting = self.waiting_answers();
        if self.shared.with(|s| s.answers_waiting != waiting) {
            self.shared.update(|s| s.answers_waiting = waiting);
        }
    }

    /// `set` is the user's after `wait` ms, unless it is decided by then.
    fn left_to_the_user(&self, set: &QuestionSet, wait: u64) {
        self.left_undecided(set, wait);
    }

    /// How long whoever is asked about `set` first has to say something.
    fn word_ms(&self, set: &QuestionSet) -> u64 {
        match set.kind.as_str() {
            "text" if !set.asks_tower.is_empty() => self.waits.tower_ms,
            "text" => self.waits.brain_ms,
            _ => DIALOG_MS,
        }
    }

    /// Reads a session's dialog again (after an answer, or a new status line).
    pub fn refresh(&self, address: &str) -> Option<QuestionSet> {
        let shown = (self.looks)(address);
        {
            // Herdr said nothing, or a question nobody answered can't be read at the moment (its card
            // goes): the radar's next round looks at it again.
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let again = match &shown {
                Shown::Unknown(_) => true,
                Shown::Unread(_) => i.sets.iter().any(|s| s.session == address && s.kind != "text" && !s.state.answered_here()),
                _ => false,
            };
            if again {
                i.look_again.insert(address.to_string());
                i.msgs.remove(address);
            } else {
                i.look_again.remove(address);
            }
        }
        match shown {
            Shown::Dialog(set) => {
                // (It couldn't be read before, and had a card for that: one prompt is one card.)
                if let Some(d) = self.decisions.get() {
                    d.blocked_is_read(address);
                }
                Some(self.upsert(*set))
            }
            Shown::Unknown(e) => {
                eprintln!("[questions] {address}: Herdr doesn't say what it shows ({e}); looking again in a moment");
                None
            }
            Shown::Nothing | Shown::Unread(_) => {
                let had = self.list().iter().any(|s| s.session == address && s.kind != "text");
                let blocked = if let Shown::Unread(t) = shown { Some(t) } else { None };
                // Still blocked, on a screen it can't read now: not answered, only out of sight.
                let still = blocked.is_some();
                // What its status can't say, its screen may: an expired login, Claude's first-run
                // question (may it trust its folder?), or a side question's panel, which needs nobody.
                let screen = if still { super::aside::screen_of(address) } else { None };
                self.close_where(address, |s| s.kind != "text", |s| if still && !s.state.answered_here() { CloseWhy::Unread } else { over_why(s, false) }, true);
                if !had && let Some(t) = blocked {
                    self.cant_read(address, &t, screen.as_deref());
                }
                None
            }
        }
    }

    /// `t` is blocked on something the tower can't read, `screen` is all it
    /// shows (None: that can't be read either): a decision of its own (on the
    /// orb's count, in the queue, with Herdr one tap away), told as the plain
    /// notice was: once at a quiet level. Not when there is nothing for the
    /// user to look at.
    fn cant_read(&self, address: &str, t: &Value, screen: Option<&str>) {
        // (Its usage limit's screen: the failover moves it.)
        if super::watch::left_alone(t) || super::failover::at_limit(address) || super::aside::needs_nobody(address, screen) {
            return;
        }
        let screen = screen.unwrap_or_default();
        let name = hc::spoken_name(t);
        let (mut notice, mut title) = read_blocked(&name, &t["status"], screen, || super::reviews::account_of_terminal(t));
        let asks = trust_prompt(screen, folder_of(t));
        let ours = if asks == Some(Trust::Answer) { trust_ours(address, &name, screen, folder_of(t)) } else { Ours::Users };
        match asks {
            Some(_) if ours == Ours::Answered => return,
            // Somebody else is at its terminal: the radar's next round looks at it again.
            Some(_) if ours == Ours::Later => {
                let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                i.look_again.insert(address.to_string());
                i.msgs.remove(address);
                return;
            }
            Some(_) => {
                title = trust_line(folder_of(t));
                notice = said_by(&name, &title);
            }
            None => {}
        }
        if behind_a_line(screen) {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).hidden.insert(address.to_string());
        }
        let told = match self.decisions.get() {
            Some(d) => {
                let who = crate::decisions::Who::new(address, &name);
                d.blocked(crate::spaces::space_of(t), who, &title)
            }
            None => true,
        };
        if told {
            self.tell(address, &notice);
        }
    }

    /// A session finished a turn (`working` to idle or done): if its last
    /// message waits for the user to do something (merge, approve, test,
    /// decide), it needs them as a blocked session does (`waiting`); if it
    /// seems to ask something, a text question set, for the brain to read.
    /// `reported`: sessions whose watch's report told the brain of their
    /// wait (it says it then); looked at once the turn's message is in.
    pub fn finished(&self, address: &str, t: &Value, reported: Arc<Mutex<std::collections::HashSet<String>>>) {
        if super::watch::left_alone(t) {
            return;
        }
        // A PR's reviewer (`reviews`): it talks to the PR's owner itself, and
        // what it can't agree on comes to the user as the review's own
        // decision. Its turn's end opens no PR, card or question.
        if super::reviews::is_reviewer(address) || super::reviews::labelled_reviewer(t) {
            return;
        }
        let (me, address, t) = (self.clone(), address.to_string(), t.clone());
        let ended_ms = crate::history::now_ms();
        std::thread::spawn(move || {
            let Some(message) = turn_message(&address, &t, ended_ms) else {
                eprintln!("[questions] {address}: its turn's last message couldn't be read");
                return;
            };
            // A turn the user started in its own terminal: the user is in that conversation.
            let own = super::typed::users_turn(&address);
            // One a tower's instruction started: that tower is in it, and what it asks is its to answer first.
            let tower = if own { None } else { me.asked_first(&address, &message) };
            let was = crate::history::jobs(&crate::history::load()).into_iter().find(|j| j.session == address).map(|j| j.title).unwrap_or_default();
            let watched = reported.lock().unwrap_or_else(|e| e.into_inner()).contains(&address);
            let (name, space) = (hc::spoken_name(&t), crate::spaces::space_of(&t));
            // Its last step was a command Claude Code refused by itself: a card says so, and it is the
            // user's, whoever gave the session its work (that nobody answered in time is why it stopped).
            let waits = questions::waits_for_user(&message).is_some();
            let context = me.after_refusal(&address, &name, space.clone(), &t, &message, waits, was.clone(), watched, own);
            let tower = tower.filter(|_| context == was);
            let end = TurnEnd {
                own,
                tower,
                context,
                watched,
                name,
                space,
                created_ms: hc::created_ms(&t),
                turn: turn_transcript(&address, &t),
                message,
                address,
            };
            me.ended(end, crate::prs::daemon());
        });
    }

    /// What a turn's end comes to (`finished`), with the tower's PRs (`store`).
    fn ended(&self, end: TurnEnd, store: Option<&crate::prs::Prs>) {
        let TurnEnd { address, name, space, message, turn, context, created_ms, watched, own, tower } = end;
        let waits = questions::waits_for_user(&message);
        // A merge on hold whose PR it names: the session posted something new about it.
        if let Some(d) = self.decisions.get() {
            d.posted(space.as_deref(), &address, &name, &message);
        }
        // It only says it is ready: that hands the user nothing.
        let ready = questions::ready_only(&message);
        // PRs it opened (or ends on): chips in the chat, waiting for the user's merge.
        let mut found = crate::prs::links(&format!("{message}\n{turn}"));
        // Its wait asks for a merge of a PR it names only by number ("My PR #1398 is still waiting for
        // your merge"): that PR's merge card is what the user acts on, never a second card (13 Nov: six).
        let asks_merge = waits.as_deref().filter(|_| !ready).is_some_and(|r| r.to_lowercase().contains("merg"));
        let by_number = match (asks_merge, store) {
            (true, Some(store)) => crate::prs::named_in(&store.list(), waits.as_deref().unwrap_or(""), &address, space.as_deref()),
            _ => vec![],
        };
        // PRs it opened that the tower found while this turn went on (`owners::Sweep`): its turn ends on them.
        let mid_turn = store.map(|s| s.take_mid_turn(&address)).unwrap_or_default();
        for pr in by_number.into_iter().chain(mid_turn) {
            if !found.contains(&pr) {
                found.push(pr);
            }
        }
        // It waits for a yes to a dev deploy, or for the deploy label on its PR into dev: the tower's
        // own yes (the PR's merge, when it waits for that too, has its card from its chip).
        if let Some(request) = waits.as_deref().filter(|_| !ready && !own && self.policy() != "ask-everything") {
            let mut set = questions::wait_set(&address, &name, &message, request, &context);
            set.space = space.clone();
            if crate::deploys::asked(&set).is_some() {
                if !found.is_empty()
                    && let Some(store) = store
                {
                    store.mentioned(&found, &address, &name, space.as_deref(), true);
                }
                if let Some(crate::deploys::Read::Yes(_)) = self.deploy_read(&set) {
                    set.at_ms = crate::history::now_ms();
                    set.created_ms = created_ms;
                    self.deploy_wait(set);
                    return;
                }
            }
        }
        let (mut waits, mut maybe) = (waits, None);
        if !found.is_empty()
            && let Some(store) = store
        {
            let open = store.mentioned(&found, &address, &name, space.as_deref(), true);
            // Its wait is the merge (or it just ended on the PR): the chip is what the user acts on.
            let on_merge = waits.as_deref().filter(|_| !ready).is_none_or(|r| r.to_lowercase().contains("merg"));
            if !open.is_empty() && on_merge {
                // One merge decision per repo and space: said when it first appears.
                let tells = match self.decisions.get() {
                    Some(d) => d.tells_merge(&open, !watched),
                    None => !watched,
                };
                if tells {
                    self.tell(&address, &pr_line(&name, &open));
                }
                match beside_merges(&message, waits.as_deref().filter(|_| !ready), &open) {
                    Beside::Nothing => return,
                    // (The merge is asked on its card: what the brain reads is the whole message.)
                    Beside::Question => waits = None,
                    Beside::Maybe(r) => (waits, maybe) = (None, Some(r)),
                }
            }
        }
        // Idle is not blocked: no card, no alert, no decision.
        if idle_ready(&address, &message) {
            eprintln!("[questions] {address} ({name}) is ready: it only says it waits for instructions, and nothing was asked of it");
            self.shared.record(&address, &format!("{name} is ready"), "ready");
            return;
        }
        if let Some(request) = waits {
            // What the brain raised about this session already is what it waits for: that card, not a second one.
            if !own && let Some(id) = self.decisions.get().and_then(|d| d.waits_on_raised(&address)) {
                eprintln!("[questions] {address} ({name}) waits for the user, on {id} (raised already): {request}");
                let (a, r) = (address.clone(), request.clone());
                crate::history::later(move || crate::history::job_follow(&a, crate::history::JobState::Blocked, &r));
                return;
            }
            if let Some(tower) = tower {
                let mut set = questions::wait_set(&address, &name, &message, &request, &context);
                (set.at_ms, set.created_ms, set.space) = (self.clock.now(), created_ms, space);
                self.put_to(set, &tower);
                return;
            }
            self.waiting_in(space, &address, &name, created_ms, &message, &request, &context, watched, own);
            return;
        }
        let read = match maybe {
            Some(r) => Some(questions::doubt_set(&address, &name, &message, &r, &context)),
            None => questions::turn_question(&address, &name, &message, &context),
        };
        let Some(mut set) = read else { return };
        set.at_ms = self.clock.now();
        set.created_ms = created_ms;
        set.space = space;
        match tower {
            Some(tower) => self.put_to(set, &tower),
            None => self.asked_after(set, own),
        };
    }

    /// The tower that is asked first what `session` asks at the end of its
    /// turn (`message`): the one whose instruction it works on. None: the
    /// user spoke there, or nobody knows whose word it works on; it asks
    /// something that is the user's whoever asked for the work
    /// (`questions::the_users`); or they decide everything themselves.
    pub fn asked_first(&self, session: &str, message: &str) -> Option<String> {
        let tower = super::sessions::registry().get(session).map(|s| s.works_for).filter(|t| !t.is_empty())?;
        (self.policy() != "ask-everything" && !questions::the_users(message)).then_some(tower)
    }

    /// A question or a wait at the end of a turn that `tower`'s instruction
    /// started: "your answer" there means that tower's, not the user's. It is
    /// put to that tower, as the quiet note any question is, with the end of
    /// the message whole; only what it passes on, or doesn't answer in ten
    /// minutes (`Waits::tower_ms`), is the user's.
    fn put_to(&self, mut set: QuestionSet, tower: &str) -> QuestionSet {
        set.state.decision = Decision::Deciding;
        set.reason = questions::ASKED_TOWER.into();
        set.asks_tower = tower.into();
        eprintln!("[questions] {} ({}) asks at the end of a turn {tower} started: that tower first: {}", set.session, set.name, set.title);
        self.upsert(set)
    }

    /// A question a session's message asks at the end of its turn: a card,
    /// for the brain to read (it recommends replies, and decides). `own`: the
    /// user typed that turn in the session's own terminal, so the question is
    /// theirs as it is: their card at once, no note to the brain, nothing said.
    fn asked_after(&self, mut set: QuestionSet, own: bool) -> QuestionSet {
        if own {
            let _ = card::apply(&mut set, &Ev::Decide { auto: false });
            set.reason = questions::TYPED_THERE.into();
            eprintln!("[questions] {} ({}) asks, at the end of a turn the user typed in its terminal: {}", set.session, set.name, set.title);
        }
        self.upsert(set)
    }

    /// A turn that ended waiting for a yes the tower gives itself (a dev
    /// deploy, the deploy label): its set is for the tower to decide, not the
    /// user's from the start, so `own_yes` answers it and nobody is told.
    fn deploy_wait(&self, mut set: QuestionSet) -> QuestionSet {
        set.state.decision = Decision::Deciding;
        set.reason = String::new();
        self.upsert(set)
    }

    /// A turn that ended waiting for the user to act: a card that goes
    /// straight to them (the brain can't merge or test for them, so it isn't
    /// asked to answer it), the session's open job blocked on it, and the
    /// request said in plain words: by the tower, unless a watch reports
    /// this turn to the brain (it says it then, naming the space). At a
    /// quiet level the tower says it itself either way, and once per
    /// decision: the same wait from another session of the space adds its
    /// session to the card and says nothing.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn waiting(&self, address: &str, name: &str, created_ms: Option<u64>, message: &str, request: &str, context: &str, watched: bool) -> Option<QuestionSet> {
        self.waiting_in(None, address, name, created_ms, message, request, context, watched, false)
    }

    /// `waiting`, for a session in `space`. `own`: the turn was the user's,
    /// typed in the session's terminal: its card is there, and nothing is said.
    #[allow(clippy::too_many_arguments)]
    fn waiting_in(&self, space: Option<String>, address: &str, name: &str, created_ms: Option<u64>, message: &str, request: &str, context: &str, watched: bool, own: bool) -> Option<QuestionSet> {
        let mut set = questions::wait_set(address, name, message, request, context);
        set.at_ms = self.clock.now();
        set.created_ms = created_ms;
        set.space = space;
        // A dev deploy the tower would say yes to, but for a migration or the user's word to wait: the card says so.
        if let Some(crate::deploys::Read::Held(why)) = self.deploy_read(&set) {
            set.reason = format!("{}: {why}", questions::WAITS);
        }
        // (Said once its card is there: `comes`.)
        set.coming = Some(questions::Coming { line: if own { String::new() } else { questions::wait_line(name, request) }, loud: !watched, until_ms: 0 });
        let known = self.get(&set.id).is_some();
        let set = self.upsert(set);
        if known {
            return None;
        }
        eprintln!("[questions] {address} ({name}) waits for the user: {request}");
        let (a, r) = (address.to_string(), request.to_string());
        crate::history::later(move || crate::history::job_follow(&a, crate::history::JobState::Blocked, &r));
        if own {
            eprintln!("[questions] {address} ({name}): the user typed that turn in its terminal; its wait isn't said");
        }
        Some(set)
    }

    /// A set read from the session: new, the same one again (it keeps its
    /// state), or another in its place (the old one closes: replaced when it
    /// is the same dialog read again). A set being answered isn't replaced:
    /// the answer reads the screen again when its keys are in.
    pub(super) fn upsert(&self, mut set: QuestionSet) -> QuestionSet {
        // The user's from the start, at the end of a turn: its card comes with its answers.
        let (mut before, mut left) = (None, None);
        if set.kind == "text" && set.state.decision == Decision::Escalated {
            set.coming.get_or_insert_default().until_ms = self.clock.now() + self.waits.own_ms;
            before = self.answers_before(&set);
        }
        // Its countdown is gone, and it stays: nothing takes it back any more.
        let mut stands = false;
        let (new, note, closed) = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(id) = i.own_id(&set) {
                set.id = id;
            }
            // Dismissed while the session still shows it: it stays away.
            if i.dismissed.iter().any(|(a, id)| *a == set.session && *id == set.id) {
                return set;
            }
            // Read before the user answered it in the terminal (a reader a step behind the
            // radar): that screen is gone, and its card doesn't come back.
            if set.kind != "text" && set.at_ms > 0 && i.there.iter().any(|x| x.set.session == set.session && x.set.id == set.id && set.at_ms <= x.closed_ms) {
                eprintln!("[questions] {} ({}): read before it was answered in its terminal; not shown again", set.id, set.session);
                return set;
            }
            let mut old = i.sets.iter().position(|s| s.session == set.session && (s.kind == "text") == (set.kind == "text"));
            let mut closed = None;
            i.asked += 1;
            set.asking = i.asked;
            // Another terminal at the address now: the old card went with its session.
            if let Some(k) = old
                && matches!((i.sets[k].created_ms, set.created_ms), (Some(a), Some(b)) if a != b)
            {
                let mut o = i.sets.remove(k);
                let _ = card::apply(&mut o, &Ev::Close(CloseWhy::SessionGone));
                i.noted.retain(|n| *n != o.id);
                i.remember(o.clone());
                closed = Some(o);
                old = None;
            }
            let new = match old {
                Some(k) if i.sets[k].id == set.id => {
                    // The same questions: keep what came for them, and where it stands.
                    let read = i.sets[k].at_ms;
                    i.came.entry(set.id.clone()).or_insert(read);
                    let o = &i.sets[k];
                    // (Read late, while its answer goes in already: no newer than that, `landed`.)
                    if i.going.iter().any(|g| g.is_typed_to(&set.id)) {
                        set.at_ms = o.at_ms;
                    }
                    set.recommendations = o.recommendations.clone();
                    // (Its questions as the brain put them: the answers are to these.)
                    if set.kind == "text" && has_answers(o) {
                        (set.title, set.tabs) = (o.title.clone(), o.tabs.clone());
                    }
                    set.asks_tower = o.asks_tower.clone();
                    set.passed_on = o.passed_on;
                    set.reason = o.reason.clone();
                    set.scores = o.scores.clone();
                    (set.first, set.asking) = (o.first.clone(), o.asking);
                    set.answered_with = o.answered_with.clone();
                    set.replaces = set.replaces.take().or_else(|| o.replaces.clone());
                    set.created_ms = set.created_ms.or(o.created_ms);
                    set.space = set.space.take().or_else(|| o.space.clone());
                    set.state = o.state.clone();
                    (set.coming, set.seen) = (o.coming.clone(), o.seen.clone());
                    if set.command.is_empty() {
                        (set.command, set.dir, set.held, set.own) = (o.command.clone(), o.dir.clone(), o.held.clone(), o.own.clone());
                    }
                    questions::keep_ticks(&mut set, o);
                    set.reason = questions::reason_now(&set, &set.reason);
                    (set.does, set.reading) = (o.does.clone(), o.reading);
                    // What a tab was answered with stays known after the screen stops showing it.
                    for (t, was) in set.tabs.iter_mut().zip(&o.tabs) {
                        if t.answered && t.answer.is_empty() && was.answered {
                            t.answer = was.answer.clone();
                        }
                    }
                    card::sync(&mut set);
                    stands = set.state == card::SetState::default() && questions::withdraws_ms(&set).is_none() && questions::passes(o).is_some();
                    i.sets[k] = set.clone();
                    false
                }
                Some(k) => {
                    let old = i.sets[k].clone();
                    let redrawn = questions::redrawn(&old, &set);
                    let why = if redrawn { CloseWhy::Replaced { by: set.id.clone() } } else { over_why(&old, false) };
                    let mut over = old.clone();
                    if let Err(e) = card::apply(&mut over, &Ev::Close(why)) {
                        eprintln!("[questions] {} reads {} now, but {} stays until its answer is in ({e})", set.session, set.id, old.id);
                        return old;
                    }
                    if redrawn {
                        // The same dialog read again: its card carries on (the user
                        // decides it still), with what was recommended for the
                        // questions that didn't change.
                        set.replaces = Some(old.id.clone());
                        set.space = set.space.take().or_else(|| old.space.clone());
                        if old.state.decision == Decision::Escalated {
                            set.state.decision = Decision::Escalated;
                            set.reason = questions::reason_now(&set, &old.reason);
                            set.scores = old.scores.clone();
                        }
                        // (Not when that was about a command that may be another's.)
                        set.recommendations = old.recommendations.as_ref().filter(|_| questions::same_command(&old, &set)).map(|recs| {
                            recs.iter().filter(|r| matches!((old.tabs.get(r.tab), set.tabs.get(r.tab)), (Some(a), Some(b)) if questions::same_tab(a, b))).cloned().collect()
                        });
                    }
                    if set.kind == "text" && set.state.decision == Decision::Escalated {
                        let mut coming = set.coming.take().or_else(|| old.coming.clone()).unwrap_or_default();
                        // The same thing asked at the end of another turn: its card, when it is up, keeps
                        // its answers, and one still to come waits no longer for that.
                        match &old.coming {
                            Some(c) if questions::turn_asks(&old) == questions::turn_asks(&set) => coming.until_ms = c.until_ms,
                            None if !has_answers(&set) => {
                                set.recommendations = same_answers(&old, &set);
                                // (Two questions the brain made of it: the answers are to both.)
                                if set.recommendations.is_some() && old.tabs.len() != set.tabs.len() {
                                    (set.title, set.tabs) = (old.title.clone(), old.tabs.clone());
                                }
                            }
                            _ => {}
                        }
                        if !has_answers(&set) {
                            (set.coming, set.recommendations) = (Some(coming), before);
                        }
                    }
                    card::sync(&mut set);
                    // Other questions now: the old ones may be told again if they come back.
                    i.sets[k] = set.clone();
                    i.noted.retain(|n| *n != old.id);
                    i.remember(over.clone());
                    left = if redrawn { None } else { i.left_on(&over.id) };
                    closed = Some(over);
                    true
                }
                None => {
                    if set.coming.is_some() && !has_answers(&set) {
                        set.recommendations = before;
                    }
                    card::sync(&mut set);
                    i.sets.push(set.clone());
                    true
                }
            };
            if new {
                let i = &mut *i;
                i.came.retain(|id, _| i.sets.iter().chain(&i.past).any(|s| s.id == *id));
                i.came.insert(set.id.clone(), crate::history::now_ms());
            }
            let note = new && !i.noted.contains(&set.id) && set.state.decision == Decision::Deciding;
            if note {
                i.noted.push(set.id.clone());
                if i.noted.len() > 200 {
                    i.noted.remove(0);
                }
            }
            (new, note, closed)
        };
        // Another dialog in place of one the tower didn't answer: that one was answered in its terminal.
        if let Some(c) = closed.as_ref().filter(|c| c.kind != "text" && c.state.phase == Phase::Closed { why: CloseWhy::Unblocked }) {
            let now = self.clock.now();
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).went_there(c, now, now);
            self.answered_there(vec![c.clone()]);
        }
        self.publish();
        self.event(if new { "open" } else { "update" }, Some(&set), &set.id);
        if let Some(c) = &closed {
            eprintln!("[questions] {} closed: {:?}", c.id, c.state.phase);
            self.event("closed", None, &c.id);
        }
        if let Some(g) = &left {
            self.newer_back(g, "it asks something else by now");
        }
        if stands {
            self.escalate_undecided(&set.id, withdrawn::STANDS);
            return self.get(&set.id).unwrap_or(set);
        }
        // The user's with nothing to tap (a wait, a question after their own turn): its answers first.
        if new && set.coming.is_some() {
            self.give_buttons(&set);
            set = self.get(&set.id).unwrap_or(set);
        }
        // Its dialog takes no answer from here: the user's at once, with all it asks.
        if set.state.decision == Decision::Deciding && questions::only_there(&set) {
            self.escalate(&set.id, questions::ONLY_THERE);
            return self.get(&set.id).unwrap_or(set);
        }
        // Not all of it can be read: the user's at once, with no recommendation (it would go by a part of it).
        if set.state.decision == Decision::Deciding && questions::unread(&set) {
            self.escalate(&set.id, questions::UNREAD);
            // (Written down, so that it can be seen how often that is.)
            (self.record)(crate::history::Entry {
                kind: "alert".into(),
                session: Some(set.session.clone()),
                name: Some(set.name.clone()).filter(|n| !n.is_empty()),
                space: set.space.clone(),
                status: Some("unread".into()),
                text: format!("Only a part of what {} asks to run could be read, so it went to you: {}", if set.name.is_empty() { &set.session } else { &set.name }, clip(set.title.trim(), 200)),
                record: true,
                ..Default::default()
            });
            return self.get(&set.id).unwrap_or(set);
        }
        // Claude's own memory or notes, the session's own PR: the tower's yes, nobody asked.
        // (Never to a turn that may ask nothing at all.)
        if note && !questions::in_doubt(&set) && self.own_yes(&set) {
            return self.get(&set.id).unwrap_or(set);
        }
        // Refused by itself once, and here it is again: the user's at once, with what it does as soon as that is read.
        if note && let Some(why) = self.refused_before(&set) {
            self.escalate(&set.id, &why);
            self.read_command(&set);
            return self.get(&set.id).unwrap_or(set);
        }
        // A command the rule finds nothing in is read before anybody is asked about it.
        let first = note && self.read_command(&set);
        // No word from the brain in time: a newly shown dialog goes to the user as it is; so does a
        // question at the end of a turn (the brain may be busy, out of usage, or restarting).
        if new && set.state.decision == Decision::Deciding {
            self.left_to_the_user(&set, self.word_ms(&set) + if first { READER_MS } else { 0 });
        }
        if note && !first {
            self.ask_brain(&set);
        }
        set
    }

    /// The brain recommends answers to a new set and decides, quietly.
    fn ask_brain(&self, set: &QuestionSet) {
        eprintln!("[questions] {} ({}) asks: {} ({} tab(s), id {})", set.session, set.kind, set.title, set.tabs.len(), set.id);
        let text = if set.kind == "text" { questions::text_note(set) } else { questions::brain_note(set) };
        // (What it may call this, so that the same thing asked twice has one name: `--asks`.)
        let names = self.standing.lock().unwrap_or_else(|e| e.into_inner()).0.names();
        let names = if names.is_empty() { String::new() } else { format!(" asks_names={}", json!(names)) };
        // (It is refused by itself when nobody answers: looked at as any other, and no card.)
        let passes = if self.passing(set).is_some() { " withdraws=yes" } else { "" };
        let text = format!("{text}{names}{passes} policy={}", self.policy());
        if !set.asks_tower.is_empty() {
            let (me, set) = (self.clone(), set.clone());
            std::thread::spawn(move || {
                if let Err(e) = (me.towers)(&set.asks_tower, &text) {
                    eprintln!("[questions] {}: {} can't take it: {e:#}", set.id, set.asks_tower);
                    me.escalate(&set.id, &after_all(&set, questions::NO_TOWER));
                }
            });
            return;
        }
        let brain = self.brain.clone();
        std::thread::spawn(move || brain(&text));
    }

    /// Has the shell command of `set` read (`crate::command`), in a thread of
    /// its own: what it does, for its card. Whether the rest waits for it:
    /// its shell lines hold nothing that is the user's, so when the reader
    /// finds nothing either, the tower says yes itself; else (or with no
    /// answer in time) the brain is asked, as for any other prompt.
    fn read_command(&self, set: &QuestionSet) -> bool {
        let Some((doubt, question, _)) = command_question(set) else { return false };
        if let Some(says) = self.reading_of(&question) {
            self.command_is(&set.id, Some(says));
            return false;
        }
        let first = doubt.is_none() && self.policy() != "ask-everything";
        if let Some(s) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).sets.iter_mut().find(|s| s.id == set.id) {
            s.reading = true;
        }
        if let Some(why) = &doubt {
            eprintln!("[questions] {} ({}): not the tower's own yes: {why}", set.session, set.id);
        }
        let (me, id, session) = (self.clone(), set.id.clone(), set.session.clone());
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let says = (me.reader)(&question).and_then(|r| crate::command::parse(&r));
            let took = started.elapsed().as_millis();
            match &says {
                Ok(s) if s.harmless() => eprintln!("[questions] {session} ({id}): its command read in {took} ms, nothing speaks against it"),
                Ok(s) => eprintln!("[questions] {session} ({id}): its command read in {took} ms: {}", s.against()),
                Err(e) => eprintln!("[questions] {session} ({id}): its command couldn't be read ({took} ms): {e:#}"),
            }
            let says = says.ok();
            if let Some(s) = &says {
                let mut r = me.readings.lock().unwrap_or_else(|e| e.into_inner());
                r.push((question, s.clone()));
                let over = r.len().saturating_sub(READINGS);
                r.drain(..over);
            }
            let Some(set) = me.command_is(&id, says) else { return };
            // Still nobody's: the tower's own yes, else the brain's to look at.
            if first && set.state == card::SetState::default() && !me.own_yes(&set) {
                me.ask_brain(&set);
            }
        });
        first
    }

    /// What the command of the set `id` does is known now (or can't be): its card says it. The set, while it is open.
    fn command_is(&self, id: &str, says: Option<crate::command::Says>) -> Option<QuestionSet> {
        let set = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let s = i.sets.iter_mut().find(|s| s.id == id)?;
            (s.reading, s.does) = (false, says);
            s.clone()
        };
        self.publish();
        self.event("update", Some(&set), id);
        Some(set)
    }

    fn reading_of(&self, question: &str) -> Option<crate::command::Says> {
        self.readings.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|(q, _)| q == question).map(|(_, s)| s.clone())
    }

    /// The tower's own yes to a shell command: all of it is known, the rule
    /// finds nothing in it that is the user's, and neither did its reader.
    /// Both looked at what it is now: its scripts are read from the disk again.
    fn command_yes(&self, set: &QuestionSet) -> Option<questions::RuleYes> {
        let (doubt, question, removes) = command_question(set)?;
        let says = self.reading_of(&question).filter(|s| doubt.is_none() && s.harmless())?;
        let tab = set.tabs.first().filter(|_| set.tabs.len() == 1)?;
        let yes = tab.options.iter().position(questions::plain_yes)?;
        let own = if removes.is_empty() { "" } else { ", deleting only temporary files of its own" };
        Some(questions::RuleYes { label: tab.options[yes].label.clone(), choice: json!(yes), why: format!("{COMMAND_YES}{own}: {}", says.summary) })
    }

    /// Closes a session's sets that `which` picks, each for the reason `why`
    /// gives. `over`: the session no longer shows them (answered, unblocked,
    /// gone), so the same questions asked again later are new ones (told to
    /// the brain again); without it (the user dismissed a dialog still up)
    /// they stay known.
    fn close_where(&self, address: &str, which: impl Fn(&QuestionSet) -> bool, why: impl Fn(&QuestionSet) -> CloseWhy, over: bool) {
        self.close_since(address, which, why, over, self.clock.now());
    }

    /// `close_where`, for what was last looked at `since`: a word about the
    /// session's prompt that came after that look still counts (`answered_there`).
    fn close_since(&self, address: &str, which: impl Fn(&QuestionSet) -> bool, why: impl Fn(&QuestionSet) -> CloseWhy, over: bool, since: u64) {
        let (gone, there) = self.take_out(address, which, why, over, since);
        // Their decisions close first, as answered there (the queue published next leaves them out).
        self.answered_there(there);
        if !gone.is_empty() {
            self.publish();
            for id in gone {
                self.event("closed", None, &id);
            }
        }
    }

    /// `close_since`, its first half: the ids that leave the list, and those
    /// the user answered in its terminal, which are kept as such (`There`) in
    /// the same step, so a word about them finds them here or there.
    fn take_out(&self, address: &str, which: impl Fn(&QuestionSet) -> bool, why: impl Fn(&QuestionSet) -> CloseWhy, over: bool, since: u64) -> (Vec<String>, Vec<QuestionSet>) {
        let (mut there, mut left): (Vec<QuestionSet>, Vec<landed::Going>) = (vec![], vec![]);
        let gone: Vec<String> = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now = self.clock.now();
            let ids: Vec<String> = i.sets.iter().filter(|s| s.session == address && which(s)).map(|s| s.id.clone()).collect();
            let dialog = i.sets.iter().any(|s| s.session == address && which(s) && s.kind != "text");
            // A dialog's status line is read again next time it blocks.
            if over && (dialog || !i.sets.iter().any(|s| s.session == address)) {
                i.msgs.remove(address);
            }
            let (closing, keep): (Vec<QuestionSet>, Vec<QuestionSet>) = std::mem::take(&mut i.sets).into_iter().partition(|s| s.session == address && which(s));
            i.sets = keep;
            for mut s in closing {
                let w = why(&s);
                // The session went on without the tower: the user answered it in its own terminal.
                let answered_there = matches!(w, CloseWhy::Unblocked | CloseWhy::AnsweredElsewhere);
                // Closing never fails but for a re-read while typing, which isn't closed here.
                let _ = card::apply(&mut s, &Ev::Close(w));
                if answered_there {
                    i.went_there(&s, now, since);
                    there.push(s.clone());
                }
                if s.state.phase == (Phase::Closed { why: CloseWhy::SessionGone }) {
                    left.extend(i.left_on(&s.id));
                }
                i.remember(s);
            }
            if over {
                i.noted.retain(|n| !ids.contains(n));
                // Its dialogs are over: dismissed ones may come back as new.
                if dialog || !i.sets.iter().any(|s| s.session == address && s.kind != "text") {
                    let dismissed: Vec<String> = i.dismissed.iter().filter(|(a, _)| a == address).map(|(_, id)| id.clone()).collect();
                    i.noted.retain(|n| !dismissed.contains(n));
                    i.dismissed.retain(|(a, _)| a != address);
                    for p in i.past.iter_mut().filter(|p| dismissed.contains(&p.id) && p.state.phase == Phase::Dismissed) {
                        let _ = card::apply(p, &Ev::Close(CloseWhy::Unblocked));
                    }
                }
            }
            ids
        };
        left.iter().for_each(|g| self.newer_back(g, ENDED));
        (gone, there)
    }

    /// Sets the session stopped showing without the tower answering them:
    /// the user answered them in the session's own terminal. The decision
    /// each stood in closes now, as answered (the Mac's windows and the phone
    /// lose its card with the next state), nothing is said, and a line in the
    /// record follows in a moment with what was chosen: what the screen shows
    /// for a dialog, the words the user typed for a text question. (They are
    /// in `Inner::there` already, `went_there`.)
    fn answered_there(&self, sets: Vec<QuestionSet>) {
        for set in sets {
            let decided = self.decisions.get().map(|d| d.answered_in_terminal(&set.id)).unwrap_or_default();
            let (decision, over) = match decided.first() {
                Some((id, over)) => (Some(id.clone()), *over),
                None => (None, false),
            };
            if let Some(x) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).there.iter_mut().rev().find(|x| x.set.id == set.id) {
                (x.decision, x.over) = (decision, over);
            }
            eprintln!("[questions] {} ({}): its session went on without the tower: answered in its terminal", set.id, set.session);
            self.record_there_later(&set.id);
        }
    }

    /// A PR was merged: the open questions of its space's sessions that are
    /// about it (`about_pr`: each question names `#<n>` or its link: "Close
    /// release PR #786 into main, or leave it open?") are settled, and their
    /// decisions with them. Any other open decision stays as it is.
    pub fn settled_by_merge(&self, pr: &crate::prs::Pr, by: &str) -> Vec<String> {
        let what = format!("PR #{} was merged{}", pr.number, if by == "github" { " on GitHub" } else { "" });
        let about: Vec<(String, String)> = {
            let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.sets
                .iter()
                .filter(|s| s.session == pr.session || (pr.space.is_some() && s.space == pr.space))
                // ("Once #12 is in, please merge dev into main" waits all the more now.)
                .filter(|s| !(questions::is_wait(&s.reason) && crate::decisions::branch_into_branch(&wait_words(s))))
                .filter(|s| about_pr(s, &pr.repo, pr.number) || (s.status != "answered" && merge_wait(s, &pr.repo, pr.number, &pr.base)))
                .map(|s| (s.session.clone(), s.id.clone()))
                .collect()
        };
        for (session, id) in &about {
            self.settle(session, id, &what);
        }
        about.into_iter().map(|(_, id)| id).collect()
    }

    /// A "waits for you" set that asks the user to merge a PR which has its
    /// merge card now goes into that card: the merge is asked there, once (a
    /// turn ended "nothing else until #1549 is merged" before the merge card
    /// for #1549 was made, and both stood in the queue). The sets settled.
    pub fn fold_waits_into_merges(&self) -> Vec<String> {
        let Some(d) = self.decisions.get() else { return vec![] };
        let merges = d.open_merges();
        if merges.is_empty() {
            return vec![];
        }
        let fold: Vec<(String, String, String)> = {
            let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.sets
                .iter()
                .filter(|s| questions::is_wait(&s.reason) && s.status != "answered")
                .filter_map(|s| {
                    let space = |m: &Option<String>| m.as_deref().map(str::to_lowercase) == s.space.as_deref().map(str::to_lowercase);
                    let (id, ..) = merges.iter().find(|(_, sp, prs)| space(sp) && prs.iter().any(|(repo, n, base)| merge_wait(s, repo, *n, base)))?;
                    Some((s.session.clone(), s.id.clone(), id.clone()))
                })
                .collect()
        };
        for (session, id, card) in &fold {
            self.settle(session, id, &format!("in the merge card {card}"));
        }
        fold.into_iter().map(|(_, id, _)| id).collect()
    }

    /// A set settled outside its dialog (`what` settled it): closed, and the
    /// decision it stood in answered with `what`.
    fn settle(&self, session: &str, id: &str, what: &str) {
        // The decision first: closing the set would close it with no answer.
        if let Some(d) = self.decisions.get() {
            d.settled(id, what);
        }
        let left = self.inner.lock().unwrap_or_else(|e| e.into_inner()).left_on(id);
        let w = what.to_string();
        self.close_where(session, |s| s.id == id, move |_| CloseWhy::Settled { what: w.clone() }, true);
        if let Some(g) = &left {
            self.newer_back(g, &format!("its question is over ({what})"));
        }
        eprintln!("[questions] {id} ({session}): {what}: settled");
    }

    /// A brain passed `message` on to `session` (`tower queue`) after the
    /// user spoke to it (`users`: their words, at `users_ms`). A question the
    /// session asked at the end of its turn before that, which is the user's
    /// (it stands in a decision), is the user's answer relayed when the
    /// message answers it (`relays`: one headless call): settled with it,
    /// and its decision answered. One asked after the user spoke, a dialog,
    /// a question the tower answers itself, or a message about something
    /// else stays open, as one the tower types for itself (a note, a message
    /// from another session) always does. The sets settled.
    pub fn relayed(&self, session: &str, users: &str, users_ms: u64, message: &str) -> Vec<String> {
        let theirs = |s: &QuestionSet| self.decisions.get().is_some_and(|d| !d.for_question(&s.id).is_empty());
        let sets: Vec<QuestionSet> = self.list().into_iter().filter(|s| s.session == session && s.kind == "text" && s.at_ms <= users_ms && theirs(s)).collect();
        let mut out = vec![];
        for s in sets {
            let asked: Vec<&str> = s.tabs.iter().map(|t| t.question.trim()).filter(|q| !q.is_empty()).collect();
            let question = format!("{}\n\n(The end of its message:) {}", if asked.is_empty() { s.title.clone() } else { asked.join("\n") }, s.detail);
            match (self.relays)(&s.name, &question, users, message) {
                Ok(true) => {
                    // Answered some other way while the model was asked (the card, the terminal): nothing more to do.
                    if self.get(&s.id).is_none() {
                        eprintln!("[questions] {} ({session}): the tower passed on the user's answer, but it was over already", s.id);
                        continue;
                    }
                    let what = format!("answered through the tower: {}", clip(message.trim(), 200));
                    self.passed_on(&s, &what);
                    out.push(s.id.clone());
                }
                Ok(false) => eprintln!("[questions] {} ({session}): what the tower passed on doesn't answer it: it stays open", s.id),
                Err(e) => eprintln!("[questions] {} ({session}): couldn't tell whether what the tower passed on answers it ({e:#}): it stays open", s.id),
            }
        }
        out
    }

    /// What was typed into its session answers `s` (`what`): settled, and its decision with it.
    fn passed_on(&self, s: &QuestionSet, what: &str) {
        // Its session leaves its decision (over when nobody else asks the same), answered with it.
        let left = self.decisions.get().map(|d| d.passed_on(&s.id, what)).unwrap_or_default();
        self.close_where(&s.session, |x| x.id == s.id, |_| CloseWhy::Settled { what: what.to_string() }, true);
        let cards: Vec<String> = left.iter().map(|(d, over)| format!("{d}{}", if *over { " (over)" } else { " (others still wait)" })).collect();
        eprintln!("[questions] {} ({}): {what}: settled; its card: {}", s.id, s.session, if cards.is_empty() { "none".to_string() } else { cards.join(", ") });
    }

    /// The user did nothing yet with the card `set` stands in (`Decision::touched`).
    fn untouched(&self, set: &QuestionSet) -> bool {
        !self.users_by_now(set) && self.decisions.get().is_none_or(|d| d.for_question(&set.id).iter().filter_map(|c| d.get(c)).all(|c| !c.touched()))
    }

    /// `tower` gave `session` another instruction (`message`, `tower queue`):
    /// what the session had asked that tower at the end of its turn is
    /// answered by it, when the message answers it (`relays`: one headless
    /// call). Also when the card came up because the tower took longer than
    /// it had: it was never the user's question. One the tower passed on is
    /// theirs, and any other message leaves it open. The sets settled.
    pub fn told_by_tower(&self, tower: &str, session: &str, message: &str) -> Vec<String> {
        let sets: Vec<QuestionSet> = self.list().into_iter().filter(|s| s.session == session && self.is_put_to(s, tower)).collect();
        sets.iter().filter(|s| self.answered_with(s, tower, message) == Some(true)).map(|s| s.id.clone()).collect()
    }

    /// `s` is `tower`'s to answer still.
    fn is_put_to(&self, s: &QuestionSet, tower: &str) -> bool {
        s.asks_tower == tower && s.state.phase == Phase::Open && (s.state.decision == Decision::Deciding && !self.users_by_now(s) || late(s) && self.untouched(s))
    }

    /// `told_by_tower`, for the question `s`. None: nobody could read whether that answers it.
    fn answered_with(&self, s: &QuestionSet, tower: &str, message: &str) -> Option<bool> {
        let (id, session) = (&s.id, &s.session);
        match (self.relays)(&s.name, &format!("{}\n\n(The end of its message:) {}", s.title, s.detail), "", message) {
            // (Passed on, or answered by the user, while the model was asked: theirs.)
            Ok(true) if self.get(id).is_some_and(|now| self.is_put_to(&now, tower)) => {
                self.passed_on(s, &format!("answered by the tower that gave it the work: {}", clip(message.trim(), 200)));
                return Some(true);
            }
            Ok(true) => eprintln!("[questions] {id} ({session}): {tower} answered it, but it was over (or the user's) already"),
            Ok(false) => eprintln!("[questions] {id} ({session}): what {tower} wrote doesn't answer it: it stays open"),
            Err(e) => {
                eprintln!("[questions] {id} ({session}): couldn't tell whether what {tower} wrote answers it ({e:#}): it stays open");
                return None;
            }
        }
        Some(false)
    }

    /// The last run may have stopped before it was read whether what a tower
    /// wrote to a session (`wrote`, by the queue's file) answers the question
    /// `id`, which was put to that tower: read again. When nobody can say, its
    /// card says that it may be answered. `wait`: how long the question still
    /// has after that, when it is nobody's yet.
    fn read_again(&self, id: &str, wrote: &[String], wait: u64) {
        let open = || self.get(id).filter(|s| self.is_put_to(s, &s.asks_tower));
        for message in wrote {
            let Some(s) = open() else { break };
            if self.answered_with(&s, &s.asks_tower, message).is_some() {
                continue;
            }
            let Some(s) = open() else { break };
            if s.state.decision == Decision::Deciding {
                self.escalate(id, &after_all(&s, "a tower wrote there, which may have answered it"));
            }
            // (Its answers may be read first: it comes with them.)
            while self.get(id).is_some_and(|s| s.coming.is_some()) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if let Some(s) = self.get(id) {
                let said = crate::gist::cut_at_word(&message.split_whitespace().collect::<Vec<_>>().join(" "), 160);
                self.shown_again(id, Some(&s), &format!("It may be answered already, a tower wrote there. Look there before you answer: \"{said}\""), None, Reopened::AsItWas);
            }
        }
        if let Some(s) = self.get(id).filter(|s| s.state.phase == Phase::Open && s.state.decision == Decision::Deciding) {
            self.left_to_the_user(&s, wait);
        }
    }

    fn there(&self, id: &str) -> Option<There> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).there.iter().rev().find(|x| x.set.id == id).cloned()
    }

    /// The record line of a set answered in its terminal, once what was
    /// chosen is known (or waited for long enough).
    fn record_there_later(&self, id: &str) {
        let (me, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            let Some(x) = me.there(&id) else { return };
            if me.withdrew(&x) {
                return;
            }
            let chosen = if x.set.kind == "text" {
                // The words come with the prompt hook, which may be a moment behind the radar.
                let until = me.clock.now() + me.waits.words_ms;
                loop {
                    match me.there(&id) {
                        Some(x) if x.words.is_some() || x.not_users => break x.words,
                        None => return,
                        Some(_) if me.clock.now() >= until => break None,
                        Some(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                    }
                }
            } else {
                // What was chosen, once the screen has moved on.
                std::thread::sleep(std::time::Duration::from_millis(me.waits.screen_ms));
                (me.screen)(&x.set.session).and_then(|s| questions::chosen_on_screen(&x.set, &s))
            };
            me.record_there(&id, chosen);
        });
    }

    /// Writes the line of a set answered in its terminal (once): "Answered
    /// in <space › session>: <what was chosen>", or "Answered in its
    /// terminal" when nothing shows what. A text question whose session the
    /// tower (or another terminal) gave its next prompt wasn't answered by
    /// the user: its decision gets the plain line any other gets.
    fn record_there(&self, id: &str, chosen: Option<String>) {
        let x = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(x) = i.there.iter_mut().rev().find(|x| x.set.id == id) else { return };
            if x.recorded {
                return;
            }
            x.recorded = true;
            x.clone()
        };
        let set = &x.set;
        let decisions = self.decisions.get();
        let towers = x.not_users || (set.kind == "text" && x.words.is_none() && super::typed::typed_lately(&set.session, 20_000));
        if towers {
            eprintln!("[questions] {id}: its session was given its next prompt by the tower, not answered by the user");
            if let (Some(d), true, Some(ds)) = (&x.decision, x.over, decisions) {
                ds.record_closed(d);
            }
            return;
        }
        let name = if set.name.is_empty() { set.session.clone() } else { set.name.clone() };
        let place = crate::names::shown(set.space.as_deref(), &name);
        let chosen = chosen.map(|c| c.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|c| !c.is_empty()).map(|c| clip(&c, 300));
        let how = match &chosen {
            Some(c) => format!("Answered in {place}: {c}"),
            None => "Answered in its terminal".to_string(),
        };
        if let (Some(d), Some(ds)) = (&x.decision, decisions) {
            ds.note_answer(d, &match &chosen {
                Some(c) => format!("in its terminal: {c}"),
                None => "in its terminal".to_string(),
            });
        }
        let asked = if set.title.trim().is_empty() { set.tabs.first().map(|t| t.question.clone()).unwrap_or_default() } else { set.title.clone() };
        eprintln!("[questions] {id}: {how}");
        (self.record)(crate::history::Entry {
            kind: "decision".into(),
            id: Some(x.decision.clone().unwrap_or_else(|| set.id.clone())),
            session: Some(set.session.clone()),
            name: Some(set.name.clone()).filter(|n| !n.is_empty()),
            space: set.space.clone(),
            status: Some("answered".into()),
            why: Some(set.reason.clone()).filter(|w| !w.is_empty()),
            source: Some(format!("terminal:{}", set.session)),
            text: if asked.trim().is_empty() { how } else { format!("{} -> {how}", clip(asked.trim(), 200)) },
            record: true,
            ..Default::default()
        });
    }

    /// What the session at `address` has open to ask the user at the end of its turn (nothing: empty).
    pub fn asks_now(&self, address: &str) -> String {
        self.list().iter().find(|s| s.session == address && s.kind == "text").map(asked_line).unwrap_or_default()
    }

    /// The answer `r`, held for `address`, is not sent: the user answered in its terminal. Written down.
    fn answered_in_its_terminal(&self, address: &str, r: &Reply) {
        eprintln!("[questions] {address}: the waiting reply to {} is not sent: the user answered in the terminal", r.set);
        (self.record)(crate::history::Entry {
            kind: "queue".into(),
            session: Some(address.to_string()),
            name: Some(r.name.clone()).filter(|n| !n.is_empty()),
            space: self.past(&r.set).or_else(|| self.get(&r.set)).and_then(|s| s.space),
            status: Some("not-sent".into()),
            text: format!("Not sent: you answered it in the terminal (the reply was \"{}\")", clip(r.text.trim(), 200)),
            record: true,
            ..Default::default()
        });
    }

    /// The user typed `words` into the session's own terminal (its prompt
    /// hook said so, and nothing the tower typed): a question the session
    /// asked at the end of its turn is answered with them; and a reply the
    /// tower held for it (the user's answer on the card, waiting for the
    /// session's turn to end) is never typed when these words answer the
    /// same (`covers`: the same answer, or another one), written down, not
    /// said. Words about something else leave the held reply to go as it
    /// would. True when it was an answer, not new work.
    pub fn typed_there(&self, address: &str, words: &str, at_ms: u64) -> bool {
        let words = words.trim().to_string();
        let mut answered = false;
        {
            // The user's prompt is the one it works on now.
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.went_on.remove(address);
            i.not_users.remove(address);
        }
        // The reply the tower held: moot if these words answer it too.
        let waiting = self.inner.lock().unwrap_or_else(|e| e.into_inner()).on_its_way(address);
        let moot = waiting.as_ref().is_some_and(|r| {
            let same = super::typed::words(&words) == super::typed::words(&r.text);
            same || (self.covers)(&r.name, &words, &r.text).unwrap_or_else(|e| {
                eprintln!("[questions] {address}: couldn't tell whether what the user typed answers {} ({e:#}): its reply still goes", r.set);
                false
            })
        });
        if let Some(r) = waiting.as_ref().filter(|_| !moot) {
            eprintln!("[questions] {address}: what the user typed there is something else: the waiting reply to {} still goes", r.set);
        }
        // Still the same reply (none came or went meanwhile): out.
        let held = waiting.filter(|_| moot).and_then(|w| {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if i.replies.get(address).is_some_and(|r| r.set == w.set && r.at_ms == w.at_ms) {
                return i.replies.remove(address);
            }
            // (Being typed this moment: should not a key of it go, it waits no longer.)
            answered |= i.is_moot(address, &w);
            None
        });
        if let Some(r) = held {
            self.save();
            self.refresh_waiting();
            self.answered_in_its_terminal(address, &r);
            answered = true;
        }
        // Its question, still open: these words answer it.
        let open = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let open: Vec<String> = i.sets.iter().filter(|s| s.session == address && s.kind == "text").map(|s| s.id.clone()).collect();
            if !open.is_empty() {
                i.typed_words.insert(address.to_string(), (words.clone(), at_ms));
            }
            open
        };
        if !open.is_empty() {
            if let Some(d) = self.decisions.get() {
                open.iter().for_each(|set| d.typed_there_too(set, &words));
            }
            self.close_where(address, |s| s.kind == "text", |_| CloseWhy::Unblocked, true);
            return true;
        }
        // Or the one the radar closed a moment ago, as the session started on them.
        let now = crate::history::now_ms();
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = i
            .there
            .iter_mut()
            .rev()
            .find(|x| x.set.session == address && x.set.kind == "text" && !x.recorded && x.words.is_none() && now.saturating_sub(x.closed_ms) < THERE_KEEP_MS)
        {
            x.words = Some(words);
            x.not_users = false;
            answered = true;
        }
        answered
    }

    /// The session's next prompt was the tower's (or another terminal's, or
    /// its own), at turn count `turn`: a question it asked at the end of its
    /// turn stays open while it works on it (`went_on`), and one the radar
    /// closed a moment ago was not the user's to have answered there.
    pub fn typed_by_tower(&self, address: &str, turn: Option<u64>) {
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // (Its time once it has the lock: a look before that couldn't see it, and is older.)
        let now = self.clock.now();
        i.not_users.insert(address.to_string(), (now, turn));
        if matches!(i.went_on.get(address), Some(WentOn::Waiting(_))) {
            i.went_on.insert(address.to_string(), WentOn::Kept);
            eprintln!("[questions] {address} works on a prompt that isn't the user's: its question stays open");
        }
        for x in i.there.iter_mut().filter(|x| x.set.session == address && x.set.kind == "text" && !x.recorded && x.words.is_none() && now.saturating_sub(x.closed_ms) < THERE_KEEP_MS) {
            x.not_users = true;
        }
    }

    /// The open set `id` asks something else than the sets `shown` did (as
    /// far as they are known still; none: nobody says what was shown).
    pub fn another_than(&self, shown: &[String], id: &str) -> bool {
        if shown.is_empty() || shown.iter().any(|s| s == id) {
            return false;
        }
        let Some(now) = self.get(id) else { return false };
        let of_its = shown.iter().filter_map(|s| self.get(s).or_else(|| self.past(s))).filter(|s| s.session == now.session);
        let mut fit = of_its.map(|s| questions::same_dialog(&s, &now)).peekable();
        fit.peek().is_some() && !fit.any(|same| same)
    }

    /// The user dismissed a question set (a text question that isn't one, or one they'll answer in the terminal).
    pub fn dismiss(&self, id: &str) -> Result<()> {
        let Some(set) = self.get(id) else {
            if let Some(p) = self.past(id) {
                return match &p.state.phase {
                    Phase::Dismissed => Ok(()),
                    Phase::Closed { .. } => Ok(()),
                    _ => bail!("no open question set {id}"),
                };
            }
            bail!("no open question set {id}")
        };
        // A dialog stays on screen until it's answered there: it stays dismissed until then.
        let dialog = set.kind != "text";
        let ev = if dialog { Ev::Dismiss } else { Ev::Close(CloseWhy::Dismissed) };
        if let Err(e) = set.state.next(&ev) {
            bail!("{id} can't be dismissed now: {e}");
        }
        if dialog {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.dismissed.push((set.session.clone(), id.to_string()));
            let mut hidden = set.clone();
            let _ = card::apply(&mut hidden, &Ev::Dismiss);
            i.remember(hidden);
            i.sets.retain(|s| s.id != id);
            drop(i);
            self.publish();
            self.event("closed", None, id);
        } else {
            self.close_where(&set.session, |s| s.id == id, |_| CloseWhy::Dismissed, true);
        }
        Ok(())
    }

    /// `tower recommend <id>`: the brain's three answers per question, and
    /// its decision (`auto` or `escalate`, with why). For a text question
    /// set the brain also says what it asks; `none`: it asks nothing.
    pub fn recommend(&self, id: &str, v: &Value, decision: Option<&str>, reason: &str, none: bool) -> Result<QuestionSet> {
        self.recommend_scored(id, v, decision, reason, none, &questions::Said::default())
    }

    /// `recommend`, with the brain's risk and confidence (`said`): scored,
    /// floored by the tower, decided by `[scoring]` (`questions::decide_scored`).
    pub fn recommend_scored(&self, id: &str, v: &Value, decision: Option<&str>, reason: &str, none: bool, said: &questions::Said) -> Result<QuestionSet> {
        self.recommend_from(None, id, v, decision, reason, none, said)
    }

    /// `recommend_scored`, by the tower called `who` (None: no tower's
    /// terminal). What a session asked that very tower at the end of a turn
    /// it started is its to take back (`none`) also when it is a card by now:
    /// one it was late for, or passed on itself though no rule kept it for the
    /// user, as long as the user did nothing with it.
    #[allow(clippy::too_many_arguments)]
    pub fn recommend_from(&self, who: Option<&str>, id: &str, v: &Value, decision: Option<&str>, reason: &str, none: bool, said: &questions::Said) -> Result<QuestionSet> {
        let Some(set) = self.get(id) else {
            match self.past(id) {
                Some(p) => bail!("{id} is over: {}", late_of(&p)),
                None => bail!("no open question set {id}"),
            }
        };
        // A card of the user's, that this tower was asked first.
        let its_card = !set.asks_tower.is_empty() && who == Some(set.asks_tower.as_str()) && (&set.state.phase, set.state.decision) == (&Phase::Open, Decision::Escalated);
        if its_card && !self.untouched(&set) {
            bail!("{id} is the user's card by now, and they have done something with it (typed on it, or put it on hold): it stays theirs");
        }
        if self.users_by_now(&set) {
            bail!("{id} has an answer of the user's already: it stays theirs");
        }
        // (What a rule or its scores left to the user isn't this tower's to close.)
        let late_word = its_card && (late(&set) || (none && set.passed_on));
        if its_card && none && !late_word {
            bail!("{id} is the user's to decide ({}), so it stays theirs", set.reason);
        }
        if set.state.decision != Decision::Deciding && !late_word {
            bail!("{id} is decided already ({})", set.state.decision.wire().unwrap_or_default());
        }
        if none {
            if set.kind != "text" {
                bail!("--none is for a message that turned out to ask nothing; a dialog always asks");
            }
            // It asks the user outright ("Want me to …?"): theirs, whatever the brain read in it.
            // (Asked of a tower, that "you" is the tower: its word is enough.)
            if set.asks_tower.is_empty() && questions::asks_directly(if set.detail.trim().is_empty() { &set.title } else { &set.detail }) {
                eprintln!("[questions] {id}: the brain says {} asks nothing, but it asks the user outright: theirs", set.session);
                self.escalate(id, "it asks you directly");
                return Ok(self.get(id).unwrap_or(set));
            }
            if late_word {
                self.passed_on(&set, "the tower that gave it the work saw to it");
            } else {
                self.close_where(&set.session, |s| s.id == id, |_| CloseWhy::NothingAsked, true);
            }
            if !set.asks_tower.is_empty() {
                super::agendas::seen_to(&set.session);
            }
            eprintln!("[questions] {id}: the brain says {} asks nothing", set.session);
            // Written down all the same, so a question read as none is never gone without a trace.
            (self.record)(crate::history::Entry {
                kind: "alert".into(),
                session: Some(set.session.clone()),
                name: Some(set.name.clone()).filter(|n| !n.is_empty()),
                space: set.space.clone(),
                status: Some("nothing-asked".into()),
                text: format!(
                    "{} ended its turn on what reads as a question; {}: {}",
                    if set.name.is_empty() { &set.session } else { &set.name },
                    if set.asks_tower.is_empty() { "the tower found nothing for you in it" } else { "it was for the tower that gave it the work, which saw to it" },
                    crate::agenda::clip(&set.title, 200)
                ),
                record: true,
                ..Default::default()
            });
            return Ok(set);
        }
        let given = questions::Given { answers: v.clone(), decision: decision.map(String::from), reason: reason.to_string(), said: said.clone() };
        // Its second words: they change what the card says, and nothing else of it.
        if let Some(first) = set.first.clone() {
            let (had, had_recs) = given_words(&set, &first.answers)?;
            let (new, new_recs) = given_words(&set, v)?;
            let words = crate::codes::reword(had.as_deref().unwrap_or(&set.tabs), &had_recs, new.as_deref(), &new_recs);
            if words.is_none() {
                eprintln!("[questions] {id}: its new words aren't the same questions and answers: the brain's first ones stand");
            }
            return self.take(set, &first, Words::Second(words), late_word);
        }
        self.take(set, &given, Words::First, late_word)
    }

    /// Set `id` went back to the brain for other words: with none in
    /// `reword_ms`, its first ones stand.
    fn reword(&self, id: &str, asking: u64) {
        let (me, id, until) = (self.clone(), id.to_string(), self.clock.now() + self.waits.reword_ms);
        std::thread::spawn(move || {
            me.clock.wait(until);
            // (Closed and asked again meanwhile: that one has its own wait.)
            let Some(set) = me.get(&id).filter(|s| s.state == card::SetState::default() && s.asking == asking) else { return };
            let Some(first) = set.first.clone() else { return };
            eprintln!("[questions] {id}: no other words came: the brain's first ones stand");
            if let Err(e) = me.take(set, &first, Words::Second(None), false) {
                eprintln!("[questions] {id}: nor do its first ones ({e:#})");
                // (Unless its other words were taken just now.)
                if let Some(s) = me.get(&id).filter(|s| s.state == card::SetState::default()) {
                    me.escalate(&id, &withdrawn::no_word(&s));
                }
            }
        });
    }

    /// Takes what the brain `given` for `set`: scored, decided, and answered
    /// or shown. A card it makes the user's reads in words: one with a bare
    /// code in it goes back once (Err: what to do about it). With its second
    /// words (`Words::Second`), `given` is still the first version: it says
    /// how the question is decided, scored and answered, and the card then
    /// says it in the new words, its first ones under them (`codes::reword`).
    /// `late_word`: it is the user's card by now, and only an answer of the
    /// tower's own takes it away.
    fn take(&self, set: QuestionSet, given: &questions::Given, words: Words, late_word: bool) -> Result<QuestionSet> {
        let questions::Given { answers: v, decision, reason, said } = given;
        let decision = decision.as_deref();
        let id = set.id.as_str();
        let (tabs, recs) = given_words(&set, v)?;
        // A turn's question as the brain put it: a dev deploy or its label is the tower's own yes
        // (unless the brain's own first pick is to wait), and one it holds back says why on the card.
        let deploy = {
            let mut probe = QuestionSet { detail: String::new(), message: String::new(), ..set.clone() };
            if let Some(t) = &tabs {
                probe.title = t.first().map(|t| t.question.clone()).unwrap_or_default();
                probe.tabs = t.clone();
            }
            let waits = recs.first().and_then(|r| r.options.first()).is_some_and(|o| crate::deploys::said(&o.label, true) == Some(crate::deploys::Said::Wait));
            if set.kind == "text" { self.deploy_read(&probe).filter(|r| !waits || matches!(r, crate::deploys::Read::Held(_))) } else { self.deploy_read(&set) }
        };
        // The brain read that it does wait for the user: theirs, whatever it would answer.
        let theirs = questions::in_doubt(&set);
        let deploy = deploy.filter(|_| !theirs);
        // Refused by itself soon, with no answer: no card for it, whatever is recommended (`withdrawn`).
        let passes = matches!(words, Words::First) && self.passing(&set).is_some();
        let decided = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let policy = i.policy.clone();
            let Some(open) = i.sets.iter_mut().find(|s| s.id == id) else { bail!("no open question set {id}") };
            let mut s = open.clone();
            if let Some(t) = tabs {
                s.title = t.first().map(|t| t.question.clone()).unwrap_or_default();
                s.tabs = t;
            }
            let mut recs = recs;
            let own = match &deploy {
                Some(crate::deploys::Read::Yes(yes)) if set.kind == "text" && policy != "ask-everything" => {
                    if let Some(t) = recs.first_mut() {
                        t.options.insert(0, questions::Rec { label: yes.label.clone(), why: yes.why.clone(), choice: yes.choice.clone(), ..Default::default() });
                        t.options.truncate(3);
                    }
                    Some(yes.why.clone())
                }
                _ => None,
            };
            (s.recommendations, s.seen) = (Some(recs), None);
            s.asks = crate::agenda::clip(said.asks.trim(), 80);
            let learned = self.learning.lock().unwrap_or_else(|e| e.into_inner()).0.clone();
            let (d, why, mut scores) = questions::decide_scored(&s, decision, reason, &policy, said, &thresholds(), &learned, cwd_of(&s.session).as_deref());
            // The tower that was asked passes it on, or it is on the user's list: theirs, however sure that tower is of its answer.
            let (d, why) = match (s.asks_tower.is_empty() || d != "auto", decision == Some("escalate"), questions::kept(&s)) {
                (false, true, _) => ("escalate".to_string(), if reason.trim().is_empty() { questions::PASSED_ON.to_string() } else { reason.trim().to_string() }),
                (false, _, true) => ("escalate".to_string(), questions::ON_THE_LIST.to_string()),
                _ => (d, why),
            };
            (scores.decided, scores.decided_why) = (d.clone(), why.clone());
            let (d, why) = match (&own, &deploy) {
                _ if theirs => ("escalate".to_string(), questions::DOES_WAIT.to_string()),
                (Some(yes), _) => ("auto".to_string(), yes.clone()),
                (None, Some(crate::deploys::Read::Held(held))) if d != "auto" && policy != "ask-everything" => (d, held.clone()),
                _ if d != "auto" && policy != "ask-everything" => match self.standing_yes(&s, &scores) {
                    Some(always) => ("auto".to_string(), always),
                    None => (d, why),
                },
                _ => (d, why),
            };
            eprintln!("[questions] {id}: {} ({}): {d}, {why}", scores.line, scores.risk_why);
            // The user has its card by now: the tower's answer takes it away, anything else leaves it as it is.
            if late_word && (d != "auto" || !late(open)) {
                bail!("{id} is the user's card by now (it had no word in ten minutes), and stays theirs: {why}");
            }
            // Passed on by the tower that was asked, and only by it: even sure of its answer, no rule would have held that back.
            let own_accord = !s.asks_tower.is_empty() && decision == Some("escalate") && d == "escalate" && !questions::kept(&s) && {
                let sure = questions::Said { confidence: said.confidence.map(|_| 1.0), ..said.clone() };
                questions::decide_scored(&s, Some("auto"), reason, &policy, &sure, &thresholds(), &learned, cwd_of(&s.session).as_deref()).0 == "auto"
            };
            // (What the tower answers itself, whatever the brain called it, is no card; nor is what is taken back by itself.)
            match words {
                _ if d == "auto" || passes => {}
                Words::First => {
                    // The words of the card that are the brain's: a dialog asks in its own.
                    let asked = s.tabs.iter().filter(|_| s.kind == "text").map(|t| t.question.as_str());
                    let labels = s.recommendations.iter().flatten().flat_map(|r| &r.options).map(|o| o.label.as_str());
                    if let Some(why) = crate::codes::send_back(&asked.chain(labels).collect::<Vec<_>>()) {
                        open.first = Some(given.clone());
                        let asking = open.asking;
                        drop(i);
                        eprintln!("[questions] {id}: its words go back to the brain once: a code in them");
                        self.reword(id, asking);
                        bail!("{why}");
                    }
                }
                Words::Second(Some((tabs, recs))) => {
                    if s.kind == "text" {
                        s.title = tabs.first().map(|t| t.question.clone()).unwrap_or_default();
                        s.tabs = tabs;
                    }
                    s.recommendations = Some(recs);
                }
                Words::Second(None) => {}
            }
            // (The escalate list scores every deploy high: the tower's own yes to a dev one says why instead.)
            s.scores = own.is_none().then_some(scores);
            if late_word {
                // (Kept as they saw it: its card is open again when this doesn't go in.)
                if open.coming.is_none() {
                    s.seen = Some(Box::new(questions::Seen { title: open.title.clone(), tabs: open.tabs.clone(), recommendations: open.recommendations.clone() }));
                }
                (s.state.decision, s.coming) = (Decision::Deciding, None);
            }
            if !passes || d == "auto" {
                card::apply(&mut s, &Ev::Decide { auto: d == "auto" }).map_err(|e| anyhow::anyhow!("{id}: {e}"))?;
                s.passed_on = own_accord;
                s.reason = why;
            }
            *open = s.clone();
            s
        };
        let (set, id) = (self.as_it_was(decided), set.id.as_str());
        // It waits for the merge of a PR that has its card: asked there, once, and nothing said of this one.
        if theirs && self.fold_waits_into_merges().iter().any(|f| f == id) {
            return Ok(set);
        }
        if late_word && let Some(d) = self.decisions.get() {
            d.passed_on(id, "answered by the tower that gave it the work");
        }
        self.publish();
        self.event("update", Some(&set), id);
        if set.state.decision == Decision::Deciding {
            eprintln!("[questions] {id}: no card, it is taken back by itself when nobody answers");
            return Ok(set);
        }
        if set.state.decision == Decision::Auto && [crate::deploys::DEPLOY_YES, crate::deploys::LABEL_YES].contains(&set.reason.as_str()) {
            self.deploy_told(&set.session, turn_now(&set.session), &set.title);
        }
        if !matches!(set.state.phase, Phase::Open | Phase::Failed { .. }) {
            // Answered meanwhile (by the user): nothing to answer or announce.
            eprintln!("[questions] {id}: decided {:?}, but it is {} already", set.state.decision, set.status);
        } else if set.state.decision == Decision::Auto {
            (self.answers)(self, id);
        } else {
            self.tell_escalated(&set);
        }
        Ok(set)
    }

    /// What the tower answers itself, without the brain and without the
    /// user (unless they asked to decide everything): a prompt that only
    /// writes Claude's own memory or notes (`questions::memory_yes`, its
    /// plain one-time yes), the session opening its own PR, its branch
    /// pushed for it (`questions::open_pr_yes`), and starting a dev deploy
    /// or adding the deploy label (`deploys::read`). Whether it did.
    fn own_yes(&self, set: &QuestionSet) -> bool {
        let Some(yes) = self.own_yes_of(set) else { return false };
        let decided = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if i.policy == "ask-everything" {
                return false;
            }
            let Some(s) = i.sets.iter_mut().find(|s| s.id == set.id) else { return false };
            s.recommendations = Some(vec![questions::TabRecs { tab: 0, options: vec![questions::Rec { label: yes.label.clone(), why: yes.why.clone(), choice: yes.choice.clone(), ..Default::default() }] }]);
            if card::apply(s, &Ev::Decide { auto: true }).is_err() {
                return false;
            }
            s.reason = yes.why.clone();
            s.clone()
        };
        eprintln!("[questions] {} ({}): {}; answering {:?}", decided.session, decided.id, yes.why, yes.label);
        if yes.why == crate::deploys::DEPLOY_YES || yes.why == crate::deploys::LABEL_YES {
            self.deploy_told(&decided.session, turn_now(&decided.session), &decided.title);
        }
        self.publish();
        self.event("update", Some(&decided), &decided.id);
        (self.answers)(self, &decided.id);
        true
    }

    /// The tower's reading of `set` as a dev deploy or the deploy label and
    /// nothing more (`deploys::read`), with its records and the user's word
    /// to wait. None: it asks for something else.
    pub fn deploy_read(&self, set: &QuestionSet) -> Option<crate::deploys::Read> {
        crate::deploys::asked(set)?;
        let mut at = (self.deploy_place)(set);
        if let Some(p) = &self.holds {
            at.hold = crate::deploys::Holds::load(p).over(set.space.as_deref(), &at.repos, crate::history::now_ms()).cloned();
        }
        crate::deploys::read(set, &at)
    }

    /// The tower told `session`, at its turn `turn`, to go ahead with the
    /// dev deploy (or label) `text` asked for.
    pub fn deploy_told(&self, session: &str, turn: Option<u64>, text: &str) {
        self.deploys_told.lock().unwrap_or_else(|e| e.into_inner()).insert(session.to_string(), DeployTold { at_ms: crate::history::now_ms(), turn, text: text.into() });
    }

    /// It was told so a moment ago (`DEPLOY_TOLD_MS`), and `text` asks for
    /// nothing else: a dev deploy takes out everything on dev, so another
    /// raise is the same one in other words, until the session is past the
    /// turn that yes started (`turn`: its count now). Another PR than the
    /// one that yes named is another ask.
    pub fn deploy_told_lately(&self, session: &str, turn: Option<u64>, text: &str) -> bool {
        let told = self.deploys_told.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = told.get(session).filter(|t| crate::history::now_ms().saturating_sub(t.at_ms) < DEPLOY_TOLD_MS) else { return false };
        let (before, now) = (crate::deploys::numbers_in(&t.text), crate::deploys::numbers_in(text));
        if !before.is_empty() && !now.is_empty() {
            return now.iter().all(|n| before.contains(n));
        }
        t.turn.zip(turn).is_none_or(|(then, now)| now <= then + 1)
    }

    /// The user answered `set` on its card: on one that asks for a dev
    /// deploy, a "not yet" stands as their word to wait, and a yes ends one.
    fn deploy_answered(&self, set: &QuestionSet, answers: &[Answer]) {
        let Some(probe) = one_question(set) else { return };
        if crate::deploys::asked(&probe).is_none() {
            return;
        }
        self.heard_on_deploys(set.space.as_deref(), &chosen(set, answers).join("; "), &(self.deploy_place)(&probe).repos, true);
    }

    /// The user answered a card a brain raised (`title`, `detail`) with
    /// `answer` (`agreed`: the brain's pick): it counts as an answer to what
    /// it asks, and on a dev deploy's card as their word to wait or go.
    pub fn raised_answered(&self, session: &str, space: Option<&str>, title: &str, detail: &str, answer: &str, agreed: bool) {
        if let Some(set) = crate::deploys::raised(session, space, title, detail, &[]) {
            self.heard_on_deploys(space, answer, &(self.deploy_place)(&set).repos, true);
        }
        self.answered_so(title, "", answer, agreed);
    }

    /// The user said `words` in `space`: about dev deploys, they set or end
    /// their word to wait (`deploys::said`). `asked`: the words answer a card that asks for one.
    pub fn heard_on_deploys(&self, space: Option<&str>, words: &str, repos: &[String], asked: bool) {
        use crate::deploys::{Hold, Holds, Said};
        let (Some(path), Some(said)) = (&self.holds, crate::deploys::said(words, asked)) else { return };
        let now = crate::history::now_ms();
        let mut h = Holds::load(path);
        match said {
            Said::Wait => {
                h.wait(Hold::new(space, words, repos, now), now);
                eprintln!("[deploys] the user said to wait with dev deploys{}: \"{}\"", space.map(|s| format!(" in {s}")).unwrap_or_default(), crate::agenda::clip(words, 120));
            }
            Said::Go => {
                if h.go(space.or(Some("")), repos, now) == 0 {
                    return;
                }
                eprintln!("[deploys] the user said go{}: the tower starts dev deploys itself again", space.map(|s| format!(" in {s}")).unwrap_or_default());
            }
        }
        if let Err(e) = h.save(path) {
            eprintln!("[deploys] can't keep it in {}: {e:#}", path.display());
        }
    }

    /// The tower's own yes to `set` (`own_yes`), when it has one.
    /// None for one it can't read whole.
    fn own_yes_of(&self, set: &QuestionSet) -> Option<questions::RuleYes> {
        if questions::out_of_reach(set).is_some() {
            return None;
        }
        if let Some(yes) = questions::memory_yes(set) {
            let label = set.tabs.first().and_then(|t| t.options.get(yes)).map(|o| o.label.clone()).unwrap_or_default();
            return Some(questions::RuleYes { label, choice: json!(yes), why: MEMORY_YES.into() });
        }
        if let Some(crate::deploys::Read::Yes(yes)) = self.deploy_read(set) {
            return Some(yes);
        }
        if let Some(yes) = self.command_yes(set) {
            return Some(yes);
        }
        if !questions::may_open_pr(set) {
            return None;
        }
        (self.pr_place)(set).and_then(|at| questions::open_pr_yes(set, &at))
    }

    /// The tower answers it itself: recommendation 1 for every question, once,
    /// logged. On a menu only a plain one-time yes: a pick that would stop
    /// future prompts made way for it as it came in (`questions::plainly`),
    /// else it escalates.
    fn auto_answer(&self, id: &str) {
        let Some(set) = self.get(id) else { return };
        let Some(answers) = questions::first_picks(&set) else {
            self.escalate(id, "a question had no recommendation");
            return;
        };
        let (answers, swap) = match questions::safe_auto(&set, &answers) {
            Ok(x) => x,
            Err(why) => return self.escalate(id, &why),
        };
        let picked = match &swap {
            Some(sw) => {
                eprintln!("[questions] {}: \"{}\" would stop future prompts; answering \"{}\" instead", set.session, sw.from, sw.to);
                format!("{} -> {} (not \"{}\")", set.tabs.first().map(|t| t.question.as_str()).unwrap_or(""), sw.to, sw.from)
            }
            None => questions::picked_line(&set),
        };
        // (Its dialog may be read again as the answer goes in: it is for that set then.)
        let mut on = set.id.clone();
        match self.answer_as(id, &answers, true, true, &mut on) {
            Ok(now) => {
                let scored = set.scores.as_ref().map(|s| format!(" ({}; risk: {})", s.line, s.risk_why)).unwrap_or_default();
                let line = format!("answered for you: {picked}, because {}{scored}", if set.reason.is_empty() { "it's routine" } else { &set.reason });
                eprintln!("[questions] {}: {line}", set.session);
                let (a, l) = (set.session.clone(), line.clone());
                // A routine answer is written down, not told, unless the tower tells everything.
                let record = crate::tell::for_record(crate::tell::level(), "auto");
                crate::history::later(move || crate::history::record_session_as("answered", &a, &l, Some("auto"), record));
                if let Some(s) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).sets.iter_mut().find(|s| s.id == now.id) {
                    s.answered_with = picked;
                }
                self.publish();
            }
            Err(e) => {
                if let Some(held) = e.downcast_ref::<Held>() {
                    self.escalate(&on, &held.0);
                } else if let Some(busy) = e.downcast_ref::<Busy>() {
                    eprintln!("[questions] {}: not answering {id}: {busy}", set.session);
                    self.escalate_quietly(&on, &busy.0);
                } else if e.downcast_ref::<Late>().is_some() || e.downcast_ref::<Refused>().is_some() {
                    // Answered (or closed) meanwhile: nothing for the user to do.
                    eprintln!("[questions] {}: not answering {id} for the user: {e:#}", set.session);
                } else {
                    self.escalate(&on, &format!("answering it didn't work: {e:#}"));
                }
            }
        }
    }

    /// Goes to the user after all (unless it can't: answered, the user typing it).
    fn escalate(&self, id: &str, why: &str) {
        self.escalate_when(id, why, |_| true);
    }

    /// The same for what nobody has decided yet. Two may find that at once (a wait that is over, and the prompt read
    /// again): the first one tells the user, and only that one.
    fn escalate_undecided(&self, id: &str, why: &str) {
        self.escalate_when(id, why, |s| s.state == card::SetState::default());
    }

    fn escalate_when(&self, id: &str, why: &str, still: impl Fn(&QuestionSet) -> bool) {
        let until_ms = self.clock.now() + self.waits.own_ms;
        let set = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(s) = i.sets.iter_mut().find(|s| s.id == id && still(s)) else { return };
            if let Err(e) = card::apply(s, &Ev::Escalate) {
                eprintln!("[questions] {id} isn't escalated ({why}): {e}");
                return;
            }
            as_seen_before(s);
            // (Nobody could tell whether it waits for them: a wait all the same, which says so.)
            s.reason = if questions::in_doubt(s) { format!("{}: maybe, {why}", questions::WAITS) } else { why.to_string() };
            // Read, but with nothing to tap: its answers first.
            if s.kind == "text" && s.tabs.len() == 1 && !has_answers(s) {
                s.coming = Some(questions::Coming { line: ask_said(s), loud: true, until_ms });
                card::sync(s);
            }
            s.clone()
        };
        let set = self.as_it_was(set);
        eprintln!("[questions] {id} goes to the user: {why}");
        self.publish();
        self.event("update", Some(&set), id);
        // It waits for them now, as a wait that was theirs from the start does (`waiting_in`).
        if questions::is_wait(why) {
            let (a, r) = (set.session.clone(), set.title.clone());
            crate::history::later(move || crate::history::job_follow(&a, crate::history::JobState::Blocked, &r));
        }
        if set.coming.is_some() {
            self.give_buttons(&set);
        } else {
            self.tell_escalated(&set);
        }
    }

    /// A card of the user's with nothing to tap (one question, no answers: a
    /// wait, a question after a turn they typed, one escalated without any)
    /// is still to come: choices of its own are read from what the session
    /// said (`choices`: one headless call, in a thread), and it comes with
    /// them. No longer than `Waits::own_ms`; and at once when it has answers
    /// already, or nobody can read any.
    fn give_buttons(&self, set: &QuestionSet) {
        let id = set.id.clone();
        let Some(choices) = self.choices.clone().filter(|_| !has_answers(set)) else {
            self.comes(&id, None);
            return;
        };
        let (me, until) = (self.clone(), set.coming.as_ref().map_or(0, |c| c.until_ms));
        std::thread::spawn({
            let (me, id) = (me.clone(), id.clone());
            move || {
                me.clock.wait(until);
                if me.comes(&id, None) {
                    eprintln!("[questions] {id}: its own buttons aren't there in time: Go ahead / Not yet, and they stay");
                }
            }
        });
        let set = set.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let got = choices(&set.name, &set.detail, &set.title);
            let took = started.elapsed().as_millis();
            match got {
                Ok(recs) => {
                    let labels = recs.iter().map(|r| r.label.as_str()).collect::<Vec<_>>().join(" / ");
                    match me.comes(&id, Some(recs)) {
                        true => eprintln!("[questions] {id} ({}): its buttons, read from what it said in {took} ms: {labels}", set.session),
                        false => eprintln!("[questions] {id}: its own buttons came after {took} ms, too late (or it is over): thrown away"),
                    }
                }
                Err(e) => {
                    eprintln!("[questions] {id}: no buttons of its own ({e:#}): Go ahead / Not yet");
                    me.comes(&id, None);
                }
            }
        });
    }

    /// The card `id` comes, with the answers `own` (None: the generic ones),
    /// and is said: once, and what it can be answered with never changes from
    /// here on. False: it had come already, or is over; nothing is done.
    fn comes(&self, id: &str, own: Option<Vec<questions::Rec>>) -> bool {
        let (set, coming) = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(s) = i.sets.iter_mut().find(|s| s.id == id) else { return false };
            let Some(coming) = s.coming.take() else { return false };
            with_answers(s, own);
            card::sync(s);
            let s = s.clone();
            // Nobody saw it before: an answer counts from now (`asked_since`).
            i.came.insert(id.to_string(), crate::history::now_ms());
            (s, coming)
        };
        self.publish();
        self.event("update", Some(&set), id);
        // (An answer went in before anybody saw it: nothing to say.)
        if coming.line.is_empty() || set.state.phase != Phase::Open {
            return true;
        }
        self.say_card(&set, &coming.line, coming.loud);
        true
    }

    /// The answers the user saw on this question's card, when that went away
    /// with nobody's answer: it may come back, with them.
    fn answers_before(&self, set: &QuestionSet) -> Option<Vec<questions::TabRecs>> {
        let options = self.decisions.get()?.had_answers(set)?;
        Some(vec![questions::TabRecs { tab: 0, options }])
    }

    /// `set` is the user's now, and says what its card will. When what it asks
    /// had one that went away with nobody's answer, that one comes back, with
    /// the answers they saw on it, whoever has read it again since.
    fn as_it_was(&self, set: QuestionSet) -> QuestionSet {
        if set.kind != "text" || set.tabs.len() != 1 || set.state.decision != Decision::Escalated {
            return set;
        }
        let Some(before) = self.answers_before(&set) else { return set };
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match i.sets.iter_mut().find(|s| s.id == set.id && matches!(s.state.phase, Phase::Open | Phase::Failed { .. })) {
            Some(s) => {
                s.recommendations = Some(before);
                s.clone()
            }
            None => set,
        }
    }

    /// The user's card after all, said to nobody: they are in its dialog already.
    fn escalate_quietly(&self, id: &str, why: &str) {
        let set = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(s) = i.sets.iter_mut().find(|s| s.id == id) else { return };
            if card::apply(s, &Ev::Escalate).is_err() {
                return;
            }
            as_seen_before(s);
            s.reason = why.to_string();
            s.clone()
        };
        self.publish();
        // Told, as far as the decision goes: nothing says it later either.
        let _ = self.tells(&set.id, false);
        self.event("update", Some(&set), id);
    }

    /// One sentence: what is asked, and what the tower would pick.
    fn tell_escalated(&self, set: &QuestionSet) {
        self.say_card(set, &ask_said(set), true);
    }

    /// Says `line` of the card `set`. One decision per key: the same thing
    /// asked again by another session says nothing.
    fn say_card(&self, set: &QuestionSet, line: &str, loud: bool) {
        if self.tells(&set.id, loud) {
            self.tell(&set.session, line);
        } else {
            eprintln!("[questions] {} ({}): in front of the user already, not said again", set.id, set.session);
        }
    }

    /// The policy, the 90/10 rule and the menu check, on the set the screen
    /// shows now: the answers to type, or why it goes to the user.
    fn recheck(&self, now: &QuestionSet, answers: &[Answer]) -> Result<Vec<Answer>, String> {
        if self.policy() == "ask-everything" {
            return Err("you asked to decide everything yourself".into());
        }
        if let Some(why) = questions::must_escalate(now) {
            // The tower's own yes (the session's own PR) still holds on the screen as it is now: that yes only.
            let own = self.own_yes_of(now).is_some_and(|y| matches!(answers, [a] if a.tab == 0 && a.choice == y.choice));
            if !own {
                return Err(why.into());
            }
        }
        questions::safe_auto(now, answers).map(|(a, _)| a)
    }

    /// Marks the set `id` as being answered by `by`, unless the table says
    /// no (answers going in already, answered, not the tower's): one lock for
    /// the check and the mark. False: the tower doesn't track it.
    fn start_answering(&self, id: &str, by: Answerer) -> Result<bool, Refused> {
        Ok(self.transition(id, &Ev::Answer { by })?.is_some())
    }

    /// The session's prompt is still `now`, last looked at when `looked` says. Its keys may have waited for the terminal
    /// since then, and the next prompt can show the same lines: the screen, which is read before each key, wouldn't tell.
    fn stands_still(&self, now: &QuestionSet, looked: &std::cell::Cell<std::time::Instant>) -> bool {
        if !now.cut || now.command.is_empty() || looked.get().elapsed() < LOOK_AGAIN {
            return true;
        }
        looked.set(std::time::Instant::now());
        !matches!((self.looks)(&now.session), Shown::Dialog(n) if !questions::same_dialog(now, &n))
    }

    /// The session's prompt is still `now`, by its command: more of it shows than a moment ago, and the lines alone say
    /// that of the next one too. Looked at now, however short ago the last look was.
    fn is_still(&self, now: &QuestionSet) -> bool {
        !now.command.is_empty() && matches!((self.looks)(&now.session), Shown::Dialog(n) if n.command == now.command && questions::same_dialog(now, &n))
    }

    /// The answer to `now` went in, and a prompt with its lines shows: the next one. Its command says so, or that of
    /// `now` is the session's open call no more.
    fn next_shows(&self, now: &QuestionSet) -> bool {
        match (self.looks)(&now.session) {
            Shown::Dialog(n) => !questions::redrawn(now, &n) || questions::command_lost(now, &n) || questions::command_lost(&n, now),
            Shown::Nothing => true,
            _ => false,
        }
    }

    /// Answers a question set (by id, or a session's address: its dialog is
    /// read now). The dialog is read again first: answers go to what it
    /// shows now, and nothing is typed if it changed.
    pub fn answer(&self, target: &str, answers: &[Answer], submit: bool) -> Result<QuestionSet> {
        self.answer_as(target, answers, submit, false, &mut String::new())
    }

    /// `auto`: the tower answers for the user, so the policy, the rule and
    /// the menu check are applied again to the screen as it is now (a `Held`
    /// error when it must go to the user after all).
    fn answer_as(&self, target: &str, answers: &[Answer], submit: bool, auto: bool, on: &mut String) -> Result<QuestionSet> {
        let by = if auto { Answerer::Tower } else { Answerer::User };
        let mut known = self.get(target);
        if let Some(k) = &known {
            // Answered already, going in, not the tower's: said before anything is read.
            if let Err(e) = k.state.next(&Ev::Answer { by }) {
                return Err(match e {
                    Refused::AnsweredAlready => anyhow::Error::new(Late(format!("already answered: {} is answered already", k.id))),
                    e => anyhow::Error::new(e).context(k.id.clone()),
                });
            }
            // Its first answer may be there after all: then nothing is typed, and nothing learned twice.
            if !auto && k.kind == "text" && let Some(done) = self.first_answer_first(k, answers)? {
                return Ok(done);
            }
            // The user's own answer: with the tower's pick, or another (the confidence learns).
            if !auto {
                self.learn(k, answers);
                self.deploy_answered(k, answers);
            }
            if k.kind == "text" {
                return self.reply(k, answers, !auto);
            }
        } else if let Some(p) = self.past(target) {
            // A card that is over. Read again (or hidden): what the screen
            // shows now may still take these answers. Otherwise it says how it ended.
            match &p.state.phase {
                Phase::Closed { why: CloseWhy::Replaced { .. } } | Phase::Dismissed if p.kind != "text" => known = Some(p),
                _ => bail!(Late(late_of(&p))),
            }
        }
        let address = known.as_ref().map(|s| s.session.clone()).unwrap_or_else(|| target.to_string());
        let mut shown = (self.looks)(&address);
        // (Its command isn't found this time: it may be in the transcript in a moment. Or the screen doesn't show the
        // question it showed before.)
        for _ in 0..FIND_AGAIN {
            let lost = |k: &QuestionSet| matches!(&shown, Shown::Dialog(n) if questions::command_lost(k, n) || questions::only_there(n) && !questions::only_there(k));
            if !known.as_ref().is_some_and(lost) {
                break;
            }
            std::thread::sleep(LOOK_AGAIN / 2);
            shown = (self.looks)(&address);
        }
        if let Shown::Unknown(e) = &shown {
            bail!(no_word(&address, e));
        }
        let blind = matches!(shown, Shown::Unread(_));
        let Shown::Dialog(now) = shown else {
            // The tower's own answer, to a dialog it can't read at the moment: that still waits, for the user then.
            if auto && blind {
                bail!(Held("its dialog can't be read right now".into()));
            }
            if let Some(k) = &known {
                // Answered in the session (or it moved on): its card goes (the one
                // it was read again as too), nothing is typed. Still blocked on a
                // screen the tower can't read: not answered, and said so.
                let why = if blind { CloseWhy::Unread } else { CloseWhy::AnsweredElsewhere };
                self.close_where(&address, |s| s.kind != "text", |_| why.clone(), true);
                bail!(Late(why.late(&k.id, if k.name.is_empty() { &k.session } else { &k.name })));
            }
            if is_set_id(target) {
                // A card's id, no longer open: its dialog was answered (or closed) meanwhile.
                bail!(Late(format!("already answered: {target} isn't open any more (it was answered or closed in the session)")));
            }
            bail!("{address} shows no question it can answer now")
        };
        let mut now = *now;
        // (As its card goes, also where only the session was named.)
        let own = self.inner.lock().unwrap_or_else(|e| e.into_inner()).own_id(&now);
        let lines = now.id.clone();
        now.id = own.unwrap_or(now.id);
        // An answer is for the command it was given for: two prompts can show the same lines, and so have one id.
        if let Some(k) = &known
            && (k.id != now.id || !questions::same_command(k, &now))
        {
            if questions::answers_still_fit(k, &now, answers) {
                // The same dialog, read better since (a question it didn't have yet):
                // what was answered is unchanged, so it goes in.
                eprintln!("[questions] {} is {} read again; the answers still fit", k.id, now.id);
                now = self.upsert(now);
                on.clone_from(&now.id);
                // The tower's own answer carries over to the set it was decided for.
                if auto && now.state.decision == Decision::Deciding {
                    let _ = self.transition(&now.id, &Ev::Decide { auto: true });
                }
            } else {
                // The card shows what the dialog asks now, keeping what still fits. (Whether it is another command
                // can't be told: it goes on by its lines, as one of its own, and an answer to that goes in.)
                if questions::command_lost(k, &now) {
                    now.id = own_id_of(&lines, "");
                }
                let shown = self.upsert(now.clone());
                if auto && questions::command_lost(k, &now) {
                    on.clone_from(&shown.id);
                    bail!(Held("which command it asks about isn't known any more".into()));
                }
                bail!("the questions changed since they were shown (now {}); the card shows them now: check it and submit again", shown.id);
            }
        }
        if questions::only_there(&now) {
            if auto {
                bail!(Held(questions::ONLY_THERE.into()));
            }
            self.upsert(now);
            bail!("nothing was typed: {}", questions::ONLY_THERE);
        }
        if let Some(k) = &known {
            questions::keep_ticks(&mut now, k);
        }
        // The user is in the dialog, answering it in the terminal: the tower's own answer stays out.
        let there = questions::answered_there(&now);
        if auto && now.kind == "claude-ask" && now.tabs.len() > 1 && (!there.is_empty() || now.current_tab != 0) {
            bail!(Busy(format!("the user is answering it in its terminal ({} of {} answered there)", there.len(), now.tabs.len())));
        }
        // What the user answered in the terminal stands: those tabs get nothing typed, and the
        // keys start where the dialog is now (its tab: `now.current_tab`).
        let (answers, skipped) = questions::answers_left(&now, answers);
        if !skipped.is_empty() {
            eprintln!("[questions] {}: tab(s) {skipped:?} answered in its terminal already; their answers are left out", now.id);
        }
        if let Some(why) = questions::nothing_to_type(&now, &answers, &skipped, submit) {
            bail!("{why}");
        }
        // A yes to what its command was read to do: the one on screen now, with its scripts as they are now.
        if auto && known.as_ref().is_some_and(|k| k.reason.starts_with(COMMAND_YES)) && self.command_yes(&now).is_none() {
            bail!(Held("its command, or a script it runs, changed since the tower read it".into()));
        }
        let answers = if auto { self.recheck(&now, &answers).map_err(Held)? } else { answers };
        // Checked and marked at once: a second answer (the phone, the panel, the tower) waits its turn.
        let tracked = match self.start_answering(&now.id, by) {
            Ok(t) => t,
            Err(Refused::AnsweredAlready) => bail!(Late(format!("already answered: {} is answered already", now.id))),
            Err(e) => return Err(anyhow::Error::new(e).context(now.id.clone())),
        };
        let since = crate::history::now_ms();
        let looked = std::cell::Cell::new(std::time::Instant::now());
        let result = hc::typing_within(&address, hc::HISTORY_ENDS).map_err(|e| questions::Stopped { step: "the prompt".into(), message: e.to_string() }).and_then(|_typing| {
            // Once its dialog is gone (the user answered it in the terminal as the keys went
            // in), nothing more goes in: not a key, not a word.
            let id = now.id.clone();
            let open = || (!tracked || self.get(&id).is_some()) && self.stands_still(&now, &looked);
            let mut term = Guarded { term: (self.keys)(&address), open: &open, went_on: &|| self.next_shows(&now), same_one: &|| self.is_still(&now) };
            questions::drive(&mut term, &now, &answers, submit)
        });
        match result {
            Ok(()) => {
                eprintln!("[questions] answered {} on {address}", now.id);
                if tracked {
                    let ev = if submit || now.submit_state == "single" { Ev::Submitted } else { Ev::Filled };
                    // Closed meanwhile (the dialog went as the keys went in): that's fine.
                    if let Err(e) = self.transition(&now.id, &ev) {
                        eprintln!("[questions] {}: {e}", now.id);
                    }
                    // The user's answer in a dialog settles a raise beside it as one in words does (`reply`).
                    if !auto && matches!(ev, Ev::Submitted) && let Ok(text) = questions::compose_reply(&now, &answers) {
                        if let Some(d) = self.decisions.get() {
                            d.answered_its_question(&address, &now.name, &asked_line(&now), &text);
                        }
                        self.keyed_in(&now, &text, since);
                    }
                }
                // The session moves on: read it again shortly.
                let (me, a) = (self.clone(), address.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    me.refresh(&a);
                });
                Ok(self.get(&now.id).unwrap_or(now))
            }
            Err(stop) => {
                eprintln!("[questions] stopped answering {} on {address}: {stop}", now.id);
                if tracked && let Err(e) = self.transition(&now.id, &Ev::Stopped { error: stop.to_string() }) {
                    eprintln!("[questions] {}: {e}", now.id);
                }
                // Its card says so too: who pressed there hears it once, and not at all when they are gone by then.
                if tracked && !auto && let Some(d) = self.decisions.get() {
                    d.stopped(&now.id, if now.name.is_empty() { &address } else { &now.name }, &stop.message);
                }
                // What shows there by now is on the card at once: the next press is for that.
                if tracked && let Shown::Dialog(n) = (self.looks)(&address) {
                    let shown = self.upsert(*n);
                    if shown.replaces.as_ref() == Some(&now.id) {
                        on.clone_from(&shown.id);
                    }
                }
                bail!("stopped at {}", stop)
            }
        }
    }
}

/// The id of a prompt when another one has that of its `lines`: by its command too.
fn own_id_of(lines: &str, command: &str) -> String {
    format!("q{}", &crate::daemon::lan::auth::sha256_hex(format!("{lines}|{command}").as_bytes())[..12])
}

/// It has something to tap.
fn has_answers(set: &QuestionSet) -> bool {
    set.recommendations.as_ref().is_some_and(|r| r.iter().any(|t| !t.options.is_empty()))
}

/// The answers of `old`, when `set` asks the very same at the end of another turn.
fn same_answers(old: &QuestionSet, set: &QuestionSet) -> Option<Vec<questions::TabRecs>> {
    let same = old.kind == "text" && has_answers(old) && questions::turn_asks(old) == questions::turn_asks(set);
    old.recommendations.clone().filter(|_| same)
}

/// `set` is the user's again after a tower's late answer: its card as they saw it.
fn as_seen_before(set: &mut QuestionSet) {
    if let Some(seen) = set.seen.take() {
        (set.title, set.tabs, set.recommendations) = (seen.title, seen.tabs, seen.recommendations);
    }
}

/// Gives `set` the answers `own` (None: the generic ones), unless it has some.
fn with_answers(set: &mut QuestionSet, own: Option<Vec<questions::Rec>>) {
    if !has_answers(set) {
        set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: own.unwrap_or_else(crate::choices::generic) }]);
    }
}

/// One sentence: what `set` asks, and what the tower would pick.
fn ask_said(set: &QuestionSet) -> String {
    let what = match set.kind.as_str() {
        "claude-permission" | "codex-menu" => set.does.as_ref().map_or(&set.title, |d| &d.ask).trim_end_matches('?').to_string(),
        "claude-plan" => "approval for its plan".to_string(),
        _ => set.tabs.first().map(asked_aloud).unwrap_or_default(),
    };
    let more = if set.tabs.len() > 1 { format!(" (and {} more)", set.tabs.len() - 1) } else { String::new() };
    let pick = set
        .recommendations
        .as_ref()
        .and_then(|r| r.iter().find(|r| r.tab == 0))
        .and_then(|r| r.options.first())
        .map(|o| format!(" I'd say: {}.", o.label.trim_end_matches('.')))
        .unwrap_or_default();
    format!("{} asks: {}{more}.{pick}", set.name, what.trim_end_matches(['.', '?']))
}

/// All a set asks, for whoever weighs an answer to it: each question in its
/// order, and for one at a turn's end what it says it is about and the end of
/// its message (what it is about can stand further up).
fn asked_line(set: &QuestionSet) -> String {
    let asked = only_asked(set);
    let said = set.detail.trim();
    if set.kind != "text" || said.is_empty() || said == asked { asked } else { format!("{asked}\n\nIt came at the end of this message:\n{said}") }
}

fn only_asked(set: &QuestionSet) -> String {
    let line = questions::asks_line(set);
    if set.tabs.len() < 2 && !line.is_empty() {
        return line;
    }
    let one = set.tabs.len() < 2;
    set.tabs.iter().enumerate().map(|(n, t)| if one { t.question.trim().to_string() } else { format!("{}. {}", n + 1, t.question.trim()) }).collect::<Vec<_>>().join("\n")
}

/// A session's terminal for the keys that answer one set: while the set is
/// open. Once the radar closed it (its dialog went: answered in the terminal)
/// no key and no word goes in, whatever the driver was about to press.
struct Guarded<'a, T: questions::Term> {
    term: T,
    open: &'a dyn Fn() -> bool,
    went_on: &'a dyn Fn() -> bool,
    same_one: &'a dyn Fn() -> bool,
}

impl<T: questions::Term> Guarded<'_, T> {
    fn still(&self) -> Result<()> {
        if !(self.open)() {
            bail!("its dialog is gone (answered in its terminal): nothing more is typed");
        }
        Ok(())
    }
}

impl<T: questions::Term> questions::Term for Guarded<'_, T> {
    fn read(&mut self) -> String {
        self.term.read()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        self.still()?;
        self.term.keys(keys)
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        self.still()?;
        self.term.paste(text)
    }
    fn settle(&mut self) {
        self.term.settle()
    }
    fn free(&mut self) -> Result<()> {
        self.still()?;
        self.term.free()
    }
    fn went_on(&mut self) -> bool {
        (self.went_on)()
    }
    fn same_one(&mut self) -> bool {
        (self.same_one)()
    }
}

/// `s` on one line, cut to `n` characters.
fn clip(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n { flat } else { format!("{}…", flat.chars().take(n).collect::<String>().trim_end()) }
}

/// `s` was put to a tower, and is a card of the user's only because no word
/// came from it in time: it was never their question, so that tower still answers it.
fn late(s: &QuestionSet) -> bool {
    !s.asks_tower.is_empty()
        && s.state.phase == Phase::Open
        && s.state.decision == Decision::Escalated
        && (s.reason.contains(questions::NO_WORD) || s.reason.contains(questions::NO_TOWER))
}

/// Why `set`, put to a tower first, is the user's after all (`what`): a wait
/// of its session's is one like any other from then on (`questions::is_wait`).
fn after_all(set: &QuestionSet, what: &str) -> String {
    let waits = questions::waits_for_user(&set.detail).is_some();
    if waits { format!("{}: {what}", questions::WAITS) } else { what.to_string() }
}

/// What a late action on a set that is over is told.
fn late_of(p: &QuestionSet) -> String {
    let who = if p.name.is_empty() { &p.session } else { &p.name };
    match &p.state.phase {
        Phase::Closed { why } => why.late(&p.id, who),
        Phase::Dismissed => format!("{} was dismissed; answer it in the session, or by its address ({})", p.id, p.session),
        _ => format!("{} isn't open any more", p.id),
    }
}

impl Asks {
    /// A text question's answer: one reply, typed into the session now if it
    /// is idle or done, else when it is.
    /// `by_user`: the user's answer (not one the tower gave itself).
    fn reply(&self, set: &QuestionSet, answers: &[Answer], by_user: bool) -> Result<QuestionSet> {
        let t = match (self.finds)(&set.session) {
            hc::Lookup::Found(t) => Some(t),
            hc::Lookup::Gone => None,
            // Not gone: the question stays as it is.
            hc::Lookup::Unreachable(e) => bail!(no_word(&set.session, &e)),
        };
        self.reply_to(set, answers, by_user, t)
    }

    /// `reply`, with the session's terminal as it is now (`t`; none: it is gone).
    fn reply_to(&self, set: &QuestionSet, answers: &[Answer], by_user: bool, t: Option<Value>) -> Result<QuestionSet> {
        let text = questions::compose_reply(set, answers)?;
        let status = t.as_ref().map_or(SessionStatus::Gone, hc::status_live);
        // Being restarted on an update (it reports nothing for a moment): the answer waits for that.
        let status = if super::restart::holds(&set.session) && !status.ended() { SessionStatus::Working } else { status };
        let mut queued = !status.ready();
        if queued && (status.ended() || status == SessionStatus::Starting) {
            self.close_where(&set.session, |s| s.id == set.id, |_| CloseWhy::SessionGone, true);
            bail!(Late(CloseWhy::SessionGone.late(&set.id, if set.name.is_empty() { &set.session } else { &set.name })));
        }
        // Checked first: nothing is typed or queued for a set that can't take it.
        if let Some(Err(e)) = self.get(&set.id).map(|s| s.state.next(&Ev::Reply { queued })) {
            return Err(match e {
                Refused::AnsweredAlready => anyhow::Error::new(Late(format!("already answered: {} is answered already", set.id))),
                e => anyhow::Error::new(e).context(set.id.clone()),
            });
        }
        // Words of the user's own in it: their request in that session (what it works on once they
        // are in: until then its turn is about something else, and would tick them off as it ends).
        // (The tower's own answer is nobody's request.)
        let request = questions::users_words(answers).filter(|_| by_user);
        let r = Reply { request, ..Reply::to(set, &text, t.as_ref(), &status, by_user, crate::history::now_ms()) };
        let (mut going, mut waits) = (None, false);
        if !by_user && self.users_by_now(set) {
            bail!(Late(format!("already answered: the user answered {}", set.id)));
        }
        if queued {
            let mut before = None;
            let wait = |i: &mut Inner| before = i.replies.insert(set.session.clone(), r);
            if !by_user {
                wait(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()));
            } else if let Some(done) = self.the_one(set, &text, false, wait)? {
                return Ok(done);
            }
            // (One waits for a session at a time: an answer to an earlier question of its own that still did goes
            // back. So does another one to this very question, given in the same moment from another place.)
            if let Some(old) = before.filter(|o| o.set != set.id || !o.own && !landed::same_answer(&o.text, &text)) {
                let why = if old.set == set.id { "another answer to the same question took its place" } else { "an answer to its next question took its place" };
                self.not_in(&set.session, &old, why);
            }
        } else if by_user {
            match self.type_in(&set.session, r, text.clone(), t.as_ref(), false)? {
                Went::In(g) => going = g,
                Went::Waits => (queued, waits) = (true, true),
                Went::Not => return Ok(landed::answered(set, &text)),
            }
        } else {
            match self.type_own(&set.session, r, &text)? {
                Went::In(_) => {}
                Went::Waits => (queued, waits) = (true, true),
                Went::Not => bail!(Late(format!("already answered: another answer to {} is going in", set.id))),
            }
        }
        let ev = Ev::Reply { queued };
        // The user's answer: a card a brain raised about this session that it settles closes with
        // it, as when they type in its terminal: the session got the answer once, and nothing sends
        // it again from a card left behind. (Never on the tower's own answer. One typed now: once
        // it is there, `is_in`.)
        if by_user && queued && let Some(d) = self.decisions.get() {
            d.answered_its_question(&set.session, &set.name, &asked_line(set), &text);
        }
        let done = {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // (With its card, in one save.)
            if !by_user && !queued {
                i.own_is_in(&set.id);
            }
            match i.sets.iter_mut().find(|s| s.id == set.id) {
                Some(s) => {
                    // (One that waits for a panel is on its card already, `back_to_wait`.)
                    if !waits && let Err(e) = card::apply(s, &ev) {
                        eprintln!("[questions] {}: {e}", set.id);
                    }
                    s.answered_with = text.clone();
                    s.clone()
                }
                // Closed meanwhile; the reply went in (or waits) all the same.
                None => {
                    let mut s = set.clone();
                    let _ = card::apply(&mut s, &ev);
                    s.answered_with = text.clone();
                    s
                }
            }
        };
        self.publish();
        self.event("update", Some(&done), &done.id);
        if let Some(g) = going {
            self.look_first(&g);
        }
        // Answered: the card goes (the reply shows in the session).
        let (me, a, id) = (self.clone(), set.session.clone(), set.id.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(me.waits.card_ms));
            // (Taken back meanwhile, it is open again and stays.)
            me.close_where(&a, |s| s.id == id && s.state.answered_here(), |_| CloseWhy::AnsweredHere, true);
        });
        Ok(done)
    }
}

/// Herdr said nothing about `address` (`why`): nobody knows how its session is, so nothing was
/// typed there, and nothing is taken for over.
fn no_word(address: &str, why: &str) -> &'static str {
    eprintln!("[questions] {address}: Herdr doesn't say how it is ({why}); nothing is typed");
    "Herdr doesn't answer right now, so nothing was typed"
}

/// Types a reply into a session as the user would (no note saying who sent
/// it), only while it is idle or done (read again just before), without
/// control characters, and never at the same time as other keys for it. The
/// user's own answer: when the session's screen took it instead of the
/// session, it is typed a second time (`until_in`).
///
/// `hc::NotFree`: somebody else is at its terminal, for longer than this
/// waits (the radar's round has the other sessions too). It goes in later.
fn type_into(address: &str, text: &str) -> Result<()> {
    super::aside::make_way(address)?;
    let _typing = hc::typing_within(address, hc::SOON)?;
    let from = super::arrived::places(address);
    let typed = questions::clean_text(text);
    // (A side question may have gone in since, or something took the first try.)
    let go = || {
        super::aside::still_free(address)?;
        type_once(address, text)
    };
    until_in(go, || super::arrived::arrived_behind(address, &typed, &from).unwrap_or(None))
}

/// Types a reply (`go`: whether a turn started on it). When none did and
/// the transcript says that it isn't there (`look`), once more: what took it
/// is gone, mostly. An error when the session took neither (`NotStarted`: it
/// was typed, and may come late). (One that comes only after the second was typed stands there twice. Both stay noted as the
/// tower's, `type_once`, so it is one answer.)
fn until_in(go: impl Fn() -> Result<bool>, look: impl Fn() -> Option<bool>) -> Result<()> {
    let there = || super::arrived::wait(&look, super::arrived::WITHIN_NOT_STARTED);
    if go()? || there() != Some(false) {
        return Ok(());
    }
    eprintln!("[questions] a reply was typed, and its session didn't take it: once more");
    match go() {
        Ok(true) => Ok(()),
        Ok(false) if there() != Some(false) => Ok(()),
        Ok(false) => Err(anyhow::Error::new(NotStarted).context("it was typed twice, and the session took neither")),
        // It isn't free any more: at work on the first one, when that came after all.
        Err(_) if there() == Some(true) => Ok(()),
        // (Not as it says it, `AtWork`: the first one was typed, and may come late.)
        Err(e) => Err(anyhow::anyhow!("{e:#}").context(NotStarted)),
    }
}

/// Types it once. Whether hc saw the session start on it.
fn type_once(address: &str, text: &str) -> Result<bool> {
    let status = match hc::lookup(address) {
        hc::Lookup::Found(t) => hc::status_live(&t),
        hc::Lookup::Gone => SessionStatus::Gone,
        hc::Lookup::Unreachable(e) => bail!(no_word(address, &e)),
    };
    let args = send_args(address, &questions::clean_text(text), &status)?;
    // Written down before it is typed: the prompt its hook reports is the tower's reply, not the user's.
    let id = super::typed::note(address, text, "reply");
    let out = std::process::Command::new(crate::config::hc_bin())
        .args(&args)
        .env_remove("HC_TERMINAL_ID")
        .env_remove("HC_SCOPE")
        .stdin(std::process::Stdio::null())
        .output();
    let ok = out.as_ref().is_ok_and(|o| o.status.success());
    super::typed::done(id, ok);
    let out = out?;
    if !out.status.success() {
        bail!("hc send: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(hc::started(&String::from_utf8_lossy(&out.stdout)))
}

/// A reply wasn't typed, not a key of it: its session works.
#[derive(Debug)]
struct AtWork(String);

impl std::fmt::Display for AtWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is {} now", self.0, SessionStatus::Working)
    }
}

impl std::error::Error for AtWork {}

/// `hc send`'s arguments for a reply to a session whose status is `status`
/// now: only idle or done takes one (idle: hc checks it again as it types,
/// with `--if idle`). `--` before the terminal and the text, so a reply like
/// "- yes" isn't taken for a flag.
fn send_args(address: &str, text: &str, status: &SessionStatus) -> Result<Vec<String>> {
    let mut args = vec!["send".to_string(), "--json".to_string()];
    match status {
        SessionStatus::Idle => args.extend(["--if".to_string(), "idle".to_string()]),
        SessionStatus::Done => {}
        SessionStatus::Gone | SessionStatus::Exited | SessionStatus::Starting => bail!("{address} isn't there any more"),
        SessionStatus::Working => return Err(AtWork(address.into()).into()),
        s => bail!("{address} is {s} now"),
    }
    args.extend(["--".to_string(), address.to_string(), text.to_string()]);
    Ok(args)
}

/// Whether the prompt `address` works on now (at turn count `turn`) is not
/// the user's: the tower is typing into it or just was, the send queue typed
/// a message in while it worked that it hasn't taken yet, or its hook said
/// so about this stretch of work.
fn not_the_users(i: &Inner, address: &str, turn: Option<u64>, now: u64) -> bool {
    if super::typed::typed_lately(address, TYPED_MS) || super::sendq::typed_in_while_working(address) {
        return true;
    }
    i.not_users.get(address).is_some_and(|(at, was)| match (*was, turn) {
        (Some(a), Some(b)) => a == b,
        _ => now.saturating_sub(*at) <= TYPED_MS,
    })
}

/// The last message a session wrote: its transcript (Claude Code here), else its screen.
/// What a session said at the end of the turn that ended at `ended_ms`:
/// its Stop hook's message (exactly that turn's), waited for a moment since
/// Herdr can see the turn end first; else its transcript or screen. (Read
/// right at the end, the transcript can lack the turn's last message, or
/// still end with the one before.)
fn turn_message(address: &str, t: &Value, ended_ms: u64) -> Option<String> {
    let since = ended_ms.saturating_sub(5_000);
    for _ in 0..6 {
        if let Some(said) = super::sessions::registry().said_since(address, since) {
            return Some(said);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    last_message(address, t)
}

/// What this machine's Claude Code session's turn said and its `gh pr
/// create` printed (`prs::turn_text`), from its transcript; empty otherwise.
fn turn_transcript(address: &str, t: &Value) -> String {
    if hc::agent_app(t).as_deref() == Some("claude-code")
        && !address.contains('/')
        && let Some(pid) = t["foreground"]["pid"].as_u64()
        && let Some(j) = questions::transcript_of(pid as u32)
    {
        return crate::prs::turn_text(&j);
    }
    String::new()
}

/// A turn that ended (`Asks::finished`): whose it was, and what it said.
struct TurnEnd {
    address: String,
    name: String,
    space: Option<String>,
    /// Its last message, and all the turn said with the PRs it opened (`turn_transcript`).
    message: String,
    turn: String,
    context: String,
    created_ms: Option<u64>,
    /// A watch's report told the brain of its wait.
    watched: bool,
    /// The user typed the turn in the session's own terminal.
    own: bool,
    /// The tower whose instruction started it (`Asks::asked_first`).
    tower: Option<String>,
}

/// What the end of a turn asks beside the merge of its open PRs.
#[derive(Debug, PartialEq)]
enum Beside {
    /// Nothing: their merge card is all of it.
    Nothing,
    /// A question: the brain reads the message.
    Question,
    /// This sentence asks for something, or may: the brain reads whether it
    /// is more than the merge.
    Maybe(String),
}

/// What `message` asks beside the merge of the PRs its turn ended on
/// (`open`); `waits`: the request heard in it. Their merge card stands for the
/// merge of one of them and for nothing else, so a PR in a message never
/// keeps a question from the user: "PR #12 is open. Should the old prices
/// stay?" asks, and "Please merge dev into main" is not #12's merge. In doubt
/// there is something, and the brain reads it before the user gets a card: one
/// too many costs a look, one too few a question nobody hears.
fn beside_merges(message: &str, waits: Option<&str>, open: &[crate::prs::Pr]) -> Beside {
    let asks = |r: &str, p: &crate::prs::Pr| crate::decisions::merge_ask(r, message, &p.repo, p.number, &p.base);
    // ("Please review and merge #12": they look at it on its merge card, which a draft doesn't have.)
    let looks = |r: &str, p: &crate::prs::Pr| !p.draft && crate::decisions::review_and_merge(r).is_some_and(|r| asks(&r, p));
    let theirs = |r: &str| open.iter().any(|p| asks(r, p) || looks(r, p));
    if let Some(r) = waits.filter(|r| !theirs(r)) {
        return Beside::Maybe(r.to_string());
    }
    if questions::looks_like_question(message) {
        return Beside::Question;
    }
    // Asked before the merge: "Please confirm the price list. Please merge #12."
    let other = |all: Vec<String>| all.into_iter().find(|r| !theirs(r));
    let asked = waits.and_then(|_| other(questions::waits_all(message)));
    asked.or_else(|| questions::may_wait(message)).or_else(|| other(questions::may_wait_all(message))).map_or(Beside::Nothing, Beside::Maybe)
}

/// What is said of a session's turn that ended on open PRs: they wait for
/// the user's merge (from the chip in the chat). Each is said to be opened
/// by its own session (`name` only for one whose session isn't known), not
/// by the one whose turn mentioned it.
pub fn pr_line(name: &str, open: &[crate::prs::Pr]) -> String {
    let mut by: Vec<(String, Vec<String>)> = vec![];
    for p in open {
        let trouble = match (p.checks.state.as_str(), p.mergeable.as_str()) {
            (_, "conflicting") => ", but it has conflicts".to_string(),
            ("failing", _) => format!(", but {}", p.checks_line()),
            _ => String::new(),
        };
        let one = format!("PR #{} into {}{trouble}", p.number, if p.base.is_empty() { "?" } else { &p.base });
        let who = if p.name.is_empty() { name.to_string() } else { p.name.clone() };
        match by.iter_mut().find(|(w, _)| *w == who) {
            Some((_, each)) => each.push(one),
            None => by.push((who, vec![one])),
        }
    }
    let it = if open.len() == 1 { "it waits" } else { "they wait" };
    let said: Vec<String> = by.iter().map(|(who, each)| format!("{who} opened {}", each.join(" and "))).collect();
    format!("{}: {it} for your merge, in the chat", said.join("; "))
}

fn last_message(address: &str, t: &Value) -> Option<String> {
    // A row of `hc ls` (the radar's look) has no foreground process: the terminal itself has.
    let full = if t["foreground"]["pid"].is_null() && !address.contains('/') { hc::get(address) } else { None };
    let t = full.as_ref().unwrap_or(t);
    let claude_here = hc::agent_app(t).as_deref() == Some("claude-code") && !address.contains('/');
    let transcript = || questions::transcript_of(t["foreground"]["pid"].as_u64().filter(|_| claude_here)? as u32);
    if let Some(j) = transcript() {
        // Esc: the user is at its prompt, and it asked nothing. What its screen says then
        // ("Interrupted · What should Claude do instead?") was twice a card for them, 22 Dec.
        if questions::stopped_by_user(&j) {
            return None;
        }
        if let Some(text) = questions::last_assistant_text(&j) {
            return Some(text);
        }
    }
    let shown = |o: Result<hc::Output>| o.ok().filter(|o| o.code == 0).map(|o| o.stdout);
    said_on_screen(shown(hc::screen(address)), |screen| {
        if claude_here {
            // (Read again: it may have been a moment behind.)
            questions::text_shown(&transcript()?, screen)
        } else {
            questions::message_from_screen(&shown(hc::history(address, 60))?)
        }
    })
}

/// What a session said at the end of its turn, from its `screen`. Does its
/// message begin above that: the whole of it (`whole`), else what of it shows.
fn said_on_screen(screen: Option<String>, whole: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    let screen = screen?;
    if questions::stopped_on_screen(&screen) {
        return None;
    }
    questions::message_from_screen(&screen).or_else(|| whole(&screen)).or_else(|| questions::end_of_message(&screen))
}

/// A Bash prompt whose whole command is known: what speaks against a yes
/// of the tower's (its shell lines, what Claude Code says of it), and what
/// its reader is asked.
/// What the rule says of a set's command (None: harmless as far as it
/// goes), what its reader is asked, and the temporary files of its
/// session's own that it deletes.
fn command_question(set: &QuestionSet) -> Option<(Option<String>, String, Vec<String>)> {
    if set.kind != "claude-permission" || set.command.is_empty() {
        return None;
    }
    let (r, question) = crate::command::question(&set.command, true, &set.dir, &crate::calls::notes(&set.detail), &set.own);
    Some((Some(set.held.clone()).filter(|h| !h.is_empty()).or(r.doubt), question, r.removes))
}

/// What the session `address` asks now, read from its screen (and its
/// transcript for Claude's questions). None: not blocked on a dialog it reads.
/// A question set's id (`q` and 12 hex digits, see `questions::id_of`), not a session's address.
pub(super) fn is_set_id(s: &str) -> bool {
    s.len() == 13 && s.starts_with('q') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// The dialog on a blocked session's screen (`text`) that is the user's or
/// the brain's to answer. A usage limit's own menu ("Stop and wait for
/// limit to reset", "Switch to usage credits") isn't, while the failover
/// runs (`failover`): it moves the session or has it wait, and says so in
/// one line (`failover::at_limit`). That menu became readable when Claude
/// Code's key hints went lower case.
fn dialog_on(text: &str, failover: bool) -> Option<questions::Screen> {
    let screen = questions::parse_screen(text)?;
    (screen.kind != "menu" || !failover || !super::failover::limit_on_screen(text)).then_some(screen)
}

/// What a session's terminal shows, looked at once.
pub enum Shown {
    /// A dialog, read.
    Dialog(Box<QuestionSet>),
    /// It waits on something the tower can't read (its terminal).
    Unread(Value),
    /// No dialog: it does something else, or is gone.
    Nothing,
    /// Herdr said nothing (too slow, not running): neither answered nor gone.
    Unknown(String),
}

/// The dialog a session waits on, when it can be read.
pub fn detect(address: &str) -> Option<QuestionSet> {
    match look(address) {
        Shown::Dialog(set) => Some(*set),
        _ => None,
    }
}

fn look(address: &str) -> Shown {
    // When the screen was read: a set read before its dialog was answered in the terminal is stale.
    let read_ms = crate::history::now_ms();
    let t = match hc::lookup(address) {
        hc::Lookup::Found(t) => t,
        hc::Lookup::Gone => return Shown::Nothing,
        hc::Lookup::Unreachable(e) => return Shown::Unknown(e),
    };
    if hc::status(&t) != SessionStatus::Blocked {
        return Shown::Nothing;
    }
    let screen = hc::run(&["read", address]).ok().map(|o| o.stdout);
    match screen.and_then(|text| read_dialog(address, &t, &text, read_ms)) {
        Some(set) => Shown::Dialog(Box::new(set)),
        None => Shown::Unread(t),
    }
}

/// Herdr says that the session asks a question of its own: its hook heard Claude Code ask for `AskUserQuestion`.
fn asks_a_question(status: &Value) -> bool {
    status["kind"] == "question" || status["msg"].as_str().is_some_and(|m| m.trim_start().starts_with("answer: "))
}

/// What a blocked Claude Code session shows on its screen (`text`), with the questions of its open `AskUserQuestion`
/// call, where that is what it shows (`asked` looks for them in its transcript).
///
/// Whether it is a question comes from there and from `status` (Herdr's), before any word on the screen: a question
/// never becomes a permission, however its dialog looks. Matched to the screen, it is answered from here; else it
/// shows whole, to be answered in the session. `covered`: something of the user's stands in front of it (a side chat).
/// While the question is open, a permission's prompt is one only if it asks nothing the question does ("Do you want
/// to …?" with other words: a helper's too), or if its message has a command that waits as well and Herdr says so.
fn claudes_dialog(
    text: &str,
    status: &Value,
    failover: bool,
    asked: impl FnOnce() -> Option<questions::Asked>,
    covered: impl FnOnce() -> bool,
) -> Option<(questions::Screen, Option<Vec<questions::Tab>>)> {
    let screen = dialog_on(text, failover);
    let its = asks_a_question(status);
    let kind = screen.as_ref().map_or("", |s| s.kind.as_str());
    let prompt = matches!(kind, "permission" | "plan");
    let approves = status["kind"] == "permission" || status["msg"].as_str().is_some_and(|m| m.trim_start().starts_with("approve "));
    match asked() {
        Some(questions::Asked { tabs, beside }) => match questions::asked_on(text, &tabs) {
            Some(s) => Some((s, Some(tabs))),
            None if !its && prompt && screen.as_ref().is_some_and(|s| !questions::one_of_them(&s.question, &tabs)) => screen.map(|s| (s, None)),
            None if !its && approves && beside => screen.map(|s| (s, None)),
            None if covered() => None,
            None => Some((questions::unmatched(&tabs), Some(tabs))),
        },
        // Its call isn't in the transcript (yet): a question by its look, or by nothing at all. Or that question is
        // over, and the prompt after it stands there already, whole.
        None => screen.filter(|s| !its || matches!(s.kind.as_str(), "ask" | "review") || prompt && !s.cut).map(|s| (s, None)),
    }
}

fn read_dialog(address: &str, t: &Value, screen_text: &str, read_ms: u64) -> Option<QuestionSet> {
    let failover = super::failover::get().is_some();
    let app = hc::agent_app(t).unwrap_or_default();
    let (screen, transcript) = if app == "claude-code" {
        let asked = || t["foreground"]["pid"].as_u64().and_then(|p| questions::transcript_of(p as u32)).and_then(|j| questions::transcript_questions(&j));
        let covered = || super::aside::needs_nobody(address, Some(screen_text)) || behind_a_line(screen_text);
        claudes_dialog(screen_text, &t["status"], failover, asked, covered)?
    } else {
        (dialog_on(screen_text, failover)?, None)
    };
    let addr = t["address"].as_str().unwrap_or(address).to_string();
    let context = crate::history::jobs(&crate::history::load()).into_iter().find(|j| j.session == addr && j.open()).map(|j| j.title).unwrap_or_default();
    let msg = t["status"]["msg"].as_str().unwrap_or("");
    let mut set = questions::build(&addr, &hc::spoken_name(t), app == "codex", &screen, transcript, msg, &context);
    // A Bash prompt: its whole command from the transcript (the screen may
    // have scrolled its start away), when it is the one the screen shows.
    if set.kind == "claude-permission"
        && app == "claude-code"
        && let Some(path) = t["foreground"]["pid"].as_u64().and_then(|p| questions::transcript_path_of(p as u32))
        && let Some(call) = crate::calls::asked(&path, &set.detail)
    {
        let helper = call.transcript.clone();
        questions::set_command(&mut set, call);
        // What it may delete without asking: its own temporary files.
        if crate::command::may_remove(&set.command) {
            set.own = crate::calls::own(&path, Some(&helper));
        }
    }
    set.at_ms = read_ms;
    set.created_ms = hc::created_ms(t);
    set.space = crate::spaces::space_of(t);
    Some(set)
}

/// `text` names PR `number` of `repo`: its link, or `#<number>` as a word
/// ("#786", not "#7860"); the repo's link names that repo only.
/// A question set a merge of `repo#number` settles: each of its questions
/// still open names the PR in what it asks (its title, for a set with no
/// question of its own). What its options, its detail or the session's
/// message mention in passing doesn't make it the PR's: 19 Nov, t1mv's
/// dialog asked "Release scope" (#1578, #1574; one option said "#1580 if you
/// include it") and "File order" (#1580), and #1580's merge settled both,
/// so the release question left the user's queue while the dialog waited
/// on its screen.
pub fn about_pr(set: &QuestionSet, repo: &str, number: u64) -> bool {
    let open: Vec<&str> = set.tabs.iter().filter(|t| !t.answered).map(|t| t.question.trim()).filter(|q| !q.is_empty()).collect();
    if open.is_empty() {
        return set.tabs.iter().all(|t| t.answered || t.question.trim().is_empty()) && names_pr(&set.title, repo, number);
    }
    open.iter().all(|q| names_pr(q, repo, number))
}

/// All that a "waits for you" set asks: its title and its questions.
fn wait_words(set: &QuestionSet) -> String {
    format!("{} {}", set.title, set.tabs.iter().map(|t| t.question.as_str()).collect::<Vec<_>>().join(" "))
}

/// A "waits for you" set that is wholly the merge of `repo`#`number` into
/// its `base`, as the tower's hold of a wait under review reads it (`decisions::merge_asked`):
/// the PR may be named in its message only. Its merge card takes it in, and
/// its merge settles it.
pub fn merge_wait(set: &QuestionSet, repo: &str, number: u64, base: &str) -> bool {
    if !questions::is_wait(&set.reason) {
        return false;
    }
    let message = if set.message.is_empty() { &set.detail } else { &set.message };
    crate::decisions::merge_asked(&set.reason, &wait_words(set), set.tabs.len(), message, repo, number, base)
}

pub fn names_pr(text: &str, repo: &str, number: u64) -> bool {
    let n = number.to_string();
    if text.contains(&format!("github.com/{repo}/pull/{n}")) && !text.contains(&format!("github.com/{repo}/pull/{n}0")) {
        return true;
    }
    let hash = format!("#{n}");
    text.match_indices(&hash).any(|(i, _)| {
        let after = text[i + hash.len()..].chars().next();
        let before = text[..i].chars().next_back();
        !after.is_some_and(|c| c.is_ascii_digit()) && !before.is_some_and(|c| c.is_alphanumeric())
    })
}

/// How a set that is over ended, for the decision it stood in.
fn ended_as(p: &QuestionSet) -> crate::decisions::State {
    use crate::decisions::State;
    match &p.state.phase {
        Phase::Dismissed | Phase::Closed { why: CloseWhy::Dismissed } => State::Dismissed,
        Phase::Closed { why: CloseWhy::AnsweredHere | CloseWhy::AnsweredElsewhere | CloseWhy::Unblocked | CloseWhy::Settled { .. } } => State::Answered,
        _ => State::Stopped,
    }
}

/// Something was asked of the session: an instruction waits for it in the
/// queue, or it is on an agenda task (other than one that itself told it to
/// wait for instructions).
pub(super) fn has_work(address: &str) -> bool {
    if super::sendq::waiting_counts().get(address).copied().unwrap_or(0) > 0 {
        return true;
    }
    super::agendas::working_on(address).is_some_and(|asked| !questions::ready_only(&asked))
}

/// Idle is not blocked: a turn's end that only says the session is ready
/// (`questions::ready_only`), from a session nothing was asked of. It is no
/// wait for the user: no card, no alert, no decision.
pub fn idle_ready(address: &str, message: &str) -> bool {
    questions::ready_only(message) && !has_work(address)
}

/// The one-line notice for a blocked session, from herdr-core's status
/// (`kind`, `msg`): what it asks, in plain words.
pub fn blocked_notice(name: &str, status: &Value) -> String {
    let msg = status["msg"].as_str().unwrap_or("").trim();
    let kind = status["kind"].as_str().unwrap_or("");
    let short = |s: &str, n: usize| -> String {
        let s = s.trim();
        if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>().trim_end()) }
    };
    if let Some(q) = msg.strip_prefix("answer: ") {
        // "Which database? (Postgres · SQLite)": the question, not the options.
        let q = q.split(" (").next().unwrap_or(q);
        return format!("{name} asks: {}", short(q, 120));
    }
    if msg == "approve plan" {
        return format!("{name} has a plan ready for you to approve");
    }
    if let Some(rest) = msg.strip_prefix("approve ") {
        return match rest.split_once(": ") {
            Some(("Bash", cmd)) => format!("{name} asks to run {}", short(cmd, 80)),
            Some(("Edit" | "Update" | "Write" | "MultiEdit" | "NotebookEdit", path)) => format!("{name} asks to edit {}", edited(path)),
            Some(("WebFetch", url)) => format!("{name} asks to open {}", short(url, 60)),
            Some((tool, what)) => format!("{name} asks to use {tool}: {}", short(what, 80)),
            None => format!("{name} asks to {}", short(rest, 80)),
        };
    }
    if kind == "question" {
        return format!("{name} has questions");
    }
    format!("{name} needs you")
}

/// The file a blocked edit names, for a card: its name, never the whole
/// path. Herdr's status line cuts a long path short ("…/claude-profiles/
/// 4c1e9b2a-000…"), so a cut one is said by where it is: Claude's own notes,
/// or only "a file".
/// `[scoring]` as config.toml says now (the defaults in tests, which never read it).
fn thresholds() -> crate::scoring::Thresholds {
    if cfg!(test) {
        return crate::scoring::Thresholds::default();
    }
    crate::config::Config::load().map(|c| c.scoring).unwrap_or_default()
}

/// Where a session's PR would go (`questions::PrPlace`), from its folder:
/// its branch, its plan's base for the repository (`plans::planned_base`)
/// else its dev branch on origin, and origin's default branch. None in tests,
/// or without a branch and a base.
fn pr_place_of(set: &QuestionSet, live: &[serde_json::Value]) -> Option<questions::PrPlace> {
    let cwd = cwd_of(&set.session)?;
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(&cwd).args(args).output().ok()?;
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !out.is_empty()).then_some(out)
    };
    let branch = git(&["branch", "--show-current"])?;
    let default = git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).map(|d| d.trim_start_matches("origin/").to_string()).unwrap_or_default();
    let repo = git(&["remote", "get-url", "origin"]).unwrap_or_default();
    let planned = set.space.as_deref().and_then(|space| crate::plans::planned_base(live, space, &repo));
    let base = planned.or_else(|| ["dev", "develop", "development"].iter().find(|b| git(&["rev-parse", "--verify", "-q", &format!("refs/remotes/origin/{b}")]).is_some()).map(|b| b.to_string()))?;
    Some(questions::PrPlace { branch, base, default })
}

/// Keeps the user's answers by what is asked (nothing without a file: tests).
fn keep_standing(s: &(crate::standing::Standing, Option<std::path::PathBuf>)) {
    if let Some(p) = &s.1
        && let Err(e) = s.0.save(p)
    {
        eprintln!("[questions] can't keep your answers in {}: {e:#}", p.display());
    }
}

/// What the tower's records say of a dev deploy `set` asks for
/// (`deploys::Place`): the PRs it follows, the release tracks, the
/// repository the session works in, and the workflow a prompt would run, as
/// dev has it. Nothing in tests.
fn deploy_place_of(set: &QuestionSet, tracks: &serde_json::Value) -> crate::deploys::Place {
    if cfg!(test) {
        return crate::deploys::Place::default();
    }
    let named = crate::deploys::asked(set).map(|a| a.prs).unwrap_or_default();
    let cwd = cwd_of(&set.session);
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(cwd.as_deref()?).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let here = git(&["remote", "get-url", "origin"]).and_then(|u| crate::deploys::repo_of(&u));
    let all = crate::prs::daemon().map(|p| p.list()).unwrap_or_default();
    let mut at = crate::deploys::Place::of(&named, &set.session, set.space.as_deref(), here.as_deref(), &all, tracks, crate::history::now_ms());
    if let Some(w) = questions::whole_command(set).and_then(|c| crate::deploys::workflow_in(&c))
        && w.chars().all(|c| c.is_alphanumeric() || "._-".contains(c))
    {
        at.workflow = git(&["show", &format!("origin/dev:.github/workflows/{w}")]).unwrap_or_default();
    }
    at
}

/// A session's turn count now, when Herdr says (tests ask no Herdr).
fn turn_now(session: &str) -> Option<u64> {
    if cfg!(test) { None } else { hc::get(session).as_ref().and_then(hc::turn) }
}

/// `set` as the question it puts, without the message it came at the end of
/// (a card the user answered: what it asked, for `deploys::asked`).
fn one_question(set: &QuestionSet) -> Option<QuestionSet> {
    (set.tabs.len() == 1).then(|| QuestionSet { detail: if set.kind == "text" { String::new() } else { set.detail.clone() }, message: String::new(), ..set.clone() })
}

/// What `answers` chose, in words: each option's label (a recommendation's,
/// when its reply is the answer), or the user's own words.
fn chosen(set: &QuestionSet, answers: &[Answer]) -> Vec<String> {
    answers
        .iter()
        .map(|a| {
            let tab = set.tabs.get(a.tab);
            if let Some(o) = a.choice.as_u64().and_then(|n| tab?.options.get(n as usize)) {
                return o.label.clone();
            }
            let rec = set.recommendations.iter().flatten().filter(|r| r.tab == a.tab).flat_map(|r| r.options.iter()).find(|o| o.choice == a.choice);
            match rec {
                Some(o) => o.label.clone(),
                None => a.choice["other"].as_str().or_else(|| a.choice["spoken"].as_str()).or_else(|| a.choice.as_str()).map(String::from).unwrap_or_else(|| a.choice.to_string()),
            }
        })
        .collect()
}

/// The folder a session works in (its risk floor's project), when Herdr says.
fn cwd_of(session: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let t = crate::hc::get(session)?;
    t["foreground"]["cwd"].as_str().or(t["cwd"].as_str()).map(String::from)
}

fn edited(path: &str) -> String {
    let path = path.trim();
    if path.ends_with('…') || path.ends_with("...") {
        let claude = ["/.claude/", "/.claude-accounts/", "claude-profiles/", "/memory/"].iter().any(|d| path.contains(d));
        return if claude { "its Claude notes".into() } else { "a file".into() };
    }
    let name = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or(path);
    if name.chars().count() <= 60 { name.to_string() } else { format!("{}…", name.chars().take(60).collect::<String>()) }
}

/// A first-run question on a session's screen: may it trust its folder?
#[derive(Debug, Clone, PartialEq)]
pub enum Trust {
    /// The tower made its folder for it (`made_for`): the tower says yes itself.
    Answer,
    /// Any other folder: the user's to answer, named plainly (`trust_line`).
    Ask,
}

/// The folder-trust question `screen` shows, if it shows one, and whose it
/// is to answer for a session in `folder`. 26 Nov (a launched film space):
/// a launched session's worktree held it, and the user got "needs you", "is
/// waiting for you" and "it shows something the tower can't read" before
/// the brain said yes.
pub fn trust_prompt(screen: &str, folder: &str) -> Option<Trust> {
    trust_prompt_in(screen, folder, &crate::reviews::folders_dir())
}

/// `trust_prompt`, with the reviewers' own folders in `reviews`.
fn trust_prompt_in(screen: &str, folder: &str, reviews: &Path) -> Option<Trust> {
    crate::brain::trust_keys(screen, true)?;
    Some(if made_for(folder, reviews).is_some() { Trust::Answer } else { Trust::Ask })
}

/// What the tower made `folder` as, in the words its yes is recorded with;
/// None: it didn't make it, and trusting it is the user's to say.
///
/// - A space's worktree of a repo the user gave it (`worktrees::repo_of`).
/// - A reviewer's own folder, right in `reviews` (`reviews::folders_dir`):
///   what it may do there is the tower's own file (`reviewer_settings`). 17
///   Dec: 28 reviewers asked the user about theirs, one by one. Told by the
///   folder, not by the reviewer's label: that is set once `tower start` is
///   back, and the question can be read before. What a reviewer puts inside
///   (a clone of a repo) isn't the tower's.
fn made_for(folder: &str, reviews: &Path) -> Option<&'static str> {
    let folder = Path::new(folder);
    if crate::worktrees::repo_of(folder).is_some() {
        return Some("it is the worktree the tower made for it");
    }
    // Herdr gives the folder as the system has it, past any link in the way to the state folder.
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    (real(folder).parent()? == real(reviews)).then_some("it is the folder the tower made for its review")
}

/// What a session that asks to trust its folder asks, in a card's words:
/// Something is half typed in the side chat on `screen`, and a prompt of the session's waits behind that.
fn behind_a_line(screen: &str) -> bool {
    super::progress::chat(screen).is_some_and(|c| c.request)
}

/// "Asks whether to trust its folder site" (the folder by its name, never the whole path).
pub fn trust_line(folder: &str) -> String {
    let name = std::path::Path::new(folder.trim_end_matches('/')).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.is_empty() { "Asks whether to trust its folder".into() } else { format!("Asks whether to trust its folder {name}") }
}

/// A blocked session's notice and its card's title, from its status and,
/// when the status says nothing ("needs you" alone), from its `screen`:
/// an expired login says so and names the account it runs on (`account`,
/// asked only then). 27 Nov (a homepage mockup space): a session showed
/// "Login reached its time limit · Please run /login", and its card only
/// said "it shows something the tower can't read".
pub fn read_blocked(name: &str, status: &Value, screen: &str, account: impl FnOnce() -> Option<String>) -> (String, String) {
    let (notice, title) = (blocked_notice(name, status), blocked_title(status));
    let says = notice != format!("{name} needs you");
    // (Herdr knows what it asks, and its screen doesn't show it.)
    if behind_a_line(screen) {
        let what = if says { title } else { "Needs you: a request waits".to_string() };
        let title = format!("{what}, behind what is half typed in its side chat: ctrl+x tab there shows it");
        return (said_by(name, &title), title);
    }
    if says {
        return (notice, title);
    }
    // (It is blocked, so something waits behind that panel, whatever words say so.)
    if super::progress::panel(screen).is_some() {
        let title = "Needs you: a request waits behind the side question open there. Close that panel to see it".to_string();
        return (said_by(name, &title), title);
    }
    read_failed(name, screen, account).unwrap_or((notice, title))
}

/// A session whose turn ended on an error, or that is blocked on what its
/// status doesn't say: when its `screen` shows a login it can't use any
/// more (`login_expired`), the notice and the card's title that say so,
/// with the account it runs on (`account`, asked only then). None: its
/// screen says nothing of a login ("hit an error", as before). A failed
/// sign-in ends the turn: Herdr calls the session's status an error, and
/// the user heard only "hit an error" of it.
pub fn read_failed(name: &str, screen: &str, account: impl FnOnce() -> Option<String>) -> Option<(String, String)> {
    login_expired(screen).then(|| {
        let title = login_line(account().as_deref());
        (said_by(name, &title), title)
    })
}

/// A session whose turn ended on an error, as the user hears it: that it
/// needs them to log in again (`read_failed`), else "<name> hit an error".
pub fn error_notice(name: &str, screen: &str, account: impl FnOnce() -> Option<String>) -> String {
    read_failed(name, screen, account).map_or_else(|| format!("{name} hit an error"), |(notice, _)| notice)
}

/// Claude Code's expired-login screen, in its last lines. What scrolled up
/// from the conversation doesn't count.
/// - "Login reached its time limit · Please run /login", "Not logged in ·
///   Please run /login", an expired OAuth token.
/// - What it says now, after "Failed to authenticate:" (read in Claude
///   Code 2.1.352 and 2.1.353): "OAuth token revoked. Log in again.",
///   "your claude.ai login expired", "this login reached its time limit
///   and cannot be renewed".
///
/// "Log in again" alone isn't it: the account dialog of a session resumed
/// under another login says "log in again as the account that started
/// it", and a locked keychain "unlock it and log in again".
pub fn login_expired(screen: &str) -> bool {
    let lines: Vec<String> = screen.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(12)..].iter().any(|l| {
        l.contains("login reached its time limit")
            || l.contains("please run /login")
            || (l.contains("oauth token") && (l.contains("expired") || l.contains("revoked")))
            || (l.contains("failed to authenticate") && l.contains("login expired"))
    })
}

/// What a session whose login expired needs, in a card's words, with the
/// account it runs on: "Needs you to log in again: its login to the
/// account work expired. Run /login in the session".
pub fn login_line(account: Option<&str>) -> String {
    match account.map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => format!("{LOGIN_AGAIN}: its login to the account {a} expired. Run /login in the session"),
        None => format!("{LOGIN_AGAIN}: its Claude login expired. Run /login in the session"),
    }
}

/// How a login card's title starts (`decisions::blocked_hint` knows it by this).
pub const LOGIN_AGAIN: &str = "Needs you to log in again";

/// A card's title said of a session: "Asks …" → "t1wc asks …".
fn said_by(name: &str, title: &str) -> String {
    let mut c = title.chars();
    match c.next() {
        Some(f) => format!("{name} {}{}", f.to_lowercase(), c.as_str()),
        None => name.to_string(),
    }
}

/// A session's folder, as Herdr has it (its foreground's, else its own).
fn folder_of(t: &Value) -> &str {
    t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str()).unwrap_or("")
}

/// What became of a folder-trust question that is the tower's to answer (`trust_ours`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ours {
    /// It is gone: answered, by the tower or by somebody else.
    Answered,
    /// Somebody else is at its terminal, and nothing was pressed: at the next look.
    Later,
    /// It couldn't, or the question is still there: the user's to answer then.
    Users,
}

/// Says yes to the folder-trust question on `address`'s screen (its folder
/// is one the tower made for it, `made_for`), and writes it down.
pub fn trust_ours(address: &str, name: &str, screen: &str, folder: &str) -> Ours {
    let Some(why) = made_for(folder, &crate::reviews::folders_dir()) else { return Ours::Users };
    // (Not for long: the radar's round has the other sessions too.)
    let _typing = match hc::typing_within(address, hc::SOON) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[questions] {address}: its folder-trust question is answered later: {e}");
            return Ours::Later;
        }
    };
    // (As it is now: `screen` may be from before a wait.)
    let screen = &match hc::once_free(address, hc::SOON, |s| crate::brain::trust_keys(s, true).map(|_| s.to_string())) {
        Ok(Some(asks)) => asks,
        Ok(None) => return Ours::Answered,
        Err(e) => {
            eprintln!("[questions] {address}: its folder-trust question isn't answered now ({e:#})");
            return if e.is::<hc::NotFree>() { Ours::Later } else { Ours::Users };
        }
    };
    let press = |keys: &[&str]| {
        let mut args = vec!["keys", address];
        args.extend(keys);
        hc::run(&args).map(|_| ()).map_err(|e| eprintln!("[questions] {address}: couldn't answer its folder-trust question ({e:#})")).is_ok()
    };
    let look = || {
        std::thread::sleep(std::time::Duration::from_millis(800));
        hc::screen(address).ok().filter(|o| o.code == 0).map(|o| o.stdout)
    };
    if !said_yes(screen, press, look) {
        eprintln!("[questions] {address}: its folder-trust question is still there, or nobody can tell: the user's to answer");
        return Ours::Users;
    }
    let shown = std::path::Path::new(folder.trim_end_matches('/')).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let line = format!("{name} asked whether to trust its folder {shown}; the tower said yes: {why}");
    eprintln!("[questions] {address}: {line}");
    crate::history::record_session_as("answered", address, &line, None, true);
    Ours::Answered
}

/// Presses yes on the folder-trust question on `screen` until it is gone
/// (`look`: the screen a moment later; None: it couldn't be read, which says
/// nothing), from where its cursor is each time, up to three times: keys that
/// came before the dialog took any are lost, and nothing would ask again.
/// False: it is still there, or nobody can tell.
fn said_yes(screen: &str, press: impl Fn(&[&str]) -> bool, look: impl Fn() -> Option<String>) -> bool {
    let mut screen = screen.to_string();
    for _ in 0..3 {
        let Some(keys) = crate::brain::trust_keys(&screen, true) else { return true };
        if !press(&keys) {
            return false;
        }
        let Some(now) = (0..3).find_map(|_| look()) else { return false };
        screen = now;
    }
    crate::brain::trust_keys(&screen, true).is_none()
}

/// The same as a decision's title, which names no session (its card shows
/// who): "Asks to run npm test", "Has a plan ready for you to approve".
pub fn blocked_title(status: &Value) -> String {
    let line = blocked_notice("\u{1}", status);
    let rest = line.strip_prefix("\u{1} ").unwrap_or(&line);
    let rest = if rest == "needs you" { "Needs you: it shows something the tower can't read" } else { rest };
    let mut c = rest.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    /// Claude Code's folder-trust question as a reviewer's own folder gets
    /// it (both accounts, 17 Dec), its cursor on "No, exit".
    const REVIEWER_TRUST: &str = " Accessing workspace:\n\n /s/reviews/shop-review-web-12\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team).\n\n Claude Code'll be able to read, edit, and execute files here.\n\n \u{26a0} This folder pre-approves 32 tool permissions in .claude/settings.local.json:\n   Bash(gh pr view:*), Bash(gh pr diff:*), Bash(gh pr checkout:*)\n\n These will apply without asking. Only proceed if you trust this configuration.\n\n Trusting this folder loads .claude/settings.local.json.\n Files here can run code and change settings without asking. Security guide\n\n \u{276f} No, exit\n   Yes, I trust this folder\n\n enter to confirm \u{b7} esc to cancel";

    /// A prompt behind something half typed in a side chat: its card says so, and once it shows it is read, though
    /// Herdr says the same of the session as before.
    #[test]
    fn a_prompt_a_side_chat_hid_is_read_once_it_shows() {
        use crate::daemon::aside::SCREENS;
        use crate::daemon::progress::tests::{IN_CHAT, ROOF, beside};
        let (mut a, _) = asks();
        let looked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = looked.clone();
        a.looks = Arc::new(move |_: &str| {
            n.fetch_add(1, Ordering::SeqCst);
            Shown::Nothing
        });
        let mut waits = vec!["❯ paint the shed"];
        waits.resize(19, "");
        waits.push("  Waiting for your answer… · esc to go back");
        let hidden = beside(&waits, &ROOF, Some("and the door"), IN_CHAT);
        let looks = |screen: &str| {
            SCREENS.lock().unwrap().insert("hd1".into(), screen.into());
            a.look_again();
            looked.load(Ordering::SeqCst)
        };
        assert_eq!(looks("Do you want to proceed?"), 0, "nothing hides one there");
        let t = json!({ "address": "hd1", "state": "live", "status": { "state": "blocked", "kind": "permission", "msg": "approve Bash: npm test" } });
        SCREENS.lock().unwrap().insert("hd1".into(), hidden.clone());
        a.cant_read("hd1", &t, Some(&hidden));
        assert_eq!(looks("Do you want to proceed?"), 0, "they sit in front of it: no card yet");
        crate::daemon::aside::tests::left_alone_there("hd1");
        a.cant_read("hd1", &t, Some(&hidden));
        assert_eq!((looks(&hidden), looks(&hidden)), (0, 0));
        assert_eq!((looks("Do you want to proceed?"), looks("Do you want to proceed?")), (1, 1), "once");
    }

    /// A prompt that couldn't be read, and then can: its card for that goes, so it is one card.
    #[test]
    fn a_prompt_that_can_be_read_after_all_is_one_card() {
        let (mut a, d, _, _) = recording(None);
        let t = json!({ "address": "tw-h9", "state": "live", "status": { "state": "blocked", "kind": "permission", "msg": "approve Bash: npm test" } });
        a.cant_read("tw-h9", &t, Some("nothing anybody knows"));
        let kinds = || d.list(None, false)["decisions"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(kinds(), ["blocked"]);
        let first = d.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
        a.looks = Arc::new(|_: &str| Shown::Dialog(Box::new(dialog_of("tw-h9"))));
        let set = a.refresh("tw-h9").unwrap();
        a.escalate(&set.id, "yours to say");
        assert_eq!((kinds().len(), kinds().contains(&"blocked".to_string())), (1, false));
        assert_eq!(d.get(&first).unwrap().state, crate::decisions::State::Stopped, "and nobody answered it");
        // Herdr says blocked all the while: it stays one card.
        a.refresh("tw-h9").unwrap();
        assert!(!kinds().contains(&"blocked".to_string()));
        // Soon after, one that can't be read again: maybe another one, so it is a new card.
        a.cant_read("tw-h9", &t, Some("nothing anybody knows"));
        let list = d.list(None, false)["decisions"].as_array().unwrap().clone();
        let again = list.iter().find(|d| d["kind"] == "blocked").expect("it has a card again");
        assert_ne!(again["id"], first.as_str());
    }

    /// A side question goes in between the look and the typing: the answer isn't typed into its chat.
    #[test]
    fn an_answer_is_looked_after_once_more_as_it_is_typed() {
        use crate::daemon::aside::{InTheWay, SCREENS};
        use crate::daemon::progress::tests::{IN_CHAT, ROOF, beside};
        let held = hc::typing_within("ty1", hc::SOON).unwrap();
        let typed = std::thread::spawn(|| type_into("ty1", "The blue one."));
        std::thread::sleep(std::time::Duration::from_millis(300));
        SCREENS.lock().unwrap().insert("ty1".into(), beside(&[], &ROOF, None, IN_CHAT));
        drop(held);
        let why = typed.join().unwrap().unwrap_err();
        assert_eq!(why.downcast_ref::<InTheWay>(), Some(&InTheWay::Chat), "{why:#}");
    }

    /// 17 Dec: every reviewer without a checkout of its PR asked the user
    /// whether to trust the folder the tower had just made for it (28 times
    /// in twelve days); only worktrees got the tower's own yes.
    #[test]
    fn the_tower_says_yes_itself_to_trusting_a_folder_it_made() {
        let of = |folder: &str| trust_prompt_in(REVIEWER_TRUST, folder, Path::new("/s/reviews"));
        assert_eq!(of("/s/reviews/shop-review-web-12"), Some(Trust::Answer));
        assert_eq!(of("/s/reviews/shop-review-web-12/"), Some(Trust::Answer));
        assert_eq!(of("/w/.tower-worktrees/shop/web"), Some(Trust::Answer), "a space's worktree, as before");
        assert_eq!(of("/w/.tower-worktrees/shop/review-web-12"), Some(Trust::Answer), "a reviewer's checkout");
        // What the tower didn't make stays the user's: a clone inside, the folders around, a look-alike.
        for folder in ["/s/reviews/shop-review-web-12/repo", "/s/reviews", "/s", "/w/reviews/shop-review-web-12", "/s/reviews/../web", "/w/web", ""] {
            assert_eq!(of(folder), Some(Trust::Ask), "{folder}");
        }
        assert_eq!(trust_prompt_in("Which database?\n \u{276f} 1. Postgres", "/s/reviews/shop-review-web-12", Path::new("/s/reviews")), None);
        // Never a menu of the user's: its options have no numbers (`questions::menu`).
        assert_eq!(dialog_on(REVIEWER_TRUST, true), None);
    }

    /// With key hints in lower case, the menu a usage limit shows ("Stop and
    /// wait for limit to reset", "Switch to usage credits") reads as a
    /// dialog. It is the failover's all the same: it moves the session or
    /// has it wait. Other menus still read while the failover runs.
    #[test]
    fn a_usage_limits_own_menu_is_the_failovers() {
        let limit = fixture("claude-limit-menu.txt");
        assert_eq!(dialog_on(&limit, true), None, "the failover moves it, or has it wait");
        assert_eq!(dialog_on(&limit, false).map(|s| (s.kind, s.options.len())), Some(("menu".into(), 3)), "with no failover: the user's");
        let menu = fixture("claude-unknown-menu.txt").replace("Enter to confirm · Esc to cancel", "enter to confirm · esc to cancel");
        assert_eq!(dialog_on(&menu, true).map(|s| s.question), Some("Use this MCP server?".into()));
    }

    /// The folder as the system has it (Herdr's), and the state folder
    /// behind a link: the same one.
    #[test]
    fn a_reviewers_folder_is_known_behind_a_link() {
        let base = std::env::temp_dir().join(format!("tower-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("state/reviews/shop-review-web-12")).unwrap();
        std::os::unix::fs::symlink(base.join("state"), base.join("link")).unwrap();
        let real = base.join("state/reviews/shop-review-web-12").canonicalize().unwrap();
        assert!(made_for(&real.to_string_lossy(), &base.join("link/reviews")).is_some_and(|w| w.contains("review")));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Keys the dialog didn't take are pressed again, from where its cursor
    /// is; one that never goes is the user's, not a session stuck in silence.
    #[test]
    fn a_yes_that_didnt_go_in_is_pressed_again_and_then_asked() {
        use std::cell::{Cell, RefCell};
        let on_yes = REVIEWER_TRUST.replace(" \u{276f} No, exit\n   Yes", "   No, exit\n \u{276f} Yes");
        let run_seen = |screens: Vec<Option<String>>, works: bool| {
            let (pressed, at) = (RefCell::new(Vec::<String>::new()), Cell::new(0));
            let done = said_yes(
                REVIEWER_TRUST,
                |k| {
                    pressed.borrow_mut().push(k.join(" "));
                    works
                },
                || {
                    at.set(at.get() + 1);
                    screens[(at.get() - 1).min(screens.len() - 1)].clone()
                },
            );
            (done, pressed.into_inner())
        };
        let run = |screens: Vec<String>, works: bool| run_seen(screens.into_iter().map(Some).collect(), works);
        let gone = "\u{276f} \n  \u{23f5}\u{23f5} auto mode on".to_string();
        assert_eq!(run(vec![gone.clone()], true), (true, vec!["down enter".to_string()]));
        // The cursor moved, the enter was lost: only enter the second time.
        assert_eq!(run(vec![on_yes, gone], true), (true, vec!["down enter".to_string(), "enter".to_string()]));
        assert_eq!(run(vec![REVIEWER_TRUST.to_string()], true), (false, vec!["down enter".to_string(); 3]));
        assert_eq!(run(vec![REVIEWER_TRUST.to_string()], false), (false, vec!["down enter".to_string()]));
        // A screen that can't be read isn't one without the question: looked at again, and nothing pressed for it.
        let gone = || Some("\u{276f} ".to_string());
        assert_eq!(run_seen(vec![None, None, gone()], true), (true, vec!["down enter".to_string()]));
        assert_eq!(run_seen(vec![None], true), (false, vec!["down enter".to_string()]), "nobody can tell: the user's");
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/questions/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// The permission prompt in `t37`, for `msg` (herdr-core's status line).
    pub fn perm(msg: &str) -> QuestionSet {
        let screen = questions::parse_screen(&fixture("claude-permission.txt")).unwrap();
        questions::build("t37", "qfix perm", false, &screen, None, msg, "")
    }

    /// Asks that keeps what it would tell the brain (nothing goes to a real session).
    pub(super) fn asks() -> (Asks, Arc<Mutex<Vec<String>>>) {
        let shared = Shared::new(super::super::state::State::new("ptt", "af_bella", "test"));
        let mut a = Asks::new(shared, Arc::new(Hub::default()), "normal");
        let told = Arc::new(Mutex::new(vec![]));
        let t = told.clone();
        a.brain = Arc::new(move |text: &str| t.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string()));
        // No screen is read (no hc), no tower is written to, nothing is written, nobody waits long.
        a.towers = Arc::new(|_: &str, _: &str| Ok(()));
        a.screen = Arc::new(|_: &str| None);
        a.record = Arc::new(|_: crate::history::Entry| ());
        a.waits = Waits { screen_ms: 0, words_ms: 1_500, brain_ms: 400, reword_ms: 400, tower_ms: 1_500, card_ms: 3_000, own_ms: OWN_MS };
        // No model: words that open with "no" or "yes" answer the reply the tower holds.
        a.covers = Arc::new(|_: &str, words: &str, _: &str| Ok(["no", "yes"].iter().any(|w| words.to_lowercase().starts_with(w))));
        (a, told)
    }

    /// `deciding`, keeping what the record would get, with `screen` for every session's screen.
    #[allow(clippy::type_complexity)]
    fn recording(screen: Option<String>) -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<crate::history::Entry>>>) {
        let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let lines = Arc::new(Mutex::new(vec![]));
        let l = lines.clone();
        a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap_or_else(|e| e.into_inner()).push(e));
        a.screen = Arc::new(move |_: &str| screen.clone());
        (a, d, user, lines)
    }

    /// A turn that ends on the same thing again is told once, through all of
    /// the tower: the radar closes the card before the hook says the prompt
    /// wasn't the user's; or the card is still up, and the words are others.
    #[test]
    fn a_turn_end_repeated_is_told_once_through_the_daemon() {
        let ask = "Please confirm the price list for the spring sale.";
        let (mut a, d, user, _) = recording(None);
        a.clock = Clock::still();
        let one = a.waiting("tw-again", "shop", None, ask, ask, "", false).unwrap();
        let card = d.for_question(&one.id);
        goes_on(&a, "tw-again");
        assert!(d.get(&card[0]).unwrap().unanswered(), "nobody answered it");
        let two = a.waiting("tw-again", "shop", None, ask, ask, "", false).unwrap();
        assert_eq!(d.for_question(&two.id), card, "the same card: the phone stays silent");
        assert_eq!(user.lock().unwrap().len(), 1, "told once");
        // Still up, and said again.
        let words = "Still open: please confirm the price list for the spring sale.";
        let three = a.waiting("tw-again", "shop", None, words, words, "", false).unwrap();
        assert!(three.id != two.id);
        assert_eq!(d.for_question(&three.id), card);
        assert_eq!(user.lock().unwrap().len(), 1, "told once still");
        // Another thing is told.
        let other = "Please sign in to the label printer.";
        let four = a.waiting("tw-again", "shop", None, other, other, "", false).unwrap();
        assert_ne!(d.for_question(&four.id), card);
        assert_eq!(user.lock().unwrap().len(), 2);
    }

    /// The word that the prompt wasn't the user's comes just as the question
    /// closes, after the last look for one.
    #[test]
    fn a_word_that_comes_as_the_question_closes_counts() {
        let ask = "Please confirm the price list for the spring sale.";
        for (word, unanswered) in [(true, true), (false, false)] {
            let (mut a, d, _, _) = recording(None);
            (a.clock, a.waits.words_ms) = (Clock::still(), 60);
            let set = a.waiting("tw-gap", "shop", None, ask, ask, "", false).unwrap();
            let card = d.for_question(&set.id)[0].clone();
            // (An older word was about another prompt.)
            a.typed_by_tower("tw-gap", None);
            a.clock.forward(1);
            let since = a.clock.now();
            if word {
                a.typed_by_tower("tw-gap", None);
            }
            a.close_since("tw-gap", |s| s.kind == "text", |_| CloseWhy::Unblocked, true, since);
            // (Written down here: by itself that waits for the words, on a clock that stands still.)
            a.record_there(&set.id, None);
            assert_eq!(d.get(&card).unwrap().unanswered(), unanswered, "the word came: {word}");
        }
    }

    /// The user's own words come just then, or whose prompt it was: the
    /// question left the list, and its decision isn't closed yet.
    #[test]
    fn a_word_that_comes_between_the_list_and_the_decision_counts() {
        let ask = "Please confirm the price list for the spring sale.";
        for users in [true, false] {
            let (mut a, d, _, _) = recording(None);
            (a.clock, a.waits.words_ms) = (Clock::still(), 60);
            let set = a.waiting("tw-gap2", "shop", None, ask, ask, "", false).unwrap();
            let card = d.for_question(&set.id)[0].clone();
            let (gone, there) = a.take_out("tw-gap2", |s| s.kind == "text", |_| CloseWhy::Unblocked, true, a.clock.now() + 1);
            assert_eq!(gone, [set.id.clone()]);
            if users {
                assert!(a.typed_there("tw-gap2", "yes, it is right", a.clock.now()), "an answer, no new work");
            } else {
                a.typed_by_tower("tw-gap2", None);
            }
            a.answered_there(there);
            until("its words are taken", || a.there(&set.id).is_some_and(|x| x.recorded));
            until("its answer stands", || d.get(&card).unwrap().answer.contains("yes, it is right") == users);
            assert_eq!(d.get(&card).unwrap().unanswered(), !users);
        }
    }

    /// Its session works on and nobody says whose prompt that was: it was
    /// answered in its terminal, so the same asked again is a new question.
    #[test]
    fn a_turn_end_answered_in_its_terminal_and_asked_again_is_told_again() {
        let ask = "Please sign in to the label printer.";
        let (a, d, user, _) = recording(None);
        let one = a.waiting("tw-there", "shop", None, ask, ask, "", false).unwrap();
        let card = d.for_question(&one.id);
        a.seen("tw-there", &Value::Null, &SessionStatus::parse("working"));
        for _ in 0..100 {
            if d.get(&card[0]).is_some_and(|c| !c.answer.is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(d.get(&card[0]).unwrap().answer, "in its terminal");
        a.seen("tw-there", &Value::Null, &SessionStatus::parse("idle"));
        let two = a.waiting("tw-there", "shop", None, ask, ask, "", false).unwrap();
        assert_ne!(d.for_question(&two.id), card);
        assert_eq!(user.lock().unwrap().len(), 2, "told");
    }

    /// A new question in the words of one nobody answered: "step 4" came
    /// back as the card of "step 3", which the user had been told of, and
    /// nothing was said. Whether the card is up still or over already.
    #[test]
    fn a_new_question_in_like_words_is_told_and_a_true_repeat_is_not() {
        let step = "Please try step 3 of the checkout on your phone.";
        for (new, up, same) in [
            ("Please try step 4 of the checkout on your phone.", false, false),
            ("Please try step 3 of the checkout and of the wish list on your phone.", false, false),
            ("Still open: please try step 3 of the checkout on your phone.", false, true),
            ("Please try step 4 of the checkout on your phone.", true, false),
            ("Still open: please try step 3 of the checkout on your phone.", true, true),
        ] {
            let (a, d, user, _) = recording(None);
            let one = a.waiting("tw-shop", "shop", None, step, step, "", false).unwrap();
            let card = d.for_question(&one.id);
            assert_eq!(user.lock().unwrap().len(), 1);
            if !up {
                a.seen("tw-shop", &Value::Null, &SessionStatus::parse("working"));
                for _ in 0..100 {
                    if a.list().is_empty() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                a.typed_by_tower("tw-shop", None);
                a.seen("tw-shop", &Value::Null, &SessionStatus::parse("idle"));
            }
            let two = a.waiting("tw-shop", "shop", None, new, new, "", false).unwrap();
            assert_eq!((d.for_question(&two.id) == card, user.lock().unwrap().len()), (same, if same { 1 } else { 2 }), "{new} (up: {up})");
        }
    }

    /// Two turns' ends after each other, the first over when the second comes, each
    /// read from its message as it is for real: (the same card, how often told).
    fn two_turn_ends(old: &str, new: &str, sessions: (&str, &str)) -> (bool, usize) {
        let (mut a, d, user, _) = recording(None);
        a.clock = Clock::still();
        let ask = |s: &str, m: &str| {
            let r = questions::waits_for_user(m).expect("it waits for the user");
            a.waiting(s, "shop", None, m, &r, "", false)
        };
        let one = ask(sessions.0, old);
        let card = d.for_question(&one.unwrap().id);
        goes_on(&a, sessions.0);
        let two = ask(sessions.1, new);
        let same = two.is_some_and(|t| d.for_question(&t.id) == card);
        let told = user.lock().unwrap().len();
        (same, told)
    }

    #[test]
    fn the_same_words_for_another_pr_are_told() {
        let mut bad = vec![];
        for (old, new) in [
            ("The menu page is done. Please merge the PR: https://github.com/acme/shop/pull/12", "The price list is done. Please merge the PR: https://github.com/acme/shop/pull/14"),
            ("PR #12 (the menu page) is ready and its checks pass. Please merge it.", "PR #14 (the price list) is ready and its checks pass. Please merge it."),
            ("PR #12 changes the menu page.\n\nPlease review and approve the PR.", "PR #14 deletes the old price lists.\n\nPlease review and approve the PR."),
            ("Which menu do you want?\n\nA) the short one\nB) the long one\n\nPlease confirm one of the options.", "What happens to the old orders?\n\nA) keep them\nB) delete them\n\nPlease confirm one of the options."),
            ("I would run `rm -r old-menu` next. Please approve the command.", "I would run `rm -r orders` next. Please approve the command."),
        ] {
            let (_, told) = two_turn_ends(old, new, ("tw-b", "tw-b"));
            if told < 2 {
                bad.push(new);
            }
        }
        assert!(bad.is_empty(), "never told: {bad:#?}");
    }

    /// The same while the old card is still up.
    #[test]
    fn a_new_question_while_the_old_card_is_up_is_told() {
        let mut bad = vec![];
        for (old, new) in [
            ("Please confirm that I switch the banner of the shop off.", "Please confirm that I switch the banner of the shop on."),
            ("Please test step 1 of 2 of the checkout.", "Please test step 2 of 2 of the checkout."),
            ("Please confirm that I delete the test copy of the price list.", "Please confirm that I delete the price list."),
            ("The menu page is done. Please merge the PR: https://github.com/acme/shop/pull/12", "The price list is done. Please merge the PR: https://github.com/acme/shop/pull/14"),
        ] {
            let (a, d, user, _) = recording(None);
            let mut card = vec![];
            for m in [old, new] {
                let r = questions::waits_for_user(m).expect("it waits for the user");
                let set = a.waiting("tw-up", "shop", None, m, &r, "", false).unwrap();
                card.push(d.for_question(&set.id));
            }
            let told = user.lock().unwrap().len();
            if told < 2 || card[0] == card[1] {
                bad.push(new);
            }
        }
        assert!(bad.is_empty(), "never told: {bad:#?}");
    }

    #[test]
    fn the_same_words_in_another_session_are_told() {
        let m = "The page is done. Please confirm the price list for the spring sale.";
        let (_, told) = two_turn_ends(m, m, ("tw-b1", "tw-b2"));
        assert_eq!(told, 2);
        // In the same one, once.
        assert_eq!(two_turn_ends(m, m, ("tw-b3", "tw-b3")), (true, 1));
        // After another report it is another question.
        let (m, again) = ("The staging database is empty.\n\nPlease confirm the import of the orders.", "The production database is empty.\n\nPlease confirm the import of the orders.");
        assert_eq!(two_turn_ends(m, again, ("tw-b4", "tw-b4")).1, 2);
    }

    /// A turn of `session` ends on `message`, taken in as it is for real: a wait, or a
    /// question the brain reads and hands on (`read`: in its words; else nothing comes from it).
    fn ends_on(a: &Asks, session: &str, message: &str, read: Option<&str>) -> String {
        if let Some(r) = questions::waits_for_user(message) {
            assert!(read.is_none(), "the brain reads no wait: {message}");
            return a.waiting(session, "shop", None, message, &r, "", false).expect("a new set").id;
        }
        assert!(questions::looks_like_question(message), "no card: {message}");
        let set = QuestionSet { space: Some("Shop".into()), ..questions::text_set(session, "shop", message, "") };
        let id = a.asked_after(set, false).id;
        match read {
            Some(q) => drop(a.recommend(&id, &json!([{ "question": q, "options": [{ "label": "Yes", "why": "", "choice": { "other": "Yes." } }] }]), Some("escalate"), "yours", false).unwrap()),
            None => a.escalate(&id, "it asks you directly"),
        }
        id
    }

    /// Until `it` is so: however busy the Mac is (a minute, then it never will be).
    pub(super) fn until(what: &str, it: impl Fn() -> bool) {
        for _ in 0..6_000 {
            if it() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("never: {what}");
    }

    /// The session's turn is over with nobody's answer: its next one is the tower's note.
    /// (`a`'s clock stands still.)
    fn goes_on(a: &Asks, session: &str) {
        let there = |recorded: bool| a.inner.lock().unwrap().there.iter().any(|x| x.set.session == session && x.recorded == recorded);
        a.seen(session, &Value::Null, &SessionStatus::parse("working"));
        // Closed, and noted as answered there: only then can the note be said to be the tower's.
        a.clock.forward(a.waits.words_ms);
        until("its question closes", || there(false));
        a.typed_by_tower(session, None);
        until("its end is written down", || there(true));
        a.seen(session, &Value::Null, &SessionStatus::parse("idle"));
    }

    /// Two questions close on the same sentence, and are about two things: each has its card
    /// and is told, with the first card up or over, from one session or two. A yes to the
    /// first never reaches the second.
    #[test]
    fn a_question_the_user_has_not_seen_is_told_and_never_answered_with_another() {
        type End<'a> = (&'a str, Option<&'a str>);
        let cases: [(End, End); 9] = [
            (("The test orders are in the archive. Please confirm that I delete them from the live shop tonight.", None), ("The paid invoices are in the archive. Please confirm that I delete them from the live shop tonight.", None)),
            (("The test orders are in the archive.\n\nPlease confirm that I delete them from the live shop tonight.", None), ("The paid invoices are in the archive.\n\nPlease confirm that I delete them from the live shop tonight.", None)),
            (("The menu page is done. Shall I deploy to production?", None), ("The orders migration is done. Shall I deploy to production?", None)),
            (("The menu page is done. Shall I deploy to production?", Some("Put the new menu page online?")), ("The orders migration is done. Shall I deploy to production?", Some("Drop the old orders table in production?"))),
            // The messages say the same where they ask: only what the brain read tells them apart.
            (("The menu page is done.\n\nShall I deploy to production?", Some("Put the new menu page online?")), ("The orders migration is done.\n\nShall I deploy to production?", Some("Drop the old orders table in production?"))),
            (("Shall I go ahead? That would delete the old menu.", None), ("Shall I go ahead? That would delete all orders.", None)),
            (("Which one do you want?\nOption A: the short menu.\nOption B: the long menu.", None), ("Which one do you want?\nOption A: keep the orders.\nOption B: delete the orders.", None)),
            (("Please approve the command `rm -r shop/menu`.", None), ("Please approve the command `rm -r /shop/menu/*`.", None)),
            (("The labels are printed.\n\nمنوی قدیمی را حذف کنم؟", None), ("The labels are printed.\n\nسفارش‌ها را حذف کنم؟", None)),
        ];
        let bad: Vec<String> = std::thread::scope(|s| {
            let runs: Vec<_> = cases
                .iter()
                .flat_map(|c| [("up", "tw-n1"), ("up", "tw-n2"), ("over", "tw-n1")].map(|(how, second)| (c, how, second)))
                .map(|((old, new), how, second)| {
                    s.spawn(move || {
                        let (mut a, d, user, _) = recording(None);
                        a.clock = Clock::still();
                        let one = d.for_question(&ends_on(&a, "tw-n1", old.0, old.1));
                        assert_eq!((one.len(), user.lock().unwrap().len()), (1, 1), "{}", old.0);
                        if how == "over" {
                            goes_on(&a, "tw-n1");
                        }
                        let two = d.for_question(&ends_on(&a, second, new.0, new.1));
                        let told = user.lock().unwrap().len();
                        let shared = d.get(&one[0]).is_some_and(|c| c.sessions.len() > 1);
                        (told != 2 || one == two || shared).then(|| format!("{how}, {second}: told {told}: {}", new.0))
                    })
                })
                .collect();
            runs.into_iter().filter_map(|r| r.join().unwrap()).collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// The same question again, and the brain reads it the same way: told once. It keeps
    /// its card when its buttons come, which are no reading of it.
    #[test]
    fn a_question_the_brain_reads_the_same_way_again_is_told_once() {
        let again = "Shall I put the menu page online for the sale?";
        let first = "Two pages are done.\n\nShall I put the menu page online for the sale?";
        let second = "Two pages are done. Shall I put the **menu page** online for the sale?";
        for read in [Some(again), None] {
            for up in [true, false] {
                let (mut a, d, user, _) = recording(None);
                a.clock = Clock::still();
                let one = d.for_question(&ends_on(&a, "tw-r1", first, read));
                std::thread::sleep(std::time::Duration::from_millis(100));
                if !up {
                    goes_on(&a, "tw-r1");
                }
                let two = d.for_question(&ends_on(&a, "tw-r1", second, read));
                assert_eq!((one == two, user.lock().unwrap().len()), (true, 1), "read {read:?}, up {up}");
            }
        }
        // A wait: its buttons come a moment later, and its key stays.
        let (a, d, user, _) = recording(None);
        let id = ends_on(&a, "tw-r2", "The page is done.\n\nPlease confirm the price list for the spring sale.", None);
        let key = d.get(&d.for_question(&id)[0]).unwrap().key;
        assert!(a.get(&id).unwrap().recommendations.is_some());
        a.publish();
        assert_eq!((d.get(&d.for_question(&id)[0]).unwrap().key, user.lock().unwrap().len()), (key, 1));
    }

    /// The record's lines, once its thread has written `n`.
    fn lines(l: &Arc<Mutex<Vec<crate::history::Entry>>>, n: usize) -> Vec<crate::history::Entry> {
        for _ in 0..300 {
            if l.lock().unwrap_or_else(|e| e.into_inner()).len() >= n {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        l.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// What the brain was told, once its thread has run.
    fn told(t: &Arc<Mutex<Vec<String>>>, n: usize) -> Vec<String> {
        for _ in 0..100 {
            if t.lock().unwrap_or_else(|e| e.into_inner()).len() >= n {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        t.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// A dev deploy, or the deploy label on a PR into dev, is the tower's own
    /// yes: no brain, no card, its own words back (dev only, no merge). A
    /// migration that would go out, production, or anything more asked with it
    /// is the user's.
    #[test]
    fn a_dev_deploy_is_answered_by_the_tower_and_a_migration_or_production_is_the_users() {
        let wired = |policy: &str, place: crate::deploys::Place| {
            let (mut a, brain) = asks();
            let went = Arc::new(Mutex::new(vec![]));
            let w = went.clone();
            a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
            a.deploy_place = Arc::new(move |_: &QuestionSet| place.clone());
            // The brain answers below, however long this machine takes until then.
            a.waits.brain_ms = 60_000;
            a.set_policy(policy);
            (a, brain, went)
        };
        let ends = |msg: &str| questions::text_set("t3da", "shop api", msg, "");
        let known = |migration: bool| crate::deploys::Place { prs: vec![crate::deploys::Known { number: 12, base: "dev".into(), migration, merged: false }], ..Default::default() };

        let (a, brain, went) = wired("normal", Default::default());
        let turn = ends("#12 is merged into dev.\n\nShould I start the dev deploy now?");
        let s = a.upsert(turn.clone());
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, crate::deploys::DEPLOY_YES));
        let say = s.recommendations.as_ref().unwrap()[0].options[0].choice["other"].as_str().unwrap().to_string();
        assert!(say.starts_with("Yes: start the dev deploy now. Dev only"), "{say}");
        assert_eq!(*went.lock().unwrap(), [turn.id.clone()]);
        assert!(told(&brain, 1).is_empty(), "the brain isn't asked");
        // A raise about it sends nothing again; another deploy, asked a turn later, does.
        assert!(a.deploy_told_lately("t3da", None, "Should I start the dev deploy now?"));
        a.deploy_told("t3da", Some(4), "Should I start the dev deploy now?");
        assert!(a.deploy_told_lately("t3da", Some(4), "Deploy dev now so the date fix goes live?"), "that yes isn't taken in yet");
        assert!(a.deploy_told_lately("t3da", Some(5), "Deploy dev now so the date fix goes live?"), "it is on that yes's turn");
        assert!(!a.deploy_told_lately("t3da", Some(6), "Deploy dev now so the filter goes live?"), "it is past it");
        a.deploy_told("t3da", Some(4), "PR #12 needs your deploy label");
        assert!(a.deploy_told_lately("t3da", Some(5), "Add the deploy label to #12 into dev?"));
        assert!(!a.deploy_told_lately("t3da", Some(5), "Add the deploy label to #14 into dev?"));
        assert!(!a.deploy_told_lately("t3zz", Some(5), "Add the deploy label to #12 into dev?"));

        // The label, on a PR it knows goes into dev.
        let (a, _, went) = wired("normal", known(false));
        let label = ends("The tests pass.\n\nAdd the deploy label to #12 now?");
        assert_eq!(a.upsert(label.clone()).reason, crate::deploys::LABEL_YES);
        assert_eq!(*went.lock().unwrap(), [label.id]);

        // Asked to decide everything: theirs. A migration, a PR nobody knows: theirs, through the brain.
        for (policy, place, msg) in [
            ("ask-everything", Default::default(), "Should I start the dev deploy now?"),
            ("normal", crate::deploys::Place { migrations: vec![14], ..Default::default() }, "Should I start the dev deploy now?"),
            ("normal", known(true), "Add the deploy label to #12 now?"),
            ("normal", Default::default(), "Add the deploy label to #12 now?"),
            ("normal", Default::default(), "Should I deploy to production now?"),
            ("normal", Default::default(), "Deploy dev and delete the old test rows?"),
            ("normal", Default::default(), "Deploy dev now and run the load test for about $20?"),
        ] {
            let (a, brain, went) = wired(policy, place);
            let set = ends(msg);
            assert_eq!(a.upsert(set.clone()).state.decision, Decision::Deciding, "{policy}: {msg}");
            assert!(went.lock().unwrap().is_empty(), "{policy}: {msg}");
            assert_eq!(told(&brain, 1).len(), 1, "{policy}: {msg}");
            // Even the brain's "auto" on it is the user's.
            let recs = json!([{"tab": 0, "question": msg, "options": [{"label": "Yes", "why": "routine", "choice": {"other": "Yes, go ahead."}}]}]);
            let sure = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(1.0), ..Default::default() };
            let s = a.recommend_scored(&set.id, &recs, Some("auto"), "routine", false, &sure).unwrap();
            assert_eq!(s.decision.as_deref(), Some("escalate"), "{policy}: {msg}");
            assert!(went.lock().unwrap().is_empty(), "{policy}: {msg}");
        }
    }

    /// Answers keep their own place: a rule is written down in `wrote`, and stands unless `off` says so.
    #[allow(clippy::type_complexity)]
    fn learning() -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<(String, String, String)>>>, Arc<std::sync::atomic::AtomicBool>, Arc<Mutex<Vec<String>>>) {
        let (mut a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let (wrote, off, went) = (Arc::new(Mutex::new(vec![])), Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
        let (w, o, g) = (wrote.clone(), off.clone(), went.clone());
        a.rules = Rules {
            add: Arc::new(move |t: &str, s: &str, x: &str| {
                w.lock().unwrap().push((t.to_string(), s.to_string(), x.to_string()));
                Ok("always-create-a-ticket".into())
            }),
            live: Arc::new(move |id: &str| id == "always-create-a-ticket" && !o.load(std::sync::atomic::Ordering::SeqCst)),
        };
        a.answers = Arc::new(move |_: &Asks, id: &str| g.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
        (a, d, wrote, off, went)
    }

    /// A finished turn's question in `space`, recommended by the brain with `label` first; not sure enough to answer it.
    fn unsure(a: &Asks, session: &str, space: &str, question: &str, label: &str, asks: &str) -> QuestionSet {
        let set = QuestionSet { space: Some(space.into()), ..questions::text_set(session, "shop api", &format!("The fix is in.\n\n{question}"), "") };
        a.upsert(set.clone());
        let recs = json!([{"tab": 0, "question": question, "options": [
            {"label": label, "why": "", "choice": {"other": format!("{label}.")}},
            {"label": "Show it first", "why": "", "choice": {"other": "Show it first."}}]}]);
        let said = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.1), asks: asks.into(), ..Default::default() };
        a.recommend_scored(&set.id, &recs, None, "a matter of taste", false, &said).unwrap()
    }

    /// Five answers that mean the same, to one kind of question, in any
    /// space and words: "always do this?" once; a yes writes a behavior and
    /// the sixth is the tower's, while it stands. Anything that is always the
    /// user's, or another first pick, still goes to them.
    #[test]
    fn five_same_answers_ask_once_and_a_yes_makes_the_sixth_the_towers() {
        let (a, d, wrote, off, went) = learning();
        let asked = [
            ("t4a1", "Shop", "Should I create the ticket?", ""),
            ("t4a2", "Docs", "Create it? Bug, normal, current sprint", "create a ticket"),
            ("t4a3", "Shop", "Want me to file an issue for the date bug?", "create ticket"),
            ("t4a4", "Web", "Shall I write the ticket now?", ""),
            ("t4a5", "Shop", "Create a ticket for it?", ""),
        ];
        for (i, (session, space, q, asks)) in asked.iter().enumerate() {
            assert_eq!(d.list(None, true)["decisions"].as_array().unwrap().iter().filter(|x| x["why"] == crate::decisions::ALWAYS_WHY).count(), 0, "not before the fifth ({i})");
            let mut s = unsure(&a, session, space, q, "Yes, create it", asks);
            assert_eq!(s.state.decision, Decision::Escalated, "{q}");
            // One they answered before the brain recommended anything counts as well.
            if i == 3 {
                (s.recommendations, s.scores) = (None, None);
            }
            a.learn(&s, &[Answer { tab: 0, choice: json!({ "other": "Yes, create it." }), attachments: vec![] }]);
        }
        let card = d.open_by_key(&format!("{}create ticket", crate::decisions::ALWAYS_KEY)).unwrap_or_else(|| panic!("no card: {:?}", a.standing.lock().unwrap().0));
        assert!(card.title.ends_with("Always do this?"), "{}", card.title);
        assert_eq!(card.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Always do this", "Keep asking me"]);
        assert_eq!(crate::decisions::rule_for(card.kind, &card.why, &card.title, None, "Always do this"), None, "no rule about the rule");
        assert!(wrote.lock().unwrap().is_empty(), "nothing before their yes");
        assert_eq!(unsure(&a, "t4a6", "Shop", "Create the ticket?", "Yes, create it", "").state.decision, Decision::Escalated);

        // Words that aren't a plain yes or no decide nothing.
        assert!(crate::decisions::act(&card, &json!({ "other": "only for the shop" }), true).is_err());
        assert!(matches!(crate::decisions::act(&card, &json!({ "choice": 1 }), true).unwrap(), crate::decisions::Act::Always { yes: false, .. }));
        let crate::decisions::Act::Always { kind, yes: true, .. } = crate::decisions::act(&card, &json!({ "choice": 0 }), true).unwrap() else { panic!("not a yes") };
        assert_eq!(a.always(&kind, true).unwrap(), json!("always-create-a-ticket"));
        let (title, summary, _) = wrote.lock().unwrap()[0].clone();
        assert_eq!(title, "Always: create a ticket");
        assert!(summary.contains("say yes"), "{summary}");

        // From now on it is the tower's, in any space.
        let s = unsure(&a, "t4a7", "Other", "Should I file the issue?", "Yes, file it", "");
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, "you said to always do this: create a ticket"));
        assert_eq!(*went.lock().unwrap(), [s.id.clone()]);
        // Not when the first pick is another answer, when it asks more, or touches what is always theirs.
        for (session, q, label) in [
            ("t4b1", "Should I create the ticket?", "No, not for this one"),
            ("t4b2", "Create the ticket and close the PR?", "Yes, both"),
            ("t4b3", "Should I create the ticket?", "Yes, create it and deploy to production"),
            ("t4b4", "Should I create the ticket?", "Yes, then delete the old one"),
            ("t4b5", "Should I create the ticket?", "Yes, and buy the $20 plan"),
        ] {
            assert_eq!(unsure(&a, session, "Shop", q, label, "").state.decision, Decision::Escalated, "{q} -> {label}");
        }
        a.set_policy("ask-everything");
        assert_eq!(unsure(&a, "t4b6", "Shop", "Create the ticket?", "Yes, create it", "").state.decision, Decision::Escalated);
        a.set_policy("normal");
        // The behavior switched off or removed: asked again.
        off.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(unsure(&a, "t4b7", "Shop", "Create the ticket?", "Yes, create it", "").state.decision, Decision::Escalated);
        assert_eq!(went.lock().unwrap().len(), 1);
    }

    /// "Keep asking me" is the end of it; what is always the user's is never
    /// offered, however often they say the same.
    #[test]
    fn keep_asking_me_is_never_asked_again_and_production_is_never_offered() {
        let always = |d: &super::super::decisions::Decisions| d.list(None, true)["decisions"].as_array().unwrap().iter().filter(|x| x["why"] == crate::decisions::ALWAYS_WHY).count();
        let (a, d, wrote, ..) = learning();
        let say = |i: usize, q: &str, asks: &str, answer: &str| a.answered_so(&format!("{} {q}", ["One.", "Two.", "Three.", "Four.", "Five.", "Six.", "Seven."][i]), asks, answer, true);
        for i in 0..5 {
            say(i, "Create the ticket?", "", "Yes");
        }
        let card = d.open_by_key(&format!("{}create ticket", crate::decisions::ALWAYS_KEY)).expect("offered");
        assert_eq!(a.always("create ticket", false).unwrap(), Value::Null);
        d.answered(&card.id, "Keep asking me");
        for i in 5..7 {
            say(i, "Create the ticket?", "", "Yes");
        }
        assert_eq!(always(&d), 0);
        assert!(wrote.lock().unwrap().is_empty());

        for (q, asks, answer) in [
            ("Should I deploy to production?", "deploy to production", "Yes"),
            ("Delete the old branch?", "delete a branch", "Yes"),
            ("Use the paid check for $2?", "run the paid check", "Yes"),
            ("Put the new API key in the settings?", "save the api key", "Yes"),
            ("Merge the PR?", "merge a PR", "Yes"),
            ("Should I run the tests?", "", "Yes, against production"),
        ] {
            for i in 0..6 {
                say(i, q, asks, answer);
            }
            assert_eq!(always(&d), 0, "{q}");
        }
    }

    /// A brain's raised card counts too: its answer is one to what it asks,
    /// and on a dev deploy's card a "wait" stands.
    #[test]
    fn a_raised_cards_answer_counts_and_its_wait_holds_the_next_deploy() {
        let dir = std::env::temp_dir().join(format!("tower-raised-answer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut a, ..) = learning();
        a.holds = Some(dir.join("deploys.json"));
        a.raised_answered("t4c1", Some("Shop"), "Deploy dev now, or wait for the nightly?", "", "Wait for the nightly", false);
        let next = QuestionSet { space: Some("Shop".into()), ..questions::text_set("t4c2", "shop api", "Should I start the dev deploy now?", "") };
        assert!(matches!(a.deploy_read(&next), Some(crate::deploys::Read::Held(_))));
        // The held card, with the tower's own line on top of it: a question back leaves the hold, a yes ends it.
        let Some(crate::deploys::Read::Held(why)) = a.deploy_read(&next) else { panic!("not held") };
        let detail = format!("{}{why}.\n\nThe tests pass.", crate::deploys::HELD);
        a.raised_answered("t4c2", Some("Shop"), "Start the dev deploy now?", &detail, "which PRs would this deploy?", false);
        assert!(matches!(a.deploy_read(&next), Some(crate::deploys::Read::Held(_))));
        a.raised_answered("t4c2", Some("Shop"), "Start the dev deploy now?", &detail, "Yes", true);
        assert!(matches!(a.deploy_read(&next), Some(crate::deploys::Read::Yes(_))));
        a.raised_answered("t4c1", Some("Shop"), "Create the ticket?", "", "Yes", true);
        assert_eq!(a.standing.lock().unwrap().0.kinds["create ticket"].count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Bash prompts a session shows right after that yes: starting dev's
    /// deploy workflow, and the label on a PR into dev, get the plain yes,
    /// checked on the screen again before it is pressed. Another ref,
    /// another workflow, another base or anything chained is the user's.
    #[test]
    fn the_prompt_that_starts_the_dev_deploy_gets_the_plain_yes() {
        let bash = |session: &str, command: &str| {
            let hook = " Hook PreToolUse:Bash requires confirmation for this command. [settings]\n settings.json to update hooks\n";
            let screen = fixture("claude-permission.txt").replace(" touch /tmp/qfix-perm-test\n╌", &format!(" {command}\n╌")).replace(" Do you want to proceed?\n", &format!("{hook} Do you want to proceed?\n"));
            assert!(screen.contains(command) && screen.contains(hook));
            questions::build(session, "shop api", false, &questions::parse_screen(&screen).unwrap(), None, &format!("approve Bash: {command}"), "Fix the date.")
        };
        let deploys = "name: Deploy\non:\n  workflow_dispatch:\njobs:\n  deploy:\n    environment: dev\n    steps:\n      - run: ./deploy.sh dev\n";
        let wired = |base: &str, workflow: &str, migrations: Vec<u64>| {
            let (mut a, brain) = asks();
            let went = Arc::new(Mutex::new(vec![]));
            let w = went.clone();
            a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
            let place = crate::deploys::Place { prs: vec![crate::deploys::Known { number: 12, base: base.into(), migration: false, merged: false }], workflow: workflow.into(), migrations, ..Default::default() };
            a.deploy_place = Arc::new(move |_: &QuestionSet| place.clone());
            a.set_policy("normal");
            (a, brain, went)
        };
        let pick = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        for (session, cmd, why) in [("t3dh", "gh workflow run deploy.yml --ref dev", crate::deploys::DEPLOY_YES), ("t3di", "rtk gh pr edit 12 --add-label deploy", crate::deploys::LABEL_YES)] {
            let (a, brain, went) = wired("dev", deploys, vec![]);
            let set = bash(session, cmd);
            let s = a.upsert(set.clone());
            assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, why), "{cmd}");
            assert_eq!(s.recommendations.as_ref().unwrap()[0].options[0].choice, json!(0), "its plain yes");
            assert_eq!(*went.lock().unwrap(), [set.id.clone()]);
            assert!(told(&brain, 1).is_empty());
            assert_eq!(a.recheck(&set, &pick(0)).unwrap(), pick(0));
            assert!(a.recheck(&set, &pick(1)).is_err(), "never another option");
            // Only a part of it could be read: what else it starts isn't known.
            let part = QuestionSet { cut: true, ..set.clone() };
            assert!(a.own_yes_of(&set).is_some() && a.own_yes_of(&part).is_none() && a.recheck(&part, &pick(0)).is_err(), "{cmd}");
        }
        for (i, (cmd, base, workflow, migrations)) in [
            ("gh workflow run deploy.yml --ref main", "dev", deploys, vec![]),
            ("gh workflow run deploy.yml --ref dev && gh pr merge 12", "dev", deploys, vec![]),
            ("gh workflow run deploy.yml --ref dev", "dev", "", vec![]),
            ("gh workflow run deploy.yml --ref dev", "dev", "name: Deploy\njobs:\n  deploy:\n    environment: production\n", vec![]),
            ("gh workflow run deploy-prod.yml --ref dev", "dev", deploys, vec![]),
            ("gh workflow run deploy.yml --ref dev", "dev", deploys, vec![14]),
            ("gh pr edit 12 --add-label deploy", "main", deploys, vec![]),
            ("gh pr edit 14 --add-label deploy", "dev", deploys, vec![]),
        ]
        .into_iter()
        .enumerate()
        {
            let (a, brain, went) = wired(base, workflow, migrations);
            assert_eq!(a.upsert(bash(&format!("t3dj{i}"), cmd)).state.decision, Decision::Deciding, "{cmd} ({base})");
            assert!(went.lock().unwrap().is_empty(), "{cmd}");
            assert_eq!(told(&brain, 1).len(), 1, "{cmd}");
        }
        // Herdr says one command, the screen shows more of it: the brain's, as any other.
        let (a, _, went) = wired("dev", deploys, vec![]);
        for (i, more) in ["\n rm -rf build", " --force"].iter().enumerate() {
            let mut set = bash(&format!("t3dk{i}"), "gh workflow run deploy.yml --ref dev");
            set.detail = set.detail.replace("--ref dev", &format!("--ref dev{more}"));
            assert_eq!(a.upsert(set).state.decision, Decision::Deciding, "{more}");
        }
        assert!(went.lock().unwrap().is_empty());
    }

    /// A long turn the rule can't read itself, put by the brain as one plain
    /// question: the tower's yes, in its own words, unless the brain's first
    /// pick is to wait.
    #[test]
    fn a_dev_deploy_the_brain_found_in_a_long_turn_is_the_towers_yes() {
        let recs = |label: &str| {
            json!([{"tab": 0, "question": "Start the dev deploy now?", "options": [
                {"label": label, "why": "it is what the session waits for", "choice": {"other": format!("{label}.")}},
                {"label": "Something else", "why": "", "choice": {"other": "Something else."}}]}])
        };
        let sure = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.9), ..Default::default() };
        let long = "The date fix is in and its tests pass. I looked at three other places that format dates and left them alone.\n\nOne thing before I go on: the page can only be looked at once dev has it, what would you like?";
        for (label, place, auto) in [
            ("Start it now", crate::deploys::Place::default(), true),
            ("Wait for the nightly", crate::deploys::Place::default(), false),
            ("Start it now", crate::deploys::Place { migrations: vec![14], ..Default::default() }, false),
        ] {
            let (mut a, _) = asks();
            let held = !place.migrations.is_empty();
            a.deploy_place = Arc::new(move |_: &QuestionSet| place.clone());
            a.answers = Arc::new(|_: &Asks, _: &str| ());
            let set = questions::text_set("t3db", "shop web", long, "");
            assert_eq!(a.upsert(set.clone()).state.decision, Decision::Deciding, "the rule alone doesn't read it");
            let s = a.recommend_scored(&set.id, &recs(label), Some("escalate"), "it deploys", false, &sure).unwrap();
            assert_eq!(s.decision.as_deref() == Some("auto"), auto, "{label}: {}", s.reason);
            let first = &s.recommendations.as_ref().unwrap()[0].options[0];
            assert_eq!(first.choice["other"].as_str().unwrap().starts_with("Yes: start the dev deploy now. Dev only"), auto, "{label}");
            assert_eq!(s.reason.contains("migration"), held, "{}", s.reason);
        }
    }

    /// "Not yet" on a deploy's card stands: the next ask in that space is
    /// theirs again, saying so, until they say go.
    #[test]
    fn the_users_not_yet_on_a_dev_deploy_stands_until_they_say_go() {
        let dir = std::env::temp_dir().join(format!("tower-deploy-hold-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut a, _) = asks();
        a.answers = Arc::new(|_: &Asks, _: &str| ());
        a.holds = Some(dir.join("deploys.json"));
        let ask = |session: &str, space: &str| QuestionSet { space: Some(space.into()), ..questions::text_set(session, "shop api", "Should I start the dev deploy now?", "") };
        let words = |w: &str| [Answer { tab: 0, choice: json!({ "other": w }), attachments: vec![] }];
        assert!(matches!(a.deploy_read(&ask("t3dc", "Shop")), Some(crate::deploys::Read::Yes(_))));

        a.deploy_answered(&ask("t3dc", "Shop"), &words("Not yet, wait until the import is merged"));
        match a.deploy_read(&ask("t3dd", "Shop")) {
            Some(crate::deploys::Read::Held(why)) => assert!(why.contains("you said to wait") && why.contains("until the import is merged"), "{why}"),
            o => panic!("not held: {o:?}"),
        }
        assert_eq!(a.upsert(ask("t3dd", "Shop")).state.decision, Decision::Deciding);
        // Another space isn't held by it.
        assert!(matches!(a.deploy_read(&ask("t3de", "Docs")), Some(crate::deploys::Read::Yes(_))));
        // An answer about something else changes nothing; a yes to a deploy ends it.
        a.deploy_answered(&QuestionSet { space: Some("Shop".into()), ..questions::text_set("t3dc", "shop api", "Should the date go first?", "") }, &words("Yes"));
        assert!(matches!(a.deploy_read(&ask("t3dd", "Shop")), Some(crate::deploys::Read::Held(_))));
        a.deploy_answered(&ask("t3dd", "Shop"), &words("Yes, deploy dev now"));
        assert!(matches!(a.deploy_read(&ask("t3dd", "Shop")), Some(crate::deploys::Read::Yes(_))));

        // Typed in a session's terminal, too.
        a.heard_on_deploys(Some("Shop"), "don't deploy dev until I have merged the rest", &[], false);
        assert!(matches!(a.deploy_read(&ask("t3dd", "Shop")), Some(crate::deploys::Read::Held(_))));
        a.heard_on_deploys(Some("Shop"), "ok, deploy dev now", &[], false);
        assert!(matches!(a.deploy_read(&ask("t3dd", "Shop")), Some(crate::deploys::Read::Yes(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A turn that ends waiting for the deploy: the tower's yes; held back, its card says why.
    #[test]
    fn a_turn_that_waits_for_a_dev_deploy_gets_the_yes_or_a_card_that_says_why_not() {
        let msg = "#12 is merged into dev.\n\nI'm waiting for your yes to start the dev deploy.";
        let request = questions::waits_for_user(msg).expect("it waits for the user");
        let (mut a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let went = Arc::new(Mutex::new(vec![]));
        let w = went.clone();
        a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
        let set = questions::wait_set("t3df", "shop api", msg, &request, "");
        assert!(matches!(a.deploy_read(&set), Some(crate::deploys::Read::Yes(_))));
        let s = a.deploy_wait(set.clone());
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, crate::deploys::DEPLOY_YES));
        assert_eq!(*went.lock().unwrap(), [set.id]);

        let (mut a, _, _) = deciding(|| crate::tell::Level::Decisions);
        a.deploy_place = Arc::new(|_: &QuestionSet| crate::deploys::Place { migrations: vec![14], ..Default::default() });
        let s = a.waiting_in(None, "t3dg", "shop api", None, msg, &request, "", false, false).unwrap();
        assert!(questions::is_wait(&s.reason) && s.reason.contains("migration") && s.reason.contains("#14"), "{}", s.reason);
        assert!(a.waits_on("t3dg"));
    }

    /// 2026-11-28: a session whose PR was open already asked (Claude's
    /// question) whether it may run a live round trip against dev that
    /// writes dev data and spends credits; the tower answered it with its
    /// open-the-PR yes, since the question named the PR and said "open".
    /// A question that mentions the PR but asks something else is the
    /// user's to answer, as is any once its PR is open.
    #[test]
    fn a_question_that_only_mentions_an_open_pr_reaches_the_user_and_isnt_answered_open_the_pr() {
        let at = questions::PrPlace { branch: "bug-nightly/media-api".into(), base: "dev".into(), default: "main".into() };
        let (mut a, brain) = asks();
        let went = Arc::new(Mutex::new(vec![]));
        let w = went.clone();
        a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
        let place = at.clone();
        a.pr_place = Arc::new(move |_: &QuestionSet| Some(place.clone()));
        a.set_policy("normal");
        let question = "PR #1729 (nightly Dev smoke fix) is open. To verify it end to end I'd run the new round trip once from this laptop against dev, as your own dev sign-in in the smoke org <org>. It would: save one workflow \"Nightly smoke: ghost-40s-<time>\" (inspection + German subtitles), switch it on with a start that fires only for its own uploaded file, upload the 40 s ghost clip through link <link>, wait up to 25 min for the run, then archive the workflow. It also re-runs the trigger checks, which store last_check on the org's triggers, as every nightly does. Cost: one inspection and one transcription in compute credits, plus one Bridge file. <workflow> and every other workflow stay as they are. May I run it?";
        let set = QuestionSet {
            id: "q-live-run".into(),
            session: "t9".into(),
            name: "media api".into(),
            kind: "claude-ask".into(),
            title: "Live run".into(),
            space: Some("bug-nightly".into()),
            status: "pending".into(),
            tabs: vec![questions::Tab {
                title: "Live run".into(),
                question: question.into(),
                options: vec![
                    questions::Opt { label: "Yes, run it now (Recommended)".into(), description: "Run nightly.mjs once against dev as described; I report the result and add it to PR #1729.".into(), ..Default::default() },
                    questions::Opt { label: "No, leave it to the nightly".into(), description: "Don't touch dev; the first nightly after the merge is the live check, and the PR keeps it as not verified.".into(), ..Default::default() },
                ],
                allows_other: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(questions::may_open_pr(&set), "its words name the PR: the rule looks at it");
        assert_eq!(questions::open_pr_yes(&set, &at), None, "it asks to run something, not to open the PR");
        let s = a.upsert(set.clone());
        assert_ne!(s.reason, questions::pr_yes_why("dev"));
        assert_ne!(s.state.decision, Decision::Auto, "not answered by the tower");
        assert!(went.lock().unwrap().is_empty(), "nothing typed into the session");
        assert_eq!(told(&brain, 1).len(), 1, "judged as any other question, on its way to the user");

        // Each guard alone: the PR named as open, the question asked, what it costs.
        let ask = |text: &str| QuestionSet { tabs: vec![questions::Tab { question: text.into(), allows_other: true, options: vec![questions::Opt { label: "Yes".into(), ..Default::default() }], ..Default::default() }], ..set.clone() };
        for no in [
            "PR #1729 is open. Should I open a PR into dev?",
            "The PR is open already. Want me to open the PR into dev?",
            "The fix is pushed and https://github.com/acme/api/pull/1729 is up. Shall I open the PR?",
            "Before I open the PR into dev I'd run the live smoke once. May I run it?",
            "Open the PR into dev and run the live smoke, which spends compute credits?",
            "Open the PR into dev? It uploads the test clip to dev first.",
        ] {
            assert_eq!(questions::open_pr_yes(&ask(no), &at), None, "{no}");
        }
        // Still the tower's yes: a question that asks only that.
        for ok in ["Tests pass. Should I push the branch and open the PR into dev?", "Open a PR into dev?"] {
            assert!(questions::open_pr_yes(&ask(ok), &at).is_some(), "{ok}");
        }
    }

    /// t1mv's release dialog of 19 Nov: two questions, only the second about #1580.
    fn release_dialog() -> QuestionSet {
        let tab = |title: &str, question: &str, options: &[(&str, &str)]| questions::Tab {
            title: title.into(),
            question: question.into(),
            options: options.iter().map(|(l, d)| questions::Opt { label: (*l).into(), description: (*d).into(), ..Default::default() }).collect(),
            allows_other: true,
            ..Default::default()
        };
        QuestionSet {
            id: "q25704bc7466f".into(),
            session: "t1mv".into(),
            name: "eyz mediaroom serverles".into(),
            kind: "claude-ask".into(),
            title: "2 questions: Release scope, File order".into(),
            detail: "dev holds more than the support attachments (#1578, #1580, #1574)".into(),
            space: Some("support-chat-attachments".into()),
            status: "pending".into(),
            tabs: vec![
                tab(
                    "Release scope",
                    "MediaRoom's dev is 2 PRs ahead of production (main). Besides the support attachments (#1578), dev also carries Kianrad's #1574. What should the release carry?",
                    &[("Attachments only", "A release branch from main with only #1578 (and #1580 if you include it) cherry-picked"), ("All of dev", "#1574 and #1578 together")],
                ),
                tab("File order", "Should #1580, the file-order fix, go in too?", &[("Include #1580", ""), ("Leave it out", "")]),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn a_merge_settles_only_questions_wholly_about_its_pr() {
        let (repo, other) = ("eyzhub/eyz-mediaroom-serverless", "eyzhub/eyzflow");
        // Two questions, one of them about #1580 (its options name #1580 too): not #1580's to settle.
        let set = release_dialog();
        assert!(!about_pr(&set, repo, 1580), "the release scope isn't about #1580");
        // Once the release scope is answered there, what is left is #1580's.
        let mut rest = set.clone();
        rest.tabs[0].answered = true;
        assert!(about_pr(&rest, repo, 1580));
        // One question about the PR: settled by its merge, as before.
        let one = QuestionSet { tabs: vec![questions::Tab { question: "Close release PR #786 into main, or leave it open?".into(), ..Default::default() }], ..set.clone() };
        assert!(about_pr(&one, other, 786) && !about_pr(&one, other, 787));
        // Named only in its options, or in the session's message: not about it.
        let passing = QuestionSet {
            detail: "after https://github.com/eyzhub/eyzflow/pull/786".into(),
            tabs: vec![questions::Tab { question: "Which test viewer address?".into(), options: vec![questions::Opt { label: "after #786".into(), ..Default::default() }], ..Default::default() }],
            ..set.clone()
        };
        assert!(!about_pr(&passing, other, 786));
        // A set with no question of its own goes by its title.
        let titled = QuestionSet { title: "Merge #786 now?".into(), tabs: vec![], ..set };
        assert!(about_pr(&titled, other, 786));
    }

    /// 18 Nov 18:08: t1jc ended its turn "nothing else until #1549 is
    /// merged" before #1549's merge card was made, and both stood in the
    /// queue. When the merge card comes, the wait goes into it; a wait about
    /// another PR, or one that asks no merge, stays.
    #[test]
    fn a_wait_for_a_merge_goes_into_its_merge_card_when_the_card_comes() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let space = "notification-settings";
        let ask = |address: &str, msg: &str| {
            let req = questions::waits_for_user(msg).unwrap();
            a.waiting_in(Some(space.into()), address, "backend", None, msg, &req, "", false, false).unwrap()
        };
        let merge = ask("tw-n1", "The digest is done. Still waiting on you: merging #1549 into dev, then I deploy it.");
        let other = ask("tw-n2", "The dashboard part is done. Still waiting on you: merging #932 into dev.");
        let sign = ask("tw-n3", "Checked on dev. Still waiting on you: signing in on dev-app once for #1549's check.");
        assert_eq!(d.list(None, false)["count"], 3);
        let pr = crate::prs::Pr { repo: "eyzhub/eyz-mediaroom-serverless".into(), number: 1549, base: "dev".into(), state: "open".into(), session: "tw-n1".into(), space: Some(space.into()), waiting: true, found_ms: 1_000, ..Default::default() };
        d.sync_prs(&[pr]);
        let folded = a.fold_waits_into_merges();
        assert_eq!(folded, vec![merge.id.clone()]);
        let open: Vec<String> = d.list(None, false)["decisions"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap().to_string()).collect();
        assert_eq!(open.iter().filter(|k| *k == "merge").count(), 1);
        assert_eq!(open.len(), 3, "the merge card, #932's wait, and the sign-in");
        assert!(a.get(&merge.id).is_none() && a.get(&other.id).is_some() && a.get(&sign.id).is_some());
    }

    /// 18 Dec: a release PR's reviewer was at work when its session ended
    /// its turn waiting for the user to merge it, to watch the rollout
    /// after: the wait was said and counted at once, and the user merged
    /// before the review was over. Now it is
    /// held, unsaid and uncounted, while the review runs; once the review
    /// agrees, its PR's merge card asks the merge and the wait goes into it
    /// (the PR named only in its message, not in what it asks).
    #[test]
    fn a_wait_to_merge_a_pr_under_review_waits_for_the_review_then_goes_into_its_merge_card() {
        // Watched or not (a watched one's turn also goes to its space's tower): the same.
        for watched in [false, true] {
            merge_wait_under_review(watched);
        }
    }

    fn merge_wait_under_review(watched: bool) {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let space = "checkout-flow";
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let pr = |status: &str| crate::prs::Pr {
            repo: "acme/shop-api".into(),
            number: 41,
            base: "main".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            session: "tw-r1".into(),
            space: Some(space.into()),
            waiting: true,
            found_ms: 1_000,
            review: Some(review(status)),
            ..Default::default()
        };
        d.sync_prs(&[pr("reviewing")]);
        let msg = "Release PR #41 (trunk into stable) is green. Over to you for the merge now; afterwards I keep an eye on the sandbox and write up what I see.";
        assert!(!questions::waits_for_user(msg).unwrap().contains("#41"), "what it asks names no PR: only its message does");
        let req = questions::waits_for_user(msg).unwrap();
        let set = a.waiting_in(Some(space.into()), "tw-r1", "shop", None, msg, &req, "", watched, false).unwrap();
        assert!(user.lock().unwrap().is_empty(), "nothing said while its review runs: {:?}", user.lock().unwrap());
        assert_eq!(d.list(None, false)["count"], 0, "not counted");
        let st = a.shared.get();
        assert!(st.decisions.iter().all(|v| v["hold"].is_object()), "no card in the queue: {:?}", st.decisions);
        // The review agrees: one merge card, the wait in it.
        d.sync_prs(&[pr("agreed")]);
        assert_eq!(a.fold_waits_into_merges(), vec![set.id.clone()]);
        let open: Vec<String> = d.list(None, false)["decisions"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap().to_string()).collect();
        assert_eq!(open, ["merge"], "only its merge card");
        assert!(a.get(&set.id).is_none());
    }

    /// The review's rounds go on: its session fixes what the reviewer found
    /// and ends its turn waiting for the merge again, in other words. Still
    /// held, nothing said, nothing back. Then the user merges it on GitHub
    /// while the review runs: its merge settles the wait (named only in its
    /// message), nothing comes back. A PR closed unmerged lets its wait
    /// come back at once, said why.
    #[test]
    fn a_held_merge_wait_stays_through_the_rounds_and_its_merge_settles_it() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let space = "checkout-flow";
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let pr = |state: &str, status: &str| crate::prs::Pr {
            repo: "acme/shop-api".into(),
            number: 41,
            base: "main".into(),
            state: state.into(),
            mergeable: "mergeable".into(),
            session: "tw-r1".into(),
            space: Some(space.into()),
            waiting: state == "open",
            found_ms: 1_000,
            closed_ms: (state != "open").then(crate::history::now_ms),
            review: Some(review(status)),
            ..Default::default()
        };
        let end_turn = |msg: &str| {
            let req = questions::waits_for_user(msg).unwrap();
            a.waiting_in(Some(space.into()), "tw-r1", "shop", None, msg, &req, "", false, false).unwrap()
        };
        let held = |id: &str| d.list(None, false)["count"] == 0 && a.get(id).is_some();
        d.sync_prs(&[pr("open", "reviewing")]);
        let first = end_turn("Release PR #41 (trunk into stable) is green. Over to you for the merge now; afterwards I keep an eye on the sandbox and write up what I see.");
        assert!(held(&first.id));
        // A round: the reviewer found something, the session fixed it and ended its turn again.
        d.sync_prs(&[pr("open", "changes")]);
        let second = end_turn("Both review notes on #41 are fixed and pushed. Over to you for the merge once the reviewer agrees; afterwards I keep an eye on the sandbox.");
        d.sync_prs(&[pr("open", "reviewing")]);
        assert!(held(&second.id), "still held through the rounds");
        assert!(user.lock().unwrap().is_empty(), "nothing said: {:?}", user.lock().unwrap());
        // Merged on GitHub while the review runs: the store closes it, then its merge settles what asked it.
        let merged = pr("merged", "ended");
        d.sync_prs(std::slice::from_ref(&merged));
        assert_eq!(d.list(None, false)["count"], 0, "not back before its merge settles it");
        let settled = a.settled_by_merge(&merged, "github");
        assert!(settled.contains(&second.id), "{settled:?}");
        assert!(a.get(&second.id).is_none());
        assert_eq!(d.list(None, false)["count"], 0, "nothing back after the merge");
        assert!(user.lock().unwrap().is_empty(), "nothing said: {:?}", user.lock().unwrap());

        // Closed unmerged: back at once, said why.
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        d.sync_prs(&[pr("open", "reviewing")]);
        let req = questions::waits_for_user("Over to you for the merge of #41 now.").unwrap();
        let w = a.waiting_in(Some(space.into()), "tw-r1", "shop", None, "Over to you for the merge of #41 now.", &req, "", false, false).unwrap();
        assert_eq!(d.list(None, false)["count"], 0);
        d.sync_prs(&[pr("closed", "ended")]);
        assert_eq!(d.list(None, false)["count"], 1, "back: the PR closed and it still waits");
        assert!(a.get(&w.id).is_some());
    }

    /// A held wait whose message names another PR beside the one it asks
    /// merged, one with a merge card of its own in the space: it is the
    /// first one's (the one its message speaks of merging), so the other's
    /// card doesn't take it in and the other's merge doesn't settle it.
    #[test]
    fn a_held_merge_wait_is_its_own_prs_not_another_named_beside_it() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let space = "checkout-flow";
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let pr = |n: u64, state: &str, status: &str| crate::prs::Pr {
            repo: "acme/shop-api".into(),
            number: n,
            base: "main".into(),
            state: state.into(),
            mergeable: "mergeable".into(),
            session: "tw-r1".into(),
            space: Some(space.into()),
            waiting: state == "open",
            found_ms: 1_000,
            closed_ms: (state != "open").then(crate::history::now_ms),
            review: Some(review(status)),
            ..Default::default()
        };
        d.sync_prs(&[pr(41, "open", "reviewing"), pr(12, "open", "agreed")]);
        assert_eq!(d.list(None, false)["count"], 1, "#12's merge card");
        let msg = "PR #41 sits waiting for your merge; #12 rides along with it. Over to you for the merge now; afterwards I keep an eye on the sandbox.";
        let req = questions::waits_for_user(msg).unwrap();
        let w = a.waiting_in(Some(space.into()), "tw-r1", "shop", None, msg, &req, "", false, false).unwrap();
        assert_eq!(d.list(None, false)["count"], 1, "held: only #12's merge card");
        assert!(a.fold_waits_into_merges().is_empty(), "not #12's card's");
        let merged = pr(12, "merged", "agreed");
        d.sync_prs(&[pr(41, "open", "reviewing"), merged.clone()]);
        assert!(!a.settled_by_merge(&merged, "github").contains(&w.id), "#12's merge doesn't settle it");
        assert!(a.get(&w.id).is_some());
        assert_eq!(d.list(None, false)["count"], 0, "still held while #41's review runs");
        assert!(user.lock().unwrap().iter().all(|l| !l.contains("sandbox")), "never said: {:?}", user.lock().unwrap());
    }

    /// The report: two decisions in one space, one a PR's merge card. The
    /// user merges that PR: its card is over, merged; the other (a session's
    /// dialog, and a raised choice) stays open.
    #[test]
    fn a_merge_in_a_space_settles_only_its_own_card() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let space = "support-chat-attachments";
        let set = release_dialog();
        a.upsert(set.clone());
        // The user's to answer: its card is in the queue.
        a.escalate(&set.id, "the release scope is the user's");
        a.publish();
        let raised = d.raise(crate::decisions::Raise {
            by_tower: true,
            space: Some(space.into()),
            who: Some(crate::decisions::Who::new("t1mv", "eyz mediaroom serverles")),
            why: "deploy".into(),
            text: "MediaRoom's production release: ship only the support attachments, or all of dev?".into(),
            detail: "#1580 is merged into dev, so it would be in either release.".into(),
            options: vec![crate::decisions::Opt { label: "Attachments only".into(), ..Default::default() }, crate::decisions::Opt { label: "All of dev".into(), ..Default::default() }],
        })
        .0
        .id;
        // #1580's (t1mv's) and #966's (t1n0's, the same space) merge cards.
        let pr = |repo: &str, n: u64, session: &str| crate::prs::Pr {
            repo: repo.into(),
            number: n,
            base: "dev".into(),
            state: "open".into(),
            session: session.into(),
            space: Some(space.into()),
            waiting: true,
            found_ms: 1_000,
            ..Default::default()
        };
        let (mediaroom, eyzflow) = (pr("eyzhub/eyz-mediaroom-serverless", 1580, "t1mv"), pr("eyzhub/eyzflow", 966, "t1n0"));
        d.sync_prs(&[mediaroom.clone(), eyzflow.clone()]);
        let open = |kind: &str| d.list(None, false)["decisions"].as_array().unwrap().iter().filter(|c| c["kind"] == kind).count();
        assert_eq!((open("merge"), open("question"), open("choice")), (2, 1, 1));
        // The user merges each: only that PR's card closes.
        let mut now = vec![mediaroom, eyzflow];
        for i in [1, 0] {
            now[i].state = "merged".into();
            assert!(a.settled_by_merge(&now[i], "mac").is_empty(), "#{}'s merge settles no question of the release", now[i].number);
            d.sync_prs(&now);
            assert_eq!(open("merge"), i, "#{}'s card only", now[i].number);
        }
        let list = d.list(None, true);
        let closed: Vec<(String, String)> = list["closed"].as_array().unwrap().iter().map(|c| (c["kind"].as_str().unwrap_or("").to_string(), c["answer"].as_str().unwrap_or("").to_string())).collect();
        assert_eq!(closed, vec![("merge".to_string(), "merged".to_string()); 2], "only the merge cards closed: {closed:?}");
        assert_eq!((open("merge"), open("question"), open("choice")), (0, 1, 1), "the release question and the raised choice stay");
        assert!(a.get(&set.id).is_some(), "the dialog's set is still open");
        assert!(d.get(&raised).is_some_and(|c| c.closed_ms.is_none()));
    }

    #[test]
    fn a_question_names_a_pr_by_its_number_or_its_link() {
        assert!(names_pr("Close release PR #786 into main, or leave it open?", "eyzhub/eyzflow", 786));
        assert!(names_pr("see https://github.com/eyzhub/eyzflow/pull/786 first", "eyzhub/eyzflow", 786));
        assert!(!names_pr("PR #7860 is another one", "eyzhub/eyzflow", 786));
        assert!(!names_pr("issue a#786", "eyzhub/eyzflow", 786));
        assert!(!names_pr("https://github.com/eyzhub/other/pull/786", "eyzhub/eyzflow", 786), "another repo's link names another PR");
        assert!(!names_pr("https://github.com/eyzhub/eyzflow/pull/7860", "eyzhub/eyzflow", 786));
        assert!(CloseWhy::Settled { what: "PR #786 was merged on GitHub".into() }.late("q1", "web").starts_with("already answered"));
    }

    #[test]
    fn a_turn_ending_on_a_pr_says_it_waits_for_the_merge() {
        let pr = |n: u64, base: &str, checks: &str, mergeable: &str| crate::prs::Pr {
            repo: "o/app".into(),
            number: n,
            base: base.into(),
            state: "open".into(),
            mergeable: mergeable.into(),
            checks: crate::prs::Checks { state: checks.into(), failing: vec!["lint".into()], ..Default::default() },
            ..Default::default()
        };
        assert_eq!(pr_line("mediaroom", &[pr(1250, "main", "passing", "mergeable")]), "mediaroom opened PR #1250 into main: it waits for your merge, in the chat");
        assert_eq!(
            pr_line("sdk", &[pr(88, "dev", "failing", "mergeable"), pr(89, "main", "pending", "conflicting")]),
            "sdk opened PR #88 into dev, but 1 check failing: lint and PR #89 into main, but it has conflicts: they wait for your merge, in the chat"
        );
        // The orchestrator's turn ends on eyzflow's PR: eyzflow opened it, not the orchestrator.
        let owned = |n: u64, name: &str| crate::prs::Pr { name: name.into(), ..pr(n, "dev", "passing", "mergeable") };
        assert_eq!(pr_line("orchestrator", &[owned(884, "eyzflow")]), "eyzflow opened PR #884 into dev: it waits for your merge, in the chat");
        assert_eq!(
            pr_line("orchestrator", &[owned(879, "eyzflow"), owned(1479, "mediaroom"), owned(880, "eyzflow")]),
            "eyzflow opened PR #879 into dev and PR #880 into dev; mediaroom opened PR #1479 into dev: they wait for your merge, in the chat"
        );
    }

    /// The missed release: a turn that ends waiting for the user to merge
    /// becomes a card that is theirs from the start (the brain isn't asked
    /// to answer it), said in plain words unless a watch reports that turn,
    /// and said once.
    #[test]
    fn a_turn_waiting_for_the_user_goes_straight_to_them() {
        let (a, brain) = asks();
        let user = Arc::new(Mutex::new(Vec::<String>::new()));
        let u = user.clone();
        a.set_notify(move |addr, text| u.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{addr}: {text}")));
        let said = || user.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let msg = "PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it. I'll wait.";
        let req = questions::waits_for_user(msg).unwrap();
        let set = a.waiting("tw-wait-1", "mediaroom", None, msg, &req, "Release the ticket change", false).unwrap();
        assert_eq!(set.title, "PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it.");
        assert_eq!((set.kind.as_str(), set.decision.as_deref(), set.status.as_str()), ("text", Some("escalate"), "open"));
        assert_eq!(set.reason, questions::WAITS);
        assert!(a.list().iter().any(|s| s.id == set.id), "on the panel and the phone as an open card");
        assert_eq!(said(), vec!["tw-wait-1: mediaroom waits for you: PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it"]);
        assert!(told(&brain, 1).is_empty(), "the brain isn't asked to answer it");
        // The same turn read again: nothing new, nothing said again.
        assert!(a.waiting("tw-wait-1", "mediaroom", None, msg, &req, "", false).is_none());
        assert_eq!(said().len(), 1);
        // Watched: the card, but the watch's report says it (through the brain).
        assert!(a.waiting("tw-wait-2", "sdk", None, msg, &req, "", true).is_some());
        assert_eq!(said().len(), 1);
        // Its job stays blocked while the card is open (the radar asks).
        assert!(a.waits_on("tw-wait-1") && a.waits_on("tw-wait-2") && !a.waits_on("tw-other"));
    }

    /// Asks whose sets that are the user's become decisions, in a tower that
    /// tells `level`; and what the user is told.
    pub fn deciding(level: fn() -> crate::tell::Level) -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<String>>>) {
        let (a, _) = asks();
        let d = super::super::decisions::Decisions::telling(a.shared.clone(), level);
        let a = a.with_decisions(d.clone());
        let user = Arc::new(Mutex::new(Vec::<String>::new()));
        let u = user.clone();
        a.set_notify(move |addr, text| u.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{addr}: {text}")));
        (a, d, user)
    }

    /// A card kept from before an update sends its labels, on the card and in the queue, and pressed there
    /// that is what goes in. So does the card that comes when its session went on and asks the same again.
    /// The generic ones stay as they are, and so does all that this tower kept itself.
    #[test]
    fn a_card_kept_from_before_an_update_sends_its_labels() {
        let one = |label: &str, sends: &str| questions::Rec { label: label.into(), why: String::new(), choice: json!({ "other": sends }), ..Default::default() };
        let hidden = || vec![one("Paint the gate blue", "Paint the gate blue, and only if it is dry the fence as well."), one("Not yet", "Leave the gate, and sweep the yard first.")];
        let cut = vec![one("Paint the gate and the fence behind it blue, and…", "Paint both blue,\nand send the bill."), one("Not yet", "Not yet.")];
        // Its pick holds off, and another one was cut: the pick stays what it was.
        let beside = vec![
            questions::Rec { why: "it rained".into(), ..one("Not yet, the paint is wet", "Not yet, the paint is wet. Sweep the yard.") },
            one("Paint the gate and the fence behind the old shed…", "Paint the gate and the fence behind the old shed, both blue."),
            one("Another colour…", "Another colour…"),
        ];
        let new = vec![one("Paint the gate blue…", "Paint the gate blue…"), one("Not yet", "Not yet")];
        let go = "Go ahead with what you proposed.";
        // A tower put the question in its own words: its session never saw them.
        let towers = "Is the gate to be blue?";
        for (what, recs, older, sends) in [
            ("a tower's question", hidden(), true, "Is the gate to be blue? Paint the gate blue"),
            ("hidden words", hidden(), true, "Paint the gate blue"),
            ("this tower's own file", hidden(), false, "Paint the gate blue, and only if it is dry the fence as well."),
            ("cut", cut, true, "Paint both blue, and send the bill."),
            ("another one is cut", beside, true, "Not yet, the paint is wet"),
            ("generic", crate::choices::generic(), true, go),
            ("sends its label", new, true, "Paint the gate blue…"),
        ] {
            // Its card is there again, or its session went on after that and asks the same once more. A
            // tower's own scores say nothing about who wrote the answers: one may pass a question on
            // without any, and it gets its buttons then.
            let by_tower = what == "a tower's question";
            for (again, scored) in [(false, false), (false, true), (true, false)].into_iter().filter(|(again, _)| !(by_tower && *again)) {
                let what = format!("{what}, asked again: {again}, scored: {scored}");
                let dir = tmp("labels");
                let (questions_at, decisions_at) = (dir.0.join("questions.json"), dir.0.join("decisions.json"));
                let run = || {
                    let (a, _) = asks();
                    let d = super::super::decisions::Decisions::at(a.shared.clone(), decisions_at.clone());
                    (a.stored_at(questions_at.clone()).with_decisions(d.clone()), d)
                };
                {
                    let (a, _d) = run();
                    let mut set = questions::wait_set("tw-l1", "yard", GATE, GATE_ASK, "");
                    set.created_ms = Some(1);
                    set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: recs.clone() }]);
                    set.scores = scored.then(Default::default);
                    // (Also where the tower read that it does wait for the user: its reason is a wait's.)
                    if by_tower {
                        (set.reason, set.tabs[0].question) = (if scored { questions::DOES_WAIT } else { "it is a matter of taste" }.into(), towers.into());
                    }
                    a.upsert(set);
                }
                for path in [&questions_at, &decisions_at].into_iter().filter(|_| older) {
                    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                    assert_eq!(file.as_object_mut().unwrap().remove("labels"), Some(json!(true)), "{what}");
                    std::fs::write(path, file.to_string()).unwrap();
                }
                let (mut a, d) = run();
                let typed = Arc::new(Mutex::new(vec![]));
                let t = typed.clone();
                a.types = Arc::new(move |_: &str, text: &str| {
                    t.lock().unwrap().push(text.to_string());
                    Ok(())
                });
                a.finds = Arc::new(|_: &str| hc::Lookup::Found(json!({ "state": "live", "status": "idle" })));
                let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse(if again { "working" } else { "done" }), turn: None };
                a.restore_from(Saved::load(&questions_at), &mut look, &|_| false, crate::history::now_ms());
                assert_eq!(a.list().len(), 1, "{what}");
                if again {
                    // (A later turn that nobody says anything of.)
                    a.close_where("tw-l1", |s| s.kind == "text", |s| over_why(s, false), true);
                    assert!(a.list().is_empty(), "{what}");
                    a.waiting("tw-l1", "yard", Some(2), GATE, GATE_ASK, "", false).unwrap();
                }
                let set = a.list().remove(0);
                let card = d.for_question(&set.id)[0].clone();
                let on_set: Vec<Value> = set.recommendations.unwrap()[0].options.iter().map(|o| json!([o.label, o.choice["other"]])).collect();
                let on_card: Vec<Value> = d.get(&card).unwrap().options.iter().map(|o| json!([o.label, o.answers[0]["choice"]["other"]])).collect();
                assert_eq!(on_set, on_card, "{what}");
                // The same answers in the same order: the pick is the tower's still, and why.
                let shown = d.get(&card).unwrap().options;
                assert_eq!(shown.iter().map(|o| (o.pick, o.why.as_str())).collect::<Vec<_>>(), recs.iter().enumerate().map(|(i, r)| (i == 0, r.why.as_str())).collect::<Vec<_>>(), "{what}");
                if older && recs != crate::choices::generic() {
                    let says = |label: &Value| if by_tower { json!(format!("{towers} {}", label.as_str().unwrap())) } else { label.clone() };
                    assert!(on_card.iter().all(|o| says(&o[0]) == o[1]), "{what}: each sends what stands on the card: {on_card:?}");
                }
                let send = |_: &str, _: &str| -> Result<Value> { panic!("it is typed") };
                super::super::decisions::tests::answered_with(&d, &a, &card, &json!({ "choice": 0 }), &send);
                assert_eq!(*typed.lock().unwrap(), [sends], "{what}");
            }
        }
    }

    /// An answer pressed before an update that still waits for its session goes in as its button said.
    /// Not a tower's own, whose words were for the session, and not what the user typed.
    #[test]
    fn an_answer_that_waits_over_an_update_goes_in_as_its_button_said() {
        let hidden = "Paint the gate blue, and only if it is dry the fence as well.";
        let whole = "Paint both blue,\nand send the bill.";
        let one = |label: &str, sends: &str| questions::Rec { label: label.into(), why: String::new(), choice: json!({ "other": sends }), ..Default::default() };
        let recs = vec![one("Paint the gate blue", hidden), one("Paint the gate and the fence…", whole), one("Not yet", "Not yet.")];
        for (text, own, older, goes_in) in [
            (hidden, false, true, "Paint the gate blue"),
            (hidden, true, true, hidden),
            (hidden, false, false, hidden),
            (whole, false, true, whole),
            ("Paint it blue, and the fence.", false, true, "Paint it blue, and the fence."),
            ("Not yet.", false, true, "Not yet"),
        ] {
            for asked in [true, false] {
                let what = format!("{text:?}, own: {own}, older: {older}");
                let dir = tmp("labels-wait");
                let path = dir.0.join("questions.json");
                let mut set = questions::wait_set("tw-l2", "yard", GATE, GATE_ASK, "");
                set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: recs.clone() }]);
                let r = Reply { own, card: Some(Box::new(SavedSet::of(&set))), request: asked.then(|| text.to_string()), ..Reply::to(&set, text, None, &SessionStatus::Working, !own, 1_000) };
                let kept = Saved { replies: [("tw-l2".to_string(), r)].into(), labels: !older, ..Default::default() };
                kept.write(&path).unwrap();
                let now = Saved::load(&path).replies.remove("tw-l2").unwrap();
                assert_eq!((now.text.as_str(), now.request.as_deref()), (goes_in, asked.then_some(goes_in)), "{what}");
                let sends: Vec<Value> = now.card.unwrap().set.recommendations.unwrap()[0].options.iter().map(|o| o.choice["other"].clone()).collect();
                assert_eq!(sends[0], if older { "Paint the gate blue" } else { hidden }, "{what}: its card, if it is taken back");
            }
        }
        // A tower's own questions, which the session never saw: each stands in front of its answer.
        let mut set = questions::text_set("tw-l2", "yard", "Should I keep the old gate, or take it down?", "");
        set.reason = "it deletes or overwrites".into();
        set.tabs = ["Take the old gate down?", "Its hinges as well"].map(|q| questions::Tab { question: q.into(), ..Default::default() }).to_vec();
        let of = |tab, label: &str, sends: &str| questions::TabRecs { tab, options: vec![one(label, sends)] };
        set.recommendations = Some(vec![of(0, "Yes", "Take the old gate down."), of(1, "No", "Leave the hinges.")]);
        let mut kept = SavedSet::of(&set);
        kept.labelled();
        let pick = |tab: usize| questions::Answer { tab, choice: kept.set.recommendations.as_ref().unwrap()[tab].options[0].choice.clone(), ..Default::default() };
        assert_eq!(questions::compose_reply(&kept.set, &[pick(0), pick(1)]).unwrap(), "1. Take the old gate down? Yes\n2. Its hinges as well: No");
        // Pressed before the update and still waiting: each of its lines, but not one the user typed.
        let one_of = |r: &str, says: &str, asks: &str| {
            let mut r = Reply { card: Some(Box::new(SavedSet::of(&set))), request: Some("as it was".into()), ..Reply::to(&set, r, None, &SessionStatus::Working, true, 1_000) };
            r.labelled();
            assert_eq!((r.text.as_str(), r.request.as_deref()), (says, Some(asks)));
        };
        one_of(
            "1. Take the old gate down.\n2. Leave the hinges.",
            "1. Take the old gate down? Yes\n2. Its hinges as well: No",
            "Take the old gate down? Yes\nIts hinges as well: No",
        );
        one_of("1. Keep it.\nIt is fine.\n2. Leave the hinges.", "1. Keep it.\nIt is fine.\n2. Its hinges as well: No", "Keep it.\nIt is fine.\nIts hinges as well: No");
        one_of("2. Leave the hinges.", "2. Its hinges as well: No", "Its hinges as well: No");
        one_of("1. Keep it.\n2. Take them off too.", "1. Keep it.\n2. Take them off too.", "as it was");
        set.tabs.truncate(1);
        set.recommendations.as_mut().unwrap().truncate(1);
        let mut r = Reply { card: Some(Box::new(SavedSet::of(&set))), request: Some("Take the old gate down.".into()), ..Reply::to(&set, "Take the old gate down.", None, &SessionStatus::Working, true, 1_000) };
        r.labelled();
        assert_eq!((r.text.as_str(), r.request.as_deref()), ("Take the old gate down? Yes", Some("Take the old gate down? Yes")));
        assert_eq!(Reply { asked: "Take the old gate down?".into(), ..r }.words(), "Take the old gate down? Yes", "its question once");
        // A label that is a whole sentence already, and a question of the session's own.
        let sends = |question: &str, label: &str| {
            let mut set = set.clone();
            set.tabs[0].question = question.into();
            set.recommendations = Some(vec![of(0, label, "Take it down, and carry the wood to the shed.")]);
            let mut kept = SavedSet::of(&set);
            kept.labelled();
            kept.set.recommendations.unwrap()[0].options[0].choice["other"].as_str().unwrap().to_string()
        };
        assert_eq!(sends("Take the old gate down?", "Take the old gate down."), "Take the old gate down? Take the old gate down.");
        assert_eq!(sends("Should I keep the old gate, or take it down?", "Take it down"), "Take it down");
        // The generic ones: as they were.
        let mut set = questions::wait_set("tw-l2", "yard", GATE, GATE_ASK, "");
        set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: crate::choices::generic() }]);
        let mut r = Reply { card: Some(Box::new(SavedSet::of(&set))), ..Reply::to(&set, "Go ahead with what you proposed.", None, &SessionStatus::Working, true, 1_000) };
        r.labelled();
        assert_eq!(r.text, "Go ahead with what you proposed.");
    }

    /// Three sessions end their turns waiting for the same thing: a decision
    /// each, each said once. One closes when its session is answered,
    /// dismissed, or gone, and leaves the others alone.
    #[test]
    fn the_same_wait_from_three_sessions_is_three_decisions_each_said_once() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let said = || user.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let msg = "PR #1273 is ready. Still waiting on you: merging #1273 into dev.";
        let req = questions::waits_for_user(msg).unwrap();
        // The first is watched: at a quiet level the brain's words are for the record, so the tower says it itself.
        let first = a.waiting("tw-d1", "web", None, msg, &req, "", true).unwrap();
        a.waiting("tw-d2", "api", None, msg, &req, "", false).unwrap();
        a.waiting("tw-d3", "sdk", None, msg, &req, "", false).unwrap();
        assert_eq!(said(), [("tw-d1", "web"), ("tw-d2", "api"), ("tw-d3", "sdk")].map(|(t, n)| format!("{t}: {n} waits for you: {}", req.trim_end_matches('.'))));
        let st = a.shared.get();
        assert_eq!((st.questions.len(), st.decisions.len(), st.decisions_count), (3, 3, 3));
        let id = d.for_question(&first.id)[0].clone();
        let v = st.decisions.iter().find(|v| v["id"] == id.as_str()).unwrap();
        assert_eq!((v["kind"].as_str(), v["waiting"].as_u64(), v["count"].as_u64(), v["state"].as_str()), (Some("question"), Some(1), Some(1), Some("open")));
        assert_eq!((v["why"].as_str(), v["question_id"].as_str()), (Some(questions::WAITS), Some(first.id.as_str())));
        // One of them works again, on what the user typed there (its hook says so): two wait.
        a.seen("tw-d1", &json!({}), &SessionStatus::Working);
        a.typed_there("tw-d1", "merged it, go on", crate::history::now_ms());
        assert_eq!((a.shared.get().decisions_count, d.get(&id).map(|d| d.state)), (2, Some(crate::decisions::State::Answered)));
        // One is dismissed, the last one's session ends.
        let second = a.list().into_iter().find(|s| s.session == "tw-d2").unwrap();
        let two = d.for_question(&second.id)[0].clone();
        a.dismiss(&second.id).unwrap();
        assert_eq!((a.shared.get().decisions_count, d.get(&two).map(|d| d.state)), (1, Some(crate::decisions::State::Dismissed)));
        a.seen("tw-d3", &Value::Null, &SessionStatus::Gone);
        assert_eq!((a.shared.get().decisions.len(), a.shared.get().decisions_count), (0, 0));
        // The same wait later is a new decision, said again.
        a.waiting("tw-d4", "docs", None, msg, &req, "", false).unwrap();
        assert_eq!(said().len(), 4);
        assert!(![id, two].contains(&a.shared.get().decisions[0]["id"].as_str().unwrap().to_string()));
    }

    /// "(d) and (c)" was what the user could pick. The brain writes it again
    /// in words, and what it writes the second time stands.
    #[test]
    fn a_card_worded_in_codes_goes_back_to_the_brain_once() {
        let recs = |label: &str| json!([{"tab": 0, "options": [{"label": label, "why": "the tests pass", "choice": 0}]}]);
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let asked = |n: u64| {
            let mut p = perm("approve Bash: git push origin main");
            (p.id, p.session) = (format!("q{n:012x}"), format!("tw-code{n}"));
            a.upsert(p.clone());
            p.id
        };
        let id = asked(0xc0de1);
        let why = a.recommend(&id, &recs("(d) and (c)"), Some("escalate"), "the user decides", false).unwrap_err().to_string();
        assert!(why.contains("sees only the card") && why.contains("(d)"), "{why}");
        assert_eq!(a.get(&id).unwrap().state.decision, Decision::Deciding, "still open for it");
        let s = a.recommend(&id, &recs("Gift note for everyone, prices first"), Some("escalate"), "the user decides", false).unwrap();
        assert_eq!(s.recommendations.unwrap()[0].options[0].label, "Gift note for everyone, prices first");
        let id = asked(0xc0de2);
        assert!(a.recommend(&id, &recs("(d)"), None, "", false).is_err());
        assert_eq!(a.recommend(&id, &recs("(d)"), None, "", false).unwrap().recommendations.unwrap()[0].options[0].label, "(d)", "never stuck on its wording");
        // A file's name is no code, even one that looks like it.
        let id = asked(0xc0de4);
        assert!(a.recommend(&id, &recs("Yes, delete f412.csv"), Some("escalate"), "it deletes", false).is_ok());
        // The brain calls it routine; a push to main is the user's all the same, and so is its card.
        let id = asked(0xc0de3);
        assert!(a.recommend(&id, &recs("(d)"), Some("auto"), "routine", false).is_err());
    }

    fn code_text(a: &Asks, n: &str) -> QuestionSet {
        a.upsert(QuestionSet { space: Some("Shop".into()), ..questions::text_set(&format!("tw-{n}"), "shop api", "The fix is in.\n\nShall I do (d) and (c), or only (b)?", "") })
    }

    fn code_recs(x: &str, y: &str) -> Value {
        json!([{"tab": 0, "question": "What goes in first?", "options": [
            {"label": x, "why": "the tests pass", "choice": {"other": "(d) and (c), prices first."}},
            {"label": y, "why": "smaller", "choice": {"other": "Only (b)."}}]}])
    }

    fn code_labels(s: &QuestionSet) -> Vec<String> {
        s.recommendations.iter().flatten().flat_map(|r| &r.options).map(|o| o.label.clone()).collect()
    }

    /// No other words come: the card has the brain's own answers, codes and
    /// all, never "Go ahead" and "Not yet" on a question of which one.
    #[test]
    fn a_card_that_is_never_reworded_keeps_the_brains_first_answers() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let set = code_text(&a, "first");
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        // Its screen is read again meanwhile: the same question, and its first answers with it.
        code_text(&a, "first");
        assert!(user.lock().unwrap().is_empty() && a.get(&set.id).unwrap().state.decision == Decision::Deciding);
        std::thread::sleep(std::time::Duration::from_millis(700));
        let s = a.get(&set.id).unwrap();
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Escalated, "yours"));
        assert_eq!(code_labels(&s), ["(d) and (c)", "Only (b)"]);
        assert_eq!(user.lock().unwrap().len(), 1, "told once");
        assert_eq!(d.get(&d.for_question(&set.id)[0]).unwrap().options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["(d) and (c)", "Only (b)"]);
    }

    /// Asked for other words near the end of its wait, the brain still has
    /// time to write them; and the session still gets the codes it knows.
    #[test]
    fn a_card_sent_back_late_still_waits_for_its_new_words() {
        let (a, _, user) = deciding(|| crate::tell::Level::Decisions);
        let set = code_text(&a, "late");
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert!(a.get(&set.id).unwrap().state.decision == Decision::Deciding, "past the first wait");
        let s = a.recommend(&set.id, &code_recs("Gift note for everyone, prices first", "Only the gift note"), Some("escalate"), "yours", false).unwrap();
        let pick = Answer { tab: 0, choice: s.recommendations.clone().unwrap()[0].options[0].choice.clone(), attachments: vec![] };
        assert_eq!(questions::compose_reply(&s, &[pick]).unwrap(), "(d) and (c), prices first.");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(code_labels(&a.get(&set.id).unwrap()), ["Gift note for everyone, prices first", "Only the gift note"]);
        assert_eq!(user.lock().unwrap().len(), 1);
    }

    /// The brain said "auto", its own scores made it the user's: that card
    /// is read by the user like any other.
    #[test]
    fn a_card_the_scores_make_the_users_is_checked_too() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let said = |confidence| questions::Said { risk: Some(crate::scoring::Risk::Medium), confidence: Some(confidence), ..Default::default() };
        let set = code_text(&a, "unsure");
        let why = a.recommend_scored(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("auto"), "routine", false, &said(0.5)).unwrap_err().to_string();
        assert!(why.contains("sees only the card"), "{why}");
        // What the tower does answer itself isn't held up, whatever the brain called it.
        let set = code_text(&a, "sure");
        let s = a.recommend_scored(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false, &said(0.99)).unwrap();
        assert_eq!(s.state.decision, Decision::Auto);
    }

    /// "Delete f412.csv" became "Delete the old export", and that went in because "Keep f412.csv" still said it.
    #[test]
    fn an_answer_that_loses_its_own_name_doesnt_stand() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        for (n, (x, y), new) in [("other", ("Delete f412.csv (d)", "Keep f412.csv"), "Delete the old export"), ("dot", ("Delete .env (d)", "Keep it"), "Delete a settings file")] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &code_recs(x, y), Some("escalate"), "yours", false).is_err());
            let s = a.recommend(&set.id, &code_recs(new, y), Some("escalate"), "yours", false).unwrap();
            assert_eq!(code_labels(&s), [x, y]);
        }
    }

    /// Second words with no answers in them: the first ones stand.
    #[test]
    fn second_words_without_answers_dont_stand() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let set = code_text(&a, "empty");
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        let _ = a.recommend(&set.id, &json!([{"tab": 0, "question": "What goes in first?", "options": []}]), Some("escalate"), "yours", false);
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert_eq!(code_labels(&a.get(&set.id).unwrap()), ["(d) and (c)", "Only (b)"]);
    }

    /// Sent back, then another question, then this one again: the old wait isn't its wait.
    #[test]
    fn a_question_asked_again_isnt_cut_short_by_its_old_wait() {
        let (mut a, _, user) = deciding(|| crate::tell::Level::Decisions);
        a.waits.brain_ms = 2_000;
        let set = code_text(&a, "again");
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        a.upsert(QuestionSet { space: Some("Shop".into()), ..questions::text_set("tw-again", "shop api", "Something else.\n\nShall I start the release notes?", "") });
        assert_eq!(code_text(&a, "again").id, set.id);
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert!(a.get(&set.id).unwrap().state.decision == Decision::Deciding, "the brain is still writing: {:?}", code_labels(&a.get(&set.id).unwrap()));
        assert!(user.lock().unwrap().is_empty());
    }

    fn code_whys(s: &QuestionSet) -> Vec<String> {
        s.recommendations.iter().flatten().flat_map(|r| &r.options).map(|o| o.why.clone()).collect()
    }

    /// New words may explain an answer, never take the place of what it was
    /// called without that standing under them.
    #[test]
    fn an_answers_first_words_stay_with_it() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let set = code_text(&a, "both");
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        a.recommend(&set.id, &code_recs("Gift note for everyone, prices first", "Only (b)"), Some("escalate"), "yours", false).unwrap();
        let v = d.get(&d.for_question(&set.id)[0]).unwrap().view(false);
        assert_eq!(
            v["options"],
            json!([
                { "label": "Gift note for everyone, prices first", "was": "(d) and (c)", "why": "First called: (d) and (c)\nthe tests pass", "pick": true },
                { "label": "Only (b)", "why": "smaller", "pick": false }
            ])
        );
        // One that deletes keeps its own words on top, whatever the new ones say; so does one whose name is gone.
        for (n, own, new) in [("lost", "Delete f412.csv (d)", "Delete the old export"), ("kept", "Delete f412.csv (d)", "Delete last year's export f412.csv"), ("branch", "Merge (d) into dev", "Merge the gift note into main"), ("not", "Do not delete (d)", "Delete the gift note"), ("table", "Drop the table users (d)", "Drop an old table"), ("name", "Use f412.csv (d)", "Use the old export")] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &code_recs(own, "Keep it"), Some("escalate"), "yours", false).is_err());
            let s = a.recommend(&set.id, &code_recs(new, "Keep it"), Some("escalate"), "yours", false).unwrap();
            assert_eq!((code_labels(&s), code_whys(&s)), (vec![own.to_string(), "Keep it".into()], vec![format!("In the tower's words: {new}\nthe tests pass"), "smaller".into()]));
            assert_eq!(s.state.decision, Decision::Escalated);
        }
    }

    /// The same two answers the other way round: "Delete …" never stands
    /// under "Keep …", and a tap sends what its answer says.
    #[test]
    fn new_words_find_their_answer_by_what_it_sends() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let opts = |list: &[(&str, &str)]| json!([{"tab": 0, "question": "What goes in first?", "options": list.iter().map(|(l, c)| json!({"label": l, "why": "", "choice": {"other": c}})).collect::<Vec<_>>()}]);
        let sent = |s: &QuestionSet| s.recommendations.iter().flatten().flat_map(|r| &r.options).map(|o| (o.label.clone(), o.was.clone(), o.choice["other"].as_str().unwrap().to_string())).collect::<Vec<_>>();
        let is = |rows: &[(&str, &str, &str)]| rows.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect::<Vec<_>>();
        let first = opts(&[("Take (d)", "(d)."), ("Take (b)", "(b).")]);
        for (n, new, stands) in [
            ("turned", opts(&[("The small one", "(b)."), ("The big one", "(d).")]), is(&[("The big one", "Take (d)", "(d)."), ("The small one", "Take (b)", "(b).")])),
            // One sends other words now, or both, or one is missing, or a question is: the first version stands.
            ("one", opts(&[("The small one", "(b)."), ("The big one", "(d), the big one.")]), is(&[("Take (d)", "", "(d)."), ("Take (b)", "", "(b).")])),
            ("unknown", opts(&[("The small one", "The small one."), ("The big one", "The big one.")]), is(&[("Take (d)", "", "(d)."), ("Take (b)", "", "(b).")])),
            ("missing", opts(&[("The big one", "(d).")]), is(&[("Take (d)", "", "(d)."), ("Take (b)", "", "(b).")])),
            ("more", json!([{"tab": 0, "question": "What goes in first?", "options": []}, {"tab": 1, "question": "And then?", "options": []}]), is(&[("Take (d)", "", "(d)."), ("Take (b)", "", "(b).")])),
        ] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &first, Some("escalate"), "yours", false).is_err());
            let s = a.recommend(&set.id, &new, Some("escalate"), "yours", false).unwrap();
            assert_eq!(sent(&s), stands, "{n}");
        }
    }

    /// Two questions at the end of one turn: each keeps its own words, and so does each part of an answer to both.
    #[test]
    fn several_questions_keep_their_first_words_too() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let two = |q: [&str; 2], x: [&str; 2]| json!([
            {"tab": 0, "question": q[0], "options": [{"label": x[0], "why": "simpler", "choice": {"other": "(b)."}}]},
            {"tab": 1, "question": q[1], "options": [{"label": x[1], "why": "", "choice": {"other": "Blue."}}]}]);
        let set = code_text(&a, "two");
        assert!(a.recommend(&set.id, &two(["S2-04 as (b)?", "Which colour?"], ["(b)", "Blue"]), Some("escalate"), "yours", false).is_err());
        a.recommend(&set.id, &two(["Who gets the gift note (S2-04)?", "Which colour?"], ["Everyone", "Blue"]), Some("escalate"), "yours", false).unwrap();
        let v = d.get(&d.for_question(&set.id)[0]).unwrap().view(false);
        assert_eq!((v["title"].as_str(), v["asked"].as_str()), (Some("Who gets the gift note (S2-04)? (and 1 more)"), Some("(1) S2-04 as (b)?")));
        assert!(v["summary"].as_str().unwrap().starts_with("As asked: (1) S2-04 as (b)?\n"), "{v}");
        // The same message read again: the card still says all of that.
        code_text(&a, "two");
        assert_eq!(d.get(&d.for_question(&set.id)[0]).unwrap().view(false), v);
        assert_eq!(v["options"][0], json!({ "label": "Everyone · Blue", "was": "(b) · Blue", "why": "First called: (b) · Blue\nsimpler", "pick": true }));
    }

    /// Other words change what a card says, never how it is decided: "Delete
    /// it" said more softly doesn't become the tower's own yes. And both
    /// are spoken.
    #[test]
    fn new_words_never_change_who_decides() {
        let (a, _, user) = deciding(|| crate::tell::Level::Decisions);
        let sure = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() };
        let one = |q: &str, x: &str| json!([{"tab": 0, "question": q, "options": [{"label": x, "why": "", "choice": {"other": "Take (d)."}}]}]);
        let set = code_text(&a, "soft");
        assert!(a.recommend_scored(&set.id, &one("Delete f412.csv from production (d)?", "Yes (d)"), Some("auto"), "routine", false, &sure).is_err());
        let s = a.recommend_scored(&set.id, &one("Tidy the old export f412.csv?", "Yes, tidy it"), Some("auto"), "routine", false, &sure).unwrap();
        assert_eq!((s.state.decision, s.title.as_str()), (Decision::Escalated, "Delete f412.csv from production (d)?"));
        // The first words said only a letter, and the new ones say that it deletes: both are said.
        let set = code_text(&a, "loud");
        assert!(a.recommend(&set.id, &one("Do (d) now?", "Yes (d)"), Some("escalate"), "yours", false).is_err());
        a.recommend(&set.id, &one("Delete the old price list now?", "Yes, all of it"), Some("escalate"), "yours", false).unwrap();
        let said = user.lock().unwrap().clone();
        assert!(said[0].contains("asks: Delete f412.csv from production (d)"), "{said:?}");
        assert!(said[1].contains("asks: Delete the old price list now? As asked: Do (d) now."), "{said:?}");
    }

    fn code_one(q: &str) -> Value {
        json!([{"tab": 0, "question": q, "options": [{"label": "Yes", "why": "", "choice": {"other": "Take (d)."}}]}])
    }

    /// "Delete (d) now?" keeps its own words on top, and what "(d)" is
    /// stands under them, as the tower's words: on the card, in the question
    /// itself, and when it is said.
    #[test]
    fn a_question_that_deletes_says_what_its_letter_is() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        for (n, own, new) in [
            ("del", "Delete (d) now?", "Delete the old price list (d) now?"),
            ("merge", "Merge (d) into dev?", "Merge the gift note into dev?"),
            ("step", "Deploy S2-04 now?", "Deploy the gift note (S2-04) now?"),
            // Nothing is deleted, but a name is gone from the new words.
            ("name", "Show f412.csv or (d)?", "Show the old export or the new one?"),
        ] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &code_one(own), Some("escalate"), "yours", false).is_err());
            let s = a.recommend(&set.id, &code_one(new), Some("escalate"), "yours", false).unwrap();
            assert_eq!((s.tabs[0].question.as_str(), s.tabs[0].was.as_str(), s.tabs[0].also.as_str()), (own, "", new));
            let v = d.get(&d.for_question(&set.id)[0]).unwrap().view(false);
            assert_eq!((v["title"].as_str(), v["asked"].as_str(), v["also"].as_str()), (Some(own), Some(""), Some(new)));
            assert!(v["summary"].as_str().unwrap().starts_with(&format!("In the tower's words: {new}\n")), "{v}");
            let said = user.lock().unwrap().last().cloned().unwrap();
            assert!(said.contains(&format!("asks: {own} In the tower's words: {}", new.trim_end_matches('?'))), "{said}");
            // The same message read again: it still says so.
            code_text(&a, n);
            assert_eq!(d.get(&d.for_question(&set.id)[0]).unwrap().view(false), v);
        }
    }

    /// Who hears a question can't look below it: what stands there is said
    /// too, whatever the words are, and none of it is lost at an empty line.
    #[test]
    fn a_question_is_said_with_its_first_words() {
        let (a, _, user) = deciding(|| crate::tell::Level::Decisions);
        for (n, own, new, all) in [
            ("tidy", "Empty the queue (d) now?", "Tidy the queue now?", "asks: Tidy the queue now? As asked: Empty the queue (d) now."),
            ("sort", "Put (d) first?", "Put the small list first", "asks: Put the small list first. As asked: Put (d) first."),
            ("lines", "Put (d) first?\n\nIt hides the footer.", "Put the small list first?\n\nIt hides the footer.", "asks: Put the small list first? It hides the footer. As asked: Put (d) first? It hides the footer."),
        ] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &code_one(own), Some("escalate"), "yours", false).is_err());
            a.recommend(&set.id, &code_one(new), Some("escalate"), "yours", false).unwrap();
            let said = user.lock().unwrap().last().cloned().unwrap();
            assert!(said.contains(all), "{said}");
        }
    }

    /// One that comes back from hold is said as whole as it was the first time.
    #[test]
    fn a_question_back_from_hold_is_said_whole_too() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let s = said.clone();
        d.on_back(move |_, line| s.lock().unwrap().push(line.to_string()));
        for (n, own, new, all) in [
            ("held", "Empty the queue (d) now?", "Tidy the queue now?", "Back from hold: Tidy the queue now? As asked: Empty the queue (d) now?. "),
            ("gone", "Delete (d) now?", "Delete the old price list (d) now?", "Back from hold: Delete (d) now? In the tower's words: Delete the old price list (d) now?. "),
        ] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, &code_one(own), Some("escalate"), "yours", false).is_err());
            a.recommend(&set.id, &code_one(new), Some("escalate"), "yours", false).unwrap();
            let id = d.for_question(&set.id)[0].clone();
            d.hold_with(&id, "after lunch", false, "mac").unwrap();
            d.hold_with(&id, "", true, "mac").unwrap();
            let line = said.lock().unwrap().last().cloned().unwrap();
            assert!(line.starts_with(all), "{line}");
        }
    }

    /// The second version has the two questions the other way round, and
    /// their answers send the same: neither gets the other's words.
    #[test]
    fn two_questions_turned_round_keep_their_own_words() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let yes = |t: usize, q: &str| json!({"tab": t, "question": q, "options": [{"label": "Yes", "why": "", "choice": {"other": "Yes."}}]});
        let two = |x: &str, y: &str| json!([yes(0, x), yes(1, y)]);
        let own = two("Show (b) first?", "Hide the footer?");
        for (n, own, new, stands) in [
            ("turned", &own, two("Hide the footer?", "Show the big list first?"), [("Show (b) first?", ""), ("Hide the footer?", "")]),
            ("straight", &own, two("Show the big list first?", "Hide the footer?"), [("Show the big list first?", "Show (b) first?"), ("Hide the footer?", "")]),
            // Asked twice in the same words: nothing is turned round.
            ("twice", &two("Is (b) fine?", "Is (b) fine?"), two("Is the big list fine?", "Is (b) fine?"), [("Is the big list fine?", "Is (b) fine?"), ("Is (b) fine?", "")]),
        ] {
            let set = code_text(&a, n);
            assert!(a.recommend(&set.id, own, Some("escalate"), "yours", false).is_err());
            let s = a.recommend(&set.id, &new, Some("escalate"), "yours", false).unwrap();
            assert_eq!(s.tabs.iter().map(|t| (t.question.as_str(), t.was.as_str())).collect::<Vec<_>>(), stands, "{n}");
        }
    }

    /// The card is up with the first words, and the new ones come: what it
    /// is about hasn't changed (`key`), and a tap with an answer's first
    /// name goes in as that answer.
    #[test]
    fn new_words_on_an_open_card_leave_its_key_and_its_answers() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let set = code_text(&a, "names");
        let old = |mut s: QuestionSet, f: fn(&mut questions::Tab)| {
            f(&mut s.tabs[0]);
            crate::questions::turn_asks(&s)
        };
        assert!(a.recommend(&set.id, &code_one("Put (d) first?"), Some("escalate"), "yours", false).is_err());
        let s = a.recommend(&set.id, &code_one("Put the small list first?"), Some("escalate"), "yours", false).unwrap();
        let first = old(s.clone(), |t| (t.question, t.was) = (std::mem::take(&mut t.was), String::new()));
        assert_eq!(crate::questions::turn_asks(&s), first, "the same question in other words");
        assert_ne!(old(s.clone(), |t| t.was = "Put (b) first?".into()), first);
        let key = d.get(&d.for_question(&set.id)[0]).unwrap().view(false)["key"].as_str().unwrap().to_string();
        assert!(key.contains("put d first") && !key.contains("small list"), "{key}");
    }

    /// The wait for the brain that began with a question's first asking ends
    /// inside its second: it isn't that one's.
    #[test]
    fn the_first_wait_of_a_question_asked_again_doesnt_end_the_new_one() {
        let (mut a, _, user) = deciding(|| crate::tell::Level::Decisions);
        a.waits.brain_ms = 2_000;
        let set = code_text(&a, "wait");
        std::thread::sleep(std::time::Duration::from_millis(1_000));
        a.upsert(QuestionSet { space: Some("Shop".into()), ..questions::text_set("tw-wait", "shop api", "Something else.\n\nShall I start the notes?", "") });
        assert_eq!(code_text(&a, "wait").id, set.id);
        std::thread::sleep(std::time::Duration::from_millis(1_400));
        assert!(a.get(&set.id).unwrap().state.decision == Decision::Deciding && user.lock().unwrap().is_empty(), "2.4 s after the first, 1.4 after the second");
        std::thread::sleep(std::time::Duration::from_millis(1_400));
        assert_eq!((a.get(&set.id).unwrap().state.decision, user.lock().unwrap().len()), (Decision::Escalated, 1), "its own wait does");
    }

    /// A step's number is in the question, letters are on its answers.
    #[test]
    fn a_question_whose_number_is_gone_keeps_its_own_words() {
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        // The brain is told to keep the number, and with it the new words stand.
        let asks = |q: &str, x: &str, y: &str| json!([{"tab": 0, "question": q, "options": [
            {"label": x, "why": "simpler", "choice": {"other": "(b)."}}, {"label": y, "why": "smaller", "choice": {"other": "(d)."}}]}]);
        let old = ("S2-04 as (b) or (d)?", "(b)", "(d)");
        let new = ("Everyone", "Members only");
        for (n, question, stands) in [("step", "Who gets the gift note (S2-04)?", true), ("stepless", "Who gets the gift note?", false)] {
            let set = code_text(&a, n);
            let why = a.recommend(&set.id, &asks(old.0, old.1, old.2), Some("escalate"), "yours", false).unwrap_err().to_string();
            assert!(why.contains("number stays, in brackets"), "{why}");
            let s = a.recommend(&set.id, &asks(question, new.0, new.1), Some("escalate"), "yours", false).unwrap();
            assert_eq!((s.title.as_str(), s.tabs[0].was.as_str()), if stands { (question, old.0) } else { (old.0, "") });
            assert_eq!(code_labels(&s), [new.0, new.1], "each for itself");
        }
    }

    /// The same permission asked in two sessions: one decision with the
    /// tower's pick, said once. While the tower tells everything, each is
    /// said, as before; the decision is still one.
    /// The same permission asked in two sessions: two decisions, each with the
    /// tower's pick and each said. A dialog doesn't say what its session is
    /// at, or where.
    #[test]
    fn a_permission_is_each_sessions_own_card() {
        let ask = |a: &Asks, n: u64, session: &str, name: &str| {
            let mut p = perm("approve Bash: git push origin main");
            (p.id, p.session, p.name) = (format!("q{n:012x}"), session.into(), name.into());
            a.upsert(p.clone());
            let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "the tests pass", "choice": 0}, {"label": "No", "why": "", "choice": 2}]}]);
            a.recommend(&p.id, &recs, Some("auto"), "routine", false).unwrap()
        };
        for (level, alerts) in [(|| crate::tell::Level::Decisions, 2), (|| crate::tell::Level::Results, 2), (|| crate::tell::Level::Everything, 2)] as [(fn() -> crate::tell::Level, usize); 3] {
            let (a, _, user) = deciding(level);
            ask(&a, 1, "tw-p1", "web");
            ask(&a, 2, "tw-p2", "api");
            let said = user.lock().unwrap().clone();
            assert_eq!(said.len(), alerts, "{said:?}");
            assert!(said[0].starts_with("tw-p1: web asks: Allow Bash: git push origin main") && said[0].ends_with("I'd say: Yes."), "{said:?}");
            let st = a.shared.get();
            assert_eq!((st.decisions.len(), st.questions.len()), (2, 2));
            let v = &st.decisions[0];
            assert_eq!((v["kind"].as_str(), v["waiting"].as_u64(), v["pick"].as_str(), v["why"].as_str()), (Some("permission"), Some(1), Some("Yes"), Some("it pushes or merges to a shared branch")), "why: the rule that made it the user's");
            assert_eq!(v["options"][0], json!({ "label": "Yes", "why": "the tests pass", "pick": true }));
        }
    }

    /// Idle is not blocked: a session that only says it is ready, with
    /// nothing asked of it, waits for nothing the user must do.
    #[test]
    fn a_session_that_only_says_it_is_ready_is_not_waiting_for_the_user() {
        for msg in ["I'm waiting for your instructions", "I have no task yet and I'm waiting for your instructions", "I'm on dev and waiting for your instructions"] {
            assert!(questions::waits_for_user(msg).is_some(), "what made it a wait before: {msg}");
            assert!(idle_ready("tw-idle", msg), "{msg}");
        }
        for msg in ["Still waiting on you: merging #1273 into dev", "PR #1250 is open, so you need to merge it. I'll wait."] {
            assert!(!idle_ready("tw-idle", msg), "a real wait: {msg}");
        }
    }

    /// t41's two-tab dialog: read from the screen only (tab 1 has no question
    /// yet), and read whole once the transcript has it.
    pub fn gutter_sets() -> (QuestionSet, QuestionSet) {
        let screen = questions::parse_screen(&fixture("claude-ask-gutter-wrapped.txt")).unwrap();
        let opt = |l: &str, i: usize| questions::Opt { label: l.into(), description: String::new(), key: (i + 1).to_string() };
        let tabs = vec![
            questions::Tab {
                title: "Commit".into(),
                question: screen.question.clone(),
                options: ["Commit on a new branch (Recommended)", "Commit on main", "Don't commit"].iter().enumerate().map(|(i, l)| opt(l, i)).collect(),
                allows_other: true,
                ..Default::default()
            },
            questions::Tab {
                title: "Unmute test".into(),
                question: "Your tower is muted. Do you want it run on your real tower?".into(),
                options: ["Yes, unmute and test", "No, leave it muted"].iter().enumerate().map(|(i, l)| opt(l, i)).collect(),
                allows_other: true,
                ..Default::default()
            },
        ];
        (questions::build("t41", "review", false, &screen, None, "", ""), questions::build("t41", "review", false, &screen, Some(tabs), "", ""))
    }

    #[test]
    fn a_dialog_read_again_keeps_its_card_and_what_still_fits() {
        let (a, t) = asks();
        let (half, whole) = gutter_sets();
        assert!(!half.exact && half.tabs[1].question.is_empty() && half.tabs[1].options.is_empty());
        assert_ne!(half.id, whole.id);
        a.upsert(half.clone());
        assert_eq!(told(&t, 1).len(), 1);
        let recs = json!([
            {"tab": 0, "options": [{"label": "Commit on a new branch", "why": "", "choice": 0}]},
            {"tab": 1, "options": [{"label": "Skip", "why": "", "choice": {"other": "Skip"}}]},
        ]);
        let _ = a.recommend(&half.id, &recs, Some("escalate"), "the user decides", false);
        {
            // Recommended for both tabs (the brain may not get to; the rule decided first).
            let mut i = a.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.sets[0].recommendations = Some(questions::parse_recs(&recs, &half).unwrap());
        }
        let before = a.get(&half.id).unwrap();
        assert_eq!(before.decision.as_deref(), Some("escalate"));

        // Read whole: the same dialog, under a new id that replaces the old one.
        let shown = a.upsert(whole.clone());
        assert_eq!(shown.replaces.as_deref(), Some(half.id.as_str()));
        assert_eq!((shown.decision.as_deref(), shown.reason.as_str()), (Some("escalate"), before.reason.as_str()), "still the user's to decide");
        let kept: Vec<usize> = shown.recommendations.iter().flatten().map(|r| r.tab).collect();
        assert_eq!(kept, [0], "what was recommended for a question nobody had read (\"Skip\") goes");
        assert_eq!(a.list().iter().map(|s| s.id.clone()).collect::<Vec<_>>(), [whole.id.clone()], "one card, the new one");
        assert_eq!(told(&t, 2).len(), 1, "the brain isn't asked again for a card that is the user's");

        // Answers to the old card: tab 0's still fit; tab 1's was to a question not shown.
        let ans = |tab: usize, choice: Value| questions::Answer { tab, choice, attachments: vec![] };
        assert!(questions::answers_still_fit(&half, &whole, &[ans(0, json!(0))]));
        assert!(!questions::answers_still_fit(&half, &whole, &[ans(0, json!(0)), ans(1, json!({"other": "Skip"}))]));

        // Another dialog in the same session isn't a redraw: no carrying over.
        let mut other = whole.clone();
        other.tabs[0].title = "Deploy".into();
        other.id = "qother".into();
        let shown = a.upsert(other);
        assert!(shown.replaces.is_none() && shown.decision.is_none());
    }

    /// A prompt read again under another id before anybody decided (its
    /// status line comes a moment later): the user has heard nothing of it,
    /// so its card is said. Read again after that, it keeps the card.
    #[test]
    fn a_dialog_read_again_before_it_had_a_card_is_said_once() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let said = || user.lock().unwrap_or_else(|e| e.into_inner()).len();
        let [first, then, last] = ["", "approve Bash: ls", "approve Bash: ls -l"].map(perm);
        a.upsert(first.clone());
        let shown = a.upsert(then.clone());
        assert_eq!((shown.id.as_str(), shown.replaces.as_deref(), said()), (then.id.as_str(), Some(first.id.as_str()), 0));
        let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "", "choice": 0 }] }]);
        a.recommend(&then.id, &recs, Some("escalate"), "the user decides", false).unwrap();
        let card = d.for_question(&then.id);
        assert_eq!((card.len(), said()), (1, 1));
        let shown = a.upsert(last.clone());
        assert_eq!((shown.replaces.as_deref(), d.for_question(&last.id), said()), (Some(then.id.as_str()), card, 1));
    }

    /// The x is for what its card showed. The session's next dialog has the same tab titles and comes
    /// onto the same card: when it asks something else, it stays the user's. The same dialog only read
    /// again (whole this time) goes with it.
    #[test]
    fn a_dismissal_is_for_the_dialog_its_card_showed() {
        let (half, whole) = gutter_sets();
        let mut other = whole.clone();
        (other.id, other.tabs[0].question) = ("qother".into(), "Which of the two boats goes into the shed first?".into());
        for (what, first, next, goes) in [("another", &whole, &other, false), ("read again", &half, &whole, true), ("another, half read before", &half, &other, false)] {
            for named in [true, false] {
                let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
                a.upsert(first.clone());
                let _ = a.recommend(&first.id, &json!([]), Some("escalate"), "the user decides", false);
                let [card] = &d.for_question(&first.id)[..] else { panic!("{what}: no card") };
                assert_eq!(a.upsert(next.clone()).replaces.as_deref(), Some(first.id.as_str()), "{what}: this test shows nothing");
                assert_eq!(d.for_question(&next.id), [card.clone()], "{what}: this test shows nothing");
                let shown = if named { vec![first.id.clone()] } else { vec![] };
                let said = d.dismiss_shown(card, &shown, &a).unwrap();
                let gone = goes || !named;
                assert_eq!((said["state"].as_str(), a.get(&next.id).is_none()), (Some(if gone { "dismissed" } else { "open" }), gone), "{what}, named {named}");
                if !gone {
                    assert!(d.get(card).unwrap().closed_ms.is_none(), "{what}");
                    assert_eq!(d.dismiss_shown(card, &[next.id.clone()], &a).unwrap()["state"], "dismissed", "{what}");
                }
            }
        }
        // What was shown of another session's dialog says nothing of this one's.
        let a = deciding(|| crate::tell::Level::Decisions).0;
        other.session = "t-elsewhere".into();
        a.upsert(whole.clone());
        a.upsert(other.clone());
        assert!(!a.another_than(&[whole.id.clone()], &other.id));
        a.upsert(QuestionSet { id: "qthird".into(), session: whole.session.clone(), ..other });
        assert!(a.another_than(&[whole.id.clone()], "qthird"), "this shows nothing");
    }

    #[test]
    fn answering_a_card_whose_dialog_is_gone_closes_it() {
        let (mut a, _t) = asks();
        a.looks = Arc::new(|_: &str| Shown::Nothing);
        let (_, mut whole) = gutter_sets();
        // A session that doesn't exist: no dialog to read now.
        whole.session = "t-qfix-nowhere-0".into();
        a.upsert(whole.clone());
        let e = a.answer(&whole.id, &[questions::Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).unwrap_err();
        assert!(format!("{e:#}").starts_with("already answered"), "{e:#}");
        assert!(a.list().is_empty(), "the card is gone, not left failing");
        // Its id again, once closed (the radar closed it first): still "already answered".
        let e = a.answer(&whole.id, &[questions::Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).unwrap_err();
        assert!(format!("{e:#}").starts_with("already answered"), "{e:#}");
        assert!(is_set_id(&whole.id) && !is_set_id("t4q") && !is_set_id("m5/t3"));
    }

    #[test]
    fn the_same_dialog_asked_again_is_told_again() {
        let (a, t) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        a.upsert(set.clone());
        assert_eq!(told(&t, 1).len(), 1, "the same dialog, still up: told once");
        // Answered: the session works again, the set closes.
        a.seen("t37", &Value::Null, &SessionStatus::parse("working"));
        assert!(a.list().is_empty());
        assert!(a.inner.lock().unwrap_or_else(|e| e.into_inner()).noted.is_empty(), "closed: forgotten");
        // The next "Allow Bash: npm test?" looks the same, and is a new question.
        a.upsert(set.clone());
        assert_eq!(told(&t, 2).len(), 2, "asked again: told again");
        // Another command (the detail differs): another set.
        let mut other = questions::parse_screen(&fixture("claude-permission.txt")).unwrap();
        other.detail = other.detail.replace("touch /tmp/qfix-perm-test", "touch /tmp/other");
        let other = questions::build("t37", "qfix perm", false, &other, None, "approve Bash: touch /tmp/qfix-perm-test", "");
        assert_ne!(other.id, set.id, "the command is part of the id");
        a.upsert(other);
        assert_eq!(told(&t, 3).len(), 3);
    }

    #[test]
    fn a_dismissed_dialog_stays_away_while_it_is_up() {
        let (a, t) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        a.dismiss(&set.id).unwrap();
        a.upsert(set.clone());
        assert!(a.list().is_empty(), "dismissed: not shown again while the session shows it");
        assert_eq!(told(&t, 1).len(), 1);
        a.seen("t37", &Value::Null, &SessionStatus::parse("idle"));
        a.upsert(set.clone());
        assert_eq!(a.list().len(), 1, "a new episode: shown");
        assert_eq!(told(&t, 2).len(), 2, "and told again");
    }

    #[test]
    fn one_answer_at_a_time() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        let won: Vec<bool> = (0..8)
            .map(|_| {
                let (a, id) = (a.clone(), set.id.clone());
                std::thread::spawn(move || a.start_answering(&id, Answerer::User).is_ok())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        assert_eq!(won.iter().filter(|w| **w).count(), 1, "{won:?}");
        assert_eq!(a.get(&set.id).unwrap().status, "answering");
        assert!(!a.start_answering("q000000000000", Answerer::User).unwrap(), "untracked: nothing to mark");
    }

    fn phase(a: &Asks, id: &str) -> Phase {
        a.get(id).or_else(|| a.past(id)).map(|s| s.state.phase).unwrap()
    }
    fn ans0() -> Vec<Answer> {
        vec![Answer { tab: 0, choice: json!(0), attachments: vec![] }]
    }

    #[test]
    fn answered_in_the_terminal_closes_the_card_and_a_late_answer_says_so() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        // The user answered it in the terminal: the session works again.
        a.seen("t37", &Value::Null, &SessionStatus::parse("working"));
        assert!(a.list().is_empty());
        assert_eq!(phase(&a, &set.id), Phase::Closed { why: CloseWhy::Unblocked });
        // The phone's card, a moment late: told it was answered, nothing typed (no hc asked).
        let e = a.answer(&set.id, &ans0(), true).unwrap_err();
        assert!(e.downcast_ref::<Late>().is_some() && format!("{e:#}").starts_with("already answered"), "{e:#}");
        assert!(a.dismiss(&set.id).is_ok(), "dismissing what is over is fine");
    }

    #[test]
    fn a_session_that_ends_takes_its_cards() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        let mut text = questions::text_set("t37", "qfix perm", "Done. Should I also push it?", "");
        text.at_ms = 1;
        a.upsert(text.clone());
        assert_eq!(a.list().len(), 2);
        a.seen("t37", &Value::Null, &SessionStatus::Gone);
        assert!(a.list().is_empty());
        assert_eq!(phase(&a, &set.id), Phase::Closed { why: CloseWhy::SessionGone });
        assert_eq!(phase(&a, &text.id), Phase::Closed { why: CloseWhy::SessionGone });
        let e = a.answer(&text.id, &ans0(), true).unwrap_err();
        assert!(format!("{e:#}").contains("isn't there any more"), "{e:#}");
    }

    #[test]
    fn a_card_answered_by_the_tower_closes_as_answered_here() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        assert_eq!(a.start_answering(&set.id, Answerer::User), Ok(true));
        assert_eq!(a.transition(&set.id, &Ev::Submitted).unwrap().unwrap().status, "answered");
        a.seen("t37", &Value::Null, &SessionStatus::parse("working"));
        assert_eq!(phase(&a, &set.id), Phase::Closed { why: CloseWhy::AnsweredHere });
        let e = a.answer(&set.id, &ans0(), true).unwrap_err();
        assert!(format!("{e:#}").starts_with("already answered"), "{e:#}");
    }

    /// An answer that stopped on its way in is on the card of its question, and the next one that goes in, sent or only
    /// filled in, ends that. One that stops again says so anew.
    #[test]
    fn a_card_says_that_an_answer_stopped_only_until_one_goes_in() {
        for ev in [Ev::Filled, Ev::Submitted] {
            let (a, d, _, _) = recording(None);
            let set = perm(PERM);
            a.upsert(set.clone());
            escalate_perm(&a, &set);
            let card = d.for_question(&set.id)[0].clone();
            let line = || d.get(&card).unwrap().again.map(|a| a.why);
            d.stopped(&set.id, "shop", "not free; nothing pressed");
            assert_eq!(line().as_deref(), Some("Your answer to shop didn't go in (not free; nothing pressed)"));
            assert_eq!(a.start_answering(&set.id, Answerer::User), Ok(true));
            assert!(line().is_some(), "{ev:?}: it is only on its way");
            a.transition(&set.id, &ev).unwrap();
            assert_eq!(line(), None, "{ev:?}");
        }
    }

    #[test]
    fn a_card_being_answered_isnt_replaced_until_its_keys_are_in() {
        let (mut a, _) = asks();
        a.looks = Arc::new(|_: &str| Shown::Nothing);
        let (mut half, mut whole) = gutter_sets();
        half.session = "t-qfix-nowhere-1".into();
        whole.session = half.session.clone();
        a.upsert(half.clone());
        assert_eq!(a.start_answering(&half.id, Answerer::User), Ok(true));
        // Read whole while the keys go in: the card stays as it is.
        let shown = a.upsert(whole.clone());
        assert_eq!(shown.id, half.id);
        assert_eq!(a.list().iter().map(|s| (s.id.clone(), s.status.clone())).collect::<Vec<_>>(), [(half.id.clone(), "answering".to_string())]);
        // A second answer meanwhile: one at a time.
        assert_eq!(a.start_answering(&half.id, Answerer::User), Err(Refused::AlreadyGoingIn));
        // Filled without submitting: open again, and now the re-read replaces it.
        a.transition(&half.id, &Ev::Filled).unwrap();
        let shown = a.upsert(whole.clone());
        assert_eq!((shown.id.as_str(), shown.replaces.as_deref()), (whole.id.as_str(), Some(half.id.as_str())));
        assert_eq!(phase(&a, &half.id), Phase::Closed { why: CloseWhy::Replaced { by: whole.id.clone() } });
        // An answer to the old card follows it to the screen (no dialog there: answered meanwhile).
        let e = a.answer(&half.id, &ans0(), true).unwrap_err();
        assert!(format!("{e:#}").starts_with("already answered"), "{e:#}");
        assert!(a.list().is_empty(), "the new card closed with it");
    }

    #[test]
    fn the_same_set_read_again_keeps_where_it_stands() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        a.start_answering(&set.id, Answerer::User).unwrap();
        a.transition(&set.id, &Ev::Stopped { error: "the dialog moved".into() }).unwrap();
        let again = a.upsert(set.clone());
        assert_eq!((again.status.as_str(), again.error.as_deref()), ("failed", Some("the dialog moved")), "still failed: try again");
        assert_eq!(a.start_answering(&set.id, Answerer::User), Ok(true), "and it may be tried again");
    }

    /// Risk and confidence decide (`crate::scoring`): low risk the tower is
    /// sure of is answered even when the brain called it the user's; the
    /// escalate list stays the user's whatever the brain scores; the floor
    /// raises what reaches beyond the project; without scores, as before.
    #[test]
    fn scores_decide_and_the_escalate_list_stays_strict() {
        use crate::scoring::Risk;
        let (a, _) = asks();
        let said = |r: &str, c: f64| questions::Said { risk: Risk::parse(r), risk_why: "the brain's why".into(), confidence: Some(c), confidence_why: "routine for this repo".into(), ..Default::default() };
        let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "", "choice": 0}]}]);
        let n = std::cell::Cell::new(60);
        let run = |msg: &str, decision: &str, sd: &questions::Said| {
            n.set(n.get() + 1);
            let screen = questions::parse_screen(&fixture("claude-permission.txt")).unwrap();
            let set = questions::build(&format!("t{}", n.get()), "qfix scored", false, &screen, None, msg, "");
            a.upsert(set.clone());
            a.recommend_scored(&set.id, &recs, Some(decision), "the brain's reason", false, sd).unwrap()
        };
        // Low risk, 0.8 sure: answered for the user, though the brain said escalate.
        let s = run("approve Bash: npm test", "escalate", &said("low", 0.8));
        let sc = s.scores.clone().unwrap();
        assert_eq!((s.decision.as_deref(), sc.risk, sc.line.as_str()), (Some("auto"), Risk::Low, "risk low · confidence 0.80"), "{sc:?}");
        assert!(sc.decided_why.starts_with("low risk, confidence 0.80"), "{sc:?}");
        // On the escalate list: the user's, whatever the brain scored.
        let s = run("approve Bash: git push origin main", "auto", &said("low", 1.0));
        let sc = s.scores.clone().unwrap();
        assert_eq!((s.decision.as_deref(), sc.risk, sc.floor), (Some("escalate"), Risk::High, Risk::High), "{sc:?}");
        // The floor raises it: a remote call is medium, and 0.8 is under the medium threshold.
        let s = run("approve Bash: curl -s https://api.example.com/health", "auto", &said("low", 0.8));
        assert_eq!((s.decision.as_deref(), s.scores.as_ref().unwrap().risk), (Some("escalate"), Risk::Medium));
        let s = run("approve Bash: curl -s https://api.example.com/version", "escalate", &said("medium", 0.9));
        assert_eq!(s.decision.as_deref(), Some("auto"));
        // Low risk, but unsure: the user's.
        let s = run("approve Bash: npm run lint", "auto", &said("low", 0.4));
        assert_eq!(s.decision.as_deref(), Some("escalate"));
        // No scores: the brain's word, as before (scored for its card all the same).
        let s = run("approve Bash: npm run build", "escalate", &questions::Said::default());
        assert_eq!((s.decision.as_deref(), s.scores.as_ref().unwrap().brain_confidence), (Some("escalate"), None));
        // Read again (the radar sees the same dialog): its scores stay.
        let again = a.upsert(a.get(&s.id).map(|x| QuestionSet { scores: None, recommendations: None, ..x }).unwrap());
        assert!(again.scores.is_some(), "kept on a re-read");
        // Its card in the user's queue carries the scores (the state's view too).
        let d = crate::daemon::decisions::Decisions::new(a.shared.clone());
        let _ = a.decisions.set(d.clone());
        a.publish();
        let card = d.list(None, false)["decisions"].as_array().unwrap().iter().find(|c| c["question_id"].as_str() == Some(s.id.as_str())).cloned().unwrap_or_default();
        assert_eq!(card["scores"]["risk"], "low", "{card}");
        // The user answers it with the tower's pick: that kind's confidence learns.
        let _ = a.answer(&s.id, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true);
        let key = s.scores.unwrap().kind;
        assert_eq!(a.learned().kinds.get(&key).map(|k| (k.agreed, k.overridden)), Some((1, 0)), "{key}");
    }

    #[test]
    fn the_tower_answers_only_what_it_decided_and_never_over_the_user() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        assert_eq!(a.start_answering(&set.id, Answerer::Tower), Err(Refused::NotTheTowers));
        // The user is typing; the tower's timeout (or a failed auto answer) can't take it away.
        a.start_answering(&set.id, Answerer::User).unwrap();
        a.escalate(&set.id, "no recommendation came in time");
        let s = a.get(&set.id).unwrap();
        assert_eq!((s.status.as_str(), s.decision.as_deref()), ("answering", None));
        assert!(a.dismiss(&set.id).is_err(), "not hidden while its keys go in");
        // Decided while the user answered: the decision is kept, nothing else happens.
        a.transition(&set.id, &Ev::Submitted).unwrap();
        let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "", "choice": 0}]}]);
        let s = a.recommend(&set.id, &recs, Some("auto"), "routine", false).unwrap();
        assert_eq!((s.status.as_str(), s.decision.as_deref()), ("answered", Some("auto")));
        assert!(a.recommend(&set.id, &recs, Some("auto"), "again", false).is_err(), "decided once");
    }

    #[test]
    fn a_dismissed_dialog_closes_when_it_goes() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        a.upsert(set.clone());
        a.dismiss(&set.id).unwrap();
        assert_eq!(phase(&a, &set.id), Phase::Dismissed);
        a.seen("t37", &Value::Null, &SessionStatus::parse("idle"));
        assert_eq!(phase(&a, &set.id), Phase::Closed { why: CloseWhy::Unblocked });
    }

    #[test]
    fn another_terminal_at_the_address_is_another_card() {
        let (a, t) = asks();
        let mut set = perm("approve Bash: touch /tmp/qfix-perm-test");
        set.created_ms = Some(100);
        a.upsert(set.clone());
        a.start_answering(&set.id, Answerer::User).unwrap();
        a.transition(&set.id, &Ev::Submitted).unwrap();
        // The same dialog (same id) in a new terminal at t37: new, not "answered".
        let mut again = set.clone();
        again.created_ms = Some(200);
        let shown = a.upsert(again);
        assert_eq!((shown.status.as_str(), shown.created_ms), ("open", Some(200)));
        assert_eq!(told(&t, 2).len(), 2, "told to the brain as the new question it is");
    }

    pub(super) struct Tmp(pub(super) std::path::PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    pub(super) fn tmp(tag: &str) -> Tmp {
        let d = std::env::temp_dir().join(format!("tower-asks-{tag}-{}-{}", std::process::id(), crate::history::now_ms()));
        std::fs::create_dir_all(&d).unwrap();
        Tmp(d)
    }
    pub(super) fn stored(path: &std::path::Path) -> (Asks, Arc<Mutex<Vec<String>>>) {
        let (a, t) = asks();
        (a.stored_at(path.to_path_buf()), t)
    }

    /// 14 Nov: questions at the end of a turn waited on the brain with no
    /// end, so the user saw nothing for hours. One the brain doesn't decide
    /// on in time is the user's card; one it calls "asks nothing" that asks
    /// the user outright is theirs too; and one it rightly drops is written
    /// down, never gone without a trace.
    #[test]
    fn a_question_at_the_end_of_a_turn_is_never_left_with_nobody() {
        let (a, d, _user, record) = recording(None);
        // The brain is told, and says nothing (busy, out of usage, restarting): the user's card.
        let q = a.asked_after(text_q("tw-n1", "web"), false);
        assert_eq!(a.get(&q.id).map(|s| s.state.decision), Some(Decision::Deciding));
        assert_eq!(open_decisions(&a), 0, "the brain reads it first");
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(a.get(&q.id).map(|s| s.state.decision), Some(Decision::Escalated));
        assert_eq!(open_decisions(&a), 1, "no word from the brain: the user's card");
        assert!(!d.for_question(&q.id).is_empty());

        // The brain says it asks nothing, but it asks the user outright: theirs all the same.
        let direct = {
            let mut s = questions::text_set("tw-n2", "android", "I can close 2, 3 and 4 now. A real Merge all from the phone needs a chain endpoint. Want me to do both?", "");
            s.at_ms = crate::history::now_ms();
            a.asked_after(s, false)
        };
        a.recommend(&direct.id, &json!([]), None, "", true).unwrap();
        assert_eq!(a.get(&direct.id).map(|s| s.state.decision), Some(Decision::Escalated), "asked outright: the user's");
        assert_eq!(open_decisions(&a), 2);

        // One that only says what is left to the user, read as asking nothing: closed, and written down.
        let aside = {
            let mut s = questions::text_set("tw-n3", "eyzflow", "Both commits are pushed and the PR is open. Whether to build any of the options is your call.", "");
            s.at_ms = crate::history::now_ms();
            a.asked_after(s, false)
        };
        a.recommend(&aside.id, &json!([]), None, "", true).unwrap();
        assert!(a.get(&aside.id).is_none());
        let line = lines(&record, 1).into_iter().find(|e| e.status.as_deref() == Some("nothing-asked")).expect("a record line");
        assert!(line.session.as_deref() == Some("tw-n3") && line.text.contains("the tower found nothing for you in it"), "{}", line.text);
    }

    /// Every one asks the user for something, most beside what it says isn't asked.
    const ASKS: &[(&str, &str)] = &[
            ("tower's example 1", "You don't need to merge #12, but #13 waits for your yes."),
            ("tower's example 2", "Nothing is waiting for you except the deploy."),
            ("and waits", "You don't have to check #12 and #13 waits for your yes."),
            ("just", "You don't need to look at the code, just confirm the price list."),
            ("just approve", "You don't need to read all of it, just approve it."),
            ("only", "You don't have to test it again, only confirm that the text is right."),
            ("one yes", "You don't need to approve each one: one yes for all of them is enough."),
            ("anything but", "You don't need to do anything but approve #12."),
            ("more than", "You don't need to do more than merge #12."),
            ("nothing but", "Nothing is waiting for you but the merge of #12."),
            ("nothing, only", "Nothing is waiting for you, only the merge of #12."),
            ("nothing (brackets)", "Nothing is deployed yet (waiting for your yes)."),
            ("none (brackets)", "The three PRs are ready, none is merged yet (they need your review)."),
            ("nothing since", "Nothing is deployed yet since it is waiting for your yes."),
            ("nothing as", "Nothing is online yet as the price list needs your OK."),
            ("nothing which", "Nobody has reviewed PR #12 which is waiting for your merge."),
            ("now that", "Now that nothing fails any more PR #12 needs your merge."),
            ("was, still is", "PR #12 was waiting for your merge yesterday. It still is."),
            ("was, and still is", "PR #12 was waiting for your merge, and still is."),
            ("were, none merged", "Three PRs were waiting for your merge: #12, #13 and #14. None is merged yet."),
            ("quoted screen", "The deploy page says \"Waiting for your approval\"."),
            ("quoted, stuck", "I'm stuck: GitHub shows \"1 deploy is waiting for your review\"."),
            ("two sentences", "Nothing is waiting for you here. In the menu space, PR #12 is."),
            ("two sentences 2", "You don't need to do anything for the menu. The price list needs your OK."),
            ("german 1", "Du musst #12 nicht mergen, aber #13 wartet auf dein Ja."),
            ("german 2", "Hier wartet nichts auf dich, aber bitte prüfe die Preisliste."),
            ("german 3", "Bei mir ist nichts offen. Ich warte auf deine Freigabe für die Preisliste."),
            ("control", "PR #12 needs your merge."),
    ];

    /// None asks for anything.
    const ASKS_NOTHING: &[&str] = &[
            "Nothing is waiting for you here.",
            "Nothing else is waiting for you from my side.",
            "The price list is live. Nothing in this space is waiting on you right now.",
            "PR #12 is merged, so there's nothing more for you to do here.",
            "There\u{2019}s nothing new for you to decide.",
            "Nothing needs your decision.",
            "The space has no open requests and nothing waiting for you.",
            "The menu PR is still open, but you don't need to merge it to use the new version.",
            "The menu PR is still open, but you don\u{2019}t need to merge it to use the new version.",
            "You don't have to check it: the tests did.",
            "The menu session was waiting for your word to print the labels, so I told it that they are printed.",
            "Its review isn't over, so it isn't waiting for you yet.",
            "The nightly isn't what I'm waiting for any more: the switch stays off until the tower writes that the user confirmed it.",
            "I'll also move the \"Waiting for you:\" line into the new row, so it isn't lost.",
            "I'll also move the \u{201c}Waiting for you:\u{201d} line into the new row, so it isn't lost.",
    ];

    /// A turn that may ask beside what it says isn't asked is never dropped by
    /// a rule of words: it is a card at once, or the brain reads it, and with
    /// no word from the brain it is a card all the same.
    #[test]
    fn a_turn_that_may_wait_for_the_user_is_read_and_never_dropped() {
        let (mut at_once, mut read) = (0, 0);
        for (i, (what, m)) in ASKS.iter().enumerate() {
            let (a, told) = asks();
            let shared = a.shared.clone();
            let a = a.with_decisions(super::super::decisions::Decisions::telling(shared, || crate::tell::Level::Decisions));
            if questions::waits_for_user(m).is_some() {
                at_once += 1;
                continue;
            }
            let mut q = questions::turn_question(&format!("tw-m{i}"), "web", m, "").unwrap_or_else(|| panic!("{what}: dropped unread: {m}"));
            q.at_ms = crate::history::now_ms();
            let q = a.asked_after(q, false);
            let note = self::told(&told, 1);
            assert!(note.len() == 1 && note[0].contains("may_wait"), "{what}: {note:?}");
            assert_eq!(open_decisions(&a), 0, "{what}: the brain reads it first");
            read += 1;
            for _ in 0..80 {
                if open_decisions(&a) == 1 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert_eq!(open_decisions(&a), 1, "{what}: no word from the brain, and no card: {m}");
            assert_eq!(a.get(&q.id).map(|s| s.state.decision), Some(Decision::Escalated), "{what}");
        }
        println!("R85 of {}: a card at once {at_once}, read by the brain {read}, dropped unread 0", ASKS.len());
        assert_eq!(at_once + read, ASKS.len());
        // What asks nothing makes no card before the brain has read it either.
        for m in ASKS_NOTHING {
            assert_eq!(questions::waits_for_user(m), None, "{m}");
        }
        println!("R85 of {} that ask nothing: read by the brain {}", ASKS_NOTHING.len(), ASKS_NOTHING.iter().filter(|m| questions::turn_question("tw-m", "web", m, "").is_some()).count());
    }

    /// The brain only says whether such a turn asks: the answer is the user's,
    /// though the brain would give it. "It asks nothing" closes it, written down.
    #[test]
    fn what_the_brain_finds_in_a_turn_that_may_wait_is_the_users() {
        let (a, _d, _user, record) = recording(None);
        let ask = |s: &str, m: &str| {
            let mut q = questions::turn_question(s, "web", m, "").unwrap();
            q.at_ms = crate::history::now_ms();
            a.asked_after(q, false)
        };
        for (i, m) in ["You don't need to read all of it, just approve it.", "You don't need to test it: the deploy to dev isn't what I'm waiting for, just start the deploy to dev."].into_iter().enumerate() {
            let q = ask(&format!("tw-u{i}"), m);
            assert_eq!(a.get(&q.id).map(|s| s.state.decision), Some(Decision::Deciding), "{m}");
            let v = json!([{ "question": if i == 0 { "Approve the price list?" } else { "Start the deploy to dev?" }, "options": [{ "label": "Yes", "why": "it is ready", "choice": { "other": "Yes, go on." } }] }]);
            let said = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() };
            let s = a.recommend_scored(&q.id, &v, Some("auto"), "routine", false, &said).unwrap();
            assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Escalated, questions::DOES_WAIT), "{m}");
        }
        assert_eq!(open_decisions(&a), 2);
        let q = ask("tw-u9", "You don't need to merge it: the menu is online.");
        a.recommend(&q.id, &json!([]), None, "", true).unwrap();
        assert!(a.get(&q.id).is_none());
        assert_eq!(open_decisions(&a), 2, "it asks nothing: no card");
        assert!(lines(&record, 1).iter().any(|e| e.status.as_deref() == Some("nothing-asked") && e.session.as_deref() == Some("tw-u9")));
    }

    /// A doubtful turn that ends on an open PR: its merge has a card, so what
    /// the brain reads as that merge is no second one, and nothing is said of
    /// it. Anything else it finds is a card beside it. While the PR's review
    /// runs, the wait is held like any other.
    #[test]
    fn a_turn_that_may_wait_for_a_merge_makes_no_second_card() {
        let pr = |status: Option<&str>| crate::prs::Pr {
            repo: "acme/shop".into(),
            number: 12,
            base: "main".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            session: "tw-x1".into(),
            space: Some("Shop".into()),
            waiting: true,
            found_ms: 1_000,
            review: status.map(|s| crate::reviews::Brief { status: s.into(), ..Default::default() }),
            ..Default::default()
        };
        let read = |a: &Asks, words: &str| {
            let mut q = questions::turn_question("tw-x1", "web", "PR #12 has the price list: https://github.com/acme/shop/pull/12\n\nYou don't need to read all of it, just approve it.", "").unwrap();
            q.at_ms = crate::history::now_ms();
            q.space = Some("Shop".into());
            let q = a.asked_after(q, false);
            let v = json!([{ "question": words, "options": [{ "label": "Yes", "why": "it is ready", "choice": { "other": "Yes." } }] }]);
            a.recommend(&q.id, &v, Some("escalate"), "", false).unwrap();
            q.id
        };
        for words in ["Merge PR #12?", "Please merge #12."] {
            let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
            d.sync_prs(&[pr(None)]);
            assert_eq!(open_decisions(&a), 1, "its merge card");
            let id = read(&a, words);
            assert_eq!((open_decisions(&a), a.get(&id).is_none(), user.lock().unwrap().len()), (1, true, 0), "{words}: {:?}", a.shared.get().decisions);
            assert_eq!(a.shared.get().decisions[0]["kind"], "merge");
        }
        for words in ["Approve the price list?", "Merge PR #12 and delete the old price list?", "Merge PR #14?"] {
            let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
            d.sync_prs(&[pr(None)]);
            let id = read(&a, words);
            assert_eq!((open_decisions(&a), user.lock().unwrap().len()), (2, 1), "{words}");
            assert_eq!(a.get(&id).map(|s| s.state.decision), Some(Decision::Escalated), "{words}");
        }
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        d.sync_prs(&[pr(Some("reviewing"))]);
        read(&a, "Merge PR #12?");
        assert_eq!((d.list(None, false)["count"].as_u64(), user.lock().unwrap().len()), (Some(0), 0), "its review runs: held, and unsaid");
    }

    /// A session's own words that ask for a branch to be merged into a branch
    /// (a release), or a branch into the PR, are not the merge of the one PR
    /// its message names: a card and an alert of their own, whether that PR
    /// has its merge card or its review runs. The PR's merge leaves them.
    #[test]
    fn a_wait_for_a_branch_to_be_merged_is_never_lost_in_a_prs_merge_card() {
        const HEAD: &str = "PR #12 has the price list: https://github.com/acme/shop/pull/12";
        for words in [
            "Please merge dev into main.",
            "Waiting for you to merge dev into main.",
            "Once you merge main into it, I go on.",
            "It waits for your merge of dev into main.",
            "You need to merge main into PR #12 first.",
            "Dev is ready and waits for your merge into main.",
            "Once #12 is in, please merge dev into main.",
            "The release, dev into main, is waiting for your merge.",
            "Bitte merge dev in main.",
            "Bitte dev in main mergen.",
            "Ich warte auf deinen Merge von dev in main.",
            "Sobald du main in #12 gemergt hast, mache ich weiter.",
            "Du musst noch dev in main mergen.",
            "Das Release wartet auf dich: dev in main mergen.",
        ] {
            for base in ["dev", "main"] {
                for review in [None, Some("reviewing")] {
                    let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
                    let pr = shop_pr(12, base, review);
                    d.sync_prs(std::slice::from_ref(&pr));
                    let message = format!("{HEAD}\n\n{words}");
                    let req = questions::waits_for_user(&message).unwrap_or_else(|| panic!("no wait in it: {words}"));
                    let set = a.waiting_in(Some("Shop".into()), "tw-x1", "web", None, &message, &req, "", false, false).unwrap();
                    a.fold_waits_into_merges();
                    let there = || (a.get(&set.id).is_some(), d.list(None, false)["count"].as_u64());
                    assert_eq!((there(), user.lock().unwrap().len()), ((true, Some(if review.is_some() { 1 } else { 2 })), 1), "{review:?}, into {base}: {words}");
                    let merged = crate::prs::Pr { state: "merged".into(), waiting: false, closed_ms: Some(crate::history::now_ms()), ..pr };
                    d.sync_prs(std::slice::from_ref(&merged));
                    a.settled_by_merge(&merged, "github");
                    // (What was to go into #12 is over with it.)
                    let stays = !words.contains("into it") && !words.contains("in #12") && !words.contains("into PR #12");
                    assert_eq!(there(), (stays, Some(stays as u64)), "{review:?}, #12 merged into {base}: {words}");
                }
            }
        }
    }

    fn shop_pr(n: u64, base: &str, status: Option<&str>) -> crate::prs::Pr {
        crate::prs::Pr {
            repo: "acme/shop".into(),
            number: n,
            base: base.into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            session: "tw-x1".into(),
            space: Some("Shop".into()),
            waiting: true,
            found_ms: 1_000,
            review: status.map(|s| crate::reviews::Brief { status: s.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    fn brain_reads(a: &Asks, message: &str, words: &[&str]) -> String {
        let mut q = questions::turn_question("tw-x1", "web", message, "").unwrap_or_else(|| panic!("no question in it: {message}"));
        q.at_ms = crate::history::now_ms();
        q.space = Some("Shop".into());
        let q = a.asked_after(q, false);
        assert_eq!(a.get(&q.id).map(|s| s.state.decision), Some(Decision::Deciding), "{message}");
        let v: Vec<Value> = words.iter().map(|w| json!({ "question": w, "options": [{ "label": "Yes", "why": "it is ready", "choice": { "other": "Yes." } }] })).collect();
        a.recommend(&q.id, &json!(v), Some("escalate"), "", false).unwrap();
        q.id
    }

    const ONE_PR: &str = "PR #12 has the price list: https://github.com/acme/shop/pull/12\n\nYou don't need to read all of it, just approve it.";
    const TWO_PRS: &str = "You don't need to merge #12, but #13 waits for your yes.";

    /// What the brain finds in such a turn beside the merge is never lost in
    /// the merge card: not one of two questions, not a choice, not another
    /// PR's merge. It has a card of its own, also while the PR's review runs.
    /// (Most are worded as Opus 5.5 worded them with the brain's own rules.)
    #[test]
    fn what_may_wait_beside_a_merge_is_never_lost_in_its_card() {
        for (m, words) in [
            (ONE_PR, vec!["Merge PR #12 into main?", "Approve the price list?"]),
            (ONE_PR, vec!["Merge PR #12 with the price list? You do not need to review its tests.", "Approve the new shop name?"]),
            (ONE_PR, vec!["You do not need to test #12, but should it be merged now?", "Can the old prices be removed?"]),
            (ONE_PR, vec!["Approve the price list?", "Merge PR #12 into main?"]),
            (ONE_PR, vec!["Merge PR #12 or close it?"]),
            (ONE_PR, vec!["No need to read all of PR #12 (the price list). Merge it or close it?"]),
            (ONE_PR, vec!["Merge PR #12 now or after the nightly?"]),
            (ONE_PR, vec!["Merge PR #12 into dev or into main?"]),
            (ONE_PR, vec!["Merge PR #12 with the old prices still in it?"]),
            (ONE_PR, vec!["Merge PR #12 and deploy it?"]),
            (ONE_PR, vec!["Merge PR #12, once the bank has confirmed?"]),
            (ONE_PR, vec!["Merge PR #12 into the release branch?"]),
            // (What it sets off, as the model puts it: to be read before the merge.)
            (ONE_PR, vec!["Merge PR #12? Merging it deletes the old prices."]),
            (ONE_PR, vec!["Merge PR #12? All customers then get a mail about the new prices."]),
            (ONE_PR, vec!["Merge PR #12, and confirm that the old prices can go?"]),
            // (A release, and a PR brought up to date, as the model puts them.)
            (ONE_PR, vec!["Merge dev into main?"]),
            (ONE_PR, vec!["Merge main into PR #12?"]),
            (ONE_PR, vec!["Merge PR #13 now?"]),
            (TWO_PRS, vec!["Merge it now?"]),
            (TWO_PRS, vec!["You need to do nothing for #12. Merge #13 now?"]),
            (TWO_PRS, vec!["#12 needs nothing from you. Should #13 be merged now?"]),
        ] {
            for review in [None, Some("reviewing")] {
                let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
                d.sync_prs(&[shop_pr(12, "main", review)]);
                let id = brain_reads(&a, m, &words);
                let shown = d.list(None, false)["count"].as_u64();
                assert_eq!((a.get(&id).is_some(), shown, user.lock().unwrap().len()), (true, Some(if review.is_some() { 1 } else { 2 }), 1), "{review:?} {words:?}");
            }
        }
        // Only the merge, though the PR is named in the message alone: in its card.
        for words in ["Merge PR #12?", "Merge it now?", "Should acme/shop#12 be merged now?", "Can you merge https://github.com/acme/shop/pull/12, please?"] {
            let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
            d.sync_prs(&[shop_pr(12, "main", None)]);
            let id = brain_reads(&a, ONE_PR, &[words]);
            assert_eq!((a.get(&id).is_none(), open_decisions(&a), user.lock().unwrap().len()), (true, 1, 0), "{words}");
        }
    }

    /// The end of a turn that opened acme/shop#12, on `message`.
    fn shop_end(message: &str) -> TurnEnd {
        TurnEnd {
            address: "tw-x1".into(),
            name: "web".into(),
            space: Some("Shop".into()),
            message: message.into(),
            turn: "I opened https://github.com/acme/shop/pull/12".into(),
            context: String::new(),
            created_ms: None,
            watched: false,
            own: false,
            tower: None,
        }
    }

    /// A session of the space Shop ends a turn with `message`, the PRs `prs`
    /// known to the tower: what is asked, how many cards are open once the
    /// brain has had its time (it says nothing here), and what it was sent.
    fn ends_on_prs(prs: &[crate::prs::Pr], message: &str) -> (Vec<String>, usize, usize) {
        let (mut a, d, _user) = deciding(|| crate::tell::Level::Decisions);
        let told = Arc::new(Mutex::new(vec![]));
        let t = told.clone();
        a.brain = Arc::new(move |text: &str| t.lock().unwrap().push(text.to_string()));
        let dir = tmp("beside-merges");
        let store = crate::prs::Prs::at(dir.0.join("prs.json"), "/nonexistent/gh".into());
        prs.iter().for_each(|p| store.insert_for_test(p.clone()));
        d.sync_prs(prs);
        a.ended(shop_end(message), Some(&store));
        // (The user's by its state a moment before its card is there.)
        for _ in 0..800 {
            if a.list().iter().all(|s| s.state.decision == Decision::Escalated && !d.for_question(&s.id).is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        d.sync_prs(prs);
        a.fold_waits_into_merges();
        let told = told.lock().unwrap().len();
        (a.list().iter().map(|s| s.title.clone()).collect(), open_decisions(&a), told)
    }

    /// A question at the end of a turn that also ends on an open PR reaches
    /// the user, whoever's PR it is and whether it has its merge card or is
    /// only a draft: that card asks the merge and nothing else ("PR #12 is
    /// open. Should the old prices stay?").
    #[test]
    fn a_question_at_the_end_of_a_turn_with_an_open_pr_always_has_a_card() {
        const LINK: &str = "https://github.com/acme/shop/pull/12";
        let ready = || shop_pr(12, "dev", None);
        let kinds = [
            ("ready", ready(), 1),
            ("a draft", crate::prs::Pr { draft: true, ..ready() }, 0),
            ("under review", shop_pr(12, "dev", Some("reviewing")), 0),
            ("another session's", crate::prs::Pr { session: "tw-y2".into(), ..ready() }, 1),
        ];
        for (kind, pr, merges) in &kinds {
            for (message, asked) in [
                (format!("PR #12 is open: {LINK}\n\nShould the old prices stay or go?"), "Should the old prices stay or go?"),
                // (Its PR is named in the turn, not in its last words.)
                ("The price list is in the PR. Do you want me to tell the bakery too?".into(), "Do you want me to tell the bakery too?"),
                (format!("{LINK} waits for your merge.\n\nShould the old prices stay or go?"), "Should the old prices stay or go?"),
                ("Please merge #12. Once it's in, may I print the labels?".into(), "Once it's in, may I print the labels?"),
                (format!("PR #12 is open: {LINK}. Two prices are left: let me know which one is right."), ""),
                // (No question mark, and it says first what isn't asked: the brain tells.)
                (format!("PR #12 is open: {LINK}\n\nYou don't need to look at the code, just confirm the price list."), ""),
                // (The merge is what it is heard to wait for; the sentence before may ask for something else.)
                ("You don't need to look at the code, just confirm the price list. Please merge PR #12.".into(), "just confirm the price list."),
                ("There's nothing for you in the code, please confirm the price list. Please merge PR #12.".into(), "please confirm the price list."),
            ] {
                let (cards, open, told) = ends_on_prs(std::slice::from_ref(pr), &message);
                assert_eq!((cards.len(), open, told), (1, merges + 1, 1), "{kind}: {message}: {cards:?}");
                assert!(cards[0].ends_with(asked), "{kind}: {message}: {cards:?}");
            }
        }
    }

    /// The same in a turn a tower's instruction started: what stands beside the
    /// merge is that tower's to answer first, unless it speaks of the merge
    /// (`questions::the_users`). The merge card is the user's either way.
    #[test]
    fn what_a_turn_asks_beside_its_open_pr_is_first_for_the_tower_that_started_it() {
        let pr = shop_pr(12, "dev", None);
        for (message, towers) in [
            ("PR #12 is open. Which font do the labels get?", true),
            ("PR #12 is open.\n\nYou don't need to look at the code, just confirm the price list.", true),
            ("Please confirm the price list. Please merge PR #12.", false),
            ("Waiting for your OK on the new prices, then I merge #12.", false),
        ] {
            assert_eq!(!questions::the_users(message), towers, "{message}");
            let (a, d, _user, _notes) = with_towers();
            let dir = tmp("beside-merges-tower");
            let store = crate::prs::Prs::at(dir.0.join("prs.json"), "/nonexistent/gh".into());
            store.insert_for_test(pr.clone());
            d.sync_prs(std::slice::from_ref(&pr));
            let asked = if towers { "tower-harbour" } else { "" };
            a.ended(TurnEnd { tower: Some(asked.to_string()).filter(|t| !t.is_empty()), ..shop_end(message) }, Some(&store));
            let first: Vec<_> = a.list().iter().map(|s| (s.asks_tower.clone(), s.state.decision)).collect();
            assert_eq!((first, open_decisions(&a)), (vec![(asked.to_string(), Decision::Deciding)], 1), "{message}");
        }
    }

    /// What a turn waits for beside the merge of its open PR reaches the user
    /// too, though it speaks of a merge: a release, another PR's, something to
    /// do once this one is in, or a yes to something else before the session
    /// merges it itself. The brain reads it first.
    #[test]
    fn a_wait_for_more_than_its_prs_merge_has_a_card_of_its_own() {
        for draft in [false, true] {
            let pr = crate::prs::Pr { draft, ..shop_pr(12, "dev", None) };
            for (before, asked, after) in [
                ("PR #12 has the price list. ", "Please merge dev into main.", ""),
                ("", "Please confirm the price list.", " Please merge PR #12."),
                ("", "Once you've merged PR #12, may I throw the old labels away?", ""),
                ("", "Once you've merged PR #12, please print the new labels.", ""),
                ("PR #12 is in review. ", "Please merge acme/bakery#7 first.", ""),
                ("", "You need to say whether the merge has to wait for the last two prices.", ""),
                ("", "Waiting for your OK on the new prices, then I merge #12.", ""),
                ("", "I merge #12 once you say the prices are right.", ""),
                ("", "Once you've checked the prices, I merge #12.", ""),
                ("", "#12 can merge once you've seen the new prices.", ""),
                ("", "If the new prices are fine with you, I merge #12.", ""),
                ("", "Ich warte auf dein OK zu den neuen Preisen, dann merge ich #12.", ""),
                ("", "Sobald du die Preise geprüft hast, merge ich #12.", ""),
                ("", "Wenn die Preise für dich passen, werde ich #12 mergen.", ""),
            ] {
                let (cards, open, told) = ends_on_prs(std::slice::from_ref(&pr), &format!("{before}{asked}{after}"));
                assert_eq!((cards, open, told), (vec![asked.to_string()], if draft { 1 } else { 2 }, 1), "draft {draft}");
            }
        }
        // (Its PR isn't known here: the same.)
        let asked = "If the new prices are fine with you, I merge #12.";
        assert_eq!(ends_on_prs(&[], asked), (vec![asked.to_string()], 1, 1));
    }

    /// What the brain reads in such a wait: the PR's own merge is asked on its
    /// merge card and nowhere else, nothing at all is no card, and anything
    /// else is a card beside it.
    #[test]
    fn what_the_brain_reads_beside_a_merge_is_one_card_or_none() {
        let pr = shop_pr(12, "dev", None);
        for (asked, open) in [(Some("Merge PR #12?"), 1), (None, 1), (Some("Are the new prices right?"), 2)] {
            let (mut a, d, _user) = deciding(|| crate::tell::Level::Decisions);
            a.waits.brain_ms = 60_000;
            let dir = tmp("beside-merges-read");
            let store = crate::prs::Prs::at(dir.0.join("prs.json"), "/nonexistent/gh".into());
            store.insert_for_test(pr.clone());
            d.sync_prs(std::slice::from_ref(&pr));
            a.ended(shop_end("Waiting for your OK on the new prices, then I merge #12."), Some(&store));
            let id = a.list()[0].id.clone();
            assert_eq!((a.get(&id).map(|s| s.state.decision), open_decisions(&a)), (Some(Decision::Deciding), 1), "it is read first");
            let v = json!([{ "question": asked, "options": [{ "label": "Yes", "why": "it is ready", "choice": { "other": "Yes." } }] }]);
            a.recommend(&id, &v, asked.map(|_| "escalate"), "", asked.is_none()).unwrap();
            assert_eq!((a.get(&id).is_some(), open_decisions(&a)), (open == 2, open), "{asked:?}");
        }
    }

    /// A turn that asks nothing but the merge of its open PR, or only ends on
    /// it, has that PR's merge card and no second one, and the brain reads
    /// nothing.
    #[test]
    fn a_turn_that_ends_on_its_prs_merge_alone_has_only_the_merge_card() {
        for message in [
            "PR #12 is open: https://github.com/acme/shop/pull/12",
            "https://github.com/acme/shop/pull/12 has the price list. It waits for your merge.",
            "The price list is ready, and #12 needs your merge.",
            "Please merge #12.",
            "Once you merge #12, I'll check the shop's page.",
            "Please review and merge #12.",
            "Please review PR #12 and merge it.",
            "When you have a minute, please merge #12.",
        ] {
            let (cards, open, told) = ends_on_prs(&[shop_pr(12, "dev", None)], message);
            assert_eq!((cards.len(), open, told), (0, 1, 0), "{message}: {cards:?}");
        }
        // (A draft has no merge card to look at it on.)
        let draft = crate::prs::Pr { draft: true, ..shop_pr(12, "dev", None) };
        assert_eq!(ends_on_prs(&[draft], "Please review and merge #12."), (vec!["Please review and merge #12.".to_string()], 1, 1));
    }

    /// A question at the end of a turn that waited on the brain when the
    /// tower stopped is the user's once its wait is over after the start.
    #[test]
    fn a_question_waiting_on_the_brain_at_a_restart_still_reaches_the_user() {
        let dir = tmp("restart-text");
        let path = dir.0.join("questions.json");
        {
            let (a, _) = stored(&path);
            let mut q = text_q("tw-r1", "web");
            q.created_ms = Some(1);
            a.asked_after(q, false);
        }
        let (b, _) = stored(&path);
        let shared = b.shared.clone();
        let b = b.with_decisions(super::super::decisions::Decisions::telling(shared, || crate::tell::Level::Decisions));
        let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("done"), turn: None };
        b.restore_from(Saved::load(&path), &mut look, &|_| false, crate::history::now_ms());
        let id = b.list()[0].id.clone();
        assert_eq!(b.get(&id).map(|s| s.state.decision), Some(Decision::Deciding), "back as it was");
        for _ in 0..80 {
            if b.get(&id).is_some_and(|s| s.state.decision == Decision::Escalated) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(b.get(&id).map(|s| s.state.decision), Some(Decision::Escalated), "its wait for the brain ran out after the start: the user's");
    }

    /// A tower that starts on what another one left in `dir`: its questions, its decisions, what it says. Its clock stands still.
    fn started_in(dir: &std::path::Path, look: &mut dyn FnMut(&str) -> Terminal) -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<String>>>) {
        let path = dir.join("questions.json");
        let (mut a, _) = stored(&path);
        (a.clock, a.waits.card_ms, a.waits.words_ms) = (Clock::still(), 60, 60);
        let d = super::super::decisions::Decisions::at(a.shared.clone(), dir.join("decisions.json"));
        let a = a.with_decisions(d.clone());
        let said = Arc::new(Mutex::new(vec![]));
        let u = said.clone();
        a.set_notify(move |_, text| u.lock().unwrap().push(text.to_string()));
        a.restore_from(Saved::load(&path), look, &|_| false, crate::history::now_ms());
        (a, d, said)
    }

    /// A question at the end of a turn that nobody has answered is open again
    /// after a restart, once, as the card it was, whatever its session works
    /// on by then: the one who knew whose prompt that is has ended. It stays so
    /// while that turn runs, also around a dialog in it. The user's own words
    /// end it, and so does a later turn that nobody says anything of.
    #[test]
    fn a_question_nobody_answered_is_open_again_after_a_restart() {
        let live = |status: &str, turn: Option<u64>| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse(status), turn };
        let starts = [
            ("another message set it to work", live("working", Some(5))),
            ("Herdr doesn't say which turn it is", live("working", None)),
            ("it says no status yet", live("", Some(5))),
            ("a dialog is open in that turn", live("blocked", Some(5))),
            ("Herdr doesn't answer", Terminal::Unknown),
        ];
        let seen = |turn: u64, status: &str| json!({ "state": "live", "status": { "state": status }, "turn": turn, "created_ms": 1 });
        for (at, there) in starts {
            for (typed, by_user) in [(true, true), (false, false)] {
                let dir = tmp("restart-open");
                let session = "tw-back1";
                let (q, card) = {
                    let (a, d, _) = started_in(&dir.0, &mut |_| there.clone());
                    let mut q = text_q(session, "shop");
                    q.created_ms = Some(1);
                    let q = a.asked_after(q, by_user);
                    a.looked_turn(session, Some(1), 4, crate::history::now_ms());
                    let options = json!([{ "label": "Open the PR", "why": "it is tested", "instruction": "Open the PR." }, { "label": "Wait", "instruction": "Wait." }]);
                    // (One of a turn the user typed is theirs at once, before anyone wrote answers to it.)
                    if !by_user {
                        a.recommend(&q.id, &options, Some("escalate"), "", true).unwrap();
                    }
                    let q = a.get(&q.id).unwrap();
                    (q.clone(), d.get(&d.for_question(&q.id)[0]).unwrap())
                };
                assert_eq!((q.state.phase.clone(), q.state.decision, card.options.len()), (Phase::Open, Decision::Escalated, 2));
                for run in 1..=2 {
                    let at = format!("{at}, start {run}, by the user {by_user}");
                    let (a, d, said) = started_in(&dir.0, &mut |_| there.clone());
                    let as_it_was = |when: &str| {
                        let set = a.get(&q.id).unwrap_or_else(|| panic!("{at}: gone {when}"));
                        assert_eq!((set.state, set.recommendations, set.tabs), (q.state.clone(), q.recommendations.clone(), q.tabs.clone()), "{at}: {when}");
                        let now = d.get(&card.id).unwrap();
                        assert_eq!((now.closed_ms, now.count, now.title.as_str(), open_decisions(&a)), (None, card.count, card.title.as_str(), 1), "{at}: {when}");
                        assert_eq!(now.options, card.options, "{at}: {when}");
                        assert!(said.lock().unwrap().is_empty(), "{at}: {when}: {:?}", said.lock().unwrap());
                    };
                    as_it_was("at the start");
                    // (Its first look can come late, when the tower's own typing says nothing any more.)
                    a.clock.forward(TYPED_MS + 5_000);
                    // (The first look finds it as it was at the start.)
                    let first = if let Terminal::Live { status, .. } = &there { status.word() } else { "working" };
                    for (n, status) in [first, "working", "blocked", "working"].into_iter().enumerate() {
                        a.seen(session, &seen(5, status), &SessionStatus::parse(status));
                        a.clock.forward(a.waits.words_ms + 1);
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        as_it_was(["as it is first seen", "at work", "at a dialog", "after the dialog"][n]);
                    }
                    if run == 2 {
                        if typed {
                            assert!(a.typed_there(session, "yes, open it", crate::history::now_ms()));
                        } else {
                            a.seen(session, &seen(5, "done"), &SessionStatus::parse("done"));
                            as_it_was("as that turn ends");
                            a.seen(session, &seen(6, "working"), &SessionStatus::Working);
                            a.clock.forward(a.waits.words_ms + 1);
                        }
                        until("it is over", || a.get(&q.id).is_none() && d.get(&card.id).unwrap().closed_ms.is_some());
                    }
                }
            }
        }
    }

    /// One whose session really took an answer doesn't come back: a reply that
    /// went in or waits there, and, of a tower that kept no note of its own
    /// answers, one that it had decided on, once a turn ended since. When the
    /// typing had failed, nobody knows of an answer. (One that was being typed: `stopped`.)
    #[test]
    fn a_question_answered_before_a_restart_doesnt_come_back() {
        for (status, decision, turn, open) in [
            ("answered", "escalate", Some(5), false),
            ("queued", "escalate", Some(5), false),
            ("queued", "escalate", None, false),
            ("failed", "escalate", Some(5), true),
            ("open", "auto", Some(5), false),
            ("open", "auto", Some(4), true),
            ("open", "escalate", Some(5), true),
        ] {
            for session_is in ["working", ""] {
                let mut set = text_q("tw-back2", "shop");
                (set.status, set.decision) = (status.into(), Some(decision.into()));
                let id = set.id.clone();
                let saved = Saved {
                    sets: vec![SavedSet { created_ms: Some(1), ..SavedSet::of(&set) }],
                    ready_checked: true,
                    labels: true,
                    turns: HashMap::from([("tw-back2".to_string(), Looked { created_ms: Some(1), turn: 4, at_ms: 1 })]),
                    ..Default::default()
                };
                let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
                a.restore_from(saved, &mut |_| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse(session_is), turn }, &|_| false, crate::history::now_ms());
                assert_eq!(a.get(&id).is_some(), open, "{status}, {decision}, turn {turn:?}, {session_is}");
            }
        }
    }

    /// Also with no card left at all (the live restart test: `restore` left
    /// before it read the turns, so none was ever known as missed).
    #[test]
    fn the_turns_looked_at_come_back_with_no_card_left() {
        let dir = tmp("turns-no-card");
        let path = dir.0.join("questions.json");
        let now = crate::history::now_ms();
        {
            let (a, _) = stored(&path);
            a.looked_turn("tw-u1", Some(7), 3, now);
        }
        let (b, _) = stored(&path);
        b.restore();
        assert!(b.missed_turn("tw-u1", None, 4, now));
    }

    /// The last turn looked at per session is kept across a restart: a turn
    /// that ended while the tower was down is known as one (`missed_turn`).
    #[test]
    fn a_turn_that_ended_while_the_tower_was_down_is_known_at_the_start() {
        let dir = tmp("turns");
        let path = dir.0.join("questions.json");
        let now = crate::history::now_ms();
        {
            let (a, _) = stored(&path);
            a.looked_turn("tw-t1", Some(7), 3, now);
            a.looked_turn("tw-t2", Some(7), 5, now - 3 * 60 * 60_000);
            a.looked_turn("tw-t3", Some(7), 2, now);
            a.forget_turn("tw-t3");
        }
        let (b, _) = stored(&path);
        let mut look = |_: &str| Terminal::Unknown;
        b.restore_from(Saved::load(&path), &mut look, &|_| false, now);
        assert!(b.missed_turn("tw-t1", Some(7), 4, now), "turn 4 ended while it was down");
        assert!(!b.missed_turn("tw-t1", Some(7), 3, now), "the turn it looked at");
        assert!(!b.missed_turn("tw-t1", Some(8), 4, now), "another terminal at that address");
        assert!(!b.missed_turn("tw-t2", Some(7), 6, now), "looked at too long ago: an old turn, not news");
        assert!(!b.missed_turn("tw-t3", Some(7), 3, now), "gone: forgotten");
        assert!(!b.missed_turn("tw-new", Some(7), 9, now), "never looked at");
        // A row of `hc ls` doesn't say when its terminal was made: the same one, and what was known stays.
        assert!(b.missed_turn("tw-t1", None, 4, now), "a look without the terminal's time");
        b.looked_turn("tw-t1", None, 4, now);
        assert!(!b.missed_turn("tw-t1", Some(8), 5, now), "the terminal's time was kept: another one at that address isn't this one");
    }

    #[test]
    fn a_restart_picks_the_cards_up_where_they_were() {
        let dir = tmp("restart");
        let path = dir.0.join("questions.json");
        let now = crate::history::now_ms();
        let live = |c: u64, st: &str| Terminal::Live { created_ms: Some(c), status: SessionStatus::parse(st), turn: None };
        let with = |mut s: QuestionSet, session: &str| {
            s.session = session.into();
            s.created_ms = Some(1);
            s.at_ms = now;
            s
        };
        {
            let (a, t) = stored(&path);
            // t37: told to the brain, decided: the user's.
            let p = with(perm("approve Bash: touch /tmp/qfix-perm-test"), "t37");
            a.upsert(p.clone());
            let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "", "choice": 0}]}]);
            a.recommend(&p.id, &recs, Some("escalate"), "the user decides", false).unwrap();
            // t38: dismissed while it is up.
            let d = with(perm("approve Bash: rm -rf /tmp/qfix-x"), "t38");
            a.upsert(d.clone());
            a.dismiss(&d.id).unwrap();
            // t39: a reply waiting for the session to stop; t40: one for a terminal that will be another.
            for (addr, created) in [("t39", 1), ("t40", 1)] {
                a.inner.lock().unwrap().replies.insert(
                    addr.into(),
                    Reply { set: format!("q-{addr}"), text: "yes".into(), at_ms: now, turn: Some(3), last: SessionStatus::Working, created_ms: Some(created), name: format!("{addr} name"), asked: String::new(), own: false, card: None, request: None },
                );
            }
            // t41: open when the tower stopped, idle by its start (answered in the terminal meanwhile).
            a.upsert(with(perm("approve Bash: ls /tmp/qfix"), "t41"));
            // t42: its session ended meanwhile; t43: keys going in when the tower stopped.
            a.upsert(with(perm("approve Bash: ls /tmp/qfix-2"), "t42"));
            let typing = with(perm("approve Bash: ls /tmp/qfix-3"), "t43");
            a.upsert(typing.clone());
            a.start_answering(&typing.id, Answerer::User).unwrap();
            assert_eq!(told(&t, 5).len(), 5);
        }
        let (b, t) = stored(&path);
        let heard = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let h = heard.clone();
        b.set_notify(move |a, text| h.lock().unwrap().push((a.to_string(), text.to_string())));
        let mut look = |a: &str| match a {
            "t37" | "t38" | "t43" => live(1, "blocked"),
            "t39" => live(1, "working"),
            "t40" => live(2, "idle"),
            "t41" => live(1, "idle"),
            _ => Terminal::Gone,
        };
        b.restore_from(Saved::load(&path), &mut look, &|_| false, now);
        let cards: Vec<(String, String, Option<String>)> = b.list().iter().map(|s| (s.session.clone(), s.status.clone(), s.decision.clone())).collect();
        assert_eq!(
            cards,
            [("t37".into(), "open".into(), Some("escalate".into())), ("t43".into(), "failed".into(), None)],
            "the user's card comes back decided; the one being typed failed part-way"
        );
        let p = b.list()[0].clone();
        assert_eq!(p.reason, "the user decides");
        assert!(p.recommendations.is_some());
        // The radar's first look reads the same dialogs again: nothing is told or asked twice.
        b.upsert(with(perm("approve Bash: touch /tmp/qfix-perm-test"), "t37"));
        b.upsert(with(perm("approve Bash: rm -rf /tmp/qfix-x"), "t38"));
        assert_eq!(b.list().len(), 2, "the dismissed dialog stays away");
        assert!(told(&t, 1).is_empty(), "the brain isn't told again");
        // Over while the tower was down.
        let over = |addr: &str| b.inner.lock().unwrap().past.iter().find(|s| s.session == addr).map(|s| s.state.phase.clone());
        assert_eq!(over("t41"), Some(Phase::Closed { why: CloseWhy::Unblocked }));
        assert_eq!(over("t42"), Some(Phase::Closed { why: CloseWhy::SessionGone }));
        let replies: Vec<String> = b.inner.lock().unwrap().replies.keys().cloned().collect();
        assert_eq!(replies, ["t39"], "the reply for a terminal that is another one now is dropped");
        let heard = heard.lock().unwrap().clone();
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert_eq!(heard[0].0, "t40");
        assert!(heard[0].1.starts_with("Your reply to t40 name didn't go in"), "the user was told it would go in: {heard:?}");
        // Saved again as it is now: a second restart sees the same.
        let again = Saved::load(&path);
        assert_eq!(again.sets.len(), 2);
        assert_eq!(again.replies.len(), 1);
    }

    #[test]
    fn a_restart_keeps_every_card_that_waits_for_the_user() {
        let dir = tmp("restart-waits");
        let path = dir.0.join("questions.json");
        let idle = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::Idle, turn: None };
        {
            let (a, _) = stored(&path);
            // A real wait whose asking sentence, alone, reads as "ready".
            a.waiting("t9", "api", Some(1), "The build failed on the lint step. I'm waiting for your instructions.", "I'm waiting for your instructions.", "", false).unwrap();
            // A session that was asked something and ends "waiting for your instructions": its card too.
            a.waiting("t8", "web", Some(1), "I'm waiting for your instructions.", "I'm waiting for your instructions.", "", false).unwrap();
            assert_eq!(a.list().len(), 2);
        }
        // The tower restarts (an install, `tower restart`): both are still the user's.
        let (b, _) = stored(&path);
        b.restore_from(Saved::load(&path), &mut { idle }, &|_| false, 2);
        assert_eq!(b.list().iter().map(|s| s.session.as_str()).collect::<Vec<_>>(), ["t9", "t8"], "no card is dropped by a restart");
        // An older tower's file (it has no mark): its card for a turn that only said "ready" goes, once,
        // judged by the whole message; a real wait and one of a session that was asked something stay.
        let mut older: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        older.as_object_mut().unwrap().remove("ready_checked");
        std::fs::write(&path, older.to_string()).unwrap();
        let (c, _) = stored(&path);
        c.restore_from(Saved::load(&path), &mut { idle }, &|_| false, 3);
        assert_eq!(c.list().iter().map(|s| s.session.as_str()).collect::<Vec<_>>(), ["t9"]);
        std::fs::write(&path, older.to_string()).unwrap();
        let (d, _) = stored(&path);
        d.restore_from(Saved::load(&path), &mut { idle }, &|a| a == "t8", 3);
        assert_eq!(d.list().len(), 2);
    }

    #[test]
    fn questions_that_cant_be_read_are_never_written_over() {
        let dir = tmp("stays");
        crate::kept::tests::stays_until_put_aside::<Saved>(&dir.0.join("questions.json"), |p| Saved::default().write(p));
    }

    #[test]
    fn a_broken_or_old_file_never_stops_the_start() {
        let dir = tmp("broken");
        let path = dir.0.join("questions.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (a, _) = stored(&path);
        a.restore_from(Saved::load(&path), &mut |_| Terminal::Unknown, &|_| false, 1);
        assert!(a.list().is_empty());
        assert!(std::fs::read_dir(&dir.0).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().contains("bad-")), "kept aside");
        // Words this tower doesn't know, and fields it doesn't have: loaded as open, undecided.
        std::fs::write(&path, r#"{"sets": [{"id": "q1", "session": "t9", "kind": "claude-permission", "status": "pondering", "decision": "later", "future": 1}], "extra": true}"#).unwrap();
        a.restore_from(Saved::load(&path), &mut |_| Terminal::Live { created_ms: None, status: SessionStatus::Blocked, turn: None }, &|_| false, 1);
        let s = a.get("q1").unwrap();
        assert_eq!((s.status.as_str(), s.decision.as_deref()), ("open", None));
    }

    /// A prompt that only writes Claude's own memory (the memory note that
    /// waited 34 minutes for the user) is answered by the tower at once with
    /// its plain yes: no brain, no card. With "ask everything" it is the
    /// user's, as every other.
    #[test]
    fn a_prompt_that_only_writes_claudes_memory_is_answered_by_the_tower_at_once() {
        let home = crate::config::home().to_string_lossy().into_owned();
        let screen = questions::parse_screen(&fixture("claude-permission-memory-note.txt").replace("{home}", &home)).unwrap();
        let set = questions::build("t7p", "m5pro herder tower", false, &screen, None, "", "Don't merge or push.");
        let answering = |a: &mut Asks| {
            let went = Arc::new(Mutex::new(vec![]));
            let w = went.clone();
            a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
            went
        };
        let (mut a, brain) = asks();
        let went = answering(&mut a);
        let s = a.upsert(set.clone());
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, MEMORY_YES));
        let rec = &s.recommendations.as_ref().unwrap()[0].options[0];
        assert_eq!((rec.label.as_str(), &rec.choice), ("Yes", &json!(0)));
        assert_eq!(*went.lock().unwrap(), [set.id.clone()], "the tower answers it");
        assert!(told(&brain, 1).is_empty(), "the brain isn't asked");
        // On the screen, just before its keys go in: its Yes, never its No.
        let pick = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        assert_eq!(a.recheck(&set, &pick(0)).unwrap(), pick(0));
        assert!(a.recheck(&set, &pick(1)).is_err());
        // Asked to decide everything: the user's, through the brain as before.
        let (mut b, brain) = asks();
        let went = answering(&mut b);
        b.set_policy("ask-everything");
        let s = b.upsert(set.clone());
        assert_eq!(s.state.decision, Decision::Deciding);
        assert!(went.lock().unwrap().is_empty());
        assert_eq!(told(&brain, 1).len(), 1);
        // Another sensitive file: the brain decides it, as before.
        let other = questions::build("t7p", "m5pro herder tower", false, &questions::parse_screen(&fixture("claude-permission-memory-note.txt").replace("{home}", &home).replace("/memory/quiet-tower-implementation.md which is", "/settings.json which is")).unwrap(), None, "", "");
        let (mut c, brain) = asks();
        let went = answering(&mut c);
        assert_eq!(c.upsert(other).state.decision, Decision::Deciding);
        assert!(went.lock().unwrap().is_empty());
        assert_eq!(told(&brain, 1).len(), 1);
    }

    /// "Make the PR every time": a session asking to open its own PR into
    /// dev (and push its branch for it), from a Bash prompt or at the end of
    /// its turn, is answered by the tower at once, with no brain and no card;
    /// a merge or a PR into main still goes to the user, whatever the brain says.
    #[test]
    fn opening_the_sessions_own_pr_into_dev_is_answered_by_the_tower_and_a_merge_or_main_escalates() {
        let at = questions::PrPlace { branch: "feat/users-filter".into(), base: "dev".into(), default: "main".into() };
        let wired = |policy: &str| {
            let (mut a, brain) = asks();
            let went = Arc::new(Mutex::new(vec![]));
            let w = went.clone();
            a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
            let place = at.clone();
            a.pr_place = Arc::new(move |_: &QuestionSet| Some(place.clone()));
            a.set_policy(policy);
            (a, brain, went)
        };
        let bash = |session: &str, command: &str| {
            let screen = fixture("claude-permission.txt").replace(" touch /tmp/qfix-perm-test\n╌", &format!(" {command}\n╌"));
            questions::build(session, "storefront filter", false, &questions::parse_screen(&screen).unwrap(), None, "", "Add the users filter.")
        };

        // The Bash prompt: its plain yes, by the tower.
        let (a, brain, went) = wired("normal");
        let set = bash("t1qa", "git push -u origin feat/users-filter && gh pr create --base dev --fill");
        let s = a.upsert(set.clone());
        assert_eq!((s.state.decision, s.reason.clone()), (Decision::Auto, questions::pr_yes_why("dev")));
        assert_eq!(s.recommendations.as_ref().unwrap()[0].options[0].choice, json!(0));
        assert_eq!(*went.lock().unwrap(), [set.id.clone()], "the tower answers it");
        assert!(told(&brain, 1).is_empty(), "the brain isn't asked");
        // Checked on the screen again just before its keys go in: its Yes, never another.
        let pick = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        assert_eq!(a.recheck(&set, &pick(0)).unwrap(), pick(0));
        assert!(a.recheck(&set, &pick(1)).is_err());

        // The end of a turn: the reply typed, naming dev.
        let (a, brain, went) = wired("normal");
        let turn = questions::text_set("t1qb", "storefront filter", "The filter works and its tests pass. Want me to push the branch and open a PR into dev?", "");
        let s = a.upsert(turn.clone());
        assert_eq!(s.state.decision, Decision::Auto);
        assert_eq!(s.recommendations.as_ref().unwrap()[0].options[0].choice, json!({ "other": "Yes: push your branch and open the PR into dev. Don't merge it; the user merges." }));
        assert_eq!(*went.lock().unwrap(), [turn.id.clone()]);
        assert!(told(&brain, 1).is_empty());

        // Asked to decide everything: the user's, as every other.
        let (a, brain, went) = wired("ask-everything");
        assert_eq!(a.upsert(bash("t1qc", "git push -u origin feat/users-filter && gh pr create --base dev --fill")).state.decision, Decision::Deciding);
        assert!(went.lock().unwrap().is_empty());
        assert_eq!(told(&brain, 1).len(), 1);

        // A merge, a PR into main: the brain is told as before, and even its "auto" goes to the user.
        let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "routine", "choice": 0}]}]);
        let said = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(1.0), ..Default::default() };
        for (i, cmd) in ["gh pr merge 12 --squash", "git push -u origin feat/users-filter && gh pr create --base main --fill", "git push origin dev"].iter().enumerate() {
            let (a, brain, went) = wired("normal");
            let set = bash(&format!("t1q{i}x"), cmd);
            assert_eq!(a.upsert(set.clone()).state.decision, Decision::Deciding, "{cmd}");
            assert_eq!(told(&brain, 1).len(), 1, "{cmd}");
            let s = a.recommend_scored(&set.id, &recs, Some("auto"), "routine", false, &said).unwrap();
            assert_eq!(s.decision.as_deref(), Some("escalate"), "{cmd}");
            assert!(went.lock().unwrap().is_empty(), "{cmd}");
        }
        let (a, brain, went) = wired("normal");
        let merge = questions::text_set("t1qd", "storefront filter", "Want me to open the PR into dev and merge it once CI passes?", "");
        assert_eq!(a.upsert(merge.clone()).state.decision, Decision::Deciding);
        assert_eq!(told(&brain, 1).len(), 1);
        let text_recs = json!([{"question": "Open the PR and merge it?", "options": [{"label": "Yes", "why": "x", "choice": {"other": "Yes, open and merge it."}}]}]);
        assert_eq!(a.recommend_scored(&merge.id, &text_recs, Some("auto"), "routine", false, &said).unwrap().decision.as_deref(), Some("escalate"));
        assert!(went.lock().unwrap().is_empty());
    }

    /// A file prompt for a Claude folder (the memory edit through orca's
    /// profile that waited 20 minutes as a bare card) is answered by the
    /// tower at once with its plain yes; one for a file elsewhere, and a
    /// menu the tower doesn't know, are questions for the brain.
    #[test]
    fn a_file_prompt_for_a_claude_folder_is_answered_at_once_and_others_go_to_the_brain() {
        let home = crate::config::home().to_string_lossy().into_owned();
        let answering = |a: &mut Asks| {
            let went = Arc::new(Mutex::new(vec![]));
            let w = went.clone();
            a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
            went
        };
        let screen = questions::parse_screen(&fixture("claude-edit-claude-folder.txt").replace("{home}", &home)).unwrap();
        let msg = format!("approve Update: {home}/Library/Application Support/orca/claude-profiles/4c1e9b2a-0000-4000-8000-000000000001/home/projects/-Users-me-Work-shop/memory/search-notes.md");
        let set = questions::build("t12v", "mediaroom", false, &screen, None, &msg, "Measure the search.");
        let (mut a, brain) = asks();
        let went = answering(&mut a);
        let s = a.upsert(set.clone());
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, MEMORY_YES));
        assert_eq!(*went.lock().unwrap(), [set.id.clone()], "the tower answers it");
        assert!(told(&brain, 1).is_empty(), "the brain isn't asked");
        let pick = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        assert_eq!(a.recheck(&set, &pick(0)).unwrap(), pick(0), "its Yes goes in, checked on the screen again");
        assert!(a.recheck(&set, &pick(1)).is_err(), "never its No");

        // A file in the session's own project: the brain's question, with its three options.
        let edit = questions::build("t12t", "sooner", false, &questions::parse_screen(&fixture("claude-edit-file.txt")).unwrap(), None, "approve Update: /Users/me/Work/shop/src/search.rs", "");
        let (mut b, brain) = asks();
        let went = answering(&mut b);
        assert_eq!(b.upsert(edit.clone()).state.decision, Decision::Deciding);
        assert!(went.lock().unwrap().is_empty());
        let note = told(&brain, 1);
        assert!(note.len() == 1 && note[0].starts_with(&format!("[question] t12t {}", edit.id)) && note[0].contains("Yes, allow all edits"), "{note:?}");

        // A dialog of another kind: the brain's question as well, not a bare card.
        let menu = questions::build("t5", "db", false, &questions::parse_screen(&fixture("claude-unknown-menu.txt")).unwrap(), None, "", "");
        let (mut c, brain) = asks();
        let went = answering(&mut c);
        assert_eq!(c.upsert(menu.clone()).state.decision, Decision::Deciding);
        assert!(went.lock().unwrap().is_empty());
        assert!(told(&brain, 1)[0].contains("Use this MCP server?"));

        // Put to the user (the brain escalated it): a decision with the dialog's own options,
        // each with its answer, so the phone can answer it as the Mac does, not "Show on Mac".
        let mut mine = edit.clone();
        card::apply(&mut mine, &Ev::Decide { auto: false }).unwrap();
        let asked = crate::decisions::asked(&mine).expect("the user's");
        assert_eq!(asked.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Yes", "Yes, allow all edits during this session (shift+tab)", "No, and tell Claude what to do differently (esc)"]);
        assert_eq!(asked.options[2].answers, json!([{ "tab": 0, "choice": 2 }]));
        assert_eq!(asked.who.question_id.as_deref(), Some(edit.id.as_str()));
    }

    /// `cargo test replay_a_captured_prompt_through_the_tower -- --ignored
    /// --nocapture` with `HERDER_TOWER_REPLAY=<a screen>` (and
    /// `HERDER_TOWER_REPLAY_CONTEXT=<what the session was asked>`,
    /// `HERDER_TOWER_REPLAY_MSG=<Herdr's status line for it>`): the
    /// screen as the radar would hand it to the tower, said: how it is
    /// decided, and whether the brain or the user would get it. Nothing is typed.
    #[test]
    #[ignore]
    fn replay_a_captured_prompt_through_the_tower() {
        let screen = std::fs::read_to_string(std::env::var("HERDER_TOWER_REPLAY").expect("HERDER_TOWER_REPLAY=<screen file>")).unwrap();
        let context = std::env::var("HERDER_TOWER_REPLAY_CONTEXT").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        // `HERDER_TOWER_REPLAY_MSG`: Herdr's status line for it (`approve Update: /path`), as `hc get` had it.
        let msg = std::env::var("HERDER_TOWER_REPLAY_MSG").unwrap_or_default();
        let set = questions::build("t7p", "replay", false, &questions::parse_screen(&screen).expect("no dialog on that screen"), None, &msg, &context);
        eprintln!("read as {} {:?}: {:?} {:?}", set.kind, set.title, set.tabs[0].question, set.tabs[0].options.iter().map(|o| &o.label).collect::<Vec<_>>());
        let (mut a, brain) = asks();
        let went = Arc::new(Mutex::new(vec![]));
        let w = went.clone();
        a.answers = Arc::new(move |_: &Asks, id: &str| w.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string()));
        let s = a.upsert(set.clone());
        let pick = s.recommendations.as_ref().and_then(|r| r.first()).and_then(|r| r.options.first()).map(|o| o.label.clone());
        eprintln!("decision: {:?}, because {:?}; it answers {pick:?}", s.state.decision, s.reason);
        eprintln!("answered by the tower: {}; the brain asked: {}", !went.lock().unwrap().is_empty(), !told(&brain, 1).is_empty());
        eprintln!("checked again on the screen, its Yes: {:?}", a.recheck(&set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }]).map(|_| "goes in"));
    }

    #[test]
    fn answers_for_the_user_are_checked_again_on_the_screen() {
        let (a, _) = asks();
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        let pick = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        assert_eq!(a.recheck(&set, &pick(0)).unwrap(), pick(0));
        assert_eq!(a.recheck(&set, &pick(2)).unwrap(), pick(0), "auto mode: the plain yes instead");
        assert!(a.recheck(&set, &pick(3)).is_err(), "No isn't answered for the user");
        let push = perm("approve Bash: git push origin main");
        assert_eq!(a.recheck(&push, &pick(0)).unwrap_err(), "it pushes or merges to a shared branch");
        a.set_policy("ask-everything");
        assert!(a.recheck(&set, &pick(0)).is_err());
    }

    #[test]
    fn waiting_replies_expire() {
        let r = Reply { set: "q1".into(), text: "yes".into(), at_ms: 1_000, turn: Some(4), last: SessionStatus::Working, created_ms: None, name: String::new(), asked: String::new(), own: false, card: None, request: None };
        assert_eq!(r.stale(2_000, Some(4), &SessionStatus::parse("working"), None), None, "still on the turn it waits for");
        assert_eq!(r.stale(2_000, Some(5), &SessionStatus::parse("idle"), None), None, "that turn ended: it goes in");
        assert!(r.stale(2_000, Some(5), &SessionStatus::parse("working"), None).is_some(), "stopped and started again on its own");
        assert!(r.stale(2_000, Some(6), &SessionStatus::parse("idle"), None).is_some(), "a turn of its own since");
        assert!(r.stale(1_000 + REPLY_TTL_MS + 1, Some(4), &SessionStatus::Idle, Some(1_000)).is_some(), "too old");
        assert_eq!(r.stale(1_000 + REPLY_TTL_MS + 1, Some(5), &SessionStatus::Idle, None), None, "idle since when? the next look says");
        assert_eq!(Reply { turn: None, ..r.clone() }.stale(2_000, None, &SessionStatus::Idle, None), None);

        let (a, _) = asks();
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("t5".into(), r.clone());
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("working"), Some(4), None, None, 2_000), None);
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("idle"), Some(5), None, None, 2_000), Some(r.clone()));
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("idle"), Some(5), None, None, 2_000), None, "taken once");
        // A dialog on the way (the count goes up for it): still the turn it waits for.
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("t5".into(), r.clone());
        for st in ["blocked", "blocked", "working"] {
            a.reply_sees("t5", &SessionStatus::parse(st));
        }
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("working"), Some(5), None, None, 2_000), None);
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("idle"), Some(6), None, None, 2_000).map(|r| r.set), Some("q1".into()), "it goes in after the dialog");
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("t5".into(), r.clone());
        a.seen("t5", &Value::Null, &SessionStatus::Gone);
        assert!(a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.is_empty(), "the session is gone: dropped");
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("t5".into(), r);
        assert_eq!(a.due_reply("t5", &SessionStatus::parse("done"), Some(5), None, Some(1_000), 1_000 + REPLY_TTL_MS + 1), None);
        assert!(a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.is_empty(), "too old: dropped");
    }

    /// A reply that waits at `at`, for turn 4 of the terminal made at 1.
    fn waits(at_ms: u64, own: bool) -> Reply {
        serde_json::from_value(json!({
            "set": "q1", "text": "Yes, both.", "at_ms": at_ms, "turn": 4, "last": "working", "created_ms": 1,
            "name": "shop", "asked": "Shall I check the other page too?", "own": own,
        }))
        .unwrap()
    }

    /// Someone who hears what the user is told, and what the brain is.
    fn listening() -> (Asks, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
        let (a, brain) = asks();
        let heard = Arc::new(Mutex::new(Vec::<String>::new()));
        let h = heard.clone();
        a.set_notify(move |_, text| h.lock().unwrap().push(text.to_string()));
        (a, heard, brain)
    }

    /// 22 Dec: a turn of over half an hour, and the tower restarted in it.
    /// Its own answer, waiting for that turn to end, was too old by then, and
    /// the user read in red that their reply didn't go in, as the session
    /// wasn't there any more. It was, in the same turn.
    #[test]
    fn a_reply_waits_as_long_as_the_turn_it_waits_for() {
        let now = crate::history::now_ms();
        let working = SessionStatus::parse("working");
        for (restarted, own) in [(false, false), (false, true), (true, false), (true, true)] {
            let (a, heard, brain) = listening();
            let r = waits(now - 3 * 3_600_000, own);
            if restarted {
                let saved = Saved { replies: HashMap::from([("t5".to_string(), r)]), ..Default::default() };
                a.restore_from(saved, &mut |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("working"), turn: None }, &|_| false, now);
            } else {
                a.inner.lock().unwrap().replies.insert("t5".into(), r);
            }
            a.seen("t5", &json!({ "turn": 4, "created_ms": 1, "status_ms": now - 3 * 3_600_000 }), &working);
            assert!(a.inner.lock().unwrap().replies.contains_key("t5"), "restarted {restarted}, own {own}: it still waits");
            assert!(heard.lock().unwrap().is_empty() && brain.lock().unwrap().is_empty(), "{heard:?} {brain:?}");
            // That turn ends: it goes in, once.
            let done = SessionStatus::parse("done");
            assert_eq!(a.due_reply("t5", &done, Some(5), Some(1), Some(now), now).map(|r| r.text), Some("Yes, both.".into()));
            assert_eq!(a.due_reply("t5", &done, Some(5), Some(1), Some(now), now), None);
            assert!(heard.lock().unwrap().is_empty() && brain.lock().unwrap().is_empty());
        }
    }

    /// One that can't go in any more says what is true of its session, after
    /// a restart or not: the user's to them, with their words; the tower's own to the tower.
    #[test]
    fn a_reply_that_cant_go_in_comes_back_to_whose_it_was() {
        let now = crate::history::now_ms();
        let live = |created: u64, s: &str| Terminal::Live { created_ms: Some(created), status: SessionStatus::parse(s), turn: None };
        let t = |created: u64, turn: u64, since: u64| json!({ "turn": turn, "created_ms": created, "status_ms": since });
        let long = now - 31 * 60_000;
        // How it is found at the start (none: no restart), the first look at it, and what is said.
        let cases = [
            (Some(Terminal::Gone), None, "it has ended"),
            (Some(Terminal::Ended), None, "it has ended"),
            (Some(live(2, "working")), None, "it has ended, and another session is in its place"),
            (Some(live(1, "working")), Some((t(1, 5, now), "working")), "it stopped and went on without your answer in the meantime"),
            (Some(live(1, "done")), Some((t(1, 5, long), "done")), "the tower could only have typed it more than half an hour late"),
            (None, Some((t(1, 4, now), "gone")), "it has ended"),
            (None, Some((t(2, 4, now), "working")), "it has ended, and another session is in its place"),
            (None, Some((t(1, 6, now), "idle")), "it stopped and went on without your answer in the meantime"),
        ];
        for (start, first, why) in cases {
            for own in [false, true] {
                let (a, heard, brain) = listening();
                match &start {
                    Some(there) => {
                        let saved = Saved { replies: HashMap::from([("t5".to_string(), waits(now - 3_600_000, own))]), ..Default::default() };
                        a.restore_from(saved, &mut |_: &str| there.clone(), &|_| false, now);
                    }
                    None => drop(a.inner.lock().unwrap().replies.insert("t5".into(), waits(now - 3_600_000, own))),
                }
                if let Some((t, status)) = &first {
                    a.seen("t5", t, &SessionStatus::parse(status));
                }
                assert!(a.inner.lock().unwrap().replies.is_empty(), "{why}, own {own}");
                let (heard, brain) = (heard.lock().unwrap().clone(), brain.lock().unwrap().clone());
                if own {
                    assert_eq!(heard, Vec::<String>::new(), "{why}: nothing for the user to do");
                    assert_eq!(brain.len(), 1, "{brain:?}");
                    let why = why.replace("your answer", "it");
                    assert!(brain[0].starts_with(&format!("[queue] t5 (shop) didn't get your own answer to \"Shall I check the other page too?\": {why}.")), "{}", brain[0]);
                    assert!(brain[0].contains("\"Yes, both.\"") && crate::brain::session_in(&brain[0]).as_deref() == Some("t5"), "{}", brain[0]);
                } else {
                    assert_eq!(heard, [format!("Your reply to shop didn't go in: {why}.\n\nYou wrote: \"Yes, both.\"")]);
                    assert!(brain.is_empty(), "{brain:?}");
                }
            }
        }
        // Herdr can't say at the start: it waits for the first look that knows.
        let (a, heard, _) = listening();
        let saved = Saved { replies: HashMap::from([("t5".to_string(), waits(now - 3_600_000, false))]), ..Default::default() };
        a.restore_from(saved, &mut |_: &str| Terminal::Unknown, &|_| false, now);
        assert!(a.inner.lock().unwrap().replies.contains_key("t5") && heard.lock().unwrap().is_empty());
    }

    /// A question `session` ends its turn on, the user's to answer: its id and its decision's.
    pub fn open_question(a: &Asks, d: &super::super::decisions::Decisions, session: &str) -> (String, String) {
        let q = a.asked_after(text_q(session, "shop"), true);
        (q.id.clone(), d.for_question(&q.id)[0].clone())
    }

    /// `open_question`, with the tower's answers `recs` on its card.
    pub fn open_question_with(a: &Asks, d: &super::super::decisions::Decisions, session: &str, recs: &Value) -> (String, String) {
        let q = a.asked_after(text_q(session, "shop"), false);
        a.recommend(&q.id, recs, Some("escalate"), "", false).unwrap();
        (q.id.clone(), d.for_question(&q.id)[0].clone())
    }

    /// An answer of the user's that waits in `session`: its question's id and its decision's (the phone's tests).
    pub fn waits_at_work(a: &Asks, d: &super::super::decisions::Decisions, session: &str) -> (String, String) {
        let q = answered_at_work(a, session, "Open it.", true);
        let id = d.for_question(&q.id)[0].clone();
        d.change(|b, _| b.note_via(&id, vec![crate::decisions::Via { session: session.into(), name: "shop".into(), question: Some(q.id.clone()), queue: None }]));
        a.refresh_waiting();
        (q.id, id)
    }

    fn at_work(turn: u64) -> Value {
        json!({ "terminal_id": "x", "state": "live", "status": { "state": "working" }, "turn": turn, "created_ms": 1 })
    }

    /// What `a` types from now on, noted in place of typed.
    pub(in crate::daemon) fn noting_what_is_typed(a: &mut Asks) -> Arc<Mutex<Vec<String>>> {
        let typed = Arc::new(Mutex::new(Vec::<String>::new()));
        let t = typed.clone();
        a.types = Arc::new(move |_: &str, text: &str| {
            t.lock().unwrap().push(text.to_string());
            Ok(())
        });
        typed
    }

    /// `text_q`, the user's or the tower's to decide, answered with `words` while its session works.
    pub(in crate::daemon) fn answered_at_work(a: &Asks, session: &str, words: &str, by_user: bool) -> QuestionSet {
        let q = a.asked_after(text_q(session, "shop"), by_user);
        let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": words }), attachments: vec![] }];
        let done = a.reply_to(&a.get(&q.id).unwrap(), &answer, by_user, Some(at_work(4))).unwrap();
        assert_eq!(done.state.phase, Phase::Queued);
        done
    }

    /// An answer waits on every screen exactly as long as it waits: whatever way it
    /// goes, the list the Mac and the phone show it from has it no more at once.
    /// (They offer to take it back for as long as it is there.)
    #[test]
    fn an_answer_that_waits_no_more_is_on_no_screen() {
        let look = |created: u64, turn: u64, status: &str| {
            let state = if status == "gone" { "exited" } else { "live" };
            (json!({ "terminal_id": "x", "state": state, "status": { "state": status }, "turn": turn, "created_ms": created }), SessionStatus::parse(status))
        };
        let mut still = vec![];
        for (what, (t, status), types) in [
            ("it went in", look(1, 4, "done"), true),
            ("it couldn't be typed", look(1, 4, "done"), false),
            ("its session is gone", look(1, 4, "gone"), true),
            ("another session is there", look(2, 1, "working"), true),
            ("its session went on without it", look(1, 6, "done"), true),
            ("the user said it in its terminal", look(1, 4, "working"), true),
            ("it was taken back", look(1, 4, "working"), true),
        ] {
            for by_user in [true, false] {
                let (mut a, _, _) = deciding(|| crate::tell::Level::Decisions);
                a.types = Arc::new(move |_: &str, _: &str| if types { Ok(()) } else { bail!("no terminal") });
                let q = answered_at_work(&a, "t5", "Open it.", by_user);
                // (Its card is over once its session is seen at work.)
                a.seen("t5", &at_work(4), &SessionStatus::Working);
                let waits = || a.shared.with(|s| s.answers_waiting.clone());
                assert_eq!((waits().len(), a.waiting_answers().len()), (1, 1), "{what}, by the user {by_user}");
                match what {
                    "the user said it in its terminal" => assert!(a.typed_there("t5", "open it.", crate::history::now_ms())),
                    "it was taken back" => drop(a.take_back(&q.id, &Word::Tap).unwrap()),
                    _ => a.seen("t5", &t, &status),
                }
                assert!(a.waiting_answers().is_empty(), "{what}, by the user {by_user}");
                if !waits().is_empty() {
                    still.push(format!("{what}, by the user {by_user}"));
                }
            }
        }
        assert!(still.is_empty(), "still on the screens: {still:?}");
    }

    /// 22 Dec: a tap that may have been a slip waited half an hour for a
    /// turn to end, and nothing could stop it: dismissing refuses a card
    /// that is answered. Taken back, it never goes in, and the card is open
    /// again: before its session is seen at work, after that (its card is
    /// over by then), and after a restart of the tower.
    #[test]
    fn an_answer_that_waits_is_taken_back_and_its_card_is_open_again() {
        let working = SessionStatus::parse("working");
        for seen in [false, true] {
            for restarted in [false, true] {
                let at = format!("seen at work {seen}, restarted {restarted}");
                let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
                (a.waits.card_ms, a.waits.words_ms) = (60, 60);
                let q = answered_at_work(&a, "tw-tb1", "Open it.", true);
                let id = d.for_question(&q.id)[0].clone();
                let before = d.get(&id).unwrap();
                d.change(|b, _| b.note_via(&id, vec![crate::decisions::Via { session: "tw-tb1".into(), name: "shop".into(), question: Some(q.id.clone()), queue: None }]));
                if seen {
                    a.seen("tw-tb1", &at_work(4), &working);
                    assert!(a.get(&q.id).is_none() && d.get(&id).unwrap().closed_ms.is_some(), "{at}: its card is over");
                }
                if restarted {
                    let mut i = a.inner.lock().unwrap();
                    let r = serde_json::to_string(&i.replies).unwrap();
                    (i.replies, i.past) = (serde_json::from_str(&r).unwrap(), vec![]);
                    if seen {
                        i.sets.clear();
                    }
                }
                let line = &a.waiting_answers()[0];
                assert_eq!(
                    (line["question"].as_str(), line["decision"].as_str(), line["answer"].as_str(), line["own"].as_bool()),
                    (Some(q.id.as_str()), Some(id.as_str()), Some("Open it."), Some(false)),
                    "{at}: {line}"
                );
                let told = user.lock().unwrap().len();
                let p = a.take_back(&q.id, &Word::Tap).unwrap();
                assert_eq!((p.session.as_str(), p.text.as_str(), p.own), ("tw-tb1", "Open it.", false), "{at}");
                // Its own timer, and the next looks at a session that works on (nobody typed there): nothing closes it again.
                a.seen("tw-tb1", &at_work(4), &working);
                std::thread::sleep(std::time::Duration::from_millis(300));
                a.seen("tw-tb1", &at_work(4), &working);
                let (set, card) = (a.get(&q.id).expect(&at), d.get(&id).unwrap());
                assert_eq!((set.state.phase.clone(), set.state.decision, set.tabs.clone(), set.answered_with.as_str()), (Phase::Open, Decision::Escalated, q.tabs.clone(), ""), "{at}");
                assert_eq!((card.state, card.closed_ms, card.answer.as_str(), card.count, card.title.as_str()), (crate::decisions::State::Open, None, "", before.count, before.title.as_str()), "{at}");
                assert_eq!(card.options.len(), before.options.len(), "{at}: with its choices");
                assert_eq!(card.again.as_ref().unwrap().why, "Your answer was taken back before it went in: \"Open it.\"", "{at}");
                assert!(card.back.is_none(), "{at}: it wasn't on hold");
                assert_eq!((open_decisions(&a), a.waiting_answers().len(), user.lock().unwrap().len()), (1, 0, told), "{at}: one card, and nothing said: they did it");
                // The turn ends: nothing goes in.
                let done = SessionStatus::parse("done");
                assert_eq!(a.due_reply("tw-tb1", &done, Some(5), Some(1), Some(1), 2), None, "{at}");
                assert!(matches!(a.take_back(&q.id, &Word::Tap), Err(NotBack::WentIn(None))), "{at}: once");
            }
        }
    }

    /// The user's words in an answer are a request in that session once they
    /// are in: while they wait for a turn to end, that turn is about
    /// something else, and its end would tick them off. Never there when the
    /// answer never goes in, nor for the tower's own.
    #[test]
    fn an_answer_that_waits_is_no_request_before_it_goes_in() {
        let (working, idle) = (SessionStatus::parse("working"), SessionStatus::parse("idle"));
        let free = |turn: u64| json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": turn, "created_ms": 1 });
        // (Typed in, the requests), in the order they came.
        let watched = |fails: bool| {
            let (mut a, _) = asks();
            let seen = Arc::new(Mutex::new(Vec::<String>::new()));
            let (t, r) = (seen.clone(), seen.clone());
            // (Typing takes a while, and the session begins on it before that is over.)
            let begun = Arc::new(AtomicU64::new(0));
            let b = begun.clone();
            a.types = Arc::new(move |to: &str, text: &str| {
                if fails {
                    bail!("the terminal is closed");
                }
                b.store(crate::history::now_ms(), Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(20));
                t.lock().unwrap().push(format!("{to} got: {text}"));
                Ok(())
            });
            a.requested = Arc::new(move |to: &str, words: &str, at_ms: u64| {
                let late = at_ms.saturating_sub(begun.load(Ordering::SeqCst));
                r.lock().unwrap().push(if late > 0 { format!("{late} ms after its turn began") } else { format!("{to} works on: {words}") });
            });
            (a, seen)
        };
        let words = "Paint the boat shed green.";
        // It waits: nothing yet, however often the session is looked at; then it goes in, and is a request from then on.
        for restarted in [false, true] {
            let (a, seen) = watched(false);
            answered_at_work(&a, "t5", words, true);
            a.seen("t5", &at_work(4), &working);
            assert!(seen.lock().unwrap().is_empty(), "still at work on something else: {:?}", seen.lock().unwrap());
            if restarted {
                let mut i = a.inner.lock().unwrap();
                let kept = serde_json::to_string(&i.replies).unwrap();
                i.replies = serde_json::from_str(&kept).unwrap();
            }
            a.seen("t5", &free(5), &idle);
            let got = seen.lock().unwrap().clone();
            assert_eq!(got.len(), 2, "restarted {restarted}: {got:?}");
            assert!(got[0].starts_with("t5 got: ") && got[0].contains(words), "{got:?}");
            assert_eq!(got[1], format!("t5 works on: {words}"));
            a.seen("t5", &free(5), &idle);
            assert_eq!(seen.lock().unwrap().len(), 2, "once");
        }
        // Taken back, or not to be typed in: nobody works on it.
        let (a, seen) = watched(false);
        let q = answered_at_work(&a, "t5", words, true);
        a.take_back(&q.id, &Word::Tap).unwrap();
        a.seen("t5", &free(5), &idle);
        assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());
        // (It is looked for all the same once typing failed, and isn't there either.)
        let (mut a, seen) = watched(true);
        a.arrivals.there = Arc::new(|_: &str, _: &str, _: &[super::super::arrived::Place]| Ok(Some(false)));
        answered_at_work(&a, "t5", words, true);
        a.seen("t5", &free(5), &idle);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());
        // The tower's own answer is nobody's request.
        let (a, seen) = watched(false);
        answered_at_work(&a, "t5", words, false);
        a.seen("t5", &free(5), &idle);
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "typed in, no request: {got:?}");
        // A free session has it at once.
        let (a, seen) = watched(false);
        let q = a.asked_after(text_q("t5", "shop"), true);
        let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": words }), attachments: vec![] }];
        a.reply_to(&a.get(&q.id).unwrap(), &answer, true, Some(free(4))).unwrap();
        assert_eq!(seen.lock().unwrap()[1..], [format!("t5 works on: {words}")]);
    }

    /// The user answers a session that is being restarted on a Claude Code
    /// update: it isn't typed into it now, nor lost; it goes in afterwards.
    #[test]
    fn an_answer_to_a_session_that_is_restarted_goes_in_afterwards() {
        use super::super::restart::hold_in_test;
        let (mut a, _) = asks();
        let typed: Arc<Mutex<Vec<String>>> = Arc::default();
        let t = typed.clone();
        a.types = Arc::new(move |_: &str, text: &str| {
            t.lock().unwrap().push(text.into());
            Ok(())
        });
        let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": "Yes, both." }), attachments: vec![] }];
        for (at, state) in [("ra1", json!({ "state": "idle" })), ("ra2", Value::Null)] {
            hold_in_test(at, true);
            let q = a.asked_after(text_q(at, "shop"), true);
            let now = json!({ "terminal_id": "x", "state": "live", "status": state, "turn": 4, "created_ms": 1 });
            assert_eq!(a.reply_to(&a.get(&q.id).unwrap(), &answer, true, Some(now)).unwrap().state.phase, Phase::Queued, "{at}");
            let free = json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 4, "created_ms": 1, "status_ms": crate::history::now_ms() });
            a.seen(at, &free, &SessionStatus::Idle);
            assert!(typed.lock().unwrap().is_empty() && a.answer_waits(at), "{at}");
            hold_in_test(at, false);
            a.seen(at, &free, &SessionStatus::Idle);
            assert!(std::mem::take(&mut *typed.lock().unwrap())[0].contains("Yes, both."), "{at}");
        }
    }

    /// The turn ends in the moment the answer is taken back: it goes in, or
    /// it is taken back. Never both, never neither.
    #[test]
    fn an_answer_goes_in_or_is_taken_back() {
        let (mut went, mut back) = (0, 0);
        for n in 0..300 {
            let (a, _) = asks();
            let now = crate::history::now_ms();
            a.inner.lock().unwrap().replies.insert("t5".into(), waits(now, false));
            let (one, two) = (a.clone(), a.clone());
            let gate = Arc::new(std::sync::Barrier::new(2));
            let g = gate.clone();
            let goes = std::thread::spawn(move || {
                g.wait();
                if n % 2 == 0 {
                    std::thread::yield_now();
                }
                one.due_reply("t5", &SessionStatus::parse("done"), Some(5), Some(1), Some(now), now).is_some()
            });
            gate.wait();
            let taken = two.take_back("q1", &Word::Tap).is_ok();
            let goes = goes.join().unwrap();
            assert!(goes != taken, "round {n}: went in {goes}, taken back {taken}");
            if goes { went += 1 } else { back += 1 }
        }
        assert_eq!(went + back, 300);
    }

    /// One that went in says so, and when; the user's own isn't taken back
    /// by a session without their word, and waits on.
    #[test]
    fn an_answer_that_went_in_and_one_that_is_the_users_stay() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let q = answered_at_work(&a, "tw-tb2", "Open it.", true);
        assert_eq!(a.take_back(&q.id, &Word::Tower), Err(NotBack::TheUsers));
        assert_eq!(a.waiting_answers().len(), 1, "it waits on");
        assert!(NotBack::TheUsers.say(&q.id).contains("--user-said"));
        assert!(a.due_reply("tw-tb2", &SessionStatus::parse("done"), Some(5), Some(1), Some(1), 2).is_some());
        a.inner.lock().unwrap().replied(&q.id);
        let Err(NotBack::WentIn(Some(at))) = a.take_back(&q.id, &Word::Tap) else { panic!("it went in") };
        let said = NotBack::WentIn(Some(at)).say(&q.id);
        assert_eq!(said, format!("Not taken back: the answer to {} went in already, at {}", q.id, crate::spaces::chrono_hm(at)));
        assert!(d.get(&d.answered_by(&q.id).unwrap()).unwrap().again.is_none());
    }

    /// An answer given in an hour's turn, and that turn ends with another
    /// question: what goes in says what it answers. (A bare "Yes, go ahead"
    /// is read as the answer to what was asked last.)
    #[test]
    fn a_reply_that_waited_says_what_it_answers() {
        let hour = 3_600_000;
        for (restarted, heard_first) in [(false, false), (false, true), (true, true)] {
            let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
            let q = answered_at_work(&a, "tw-r86a", "Yes, go ahead.", true);
            let now = crate::history::now_ms();
            a.inner.lock().unwrap().replies.get_mut("tw-r86a").unwrap().at_ms = now - hour;
            a.seen("tw-r86a", &at_work(4), &SessionStatus::parse("working"));
            if restarted {
                let mut i = a.inner.lock().unwrap();
                let r = serde_json::to_string(&i.replies).unwrap();
                i.replies = serde_json::from_str(&r).unwrap();
            }
            // Its turn ends, with a question of its own.
            let mut other = questions::text_set("tw-r86a", "shop", "The backup is made. Shall I drop the old orders table now?", "");
            other.at_ms = now;
            if heard_first {
                a.asked_after(other.clone(), false);
                assert!(a.get(&other.id).is_some_and(|s| s.state.phase == Phase::Open), "its new question is open");
            }
            let r = a.due_reply("tw-r86a", &SessionStatus::parse("done"), Some(5), Some(1), Some(now), now).unwrap();
            assert_eq!(r.words(), format!("About \"{}\": Yes, go ahead.", q.title), "restarted {restarted}, its question heard first {heard_first}");
        }
        let r = |asked: &str, text: &str| Reply { asked: asked.into(), text: text.into(), ..waits(1, false) }.words();
        assert_eq!(r("Shall I\n compact  first?", "yes"), "About \"Shall I compact first?\": yes");
        assert_eq!(r("Shall I compact first?", "/compact"), "/compact", "a command stays one");
        assert_eq!(r("", "yes"), "yes", "one an older tower kept doesn't say");
    }

    /// A look that doesn't say since when the session is idle can't say that
    /// an old answer is too old: it waits for the next one, and goes in or not by that.
    #[test]
    fn a_look_that_says_less_throws_no_answer_away() {
        let (now, done, long) = (crate::history::now_ms(), SessionStatus::parse("done"), 3 * 3_600_000);
        for turn in [None, Some(5)] {
            let (a, heard, _) = listening();
            a.inner.lock().unwrap().replies.insert("t5".into(), waits(now - long, false));
            assert_eq!(a.due_reply("t5", &done, turn, None, None, now), None);
            assert!(a.inner.lock().unwrap().replies.contains_key("t5") && heard.lock().unwrap().is_empty(), "{turn:?}: it waits");
            assert!(a.due_reply("t5", &done, Some(5), Some(1), Some(now - 60_000), now).is_some(), "{turn:?}: idle for a minute");
            a.inner.lock().unwrap().replies.insert("t5".into(), waits(now - long, false));
            assert_eq!(a.due_reply("t5", &done, Some(5), Some(1), Some(now - 31 * 60_000), now), None);
            assert!(heard.lock().unwrap()[0].contains("more than half an hour late"), "{turn:?}: idle too long");
        }
    }

    /// A session takes back the user's answer only with words they said to
    /// it since they gave it; the card says who did it, and with which words.
    #[test]
    fn the_users_answer_is_taken_back_only_on_words_of_theirs() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let q = answered_at_work(&a, "tw-r86b", "Yes, go ahead.", true);
        let id = d.for_question(&q.id)[0].clone();
        d.change(|b, _| b.note_via(&id, vec![via(&q)]));
        let at = a.inner.lock().unwrap().replies["tw-r86b"].at_ms;
        let said = |words: &str, heard: &[(u64, &str)]| Word::Said { who: "the tower".into(), words: words.into(), heard: heard.iter().map(|(t, w)| (*t, w.to_string())).collect() };
        let theirs = "hm wait, take that answer back please. I want to look at it first";
        for (words, heard) in [
            ("x", &[(at + 5, theirs)][..]),
            ("take that answer back", &[]),
            ("take that answer back", &[(at - 1, theirs)]),
            ("the user wants it back", &[(at + 5, theirs)]),
            ("wait", &[(at + 5, theirs)]),
            ("take that answer back", &[(at + 5, theirs)]),
            ("take that answer back please. I want", &[(at + 5, theirs)]),
            ("  ", &[(at + 5, theirs)]),
        ] {
            assert_eq!(a.take_back(&q.id, &said(words, heard)).map(|_| ()), Err(NotBack::NotTheirWords), "\"{words}\" of {heard:?}");
            let e = d.take_back_with(&id, &said(words, heard), &a, &|_| panic!("nothing in the queue")).unwrap_err();
            assert!(matches!(e, super::super::decisions::Refused::NotBack { why: NotBack::NotTheirWords, .. }), "\"{words}\" of {heard:?}: {e}");
        }
        assert_eq!(a.waiting_answers().len(), 1, "it waits on");
        let told = user.lock().unwrap().len();
        // A piece is enough to find the sentence it stands in; that one counts, and is shown.
        let read = |_: &str, _: &str| -> Result<bool> { panic!("nothing to doubt") };
        let word = a.meant(&q.id, said("Take that answer back", &[(at - 9, "yes"), (at + 5, theirs), (at + 9, "and the footer?")]), &read).unwrap();
        a.take_back(&q.id, &word).unwrap();
        assert_eq!(d.get(&id).unwrap().again.unwrap().why, "Your answer was taken back before it went in: \"Yes, go ahead.\". By the tower, as you told it: \"hm wait, take that answer back please.\"");
        assert_eq!(
            user.lock().unwrap()[told..],
            ["tw-r86b: Your answer to shop was taken back by the tower before it went in, as you told it: \"hm wait, take that answer back please.\". Its card is open again.\n\nYou wrote: \"Yes, go ahead.\""]
        );
        // A word is enough when it is all they said.
        assert!(said("Stop!", &[(at, "stop")]).allows(false, at).is_ok());
    }

    /// The answer they took back was on their earlier words: those answer the
    /// open card no more (`word`). What they said as they took it back does:
    /// "no, take that back, the second one".
    #[test]
    fn once_taken_back_only_words_from_then_on_answer_it() {
        for (n, in_queue, tap) in [(1, false, true), (2, false, false), (3, true, true), (4, true, false)] {
            let at = format!("in the queue {in_queue}, their tap {tap}");
            let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
            let (id, question) = if in_queue {
                let options = ["Tabs", "A sidebar"].map(|l| crate::decisions::Opt { label: l.into(), ..Default::default() }).to_vec();
                let who = Some(crate::decisions::Who::new("tw-an3", "shop"));
                let id = d.raise(crate::decisions::Raise { space: Some("Shop".into()), who, why: "design".into(), text: format!("Tabs or a sidebar, {n}?"), options, ..Default::default() }).0.id;
                let send = |to: &str, _: &str| Ok(json!({ "session": to, "name": "shop", "queue_id": 31, "sent": false }));
                super::super::decisions::tests::answered_with(&d, &a, &id, &json!({ "choice": 1 }), &send);
                (id, None)
            } else {
                let q = answered_at_work(&a, &format!("tw-an{n}"), "Yes, go ahead.", true);
                let id = d.for_question(&q.id)[0].clone();
                d.change(|b, _| b.note_via(&id, vec![via(&q)]));
                (id, Some(q.id))
            };
            std::thread::sleep(std::time::Duration::from_millis(5));
            let (earlier, theirs) = (crate::history::now_ms(), crate::history::now_ms() + 40);
            std::thread::sleep(std::time::Duration::from_millis(60));
            let heard = vec![(earlier, "Yes, go ahead.".to_string()), (theirs, "Take that answer back. The second one.".to_string())];
            let word = if tap { Word::Tap } else { Word::Said { who: "the tower".into(), words: "Take that answer back.".into(), heard } };
            d.take_back_with(&id, &word, &a, &|_| Ok(())).unwrap();
            let since = d.asked_since(&id).unwrap().0;
            assert!(since > earlier, "{at}: their earlier words are used up");
            assert_eq!(since < theirs, !tap, "{at}: what they said as they took it back counts, their tap says nothing more");
            if let Some(q) = question {
                assert_eq!(a.asked_since(&q).unwrap().1, since, "{at}: by the question's own id too");
            }
        }
    }

    /// Words cut out of a sentence that says the opposite, or said about
    /// something else: a model reads the whole of it, and one that says no,
    /// or can't be asked, leaves the answer to go in.
    #[test]
    fn a_no_in_the_users_words_takes_nothing_back() {
        for (theirs, quote, back) in [
            ("Please don't take that answer back, it was right.", "take that answer back", false),
            ("never take that answer back without asking me", "take that answer back", false),
            ("Nimm die Antwort nicht zurück!", "Nimm die Antwort", false),
            ("yes", "yes", false),
            ("What does the shop session do right now?", "right now", false),
            ("No, that was wrong. Don't send it", "Don't send it", true),
            ("yes, undo it. No wait. Yes, undo it", "yes, undo it", true),
            ("Stop the timer in the kitchen app", "stop the timer", false),
            ("Go back to the old layout", "go back", false),
            ("Take it back?", "take it back", false),
            ("Oh sorry, take my answer back!", "take my answer back", true),
        ] {
            for read in [Some(back), None] {
                let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
                let q = answered_at_work(&a, "tw-r86g", "Yes, go ahead.", true);
                let id = d.for_question(&q.id)[0].clone();
                let (at, told) = (a.inner.lock().unwrap().replies["tw-r86g"].at_ms, user.lock().unwrap().len());
                let asked = std::cell::RefCell::new(vec![]);
                let model = |answer: &str, said: &str| -> Result<bool> {
                    asked.borrow_mut().push((answer.to_string(), said.to_string()));
                    read.ok_or_else(|| anyhow::anyhow!("out of usage"))
                };
                let word = Word::Said { who: "the tower".into(), words: quote.into(), heard: vec![(at + 5, theirs.into())] };
                // By the question's id and by its card's: the same.
                let word = [&q.id, &id].map(|i| a.meant(i, word.clone(), &model)).into_iter().reduce(|x, y| if x == y { x } else { panic!("{x:?} {y:?}") }).unwrap();
                let sure = theirs.starts_with("Oh sorry");
                assert_eq!(asked.borrow().len(), if sure { 0 } else { 2 }, "{theirs}");
                assert!(asked.borrow().iter().all(|(a, s)| a == "Yes, go ahead." && s == theirs), "it reads all they said: {asked:?}");
                if sure || read == Some(true) {
                    a.take_back(&q.id, &word.unwrap()).unwrap();
                    let full = in_full(theirs, quote).unwrap();
                    let (card, line) = (d.get(&id).unwrap().again.unwrap().why, user.lock().unwrap()[told..].join("|"));
                    assert!(card.contains(&full) && line.contains(&full), "the whole sentence is shown: {card} {line}");
                } else {
                    assert!(matches!(word, Err(NotBack::NotMeant(_))), "{theirs}: {word:?}");
                    assert!(a.answer_waits("tw-r86g") && user.lock().unwrap().len() == told, "{theirs}: it waits on");
                }
            }
        }
        // The tower's own needs nobody's word, so nothing is read.
        let (a, _, _) = deciding(|| crate::tell::Level::Decisions);
        let q = answered_at_work(&a, "tw-r86h", "Yes.", false);
        let word = Word::Said { who: "the tower".into(), words: "yes".into(), heard: vec![(u64::MAX, "yes".into())] };
        assert!(a.meant(&q.id, word, &|_, _| panic!("not read")).is_ok());
    }

    #[test]
    fn a_quote_is_as_long_as_its_sentences() {
        let said = "No, v1.2 is fine. Take it back; I was wrong!\nThanks";
        for (words, full) in [
            ("take it", Some("Take it back;")),
            ("V1.2 is", Some("No, v1.2 is fine.")),
            ("is fine, take it", Some("No, v1.2 is fine. Take it back;")),
            ("thanks", Some("Thanks")),
            ("fine", None),
            ("take back", None),
            ("", None),
        ] {
            assert_eq!(in_full(said, words).as_deref(), full, "{words}");
        }
        assert!(whole(said, "I was wrong. Thanks") && !whole(said, "was wrong. Thanks"));
    }

    /// An answer that begins with a path is no command.
    #[test]
    fn an_answer_that_is_a_path_says_what_it_answers() {
        let r = |text: &str| Reply { asked: "Which folder is it?".into(), text: text.into(), ..waits(1, false) }.words();
        for c in ["/compact", "/model opus", "!git status", "/plugin:do-it now"] {
            assert_eq!(r(c), c);
        }
        for c in ["/srv/shop, not the other one", "/var/data", "/tmp/a.md", "/", "/etc."] {
            assert!(r(c).starts_with("About \"Which folder is it?\": /"), "{c}: goes in bare");
        }
    }

    /// One card, two sessions: the user is told once. Their own tap says nothing, and nobody else's word counts.
    #[test]
    fn a_card_taken_back_by_a_session_is_told_once() {
        for tap in [false, true] {
            let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
            let (one, two) = (answered_at_work(&a, "tw-r86d", "Yes, go ahead.", true), answered_at_work(&a, "tw-r86e", "Yes, go ahead.", true));
            let id = d.for_question(&one.id)[0].clone();
            d.change(|b, _| b.note_via(&id, vec![via(&one), via(&two)]));
            let told = user.lock().unwrap().len();
            let none = |_: u64| -> Result<(), NotBack> { panic!("nothing in the queue") };
            assert!(d.take_back_with(&id, &Word::Tower, &a, &none).is_err());
            let word = if tap { Word::Tap } else { Word::Said { who: "the tower".into(), words: "please stop that one".into(), heard: vec![(u64::MAX, "please stop that one".into())] } };
            d.take_back_with(&id, &word, &a, &none).unwrap();
            let heard = user.lock().unwrap()[told..].to_vec();
            assert_eq!(heard.len(), usize::from(!tap), "{heard:?}");
            assert!(tap || heard[0].contains("Your answer to shop and shop was taken back by the tower"), "{heard:?}");
        }
    }

    /// Where a card's answer went: as the reply to `q`.
    fn via(q: &QuestionSet) -> crate::decisions::Via {
        crate::decisions::Via { session: q.session.clone(), name: q.name.clone(), question: Some(q.id.clone()), queue: None }
    }

    /// What is typed fails after it was taken out: it can't be taken back as well, and the card stays answered.
    #[test]
    fn a_reply_on_its_way_in_is_no_longer_there_to_take_back() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let q = answered_at_work(&a, "tw-r86c", "Yes, go ahead.", true);
        let r = a.due_reply("tw-r86c", &SessionStatus::parse("done"), Some(5), Some(1), Some(1), 2).unwrap();
        assert_eq!(a.take_back(&q.id, &Word::Tap).unwrap_err(), NotBack::WentIn(None));
        a.not_in("tw-r86c", &r, "it could not be typed into its terminal");
        assert!(d.get(&d.answered_by(&q.id).unwrap()).unwrap().again.is_none());
        assert!(a.waiting_answers().is_empty());
    }

    /// One card, two sessions: in one the answer is, the other still works.
    /// Taken back, only that one asks again, and who took it knows where it went in.
    #[test]
    fn of_two_sessions_answers_only_the_one_that_waits_is_taken_back() {
        let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let (one, two) = (answered_at_work(&a, "tw-tb4", "Open it.", true), answered_at_work(&a, "tw-tb5", "Open it.", true));
        let (id, other) = (d.for_question(&one.id)[0].clone(), d.for_question(&two.id)[0].clone());
        assert_ne!(id, other, "each its card");
        // One card for both: from before each had its own.
        d.change(|b, _| {
            let at = b.open.iter().position(|d| d.id == other).unwrap();
            let theirs = b.open.remove(at).sessions;
            b.open.iter_mut().find(|d| d.id == id).unwrap().sessions.extend(theirs);
            b.note_via(&id, vec![via(&one), via(&two)]);
        });
        // The first one's turn ends: its answer is typed, its card over.
        assert!(a.due_reply("tw-tb4", &SessionStatus::parse("done"), Some(5), Some(1), Some(1), 2).is_some());
        a.inner.lock().unwrap().replied(&one.id);
        a.close_where("tw-tb4", |s| s.id == one.id, |_| CloseWhy::AnsweredHere, true);
        let never = |_: u64| -> Result<(), NotBack> { panic!("nothing of it is in the queue") };
        let v = d.take_back_with(&id, &Word::Tap, &a, &never).unwrap();
        assert_eq!((v["taken_back"].clone(), v["went_in"].clone(), v["state"].as_str()), (json!(["tw-tb5"]), json!(["tw-tb4"]), Some("open")), "{v}");
        let card = d.get(&id).unwrap();
        assert_eq!(card.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), ["tw-tb5"]);
        // Again: all of it that could be is taken back, the rest went in.
        let e = d.take_back_with(&id, &Word::Tap, &a, &never).unwrap_err();
        assert!(matches!(&e, super::super::decisions::Refused::NotBack { why: NotBack::WentIn(Some(_)), .. }), "{e}");
        assert!(d.take_back_with("d000000000000", &Word::Tap, &a, &never).is_err());
    }

    /// A card a brain raised: its answer is an instruction in the send queue.
    #[test]
    fn an_answer_in_the_queue_is_taken_back_too() {
        for waits in [true, false] {
            let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
            let id = d
                .raise(crate::decisions::Raise {
                    by_tower: true,
                    detail: String::new(),
                    space: Some("Shop".into()),
                    who: Some(crate::decisions::Who::new("tw-tb6", "shop")),
                    why: "design".into(),
                    text: "Tabs or a sidebar?".into(),
                    options: ["Tabs", "A sidebar"].map(|l| crate::decisions::Opt { label: l.into(), ..Default::default() }).to_vec(),
                })
                .0
                .id;
            let send = |to: &str, _: &str| Ok(json!({ "session": to, "name": "shop", "queue_id": 31, "sent": false }));
            super::super::decisions::tests::answered_with(&d, &a, &id, &json!({ "choice": 1 }), &send);
            assert_eq!((d.get(&id).unwrap().state, d.get(&id).unwrap().answer.as_str()), (crate::decisions::State::Answered, "A sidebar"));
            let cancel = |n: u64| {
                assert_eq!(n, 31);
                if waits { Ok(()) } else { Err(NotBack::WentIn(Some(7_000))) }
            };
            // A session without the user's word: never.
            assert!(d.take_back_with(&id, &Word::Tower, &a, &|_| panic!("asked for the user's word first")).is_err());
            let r = d.take_back_with(&id, &Word::Tap, &a, &cancel);
            let card = d.get(&id).unwrap();
            if waits {
                assert_eq!(r.unwrap()["taken_back"], json!(["tw-tb6"]));
                assert_eq!((card.state, card.closed_ms, card.options.len(), card.via.len()), (crate::decisions::State::Open, None, 2, 0));
                assert_eq!(card.again.unwrap().why, "Your answer was taken back before it went in: \"A sidebar\"");
                assert_eq!(open_decisions(&a), 1);
                // Answered anew: that one goes.
                super::super::decisions::tests::answered_with(&d, &a, &id, &json!({ "choice": 0 }), &send);
                assert_eq!(d.get(&id).unwrap().answer, "Tabs");
            } else {
                assert!(r.unwrap_err().to_string().contains("went in already, at "));
                assert_eq!((card.state, card.again, open_decisions(&a)), (crate::decisions::State::Answered, None, 0));
            }
        }
    }

    /// The tower takes back its own answer: it can decide anew, the user is
    /// told nothing; with no word from it in time, the question is theirs.
    #[test]
    fn the_towers_own_answer_taken_back_is_decided_anew() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let q = answered_at_work(&a, "tw-tb3", "Open it.", false);
        assert!(a.take_back(&q.id, &Word::Tower).unwrap().own);
        assert_eq!(a.get(&q.id).unwrap().state, card::SetState::default());
        assert!(d.for_question(&q.id).is_empty() && user.lock().unwrap().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(a.get(&q.id).unwrap().state.decision, Decision::Escalated);
        assert_eq!(d.for_question(&q.id).len(), 1, "the user's now");
    }

    /// Whose answer it is goes with it; one an older tower kept doesn't say, and is the user's.
    #[test]
    fn a_waiting_reply_knows_whose_it_is() {
        let set = perm("approve Bash: touch /tmp/qfix-perm-test");
        let t = json!({ "turn": 7, "created_ms": 3 });
        for by_user in [true, false] {
            let r = Reply::to(&set, "Yes.", Some(&t), &SessionStatus::Working, by_user, 9);
            assert_eq!((r.own, r.turn, r.created_ms, r.asked.as_str()), (!by_user, Some(7), Some(3), set.title.as_str()));
            let mut v = serde_json::to_value(&r).unwrap();
            assert_eq!(serde_json::from_value::<Reply>(v.clone()).unwrap(), r);
            v.as_object_mut().unwrap().retain(|k, _| k != "own" && k != "asked");
            assert!(!serde_json::from_value::<Reply>(v).unwrap().own);
        }
    }

    #[test]
    fn replies_go_in_only_when_the_session_is_free() {
        assert_eq!(send_args("t3", "- yes", &SessionStatus::parse("idle")).unwrap(), ["send", "--json", "--if", "idle", "--", "t3", "- yes"]);
        assert_eq!(send_args("t3", "-x", &SessionStatus::parse("done")).unwrap(), ["send", "--json", "--", "t3", "-x"]);
        assert!(send_args("t3", "yes", &SessionStatus::parse("working")).is_err());
        assert!(send_args("t3", "yes", &SessionStatus::parse("blocked")).is_err());
        assert!(send_args("t3", "yes", &SessionStatus::parse("")).is_err());
    }

    /// The user's answer is typed again when the session's screen took it,
    /// never when it is there or nobody can tell, and it comes back to them
    /// when the session takes neither.
    #[test]
    fn a_reply_the_session_did_not_take_is_typed_once_more() {
        // What hc says of a start each time, what the transcript says after each, how often it is typed, whether it is in.
        for (starts, there, times, ok) in [
            ([true, true], [Some(false), Some(false)], 1, true),
            ([false, true], [Some(true), Some(true)], 1, true),
            ([false, true], [None, None], 1, true),
            ([false, true], [Some(false), Some(false)], 2, true),
            ([false, false], [Some(false), Some(true)], 2, true),
            ([false, false], [Some(false), Some(false)], 2, false),
        ] {
            let n = std::cell::Cell::new(0);
            let go = || {
                n.set(n.get() + 1);
                Ok(starts[n.get() - 1])
            };
            let said = until_in(go, || there[n.get() - 1]);
            assert_eq!((n.get(), said.is_ok()), (times, ok), "{starts:?} {there:?}");
            assert!(said.err().is_none_or(|e| e.is::<NotStarted>()), "it was typed, and may come late");
        }
        let e = until_in(|| bail!("t3 is working now"), || Some(false)).unwrap_err();
        assert!(!e.is::<NotStarted>(), "it isn't free: not typed");
        // It isn't free for the second one: at work on the first, or on something else.
        for (came, ok) in [(true, true), (false, false)] {
            let n = std::cell::Cell::new(0);
            let go = || {
                n.set(n.get() + 1);
                if n.get() == 1 { Ok(false) } else { bail!("t3 is working now") }
            };
            let said = until_in(go, || Some(came && n.get() == 2));
            assert_eq!(said.is_ok(), ok);
            assert!(said.err().is_none_or(|e| e.is::<NotStarted>() && format!("{e:#}").contains("t3 is working now")));
        }
    }

    #[test]
    fn notices_say_what_is_asked() {
        let n = |kind: &str, msg: &str| blocked_notice("The orb session", &json!({ "kind": kind, "msg": msg }));
        assert_eq!(
            n("question", "answer: Which database should the app use? (Postgres (managed, scales) · SQLite (single file))"),
            "The orb session asks: Which database should the app use?"
        );
        assert_eq!(n("permission", "approve Bash: touch /tmp/x"), "The orb session asks to run touch /tmp/x");
        assert_eq!(n("permission", "approve plan"), "The orb session has a plan ready for you to approve");
        assert_eq!(n("permission", "approve Edit: /w/app/src/login.rs"), "The orb session asks to edit login.rs");
        // Claude Code's newer name for an edit, with the path Herdr cut short (the evening of 13 Nov: a raw path on the phone).
        assert_eq!(n("permission", "approve Update: /w/app/src/login.rs"), "The orb session asks to edit login.rs");
        assert_eq!(
            n("permission", "approve Update: /Users/me/Library/Application Support/orca/claude-profiles/4c1e9b2a-000…"),
            "The orb session asks to edit its Claude notes"
        );
        assert_eq!(n("permission", "approve Write: /Users/me/Work/app/src/very/long/pa…"), "The orb session asks to edit a file");
        assert_eq!(blocked_title(&json!({ "kind": "permission", "msg": "approve Update: /Users/me/.claude/projects/x/memory/notes.md" })), "Asks to edit notes.md");
        // 26 Nov: Claude's first-run question, which the status line doesn't name. In a worktree
        // the tower made for the session, the tower answers it; anywhere else it is named plainly.
        let screen = " Quick safety check: Is this a project you created or one you trust?\n ❯ 1. Yes, I trust this folder\n   2. No, exit\n Enter to confirm";
        assert_eq!(trust_prompt(screen, "/w/stuff/.tower-worktrees/boat-film/site"), Some(Trust::Answer));
        assert_eq!(trust_prompt(screen, "/w/stuff/site"), Some(Trust::Ask));
        assert_eq!(trust_prompt("Which database should the app use?\n ❯ 1. Postgres", "/w/.tower-worktrees/x/y"), None, "no trust question: none");
        assert_eq!(trust_line("/w/stuff/site/"), "Asks whether to trust its folder site");
        assert_eq!(trust_line(""), "Asks whether to trust its folder");
        // 27 Nov (a homepage mockup space): an expired login, which the status line doesn't name.
        let login = "  ⎿  Login reached its time limit · Please run /login\n\n╭──────────────────────╮\n│ >                    │\n╰──────────────────────╯\n  ? for shortcuts";
        let blocked = json!({ "kind": "", "msg": "" });
        let (notice, title) = read_blocked("t1wc", &blocked, login, || Some("work".into()));
        println!("notice: {notice}\ntitle:  {title}");
        assert_eq!(notice, "t1wc needs you to log in again: its login to the account work expired. Run /login in the session");
        assert_eq!(title, "Needs you to log in again: its login to the account work expired. Run /login in the session");
        assert_eq!(read_blocked("t1wc", &blocked, login, || None).1, "Needs you to log in again: its Claude login expired. Run /login in the session");
        assert!(login_expired("API Error: 401 · OAuth token has expired. Please obtain a new token\n  · Please run /login"));
        assert!(!super::super::failover::limit_on_screen(login), "an expired login is no usage limit: the failover doesn't take it");
        // Nothing about a login on screen, or only long ago in the conversation: as before.
        assert_eq!(read_blocked("t1wc", &blocked, "", || panic!("no account asked")).1, "Needs you: it shows something the tower can't read");
        // The user left a side question open, and something waits behind it.
        let behind = super::super::progress::tests::drawn(&[], "is the roof tight?", "    It is.\n\n  A request is waiting for your answer. It shows once this panel closes.", "esc to close");
        assert!(read_blocked("t1wc", &blocked, &behind, || panic!("no account asked")).1.contains("a request waits behind the side question open there"));
        // Behind a side chat with something half typed in it: what it asks, and how to see it.
        use crate::daemon::progress::tests::{IN_CHAT, IN_SESSION, ROOF, beside};
        let mut waits = vec!["❯ paint the shed"];
        waits.resize(19, "");
        waits.push("  Waiting for your answer… · esc to go back");
        let hidden = beside(&waits, &ROOF, Some("and the door"), IN_CHAT);
        let titled = |status: &Value, screen: &str| read_blocked("t1wc", status, screen, || None).1;
        let asks = json!({ "kind": "permission", "msg": "approve Bash: npm test" });
        assert_eq!(titled(&asks, &hidden), format!("{}, behind what is half typed in its side chat: ctrl+x tab there shows it", blocked_title(&asks)));
        assert_eq!(titled(&blocked, &hidden), "Needs you: a request waits, behind what is half typed in its side chat: ctrl+x tab there shows it");
        assert_eq!(titled(&asks, &beside(&["❯ paint the shed"], &ROOF, None, IN_SESSION)), blocked_title(&asks));
        let old = format!("I'll remind you: please run /login later\n{}", "work line\n".repeat(20));
        assert!(!login_expired(&old), "a mention that scrolled up is no login screen");
        // A status that says what it asks keeps saying it.
        let asked = json!({ "kind": "permission", "msg": "approve Bash: npm test" });
        assert_eq!(read_blocked("t1wc", &asked, login, || panic!("no account asked")).0, "t1wc asks to run npm test");
        assert_eq!(crate::decisions::blocked_hint(&title), "Log in again in the session: run /login there. Nothing typed here reaches it.");
        assert_eq!(n("permission", "approve mcp__x__deploy: prod"), "The orb session asks to use mcp__x__deploy: prod");
        assert_eq!(n("question", ""), "The orb session has questions");
        assert_eq!(n("", ""), "The orb session needs you", "nothing to say: the bare notice");
        let long = format!("approve Bash: {}", "x".repeat(200));
        assert!(n("permission", &long).chars().count() < 120);
    }

    /// A side question's panel is open when the turn ends that an answer
    /// waited for: the answer waits on, and goes in once, after the panel is
    /// closed. One that is over is taken out all the same, with its reason.
    #[test]
    fn a_waiting_answer_waits_for_a_panel_to_close() {
        use crate::daemon::aside::SCREENS;
        let small = "c to copy \u{b7} f to fork \u{b7} esc to close";
        let open = crate::daemon::progress::tests::drawn(&[], "is the roof tight?", "    It is.", small);
        let show = |a: &str, s: &str| drop(SCREENS.lock().unwrap().insert(a.into(), s.into()));
        let now = crate::history::now_ms();
        let done = SessionStatus::parse("done");
        for (address, shown) in [("tw-wp1", open.as_str()), ("tw-wp2", "")] {
            let (mut a, _) = asks();
            let typed = Arc::new(Mutex::new(Vec::<String>::new()));
            let (t, up) = (typed.clone(), AtomicU64::new(1));
            a.types = Arc::new(move |_: &str, text: &str| {
                // (One comes up just as it is to be typed, the first time.)
                if up.swap(0, Ordering::SeqCst) == 1 {
                    return Err(crate::daemon::aside::InTheWay::Theirs.into());
                }
                t.lock().unwrap().push(text.to_string());
                Ok(())
            });
            a.inner.lock().unwrap().replies.insert(address.into(), waits(now - 60_000, false));
            let ended = json!({ "turn": 5, "created_ms": 1, "status_ms": now - 30_000 });
            show(address, shown);
            for _ in 0..3 {
                a.seen(address, &ended, &done);
            }
            assert_eq!((typed.lock().unwrap().len(), a.waiting_answers().len()), (0, 1), "{address}: it waits on");
            show(address, "\u{276f} ");
            a.seen(address, &ended, &done);
            assert_eq!((typed.lock().unwrap().len(), a.waiting_answers().len()), (0, 1), "{address}: one came up in between");
            for _ in 0..3 {
                a.seen(address, &ended, &done);
            }
            assert_eq!((typed.lock().unwrap().len(), a.waiting_answers().len()), (1, 0), "{address}: once");
            // Left open for more than half an hour: said as it is.
            show(address, shown);
            a.inner.lock().unwrap().replies.insert(address.into(), waits(now - 3_600_000, false));
            a.seen(address, &json!({ "turn": 5, "created_ms": 1, "status_ms": now - 31 * 60_000 }), &done);
            assert_eq!((typed.lock().unwrap().len(), a.waiting_answers().len()), (1, 0), "{address}: too late");
            SCREENS.lock().unwrap().remove(address);
        }
    }

    /// An answer straight to a session at rest, with a side question's panel open there: nothing is typed
    /// under it, and it isn't refused. It waits, can be taken back, and goes in once when the panel is closed.
    /// So it is when its session began to work just then. Any other refusal is one.
    #[test]
    fn an_answer_to_a_free_session_waits_for_its_panel_to_close() {
        use crate::daemon::aside::InTheWay;
        type Why = fn() -> anyhow::Error;
        let rows: [(&str, Why, bool); 5] = [("not free", || hc::NotFree::test("t5"), true), ("theirs", || InTheWay::Theirs.into(), true), ("unread", || InTheWay::Unread.into(), true), ("at work", || AtWork("t5".into()).into(), true), ("ended", || anyhow::anyhow!("t5 isn't there any more"), false)];
        for (n, (what, why, waits)) in rows.into_iter().enumerate() {
            for back in [false, true] {
                let at = format!("tw-free{n}{back}");
                let (mut a, heard, _) = listening();
                let (typed, open) = (Arc::new(Mutex::new(vec![])), Arc::new(std::sync::atomic::AtomicBool::new(true)));
                let (t, o, there) = (typed.clone(), open.clone(), typed.clone());
                // (In its transcript is what was typed, and nothing else.)
                a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[super::super::arrived::Place]| Ok(Some(!there.lock().unwrap().is_empty())));
                a.types = Arc::new(move |_: &str, text: &str| {
                    if o.load(Ordering::SeqCst) {
                        return Err(why());
                    }
                    t.lock().unwrap().push(text.to_string());
                    Ok(())
                });
                crate::daemon::aside::SCREENS.lock().unwrap().insert(at.clone(), "\u{276f} ".into());
                let q = a.asked_after(text_q(&at, "shop"), true);
                let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": "Yes, both." }), attachments: vec![] }];
                let free = json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 4, "created_ms": 1 });
                let see = |state: &str, turn: u64| a.seen(&at, &json!({ "turn": turn, "created_ms": 1 }), &SessionStatus::parse(state));
                let done = a.reply_to(&a.get(&q.id).unwrap(), &answer, true, Some(free));
                if !waits {
                    assert!(done.is_err() && a.waiting_answers().is_empty() && a.get(&q.id).unwrap().state.phase == Phase::Open, "{what}");
                    continue;
                }
                assert_eq!((done.unwrap().state.phase, a.waiting_answers().len()), (Phase::Queued, 1), "{what}");
                see("idle", 4);
                assert_eq!((a.waiting_answers().len(), typed.lock().unwrap().len()), (1, 0), "{what}: still open");
                if back {
                    a.take_back(&q.id, &Word::Tap).unwrap();
                    assert_eq!(a.get(&q.id).unwrap().state.phase, Phase::Open, "{what}");
                }
                open.store(false, Ordering::SeqCst);
                if what == "at work" {
                    see("working", 4);
                    assert!(typed.lock().unwrap().is_empty(), "{what}");
                }
                let turn = if what == "at work" { 5 } else { 4 };
                see("idle", turn);
                see("idle", turn);
                let typed = typed.lock().unwrap().clone();
                assert_eq!((typed.len(), typed.iter().all(|t| t.ends_with("Yes, both.")), a.waiting_answers().len()), (usize::from(!back), true, 0), "{what}, taken back {back}: {typed:?}");
                assert!(heard.lock().unwrap().is_empty(), "{what}: {:?}", heard.lock().unwrap());
                crate::daemon::aside::SCREENS.lock().unwrap().remove(&at);
            }
        }
    }

    /// To find a panel there takes a while. What the user did meanwhile counts: answered in the session's terminal,
    /// or dismissed, the answer that was on its way is refused as one that comes too late, and doesn't wait to go
    /// in behind that. Given another one on the card, neither is typed: the question is open for them to choose.
    #[test]
    fn an_answer_given_while_another_finds_a_panel_is_the_one() {
        use crate::daemon::aside::InTheWay;
        type Why = fn() -> anyhow::Error;
        let rows: [(&str, Why); 3] = [("not free", || hc::NotFree::test("t5")), ("at work", || AtWork("t5".into()).into()), ("a panel", || InTheWay::Theirs.into())];
        for (n, (what, why)) in rows.into_iter().enumerate() {
            for meanwhile in ["in its terminal", "dismissed", "on the card"] {
                let (at, what) = (format!("tw-both{n}{}", meanwhile.len()), format!("{what}, {meanwhile}"));
                let (mut a, heard, _) = listening();
                let free = || json!({ "terminal_id": "x", "state": "live", "status": { "state": "idle" }, "turn": 4, "created_ms": 1 });
                let words = |w: &str| [Answer { tab: 0, choice: json!({ "options": [], "other": w }), attachments: vec![] }];
                let (typed, tries, me) = (Arc::new(Mutex::new(Vec::<String>::new())), std::sync::atomic::AtomicUsize::new(0), Arc::new(Mutex::new(None::<Asks>)));
                let (t, m, s, there) = (typed.clone(), me.clone(), at.clone(), typed.clone());
                a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[super::super::arrived::Place]| Ok(Some(!there.lock().unwrap().is_empty())));
                a.types = Arc::new(move |_: &str, text: &str| {
                    // (While the first is on its way.)
                    if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                        let a = m.lock().unwrap().clone().unwrap();
                        let q = a.list().into_iter().find(|q| q.session == s).unwrap();
                        match meanwhile {
                            "in its terminal" => assert!(a.typed_there(&s, "No, leave it.", crate::history::now_ms())),
                            "dismissed" => a.dismiss(&q.id).unwrap(),
                            _ => assert!(a.reply_to(&q, &words("No, wait."), true, Some(free())).unwrap_err().is::<FirstThere>()),
                        }
                        return Err(why());
                    }
                    t.lock().unwrap().push(text.to_string());
                    Ok(())
                });
                *me.lock().unwrap() = Some(a.clone());
                crate::daemon::aside::SCREENS.lock().unwrap().insert(at.clone(), "\u{276f} ".into());
                let q = a.asked_after(text_q(&at, "shop"), true);
                let no = a.reply_to(&a.get(&q.id).unwrap(), &words("Yes, both."), true, Some(free())).unwrap_err();
                assert_eq!((no.is::<Late>(), a.get(&q.id).map(|s| s.state.phase)), if meanwhile == "on the card" { (false, Some(Phase::Open)) } else { (true, None) }, "{what}: {no:#}");
                let both = meanwhile == "on the card";
                let offers: Vec<String> = a.get(&q.id).and_then(|s| s.recommendations).into_iter().flatten().flat_map(|t| t.options).map(|r| r.label).collect();
                assert!(["Yes, both.", "No, wait."].iter().all(|w| offers.iter().any(|o| o == w) == both), "{what}: {offers:?}");
                let see = |state: &str, turn: u64| a.seen(&at, &json!({ "turn": turn, "created_ms": 1 }), &SessionStatus::parse(state));
                if !both {
                    see("working", 4);
                }
                see("idle", 5);
                see("idle", 5);
                assert!(typed.lock().unwrap().is_empty() && a.waiting_answers().is_empty(), "{what}");
                // (Both are on the card then, and that the first isn't in is said once.)
                let told = heard.lock().unwrap().clone();
                assert_eq!((told.len(), told.iter().all(|t| t.contains("didn't reach it"))), (usize::from(both), true), "{what}: {told:?}");
                *me.lock().unwrap() = None;
                crate::daemon::aside::SCREENS.lock().unwrap().remove(&at);
            }
        }
    }

    /// The same for an answer that waited for the turn to end, whose card is over: what the user types in the
    /// terminal while it finds a panel answers it, and it isn't sent any more. Words about something else leave it
    /// to wait. The tower's own is no other. Stopped meanwhile, the tower has it in its file at any moment.
    #[test]
    fn a_waiting_answer_that_finds_a_panel_is_moot_once_the_user_answered_there() {
        for own in [false, true] {
            for (n, answers) in [Some(true), Some(false), None].into_iter().enumerate() {
                let (at, what) = (format!("tw-moot{n}{own}"), format!("own {own}, their words answer it {answers:?}"));
                let dir = tmp(&format!("moot{n}{own}"));
                let path = dir.0.join("questions.json");
                let (a, heard, brain) = listening();
                let mut a = a.stored_at(path.clone());
                a.covers = Arc::new(move |_: &str, _: &str, _: &str| Ok(answers == Some(true)));
                let (typed, tries, me) = (Arc::new(Mutex::new(Vec::<String>::new())), std::sync::atomic::AtomicUsize::new(0), Arc::new(Mutex::new(None::<Asks>)));
                let (t, m, s, p) = (typed.clone(), me.clone(), at.clone(), path.clone());
                let held = move || { let saved = Saved::load(&p); saved.replies.len() + saved.going.len() };
                let there = held.clone();
                a.types = Arc::new(move |_: &str, text: &str| {
                    if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                        assert_eq!(there(), 1);
                        if let Some(answers) = answers {
                            assert_eq!(m.lock().unwrap().clone().unwrap().typed_there(&s, "No, leave it.", crate::history::now_ms()), answers);
                        }
                        return Err(AtWork("t5".into()).into());
                    }
                    t.lock().unwrap().push(text.to_string());
                    Ok(())
                });
                *me.lock().unwrap() = Some(a.clone());
                crate::daemon::aside::SCREENS.lock().unwrap().insert(at.clone(), "\u{276f} ".into());
                a.inner.lock().unwrap().replies.insert(at.clone(), waits(crate::history::now_ms() - 60_000, own));
                a.save();
                let see = |state: &str, turn: u64| a.seen(&at, &json!({ "turn": turn, "created_ms": 1 }), &SessionStatus::parse(state));
                see("idle", 5);
                let stays = answers != Some(true);
                assert_eq!((a.waiting_answers().len(), held()), (usize::from(stays), usize::from(stays)), "{what}");
                see("working", 5);
                see("idle", 6);
                see("idle", 6);
                let typed = typed.lock().unwrap().clone();
                assert_eq!(typed.len(), usize::from(stays), "{what}: {typed:?}");
                assert!(heard.lock().unwrap().is_empty() && brain.lock().unwrap().is_empty(), "{what}: nobody is told that it didn't go in");
                *me.lock().unwrap() = None;
                crate::daemon::aside::SCREENS.lock().unwrap().remove(&at);
            }
        }
    }

    /// Another answer came to wait for the same session while this one found a panel: one waits for a session at a
    /// time, the one that was given last. The other goes back to whose it was, when it is to another question.
    #[test]
    fn of_two_answers_that_wait_the_last_one_stays() {
        let now = crate::history::now_ms();
        for (n, (later, same)) in [(true, false), (false, false), (true, true), (false, true)].into_iter().enumerate() {
            for own in [false, true] {
                let (at, what) = (format!("tw-two{n}{own}"), format!("the other one later {later}, to the same question {same}, own {own}"));
                let (mut a, heard, brain) = listening();
                let first = Reply { text: "Two coats.".into(), ..waits(now - 60_000, own) };
                let set = if same { first.set.clone() } else { "q2".into() };
                let other = Reply { text: "Paint it blue.".into(), set, ..waits(if later { now - 30_000 } else { now - 90_000 }, own) };
                let (typed, me, once) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::new(Mutex::new(None::<Asks>)), AtomicU64::new(1));
                let (t, m, s, o) = (typed.clone(), me.clone(), at.clone(), other.clone());
                a.types = Arc::new(move |_: &str, text: &str| {
                    if once.swap(0, Ordering::SeqCst) == 1 {
                        m.lock().unwrap().as_ref().unwrap().inner.lock().unwrap().replies.insert(s.clone(), o.clone());
                        return Err(AtWork("t5".into()).into());
                    }
                    t.lock().unwrap().push(text.to_string());
                    Ok(())
                });
                *me.lock().unwrap() = Some(a.clone());
                a.inner.lock().unwrap().replies.insert(at.clone(), first);
                let see = |state: &str, turn: u64| a.seen(&at, &json!({ "turn": turn, "created_ms": 1 }), &SessionStatus::parse(state));
                see("idle", 5);
                let (stays, goes) = if later { ("Paint it blue.", "Two coats.") } else { ("Two coats.", "Paint it blue.") };
                assert_eq!(a.inner.lock().unwrap().replies.get(&at).map(|r| r.text.clone()).as_deref(), Some(stays), "{what}");
                see("working", 5);
                see("idle", 6);
                see("idle", 6);
                let typed = typed.lock().unwrap().clone();
                assert!(typed.len() == 1 && typed[0].contains(stays), "{what}: {typed:?}");
                let (user, brain) = (heard.lock().unwrap().clone(), brain.lock().unwrap().clone());
                let (hears, not) = if own { (&brain, &user) } else { (&user, &brain) };
                assert_eq!((hears.len(), not.len()), (usize::from(!same), 0), "{what}: {user:?} {brain:?}");
                assert!(hears.iter().all(|l| l.contains(goes) && l.contains("an answer to its next question took its place")), "{what}: {hears:?}");
                *me.lock().unwrap() = None;
            }
        }
    }

    /// The tower held an answer back for a panel, and its session goes on once
    /// that is closed: it waits for the next stop, and goes in once.
    #[test]
    fn an_answer_a_panel_held_back_waits_for_the_next_stop() {
        use crate::daemon::aside::SCREENS;
        let a = "tw-held";
        let (mut asks, heard, _) = listening();
        let typed = Arc::new(Mutex::new(0));
        let n = typed.clone();
        asks.types = Arc::new(move |_: &str, _: &str| {
            *n.lock().unwrap() += 1;
            Ok(())
        });
        let now = crate::history::now_ms();
        asks.inner.lock().unwrap().replies.insert(a.into(), waits(now - 60_000, false));
        let mut see = |state: &str, turn: u64| {
            asks.seen(a, &json!({ "turn": turn, "created_ms": 1, "status_ms": now - 5_000 }), &SessionStatus::parse(state));
            (asks.waiting_answers().len(), *typed.lock().unwrap())
        };
        let open = crate::daemon::progress::tests::drawn(&[], "is the roof tight?", "    It is.", "c to copy \u{b7} f to fork \u{b7} esc to close");
        SCREENS.lock().unwrap().insert(a.into(), open);
        assert_eq!(see("done", 5), (1, 0), "held back");
        SCREENS.lock().unwrap().remove(a);
        assert_eq!(see("working", 5), (1, 0), "it goes on");
        assert_eq!(see("done", 6), (0, 1), "the next stop");
        assert!(heard.lock().unwrap().is_empty());
    }

    /// Closing a panel can let its session go on: the answer is refused before
    /// a key goes, and waits on. One that may have been typed never does.
    #[test]
    fn an_answer_refused_before_the_first_key_waits_on() {
        for (refused, left) in [(true, 1), (false, 0)] {
            let a = format!("tw-refused-{refused}");
            let (mut asks, heard, _) = listening();
            asks.arrivals.there = Arc::new(|_: &str, _: &str, _: &[super::super::arrived::Place]| Ok(Some(false)));
            asks.types = Arc::new(move |address: &str, _: &str| {
                let not_free = || send_args(address, "x", &SessionStatus::Working).map(drop);
                if refused { not_free() } else { until_in(|| if FIRST.swap(false, Ordering::SeqCst) { Ok(false) } else { not_free().map(|()| true) }, || Some(false)) }
            });
            let now = crate::history::now_ms();
            asks.inner.lock().unwrap().replies.insert(a.clone(), waits(now - 60_000, false));
            asks.seen(&a, &json!({ "turn": 5, "created_ms": 1, "status_ms": now - 5_000 }), &SessionStatus::parse("done"));
            assert_eq!((asks.waiting_answers().len(), heard.lock().unwrap().len()), (left, 1 - left), "refused {refused}");
            // At work on what came first: it is that turn's end it waits for now.
            asks.seen(&a, &json!({ "turn": 5, "created_ms": 1 }), &SessionStatus::Working);
            assert_eq!((asks.waiting_answers().len(), heard.lock().unwrap().len()), (left, 1 - left), "refused {refused}, at work");
        }
    }
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    /// A side question's panel is no card and nobody is told, also with
    /// something waiting behind it; what the tower can't read is one, once.
    #[test]
    fn a_side_questions_panel_is_no_card() {
        use crate::daemon::progress::tests::drawn;
        let small = "c to copy \u{b7} f to fork \u{b7} esc to close";
        let free = drawn(&[], "is the roof tight?", "    It is.", small);
        let behind = drawn(&[], "is the roof tight?", "    It is.\n\n  A request is waiting for your answer. It shows once this panel closes.", small);
        let (a, d, told) = deciding(|| crate::tell::Level::Decisions);
        let cards = |address: &str, screen: &str| {
            let t = json!({ "address": address, "name": "roof", "state": "live", "status": { "app": "claude-code", "state": "blocked", "msg": "dialog open" } });
            a.cant_read(address, &t, Some(screen));
            (d.list(None, false)["count"].as_u64().unwrap(), told.lock().unwrap().len())
        };
        assert_eq!(cards("tw-nc1", &free), (0, 0));
        assert_eq!(cards("tw-nc2", &behind), (0, 0));
        // Its words behind it may change: a blocked session's panel is said for what it is all the same.
        let title = |screen: &str| read_blocked("t5", &json!({ "kind": "", "msg": "" }), screen, || None).1;
        assert_eq!(title(&free), title(&behind));
        assert!(title(&free).contains("behind the side question open there"), "{}", title(&free));
        assert_eq!(cards("tw-nc3", "A drawing of a boat, and nothing else."), (1, 1));
    }

    #[test]
    fn a_login_claude_code_can_no_longer_use_says_to_log_in_again() {
        // Claude Code's words after a failed sign-in, read in 2.1.352 and 2.1.353,
        // on a screen as it ends: the turn is over, the prompt waits below.
        let foot = "\n\n╭──────────────────────╮\n│ >                    │\n╰──────────────────────╯\n  ? for shortcuts";
        let failed = |words: &str| format!("● Let me run the tests again.\n  ⎿  {words}{foot}");
        for words in [
            "Failed to authenticate: OAuth token revoked. Log in again.",
            "Failed to authenticate: OAuth token revoked. Set CLAUDE_CODE_OAUTH_TOKEN to a new token from `claude setup-token`, or unset it and run `claude auth login`.",
            "Failed to authenticate: your claude.ai login expired.",
            "Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again",
            "Login reached its time limit · Please run /login",
            "Not logged in · Please run /login",
        ] {
            let screen = failed(words);
            assert!(login_expired(&screen), "{words}");
            // Herdr calls a turn that ended so an error: the user hears what to do, not "hit an error".
            assert_eq!(
                error_notice("t1wc", &screen, || Some("work".into())),
                "t1wc needs you to log in again: its login to the account work expired. Run /login in the session",
                "{words}"
            );
            // Blocked on it, with a status that says nothing: the card says it too.
            let (_, title) = read_blocked("t1wc", &json!({ "kind": "", "msg": "" }), &screen, || Some("work".into()));
            assert_eq!(title, "Needs you to log in again: its login to the account work expired. Run /login in the session", "{words}");
            assert!(!super::super::failover::limit_on_screen(&screen), "no usage limit: the failover doesn't take it ({words})");
        }
        // "Log in again" in other words is no failed sign-in.
        for words in [
            // A session resumed under another login (the account dialog).
            "This session belongs to another account\n  To continue this session, log in again as the account that started it.\n  Started as    another account\n  Logged in as  someone@example.com\n  ❯ Exit Claude Code\n    Change login\n    Copy to someone@example.com and continue\n  enter to confirm · esc to exit",
            "Couldn't save your login. If your Mac's keychain is locked, unlock it and log in again.",
            "Failed to authenticate through the broker: ClientAssertionCredential: clientId is a required parameter.",
            "API Error: 500 · the server had an error",
        ] {
            let screen = failed(words);
            assert!(!login_expired(&screen), "{words}");
            assert_eq!(error_notice("t1wc", &screen, || panic!("no account asked")), "t1wc hit an error", "{words}");
        }
        // A failed sign-in that scrolled up long ago: its turn's error is another one.
        let old = format!("{}\n{}", failed("Failed to authenticate: OAuth token revoked. Log in again."), "work line\n".repeat(20));
        assert_eq!(error_notice("t1wc", &old, || panic!("no account asked")), "t1wc hit an error");
        assert_eq!(error_notice("t1wc", "", || panic!("no account asked")), "t1wc hit an error");
    }

    // ---- answered in the session's own terminal ----

    const PERM: &str = "approve Bash: touch /tmp/qfix-perm-test";

    /// The tower's three picks for the permission prompt, and the user's to decide.
    fn escalate_perm(a: &Asks, set: &QuestionSet) {
        let recs = json!([{"tab": 0, "options": [{"label": "Yes", "why": "it only touches a file in /tmp", "choice": 0}]}]);
        a.recommend(&set.id, &recs, Some("escalate"), "the user decides", false).unwrap();
    }

    fn open_decisions(a: &Asks) -> usize {
        a.shared.get().decisions.len()
    }

    /// Since when a question asks what it asks: reading its dialog again
    /// doesn't move it, another dialog there is another. By the session's
    /// address it is the dialog open there.
    #[test]
    fn a_question_says_since_when_it_asks() {
        let (a, ..) = recording(None);
        let set = perm(PERM);
        let t0 = crate::history::now_ms();
        a.upsert(set.clone());
        let (id, since) = a.asked_since(&set.id).unwrap();
        assert!(id == set.id && since >= t0);
        std::thread::sleep(std::time::Duration::from_millis(4));
        let mut read_again = set.clone();
        read_again.at_ms = crate::history::now_ms();
        a.upsert(read_again);
        assert_eq!(a.asked_since(&set.id), Some((set.id.clone(), since)));
        assert_eq!(a.asked_since(&set.session), Some((set.id.clone(), since)));
        // One of an earlier run: since that run last read it, however often this one reads it.
        a.inner.lock().unwrap().came.clear();
        let kept = a.asked_since(&set.id).unwrap().1;
        let mut read_again = set.clone();
        read_again.at_ms = kept + 60_000;
        a.upsert(read_again);
        assert_eq!(a.asked_since(&set.id), Some((set.id.clone(), kept)));
        let other = perm("approve Bash: touch /tmp/another-one");
        a.upsert(other.clone());
        let (id, later) = a.asked_since(&set.session).unwrap();
        assert!(id == other.id && later > since);
        assert_eq!((a.asked_since("t9999"), a.asked_since("q000000000000")), (None, None));
    }

    /// The user answers a permission prompt in the session's terminal instead
    /// of on its card: the card and its decision go at once, as answered; the
    /// record says so with what the screen shows was chosen; nothing is said;
    /// a late card answer, a late recommendation, a screen read before the
    /// answer: none brings anything back or types anything.
    #[test]
    fn a_dialog_answered_in_its_terminal_closes_its_decision_at_once() {
        let screen = "⏺ Bash(touch /tmp/qfix-perm-test)\n  ⎿  User rejected tool use\n\n❯ \n";
        let (a, d, user, record) = recording(Some(screen.into()));
        let mut set = perm(PERM);
        set.at_ms = crate::history::now_ms();
        a.upsert(set.clone());
        escalate_perm(&a, &set);
        assert_eq!(open_decisions(&a), 1);
        let id = d.for_question(&set.id)[0].clone();
        assert_eq!(user.lock().unwrap().len(), 1, "said once, as it appeared");

        // The radar: the session works again, and nothing of the tower's went in.
        let before = crate::history::now_ms();
        a.seen("t37", &Value::Null, &SessionStatus::parse("working"));
        assert!(a.list().is_empty());
        assert_eq!(open_decisions(&a), 0, "off the Mac's windows and the phone with this state");
        let closed = d.get(&id).unwrap();
        assert_eq!(closed.state, crate::decisions::State::Answered);
        let line = lines(&record, 1);
        assert_eq!(line.len(), 1);
        let e = &line[0];
        assert_eq!((e.kind.as_str(), e.status.as_deref(), e.source.as_deref(), e.id.as_deref()), ("decision", Some("answered"), Some("terminal:t37"), Some(id.as_str())));
        assert_eq!(e.text, "Allow Bash: touch /tmp/qfix-perm-test? -> Answered in qfix perm: No");
        assert!(e.record, "for the record, never a chat message");
        assert_eq!(d.get(&id).unwrap().answer, "in its terminal: No");
        assert_eq!(user.lock().unwrap().len(), 1, "nothing more is said");

        // The phone's card a moment late: already answered, nothing typed.
        let e = a.answer(&set.id, &ans0(), true).unwrap_err();
        assert!(format!("{e:#}").starts_with("already answered"), "{e:#}");
        assert!(a.recommend(&set.id, &json!([]), Some("auto"), "", false).is_err(), "a recommendation still coming finds it over");
        a.escalate(&set.id, "no recommendation came in time");
        a.auto_answer(&set.id);
        assert_eq!(user.lock().unwrap().len(), 1, "no late escalation is said");

        // A reader a step behind: the screen it read had the dialog, before the answer. It stays away.
        let mut stale = set.clone();
        stale.at_ms = before;
        a.upsert(stale);
        assert!(a.list().is_empty() && open_decisions(&a) == 0, "no card comes back");
        assert_eq!(lines(&record, 2).len(), 1, "one line");
        // The same prompt asked again later is a new question.
        let mut again = perm(PERM);
        again.at_ms = crate::history::now_ms() + 5;
        a.upsert(again);
        assert_eq!(a.list().len(), 1);
    }

    /// Two sessions show the same prompt; the user answers one in its
    /// terminal: that card is over (its line is in the record), the other
    /// session still waits on its own.
    #[test]
    fn one_session_answered_in_its_terminal_leaves_the_others_card() {
        let (a, d, _user, record) = recording(None);
        let other = |session: &str| {
            let screen = questions::parse_screen(&fixture("claude-permission.txt")).unwrap();
            let mut s = questions::build(session, "qfix two", false, &screen, None, PERM, "");
            s.at_ms = crate::history::now_ms();
            s
        };
        let (one, two) = (other("t37"), other("t38"));
        for s in [&one, &two] {
            a.upsert(s.clone());
            escalate_perm(&a, s);
        }
        let (first, id) = (d.for_question(&one.id)[0].clone(), d.for_question(&two.id)[0].clone());
        assert_ne!(first, id, "each its card");
        a.seen("t37", &Value::Null, &SessionStatus::parse("idle"));
        let open = d.get(&id).unwrap();
        assert!(d.get(&first).unwrap().closed_ms.is_some() && open.closed_ms.is_none() && open.sessions.len() == 1 && open.sessions[0].address == "t38");
        assert_eq!(open_decisions(&a), 1);
        assert_eq!(lines(&record, 1)[0].text, "Allow Bash: touch /tmp/qfix-perm-test? -> Answered in its terminal", "nothing on the screen says what");
        a.seen("t38", &Value::Null, &SessionStatus::parse("working"));
        assert_eq!(d.get(&id).unwrap().state, crate::decisions::State::Answered);
        assert_eq!(open_decisions(&a), 0);
        assert_eq!(lines(&record, 2).len(), 2);
    }

    /// Asks that type nowhere: what would go into which session, all of them idle.
    #[allow(clippy::type_complexity)]
    fn typing() -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<(String, String)>>>) {
        let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let typed = Arc::new(Mutex::new(vec![]));
        let t = typed.clone();
        a.types = Arc::new(move |to: &str, text: &str| {
            t.lock().unwrap().push((to.to_string(), text.to_string()));
            Ok(())
        });
        a.finds = Arc::new(|_: &str| hc::Lookup::Found(json!({ "state": "live", "status": "idle" })));
        (a, d, user, typed)
    }

    /// `session`'s turn ends on `message`, and what it asks is the user's.
    fn turn_ends_on(a: &Asks, session: &str, message: &str) -> String {
        if let Some(request) = questions::waits_for_user(message) {
            return a.waiting_in(Some("Shop".into()), session, &format!("s-{session}"), None, message, &request, "", false, false).unwrap().id;
        }
        let mut set = questions::text_set(session, &format!("s-{session}"), message, "");
        set.at_ms = crate::history::now_ms();
        set.space = Some("Shop".into());
        let id = a.upsert(set).id;
        a.escalate(&id, "the user's to say");
        id
    }

    /// The user's yes to card `id`, the way every screen sends it.
    fn says_yes(a: &Asks, d: &super::super::decisions::Decisions, id: &str) -> serde_json::Value {
        press(a, d, id, &json!({ "other": "Yes, go ahead" })).unwrap()
    }

    fn press(a: &Asks, d: &super::super::decisions::Decisions, id: &str, body: &Value) -> Result<Value, super::super::decisions::Refused> {
        let carry = super::super::decisions::Carry {
            asks: a,
            send: &|_, _| bail!("nothing is queued for a question"),
            agenda: &|_| unreachable!(),
            reopen: &|_| unreachable!(),
            accounts: &|_| unreachable!(),
            plan: &|_, _, _| unreachable!(),
        };
        d.answer_with(id, body, true, &carry)
    }

    /// A prompt's answer under the tower's words is held to what its card said it picks there. One that
    /// showed something else, or nothing, never gets as far as the prompt.
    #[test]
    fn a_prompts_press_is_held_to_what_its_card_said() {
        let (mut a, d, _) = deciding(|| crate::tell::Level::Decisions);
        let looked = Arc::new(Mutex::new(0));
        let n = looked.clone();
        a.looks = Arc::new(move |_: &str| {
            *n.lock().unwrap() += 1;
            Shown::Unknown("no answer".into())
        });
        let set = a.upsert(perm("approve Bash: touch /tmp/qfix-perm-test"));
        let no = set.tabs[0].options.iter().position(|o| o.label == "No").unwrap();
        let recs = json!([{ "tab": 0, "options": [{ "label": "Make the file", "why": "", "choice": 0 }, { "label": "No", "why": "", "choice": no }] }]);
        a.recommend(&set.id, &recs, Some("escalate"), "", false).unwrap();
        let id = d.for_question(&set.id)[0].clone();
        let card = d.get(&id).unwrap();
        assert_eq!(card.view(false)["sends"], json!([{ "question": "", "tab": 0, "choice": 0, "label": "Make the file", "text": "Yes", "note": "" }]));
        for (n, shown, goes) in [
            (0, json!("Yes"), true),
            (0, json!(["Yes"]), true),
            (0, Value::Null, true),
            (0, json!(""), false),
            (0, json!("No"), false),
            (1, json!(""), true),
            (1, json!("Yes"), false),
        ] {
            *looked.lock().unwrap() = 0;
            let r = press(&a, &d, &id, &json!({ "choice": n, "label": card.options[n].label, "sends": shown }));
            // (Nothing is typed here: the session's prompt can't be read.)
            use super::super::decisions::Refused;
            assert!(if goes { matches!(r, Err(Refused::Questions(_))) } else { matches!(r, Err(Refused::Changed(_))) }, "{n}, {shown}: {r:?}");
            assert_eq!(*looked.lock().unwrap() > 0, goes, "{n}, {shown}");
            assert!(d.get(&id).unwrap().closed_ms.is_none());
        }
    }

    /// A card whose answers the brain put another way: a press names the answer as the card does, and says what the
    /// card said it sends. Its first name was on no card, so a press with that is for another one, and sends nothing.
    #[test]
    fn a_reworded_answer_is_pressed_by_the_name_on_its_card() {
        use super::super::decisions::Refused;
        let (mut a, d, _) = deciding(|| crate::tell::Level::Decisions);
        a.clock = Clock::still();
        let set = code_text(&a, "press");
        assert!(a.recommend(&set.id, &code_recs("(d) and (c)", "Only (b)"), Some("escalate"), "yours", false).is_err());
        assert!(d.for_question(&set.id).is_empty(), "no card has its first names");
        a.recommend(&set.id, &code_recs("Gift note for everyone, prices first", "Only the gift note"), Some("escalate"), "yours", false).unwrap();
        let id = d.for_question(&set.id)[0].clone();
        let card = d.get(&id).unwrap().view(false);
        let (one, sends) = (&card["options"][0], &card["sends"][0]);
        assert_eq!((one["label"].as_str(), one["was"].as_str()), (Some("Gift note for everyone, prices first"), Some("(d) and (c)")), "{card}");
        assert_eq!((sends["choice"].as_u64(), sends["text"].as_str()), (Some(0), Some("(d) and (c), prices first.")), "{card}");
        for (label, shown, goes) in [(&one["was"], &sends["text"], false), (&one["label"], &json!("Prices first."), false), (&card["options"][1]["label"], &sends["text"], false), (&one["label"], &sends["text"], true)] {
            let r = press(&a, &d, &id, &json!({ "choice": 0, "label": label, "sends": shown }));
            assert_eq!(!matches!(r, Err(Refused::Changed(_))), goes, "{label}, {shown}: {r:?}");
        }
        assert_eq!(a.get(&set.id).unwrap().recommendations.unwrap()[0].options[0].choice["other"], "(d) and (c), prices first.", "what goes in is what it was first");
        // Its session goes on without an answer and asks the same again: the card that comes back still says what its answers were called first.
        goes_on(&a, "tw-press");
        assert!(cards(&d).is_empty());
        let again = code_text(&a, "press");
        a.recommend(&again.id, &code_recs("The note for all", "The note alone"), Some("escalate"), "yours", false).unwrap();
        let back = d.get(&d.for_question(&again.id)[0]).unwrap().view(false);
        assert_eq!((&back["id"], &back["options"], &back["sends"]), (&card["id"], &card["options"], &card["sends"]));
    }

    fn cards(d: &super::super::decisions::Decisions) -> Vec<serde_json::Value> {
        d.list(None, false)["decisions"].as_array().unwrap().clone()
    }

    /// Somebody else is at the session's terminal as the user's answer is to go in (a look above its screen, or
    /// typing): it waits for that, on its card as well, and goes in once. The user hears of no failure. One that
    /// waited for its session's turn already waits on just so.
    #[test]
    fn an_answer_waits_for_whoever_is_at_its_sessions_terminal() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        for (s, first) in [("tw-nf1", "idle"), ("tw-nf2", "working")] {
            let (mut a, d, user, typed) = typing();
            let (busy, tries, took) = (Arc::new(AtomicU32::new(3)), Arc::new(AtomicU32::new(0)), typed.clone());
            let (b, n) = (busy.clone(), tries.clone());
            a.types = Arc::new(move |to: &str, text: &str| {
                n.fetch_add(1, SeqCst);
                if b.load(SeqCst) > 0 {
                    b.fetch_sub(1, SeqCst);
                    return Err(hc::NotFree::test(to));
                }
                took.lock().unwrap().push((to.to_string(), text.to_string()));
                Ok(())
            });
            turn_ends_on(&a, s, "The price list has two columns. Shall I sort it by name?");
            let st = if first == "idle" { json!({ "state": "live", "status": "idle", "turn": 4 }) } else { json!({ "state": "live", "status": "working", "turn": 3 }) };
            a.finds = Arc::new(move |_: &str| hc::Lookup::Found(st.clone()));
            let card = cards(&d)[0]["id"].as_str().unwrap().to_string();
            let told = user.lock().unwrap().len();
            says_yes(&a, &d, &card);
            let idle = |turn: u64| json!({ "address": s, "state": "live", "status": { "state": "idle" }, "turn": turn, "status_ms": crate::history::now_ms() });
            for _ in 0..8 {
                let (waits, went) = (a.answer_waits(s), typed.lock().unwrap().len());
                assert_eq!((waits, went), if busy.load(SeqCst) > 0 || went == 0 { (true, 0) } else { (false, 1) }, "{first}");
                a.seen(s, &idle(4), &SessionStatus::Idle);
            }
            assert_eq!((typed.lock().unwrap().len(), tries.load(SeqCst)), (1, 4), "{first}: once, and not tried after that");
            assert!(typed.lock().unwrap()[0].1.contains("Yes, go ahead"), "{first}");
            a.seen(s, &json!({ "address": s, "state": "live", "status": { "state": "working" }, "turn": 4 }), &SessionStatus::Working);
            assert_eq!((cards(&d).len(), user.lock().unwrap().len()), (0, told), "{first}: no card comes back, and nothing is told");
        }
    }

    /// The session took the first one after all, but only once the second was
    /// typed: it has the same words twice. That is one answer: the card stays
    /// answered, the words are one request, and neither prompt is taken for
    /// something the user typed there.
    #[test]
    fn a_reply_that_came_late_and_twice_is_one_answer() {
        use super::super::typed;
        // Herdr sees the second start a turn, or none (the first is what the session works on).
        // (What `type_once` does is done here by hand: a note before each, and both are kept.)
        for (s, second) in [("tw-twice1", true), ("tw-twice2", false)] {
            let (mut a, d, user, _) = typing();
            let (went, requests) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
            let (w, r) = (went.clone(), requests.clone());
            a.types = Arc::new(move |to: &str, text: &str| {
                let n = std::cell::Cell::new(0);
                let go = || {
                    n.set(n.get() + 1);
                    typed::done(typed::note(to, text, "reply"), true);
                    w.lock().unwrap().push(text.to_string());
                    Ok(second && n.get() == 2)
                };
                until_in(go, || Some(n.get() == 2))
            });
            a.requested = Arc::new(move |_: &str, words: &str, _: u64| r.lock().unwrap().push(words.to_string()));
            turn_ends_on(&a, s, "The price list has two columns. Shall I sort it by name?");
            let card = cards(&d)[0]["id"].as_str().unwrap().to_string();
            says_yes(&a, &d, &card);
            assert_eq!(*went.lock().unwrap(), ["Yes, go ahead", "Yes, go ahead"]);
            for _ in 0..2 {
                assert_ne!(typed::whose(s, "Yes, go ahead", None, crate::history::now_ms()), typed::Whose::User);
                a.typed_by_tower(s, None);
                a.seen(s, &Value::Null, &SessionStatus::parse("working"));
                a.seen(s, &Value::Null, &SessionStatus::parse("idle"));
            }
            assert_eq!(*requests.lock().unwrap(), ["Yes, go ahead"]);
            assert_eq!(d.get(&card).unwrap().state, crate::decisions::State::Answered);
            assert_eq!((cards(&d).len(), user.lock().unwrap().len()), (0, 1), "no card comes back, and nothing more is told");
        }
    }

    /// 22 Dec: two sessions of a space ended on the same last question, one
    /// about staging and one about production. They were one card, and the one
    /// yes was typed into both.
    #[test]
    fn a_yes_goes_only_to_the_session_whose_question_was_answered() {
        for (what, staging, production) in [
            ("a delete", "The staging database is full. Shall I delete the old backups?", "The production database is full. Shall I delete the old backups?"),
            ("a deploy", "The build for staging is green. Shall I roll it out now?", "The build for production is green. Shall I roll it out now?"),
            ("a harmless one", "The price list has two columns. Shall I sort it by name?", "The order list has two columns. Shall I sort it by name?"),
            ("a wait", "The test orders are in the archive. Please confirm that I delete them tonight.", "The paid orders are in the archive. Please confirm that I delete them tonight."),
            ("two PRs", "PR #12 is green. Shall I merge it now?", "PR #14 is green. Shall I merge it now?"),
            ("said two sentences before", "PR #12 empties the staging database. It has 40 GB. Shall I go ahead?", "PR #12 empties the production database. It has 40 GB. Shall I go ahead?"),
        ] {
            let (a, d, user, typed) = typing();
            turn_ends_on(&a, "tw-y1", staging);
            turn_ends_on(&a, "tw-y2", production);
            let open = cards(&d);
            assert_eq!(open.len(), 2, "{what}: {open:?}");
            assert_eq!(user.lock().unwrap().len(), 2, "{what}: the user is told of both");
            assert!(open.iter().all(|c| c["sessions"].as_array().unwrap().len() == 1));
            // Side by side they don't look the same.
            let shown = |c: &serde_json::Value| format!("{}\n{}", c["title"], c["detail"]);
            assert_ne!(shown(&open[0]), shown(&open[1]), "{what}");
            let second = open.iter().find(|c| c["sessions"][0]["address"] == "tw-y2").unwrap();
            says_yes(&a, &d, second["id"].as_str().unwrap());
            assert_eq!(*typed.lock().unwrap(), [("tw-y2".to_string(), "Yes, go ahead".to_string())], "{what}: into that session only");
            let left = open.iter().find(|c| c["sessions"][0]["address"] == "tw-y1").unwrap();
            assert_eq!(d.get(left["id"].as_str().unwrap()).unwrap().state, crate::decisions::State::Open, "{what}: the other still waits for its own");
        }
    }

    #[test]
    fn two_cards_with_the_same_last_question_say_what_each_is_about() {
        let (a, d, ..) = typing();
        turn_ends_on(&a, "tw-t1", "The staging database is full. Shall I delete the old backups?");
        assert_eq!(cards(&d)[0]["title"], "Shall I delete the old backups?", "alone it is only its question");
        turn_ends_on(&a, "tw-t2", "The production database is full. Shall I delete the old backups?");
        let mut titles: Vec<String> = cards(&d).iter().map(|c| c["title"].as_str().unwrap().to_string()).collect();
        titles.sort();
        assert_eq!(titles, ["The production database is full. Shall I delete the old backups?", "The staging database is full. Shall I delete the old backups?"]);
    }

    /// What an answer is weighed with against a raise beside it (`covered::settles_card`): what the session
    /// asked, and of what. "Yes, go ahead" alone read as a yes to any raise.
    #[test]
    fn an_answer_is_weighed_with_what_was_asked() {
        let (a, ..) = typing();
        turn_ends_on(&a, "tw-aw1", "The staging database is full. Shall I delete the old backups?");
        turn_ends_on(&a, "tw-aw2", "The test orders are in the archive. Please confirm that I delete them tonight.");
        assert!(a.asks_now("tw-aw1").starts_with("The staging database is full. Shall I delete the old backups?"));
        // What it is about can stand further up: "ja" to this closed the raise "Merge PR #12 into main?".
        turn_ends_on(&a, "tw-aw4", "PR #14 adds the price list. Its checks are green. I looked at the phone too. Nothing else changed.\n\nShall I merge it now?");
        assert!(a.asks_now("tw-aw4").contains("PR #14 adds the price list."), "{}", a.asks_now("tw-aw4"));
        turn_ends_on(&a, "tw-aw5", "Pick the button: round or square?");
        assert!(a.asks_now("tw-aw5").contains("Pick the button"), "{}", a.asks_now("tw-aw5"));
        assert!(a.asks_now("tw-aw2").contains("confirm that I delete them tonight"), "{}", a.asks_now("tw-aw2"));
        assert_eq!(a.asks_now("tw-aw3"), "", "nothing open there");
        // A dialog: its question, or all of them.
        let mut dialog = perm("approve Bash: touch /tmp/x");
        assert_eq!(asked_line(&dialog), dialog.tabs[0].question.trim());
        dialog.tabs.push(questions::Tab { question: "And the font?".into(), ..dialog.tabs[0].clone() });
        assert_eq!(asked_line(&dialog), format!("1. {}\n2. And the font?", dialog.tabs[0].question.trim()));
    }

    /// The same message word for word, in three sessions: three cards all the same. What is each one's own can stand
    /// anywhere in it, and the yes goes to every session on a card.
    #[test]
    fn the_same_message_in_three_sessions_is_three_cards_and_a_yes_goes_to_one() {
        for message in [
            "PR #12 adds the price list. Its checks are green. Shall I merge it into dev?",
            "I will reset my local database right after it. PR #12 is green. Shall I merge it?",
            "PR #12 is merged. My test database is still open. Shall I close it now?",
            "Shall I go ahead?",
        ] {
            let (a, d, user, typed) = typing();
            for s in ["tw-s1", "tw-s2", "tw-s3"] {
                turn_ends_on(&a, s, message);
            }
            for _ in 0..2 {
                a.publish();
                let open = cards(&d);
                assert_eq!((open.len(), user.lock().unwrap().len()), (3, 3), "{message}: {open:?}");
                assert!(open.iter().all(|c| c["waiting"] == 1), "{message}");
            }
            let second = cards(&d).into_iter().find(|c| c["sessions"][0]["address"] == "tw-s2").unwrap();
            says_yes(&a, &d, second["id"].as_str().unwrap());
            assert_eq!(*typed.lock().unwrap(), [("tw-s2".to_string(), "Yes, go ahead".to_string())], "{message}");
            let open = |c: &serde_json::Value| d.get(c["id"].as_str().unwrap()).unwrap().state == crate::decisions::State::Open;
            assert_eq!(cards(&d).iter().filter(|c| open(c)).map(|c| c["sessions"][0]["address"].as_str().unwrap().to_string()).collect::<std::collections::BTreeSet<_>>(), ["tw-s1".to_string(), "tw-s3".to_string()].into(), "{message}: the others still wait");
        }
    }

    /// The brain reads each session's question for itself, in words of its own: two messages that
    /// only end the same are two cards also when it gives them the same words.
    #[test]
    fn what_the_brain_makes_of_it_joins_no_two() {
        let read = |a: &Asks, session: &str, message: &str, words: &str| {
            let set = QuestionSet { space: Some("Shop".into()), ..questions::text_set(session, session, message, "") };
            let id = a.asked_after(set, false).id;
            let recs = json!([{ "question": words, "options": [{ "label": "Yes", "why": "", "choice": { "other": "Yes." } }] }]);
            a.recommend(&id, &recs, Some("escalate"), "yours", false).unwrap();
            id
        };
        let sent = |typed: &Arc<Mutex<Vec<(String, String)>>>| typed.lock().unwrap().iter().map(|(s, _)| s.clone()).collect::<Vec<_>>();
        for words in [None, Some("Run the import script?")] {
            let (a, d, user, typed) = typing();
            for (s, base) in [("tw-w4", "staging"), ("tw-w5", "production")] {
                let message = format!("The {base} database is empty.\n\nShall I run the import script?");
                match words {
                    Some(w) => read(&a, s, &message, w),
                    None => turn_ends_on(&a, s, &message),
                };
            }
            let open = cards(&d);
            assert_eq!((open.len(), user.lock().unwrap().len()), (2, 2), "{open:?}");
            assert!(open.iter().all(|c| c["title"].as_str().unwrap().contains(" database is empty. ")) && open[0]["title"] != open[1]["title"], "{open:?}");
            let one = open.iter().find(|c| c["sessions"][0]["address"] == "tw-w5").unwrap();
            says_yes(&a, &d, one["id"].as_str().unwrap());
            assert_eq!(sent(&typed), ["tw-w5"]);
        }
    }

    pub(super) fn text_q(session: &str, name: &str) -> QuestionSet {
        let mut q = questions::text_set(session, name, "I made the change in src/api.rs. Want me to open the PR, or wait?", "");
        q.at_ms = crate::history::now_ms();
        q
    }

    /// The user answers a session's question by telling a brain, which passes
    /// it on (`tower queue`): the question and its card close, answered
    /// through the tower. What the tower passes on that doesn't answer it,
    /// and anything when the user said nothing since the question came,
    /// leaves the card waiting for them.
    #[test]
    fn the_users_answer_passed_on_by_the_tower_closes_the_question() {
        let (mut a, d, _user, record) = recording(None);
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        a.relays = Arc::new(move |name: &str, question: &str, users: &str, message: &str| {
            seen.lock().unwrap().push(format!("{name} | {users} | {message} | {}", question.contains("open the PR, or wait?")));
            Ok(message.contains("go ahead"))
        });
        // The question is theirs (a card), then the user tells the tower, which passes it on.
        let q = a.asked_after(text_q("tw-rl1", "eyzflow"), false);
        a.escalate(&q.id, "the user decides");
        let id = d.for_question(&q.id)[0].clone();
        let said = q.at_ms + 1000;
        a.seen("tw-rl1", &Value::Null, &SessionStatus::parse("working"));
        a.typed_by_tower("tw-rl1", None);
        assert_eq!(a.relayed("tw-rl1", "its saved. go ahead", said, "The user saved the webhook; go ahead and open the PR."), vec![q.id.clone()]);
        assert!(a.get(&q.id).is_none() && open_decisions(&a) == 0, "settled, and its card with it");
        let decided = d.get(&id).unwrap();
        assert_eq!(decided.state, crate::decisions::State::Answered);
        assert_eq!(decided.answer, "answered through the tower: The user saved the webhook; go ahead and open the PR.");
        assert_eq!(asked.lock().unwrap().as_slice(), ["eyzflow | its saved. go ahead | The user saved the webhook; go ahead and open the PR. | true"]);
        // (Its line in the record is the decision's: "<question> -> answered through the tower: …".)
        let _ = &record;

        // A card that came at once (a turn the user typed in its terminal): the same.
        let mut typed = questions::text_set("tw-rl0", "web", "Done. Should I add the line hello to notes.txt now, or wait?", "");
        typed.at_ms = crate::history::now_ms();
        let q0 = a.asked_after(typed, true);
        let id0 = d.for_question(&q0.id)[0].clone();
        assert_eq!(a.relayed("tw-rl0", "yes, add it", q0.at_ms + 1000, "The user says: go ahead, add the line hello to notes.txt now."), vec![q0.id.clone()]);
        assert_eq!(d.get(&id0).unwrap().answer, "answered through the tower: The user says: go ahead, add the line hello to notes.txt now.");

        // Passed on, but about something else: still theirs.
        let q2 = a.asked_after(text_q("tw-rl2", "api"), false);
        a.escalate(&q2.id, "the user decides");
        assert!(a.relayed("tw-rl2", "is the import done?", q2.at_ms + 1000, "For your information: the import ran.").is_empty());
        assert!(a.get(&q2.id).is_some() && open_decisions(&a) == 1, "still waits for the user");

        // Another session asks in the same words, of a change of its own: the answer passed on to
        // one leaves the other's card, who still waits.
        let q3 = a.asked_after(text_q("tw-rl3", "docs"), false);
        a.escalate(&q3.id, "the user decides");
        let theirs = d.for_question(&q2.id)[0].clone();
        assert_ne!(d.for_question(&q3.id), vec![theirs.clone()], "each its card");
        assert_eq!(a.relayed("tw-rl3", "go ahead", q3.at_ms + 1000, "go ahead with it"), vec![q3.id.clone()]);
        assert!(a.get(&q3.id).is_none() && a.get(&q2.id).is_some());
        let card = d.get(&theirs).unwrap();
        assert!(card.closed_ms.is_none() && card.sessions.iter().all(|w| w.address == "tw-rl2"), "the other session still waits on it");

        // The user spoke before the session asked: whatever the brain sends, it isn't their answer to it.
        let mut later = questions::text_set("tw-rl4", "sdk", "The build is green. Ship it to staging now, or hold?", "");
        later.at_ms = crate::history::now_ms();
        let q4 = a.asked_after(later, false);
        a.escalate(&q4.id, "the user decides");
        let before = asked.lock().unwrap().len();
        assert!(a.relayed("tw-rl4", "go ahead", q4.at_ms.saturating_sub(5_000), "go ahead with it").is_empty());
        assert_eq!(asked.lock().unwrap().len(), before, "not even asked");
        assert!(a.get(&q4.id).is_some());
        assert_eq!(open_decisions(&a), 2, "both still wait");

        // The judge fails (no model): it stays theirs.
        a.relays = Arc::new(|_: &str, _: &str, _: &str, _: &str| Err(anyhow::anyhow!("claude: timed out")));
        assert!(a.relayed("tw-rl2", "go ahead", q2.at_ms + 2000, "go ahead").is_empty());
        assert!(a.get(&q2.id).is_some());
    }

    /// Asks whose clock stands still, and every note it hands to somebody: `(who, the note)`
    /// (`the brain` for the ones that go by the session's space).
    #[allow(clippy::type_complexity)]
    fn with_towers() -> (Asks, super::super::decisions::Decisions, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<(String, String)>>>) {
        let (mut a, d, user, _) = recording(None);
        (a.clock, a.waits.tower_ms) = (Clock::still(), TOWER_MS);
        let notes = Arc::new(Mutex::new(vec![]));
        let (n, m) = (notes.clone(), notes.clone());
        a.brain = Arc::new(move |text: &str| n.lock().unwrap().push(("the brain".to_string(), text.to_string())));
        a.towers = Arc::new(move |tower: &str, text: &str| {
            m.lock().unwrap().push((tower.to_string(), text.to_string()));
            Ok(())
        });
        a.relays = Arc::new(|_: &str, question: &str, users: &str, message: &str| Ok(users.is_empty() && question.contains("label printer") && message.contains("A5")));
        (a, d, user, notes)
    }

    /// `session` works on an instruction of `tower`'s (none: on the user's words) and ends that turn on `said`.
    fn turn_ends(a: &Asks, session: &str, tower: Option<&str>, said: &str) {
        let (r, at_ms) = (super::super::sessions::registry(), crate::history::now_ms());
        let ev = |event: &str, text: &str| super::super::sessions::AgentEvent { event: event.into(), terminal: session.into(), session_id: format!("s-{session}"), text: text.into(), at_ms, ..Default::default() };
        r.apply(&ev("start", ""));
        r.apply(&ev("prompt", "Sort the boat list."));
        r.given(session, tower, Some(1));
        r.apply(&ev("stop", said));
        a.finished(session, &json!({ "address": session, "name": "harbour", "state": "live" }), Arc::default());
    }

    /// Only the screen says what a session said (no hook, nothing at the transcript's end). A message that
    /// begins on it is all there, and nothing else is asked. One longer than the screen is asked for as a
    /// whole; where that isn't to be had, its end counts: the question is there. A turn that said nothing
    /// has no message.
    #[test]
    fn a_message_longer_than_the_screen_is_a_message() {
        let rule = "─".repeat(40);
        let claude = |above: &str| format!("{above}\n\n✻ Worked for 2m 3s\n\n{rule}\n❯ \n{rule}\n  ? for shortcuts\n");
        let rows = |n: std::ops::Range<u32>| n.map(|i| format!("  Row {i} is sorted.\n")).collect::<String>();
        let ask = "\n  Which colour does the fence get, blue or green?";
        let short = claude(&format!("❯ Paint the gate.\n\n⏺ The gate is painted.\n{ask}"));
        let long = claude(&format!("{}{ask}", rows(20..40)));
        let asked = std::cell::Cell::new(0);
        let said = |screen: &str, whole: Option<&str>| {
            asked.set(0);
            let s = said_on_screen(Some(screen.to_string()), |on| {
                assert_eq!(on, screen);
                asked.set(asked.get() + 1);
                whole.map(String::from)
            });
            (s.map(|s| (s.lines().next().unwrap().to_string(), s.ends_with("blue or green?"))), asked.get())
        };
        let is = |first: &str, asked: i32| (Some((first.to_string(), true)), asked);
        assert_eq!(said(&short, None), is("The gate is painted.", 0));
        assert_eq!(said(&long, Some(&format!("The list:\n{ask}"))), is("The list:", 1));
        assert_eq!(said(&long, None), is("Row 20 is sorted.", 1));
        // Nothing said: tool calls only, or no turn that ended.
        for quiet in [claude("⏺ Bash(cargo test)\n  ⎿  ok"), format!("{}\n{rule}\n❯ \n{rule}\n", rows(1..30))] {
            assert_eq!(said(&quiet, None), (None, 1), "{quiet}");
        }
        // Stopped by the user: nobody asks for the whole of what it was at.
        let stopped = format!("{}\n  ⎿  Interrupted · What should Claude do instead?\n\n{rule}\n❯ \n{rule}\n", rows(1..30));
        assert_eq!(said(&stopped, Some("The list:")), (None, 0));
        assert_eq!(said_on_screen(None, |_| panic!("no screen, and it asks on")), None);
    }

    const TWO_POINTS: &str = "The boat list is sorted. Once you have settled both points, I test the label printer again: A4 or A5? And with the number of the pier?";

    /// A session ends its turn on a question to the tower whose instruction had started it: that
    /// tower gets it, whole, and the user hears of it only when the tower passes it on or says nothing.
    #[test]
    fn what_a_session_asks_the_tower_it_works_for_is_that_towers_first() {
        assert!(questions::waits_for_user(TWO_POINTS).is_some(), "by its words alone it waits for the user");
        let told = |user: &Arc<Mutex<Vec<String>>>| user.lock().unwrap().len();
        let put = |a: &Asks, session: &str, notes: &Arc<Mutex<Vec<(String, String)>>>| {
            turn_ends(a, session, Some("tower-harbour"), TWO_POINTS);
            until("that tower is asked", || notes.lock().unwrap().iter().any(|(_, n)| n.contains(session)));
            let mine: Vec<(String, String)> = notes.lock().unwrap().iter().filter(|(_, n)| n.contains(session)).cloned().collect();
            assert_eq!((mine.len(), mine[0].0.as_str()), (1, "tower-harbour"), "that tower, and only it: {mine:?}");
            assert!(mine[0].1.starts_with(&format!("[question-text] {session} ")) && mine[0].1.contains("\"yours\":true") && mine[0].1.contains(TWO_POINTS), "{}", mine[0].1);
            let set = a.list().into_iter().find(|s| s.session == session).unwrap();
            assert_eq!((set.state.decision, set.reason.as_str(), set.asks_tower.as_str()), (Decision::Deciding, questions::ASKED_TOWER, "tower-harbour"));
            assert!(!a.waits_on(session), "the user isn't waited for");
            set.id
        };

        // It answers with its next instruction: over, and nobody else hears of it.
        let (a, d, user, notes) = with_towers();
        let id = put(&a, "tw-own1", &notes);
        // The same words again, read by somebody who doesn't know whose turn it was: still that tower's, not told twice.
        a.upsert(QuestionSet { asks_tower: String::new(), ..a.get(&id).unwrap() });
        assert_eq!((a.get(&id).unwrap().asks_tower.as_str(), notes.lock().unwrap().len()), ("tower-harbour", 1));
        assert!(a.told_by_tower("tower-harbour", "tw-own1", "For your information: pier 3 is closed.").is_empty() && a.get(&id).is_some(), "about something else");
        assert!(a.told_by_tower("tower-shop", "tw-own1", "A5, with the number.").is_empty() && a.get(&id).is_some(), "another tower's word");
        assert_eq!(a.told_by_tower("tower-harbour", "tw-own1", "A5, with the number."), vec![id.clone()]);
        a.clock.forward(2 * TOWER_MS);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!((a.get(&id).is_none(), told(&user), open_decisions(&a)), (true, 0, 0));

        // It saw to it another way, also when the turn ended on a plain question.
        let id = put(&a, "tw-own2", &notes);
        a.recommend(&id, &Value::Null, None, "", true).unwrap();
        assert_eq!((a.get(&id).is_none(), told(&user), open_decisions(&a)), (true, 0, 0), "its word is enough");

        // It passes it on: the user's card, which its next instruction doesn't take away.
        let id = put(&a, "tw-own3", &notes);
        let v = json!([{ "question": "Which paper for the labels?", "options": [{ "label": "A5", "why": "it fits", "choice": { "other": "A5." } }] }]);
        a.recommend(&id, &v, Some("escalate"), "a matter of taste", false).unwrap();
        assert_eq!((told(&user), open_decisions(&a)), (1, 1));
        assert!(a.told_by_tower("tower-harbour", "tw-own3", "A5 for now.").is_empty() && a.get(&id).is_some(), "it is theirs");

        // Not a word in ten minutes: the user's, as a wait like any other.
        let (a, d2, user, notes) = with_towers();
        let id = put(&a, "tw-own4", &notes);
        a.clock.forward(TOWER_MS - 1);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!((a.get(&id).unwrap().state.decision, told(&user)), (Decision::Deciding, 0), "it still has a moment");
        a.clock.forward(1);
        until("the user is asked", || told(&user) == 1);
        let set = a.get(&id).unwrap();
        assert!(set.state.decision == Decision::Escalated && questions::is_wait(&set.reason) && set.reason.contains(questions::NO_WORD), "{}", set.reason);
        assert!(a.waits_on("tw-own4") && open_decisions(&a) == 1);
        // Late, but it answers: it was never the user's question.
        let card = d2.for_question(&id)[0].clone();
        assert_eq!(a.told_by_tower("tower-harbour", "tw-own4", "A5, with the number."), vec![id.clone()]);
        assert_eq!((a.get(&id).is_none(), open_decisions(&a), d2.get(&card).unwrap().answer.as_str()), (true, 0, "answered by the tower that gave it the work: A5, with the number."));

        // That tower isn't there: the user's at once.
        let (mut a, _, user, _) = with_towers();
        a.towers = Arc::new(|tower: &str, _: &str| bail!("no tower called {tower}"));
        turn_ends(&a, "tw-own5", Some("tower-harbour"), TWO_POINTS);
        until("the user is asked", || told(&user) == 1);
        assert!(a.list()[0].reason.contains(questions::NO_TOWER), "{}", a.list()[0].reason);
        let _ = d;
    }

    /// A turn that only may hand something over is that tower's to read as well: its answer goes
    /// in, where one of the user's turns would be a card.
    #[test]
    fn what_may_be_asked_of_the_tower_it_works_for_is_that_towers_too() {
        let said = "The number for the pier is chosen: 3. You don't need to read all of it, just approve it.";
        assert!(questions::may_wait(said).is_some() && questions::waits_for_user(said).is_none());
        let (mut a, _, user, notes) = with_towers();
        turn_ends(&a, "tw-may1", Some("tower-harbour"), said);
        until("that tower is asked", || !notes.lock().unwrap().is_empty());
        let note = notes.lock().unwrap()[0].clone();
        assert!(note.0 == "tower-harbour" && note.1.contains("\"yours\":true") && !note.1.contains("may_wait"), "{note:?}");
        let id = a.list()[0].id.clone();
        a.answers = Arc::new(|_: &Asks, _: &str| ());
        let v = json!([{ "question": "Take number 3 for the pier?", "options": [{ "label": "Yes", "why": "it is free", "choice": { "other": "Yes, pier 3." } }] }]);
        a.recommend(&id, &v, Some("auto"), "pier 3 is free", false).unwrap();
        assert_eq!((a.get(&id).unwrap().state.decision, user.lock().unwrap().len(), open_decisions(&a)), (Decision::Auto, 0, 0));
    }

    /// The tower answers it with `tower recommend`, in time or late: its reply goes in, the session
    /// stays on that tower's word, and no card is left. What it only passes on late, or what its
    /// scores leave to the user, stays the card it is.
    /// (All by the tower it was asked of: `tower recommend` in its own terminal.)
    #[test]
    fn the_towers_own_word_closes_what_it_was_asked_also_when_it_comes_late() {
        let own = |a: &Asks, id: &str, v: &Value, decision: Option<&str>, none: bool| a.recommend_from(Some("tower-harbour"), id, v, decision, "", none, &questions::Said::default());
        let v = json!([{ "question": "Which paper for the labels?", "options": [{ "label": "A5", "why": "it fits", "choice": { "other": "A5, with the number." } }] }]);
        let ask = |session: &str, late: bool| {
            let (mut a, d, user, _) = with_towers();
            let typed = Arc::new(Mutex::new(vec![]));
            let t = typed.clone();
            a.types = Arc::new(move |to: &str, text: &str| {
                t.lock().unwrap().push((to.to_string(), text.to_string()));
                Ok(())
            });
            let at = session.to_string();
            a.answers = Arc::new(move |a: &Asks, id: &str| {
                let set = a.get(id).unwrap();
                let first = questions::first_picks(&set).unwrap();
                a.reply_to(&set, &first, false, Some(json!({ "address": at, "state": "live", "status": "idle", "turn": 7 }))).unwrap();
            });
            turn_ends(&a, session, Some("tower-harbour"), TWO_POINTS);
            until("it is asked", || !a.list().is_empty());
            if late {
                a.clock.forward(TOWER_MS);
                until("the user is asked", || user.lock().unwrap().len() == 1);
            }
            let id = a.list()[0].id.clone();
            (a, d, user, typed, id)
        };
        for (n, late) in [(1, false), (2, true)] {
            let told = usize::from(late);
            let session = format!("tw-word{n}");
            let (a, d, user, typed, id) = ask(&session, late);
            let card = d.for_question(&id);
            own(&a, &id, &v, Some("auto"), false).unwrap();
            assert_eq!(typed.lock().unwrap().as_slice(), [(session.clone(), "A5, with the number.".to_string())], "late: {late}");
            assert_eq!((user.lock().unwrap().len(), open_decisions(&a), card.len()), (told, 0, told), "late: {late}");
            assert_eq!(super::super::sessions::registry().get(&session).unwrap().works_for, "tower-harbour");
            assert!(card.iter().all(|c| d.get(c).unwrap().answer.starts_with("answered by the tower that gave it the work")));

            let (a, d, user, typed, id) = ask(&format!("tw-none{n}"), late);
            let card = d.for_question(&id);
            own(&a, &id, &Value::Null, None, true).unwrap();
            assert!(card.len() == told && card.iter().all(|c| d.get(c).unwrap().answer == "the tower that gave it the work saw to it"), "late: {late}");
            assert_eq!((a.get(&id).is_none(), typed.lock().unwrap().len(), user.lock().unwrap().len(), open_decisions(&a)), (true, 0, told, 0), "late: {late}");
        }
        // Late, and its reply doesn't go in: nothing of it is lost, a card is open again and says why.
        // It says and offers what they saw before, not what that tower wrote.
        let (mut a, d, _, _, id) = ask("tw-word5", true);
        let card = d.for_question(&id);
        until("its card", || open_decisions(&a) == 1);
        let (saw, title) = (seen_cards(&d, &a), a.shared.get().decisions[0]["title"].clone());
        a.answers = Arc::new(|a: &Asks, id: &str| a.auto_answer(id));
        a.types = Arc::new(|_: &str, _: &str| bail!("its terminal is gone"));
        a.finds = Arc::new(|_: &str| hc::Lookup::Found(json!({ "state": "live", "status": "idle" })));
        own(&a, &id, &v, Some("auto"), false).unwrap();
        until("it is the user's again", || a.get(&id).is_some_and(|s| s.state.decision == Decision::Escalated));
        let now = a.get(&id).unwrap();
        assert!(now.state.decision == Decision::Escalated && now.reason.contains("answering it didn't work"), "{:?} {}", now.state, now.reason);
        let open = d.for_question(&id);
        assert!(open.len() == 1 && open_decisions(&a) == 1, "before {card:?}, now {open:?}: {}", now.reason);
        assert_eq!((seen_cards(&d, &a), &a.shared.get().decisions[0]["title"]), (saw, &title));
        // Late, and passed on: the card is there already, told once.
        let (a, d, user, _, id) = ask("tw-word3", true);
        let (card, was) = (d.for_question(&id), a.get(&id).unwrap());
        assert!(own(&a, &id, &v, Some("escalate"), false).unwrap_err().to_string().contains("stays theirs"));
        assert_eq!((d.for_question(&id), a.get(&id).unwrap().title, user.lock().unwrap().len()), (card, was.title, 1));
    }

    /// A card that came from what a session asked a tower is that tower's to take back with
    /// `--none`, also when it passed it on itself: nobody else's, and not once the user did
    /// something with it. A card that was the user's from the start is no tower's.
    #[test]
    fn a_tower_takes_back_only_what_it_was_asked_and_only_while_the_user_left_it_alone() {
        let v = json!([{ "question": "Which paper for the labels?", "options": [{ "label": "A5", "why": "it fits", "choice": { "other": "A5." } }] }]);
        let none = |a: &Asks, who: Option<&str>, id: &str| a.recommend_from(who, id, &Value::Null, None, "", true, &questions::Said::default()).map(|_| ()).map_err(|e| e.to_string());
        let passed = |session: &str| {
            let (a, d, user, _) = with_towers();
            turn_ends(&a, session, Some("tower-harbour"), TWO_POINTS);
            until("it is asked", || !a.list().is_empty());
            let id = a.list()[0].id.clone();
            a.recommend(&id, &v, Some("escalate"), "a matter of taste", false).unwrap();
            assert_eq!((open_decisions(&a), user.lock().unwrap().len()), (1, 1));
            let card = d.for_question(&id)[0].clone();
            (a, d, id, card)
        };
        let (a, _, id, _) = passed("tw-back1");
        for who in [None, Some("tower-shop"), Some("tower")] {
            assert!(none(&a, who, &id).unwrap_err().contains("decided already") && open_decisions(&a) == 1, "{who:?}");
        }
        // (An answer of its own goes in no more: it passed that on.)
        assert!(a.recommend_from(Some("tower-harbour"), &id, &v, Some("auto"), "", false, &questions::Said::default()).unwrap_err().to_string().contains("decided already"));
        none(&a, Some("tower-harbour"), &id).unwrap();
        assert_eq!((a.get(&id).is_none(), open_decisions(&a)), (true, 0));

        // What a rule or the scores left to the user isn't, whatever that tower says after it.
        for (n, (question, decision, risk)) in [
            ("Which paper for the labels?", "auto", Some(crate::scoring::Risk::High)),
            ("Which paper for the labels?", "escalate", Some(crate::scoring::Risk::High)),
            ("Delete the old labels?", "escalate", None),
            ("Reset the list of labels?", "escalate", None),
            ("Reset the list of labels?", "auto", None),
        ].into_iter().enumerate() {
            let (a, _, user, _) = with_towers();
            turn_ends(&a, &format!("tw-kept{n}"), Some("tower-harbour"), TWO_POINTS);
            until("it is asked", || !a.list().is_empty());
            let id = a.list()[0].id.clone();
            let v = json!([{ "question": question, "options": [{ "label": "Yes", "why": "it fits", "choice": { "other": "Yes." } }] }]);
            let said = questions::Said { risk, risk_why: "it can't be undone".into(), confidence: Some(0.99), ..Default::default() };
            a.recommend_from(Some("tower-harbour"), &id, &v, Some(decision), "", false, &said).unwrap();
            assert!(a.get(&id).unwrap().state.decision == Decision::Escalated, "{question} {decision}");
            assert!(none(&a, Some("tower-harbour"), &id).unwrap_err().contains("stays theirs"), "{question} {decision}");
            assert_eq!((a.get(&id).is_some(), open_decisions(&a), user.lock().unwrap().len()), (true, 1, 1), "{question}");
        }

        // What it passes on is a card, however sure it is of what it would pick; that one it may take back.
        let (a, _, user, _) = with_towers();
        turn_ends(&a, "tw-sure", Some("tower-harbour"), TWO_POINTS);
        until("it is asked", || !a.list().is_empty());
        let id = a.list()[0].id.clone();
        let v = json!([{ "question": "Which paper for the labels?", "options": [{ "label": "A4", "why": "it fits", "choice": { "other": "A4." } }] }]);
        let sure = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(1.0), ..Default::default() };
        a.recommend_from(Some("tower-harbour"), &id, &v, Some("escalate"), "", false, &sure).unwrap();
        let set = a.get(&id).unwrap();
        assert_eq!((set.state.decision, set.passed_on, set.reason.as_str(), user.lock().unwrap().len()), (Decision::Escalated, true, questions::PASSED_ON, 1));
        // (Also once the same words were read again.)
        a.upsert(QuestionSet { passed_on: false, ..set });
        none(&a, Some("tower-harbour"), &id).unwrap();
        assert_eq!((a.get(&id).is_none(), open_decisions(&a)), (true, 0));

        let (a, d, id, card) = passed("tw-back2");
        d.hold(&card, "until the paper is here", "mac").unwrap();
        assert!(none(&a, Some("tower-harbour"), &id).unwrap_err().contains("stays theirs") && a.get(&id).is_some());

        // Late, and on hold: neither its next instruction nor its answer takes the card.
        let (a, d, user, _) = with_towers();
        turn_ends(&a, "tw-back3", Some("tower-harbour"), TWO_POINTS);
        until("it is asked", || !a.list().is_empty());
        a.clock.forward(TOWER_MS);
        until("the user is asked", || user.lock().unwrap().len() == 1);
        let id = a.list()[0].id.clone();
        d.hold(&d.for_question(&id)[0], "until the paper is here", "mac").unwrap();
        assert!(a.told_by_tower("tower-harbour", "tw-back3", "A5, with the number.").is_empty() && a.get(&id).is_some());
        assert!(a.recommend_from(Some("tower-harbour"), &id, &v, Some("auto"), "", false, &questions::Said::default()).is_err() && a.get(&id).is_some());

        // What the fixed list gives the user never was a tower's.
        let (a, _, user, _) = with_towers();
        turn_ends(&a, "tw-back4", Some("tower-harbour"), "The boat list is sorted. Please approve that I delete the old list.");
        until("the user is asked", || user.lock().unwrap().len() == 1);
        let id = a.list()[0].id.clone();
        assert!(none(&a, Some("tower-harbour"), &id).is_err() && open_decisions(&a) == 1);
    }

    /// A wish at the end of the turn, without a question: that tower's as well.
    #[test]
    fn a_wish_to_the_tower_it_works_for_is_no_card() {
        let said = "The labels are drawn. Please keep the sheets in `print/release/labels/` until the new printer is installed. Then I print them all at once.";
        assert!(questions::waits_for_user(said).is_some());
        let (a, _, user, notes) = with_towers();
        turn_ends(&a, "tw-wish1", Some("tower-harbour"), said);
        until("that tower is asked", || !notes.lock().unwrap().is_empty());
        assert_eq!((user.lock().unwrap().len(), open_decisions(&a), a.list().len()), (0, 0, 1));
        a.recommend(&a.list()[0].id.clone(), &Value::Null, None, "", true).unwrap();
        assert!(a.list().is_empty() && user.lock().unwrap().is_empty());
    }

    /// The user's answer on a card starts a turn on their word: what that one asks at its end is
    /// theirs. The tower's own answer leaves the session on the tower's.
    #[test]
    fn a_turn_the_users_answer_starts_is_theirs() {
        let of = |s: &str| super::super::sessions::registry().get(s).map(|s| s.works_for).unwrap();
        let answer = [Answer { tab: 0, choice: json!({ "other": "A5, with the number." }), attachments: vec![] }];
        for (session, by_user) in [("tw-own8", true), ("tw-own9", false)] {
            let (a, _, _, typed) = typing();
            turn_ends(&a, session, Some("tower-harbour"), TWO_POINTS);
            until("the tower is asked", || !a.list().is_empty());
            let t = json!({ "address": session, "state": "live", "status": "idle", "turn": 7 });
            a.reply_to(&a.list()[0], &answer, by_user, Some(t)).unwrap();
            assert_eq!(typed.lock().unwrap().as_slice(), [(session.to_string(), "A5, with the number.".to_string())]);
            assert_eq!(of(session), if by_user { "" } else { "tower-harbour" }, "by the user: {by_user}");
        }
    }

    /// The user's own turn, one nobody knows the giver of, whatever the fixed list gives
    /// them, and everything when they decide everything: a card of theirs as before.
    #[test]
    fn what_is_the_users_never_waits_for_a_tower() {
        let tower = Some("tower-harbour");
        let cases = [
            (None, "normal", TWO_POINTS),
            (tower, "ask-everything", TWO_POINTS),
            (tower, "normal", "The boat list is sorted. Once you have settled it, I test it again. Please approve that I delete the old list."),
            (tower, "normal", "PR #41 is ready. As soon as you merge it, I test the label printer."),
            (tower, "normal", "Once you approve it, I release the label printer to the shops."),
        ];
        for (i, (tower, policy, said)) in cases.into_iter().enumerate() {
            let (a, _, user, notes) = with_towers();
            a.set_policy(policy);
            turn_ends(&a, &format!("tw-the{i}"), tower, said);
            until("the user is asked", || user.lock().unwrap().len() == 1);
            assert!(open_decisions(&a) == 1 && a.list()[0].asks_tower.is_empty() && notes.lock().unwrap().is_empty(), "{said}");
        }
        // A question, not a wait: by the brain, as before.
        let (a, _, user, notes) = with_towers();
        turn_ends(&a, "tw-the9", None, "The boat list is sorted. Shall I print it on A4 or on A5?");
        until("the brain is asked", || notes.lock().unwrap().len() == 1);
        assert_eq!((notes.lock().unwrap()[0].0.as_str(), user.lock().unwrap().len()), ("the brain", 0));
        assert!(!notes.lock().unwrap()[0].1.contains("yours"));
        a.clock.forward(a.waits.brain_ms);
        until("the user is asked", || user.lock().unwrap().len() == 1);
    }

    /// A turn a tower's instruction started stopped on a removal that Claude Code refused by itself, as
    /// nobody answered in time: what it asks then is the user's at once, and says what was refused.
    #[test]
    fn what_is_asked_after_a_refused_removal_is_the_users_whoever_gave_the_work() {
        for refused in [true, false] {
            let (mut a, _, user, notes) = with_towers();
            a.transcripts.stopped_on = Arc::new(move |_: &str, _: &Value| refused.then(|| crate::calls::Call { command: "rm -r boats/old".into(), ..Default::default() }));
            turn_ends(&a, &format!("tw-refused{refused}"), Some("tower-harbour"), TWO_POINTS);
            until("somebody is asked", || user.lock().unwrap().len() + notes.lock().unwrap().iter().filter(|n| n.0 == "tower-harbour").count() == 1);
            let set = a.list()[0].clone();
            assert_eq!((set.asks_tower.is_empty(), set.context.contains("boats/old"), user.lock().unwrap().len()), (refused, refused, usize::from(refused)), "{refused}: {set:?}");
        }
    }

    /// The tower restarts while one of the towers has a question: that one keeps the rest of its ten minutes.
    #[test]
    fn a_question_put_to_a_tower_keeps_its_ten_minutes_over_a_restart() {
        let dir = tmp("own");
        let path = dir.0.join("questions.json");
        let session = "tw-own-r";
        {
            let (a, _) = stored(&path);
            let mut set = questions::wait_set(session, "harbour", TWO_POINTS, "Once you have settled both points, I test the label printer again", "");
            (set.at_ms, set.created_ms) = (crate::history::now_ms(), Some(1));
            a.put_to(set, "tower-harbour");
        }
        let (mut b, _) = stored(&path);
        (b.clock, b.waits.tower_ms) = (Clock::still(), TOWER_MS);
        let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("done"), turn: None };
        let at_ms = Saved::load(&path).sets[0].set.at_ms;
        b.restore_from(Saved::load(&path), &mut look, &|_| false, at_ms + 4 * 60_000);
        let now = || b.list()[0].clone();
        assert_eq!((now().state.decision, now().asks_tower.as_str()), (Decision::Deciding, "tower-harbour"));
        b.clock.forward(6 * 60_000 - 1);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(now().state.decision, Decision::Deciding, "four minutes were gone: six are left");
        b.clock.forward(1);
        until("the user is asked", || now().state.decision == Decision::Escalated);
    }

    /// The one that reads a card's own answers, as a test lets it: each call gets the next word (None: it finds nothing).
    fn reader(a: &mut Asks) -> std::sync::mpsc::Sender<Option<Vec<questions::Rec>>> {
        let (tx, rx) = std::sync::mpsc::channel::<Option<Vec<questions::Rec>>>();
        let rx = Mutex::new(rx);
        a.choices = Some(Arc::new(move |_: &str, _: &str, _: &str| match rx.lock().unwrap().recv() {
            Ok(Some(recs)) => Ok(recs),
            _ => bail!("nothing specific"),
        }));
        tx
    }

    /// Answers of its own. ("Not yet" is the generic one's label, with other words behind it.)
    fn own_answers(what: &str) -> Vec<questions::Rec> {
        let one = |label: String, sends: String| questions::Rec { label, why: String::new(), choice: json!({ "other": sends }), ..Default::default() };
        vec![one(format!("Paint {what} blue"), format!("Paint {what} blue.")), one("Not yet".into(), format!("Leave {what} as it is, and sweep the yard first."))]
    }

    /// What can be seen of the cards: each one's answers (label, what it sends).
    fn seen_cards(d: &super::super::decisions::Decisions, a: &Asks) -> Vec<Vec<(String, String)>> {
        let ids: Vec<String> = a.shared.get().decisions.iter().map(|c| c["id"].as_str().unwrap().to_string()).collect();
        ids.iter().filter_map(|id| d.get(id)).map(|c| c.options.iter().map(|o| (o.label.clone(), o.answers[0]["choice"]["other"].as_str().unwrap_or("").to_string())).collect()).collect()
    }

    fn as_seen(recs: &[questions::Rec]) -> Vec<(String, String)> {
        recs.iter().map(|r| (r.label.clone(), r.choice["other"].as_str().unwrap().to_string())).collect()
    }

    /// A moment for what must not happen.
    fn a_moment() {
        std::thread::sleep(std::time::Duration::from_millis(60));
    }

    const GATE: &str = "The wood is dry. Please confirm how I paint the gate.";
    const GATE_ASK: &str = "Please confirm how I paint the gate.";

    /// A card of the user's comes with its answers, and they never change
    /// from then on: its own when they are there within fifteen seconds, else
    /// "Go ahead" and "Not yet", at once when none can be read. Until then
    /// nobody sees it, hears of it or counts it. What comes later is thrown
    /// away, also under a label that stands there already.
    #[test]
    fn a_card_comes_with_its_answers_and_they_stay() {
        let generic = as_seen(&crate::choices::generic());
        let own = as_seen(&own_answers("the gate"));
        for (after, word, shows) in [(3_000, Some(own_answers("the gate")), &own), (3_000, None, &generic), (15_000, Some(own_answers("the gate")), &generic)] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            let says = reader(&mut a);
            let set = a.waiting("tw-c1", "yard", None, GATE, GATE_ASK, "", false).unwrap();
            a.clock.forward(1_000);
            a.upsert(questions::wait_set("tw-c1", "yard", GATE, GATE_ASK, "")); // (read once more)
            a.clock.forward(after - 1_001);
            a_moment();
            let (st, unseen) = (a.shared.get(), crate::history::now_ms());
            assert_eq!((st.decisions.len(), st.decisions_count, user.lock().unwrap().len()), (0, 0, 0), "it is still to come");
            assert!(st.questions.iter().all(|q| q["decision"].is_null()), "no panel takes it from the questions either");
            assert!(a.waits_on("tw-c1"), "its session waits all the same");
            if after == 15_000 {
                a.clock.forward(1);
                until("it comes as it is", || !seen_cards(&d, &a).is_empty());
            }
            says.send(word).unwrap();
            until("its card", || seen_cards(&d, &a) == [shows.clone()]);
            until("it is said", || user.lock().unwrap().len() == 1);
            assert!(a.asked_since(&set.id).unwrap().1 >= unseen, "what they said before they saw it is no answer to it");
            // Nothing that comes now changes it, or says it again.
            a.clock.forward(60_000);
            a.upsert(questions::wait_set("tw-c1", "yard", GATE, GATE_ASK, ""));
            assert!(a.recommend(&set.id, &json!([{ "question": "Which paint?", "options": [{ "label": "Red", "why": "", "choice": { "other": "Red." } }] }]), Some("escalate"), "", false).is_err());
            a_moment();
            assert_eq!((seen_cards(&d, &a), user.lock().unwrap().len()), (vec![shows.clone()], 1));
        }
    }

    /// The brain says nothing in time, or that nothing is asked where it is: such a card comes with its answers too.
    #[test]
    fn a_card_nobody_decided_on_comes_with_its_answers() {
        for silent in [true, false] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            let says = reader(&mut a);
            let q = a.asked_after(text_q("tw-c2", "yard"), false);
            a_moment();
            if silent {
                a.clock.forward(a.waits.brain_ms);
            } else {
                a.recommend(&q.id, &json!([]), None, "", true).unwrap();
            }
            until("it is the user's", || a.get(&q.id).unwrap().state.decision == Decision::Escalated);
            a_moment();
            assert_eq!((open_decisions(&a), user.lock().unwrap().len()), (0, 0));
            says.send(Some(own_answers("the gate"))).unwrap();
            until("its card", || seen_cards(&d, &a) == [as_seen(&own_answers("the gate"))]);
            until("it is said", || user.lock().unwrap().len() == 1);
            assert!(!user.lock().unwrap()[0].contains("I'd say"), "the tower picked nothing: {:?}", user.lock().unwrap());
        }
    }

    /// Over before it came (answered in the terminal, its session gone, the
    /// tower it was put to first sees to it after all, or answers it): no card, not a word.
    #[test]
    fn a_card_that_is_over_before_it_came_never_comes() {
        for how in ["typed", "gone", "tower", "tower answers"] {
            let (mut a, _, user, _) = recording(None);
            a.clock = Clock::still();
            a.answers = Arc::new(|_: &Asks, _: &str| ());
            let says = reader(&mut a);
            let mut set = questions::wait_set("tw-c3", "yard", GATE, GATE_ASK, "");
            if how.starts_with("tower") {
                a.towers = Arc::new(|_: &str, _: &str| Ok(()));
                set.at_ms = a.clock.now();
                let id = a.put_to(set, "tower-yard").id;
                a_moment();
                a.clock.forward(a.waits.tower_ms);
                until("it is the user's", || a.get(&id).unwrap().state.decision == Decision::Escalated);
                let red = json!([{ "question": "Which paint?", "options": [{ "label": "Red", "why": "", "choice": { "other": "Red." } }] }]);
                let (words, decision) = if how == "tower" { (json!([]), None) } else { (red, Some("auto")) };
                a.recommend_from(Some("tower-yard"), &id, &words, decision, "", how == "tower", &questions::Said::default()).unwrap();
            } else {
                a.upsert(set);
                match how {
                    "typed" => assert!(a.typed_there("tw-c3", "blue, please", crate::history::now_ms())),
                    _ => a.seen("tw-c3", &Value::Null, &SessionStatus::Gone),
                }
            }
            says.send(Some(own_answers("the gate"))).unwrap();
            a.clock.forward(60_000);
            a_moment();
            let left = usize::from(how == "tower answers"); // (its answer is on its way)
            assert_eq!((a.list().len(), open_decisions(&a), user.lock().unwrap().len()), (left, 0, 0), "{how}");
        }
    }

    /// A card goes away with nobody's answer, and the same is asked again: it
    /// comes back with the answers it had, also when the brain reads the words
    /// this time and says nothing. Once it was answered, a new question has
    /// answers of its own.
    #[test]
    fn a_card_that_comes_back_has_the_answers_it_had_unless_it_was_answered() {
        for how in ["its turn", "the brain is silent", "answered", "dismissed"] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            let says = reader(&mut a);
            let first = a.waiting("tw-c9", "yard", None, GATE_ASK, GATE_ASK, "", false).unwrap();
            says.send(Some(own_answers("the gate"))).unwrap();
            until("its card", || !seen_cards(&d, &a).is_empty());
            until("it is said", || user.lock().unwrap().len() == 1);
            let id = a.shared.get().decisions[0]["id"].clone();
            match how {
                "answered" => {
                    a.types = Arc::new(|_: &str, _: &str| Ok(()));
                    let blue = [Answer { tab: 0, choice: json!({ "options": [], "other": "Paint the gate blue." }), attachments: vec![] }];
                    a.reply_to(&a.get(&first.id).unwrap(), &blue, true, Some(json!({ "address": "tw-c9", "state": "live", "status": "idle", "turn": 7 }))).unwrap();
                }
                "dismissed" => a.dismiss(&first.id).unwrap(),
                _ => goes_on(&a, "tw-c9"),
            }
            until("its card is gone", || open_decisions(&a) == 0);
            let ask = QuestionSet { at_ms: crate::history::now_ms(), ..questions::text_set("tw-c9", "yard", GATE_ASK, "") };
            match how {
                "the brain is silent" => {
                    a.asked_after(ask, false);
                    a_moment();
                    a.clock.forward(a.waits.brain_ms);
                }
                _ => drop(a.waiting("tw-c9", "yard", None, GATE_ASK, GATE_ASK, "", false).unwrap()),
            }
            let anew = ["answered", "dismissed"].contains(&how);
            if anew {
                a_moment();
                assert_eq!(open_decisions(&a), 0, "{how}: its answers are read first");
            }
            let _ = says.send(Some(own_answers("the wall")));
            until("a card", || open_decisions(&a) == 1);
            a_moment();
            assert_eq!(seen_cards(&d, &a), [as_seen(&own_answers(if anew { "the wall" } else { "the gate" }))], "{how}");
            if !anew {
                assert_eq!((&a.shared.get().decisions[0]["id"], user.lock().unwrap().len()), (&id, 1), "{how}");
            }
        }
    }

    /// The brain made two questions of a turn's end. Asked again while the card
    /// is up, in the same words or as "still open", both stay on it. Once it
    /// went away it is read anew. No answer ever sends half of what it says.
    #[test]
    fn a_card_with_two_questions_keeps_both_when_it_is_asked_again() {
        const BOTH: &str = "Which colour for the gate, and shall I oil the hinges?";
        const STILL: &str = "Still open: which colour for the gate, and shall I oil the hinges?";
        let two = json!([
            { "question": "Which colour for the gate?", "options": [{ "label": "Blue", "why": "", "choice": { "other": "Blue." } }, { "label": "Red", "why": "", "choice": { "other": "Red." } }] },
            { "question": "Shall I oil the hinges?", "options": [{ "label": "Oil them", "why": "", "choice": { "other": "Oil them." } }, { "label": "Not yet", "why": "", "choice": { "other": "Leave them dry." } }] },
        ]);
        for (again, by_wait, away) in [(BOTH, true, false), (BOTH, false, false), (STILL, true, false), (BOTH, true, true), (BOTH, false, true)] {
            let (mut a, d, _, _) = recording(None);
            a.clock = Clock::still();
            let says = reader(&mut a);
            let q = a.asked_after(questions::text_set("tw-c10", "yard", BOTH, ""), false);
            a.recommend(&q.id, &two, Some("escalate"), questions::WAITS, false).unwrap();
            until("its card", || open_decisions(&a) == 1);
            let shown = || {
                let id = a.shared.get().decisions[0]["id"].as_str().unwrap().to_string();
                let set = a.list().remove(0);
                (d.get(&id).unwrap().options.iter().map(|o| (o.label.clone(), o.answers.as_array().unwrap().len())).collect::<Vec<_>>(), set.tabs.len(), a.shared.get().decisions[0]["title"].clone())
            };
            let was = shown();
            assert_eq!((was.0[0].clone(), was.1), (("Blue \u{b7} Oil them".to_string(), 2), 2));
            if away {
                goes_on(&a, "tw-c10");
                assert_eq!(open_decisions(&a), 0);
            }
            if by_wait {
                a.waiting("tw-c10", "yard", None, again, again, "", false);
            } else {
                a.asked_after(questions::text_set("tw-c10", "yard", again, ""), false);
                a_moment();
                a.clock.forward(a.waits.brain_ms);
            }
            if !away {
                assert_eq!(shown(), was, "{again}, as a wait: {by_wait}");
            }
            let _ = says.send(Some(own_answers("the gate")));
            until("its card", || open_decisions(&a) == 1);
            a_moment();
            let now = shown();
            assert!(now.0.iter().all(|(_, n)| *n == now.1), "half an answer: {now:?}");
            if away {
                assert_eq!(now.0.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(), ["Paint the gate blue", "Not yet"], "as a wait: {by_wait}");
            } else {
                assert_eq!(now, was, "{again}, as a wait: {by_wait}");
            }
        }
    }

    /// `session` was seen at work, so its card is over, and the tower restarts: only the reply that waits knows of it.
    fn over_and_restarted(a: &Asks, session: &str) {
        a.seen(session, &at_work(4), &SessionStatus::parse("working"));
        assert_eq!(a.list().len(), 0);
        let mut i = a.inner.lock().unwrap();
        let r = serde_json::to_string(&i.replies).unwrap();
        (i.replies, i.past) = (serde_json::from_str(&r).unwrap(), vec![]);
    }

    /// A tower that was asked first answers a card the user has seen by then,
    /// and nothing comes of it: the card is there again as they saw it.
    #[test]
    fn a_late_answer_that_comes_to_nothing_leaves_the_card_as_they_saw_it() {
        let red = json!([{ "question": "Which paint?", "options": [{ "label": "Red", "why": "", "choice": { "other": "Red." } }] }]);
        for how in ["it fails", "the user is in it", "read again", "a restart", "taken back", "taken back after a restart", "decided anew", "it waits, and isn't typed", "it waits over a restart, and isn't typed", "it waits, and is half an hour late"] {
            let dir = tmp("late");
            let path = dir.0.join("questions.json");
            let run = || {
                let (a, d, _, _) = recording(None);
                let mut a = a.stored_at(path.clone());
                a.clock = Clock::still();
                a.answers = Arc::new(|_: &Asks, _: &str| ());
                (a, d)
            };
            let (mut a, mut d) = run();
            let id = a.put_to(QuestionSet { at_ms: a.clock.now(), created_ms: Some(1), ..questions::wait_set("tw-c11", "yard", GATE, GATE_ASK, "") }, "tower-yard").id;
            a_moment();
            a.clock.forward(a.waits.tower_ms);
            until("its card", || open_decisions(&a) == 1);
            let shown = |a: &Asks, d: &super::super::decisions::Decisions| (seen_cards(d, a), a.shared.get().decisions[0]["title"].clone());
            let saw = shown(&a, &d);
            a.recommend_from(Some("tower-yard"), &id, &red, Some("auto"), "", false, &questions::Said::default()).unwrap();
            assert_eq!(open_decisions(&a), 0, "{how}");
            match how {
                "the user is in it" => a.escalate_quietly(&id, "you are typing there"),
                // (Taken back by that tower, which passes it on now, with other answers: these are what they see.)
                "decided anew" => {
                    let queued = |a: &Asks, by_user: bool| {
                        let set = a.get(&id).unwrap();
                        a.reply_to(&set, &questions::first_picks(&set).unwrap(), by_user, Some(at_work(4))).unwrap()
                    };
                    queued(&a, false);
                    a.take_back(&id, &Word::Tower).unwrap();
                    a.recommend(&id, &red, Some("escalate"), "a matter of taste", false).unwrap();
                    let new = shown(&a, &d);
                    assert_ne!(new, saw);
                    queued(&a, true);
                    a.take_back(&id, &Word::Tap).unwrap();
                    until("its card", || open_decisions(&a) == 1);
                    assert_eq!(shown(&a, &d), new);
                    continue;
                }
                "taken back" | "taken back after a restart" => {
                    let set = a.get(&id).unwrap();
                    a.reply_to(&set, &questions::first_picks(&set).unwrap(), false, Some(at_work(4))).unwrap();
                    if how != "taken back" {
                        over_and_restarted(&a, "tw-c11");
                    }
                    assert_eq!(a.take_back(&id, &Word::Tap).unwrap().text, "Red.", "{how}");
                }
                // (Nothing types in a test: that fails.)
                _ if how.starts_with("it waits") => {
                    let set = a.get(&id).unwrap();
                    a.reply_to(&set, &questions::first_picks(&set).unwrap(), false, Some(at_work(4))).unwrap();
                    if how.contains("restart") {
                        over_and_restarted(&a, "tw-c11");
                    }
                    let mut at_rest = json!({ "address": "tw-c11", "state": "live", "status": "idle", "turn": 5 });
                    if how.contains("late") {
                        let long_ago = crate::history::now_ms() - REPLY_TTL_MS - 1_000;
                        a.inner.lock().unwrap().replies.get_mut("tw-c11").unwrap().at_ms = long_ago;
                        at_rest["status_ms"] = long_ago.into();
                    }
                    a.seen("tw-c11", &at_rest, &SessionStatus::parse("idle"));
                    assert!(a.waiting_answers().is_empty() && a.get(&id).unwrap().reason.starts_with("answering it didn't work: "), "{how}");
                }
                _ => {
                    if how == "read again" {
                        a.upsert(questions::wait_set("tw-c11", "yard", GATE, GATE_ASK, ""));
                    }
                    if how == "a restart" {
                        (a, d) = run();
                        let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("done"), turn: None };
                        a.restore_from(Saved::load(&path), &mut look, &|_| false, crate::history::now_ms());
                    }
                    a.escalate(&id, "answering it didn't work");
                }
            }
            until("its card", || open_decisions(&a) == 1);
            assert_eq!(shown(&a, &d), saw, "{how}");
        }
        // Nobody had seen it yet: that tower's answer is what there is to offer.
        let (mut a, d, _, _) = recording(None);
        a.clock = Clock::still();
        a.answers = Arc::new(|_: &Asks, _: &str| ());
        let _says = reader(&mut a);
        let id = a.put_to(QuestionSet { at_ms: a.clock.now(), ..questions::wait_set("tw-c13", "yard", GATE, GATE_ASK, "") }, "tower-yard").id;
        a_moment();
        a.clock.forward(a.waits.tower_ms);
        until("it is the user's", || a.get(&id).unwrap().state.decision == Decision::Escalated);
        a.recommend_from(Some("tower-yard"), &id, &red, Some("auto"), "", false, &questions::Said::default()).unwrap();
        a.escalate(&id, "answering it didn't work");
        assert_eq!(seen_cards(&d, &a), [[("Red".to_string(), "Red.".to_string())]]);
    }

    /// The tower's own answer waited for the turn's end and didn't go in. While its session still
    /// waits, that question is a card, with what the tower picked, and is said; that tower hears whose
    /// it is now. One whose session went on, ended or has asked something else is nobody's.
    #[test]
    fn the_towers_answer_that_never_went_in_is_the_users_while_its_session_waits() {
        for (how, theirs) in [("not typed", true), ("went on", false), ("ended", false), ("asked something else", false)] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            a.answers = Arc::new(|_: &Asks, _: &str| ());
            let heard = Arc::new(Mutex::new(vec![]));
            let h = heard.clone();
            a.brain = Arc::new(move |text: &str| h.lock().unwrap().push(text.to_string()));
            let set = a.upsert(text_q("tw-c14", "yard"));
            let open_it = json!([{ "question": "Want me to open the PR, or wait?", "options": [{ "label": "Open it", "why": "", "choice": { "other": "Open it." } }] }]);
            a.recommend(&set.id, &open_it, Some("auto"), "routine", false).unwrap();
            let set = a.get(&set.id).unwrap();
            assert_eq!(a.reply_to(&set, &questions::first_picks(&set).unwrap(), false, Some(at_work(4))).unwrap().state.phase, Phase::Queued);
            heard.lock().unwrap().clear();
            let at_rest = |turn: u64| json!({ "address": "tw-c14", "state": "live", "status": "idle", "turn": turn });
            match how {
                "not typed" => a.seen("tw-c14", &at_rest(5), &SessionStatus::parse("idle")),
                "went on" => a.seen("tw-c14", &at_rest(7), &SessionStatus::parse("idle")),
                "ended" => a.seen("tw-c14", &Value::Null, &SessionStatus::Gone),
                _ => {
                    a.inner.lock().unwrap().sets.clear();
                    a.upsert(questions::text_set("tw-c14", "yard", "The hinges are dry. Shall I oil them?", ""));
                    heard.lock().unwrap().clear();
                    a.seen("tw-c14", &at_rest(5), &SessionStatus::parse("idle"));
                }
            }
            a_moment();
            let cards: Vec<Vec<(String, String)>> = if theirs { vec![vec![("Open it".into(), "Open it.".into())]] } else { vec![] };
            assert_eq!((seen_cards(&d, &a), user.lock().unwrap().len()), (cards, usize::from(theirs)), "{how}");
            let heard = heard.lock().unwrap().join(" | ");
            assert_eq!((heard.contains("It is the user's card now"), heard.contains("nothing for the user")), (theirs, !theirs), "{how}: {heard}");
        }
    }

    /// The same is asked again after its card went away with nobody's answer, and the brain reads it
    /// once more, or the tower asked first is silent once more: the card they saw, not told again. Put
    /// in other words by the brain it is another question: a card of its own, and said.
    #[test]
    fn whoever_reads_it_again_a_card_comes_back_as_they_saw_it() {
        let says = |question: &str, a: &str, b: &str| {
            let one = |l: &str| json!({ "label": l, "why": "", "choice": { "other": format!("{l}.") } });
            json!([{ "question": question, "options": [one(a), one(b)] }])
        };
        const ASK: &str = "The list is done. Shall I sort it by name?";
        const STILL: &str = "Still open: shall I sort it by name?";
        let ask = "Shall I sort it by name?";
        for (first, then, up, question, same) in [(ASK, ASK, false, ask, true), (ask, STILL, true, ask, true), (ask, STILL, false, ask, true), (ASK, ASK, false, "Keep the order of the list?", false)] {
            for auto in [false, true] {
                let (mut a, d, user, _) = recording(None);
                a.clock = Clock::still();
                a.answers = Arc::new(|a: &Asks, id: &str| a.escalate(id, "answering it didn't work"));
                let q = a.asked_after(questions::text_set("tw-c15", "list", first, ""), false);
                a.recommend(&q.id, &says(ask, "Sort it", "Not yet"), Some("escalate"), "", false).unwrap();
                let card = |a: &Asks| (seen_cards(&d, a), a.shared.get().decisions[0]["id"].clone());
                let was = card(&a);
                assert_eq!((was.0[0][0].0.as_str(), user.lock().unwrap().len()), ("Sort it", 1));
                if !up {
                    goes_on(&a, "tw-c15");
                    assert_eq!(open_decisions(&a), 0);
                }
                let q = a.asked_after(questions::text_set("tw-c15", "list", then, ""), false);
                let sure = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() };
                a.recommend_scored(&q.id, &says(question, "Keep it as it is", "Sort it by date"), Some(if auto { "auto" } else { "escalate" }), "", false, &sure).unwrap();
                until("a card", || open_decisions(&a) == 1);
                a_moment();
                let now = card(&a);
                assert_eq!((now == was, now.1 == was.1, user.lock().unwrap().len()), (same, same, if same { 1 } else { 2 }), "{then}, up: {up}, {question}, auto: {auto}: {now:?}");
            }
        }

        // A tower that was asked first and says nothing, twice.
        for (said, away) in [(GATE, true), (GATE, false), (GATE_ASK, true), (GATE_ASK, false)] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            let read = reader(&mut a);
            let put = |a: &Asks| {
                a.put_to(QuestionSet { at_ms: a.clock.now(), created_ms: Some(1), ..questions::wait_set("tw-c16", "yard", said, GATE_ASK, "") }, "tower-yard");
                a_moment();
            };
            put(&a);
            a.clock.forward(a.waits.tower_ms);
            read.send(Some(own_answers("the gate"))).unwrap();
            until("its card", || seen_cards(&d, &a) == [as_seen(&own_answers("the gate"))]);
            until("it is said", || user.lock().unwrap().len() == 1);
            let id = a.shared.get().decisions[0]["id"].clone();
            if away {
                goes_on(&a, "tw-c16");
            }
            put(&a);
            a.clock.forward(a.waits.tower_ms);
            let _ = read.send(Some(own_answers("the wall")));
            until("its card", || open_decisions(&a) == 1);
            a_moment();
            assert_eq!((seen_cards(&d, &a), &a.shared.get().decisions[0]["id"], user.lock().unwrap().len()), (vec![as_seen(&own_answers("the gate"))], &id, 1), "{said}, away: {away}");
        }
    }

    /// A made-up session's dialog `set`, which the tower is to answer: not begun yet.
    fn to_answer(a: &Asks, set: QuestionSet) -> QuestionSet {
        let set = a.upsert(set);
        let red = |tab: usize| json!({ "tab": tab, "options": [{ "label": "Red", "why": "", "choice": 0 }, { "label": "Blue", "why": "", "choice": 1 }] });
        let recs = Value::Array((0..set.tabs.len()).map(red).collect());
        decided_auto(a, &set.id, questions::parse_recs(&recs, &set).unwrap())
    }

    fn dialog_of(session: &str) -> QuestionSet {
        let screen = questions::parse_screen(&fixture("claude-ask-single.txt")).unwrap();
        questions::build(session, "colours", false, &screen, None, "", "")
    }

    /// Decided for the tower to answer. (`recommend` starts that in a thread of its own.)
    fn decided_auto(a: &Asks, id: &str, recs: Vec<questions::TabRecs>) -> QuestionSet {
        let mut i = a.inner.lock().unwrap();
        let s = i.sets.iter_mut().find(|s| s.id == id).unwrap();
        s.recommendations = Some(recs);
        card::apply(s, &Ev::Decide { auto: true }).unwrap();
        s.clone()
    }

    fn lost(why: &str) -> String {
        format!("hc get took longer than {why}")
    }

    /// Herdr says nothing at the moment an answer goes in: that is no word on the session, so its
    /// question stays. The tower's own answer: the user's card, said once. The user's: they hear that
    /// it didn't go in, and their card stays. Only a session that is gone takes its question along.
    #[test]
    fn no_word_from_herdr_loses_no_question() {
        for dialog in [false, true] {
            for (gone, by_user) in [(false, false), (false, true), (true, false), (true, true)] {
                let (mut a, _, user, _) = recording(None);
                a.clock = Clock::still();
                a.finds = Arc::new(move |_: &str| if gone { hc::Lookup::Gone } else { hc::Lookup::Unreachable(lost("8s")) });
                a.looks = Arc::new(move |_: &str| if gone { Shown::Nothing } else { Shown::Unknown(lost("8s")) });
                let set = if dialog {
                    to_answer(&a, dialog_of("tw-h1"))
                } else {
                    let set = a.upsert(text_q("tw-h1", "yard"));
                    decided_auto(&a, &set.id, vec![questions::TabRecs { tab: 0, options: own_answers("the gate") }])
                };
                let at = format!("dialog: {dialog}, gone: {gone}, by the user: {by_user}");
                if by_user {
                    a.escalate(&set.id, "yours to say");
                    let e = a.answer(&set.id, &questions::first_picks(&set).unwrap(), true).unwrap_err();
                    assert_eq!((e.downcast_ref::<Late>().is_some(), e.to_string().starts_with("Herdr doesn't answer right now")), (gone, !gone), "{at}: {e:#}");
                } else {
                    a.auto_answer(&set.id);
                }
                a.clock.forward(60 * 60_000);
                a_moment();
                let left = usize::from(!gone);
                assert_eq!((open_decisions(&a), a.list().len(), user.lock().unwrap().len()), (left, left, if by_user { 1 } else { left }), "{at}");
                if !gone {
                    let set = a.list().remove(0);
                    assert_eq!((set.state.phase, set.state.decision), (Phase::Open, Decision::Escalated), "{at}");
                    assert!(by_user || set.reason.contains("Herdr doesn't answer right now"), "{at}: {}", set.reason);
                }
            }
        }
    }

    /// The dialog's screen can't be read as the tower answers it: it still waits, so it is the user's.
    /// The user's own answer to it: as before, they hear to answer it in the session.
    #[test]
    fn a_dialog_that_cannot_be_read_as_the_tower_answers_it_is_the_users() {
        for by_user in [false, true] {
            let (mut a, _, user, _) = recording(None);
            a.looks = Arc::new(|_: &str| Shown::Unread(json!({ "state": "live", "status": { "state": "blocked" } })));
            let set = to_answer(&a, dialog_of("tw-h2"));
            if by_user {
                a.escalate(&set.id, "yours to say");
                let e = a.answer(&set.id, &questions::first_picks(&set).unwrap(), true).unwrap_err();
                assert!(e.to_string().contains("answer it in the session"), "{e:#}");
                assert_eq!(a.past(&set.id).unwrap().state.phase, Phase::Closed { why: CloseWhy::Unread });
            } else {
                a.auto_answer(&set.id);
                assert_eq!((open_decisions(&a), user.lock().unwrap().len()), (1, 1));
            }
        }
    }

    /// The tower answers a dialog that is read once more, whole now, under another id: when its keys
    /// don't go in, or may not, that one is the user's card.
    #[test]
    fn an_answer_that_stops_on_a_dialog_read_again_is_the_users() {
        for how in ["the keys stop", "it may not", "the user is in it"] {
            let (mut a, _, user, _) = recording(None);
            let mut whole = dialog_of("tw-h3");
            if how == "the user is in it" {
                // (On its second question by now.)
                whole.tabs.push(questions::Tab { title: "Size".into(), question: "Pick a size".into(), ..whole.tabs[0].clone() });
            }
            // (The same words, but for a space too many.)
            let mut half = QuestionSet { id: "q00000000007".into(), ..whole.clone() };
            half.tabs[0].question = whole.tabs[0].question.replacen(' ', "  ", 1);
            whole.current_tab = whole.tabs.len() - 1;
            let shows = whole.clone();
            a.looks = Arc::new(move |_: &str| Shown::Dialog(Box::new(shows.clone())));
            let half = to_answer(&a, half);
            if how == "it may not" {
                a.set_policy("ask-everything");
            }
            a.auto_answer(&half.id);
            until("the user's", || a.list().iter().any(|s| s.id == whole.id && s.state.decision == Decision::Escalated && s.state.phase == Phase::Open));
            a_moment();
            assert_eq!((a.list().len(), open_decisions(&a)), (1, 1), "{how}");
            assert_eq!(user.lock().unwrap().len(), usize::from(how != "the user is in it"), "{how}");
        }
    }

    /// The user's answer stops on its way in: the card stays, and says so and why wherever it is looked at, also once
    /// its dialog was read again.
    #[test]
    fn a_card_says_why_its_answer_stopped() {
        let (mut a, d, _, _) = recording(None);
        let mut set = perm(PERM);
        set.session = "tw-h4".into();
        set.detail.push_str("\n⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session");
        // (Its countdown is gone by now, as after every key there.)
        let shows = QuestionSet { detail: questions::steady(&set.detail), ..set.clone() };
        a.looks = Arc::new(move |_: &str| Shown::Dialog(Box::new(shows.clone())));
        a.upsert(set.clone());
        escalate_perm(&a, &set);
        let card = d.for_question(&set.id)[0].clone();
        assert!(d.get(&card).unwrap().again.is_none());
        let e = a.answer(&set.id, &ans0(), true).unwrap_err();
        assert_eq!(e.to_string(), "stopped at the prompt: the prompt on screen isn't this one; nothing pressed");
        for read_again in [false, true] {
            if read_again {
                a.refresh("tw-h4");
            }
            let now = a.get(&set.id).unwrap();
            assert_eq!((now.status.as_str(), now.error.as_deref()), ("failed", Some("the prompt: the prompt on screen isn't this one; nothing pressed")), "{read_again}");
            let c = d.list(None, false)["decisions"].as_array().unwrap().iter().find(|c| c["id"] == card.as_str()).cloned().unwrap();
            assert_eq!((c["state"].as_str(), c["again"]["why"].as_str()), (Some("open"), Some("Your answer to qfix perm didn't go in (the prompt on screen isn't this one; nothing pressed)")), "{read_again}: {c}");
        }
        assert_eq!(open_decisions(&a), 1);
    }

    /// A prompt too tall for its terminal shows more of its start once its countdown is gone: the card goes on, told once.
    #[test]
    fn a_tall_prompt_keeps_its_card_when_its_countdown_goes() {
        let (a, d, user, _) = recording(None);
        let lines = |from: usize| (from..=30).map(|i| format!("│ echo \"line {i} of the list\"")).collect::<Vec<_>>().join("\n");
        let count = "⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session";
        let counts = QuestionSet { id: "q-counts".into(), detail: format!("{}\n{count}", lines(5)), cut: true, ..perm(PERM) };
        let gone = QuestionSet { id: "q-gone".into(), detail: lines(3), ..counts.clone() };
        // (Not all of it can be read: theirs at once.)
        a.upsert(counts.clone());
        let (card, told) = (d.for_question(&counts.id)[0].clone(), user.lock().unwrap().len());
        a.upsert(gone.clone());
        assert_eq!((open_decisions(&a), d.for_question(&gone.id)[0].as_str(), user.lock().unwrap().len()), (1, card.as_str(), told));
        assert_eq!(a.get(&gone.id).unwrap().state.decision, Decision::Escalated);
        assert_eq!(a.past(&counts.id).unwrap().state.phase, Phase::Closed { why: CloseWhy::Replaced { by: gone.id.clone() } });
        // Another line in it: another prompt, and this one was answered in its terminal.
        a.upsert(QuestionSet { id: "q-other".into(), detail: lines(3).replace("line 30", "line 31"), ..gone.clone() });
        assert_eq!(a.past(&gone.id).unwrap().state.phase, Phase::Closed { why: CloseWhy::Unblocked });
    }

    const WARNED: &str = "Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal.";

    /// A prompt of a command too long for its terminal, of which only the end shows. `warns`: with Claude Code's warning.
    fn tall_prompt(first: &str, ends: &str, warns: bool) -> QuestionSet {
        use questions::countdown::tall;
        let line = |i: usize| if i == 1 { first.to_string() } else { format!("echo \"line {i} of the list\"") };
        let screen = tall(40, &line, ends);
        assert!(screen.contains(WARNED));
        let screen = if warns { screen } else { screen.replace(&format!("│ {WARNED}"), "This command requires approval") };
        let mut set = questions::build("t37", "app", false, &questions::parse_screen(&screen).unwrap(), None, "", "");
        let command = (1..=40).map(line).collect::<Vec<_>>().join("\n");
        questions::set_command(&mut set, crate::calls::Call { command, dir: "/tmp/shop".into(), ..Default::default() });
        set
    }

    /// The session's next prompt ends the same, and nothing else of it shows: another command all the same. Nothing that
    /// was said to the first one goes into it, the user's yes or the tower's own that comes late; it has a card of its
    /// own, by its own command, and is answered there.
    #[test]
    fn a_yes_to_one_command_never_goes_into_another_that_ends_the_same() {
        use questions::countdown::{DRAWN, tall};
        let of = tall_prompt;
        let counts = [("", ""), ("", DRAWN[0]), (DRAWN[0], ""), (DRAWN[0], DRAWN[0])];
        for ((was, is), warns, read_before, seen_working) in counts.into_iter().flat_map(|c| (0..8).map(move |i| (c, i & 1 > 0, i & 2 > 0, i & 4 > 0))) {
            let what = format!("{was:?}, then {is:?}; warned {warns}, read before {read_before}, seen working {seen_working}");
            let (one, two) = (of("node scripts/list.js", was, warns), of("node scripts/seed.js --all", is, warns));
            assert_eq!(one.id == two.id, was.is_empty() == is.is_empty(), "{what}");
            let next = |by_user: bool| {
                let (mut a, d, _, _) = recording(None);
                let (shows, asked) = (Arc::new(Mutex::new(one.clone())), Arc::new(Mutex::new(vec![])));
                let (s, k) = (shows.clone(), asked.clone());
                a.looks = Arc::new(move |_: &str| Shown::Dialog(Box::new(s.lock().unwrap().clone())));
                a.brain = Arc::new(move |t: &str| k.lock().unwrap().push(t.to_string()));
                a.upsert(one.clone());
                if by_user {
                    escalate_perm(&a, &one);
                }
                let card = d.for_question(&one.id).first().cloned();
                a.command_is(&one.id, Some(crate::command::Says { summary: "It lists the files.".into(), ..Default::default() }));
                // Answered in its terminal; the next one stands there.
                if seen_working {
                    a.seen("t37", &json!({ "address": "t37", "state": "live", "status": { "state": "working" } }), &SessionStatus::Working);
                }
                *shows.lock().unwrap() = two.clone();
                if read_before {
                    a.upsert(two.clone());
                }
                (a, d, asked, card)
            };
            let open = |a: &Asks| a.list().into_iter().find(|s| s.session == "t37").unwrap();
            let is_the_new_one = |s: &QuestionSet| {
                assert!(s.id != one.id && s.command == two.command && s.does.is_none() && s.recommendations.is_none(), "{what}: {s:?}");
                assert_eq!((&s.state.phase, s.state.decision), (&Phase::Open, Decision::Deciding), "{what}");
            };
            // The user's, on the first one's card.
            let (a, d, asked, card) = next(true);
            let card = card.unwrap();
            let e = a.answer(&one.id, &ans0(), true).unwrap_err().to_string();
            assert!(e.contains("the questions changed") || e.contains("already answered"), "{what}: {e}");
            if !read_before && seen_working {
                a.refresh("t37");
            }
            let now = open(&a);
            is_the_new_one(&now);
            until("the brain hears of it", || asked.lock().unwrap().iter().any(|t| t.contains(&now.id)));
            // Read again, also without its command, it is the same one; a third one is not.
            assert_eq!(a.upsert(two.clone()).id, now.id, "{what}");
            let lost = a.upsert(QuestionSet { command: String::new(), ..two.clone() });
            assert_eq!((&lost.id, &lost.command), (&now.id, &two.command), "{what}");
            escalate_perm(&a, &now);
            assert!(d.for_question(&now.id)[0] != card && !d.get(&card).unwrap().unanswered(), "{what}: a card of its own");
            // And a yes to this one is typed, also where only its session is named. (No terminal here: its card says so.)
            for target in ["t37", now.id.as_str()] {
                let e = a.answer(target, &ans0(), true).unwrap_err().to_string();
                let phase = a.get(&now.id).unwrap().state.phase;
                assert!(e.starts_with("stopped at the prompt") && matches!(phase, Phase::Failed { .. }), "{what}, {target}: {e}, {phase:?}");
            }
            let third = a.upsert(of("node scripts/sort.js", is, warns));
            assert!(third.id != now.id && third.id != one.id && third.state.decision == Decision::Deciding, "{what}");
            // The tower's own, on the first one: decided by then, or a word that comes late.
            let (a, ..) = next(false);
            let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "it only lists", "choice": 0 }] }]);
            let _ = a.recommend(&one.id, &recs, Some("auto"), "it only lists", false);
            if !warns && !read_before && !seen_working {
                until("it was tried", || a.get(&one.id).is_none());
            }
            a.refresh("t37");
            a_moment();
            is_the_new_one(&open(&a));
        }
        // It came while the keys waited for the terminal: not one goes in. (The screen is the same for both.)
        struct Keys(String, Vec<String>, usize);
        impl questions::Term for Keys {
            fn read(&mut self) -> String {
                // (So many looks after the number it still shows, or the next one's lines, which are the same.)
                if self.1.is_empty() || self.2 > 0 {
                    self.2 -= usize::from(!self.1.is_empty());
                    self.0.clone()
                } else {
                    String::new()
                }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.1.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
        }
        let (one, two) = (of("node scripts/list.js", "", false), of("node scripts/seed.js --all", "", false));
        let screen = tall(40, &|i| if i == 1 { "node scripts/seed.js --all".into() } else { format!("echo \"line {i} of the list\"") }, "").replace(&format!("│ {WARNED}"), "This command requires approval");
        let lost = |s: &QuestionSet| QuestionSet { command: String::new(), ..s.clone() };
        for (shows, waited_ms, typed) in [(&two, 600, false), (&lost(&two), 600, false), (&one, 600, true), (&two, 0, true)] {
            let (mut a, ..) = recording(None);
            let (s, looks) = (shows.clone(), Arc::new(AtomicU64::new(0)));
            let l = looks.clone();
            a.looks = Arc::new(move |_: &str| {
                l.fetch_add(1, Ordering::SeqCst);
                Shown::Dialog(Box::new(s.clone()))
            });
            let looked = std::cell::Cell::new(std::time::Instant::now() - std::time::Duration::from_millis(waited_ms));
            let open = || a.stands_still(&one, &looked);
            let mut term = Guarded { term: Keys(screen.clone(), vec![], 0), open: &open, went_on: &|| false, same_one: &|| false };
            let went = questions::drive(&mut term, &one, &ans0(), true);
            assert_eq!((went.is_ok(), term.term.1.len()), (typed, usize::from(typed)), "{waited_ms} ms: {went:?}");
            assert_eq!(looks.load(Ordering::SeqCst), u64::from(waited_ms > 0), "{waited_ms} ms");
        }
        // The number answered it, and a prompt with the same lines shows after that: no Enter goes in. The answer did when
        // that is another by its command, or its own is no open call any more.
        // (Another program's is told by its cursor.)
        for (what, is, shows, looks, keys, went) in [
            ("the next one", &one, &two, 99, vec!["1"], true),
            ("the next one, and which this was isn't known", &lost(&one), &two, 99, vec!["1"], true),
            ("the next one, not in the transcript yet", &one, &lost(&two), 99, vec!["1"], true),
            ("a slow screen", &one, &one, 5, vec!["1"], true),
            ("it wasn't taken", &one, &one, 99, vec!["1"], false),
            ("neither is known", &lost(&one), &lost(&two), 99, vec!["1"], false),
            ("Codex's", &one, &one, 1, vec!["1", "enter"], true),
            ("Codex's, the next one", &one, &two, 99, vec!["1"], true),
        ] {
            let (mut a, ..) = recording(None);
            let s = shows.clone();
            a.looks = Arc::new(move |_: &str| Shown::Dialog(Box::new(s.clone())));
            let screen = if what.starts_with("Codex") { screen.replace('❯', "›") } else { screen.clone() };
            let mut term = Guarded { term: Keys(screen, vec![], looks), open: &|| true, went_on: &|| a.next_shows(is), same_one: &|| false };
            let r = questions::drive(&mut term, is, &ans0(), true);
            assert_eq!((term.term.1, r.is_ok()), (keys.into_iter().map(String::from).collect(), went), "{what}: {r:?}");
        }
        let (mut a, ..) = recording(None);
        a.looks = Arc::new(|_: &str| Shown::Nothing);
        assert!(a.next_shows(&one), "its session asks nothing any more");
        a.looks = Arc::new(|_: &str| Shown::Unread("half drawn".into()));
        assert!(!a.next_shows(&one), "that says nothing");
        // Dismissed, one says nothing about the next one either.
        let (a, ..) = recording(None);
        a.upsert(one.clone());
        a.dismiss(&one.id).unwrap();
        a.upsert(one.clone());
        assert!(a.list().iter().all(|s| s.state.phase != Phase::Open));
        a.upsert(two.clone());
        assert!(a.list().iter().any(|s| s.command == two.command && s.state.phase == Phase::Open));
    }

    /// The word of the tower's brain on a prompt can come after the tower started anew, with that prompt over by then, and
    /// the session's next one can show the same lines. It is another all the same, with an id of its own: the word is
    /// about nothing that is open. So it stays over each start after that, and the first command, asked again, is the first.
    #[test]
    fn a_word_from_before_a_restart_is_for_no_other_prompt() {
        for over_by_then in [true, false] {
            let dir = tmp(&format!("late-word-{over_by_then}"));
            let path = dir.0.join("questions.json");
            let (one, two) = (tall_prompt("node scripts/list.js", "", false), tall_prompt("node scripts/seed.js --all", "", false));
            assert_eq!(one.id, two.id);
            {
                let (a, _) = stored(&path);
                a.upsert(one.clone());
                if over_by_then {
                    a.seen("t37", &json!({ "address": "t37", "state": "live", "status": { "state": "working" } }), &SessionStatus::Working);
                }
                assert_eq!(a.get(&one.id).is_none(), over_by_then);
            }
            // (Started twice: what the first one doesn't use, the second one still has.)
            for start in 0..2 {
                let (b, _, _) = started_in(&dir.0, &mut |_| Terminal::Live { created_ms: None, status: SessionStatus::Working, turn: None });
                if start == 0 {
                    b.publish();
                    b.save();
                    continue;
                }
                let now = b.upsert(two.clone());
                assert!(now.id != one.id && now.command == two.command, "{over_by_then}");
                let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "it only lists", "choice": 0 }] }]);
                assert!(b.recommend(&one.id, &recs, Some("auto"), "it only lists", false).is_err(), "{over_by_then}");
                assert_eq!(b.get(&now.id).map(|s| (s.state.decision, s.recommendations.is_none())), Some((Decision::Deciding, true)), "{over_by_then}");
                assert_eq!((b.upsert(two.clone()).id, b.upsert(one.clone()).id), (now.id, one.id.clone()), "{over_by_then}");
            }
        }
    }

    /// The command of a prompt was known and isn't found as the answer comes: the next prompt can stand there by then,
    /// before its session's transcript has it. It is looked for a moment longer. If it stays away, the answer isn't
    /// typed, and the prompt goes on by its lines alone, without what was said about the command: an answer to that goes in.
    #[test]
    fn a_prompt_whose_command_isnt_found_any_more_is_answered_once_more() {
        let lost = |s: &QuestionSet| QuestionSet { command: String::new(), ..s.clone() };
        for warns in [false, true] {
            let (one, two) = (tall_prompt("node scripts/list.js", "", warns), tall_prompt("node scripts/seed.js --all", "", warns));
            // What each look finds, the last one from then on.
            let at = |finds: Vec<QuestionSet>, by_user: bool| {
                let (mut a, d, _, _) = recording(None);
                let shows = Arc::new(Mutex::new(finds));
                let s = shows.clone();
                a.looks = Arc::new(move |_: &str| {
                    let mut s = s.lock().unwrap();
                    Shown::Dialog(Box::new(if s.len() > 1 { s.remove(0) } else { s[0].clone() }))
                });
                a.upsert(one.clone());
                if by_user {
                    escalate_perm(&a, &one);
                }
                a.command_is(&one.id, Some(crate::command::Says { summary: "It lists the files.".into(), ..Default::default() }));
                (a, d, shows)
            };
            let open = |a: &Asks| a.list().into_iter().find(|s| s.session == "t37").unwrap();
            let typed = |a: &Asks, id: &str| a.answer(id, &ans0(), true).unwrap_err().to_string().starts_with("stopped at the prompt");
            // It is there again at the next look: the same prompt.
            let (a, ..) = at(vec![lost(&one), one.clone()], true);
            assert!(typed(&a, &one.id) && open(&a).id == one.id);
            // Another one's by then.
            let (a, ..) = at(vec![lost(&two), two.clone()], true);
            assert!(!typed(&a, &one.id) && open(&a).id != one.id && open(&a).command == two.command && open(&a).does.is_none());
            // It stays away.
            let (a, d, shows) = at(vec![lost(&two)], true);
            let card = d.for_question(&one.id)[0].clone();
            let e = a.answer(&one.id, &ans0(), true).unwrap_err().to_string();
            assert!(e.contains("the questions changed"), "{e}");
            let now = open(&a);
            assert!(now.id != one.id && now.command.is_empty() && now.does.is_none() && now.recommendations.is_none(), "{now:?}");
            assert_eq!((now.state.decision, d.for_question(&now.id)), (Decision::Escalated, vec![card]), "the user's still, on their card");
            assert_eq!(a.upsert(lost(&two)).id, now.id, "read again");
            assert!(!typed(&a, &one.id), "the first one's yes, once more");
            assert!(typed(&a, &now.id));
            // Found after all: the same card, and no third command's.
            *shows.lock().unwrap() = vec![two.clone()];
            for _ in 0..2 {
                assert_eq!((a.upsert(two.clone()).id, open(&a).command), (now.id.clone(), two.command.clone()));
            }
            assert!(![&now.id, &one.id].contains(&&a.upsert(tall_prompt("node scripts/sort.js", "", warns)).id));
            // The tower's own yes to the first one.
            let (a, ..) = at(vec![lost(&two)], false);
            let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "it only lists", "choice": 0 }] }]);
            let _ = a.recommend(&one.id, &recs, Some("auto"), "it only lists", false);
            if !warns {
                // (Theirs at once, as one that can't be read whole; and then for what became of the yes.)
                until("it is the user's, and says why", || open(&a).state.decision == Decision::Escalated && open(&a).reason.contains("isn't known any more"));
                let now = open(&a);
                assert_eq!((&now.state.phase, now.id != one.id, now.does.is_none(), now.recommendations.is_none()), (&Phase::Open, true, true, true));
            }
        }
    }

    /// The key before an answer ends the countdown of its prompt, and one too tall for its terminal shows more of its
    /// start then. So does the next one, when the first went as that key waited for the terminal. The command says which
    /// it is. Where it isn't known, nothing is typed: the card has the new lines and says so, and the next press goes in.
    #[test]
    fn a_prompt_that_shows_more_by_now_gets_an_answer_only_by_its_command() {
        use questions::countdown::{DRAWN, tall};
        /// What shows and what is read of it, and the same once F12 went in; the keys that did. Whether that key came back in time.
        struct At(String, Shown0, Option<(String, Shown0)>, Vec<String>, bool);
        type Shown0 = Option<QuestionSet>;
        struct There(Arc<Mutex<At>>);
        impl questions::Term for There {
            fn read(&mut self) -> String {
                self.0.lock().unwrap().0.clone()
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                let mut at = self.0.lock().unwrap();
                at.3.extend(keys.iter().map(|k| k.to_string()));
                (at.0, at.1) = ("\u{23fa} Bash(Look at the results)\n".into(), None);
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
            fn free(&mut self) -> Result<()> {
                let mut at = self.0.lock().unwrap();
                at.3.push("f12".into());
                if let Some((screen, set)) = at.2.take() {
                    (at.0, at.1) = (screen, set);
                }
                if at.4 { Ok(()) } else { bail!("hc keys took longer than 60s") }
            }
        }
        let lost = |s: &QuestionSet| QuestionSet { command: String::new(), dir: String::new(), held: String::new(), ..s.clone() };
        // (Not one of Claude Code's own warning: that is never the tower's to answer.)
        let of = |first: &str, over: Option<usize>, ends: &str| {
            let line = |i: usize| match over {
                _ if i == 1 => first.to_string(),
                Some(n) if i <= n => format!("rm -rf build/{i}"),
                _ => format!("echo \"line {i} of the list\""),
            };
            let screen = tall(40, &line, ends).replace(&format!("│ {WARNED}"), "This command requires approval");
            let mut set = questions::build("t37", "app", false, &questions::parse_screen(&screen).unwrap(), None, "", "");
            let command = (1..=40).map(line).collect::<Vec<_>>().join("\n");
            questions::set_command(&mut set, crate::calls::Call { command, dir: "/tmp/shop".into(), ..Default::default() });
            (screen, set)
        };
        for ends in DRAWN {
            let (counts, one) = of("node scripts/list.js", None, ends);
            let (gone, taller) = of("node scripts/list.js", None, "");
            // The next one: another start, and what is new to see of it is another too.
            let over = (1..=40).find(|i| one.detail.contains(&format!("line {i} "))).unwrap() - 1;
            let (next, two) = of("node scripts/seed.js --all", Some(over), "");
            assert!(questions::redrawn(&lost(&one), &lost(&two)) && two.detail.contains("rm -rf build") && !one.detail.contains("rm -rf"), "{}", two.detail);
            let start = |set: &QuestionSet, then: (&String, &QuestionSet), by_user: bool| {
                let (mut a, d, user, _) = recording(None);
                let at = Arc::new(Mutex::new(At(counts.clone(), Some(set.clone()), Some((then.0.clone(), Some(then.1.clone()))), vec![], true)));
                let (s, k) = (at.clone(), at.clone());
                a.looks = Arc::new(move |_: &str| s.lock().unwrap().1.clone().map_or(Shown::Nothing, |s| Shown::Dialog(Box::new(s))));
                a.keys = Arc::new(move |_: &str| Box::new(There(k.clone())));
                a.upsert(set.clone());
                // (One whose command isn't known is theirs at once.)
                if by_user && !set.command.is_empty() {
                    escalate_perm(&a, set);
                }
                (a, d, user, at)
            };
            let open = |a: &Asks| a.list().into_iter().find(|s| s.session == "t37").unwrap();
            let keys = |at: &Arc<Mutex<At>>| at.lock().unwrap().3.join(" ");
            // Which command it is isn't known: refused once, whether it is the next one or only shows more. Its card goes on
            // with what shows, says so, and the next press goes in.
            for (what, then) in [("the next one", (&next, &lost(&two))), ("the same one", (&gone, &lost(&taller)))] {
                let set = lost(&one);
                let (a, d, user, at) = start(&set, then, true);
                let (card, told) = (d.for_question(&set.id)[0].clone(), user.lock().unwrap().len());
                let e = a.answer(&set.id, &ans0(), true).unwrap_err().to_string();
                assert!(e.starts_with("stopped at the prompt: more of its start shows now") && e.contains("press again"), "{what}: {e}");
                assert_eq!(keys(&at), "f12", "{what}");
                let now = open(&a);
                assert_eq!((&now.id, &now.detail, &now.state.phase, now.state.decision), (&then.1.id, &then.1.detail, &Phase::Open, Decision::Escalated), "{what}");
                assert_eq!((d.for_question(&now.id), open_decisions(&a), user.lock().unwrap().len()), (vec![card.clone()], 1, told), "{what}");
                let why = d.get(&card).unwrap().again.unwrap().why;
                assert!(why.starts_with("Your answer to app didn't go in (more of its start shows now") && why.contains("press again"), "{what}: {why}");
                // (Pressed on what it showed before: that isn't what shows.)
                assert!(a.answer(&set.id, &ans0(), true).unwrap_err().to_string().contains("the questions changed") && keys(&at) == "f12", "{what}");
                a.answer(&now.id, &ans0(), true).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(keys(&at), "f12 f12 1", "{what}");
            }
            // It is known: one press, also when the last look was a moment ago. For the next one that press is none.
            let (a, _, _, at) = start(&one, (&gone, &taller), true);
            a.answer(&one.id, &ans0(), true).unwrap();
            assert_eq!(keys(&at), "f12 1");
            for (what, then) in [("known", &two), ("not found yet", &lost(&two)), ("the same one's, not found", &lost(&taller))] {
                let screen = if what.starts_with("the same") { &gone } else { &next };
                for by_user in [true, false] {
                    let (a, d, _, at) = start(&one, (screen, then), by_user);
                    let card = d.for_question(&one.id).first().cloned();
                    if by_user {
                        let e = a.answer(&one.id, &ans0(), true).unwrap_err().to_string();
                        assert!(e.contains("more of its start shows now"), "{what}: {e}");
                    } else {
                        // The tower's own yes: nothing typed, and it isn't tried again.
                        let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "it only lists", "choice": 0 }] }]);
                        let _ = a.recommend(&one.id, &recs, Some("auto"), "it only lists", false);
                        until("it was tried", || a.get(&one.id).is_none());
                        a_moment();
                    }
                    assert_eq!(keys(&at), "f12", "{what}, {by_user}");
                    let now = open(&a);
                    assert_eq!((&now.command, now.does.is_none(), now.recommendations.is_none(), &now.state.phase), (&then.command, true, true, &Phase::Open), "{what}, {by_user}");
                    if then.command.is_empty() {
                        until("it is the user's", || open(&a).state.decision == Decision::Escalated);
                    } else {
                        // A prompt of its own, that nobody said anything about.
                        assert_eq!(now.state.decision, Decision::Deciding, "{what}, {by_user}");
                        assert!(card.is_none_or(|c| !d.for_question(&now.id).contains(&c) && d.get(&c).unwrap().closed_ms.is_some()), "{what}, {by_user}");
                    }
                    a_moment();
                    assert_eq!((keys(&at).as_str(), a.list().len()), ("f12", 1), "{what}, {by_user}");
                }
            }
            // And where it isn't known as the tower's yes comes, not even F12 goes in.
            let (a, d, _, at) = start(&one, (&gone, &taller), false);
            at.lock().unwrap().1 = Some(lost(&one));
            let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "why": "it only lists", "choice": 0 }] }]);
            let _ = a.recommend(&one.id, &recs, Some("auto"), "it only lists", false);
            until("it is the user's", || open(&a).state.decision == Decision::Escalated);
            a_moment();
            assert_eq!((keys(&at).as_str(), open(&a).state.phase, open_decisions(&a)), ("", Phase::Open, 1));
            assert_eq!(d.for_question(&open(&a).id).len(), 1);
            // That key didn't come back, and ended the countdown all the same: the user's, by the lines it has now, and once.
            let (a, d, _, at) = start(&one, (&gone, &taller), false);
            at.lock().unwrap().4 = false;
            let _ = a.recommend(&one.id, &recs, Some("auto"), "it only lists", false);
            until("it is the user's", || open(&a).state.decision == Decision::Escalated);
            a_moment();
            let now = open(&a);
            assert_eq!((keys(&at).as_str(), &now.id, &now.command, open_decisions(&a)), ("f12", &taller.id, &one.command, 1));
            assert!(now.reason.contains("answering it didn't work") && d.for_question(&now.id).len() == 1, "{}", now.reason);
            // What was suggested for it isn't for one that shows more, unless its command says that it is the same.
            for (was, is, kept) in [(lost(&one), lost(&taller), false), (one.clone(), taller.clone(), true), (one.clone(), lost(&taller), false)] {
                let (a, ..) = recording(None);
                let it: Vec<questions::TabRecs> = serde_json::from_value(recs.clone()).unwrap();
                a.upsert(QuestionSet { recommendations: Some(it), ..was });
                assert!(a.list()[0].recommendations.is_some());
                let now = a.upsert(is);
                assert_eq!((now.replaces.as_ref(), now.recommendations.is_some_and(|r| !r.is_empty())), (Some(&one.id), kept));
            }
            // The next one is short enough to show whole, and is the end of this one: not this one by its lines.
            let whole = QuestionSet { cut: false, detail: format!("Look at the results\n{}", questions::steady(&one.detail)), ..lost(&one) };
            assert!(questions::redrawn(&one, &whole), "{}", whole.detail);
            at.lock().unwrap().1 = Some(whole);
            let looked = std::cell::Cell::new(std::time::Instant::now() - 2 * LOOK_AGAIN);
            assert!(!a.stands_still(&one, &looked) && !a.is_still(&one));
        }
    }

    /// A dialog that can't be looked at is looked at again on the radar's next round, though its
    /// status hasn't changed: a new one gets its card then, and one that has its card keeps it.
    #[test]
    fn a_dialog_that_could_not_be_looked_at_is_looked_at_again() {
        let (mut a, _, user, _) = recording(None);
        let now = Arc::new(Mutex::new("no word"));
        let n = now.clone();
        a.looks = Arc::new(move |_: &str| match *n.lock().unwrap() {
            "no word" => Shown::Unknown(lost("8s")),
            "unreadable" => Shown::Unread(json!({ "address": "tw-h5", "state": "live", "status": { "state": "blocked" } })),
            _ => Shown::Dialog(Box::new(QuestionSet { exact: true, ..dialog_of("tw-h5") })),
        });
        let blocked = json!({ "address": "tw-h5", "state": "live", "status": { "state": "blocked", "msg": "asks" } });
        let look = |a: &Asks| {
            a.seen("tw-h5", &blocked, &SessionStatus::Blocked);
            until("it was looked at", || a.inner.lock().unwrap().reading.is_empty());
        };
        look(&a);
        assert!(a.list().is_empty() && a.look_due("tw-h5"), "a new one, and no word");
        *now.lock().unwrap() = "there";
        look(&a);
        assert!(a.list().len() == 1 && !a.look_due("tw-h5"));
        a.escalate(&a.list()[0].id.clone(), "yours to say");
        let card = a.shared.get().decisions[0]["id"].clone();
        *now.lock().unwrap() = "no word";
        a.refresh("tw-h5");
        assert_eq!((a.shared.get().decisions.len(), &a.shared.get().decisions[0]["id"], a.look_due("tw-h5")), (1, &card, true), "it stays");
        // Read again, and then not to be read: that card goes, and the next round looks for it.
        *now.lock().unwrap() = "there";
        look(&a);
        assert!(!a.look_due("tw-h5"));
        *now.lock().unwrap() = "unreadable";
        a.refresh("tw-h5");
        assert!(open_decisions(&a) == 0 && a.look_due("tw-h5"));
        *now.lock().unwrap() = "there";
        look(&a);
        assert!(a.list().len() == 1 && !a.look_due("tw-h5"));
        // Nothing waits there any more: no look is due.
        *now.lock().unwrap() = "no word";
        a.refresh("tw-h5");
        a.seen("tw-h5", &Value::Null, &SessionStatus::parse("working"));
        assert!(a.list().is_empty() && !a.look_due("tw-h5"));
        assert_eq!(user.lock().unwrap().len(), 1);
    }

    /// Answered by its id before its card had come: it isn't said. Taken back
    /// before the answer went in, its card is there, with answers that stay.
    #[test]
    fn an_answer_that_went_in_before_its_card_came_is_taken_back_to_a_card() {
        for (read_first, restarted) in [(true, false), (false, false), (false, true)] {
            let (mut a, d, user, _) = recording(None);
            a.clock = Clock::still();
            let says = reader(&mut a);
            let set = a.waiting("tw-c7", "yard", None, GATE, GATE_ASK, "", false).unwrap();
            let answer = [Answer { tab: 0, choice: json!({ "options": [], "other": "Blue." }), attachments: vec![] }];
            assert_eq!(a.reply_to(&a.get(&set.id).unwrap(), &answer, true, Some(at_work(4))).unwrap().state.phase, Phase::Queued);
            if read_first {
                says.send(Some(own_answers("the gate"))).unwrap();
                until("its answers are read", || a.get(&set.id).unwrap().coming.is_none());
                a_moment();
            }
            assert!(user.lock().unwrap().is_empty(), "it is answered");
            if restarted {
                over_and_restarted(&a, "tw-c7");
            }
            a.take_back(&set.id, &Word::Tap).unwrap();
            let shows = as_seen(&if read_first { own_answers("the gate") } else { crate::choices::generic() });
            assert_eq!(seen_cards(&d, &a), [shows.clone()]);
            let _ = says.send(Some(own_answers("the fence")));
            a.clock.forward(60_000);
            a_moment();
            assert_eq!(seen_cards(&d, &a), [shows]);
        }
    }

    /// The tower restarts before a card came: it is there at once, as it is,
    /// and said once. One the user saw keeps its answers and isn't said again.
    #[test]
    fn a_card_that_had_not_come_at_a_restart_comes_at_once() {
        // (A run that is over still waits for its reader: were that gone, its card would come, and be said, after all.)
        let mut readers = vec![];
        for came in [false, true] {
            let dir = tmp("comes");
            let path = dir.0.join("questions.json");
            let run = || {
                let (a, d, user, _) = recording(None);
                let mut a = a.stored_at(path.clone());
                a.clock = Clock::still();
                let says = reader(&mut a);
                (a, d, user, says)
            };
            let shown = as_seen(&if came { own_answers("the gate") } else { crate::choices::generic() });
            {
                let (a, d, user, says) = run();
                a.waiting("tw-c4", "yard", Some(1), GATE, GATE_ASK, "", false).unwrap();
                if came {
                    says.send(Some(own_answers("the gate"))).unwrap();
                    until("its card", || seen_cards(&d, &a) == [shown.clone()]);
                    until("it is said", || user.lock().unwrap().len() == 1);
                }
                readers.push(says);
            }
            for told in [usize::from(!came), 0] {
                let (a, d, user, says) = run();
                let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("done"), turn: None };
                a.restore_from(Saved::load(&path), &mut look, &|_| false, crate::history::now_ms());
                assert_eq!((seen_cards(&d, &a), user.lock().unwrap().len()), (vec![shown.clone()], told));
                d.told_all();
                // Its turn is looked at once more, and there are answers of its own now.
                a.waiting("tw-c4", "yard", Some(1), GATE, GATE_ASK, "", false);
                let _ = says.send(Some(own_answers("the fence")));
                a.clock.forward(60_000);
                a_moment();
                assert_eq!((seen_cards(&d, &a), user.lock().unwrap().len()), (vec![shown.clone()], told));
            }
        }
    }

    /// The tower restarts while it is to answer a question, or in the second it
    /// types the answer: the session still asks, so it goes to the user. Not
    /// when the answer went in and only the note of it is missing: the session
    /// has taken a turn since. (A card that is the user's already stays.)
    #[test]
    fn a_question_the_tower_was_answering_at_a_restart_goes_to_the_user() {
        let cases = [("open", "auto", 4, true), ("answering", "auto", 4, true), ("answering", "auto", 5, false), ("open", "auto", 5, false), ("open", "escalate", 5, true)];
        for (status, decision, turn, asks) in cases {
            let theirs = decision == "escalate";
            let dir = tmp("typing");
            let path = dir.0.join("questions.json");
            let set = QuestionSet { created_ms: Some(1), status: status.into(), decision: Some(decision.into()), ..text_q("tw-c12", "yard") };
            let turns = HashMap::from([("tw-c12".to_string(), Looked { created_ms: Some(1), turn: 4, at_ms: crate::history::now_ms() })]);
            Saved { sets: vec![SavedSet::of(&set)], turns, ready_checked: true, ..Default::default() }.write(&path).unwrap();
            let (a, _, user, _) = recording(None);
            let mut a = a.stored_at(path.clone());
            a.clock = Clock::still();
            let mut look = |_: &str| Terminal::Live { created_ms: Some(1), status: SessionStatus::parse("done"), turn: Some(turn) };
            a.restore_from(Saved::load(&path), &mut look, &|_| false, crate::history::now_ms());
            assert_eq!((open_decisions(&a), a.list().len()), (usize::from(theirs), usize::from(asks)), "{status}, {decision}, turn {turn}: a moment for the session to go on");
            a.clock.forward(5_000);
            if asks {
                until("it is the user's", || open_decisions(&a) == 1);
                until("it is said", || theirs || user.lock().unwrap().len() == 1);
            }
            a_moment();
            // (One that was the user's was told before the restart.)
            assert_eq!((open_decisions(&a), user.lock().unwrap().len()), (usize::from(asks), usize::from(asks && !theirs)), "{status}, {decision}, turn {turn}");
        }
    }

    /// A session asks the same at the end of its next turn: its card keeps the
    /// answers the user saw, without going away; one still to come waits no
    /// longer for that. Asked something else, it has the other thing's answers.
    #[test]
    fn asking_the_same_again_leaves_the_answers_on_its_card() {
        let again = "Still open: please confirm how I paint the gate.";
        let (mut a, d, user, _) = recording(None);
        a.clock = Clock::still();
        let says = reader(&mut a);
        a.waiting("tw-c5", "yard", None, GATE_ASK, GATE_ASK, "", false).unwrap();
        says.send(Some(own_answers("the gate"))).unwrap();
        until("its card", || !seen_cards(&d, &a).is_empty());
        let id = a.shared.get().decisions[0]["id"].clone();
        let two = a.waiting("tw-c5", "yard", None, again, again, "", false).unwrap();
        assert_eq!(seen_cards(&d, &a), [as_seen(&own_answers("the gate"))], "it stays there");
        let _ = says.send(Some(own_answers("the wall")));
        a.clock.forward(60_000);
        a_moment();
        assert_eq!((seen_cards(&d, &a), &a.shared.get().decisions[0]["id"]), (vec![as_seen(&own_answers("the gate"))], &id));
        assert_eq!((d.get(id.as_str().unwrap()).unwrap().question_id, user.lock().unwrap().len()), (Some(two.id), 1), "an answer goes to the turn's end that is there now");
        // The session works on with nobody's answer, and asks it again: the same card, with those answers.
        goes_on(&a, "tw-c5");
        assert_eq!(open_decisions(&a), 0);
        a.waiting("tw-c5", "yard", None, GATE_ASK, GATE_ASK, "", false).unwrap();
        assert_eq!((seen_cards(&d, &a), &a.shared.get().decisions[0]["id"]), (vec![as_seen(&own_answers("the gate"))], &id));
        assert_eq!(user.lock().unwrap().len(), 1);
        // Another thing.
        let fence = "Please confirm how I paint the fence.";
        a.waiting("tw-c5", "yard", None, fence, fence, "", false).unwrap();
        assert_eq!(open_decisions(&a), 0, "the gate is over, the fence is to come");
        // And the gate again in its place; not on another session's card that asks it in the same words.
        a.waiting("tw-c5", "yard", None, again, again, "", false).unwrap();
        assert_eq!((seen_cards(&d, &a), &a.shared.get().decisions[0]["id"]), (vec![as_seen(&own_answers("the gate"))], &id));
        a.waiting("tw-c8", "barn", None, GATE_ASK, GATE_ASK, "", false).unwrap();
        assert_eq!(open_decisions(&a), 1, "that one is to come");

        // Every five seconds the same, and nothing to read: it comes after fifteen.
        let (mut a, d, user, _) = recording(None);
        a.clock = Clock::still();
        let _says = reader(&mut a);
        for (n, words) in [GATE_ASK, again, "Waiting for you: please confirm how I paint the gate."].into_iter().enumerate() {
            a.waiting("tw-c6", "yard", None, words, words, "", false).unwrap();
            assert_eq!(open_decisions(&a), 0, "{n}");
            a.clock.forward(5_000);
        }
        until("its card", || seen_cards(&d, &a) == [as_seen(&crate::choices::generic())]);
        until("it is said", || user.lock().unwrap().len() == 1);
    }

    /// A turn that ends waiting for the user is a card with buttons: two or
    /// three of its own, read from what the session said, the tower's pick
    /// first; each is an option of its decision (the phone's buttons) and
    /// sends its instruction. A vague wait has the generic ones ("Go ahead",
    /// "Not yet"); a question the brain reads has the brain's answers.
    #[test]
    fn a_card_that_waits_for_the_user_has_buttons_to_answer_it() {
        let (mut a, d, _user, _record) = recording(None);
        let message = "Production confirms the number: 22 offers. Both commits (1a235c3a, 8d2d649d) are still local on isa/eyzflow, waiting for your call on a push and PR.";
        let request = "Both commits are still local on isa/eyzflow, waiting for your call on a push and PR.";
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        a.choices = Some(Arc::new(move |name: &str, msg: &str, req: &str| -> Result<Vec<questions::Rec>> {
            seen.lock().unwrap().push(format!("{name} | {} | {req}", msg.contains("22 offers")));
            if !req.contains("push") {
                bail!("nothing specific");
            }
            Ok(vec![
                questions::Rec { label: "Push and open the PR into dev".into(), why: "production confirmed the count".into(), choice: json!({ "other": "Push both commits and open a PR into dev." }), ..Default::default() },
                questions::Rec { label: "Push, no PR yet".into(), why: String::new(), choice: json!({ "other": "Push both commits, but don't open a PR yet." }), ..Default::default() },
                questions::Rec { label: "Not yet".into(), why: String::new(), choice: json!({ "other": "Not yet: keep them local and wait for me." }), ..Default::default() },
            ])
        }));
        let set = a.waiting("tw-b1", "eyzflow", None, message, request, "", true).unwrap();
        until("its card", || !d.for_question(&set.id).is_empty());
        assert_eq!(asked.lock().unwrap().as_slice(), [format!("eyzflow | true | {request}")]);
        // Its decision offers them, the tower's pick first: the phone shows the same.
        let id = d.for_question(&set.id)[0].clone();
        let opts = d.get(&id).unwrap().options;
        assert_eq!(opts.iter().map(|o| (o.label.as_str(), o.pick)).collect::<Vec<_>>(), [("Push and open the PR into dev", true), ("Push, no PR yet", false), ("Not yet", false)]);
        assert_eq!(opts[0].why, "production confirmed the count");
        // A tap sends its instruction (the reply typed into the session).
        let answers: Vec<questions::Answer> = serde_json::from_value(opts[0].answers.clone()).unwrap();
        assert_eq!(questions::compose_reply(&a.get(&set.id).unwrap(), &answers).unwrap(), "Push both commits and open a PR into dev.");

        // A vague wait: nothing specific is read, and the generic ones send plain words.
        let vague = a.waiting("tw-b2", "api", None, "Done on my side.", "Waits for you.", "", true).unwrap();
        until("its card", || !d.for_question(&vague.id).is_empty());
        let recs = a.get(&vague.id).unwrap().recommendations.unwrap()[0].options.clone();
        assert!(crate::choices::is_generic(&recs));
        let did = d.get(&d.for_question(&vague.id)[0]).unwrap().options;
        assert_eq!(did.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Go ahead", "Not yet"]);
        let go: Vec<questions::Answer> = serde_json::from_value(did[0].answers.clone()).unwrap();
        assert_eq!(questions::compose_reply(&a.get(&vague.id).unwrap(), &go).unwrap(), "Go ahead with what you proposed.");

        // A question after a turn the user typed: buttons too (generic here: the fake reads only pushes).
        let typed = a.asked_after(text_q("tw-b3", "web"), true);
        until("its card", || !d.for_question(&typed.id).is_empty());
        assert!(a.get(&typed.id).unwrap().recommendations.is_some_and(|r| !r[0].options.is_empty()));
        // A question the brain still reads (it recommends its own): no buttons from here.
        let read = a.asked_after(text_q("tw-b4", "docs"), false);
        assert!(a.get(&read.id).unwrap().recommendations.is_none());
    }

    /// The user replies in the terminal to the question a session asked at
    /// the end of its turn: the card and its decision close as answered, with
    /// the user's words, whether the hook or the radar is first; a reply the
    /// tower held is not sent; and when the tower gave the session its next
    /// prompt, nobody answered it there.
    #[test]
    fn a_question_answered_by_a_prompt_in_the_terminal_closes_with_the_users_words() {
        let (a, d, user, record) = recording(None);
        // The hook first: the card is still up.
        let q1 = a.asked_after(text_q("tw-q1", "web"), true);
        assert_eq!(open_decisions(&a), 1, "a turn the user typed there: their card at once");
        let id1 = d.for_question(&q1.id)[0].clone();
        assert!(a.typed_there("tw-q1", "Wait, I'll review it first", crate::history::now_ms()));
        assert!(a.list().is_empty() && open_decisions(&a) == 0);
        assert_eq!(d.get(&id1).unwrap().state, crate::decisions::State::Answered);
        let line = lines(&record, 1);
        assert!(line[0].text.ends_with("-> Answered in web: Wait, I'll review it first"), "{}", line[0].text);
        assert_eq!(d.get(&id1).unwrap().answer, "in its terminal: Wait, I'll review it first");

        // The radar first (the session works): the card waits for the hook to
        // say whose prompt that was; the user's words, a moment after, close it.
        let q2 = a.asked_after(text_q("tw-q2", "api"), false);
        a.escalate(&q2.id, "the user decides");
        assert_eq!(user.lock().unwrap().len(), 1);
        a.seen("tw-q2", &Value::Null, &SessionStatus::parse("working"));
        assert_eq!(open_decisions(&a), 1, "not answered until the hook says whose prompt it was");
        assert!(a.typed_there("tw-q2", "yes, open it", crate::history::now_ms()));
        assert_eq!(open_decisions(&a), 0, "the user's words: answered");
        let line = lines(&record, 2);
        assert!(line[1].text.ends_with("-> Answered in api: yes, open it"), "{}", line[1].text);

        // The tower typed the next prompt (the queue): not the user's answer. The
        // question stays theirs, and so does its decision; no line says it was answered.
        let q3 = a.asked_after(text_q("tw-q3", "docs"), false);
        a.escalate(&q3.id, "the user decides");
        a.seen("tw-q3", &Value::Null, &SessionStatus::parse("working"));
        a.typed_by_tower("tw-q3", None);
        std::thread::sleep(std::time::Duration::from_millis(1_800));
        assert!(a.get(&q3.id).is_some() && open_decisions(&a) == 1, "still open");
        assert_eq!(lines(&record, 3).len(), 2, "nothing says the user answered it");
        assert_eq!(user.lock().unwrap().len(), 2, "two said as they appeared, nothing since");
        assert!(!a.typed_there("tw-q9", "build the docs site", crate::history::now_ms()), "no question open: new work, not an answer");

        // The session works again and no hook ever says on whose prompt (an
        // agent with none): a moment later it was answered in its terminal, as before.
        let q4 = a.asked_after(text_q("tw-q4", "sdk"), false);
        a.escalate(&q4.id, "the user decides");
        a.seen("tw-q4", &Value::Null, &SessionStatus::parse("working"));
        assert!(a.get(&q4.id).is_some());
        std::thread::sleep(std::time::Duration::from_millis(1_800));
        assert!(a.get(&q4.id).is_none(), "over once no word came");
        let line = lines(&record, 3);
        assert!(line[2].text.ends_with("-> Answered in its terminal"), "{}", line[2].text);
    }

    /// A message from another session (or anything the tower typed) that
    /// arrives after a question at the end of a turn leaves that question,
    /// and its decision, open: the session works on it, but nobody answered.
    /// Only the user's own words (on the card, or typed in its terminal)
    /// answer it.
    #[test]
    fn a_message_from_another_session_leaves_the_users_question_open() {
        let (a, d, user, record) = recording(None);
        let q = a.asked_after(text_q("tw-pm1", "web"), false);
        a.escalate(&q.id, "the user decides");
        let id = d.for_question(&q.id)[0].clone();
        assert_eq!(open_decisions(&a), 1);
        // The send queue types a peer message in (written down first, as `Herdr::send` does).
        let typed = super::super::typed::note("tw-pm1", "From Shop › api (t6): the schema changed, see api/CHANGES.md", "queue");
        super::super::typed::done(typed, true);
        // 0.3 s later the radar sees the session working; its hook comes after.
        std::thread::sleep(std::time::Duration::from_millis(300));
        a.seen("tw-pm1", &json!({ "turn": 4 }), &SessionStatus::Working);
        assert!(a.get(&q.id).is_some(), "the question stays the user's");
        assert_eq!(d.get(&id).map(|x| x.state), Some(crate::decisions::State::Open), "and so does its decision");
        a.typed_by_tower("tw-pm1", Some(4));
        for _ in 0..3 {
            a.seen("tw-pm1", &json!({ "turn": 4 }), &SessionStatus::Working);
        }
        std::thread::sleep(std::time::Duration::from_millis(1_800));
        assert!(a.get(&q.id).is_some() && open_decisions(&a) == 1, "still open once the moment for the hook is over");
        // Its turn on the message ends without asking again: the question still waits for the user.
        a.seen("tw-pm1", &json!({ "turn": 5 }), &SessionStatus::Done);
        assert!(a.get(&q.id).is_some());
        assert!(lines(&record, 1).is_empty(), "nothing says it was answered");
        // The user answers it in the terminal: now it is answered, with their words.
        a.seen("tw-pm1", &json!({ "turn": 5 }), &SessionStatus::Working);
        assert!(a.typed_there("tw-pm1", "open the PR", crate::history::now_ms()));
        assert_eq!(d.get(&id).map(|x| x.state), Some(crate::decisions::State::Answered));
        let line = lines(&record, 1);
        assert!(line[0].text.ends_with("-> Answered in web: open the PR"), "{}", line[0].text);

        // Hook first: a session's message that came in some other way (another
        // terminal's `hc send`), then the radar: open as well.
        let q2 = a.asked_after(text_q("tw-pm2", "api"), false);
        a.escalate(&q2.id, "the user decides");
        a.typed_by_tower("tw-pm2", Some(9));
        a.seen("tw-pm2", &json!({ "turn": 9 }), &SessionStatus::Working);
        std::thread::sleep(std::time::Duration::from_millis(1_800));
        assert!(a.get(&q2.id).is_some(), "another terminal's prompt is no answer either");
        // A word about an earlier stretch of work says nothing about this one.
        let q3 = a.asked_after(text_q("tw-pm3", "docs"), false);
        a.escalate(&q3.id, "the user decides");
        a.typed_by_tower("tw-pm3", Some(2));
        a.seen("tw-pm3", &json!({ "turn": 3 }), &SessionStatus::Working);
        std::thread::sleep(std::time::Duration::from_millis(1_800));
        assert!(a.get(&q3.id).is_none(), "the turn it worked on before isn't this one: answered in its terminal");
        // An answer the user gave on the card goes in as the session's next prompt: over, as before.
        let q4 = a.asked_after(text_q("tw-pm4", "sdk"), false);
        a.escalate(&q4.id, "the user decides");
        {
            let mut i = a.inner.lock().unwrap_or_else(|e| e.into_inner());
            let s = i.sets.iter_mut().find(|s| s.id == q4.id).unwrap();
            card::apply(s, &Ev::Reply { queued: false }).unwrap();
        }
        a.seen("tw-pm4", &json!({ "turn": 1 }), &SessionStatus::Working);
        assert!(a.get(&q4.id).is_none(), "its own reply: over at once");
        assert!(!user.lock().unwrap().is_empty(), "the question was put to the user, once");
    }

    /// The user answered on the card while the session was busy (the reply
    /// waits for its turn to end), then typed their answer in the terminal:
    /// the held reply is never typed, and the record says so.
    #[test]
    fn a_reply_the_tower_held_is_not_sent_once_the_user_answers_in_the_terminal() {
        let (a, _d, user, record) = recording(None);
        let r = Reply { set: "q1".into(), text: "Yes, open the PR.".into(), at_ms: 1_000, turn: Some(4), last: SessionStatus::Blocked, created_ms: None, name: "web".into(), asked: String::new(), own: false, card: None, request: None };
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("tw-r1".into(), r);
        assert!(a.typed_there("tw-r1", "no, wait", crate::history::now_ms()));
        assert!(a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.is_empty());
        assert_eq!(a.due_reply("tw-r1", &SessionStatus::parse("idle"), Some(5), None, None, 2_000), None, "nothing left to type");
        let line = lines(&record, 1);
        assert_eq!((line[0].kind.as_str(), line[0].status.as_deref()), ("queue", Some("not-sent")));
        assert!(line[0].text.starts_with("Not sent: you answered it in the terminal") && line[0].text.contains("Yes, open the PR."), "{}", line[0].text);
        assert!(user.lock().unwrap().is_empty(), "never said");
    }

    /// Words typed in the terminal about something else (a link to keep in
    /// mind) are no answer: the reply the user gave on the card still goes.
    #[test]
    fn words_about_something_else_leave_the_held_reply_to_go() {
        let (a, _d, _user, record) = recording(None);
        let r = Reply { set: "q1".into(), text: "Yes, open the release PR.".into(), at_ms: 1_000, turn: Some(4), last: SessionStatus::Blocked, created_ms: None, name: "shop".into(), asked: String::new(), own: false, card: None, request: None };
        a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("tw-r2".into(), r);
        assert!(!a.typed_there("tw-r2", "https://claude.ai/artifact/X keep in mind to update this artifact", crate::history::now_ms()), "new work, not an answer");
        assert!(a.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.contains_key("tw-r2"), "the card's answer still waits");
        assert!(record.lock().unwrap().is_empty(), "nothing said to be not sent");
        // A check that fails keeps it too.
        let (mut b, _d, _user, _record) = recording(None);
        b.covers = Arc::new(|_: &str, _: &str, _: &str| Err(anyhow::anyhow!("claude: timed out")));
        let r = Reply { set: "q2".into(), text: "Yes, open the release PR.".into(), at_ms: 1_000, turn: Some(4), last: SessionStatus::Blocked, created_ms: None, name: "shop".into(), asked: String::new(), own: false, card: None, request: None };
        b.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("tw-r3".into(), r);
        assert!(!b.typed_there("tw-r3", "yes do it", crate::history::now_ms()));
        assert!(b.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.contains_key("tw-r3"));
        // The very words of the reply need no model.
        let (mut c, _d, _user, _record) = recording(None);
        c.covers = Arc::new(|_: &str, _: &str, _: &str| Err(anyhow::anyhow!("not asked")));
        let r = Reply { set: "q3".into(), text: "Yes, open the release PR.".into(), at_ms: 1_000, turn: Some(4), last: SessionStatus::Blocked, created_ms: None, name: "shop".into(), asked: String::new(), own: false, card: None, request: None };
        c.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.insert("tw-r4".into(), r);
        assert!(c.typed_there("tw-r4", "yes, open the release PR.", crate::history::now_ms()));
        assert!(!c.inner.lock().unwrap_or_else(|e| e.into_inner()).replies.contains_key("tw-r4"));
    }

    /// The question at the end of a turn the user typed in its terminal is
    /// theirs as it is: a card, no note to the brain, nothing said.
    #[test]
    fn a_question_after_a_turn_the_user_typed_goes_to_them_quietly() {
        let (a, brain) = asks();
        let d = super::super::decisions::Decisions::telling(a.shared.clone(), || crate::tell::Level::Decisions);
        let a = a.with_decisions(d.clone());
        let user = Arc::new(Mutex::new(Vec::<String>::new()));
        let u = user.clone();
        a.set_notify(move |addr, text| u.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{addr}: {text}")));
        let q = a.asked_after(text_q("tw-o1", "web"), true);
        assert_eq!((q.decision.as_deref(), q.reason.as_str()), (Some("escalate"), questions::TYPED_THERE));
        assert_eq!(open_decisions(&a), 1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(brain.lock().unwrap().is_empty(), "the brain is not asked to answer it");
        assert!(user.lock().unwrap().is_empty(), "nothing said");
        // A wait at the end of such a turn: its card, not said either.
        let msg = "PR #12 is open. You need to merge it; I'll wait.";
        a.waiting_in(None, "tw-o2", "api", None, msg, &questions::waits_for_user(msg).unwrap(), "", false, true).unwrap();
        assert_eq!(open_decisions(&a), 2);
        assert!(user.lock().unwrap().is_empty());
        // Another session's own question still goes through the brain.
        a.asked_after(text_q("tw-o3", "docs"), false);
        assert_eq!(told(&brain, 1).len(), 1);
    }

    /// A prompt's buttons say what they do: one that answers more than this once has the dialog's own
    /// words, whatever a tower wrote for it, and is never the tower's pick. So on the card's set (the
    /// Mac) and on its decision (the phone), also for a card kept over a restart: each button is
    /// pressed, and its key is the one its label names.
    #[test]
    fn a_prompts_button_says_what_its_key_does() {
        struct Keys(String, Vec<String>);
        impl questions::Term for Keys {
            fn read(&mut self) -> String {
                if self.1.is_empty() { self.0.clone() } else { String::new() }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.1.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, text: &str) -> Result<()> {
                self.1.push(text.to_string());
                Ok(())
            }
        }
        let set = || {
            let mut s = perm(PERM);
            (s.created_ms, s.at_ms) = (Some(1), crate::history::now_ms());
            s
        };
        let own: Vec<String> = set().tabs[0].options.iter().map(|o| o.label.clone()).collect();
        let (lasting, auto_mode) = (own[1].as_str(), own[2].as_str());
        assert!(lasting.contains("always allow access") && auto_mode.contains("auto mode"), "{own:?}");
        let r = |label: &str, choice: Value| json!({ "label": label, "why": "It only runs the tests.", "choice": choice });
        // What a tower recommended; the buttons that come of it, the pick first (none: the dialog's own, no pick).
        let cases: Vec<(Vec<Value>, Vec<&str>)> = vec![
            (vec![r("Allow the tests", json!(1)), r("Not now", json!(3))], vec!["Yes", lasting, "Not now"]),
            (vec![r("Allow the tests", json!({ "option": 2 })), r("Run them once", json!(0)), r("Not now", json!(3))], vec!["Run them once", auto_mode, "Not now"]),
            (vec![r("Run them", json!(1)), r("Run all", json!({ "options": [2] })), r("Not now", json!(3))], vec!["Yes", lasting, "Not now"]),
            (vec![r("Run them once", json!(0)), r("Allow the tests", json!(1))], vec!["Run them once", lasting]),
            (vec![r("Not now", json!(3)), r("Allow the tests", json!(1))], vec!["Not now", lasting]),
        ];
        for (recs, want) in cases {
            for restarted in [false, true] {
                let what = format!("{recs:?}, restarted: {restarted}");
                let dir = tmp("says");
                let path = dir.0.join("questions.json");
                let run = || {
                    let (a, _) = asks();
                    let d = super::super::decisions::Decisions::at(a.shared.clone(), dir.0.join("decisions.json"));
                    (a.stored_at(path.clone()).with_decisions(d.clone()), d)
                };
                let (mut a, mut d) = run();
                let set = set();
                a.upsert(set.clone());
                a.recommend(&set.id, &json!([{ "tab": 0, "options": recs }]), Some("escalate"), "it is the user's", false).unwrap();
                if restarted {
                    // As an older tower kept it: the labels a tower wrote, its pick first.
                    let mut kept = Saved::load(&path);
                    let old: Vec<questions::Rec> = serde_json::from_value(json!(recs)).unwrap();
                    kept.sets[0].set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: old.clone() }]);
                    drop((a, d));
                    let mut book = crate::decisions::Book::load(&dir.0.join("decisions.json"));
                    let opt = |r: questions::Rec| crate::decisions::Opt { label: r.label, answers: json!([{ "tab": 0, "choice": r.choice }]), ..Default::default() };
                    book.open[0].options = old.into_iter().map(opt).collect();
                    book.save(&dir.0.join("decisions.json")).unwrap();
                    (a, d) = run();
                    a.restore_from(kept, &mut |_: &str| Terminal::Unknown, &|_| false, crate::history::now_ms());
                }
                let now = a.get(&set.id).unwrap();
                let card = d.get(&d.for_question(&set.id)[0]).unwrap();
                let mac: Vec<(String, Value)> = now.recommendations.unwrap()[0].options.iter().map(|o| (o.label.clone(), o.choice.clone())).collect();
                let phone: Vec<(String, Value)> = card.options.iter().map(|o| (o.label.clone(), o.answers[0]["choice"].clone())).collect();
                assert_eq!(mac, phone, "{what}");
                assert_eq!(mac.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(), want, "{what}");
                assert!(card.options[0].pick, "{what}");
                let open = a.list();
                for (n, (label, _)) in phone.iter().enumerate() {
                    let taken = crate::decisions::takers(&card, &json!({ "choice": n, "label": label }), &open);
                    assert_eq!(taken.unwrap().0.len(), 1, "{what}: the phone's press on {n} is taken");
                }
                for (label, choice) in mac {
                    let mut term = Keys(fixture("claude-permission.txt"), vec![]);
                    questions::drive(&mut term, &set, &[Answer { tab: 0, choice, attachments: vec![] }], true).unwrap();
                    let does = set.tabs[0].options.iter().find(|o| term.1 == [o.key.clone()]).unwrap();
                    let once = ["Yes", "No"].contains(&does.label.as_str());
                    assert!(once || does.label == label, "{what}: \"{label}\" does \"{}\"", does.label);
                }
            }
        }
        // No plain yes to put in its place: nothing is suggested, and an "auto" isn't followed.
        let plan = || {
            let s = questions::parse_screen(&fixture("claude-plan.txt")).unwrap();
            questions::build("t38", "qfix plan", false, &s, None, "approve plan", "")
        };
        let mut only = perm(PERM);
        only.tabs[0].options.remove(0);
        // (A long one goes on in the line below it: the button has all of it.)
        (only.tabs[0].options[0].label, only.tabs[0].options[0].description) = ("Yes, and always allow access to".into(), "/work/shop/menu from this project".into());
        for (set, label, choice) in [(only, "Allow the tests", 0)] {
            for said in ["escalate", "auto"] {
                let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
                a.upsert(set.clone());
                a.recommend(&set.id, &json!([{ "tab": 0, "options": [r(label, json!(choice))] }]), Some(said), "it is fine", false).unwrap();
                let card = d.get(&d.for_question(&set.id)[0]).unwrap();
                let own: Vec<String> = set.tabs[0].options.iter().map(|o| format!("{} {}", o.label, o.description).trim().to_string()).collect();
                assert_eq!(own[0], "Yes, and always allow access to /work/shop/menu from this project");
                assert_eq!(card.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), own, "{label}, {said}");
                assert!(card.options.iter().all(|o| !o.pick) && a.get(&set.id).unwrap().state.decision == card::Decision::Escalated, "{label}, {said}");
            }
        }
        // A plan's own no only waits for words: it says so, whether or not the tower is for it, and what the
        // tower would ask for is its reason. The key that approves, below it in the terminal, isn't on it.
        let no = "Tell Claude what to change";
        for (label, why, reason) in [
            ("Ask for a shorter plan", "", "Ask for a shorter plan"),
            ("Ask for a shorter plan", "it has nine steps", "Ask for a shorter plan: it has nine steps"),
            (no, "it has nine steps", "it has nine steps"),
        ] {
            for said in ["escalate", "auto"] {
                let (a, d, _) = deciding(|| crate::tell::Level::Decisions);
                let set = plan();
                a.upsert(set.clone());
                let advice = json!({ "label": label, "why": why, "choice": 2 });
                a.recommend(&set.id, &json!([{ "tab": 0, "options": [advice] }]), Some(said), "it is long", false).unwrap();
                let card = d.get(&d.for_question(&set.id)[0]).unwrap();
                assert_eq!(card.options.iter().map(|o| (o.label.as_str(), o.why.as_str(), o.pick)).collect::<Vec<_>>(), [(no, reason, true)], "{said}");
                assert_eq!(a.get(&set.id).unwrap().state.decision, card::Decision::Escalated, "{said}");
            }
        }
        let set = plan();
        assert_eq!(questions::own_button(&set, &set.tabs[0], 2), (no.to_string(), String::new()));
        let shown = crate::decisions::options_of(&set);
        assert_eq!((shown[2].label.as_str(), shown[2].why.as_str()), (no, ""));
    }

    /// The driver presses nothing once the set it answers is over (the
    /// user answered the dialog in its terminal as the keys went in).
    #[test]
    fn nothing_is_typed_into_a_dialog_that_is_gone() {
        struct Fake {
            screen: String,
            keys: Vec<String>,
        }
        impl questions::Term for Fake {
            fn read(&mut self) -> String {
                if self.keys.is_empty() { self.screen.clone() } else { String::new() }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.keys.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, text: &str) -> Result<()> {
                self.keys.push(text.to_string());
                Ok(())
            }
        }
        let set = perm(PERM);
        let closed = || false;
        let mut term = Guarded { term: Fake { screen: fixture("claude-permission.txt"), keys: vec![] }, open: &closed, went_on: &|| false, same_one: &|| false };
        let stop = questions::drive(&mut term, &set, &ans0(), true).unwrap_err();
        assert!(stop.message.contains("answered in its terminal"), "{stop}");
        assert!(term.term.keys.is_empty(), "not a key");
        let open = || true;
        let mut term = Guarded { term: Fake { screen: fixture("claude-permission.txt"), keys: vec![] }, open: &open, went_on: &|| false, same_one: &|| false };
        questions::drive(&mut term, &set, &ans0(), true).unwrap();
        assert_eq!(term.term.keys, ["1"], "while it is open, its answer goes in");
        // Its terminal isn't free yet: the answer says so, and not a key goes in.
        struct Busy;
        impl questions::Term for Busy {
            fn read(&mut self) -> String {
                fixture("claude-permission.txt")
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                panic!("{keys:?} pressed")
            }
            fn paste(&mut self, text: &str) -> Result<()> {
                panic!("{text} pasted")
            }
            fn free(&mut self) -> Result<()> {
                bail!("not free")
            }
        }
        let stop = questions::drive(&mut Guarded { term: Busy, open: &open, went_on: &|| false, same_one: &|| false }, &set, &ans0(), true).unwrap_err();
        assert_eq!(stop.message, "not free; nothing pressed");

        // The next permission prompt (another command) is no redraw of this one: what was
        // decided for the first never goes into it.
        let mut next = questions::parse_screen(&fixture("claude-permission.txt")).unwrap();
        next.detail = next.detail.replace("touch /tmp/qfix-perm-test", "rm -rf /tmp/qfix");
        let next = questions::build("t37", "qfix perm", false, &next, None, "approve Bash: rm -rf /tmp/qfix", "");
        assert!(!questions::redrawn(&set, &next) && !questions::answers_still_fit(&set, &next, &ans0()));
        assert!(questions::redrawn(&set, &perm("approve Bash: touch it")), "the same command read under another status line still is");
    }

    /// A dialog the session still shows but the tower can't read any more is
    /// not answered: its card goes, nothing says the user answered it.
    #[test]
    fn a_dialog_out_of_sight_is_not_answered() {
        let (a, d, _user, record) = recording(None);
        let set = perm(PERM);
        a.upsert(set.clone());
        escalate_perm(&a, &set);
        let id = d.for_question(&set.id)[0].clone();
        a.close_where("t37", |s| s.kind != "text", |_| CloseWhy::Unread, true);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(lines(&record, 1).is_empty());
        assert_eq!(d.get(&id).unwrap().state, crate::decisions::State::Stopped);
    }

    /// The dialog read again as the user answers it in the terminal: the
    /// same set moves on (its tab, what is answered), keeps its decision, and
    /// what the review showed of an answer stays known once it doesn't show.
    #[test]
    fn a_dialog_read_again_tab_by_tab_follows_and_keeps_its_answers() {
        let (a, d, user) = deciding(|| crate::tell::Level::Decisions);
        let tabs = questions::transcript_questions(&fixture("claude-ask-transcript.jsonl")).unwrap().tabs;
        let read = |name: &str| {
            let mut s = questions::build("t21", "web", false, &questions::parse_screen(&fixture(name)).unwrap(), Some(tabs.clone()), "", "");
            s.at_ms = crate::history::now_ms();
            s
        };
        let first = read("claude-ask-tab1.txt");
        a.upsert(first.clone());
        a.escalate(&first.id, "the user decides");
        let id = d.for_question(&first.id)[0].clone();
        assert_eq!(user.lock().unwrap().len(), 1);
        // The user ticks Features in the terminal, then goes to the review.
        let review = read("claude-ask-review-tagged.txt");
        assert_eq!(review.id, first.id);
        a.upsert(review);
        let now = a.get(&first.id).unwrap();
        assert_eq!((now.current_tab, now.tabs[1].answered, now.tabs[1].answer.as_str(), now.decision.as_deref()), (3, true, "Search (full text)", Some("escalate")));
        assert!(d.get(&id).unwrap().title.contains("2 answered in the terminal"), "{}", d.get(&id).unwrap().title);
        // Back on a question tab: the review's answer isn't on screen any more, and is still known.
        let mut back = read("claude-ask-tab3.txt");
        back.tabs[1].answered = true;
        a.upsert(back);
        let now = a.get(&first.id).unwrap();
        assert_eq!((now.current_tab, now.tabs[1].answer.as_str()), (2, "Search (full text)"));
        assert_eq!(user.lock().unwrap().len(), 1, "nothing said again");
        assert_eq!(d.get(&id).unwrap().state, crate::decisions::State::Open);
    }
}

/// A shell command in front of the tower: read first (`crate::command`), its own yes when it does no harm.
#[cfg(test)]
mod command_tests {
    use super::tests::{asks, deciding};
    use super::*;
    use crate::questions::{Opt, Tab};

    const HARMLESS: &str = r#"{"ask": "Run the cart tests?", "summary": "Runs the project's cart tests and shows the last lines.", "effects": {"deletes": "", "production": "", "shared": "", "money": "", "secrets": "", "machine": "", "outside": "", "unsure": ""}}"#;

    pub(super) fn prompt(session: &str, command: &str) -> QuestionSet {
        let opt = |label: &str, key: &str| Opt { label: label.into(), key: key.into(), ..Default::default() };
        let mut set = QuestionSet {
            id: format!("q{session}"),
            session: session.into(),
            name: "Shop".into(),
            kind: "claude-permission".into(),
            title: "Allow this?".into(),
            detail: format!("{}\nThis command requires approval", command.lines().map(|l| format!("│ {l}")).collect::<Vec<_>>().join("\n")),
            tabs: vec![Tab { title: "Permission".into(), question: "Do you want to proceed?".into(), options: vec![opt("Yes", "1"), opt("Yes, and don't ask again for npx commands", "2"), opt("No", "3")], ..Default::default() }],
            submit_state: "single".into(),
            at_ms: 1,
            ..Default::default()
        };
        questions::set_command(&mut set, crate::calls::Call { command: command.into(), what: "Run the cart tests.".into(), dir: "/tmp/shop".into(), unboxed: false, ..Default::default() });
        set
    }

    /// The keeper, what its brain heard, what it went on to answer, and what its reader was asked.
    #[allow(clippy::type_complexity)]
    pub(super) fn reading(reply: impl Fn(&str) -> Result<String> + Send + Sync + 'static) -> (Asks, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
        let (mut a, told) = asks();
        let (answered, asked) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
        let (l, q) = (answered.clone(), asked.clone());
        a.answers = Arc::new(move |_: &Asks, id: &str| l.lock().unwrap().push(id.to_string()));
        a.reader = Arc::new(move |question: &str| {
            q.lock().unwrap().push(question.to_string());
            reply(question)
        });
        (a, told, answered, asked)
    }

    pub(super) fn until(what: impl Fn() -> bool) {
        for _ in 0..300 {
            if what() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("it never came");
    }

    const TESTS: &str = "cd /tmp/shop && npx vitest run src/cart 2>&1 | tail -5";

    #[test]
    fn a_harmless_command_gets_the_plain_yes_and_nobody_is_asked() {
        let (a, told, answered, asked) = reading(|_| Ok(HARMLESS.into()));
        assert_eq!(a.upsert(prompt("t1", TESTS)).state.decision, Decision::Deciding);
        until(|| !answered.lock().unwrap().is_empty());
        let s = a.get("qt1").unwrap();
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Auto, "a harmless command (a plain yes, this once): Runs the project's cart tests and shows the last lines."));
        assert_eq!(questions::first_picks(&s).unwrap()[0].choice, json!(0), "never the one that stops asking");
        assert!(told.lock().unwrap().is_empty(), "the brain isn't asked");
        // On the screen as it is now the yes holds, for this command only.
        let yes = vec![Answer { tab: 0, choice: json!(0), attachments: vec![] }];
        assert!(a.recheck(&prompt("t1", TESTS), &yes).is_ok());
        assert!(a.command_yes(&prompt("t1", &format!("{TESTS}; ls"))).is_none(), "another command, not read yet");
        // The same one again in a session started anew: no second call.
        a.upsert(prompt("t2", TESTS));
        assert_eq!((answered.lock().unwrap().clone(), asked.lock().unwrap().len()), (vec!["qt1".to_string(), "qt2".into()], 1));
    }

    /// A prompt of which only the end can be read (beside a side panel a long
    /// command's start was on no card): the user gets it at once and its card
    /// says why; the tower recommends no answer and types nothing. Read whole
    /// a moment later, the card no longer says so.
    #[test]
    fn a_prompt_that_cant_be_read_whole_goes_to_the_user_and_says_so() {
        let part = || {
            let mut set = prompt("t1", TESTS);
            (set.command, set.held, set.cut) = (String::new(), String::new(), true);
            set
        };
        let (mut a, told, answered, asked) = reading(|_| Ok(HARMLESS.into()));
        let heard = Arc::new(Mutex::new(vec![]));
        let h = heard.clone();
        a.set_notify(move |_, line| h.lock().unwrap().push(line.to_string()));
        let lines = Arc::new(Mutex::new(vec![]));
        let l = lines.clone();
        a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap().push(e));
        let s = a.upsert(part());
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Escalated, questions::UNREAD));
        assert_eq!(heard.lock().unwrap().len(), 1);
        // Written down once, for the record only, however often its screen is read.
        a.upsert(part());
        let e = lines.lock().unwrap().clone();
        assert_eq!((e.len(), e[0].status.as_deref(), e[0].record), (1, Some("unread"), true));
        assert!(e[0].text.starts_with("Only a part of what Shop asks to run could be read"), "{}", e[0].text);
        assert!(!heard.lock().unwrap()[0].contains("I'd say"), "{heard:?}");
        let word = a.recommend_scored("qt1", &json!([{ "tab": 0, "options": [{ "label": "Yes", "choice": 0 }] }]), Some("auto"), "routine", false, &questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() });
        assert!(word.is_err() && a.get("qt1").unwrap().recommendations.is_none(), "no yes is recommended for what nobody could read");
        assert!(told.lock().unwrap().is_empty() && asked.lock().unwrap().is_empty() && answered.lock().unwrap().is_empty());
        let yes = vec![Answer { tab: 0, choice: json!(0), attachments: vec![] }];
        assert_eq!(a.recheck(&part(), &yes).unwrap_err(), questions::UNREAD);
        // Its command came: still the user's, but no longer for that.
        let s = a.upsert(prompt("t1", TESTS));
        assert_eq!((s.state.decision, s.reason.as_str()), (Decision::Escalated, "it needs your call"));
    }

    /// Claude Code warns of a removal it can't rule out in commands that have
    /// none: read whole by both, such a one is harmless. One that removes isn't.
    #[test]
    fn a_warning_that_something_may_be_removed_is_settled_by_reading_it() {
        let warned = |command: &str, warning: &str| {
            let mut set = prompt("t1", command);
            set.detail = set.detail.replace("This command requires approval", &format!("│ {warning}\n⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session"));
            questions::set_command(&mut set, crate::calls::Call { command: command.into(), dir: "/tmp/shop".into(), ..Default::default() });
            set
        };
        let (a, told, answered, asked) = reading(|_| Ok(HARMLESS.into()));
        a.upsert(warned(TESTS, "Dangerous rm operation not ruled out"));
        until(|| !answered.lock().unwrap().is_empty());
        assert!(told.lock().unwrap().is_empty() && asked.lock().unwrap()[0].contains("not ruled out"), "its reader is told of the warning");
        let (a, _, answered, _) = reading(|_| Ok(HARMLESS.into()));
        a.upsert(warned("B=/tmp/shop/out; rm \"$B/a.txt\"", "Dangerous rm operation on possibly-empty variable path: \"$B/a.txt\""));
        until(|| a.get("qt1").is_some_and(|s| s.does.is_some()));
        assert!(answered.lock().unwrap().is_empty() && a.own_yes_of(&a.get("qt1").unwrap()).is_none());
    }

    /// Its own temporary files are the session's to delete: the tower says
    /// yes, and its reader is told which. Anything else it deletes is the user's.
    #[test]
    fn its_own_temporary_files_get_the_yes_and_nothing_else_does() {
        let base = std::env::temp_dir().join(format!("tower-own-yes-{}", std::process::id()));
        let (scratch, other) = (base.join("s/1/scratchpad"), base.join("cart-cache"));
        for d in [scratch.join("out"), other.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(other.join("a.txt"), "x").unwrap();
        let own = crate::command::Own { scratch: Some(scratch.to_string_lossy().into_owned()), ..Default::default() };
        let tidy = |command: &str| QuestionSet { own: own.clone(), ..prompt("t1", command) };
        let (a, told, answered, asked) = reading(|_| Ok(HARMLESS.into()));
        let mine = format!("rm -rf {}/out", scratch.display());
        a.upsert(tidy(&mine));
        until(|| !answered.lock().unwrap().is_empty());
        let s = a.get("qt1").unwrap();
        assert!(s.reason.starts_with(&format!("{COMMAND_YES}, deleting only temporary files of its own: ")), "{}", s.reason);
        assert!(told.lock().unwrap().is_empty());
        assert!(asked.lock().unwrap()[0].contains(&format!("{}/out. Removing exactly these", crate::command::on_disk(&scratch.to_string_lossy()))), "its reader is told which");
        // Another's in the temporary folder, or its own with something else: the user's.
        for theirs in [format!("rm -f {}/a.txt", other.display()), format!("{mine} && rm -rf build")] {
            let (a, told, answered, _) = reading(|_| Ok(HARMLESS.into()));
            a.upsert(tidy(&theirs));
            until(|| !told.lock().unwrap().is_empty() && a.get("qt1").is_some_and(|s| s.does.is_some()));
            assert!(answered.lock().unwrap().is_empty() && a.own_yes_of(&a.get("qt1").unwrap()).is_none(), "{theirs}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Either key alone opens nothing: the brain is asked, and the card has the words.
    #[test]
    fn one_word_against_it_and_the_brain_is_asked_as_before() {
        let pays = HARMLESS.replace(r#""money": """#, r#""money": "calls a paid model""#);
        for (command, reply) in [(TESTS, pays.as_str()), ("cd /tmp/shop && rm -rf build", HARMLESS), ("cd /tmp/shop && ./what-is-this", HARMLESS)] {
            let r = reply.to_string();
            let (a, told, answered, _) = reading(move |_| Ok(r.clone()));
            a.upsert(prompt("t1", command));
            until(|| !told.lock().unwrap().is_empty() && a.get("qt1").is_some_and(|s| s.does.is_some()));
            let s = a.get("qt1").unwrap();
            assert_eq!((s.state.decision, s.reading, told.lock().unwrap().len()), (Decision::Deciding, false, 1), "{command}");
            assert!(answered.lock().unwrap().is_empty() && a.own_yes_of(&s).is_none(), "{command}");
        }
        // With no answer from the reader, or one that says nothing of a harm: the same, without the words.
        for reply in [None, Some(HARMLESS.replace(r#""unsure": """#, r#""x": """#))] {
            let (a, told, answered, _) = reading(move |_| reply.clone().ok_or_else(|| anyhow::anyhow!("no model")));
            a.upsert(prompt("t1", TESTS));
            until(|| !told.lock().unwrap().is_empty());
            let s = a.get("qt1").unwrap();
            assert!(s.does.is_none() && !s.reading && s.state.decision == Decision::Deciding && answered.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn what_somebody_wants_asked_is_asked() {
        let say = |change: &dyn Fn(&mut QuestionSet), policy: &str| {
            let (a, told, answered, _) = reading(|_| Ok(HARMLESS.into()));
            a.set_policy(policy);
            let mut set = prompt("t1", TESTS);
            change(&mut set);
            a.upsert(set);
            until(|| !told.lock().unwrap().is_empty() && a.get("qt1").is_some_and(|s| s.does.is_some()));
            assert!(answered.lock().unwrap().is_empty());
        };
        // The user, who asked to decide everything; a permission rule; a call that isn't the one on screen.
        say(&|_| (), "ask-everything");
        let call = || crate::calls::Call { command: TESTS.into(), dir: "/tmp/shop".into(), ..Default::default() };
        say(&|s| { s.detail += "\nPermission rule Bash(npx:*) requires approval for this command"; questions::set_command(s, call()); }, "normal");
        say(&|s| { s.detail = "Bash command\nRun it\n│ npx vitest run src/cart".into(); questions::set_command(s, call()); }, "normal");
        say(&|s| questions::set_command(s, crate::calls::Call { unboxed: true, ..call() }), "normal");
    }

    /// The answer waits for its turn: what it runs then is what was read.
    #[test]
    fn a_script_that_changed_since_it_was_read_is_another_command() {
        let dir = std::env::temp_dir().join(format!("tower-command-yes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("count.mjs"), "console.log(1)\n").unwrap();
        let (a, _, answered, asked) = reading(|_| Ok(HARMLESS.into()));
        let set = prompt("t1", &format!("node {}/count.mjs", dir.display()));
        a.upsert(set.clone());
        until(|| !answered.lock().unwrap().is_empty());
        assert!(asked.lock().unwrap()[0].contains("console.log(1)") && a.command_yes(&set).is_some());
        std::fs::write(dir.join("count.mjs"), "console.log(2)\n").unwrap();
        assert!(a.command_yes(&set).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_prompt_answered_while_it_is_read_is_left_alone() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (a, told, answered, asked) = reading(move |_| {
            let _ = wait.lock().unwrap().recv();
            Ok(HARMLESS.into())
        });
        a.upsert(prompt("t1", TESTS));
        until(|| !asked.lock().unwrap().is_empty());
        assert!(a.get("qt1").unwrap().reading);
        a.close_where("t1", |_| true, |_| CloseWhy::Unblocked, true);
        go.send(()).unwrap();
        until(|| !a.readings.lock().unwrap().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(told.lock().unwrap().is_empty() && answered.lock().unwrap().is_empty());
    }

    /// Its reader is done while something else changes: what is shown is
    /// what is known last, whoever of the two writes it last.
    #[test]
    fn what_is_known_last_is_what_is_shown() {
        let (mut a, _, _) = deciding(|| crate::tell::Level::Decisions);
        a.reader = Arc::new(|_: &str| anyhow::bail!("no model"));
        a.upsert(prompt("t1", "cd /tmp/shop\nrm -rf build"));
        a.escalate("qt1", "it deletes or overwrites");
        until(|| a.get("qt1").is_some_and(|s| !s.reading));
        for round in 0..40 {
            std::thread::scope(|s| {
                for n in 0..4 {
                    let a = &a;
                    s.spawn(move || a.command_is("qt1", Some(crate::command::Says { ask: format!("Delete build {round}-{n}?"), summary: format!("Deletes build {round}-{n}."), ..Default::default() })));
                }
            });
            let (known, st) = (a.get("qt1").unwrap().does.unwrap(), a.shared.get());
            assert_eq!((st.questions[0]["does"]["ask"].as_str(), st.decisions[0]["summary"].as_str()), (Some(known.ask.as_str()), Some(known.summary.as_str())), "round {round}");
        }
    }

    /// The card the user gets: what it does in words, the command on request.
    #[test]
    fn its_card_says_what_it_does_and_has_the_command() {
        let (mut a, _, user) = deciding(|| crate::tell::Level::Decisions);
        let deletes = HARMLESS.replace("Run the cart tests?", "Delete the old build?").replace("Runs the project's cart tests and shows the last lines.", "Deletes the build folder. The next build makes it again.").replace(r#""deletes": """#, r#""deletes": "the build folder""#);
        a.reader = Arc::new(move |_: &str| Ok(deletes.clone()));
        let set = prompt("t1", "cd /tmp/shop\nrm -rf build");
        assert_eq!(set.title, "Allow: Run the cart tests?", "its agent's words, not a line of the code");
        a.upsert(set);
        a.escalate("qt1", "it deletes or overwrites");
        until(|| a.shared.get().decisions.first().is_some_and(|d| d["summary"].as_str().is_some_and(|s| !s.is_empty())));
        let v = a.shared.get().decisions[0].clone();
        assert!(!user.lock().unwrap().is_empty(), "told of it");
        assert_eq!((v["title"].as_str(), v["summary"].as_str()), (Some("Delete the old build?"), Some("Deletes the build folder. The next build makes it again.")));
        assert_eq!(v["full"], "cd /tmp/shop\nrm -rf build");
        assert_eq!(v["kind"], "permission");
    }
}
