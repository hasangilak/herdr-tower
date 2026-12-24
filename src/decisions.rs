//! Decisions: what only the user can decide, one card each (the "Yours" lane
//! of docs/quiet-tower.md, step 3).
//!
//! A decision comes from one of four places:
//!
//! - an escalated question set (`permission` for a permission, plan or
//!   approval menu, `question` otherwise): see `questions`, `daemon::asks`;
//! - the pull requests of one repo that wait for a merge in one space
//!   (`merge`): one decision lists them in order, a PR into `dev` before one
//!   into `main` (`prs::is_prod`), and changes in place as they open, merge
//!   or their checks move;
//! - `tower raise` (`raised`, or `choice` when it offers options);
//! - an agenda task that failed again after it was sent once more (`failed`);
//! - the sessions a restart of the Mac or Herdr closed, offered back (a
//!   `choice`, `why` "reopen": see `crate::reopen`); the tower answers it
//!   itself, nothing is sent to a session;
//! - every Claude account out of usage, with sessions waiting for one (a
//!   `choice`, `why` "accounts": see `crate::failover`), answered by the
//!   tower itself too.
//!
//! **One key per decision.** The same key again (another session asking the
//! same thing, the same line raised twice, another PR of the repo) updates
//! `last_ms` and `count` and adds its session: never a second decision, and
//! so never a second alert or spoken sentence at a quiet level (`tell`).
//!
//! A decision closes when it is answered (its question set is, its PRs merge
//! or close, `tower answer`), dismissed, or when all its sessions are gone.
//! A merge outlives its sessions: a PR that is still open and waiting is
//! still the user's, so its decision goes when its PRs no longer wait, or
//! when its space is closed or archived (`Book::space_over`).
//! The open ones are ordered by weight (sessions waiting x how long they
//! have), heaviest first, then oldest first.
//!
//! This is the model, kept in `decisions.json` (the state folder) across
//! restarts; `daemon::decisions` holds it in the daemon and says who is told.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::prs::Pr;
use crate::questions::QuestionSet;

/// Decisions that closed are kept this many deep: a late answer hears how one ended.
const KEEP_CLOSED: usize = 50;
/// A key's text is cut to this many characters.
const KEY_TEXT: usize = 300;
/// A decision's `detail` is cut to about this many characters.
pub const DETAIL: usize = 600;
/// Its whole text is kept up to this long (`Decision::full`).
pub const READ: usize = 6000;
/// The card that offers back what a restart closed (`Book::reopen`): its key, and its `why`.
pub const REOPEN_KEY: &str = "reopen";
pub const REOPEN_WHY: &str = "reopen";
/// A plan's question for the user (`crate::plans`): its key is
/// `plan:<plan>:<question>`, and its answer is written into the plan.
pub const PLAN_WHY: &str = "plan";
pub const PLAN_KEY: &str = "plan:";

/// A plan question's card key.
pub fn plan_key(plan: &str, question: &str) -> String {
    format!("{PLAN_KEY}{}:{}", plan.trim(), question.trim())
}

/// The plan and question a card's key names, when it is a plan question's.
pub fn plan_of_key(key: &str) -> Option<(String, String)> {
    let (plan, q) = key.strip_prefix(PLAN_KEY)?.split_once(':')?;
    Some((plan.to_string(), q.to_string()))
}

/// A plan's question, as its card asks it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanAsk {
    pub plan: String,
    pub question: String,
    pub space: Option<String>,
    pub title: String,
    pub detail: String,
    /// (label, why, the planner's pick).
    pub options: Vec<(String, String, bool)>,
}
/// The card saying every Claude account is out of usage (`Book::accounts_out`): its key, and its `why`.
pub const ACCOUNTS_KEY: &str = "accounts-out";
pub const ACCOUNTS_WHY: &str = "accounts";
/// The card saying Herdr's window isn't answering though Herdr runs
/// (`Book::herdr_hung`): its key, and its `why`.
pub const HERDR_KEY: &str = "herdr-hung";
pub const HERDR_WHY: &str = "herdr";
/// The card saying the Mac's disk is almost full (`Book::disk_full`): its key, and its `why`.
pub const DISK_KEY: &str = "disk-full";
pub const DISK_WHY: &str = "disk";
/// A file the user's word is kept in can't be read (`daemon::unread`): a card
/// per file (`unread:<file>`), and its `why`.
pub const UNREAD_KEY: &str = "unread:";
pub const UNREAD_WHY: &str = "unread";
/// A session that isn't as it was after its restart on a Claude Code update
/// (`crate::restart`): a card per conversation (`restart:<id>`), and its `why`.
pub const RESTART_KEY: &str = "restart:";
pub const RESTART_WHY: &str = "restart";
/// "Always do this?" (`crate::standing`): a card per kind of question
/// (`always:<kind>`), and its `why`.
pub const ALWAYS_KEY: &str = "always:";
pub const ALWAYS_WHY: &str = "always";
/// What of a Claude Code update may touch the tower (`crate::claude_code`):
/// a card per version (`claude-code:<version>`), and its `why`.
pub const CLAUDE_CODE_KEY: &str = "claude-code:";
pub const CLAUDE_CODE_WHY: &str = "claude-code";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A permission, plan or approval menu a session is blocked on.
    Permission,
    /// What a session asks, in a dialog or at the end of its turn (a wait for the user too).
    #[default]
    Question,
    /// The PRs of one repo waiting for a merge in one space.
    Merge,
    /// `tower raise` with options to choose from.
    Choice,
    /// An agenda task that failed again after a retry.
    Failed,
    /// `tower raise`.
    Raised,
    /// A session blocked on something the tower can't read (no question set
    /// comes of it): the user looks at it in Herdr. One per session, over
    /// once the session is no longer blocked.
    Blocked,
}

impl Kind {
    pub fn word(&self) -> &'static str {
        match self {
            Kind::Permission => "permission",
            Kind::Question => "question",
            Kind::Merge => "merge",
            Kind::Choice => "choice",
            Kind::Failed => "failed",
            Kind::Raised => "raised",
            Kind::Blocked => "blocked",
        }
    }

    /// It stands for question sets (its sessions' own).
    pub fn asks(&self) -> bool {
        matches!(self, Kind::Permission | Kind::Question)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Open,
    /// Its answer is going in (keys into a dialog, a reply waiting for its session).
    Answering,
    Answered,
    /// Over without an answer: its sessions are gone, its PRs closed.
    Stopped,
    Dismissed,
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Answering => "answering",
            State::Answered => "answered",
            State::Stopped => "stopped",
            State::Dismissed => "dismissed",
        }
    }

    /// How a decision whose sessions left one by one ended: one answer makes
    /// it answered, else a dismissal dismissed, else stopped.
    fn over(self, other: State) -> State {
        let rank = |s: State| match s {
            State::Answered => 3,
            State::Dismissed => 2,
            _ => 1,
        };
        if rank(other) > rank(self) { other } else { self }
    }
}

/// A session a decision is about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Who {
    pub address: String,
    pub name: String,
    /// Blocked on it now (false: it works on something else meanwhile).
    pub waiting: bool,
    /// Its own question set, for a decision that stands for question sets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
}

impl Default for Who {
    fn default() -> Who {
        Who { address: String::new(), name: String::new(), waiting: true, question_id: None }
    }
}

impl Who {
    pub fn new(address: &str, name: &str) -> Who {
        Who { address: address.into(), name: name.into(), ..Default::default() }
    }
}

/// One thing the user can choose.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Opt {
    pub label: String,
    pub why: String,
    /// What it was called first, when `label` says it in other words (the first line of `why` says so).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub was: String,
    /// The tower's pick (at most one).
    pub pick: bool,
    /// A question's option: the answers that choose it (`[{"tab", "choice"}]`).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub answers: Value,
    /// What they pick in the session's dialog, when the tower's label says
    /// it in other words ("None" for "Delete the page").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub picks: String,
    /// A raised choice: the words sent to its sessions when it is chosen
    /// (none: a sentence made from the label).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// A PR in a merge decision, as its card needs it. Merging it is the PR's
/// own flow (the chat's chip, the phone's confirm), by `key`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrRef {
    /// `owner/name#123`.
    pub key: String,
    pub repo: String,
    pub number: u64,
    pub base: String,
    /// The branch it merges from: what a session changes of it goes there.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub head: String,
    pub title: String,
    pub url: String,
    /// `pass`, `pending`, `fail`, or `none` (no checks ran).
    pub checks: String,
    /// Its checks in a few words ("1 check failing: lint").
    pub note: String,
    /// The session that opened it.
    pub session: String,
    /// Its head commit when last looked at: new commits on a decision on hold bring it back.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha: String,
    /// Whether it can be merged now, and what to mind (`prs::Gate::view`).
    pub merge: Value,
    /// Its merge was on hold, and only the user's press merges it since then (`Pr::held_ms`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// Its review (`crate::reviews::Brief`), when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<crate::reviews::Brief>,
    /// Whether it needs a human code review, and why (`crate::prscore`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<crate::prscore::Score>,
    /// Its plan's checks and edge cases, and where each check stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<crate::prscore::Validation>,
    /// Who outside depends on what it changes, and whether that breaks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<crate::impact::Impact>,
    /// Its description on GitHub (`""`: none); None: not looked at yet (`crate::describe`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Its description in one or two plain sentences (empty: not made yet).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// It had no description and its session was asked to write one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asked_body: bool,
    /// What its button for a conflict or a failed check sends (`fixes::sends`): on the card with what its other buttons send.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair: Option<Sends>,
}

/// What a button of a card sends, where it says less than that itself
/// (`docs/mobile-api.md`, `sends`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sends {
    /// What it answers, where the card has several questions or PRs.
    pub question: String,
    /// The number of that question, on a question's card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<usize>,
    /// The button's number, as a press sends it. A PR's own button has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<usize>,
    /// The button's.
    pub label: String,
    /// What goes in, to the letter.
    pub text: String,
    /// What it does besides, or what only its press can know.
    pub note: String,
}

impl Sends {
    /// None: the button says all of it, word for word.
    pub fn more(question: &str, label: &str, text: String, note: &str) -> Option<Sends> {
        let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').to_string();
        (!text.trim().is_empty() && flat(&text) != flat(label)).then(|| Sends { question: question.trim().into(), label: label.trim().into(), text, note: note.into(), ..Default::default() })
    }
}

impl PrRef {
    pub fn of(p: &Pr) -> PrRef {
        PrRef {
            key: p.key(),
            repo: p.repo.clone(),
            number: p.number,
            base: p.base.clone(),
            head: p.head.clone(),
            title: p.title.clone(),
            url: p.url.clone(),
            checks: match p.checks.state.as_str() {
                "passing" => "pass",
                "failing" => "fail",
                "pending" => "pending",
                _ => "none",
            }
            .into(),
            note: p.checks_line(),
            session: p.session.clone(),
            sha: p.head_sha.clone(),
            merge: crate::prs::gate(p).view(),
            held: p.held_ms.is_some(),
            review: p.review.clone(),
            score: p.score.clone(),
            validation: p.validation.clone(),
            impact: p.impact.clone(),
            body: p.body.clone(),
            summary: p.described.as_ref().filter(|d| p.body.as_deref().is_some_and(|b| crate::describe::hash(b) == d.of)).map(|d| d.summary.clone()).unwrap_or_default(),
            asked_body: p.asked_body,
            repair: crate::fixes::sends(p),
        }
    }

    fn short(&self) -> String {
        format!("PR #{} into {}", self.number, if self.base.is_empty() { "?" } else { &self.base })
    }

    /// Why it stays out of its card's merge ("it's a draft"), as the Mac's
    /// card leaves it out: blocked, or its checks fail. None: it goes in.
    pub fn held_back(&self) -> Option<String> {
        crate::prs::held_back(self.merge["blocked"].as_str(), self.merge["needs_override"].as_str().is_some())
    }
}

/// A decision the user put on hold ("wait for the ingest filters, then we
/// go for prod"): still theirs and still listed, in an "On hold" section
/// of its own with their words, but out of the count, the orb's badge and
/// the phone's, and never told or reminded. It comes back to the queue
/// (counted, and told once) when it is updated (`Book::wake`: new commits
/// or checks on its PRs, it came up again, what it asks changed), when
/// what it waits for looks done (a PR it names merged, or one merged in its
/// space that the tower reads as it), or when it is let go (`tower unhold`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hold {
    /// The user's words: why it waits, or what for. Empty: none given.
    pub reason: String,
    /// Who held it: `mac` (its card), `phone:<device>`, a brain (`tower`,
    /// `tower-<space>`: a tower, from what the user said in its chat), `cli`.
    pub by: String,
    pub since_ms: u64,
    /// The PRs it waits for, as its reason names them (`owner/name#n`, or
    /// `#n` in its space): one of them merged, it comes back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub until_prs: Vec<String>,
    /// PRs merged in its space since it was held that were weighed against
    /// its reason already (`daemon::decisions`): each is read once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub weighed: Vec<String>,
    /// How it stood when it was held, to tell an update from what it was.
    pub seen: Seen,
    /// The tower held it itself, until then at most (a merge raise waiting
    /// for its PR's merge card): only that, not an update, brings it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// None of its PRs is ready for the user now (a draft, a review of what was pushed at work): it
    /// comes back by itself once one is (`Book::comes_back`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub resting: bool,
    /// What brings it back then, when that isn't how it stands (`Decision::update_since`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub due: String,
    /// Its PRs whose merge was out already as it was put on hold: that they went in brings it back no more.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub out: Vec<String>,
    /// No merge card, but what a session or a tower asks, and that is a merge: the PRs that wait with it
    /// (`Decision::merges_meant`), as last looked up. None: none known yet (`Decision::holds`). Empty: it is merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merges: Option<Vec<String>>,
    /// Those of them the user pressed to merge since: on hold no longer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pressed: Vec<String>,
    /// No hold: they dismissed the merge card, and its merges wait as those of one on hold do. (Only on its way to
    /// `daemon::merges`: no card has it.)
    #[serde(skip)]
    pub wiped: bool,
}

/// A merge raise about a PR with no merge card yet waits this long for
/// one (its PR under review, or its checks running) before it shows.
pub const RAISE_WAITS_MS: u64 = 5 * 60_000;
/// A raise of what the user answered this recently says so on its card.
pub const ANSWERED_LATELY_MS: u64 = 30 * 60_000;
/// A card that stopped (not answered) this recently, asked again under its
/// key by the same session (or a merge card for the same PRs), is the same
/// card again (its id), not a new one.
pub const AGAIN_MS: u64 = 10 * 60_000;
/// One the user answered this recently, asked again by the same session
/// (a dialog that came straight back), is the same card again, told again.
/// Not a prompt the tower can't read: that is a new card, or the phone,
/// which goes by the id, would say nothing.
pub const AGAIN_ANSWERED_MS: u64 = 2 * 60_000;
/// What a session's turn ended on that nobody answered (the session only
/// went on: a note of the tower's, a job that ended), asked again by it this
/// recently in the same words (`questions::what_it_asks`), is the same card
/// again, and not told again. 19 and 20 Dec: one question came as three cards
/// and another as four, each a new one for the phone to notify; of the 183
/// waits of two weeks, 16 were such repeats.
pub const AGAIN_UNANSWERED_MS: u64 = 60 * 60_000;
/// A title longer than this is cut where it reads whole; the rest leads its detail.
pub const TITLE_CHARS: usize = 110;

/// A card's title as it shows, and what of it goes to the detail: the
/// decision itself (its first sentence, when that is short enough), the
/// rest below it.
pub fn short_title(title: &str) -> (String, String) {
    let t = title.trim();
    if t.chars().count() <= TITLE_CHARS {
        return (t.to_string(), String::new());
    }
    // The first sentence that ends within the limit (a question, or a statement).
    let mut cut = None;
    for (i, c) in t.char_indices() {
        if t[..i].chars().count() >= TITLE_CHARS {
            break;
        }
        if matches!(c, '?' | '.' | ':' | '!') && t[i + c.len_utf8()..].starts_with(' ') && t[..i].chars().count() >= 30 {
            cut = Some(i + c.len_utf8());
            if c == '?' {
                break;
            }
        }
    }
    let (head, rest) = match cut {
        Some(i) => (t[..i].trim_end_matches(':').to_string(), t[i..].trim().to_string()),
        None => {
            let mut end = 0;
            for (i, _) in t.char_indices() {
                if t[..i].chars().count() > TITLE_CHARS - 1 {
                    break;
                }
                if t[i..].starts_with(' ') {
                    end = i;
                }
            }
            (format!("{}…", t[..end].trim_end_matches([',', ';', ' '])), format!("…{}", t[end..].trim_start()))
        }
    };
    (head, rest)
}

/// A shell command a decision is about.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    pub command: String,
    /// All of it is known, not only what its prompt still shows.
    pub whole: bool,
    /// The folder it runs in (empty: not known).
    pub dir: String,
}

/// What of a decision counts as an update to one on hold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Seen {
    /// Its PRs: key, head commit, checks.
    pub prs: Vec<(String, String, String)>,
    pub count: u32,
    pub title: String,
    pub detail: String,
}

/// What a PR showed on its merge card when the user dismissed that: its commit, its checks, and what its review says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stood {
    pub sha: String,
    pub checks: String,
    pub review: String,
}

impl Stood {
    fn of(p: &PrRef) -> Stood {
        Stood { sha: p.sha.clone(), checks: p.checks.clone(), review: p.review.as_ref().map(|r| r.line.clone()).unwrap_or_default() }
    }

    /// (A commit not known at the moment is no other one.)
    fn is_still(&self, now: &Stood) -> bool {
        (self.sha.is_empty() || now.sha.is_empty() || self.sha == now.sha) && self.checks == now.checks && self.review == now.review
    }
}

/// A hold that a PR's own file doesn't have yet (`Book::marks_owed`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    pub since_ms: u64,
    /// The user dismissed its merge card.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wiped: bool,
}

/// What a card says of an answer of the user's that stopped on its way in (`Book::answer_stopped`).
const STOPPED: &str = "didn't go in";

/// Why a decision that was on hold came back, and when: its card says so.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Back {
    pub why: String,
    pub at_ms: u64,
}

/// Words the user typed on a card that ask something back (`crate::asked_back`), and what came of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskedBack {
    /// Its number on the card, from 1 (0 while it is still being read).
    pub n: u32,
    pub words: String,
    /// When they were typed; among a card's own it names this one.
    pub at_ms: u64,
    /// The files that came with them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Still being read: whether they settle the card isn't known yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reading: bool,
    /// Its card was put on hold while they were read: should they settle it,
    /// they aren't carried out, however soon the hold is over again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// A tower has it. (Not yet when the daemon stops: asked again then.)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub told: bool,
    /// No tower could be reached with it, and why. (Asked again when the daemon starts.)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unreached: String,
    /// When that was: the time of its line on the card then. (A time that is
    /// no question's and no answer's: how a phone app that doesn't read
    /// `unreached` knows that nobody has the question.)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreached_ms: Option<u64>,
    /// The answer, once it was put on the card (`tower explain`), by whom, and when.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answer: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_ms: Option<u64>,
}

impl AskedBack {
    /// No tower has it yet, and it has no answer.
    fn with_nobody(&self) -> bool {
        self.reading || !self.told && self.answer.is_empty()
    }

    /// As the phone gets it: `unreached` only while nobody has it.
    fn view(&self) -> Value {
        let mut v = json!({ "n": self.n, "words": self.words, "at_ms": self.at_ms, "answer": self.answer, "by": self.by, "answered_ms": self.answered_ms });
        if self.answer.is_empty() && !self.unreached.is_empty() {
            v["unreached"] = self.unreached.as_str().into();
        }
        v
    }
}

/// Words the user typed on a card as an answer that nobody has: they go in at
/// this moment, or they couldn't. (A question no tower has is in `asked_back`.)
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Nobodys {
    pub words: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// When they were typed; among a card's own it names these.
    pub at_ms: u64,
    /// They go in now: whoever carries them out says what becomes of them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub going: bool,
    /// The tower stopped as they went in: nobody can tell whether they did.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut_off: bool,
    /// They were being read as something newer of the user's came: nobody reads
    /// them on, and no line of the card has them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

/// Why words typed on a card went nowhere: it closed by itself meanwhile.
pub const OVER: &str = "the card was over by then";

impl Nobodys {
    /// A card's line about them says them all.
    pub fn on_a_line(&self) -> bool {
        self.files.is_empty() && !crate::asked_back::cut(&self.words)
    }

    /// `said`, an answer as it went in, has them (one line for each question of a set).
    fn are_in(&self, said: &str) -> bool {
        let said = crate::daemon::typed::words(said);
        self.words.lines().all(|l| said.contains(&crate::daemon::typed::words(l)))
    }
}

/// How the user's answer to a failed task's card goes to its session: their words, or a plain "Try again".
pub const THEY_SAY: &str = "The user says: ";
pub const ONCE_MORE: &str = "The user says: try it once more.";

/// Words of the user's that nobody got and somebody is still to hear of: kept
/// until that is said, so a stop in between loses none (`Decisions::change`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owed {
    pub card: String,
    pub of: Nobodys,
    /// Why they went nowhere, as the user reads it.
    pub why: String,
    /// They answer a card that names no session: a tower is to act on them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub to_a_tower: bool,
    /// A button they pressed, not words they typed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pressed: bool,
    /// This run is saying it.
    #[serde(skip)]
    pub saying: bool,
    /// Somebody began to say it: when it is said at a start, for the second time perhaps.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub begun: bool,
}

/// How a card was before the answer of the user's that is being carried out
/// took the place of what they typed on it before. (With the card in the file:
/// a stop right there is as if that answer was refused.)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Before {
    else_ms: Option<u64>,
    /// How many are being carried out (a double click).
    answers: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Decision {
    /// `d` and 12 hex digits: this decision, from when it opened. The same
    /// thing needing the user again later is another decision.
    pub id: String,
    /// What makes it one decision (see `ask_key`, `merge_key`, `raise_key`, `failed_key`).
    pub key: String,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    pub sessions: Vec<Who>,
    /// The sessions that asked it and left it (their question is over), by
    /// address: a closed question has no other trace of whose it was. Only
    /// `unanswered_again` goes by it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked_by: Vec<String>,
    /// What a turn ended on, not a dialog its session stands still at (`Asked::turn_end`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub turn_end: bool,
    /// What is asked, in one line.
    pub title: String,
    /// What was asked first, when `title` says it in other words (`crate::codes::reword`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub asked: String,
    /// The tower's words for it, when `title` keeps its own (one that
    /// deletes, merges or deploys, say): shown under those, never instead.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub also: String,
    /// What it is about, to read before deciding (cut to about `DETAIL`
    /// characters): a question's set's detail (the command a permission
    /// would run, the plan, the message that asks), `tower raise --detail`.
    /// None for a merge (its PRs say it).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// All of what `detail` is cut from, when it is (see `read`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub full: String,
    /// The shell command it would run (a session's permission prompt, a
    /// Codex menu): the card says what it does, and has it on request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    /// Its command is being read for its session's prompt: its summary comes with it.
    #[serde(skip)]
    pub reading: bool,
    /// What it asks and says, in short (`crate::gist`): made once, for the words it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gist: Option<crate::gist::Gist>,
    /// Why it is the user's: the rule or reason that sent a question to
    /// them, `merge`, the category `tower raise` gave, how a task failed.
    pub why: String,
    /// As its question set has it (`QuestionSet::cut`): of a `question`, that it is answered in its session only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    pub options: Vec<Opt>,
    /// What a question's answers send beyond their labels (`Asked::sends`); every other card's are read off its press (`sends_now`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Sends>,
    /// A question's risk and confidence, and what they decided (`crate::scoring`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<crate::scoring::Scores>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<PrRef>,
    /// The question set to answer (its first session's), for one that stands for question sets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    /// How many questions that set asks.
    pub tabs: usize,
    /// `failed`: the agenda task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub first_ms: u64,
    pub last_ms: u64,
    /// How often it came up: once per session that asked, per raise, per PR.
    pub count: u32,
    pub state: State,
    /// The user was told (one alert, one sentence).
    pub told: bool,
    /// How the sessions that left it so far ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<State>,
    /// What it was answered with, once it was.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answer: String,
    /// Who answered it (`mac`, `phone:<device>`, the terminal that ran
    /// `tower answer`), once someone did: empty when the tower settled it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    /// On hold (see `Hold`); None: it waits for the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// It was on hold and came back: why (its card says so).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub back: Option<Back>,
    /// Where its answer went: what may still be on its way, and can be taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<Via>,
    /// It closed and was asked again soon after, under its key: how it
    /// ended then (its card says so, and stays the same card). Or its answer
    /// was taken back before it went in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again: Option<Back>,
    /// What the user asked back on it, oldest first. The card stays open for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asked_back: Vec<AskedBack>,
    /// What they typed on it as an answer and nobody has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nobodys: Vec<Nobodys>,
    /// Since when the user answers it otherwise: what they typed on it before that is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub else_ms: Option<u64>,
    /// An answer of theirs is being carried out: how it was before that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Before>,
    /// A merge card: what the user asked to have added to its PRs, as sent
    /// to their sessions (`Act::PrNote`), oldest first. The card stays open.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<PrNote>,
    /// A tower raised it (`Raise::by_tower`): what towers raise of one account-wide cause goes on one such card.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_tower: bool,
    /// Who put it to the user with `tower raise`, each once: a tower's name,
    /// a session's address. A tower takes back only what it alone raised
    /// (`Book::take_back`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raised_by: Vec<String>,
    /// What else waits for its session, a line each: a PR of its own with a
    /// conflict it is too busy to hear of (`fixes::beside_line`). Made anew
    /// with each look at the PRs (`Book::sync_merges`).
    #[serde(skip)]
    pub too: Vec<String>,
}

/// A session a decision's answer went to: as the reply to its question set,
/// or as an instruction in the send queue.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Via {
    pub session: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<u64>,
}

/// More the user asked for on a merge card's PRs, sent to their sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrNote {
    /// The user's words.
    pub text: String,
    /// The PRs it was about (`owner/repo#n`).
    pub prs: Vec<String>,
    /// The sessions it went to.
    pub to: Vec<String>,
    /// Who sent it: `mac`, `phone:<id>`, `terminal:<t>`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    pub at_ms: u64,
}

impl Decision {
    /// `tower raise`d by a brain: not a question's card, nor one of the tower's own.
    pub fn raised_by_a_brain(&self) -> bool {
        matches!(self.kind, Kind::Raised | Kind::Choice) && !towers_own(&self.why) && self.why != "review"
    }

    /// Whether the session at `address` asks it, or asked it.
    fn is_of(&self, address: &str) -> bool {
        self.sessions.iter().any(|w| w.address == address) || self.asked_by.iter().any(|a| a == address)
    }

    /// A turn's question kept from before an update: its answers send what
    /// their labels say, as its set's do (`choices::labelled`).
    fn labelled(&mut self) {
        let one = |o: &Opt| match o.answers.as_array()?.as_slice() {
            [a] => Some(crate::questions::Rec { label: o.label.clone(), why: o.why.clone(), choice: a["choice"].clone(), was: o.was.clone() }),
            _ => None,
        };
        if self.kind != Kind::Question || !self.turn_end {
            return;
        }
        let Some(had) = self.options.iter().map(one).collect::<Option<Vec<_>>>() else { return };
        let question = Some(self.title.as_str()).filter(|q| !crate::questions::in_its_own_words(if self.full.trim().is_empty() { &self.detail } else { &self.full }, q));
        for ((o, r), was) in self.options.iter_mut().zip(crate::choices::labelled(had.clone(), question)).zip(had) {
            if r != was {
                o.label = r.label;
                o.answers[0]["choice"] = r.choice;
            }
        }
    }

    /// Over as answered, but with no answer known: its session only went on.
    pub fn unanswered(&self) -> bool {
        self.state == State::Answered && self.answer.trim().is_empty()
    }

    /// The card's line says what was asked back on it, and what came of it.
    /// (Not `back`: that is "Back from hold", and rings the phone.)
    fn say_asked(&mut self) {
        if let Some((why, at_ms)) = crate::asked_back::line(&self.asked_back) {
            (self.back, self.again) = (None, Some(Back { why, at_ms }));
        }
    }

    /// The card's line is still the one about what was asked back on it.
    fn says_asked(&self) -> bool {
        self.back.is_none() && crate::asked_back::line(&self.asked_back) == self.again.as_ref().map(|b| (b.why.clone(), b.at_ms))
    }

    /// The words the user typed on it that are being read now: when (the last
    /// of them), and what.
    pub fn being_read(&self) -> Option<(u64, String)> {
        let read: Vec<&AskedBack> = self.asked_back.iter().filter(|a| a.reading).collect();
        let at = read.iter().map(|a| a.at_ms).max()?;
        Some((at, read.iter().map(|a| a.words.as_str()).collect::<Vec<_>>().join(" / ")))
    }

    /// An answer of the user's is being carried out: it takes the place of
    /// what they typed on it up to `until`.
    fn takes_place(&mut self, until: u64) {
        let was = self.else_ms;
        let before = self.before.get_or_insert_with(|| Before { else_ms: was, ..Default::default() });
        before.answers += 1;
        self.else_ms = Some(was.map_or(until, |t| t.max(until)));
    }

    /// Something newer of the user's is there: what is being read is nobody's
    /// from now on (`Nobodys::unread`). Whether there was any.
    fn reads_no_more(&mut self) -> bool {
        let (read, asked): (Vec<AskedBack>, Vec<AskedBack>) = std::mem::take(&mut self.asked_back).into_iter().partition(|a| a.reading);
        self.asked_back = asked;
        let any = !read.is_empty();
        self.nobodys.extend(read.into_iter().map(|a| Nobodys { words: a.words, files: a.files, at_ms: a.at_ms, unread: true, ..Default::default() }));
        any
    }

    /// The user types `words` once more: the same ones from before, that nobody
    /// has, are over with it, unless a file came with them that doesn't come now.
    fn says_again(&mut self, words: &str, files: &[String]) {
        let said = crate::daemon::typed::words(words);
        let same = |w: &str, f: &[String]| !said.is_empty() && crate::daemon::typed::words(w) == said && f.iter().all(|f| files.contains(f));
        self.asked_back.retain(|a| !(a.with_nobody() && same(&a.words, &a.files)));
        self.nobodys.retain(|n| n.going || !same(&n.words, &n.files));
    }

    /// What the user typed on it that nobody has: theirs again, when the card
    /// is over by itself. Not what goes in at this moment (whoever carries it
    /// out says so), nor what they answered otherwise since.
    pub fn unheard(&self) -> Vec<Nobodys> {
        let asked = self.asked_back.iter().filter(|a| a.with_nobody()).map(|a| Nobodys { words: a.words.clone(), files: a.files.clone(), at_ms: a.at_ms, ..Default::default() });
        let mut all: Vec<Nobodys> = asked.chain(self.nobodys.iter().filter(|n| !n.going).cloned()).filter(|n| self.else_ms.is_none_or(|t| n.at_ms > t)).collect();
        all.sort_by_key(|n| n.at_ms);
        all
    }

    /// Something of theirs is behind an answer they gave since, which can still wait for its
    /// session (`other_not_in`): for a day, longer than any does.
    fn hides(&self, now: u64) -> bool {
        let words = !self.nobodys.is_empty() || self.asked_back.iter().any(|a| a.with_nobody());
        words && self.else_ms.is_some() && self.closed_ms.is_some_and(|t| now.saturating_sub(t) < 24 * 3_600_000)
    }

    /// The user did something with it, short of answering: it is on hold or
    /// was, or they typed on it. A tower takes nothing of that back.
    pub fn touched(&self) -> bool {
        self.state != State::Open || self.hold.is_some() || self.back.is_some() || !self.asked_back.is_empty() || !self.nobodys.is_empty() || !self.notes.is_empty()
    }

    /// On hold: out of the count and never told (see `Hold`).
    pub fn held(&self) -> bool {
        self.hold.is_some()
    }

    /// Whether it is over once `space` has no session left, or (`merges`) is closed: not what a session asks,
    /// nor a merge the user put on hold, back from it or not, nor another card of such a PR (`PrRef::held`). The
    /// tower closes a space that has nothing else open by itself, and their "not now" doesn't end with that: the
    /// tower doesn't merge it any more, so without a card nobody would.
    pub fn over_with(&self, space: &str, merges: bool) -> bool {
        self.in_space(space) && !self.kind.asks() && (self.kind != Kind::Merge || merges && !self.held() && self.back.is_none() && !self.prs.iter().any(|r| r.held))
    }

    /// On hold by the tower's own doing (it waits for its merge card, or a
    /// review), not on the user's word, which a tower may pass on.
    pub fn held_by_itself(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| h.by == "tower" && [MERGE_RAISE_WAITS, REVIEW_WAITS].contains(&h.reason.as_str()))
    }

    /// On hold on the user's word, and no merge card: what a session or a tower asks.
    pub fn asks_on_hold(&self) -> bool {
        self.kind != Kind::Merge && self.held() && !self.held_by_itself()
    }

    /// What it asks, with its answers and its message, speaks of a merge that may be to come. (In other words than
    /// "merge" only where it or its message names a PR; where only its message has them, in one sentence.)
    pub fn speaks_of_a_merge(&self) -> bool {
        self.asks_of_a_merge() || !self.tells().is_empty()
    }

    /// The sentences of its message that name a PR and speak of its merge in other words: "#61 can land now." One that
    /// goes on about the PR of the one before it is one with that, and so on: "#61 is green. It was read twice. It can
    /// land now." (A prompt's message is its command, which says nothing of the kind.)
    fn tells(&self) -> Vec<String> {
        const GOES_ON: [&str; 13] = ["it", "they", "both", "this", "that", "er", "sie", "es", "beide", "ready", "ok", "okay", "good"];
        let all = if self.kind == Kind::Permission { vec![] } else { message_sentences(self.read()) };
        let (mut before, mut out) = (String::new(), vec![]);
        for s in all {
            let names = named_prs(&s) != Default::default();
            let first = s.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).unwrap_or_default().to_lowercase();
            let goes_on = !names && GOES_ON.contains(&first.as_str());
            if brings_in(&s) && (names || goes_on && !before.is_empty()) {
                out.push(if names { s.clone() } else { format!("{before} {s}") });
            }
            before = match () {
                _ if names => s,
                _ if goes_on => before,
                _ => String::new(),
            };
        }
        out
    }

    fn asks_of_a_merge(&self) -> bool {
        let asks = || self.answers_say().chain([self.title.as_str()]);
        let names = |text: &str| named_prs(text) != Default::default();
        asks().chain([self.read()]).any(speaks_of_a_merge) || asks().any(brings_in) && asks().chain([self.read()]).any(names)
    }

    /// What its answers say, and what they send.
    fn answers_say(&self) -> impl Iterator<Item = &str> {
        self.options.iter().flat_map(|o| [o.label.as_str(), o.text.as_str(), o.picks.as_str()]).chain(self.sends.iter().map(|s| s.text.as_str()))
    }

    /// The open PRs of `prs` whose merge this asks for, to hold them with it. (Not for the user's yes: that is
    /// `merge_asked`, which is sure of what it takes. Here a PR too many waits for the user's press, and one too few
    /// is merged against their word.) The one it asks for, when that is sure (`asks_just_that_merge`) and it is known. Else,
    /// when it speaks of a merge at all, each one it, its message or an answer names and each open one of its sessions; of
    /// its space too, when it names none of those and its sessions have none. And one it or an answer names in another
    /// question ("which colour for the door in #61?"), or its message in one sentence with other words for a merge ("#61
    /// can land now").
    pub fn merges_meant<'a>(&self, prs: &'a [Pr]) -> Vec<&'a Pr> {
        self.merge_meant(prs).0
    }

    /// The merge it surely asks for is made: that PR. Nothing is left that waits with it. (Closed without that, its
    /// work may be in another one by now.)
    pub fn merge_made<'a>(&self, prs: &'a [Pr]) -> Vec<&'a Pr> {
        self.merge_meant(prs).1
    }

    /// `merges_meant`, or `merge_made`: at most one of them has any.
    fn merge_meant<'a>(&self, prs: &'a [Pr]) -> (Vec<&'a Pr>, Vec<&'a Pr>) {
        let here = |p: &Pr| self.space.is_some() && space_part(p.space.as_deref()) == space_part(self.space.as_deref());
        let own = |p: &Pr| !p.session.is_empty() && self.sessions.iter().any(|w| w.address == p.session);
        // (A number is one of its sessions, else of its space. `far`: else of its repos, whoever's. While no PR of these is
        // known, a question about a merge may mean that of any repo.)
        let repos: Vec<&str> = prs.iter().filter(|p| own(p) || here(p)).map(|p| p.repo.as_str()).collect();
        let there = |p: &Pr| repos.contains(&p.repo.as_str()) || repos.is_empty() && self.speaks_of_a_merge();
        let named = |text: &str, far: bool| -> Vec<&'a Pr> {
            let (links, numbers) = named_prs(text);
            let mut out: Vec<&Pr> = prs.iter().filter(|p| links.contains(&p.key().to_lowercase())).collect();
            for n in &numbers {
                let with = |of: &dyn Fn(&Pr) -> bool| prs.iter().filter(|p| p.number == *n && of(p)).collect::<Vec<_>>();
                let found = [with(&own), with(&here), with(&|p| far && there(p))];
                out.extend(found.into_iter().find(|f| !f.is_empty()).unwrap_or_default());
            }
            out
        };
        // The open ones, each once.
        let open = |all: Vec<&'a Pr>| {
            let mut out: Vec<&Pr> = vec![];
            for p in all.into_iter().filter(|p| p.open()) {
                if !out.iter().any(|o| o.key() == p.key()) {
                    out.push(p);
                }
            }
            out
        };
        let answers = || self.answers_say().flat_map(|a| named(a, true));
        let asked = named(&self.title, false);
        let speaks = self.asks_of_a_merge();
        let asks = speaks_of_a_merge(&self.title) || brings_in(&self.title);
        let sure = |p: &&Pr| asks && asks_just_that_merge(&self.title, p, &[]) && self.answers_say().all(|a| is_of_that_merge(a, p));
        // (Cut off, what it asks may name another.)
        let whole = self.tabs <= 1 && !self.title.contains('…') && !self.title.contains("...");
        if !speaks {
            return (open(asked.into_iter().chain(answers()).chain(self.tells().iter().flat_map(|s| named(s, true))).collect()), vec![]);
        }
        if whole && asked.iter().any(|p| p.open() && sure(p)) {
            return (open(asked), vec![]);
        }
        if whole && !asked.is_empty() && asked.iter().all(|p| p.state == "merged" && sure(p)) {
            return (vec![], asked);
        }
        // (Here each PR it may be waits, so its own number is looked for as an answer's is.)
        let mut meant = named(&self.title, true);
        meant.extend(self.tells().iter().flat_map(|s| named(s, true)));
        meant.extend(answers());
        meant.extend(named(self.read(), false));
        meant.extend(prs.iter().filter(|p| own(p)));
        // (One from elsewhere is more of them, whatever names it: those here wait as if nothing had.)
        let its = named(&self.title, false).into_iter().chain(named(self.read(), false)).chain(prs.iter().filter(|p| own(p)));
        if !its.into_iter().any(|p| p.open()) {
            meant.extend(prs.iter().filter(|p| here(p)));
        }
        (open(meant), vec![])
    }

    /// The merge of `pr` waits with it: the user has it on hold. (What asks for a merge and wasn't looked up yet
    /// holds each PR it may mean.)
    pub fn holds(&self, pr: &Pr) -> bool {
        let Some(h) = &self.hold else { return false };
        let key = pr.key();
        match &h.merges {
            _ if self.kind == Kind::Merge => self.prs.iter().any(|p| p.key == key),
            Some(keys) => keys.contains(&key),
            None => self.asks_on_hold() && !h.pressed.contains(&key) && !self.merges_meant(std::slice::from_ref(pr)).is_empty(),
        }
    }

    /// The PRs whose merge waits with it, as far as they are known.
    pub fn held_keys(&self) -> Vec<String> {
        match &self.hold {
            Some(_) if self.kind == Kind::Merge => self.prs.iter().map(|p| p.key.clone()).collect(),
            Some(h) => h.merges.clone().unwrap_or_default(),
            None => vec![],
        }
    }

    /// What it is about, all of it.
    pub fn read(&self) -> &str {
        if self.full.is_empty() { &self.detail } else { &self.full }
    }

    /// What it is about is `text` now (`end`: as `detail_cut` takes it).
    pub fn set_detail(&mut self, text: &str, end: bool) {
        (self.detail, self.full) = (detail_cut(text, end), full_cut(text, end));
    }

    /// The words the raised choice `o` sends in place of a sentence made from
    /// its label (`act`). None: that sentence. (The tower's own cards keep a
    /// code there and send nothing. What a button of an account-wide card
    /// would send was written for one session, so its label goes out.)
    fn own_words<'a>(&self, o: &'a Opt) -> Option<&'a str> {
        let raised = matches!(self.kind, Kind::Choice | Kind::Raised) && !towers_own(&self.why) && !self.key.starts_with("account:");
        Some(o.text.as_str()).filter(|t| raised && !t.is_empty())
    }

    /// What each button of the open card sends that it doesn't say itself, in
    /// their order. Read off what the press does (`act`), so nothing goes out
    /// that the card can't show, whoever gave the answers.
    pub fn sends_now(&self) -> Vec<Sends> {
        if !matches!(self.state, State::Open | State::Answering) {
            return vec![];
        }
        let own = matches!(self.kind, Kind::Choice | Kind::Raised | Kind::Failed);
        let account = self.key.starts_with("account:");
        let of = |(n, o): (usize, &Opt)| {
            let (text, note) = match act(self, &json!({ "choice": n }), true).ok()? {
                // (Else the sentence made from its label, which says no more.)
                Act::Send { text, .. } if account || self.own_words(o).is_some() => (text, ""),
                Act::Requeue { text, .. } => (again(&text), ""),
                // (A revision's two buttons say what they do.)
                Act::Plan { question, answer, .. } if !question.starts_with("rev:") => (answer, ""),
                Act::ClaudeCode { version, look: true, .. } => (crate::claude_code::finding_of(&version, self.read(), "").what, crate::claude_code::LOOK_DOES),
                _ => return None,
            };
            Some(Sends { choice: Some(n), ..Sends::more("", &o.label, text, note)? })
        };
        let options = self.options.iter().enumerate().filter(|_| own).filter_map(of);
        self.sends.iter().cloned().chain(options).chain(self.prs.iter().filter_map(|p| p.repair.clone())).collect()
    }

    /// Whether answer `n` still sends what its card showed: `shown`, the text
    /// of its entry there (`""`: it had none), or a list with each question's.
    pub fn sends_still(&self, n: usize, shown: &Value) -> bool {
        let shown = shown.as_array().cloned().unwrap_or_else(|| vec![shown.clone()]);
        let now: Vec<Value> = self.sends_now().into_iter().filter(|s| s.choice == Some(n)).map(|s| json!(s.text)).collect();
        shown.into_iter().filter(|t| t != "").eq(now)
    }

    /// How it stands now, as far as a hold minds (`Hold::seen`).
    pub fn seen(&self) -> Seen {
        Seen { prs: self.prs.iter().map(|p| (p.key.clone(), p.sha.clone(), p.checks.clone())).collect(), count: self.count, title: self.title.clone(), detail: self.detail.clone() }
    }

    /// What changed since it stood as `was`, in words; None: nothing a hold
    /// minds (its PRs' reviews and scores may move meanwhile).
    pub fn update_since(&self, was: &Seen) -> Option<String> {
        let mut said: Vec<String> = vec![];
        for p in &self.prs {
            match was.prs.iter().find(|(k, _, _)| *k == p.key) {
                None => said.push(format!("{} joined it", p.short())),
                Some((_, sha, checks)) => {
                    if !sha.is_empty() && !p.sha.is_empty() && *sha != p.sha {
                        said.push(format!("PR #{} has new commits", p.number));
                    } else if *checks != p.checks {
                        said.push(match p.checks.as_str() {
                            "pass" => format!("PR #{}'s checks pass now", p.number),
                            "fail" => format!("PR #{}'s checks fail now", p.number),
                            "pending" => format!("PR #{}'s checks run again", p.number),
                            _ => format!("PR #{}'s checks changed", p.number),
                        });
                    }
                }
            }
        }
        // (A blocked session is seen again at every new status line: only what it shows counts.)
        if said.is_empty() && self.count > was.count && self.kind != Kind::Blocked {
            said.push("it came up again".into());
        }
        if said.is_empty() && self.title != was.title {
            said.push("what it asks changed".into());
        }
        // (Not a prompt's countdown, which another time stands in at every look, nor that it is over. But one line more
        // is: a prompt's own lines stand here where its command isn't known, and the next one can end the same.)
        let steady = |s: &str| crate::questions::steady(s).trim().to_string();
        if said.is_empty() && steady(&self.detail) != steady(&was.detail) && !self.detail.trim().is_empty() {
            said.push("it has more to read".into());
        }
        (!said.is_empty()).then(|| said.join("; "))
    }

    /// The option the tower would pick.
    pub fn pick(&self) -> Option<&Opt> {
        self.options.iter().find(|o| o.pick)
    }

    /// The sessions blocked on it now.
    pub fn waiting(&self) -> usize {
        self.sessions.iter().filter(|w| w.waiting).count()
    }

    /// When it asked last: as it came, or as it came back.
    pub fn asked_ms(&self) -> u64 {
        self.first_ms.max(self.again.as_ref().map_or(0, |a| a.at_ms))
    }

    /// Sessions waiting x how long they have (in ms, so a minute is not a step).
    pub fn weight(&self, now: u64) -> u64 {
        self.waiting() as u64 * now.saturating_sub(self.first_ms)
    }

    /// In `space` (any case); a decision in no space is in none.
    pub fn in_space(&self, space: &str) -> bool {
        self.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space.trim()))
    }

    /// As the state, `tower decisions` and the phone carry it. `muted`: its
    /// space is muted (it is out of the main queue and the orb's count).
    pub fn view(&self, muted: bool) -> Value {
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .map(|w| {
                let mut v = json!({ "address": w.address, "name": w.name, "waiting": w.waiting });
                if let Some(q) = &w.question_id {
                    v["question_id"] = json!(q);
                }
                v
            })
            .collect();
        let options: Vec<Value> = self
            .options
            .iter()
            .map(|o| {
                let mut v = json!({ "label": o.label, "why": o.why, "pick": o.pick });
                // (The same label can stand there with other words behind it: the open card tells them apart.)
                if !o.text.trim().is_empty() {
                    v["text"] = json!(o.text);
                }
                if !o.was.is_empty() {
                    v["was"] = json!(o.was);
                }
                v
            })
            .collect();
        // A long title shows its decision, in the short line made of it, else as much of it as
        // reads whole; the rest (all of it, when the headline is other words) leads the detail.
        let (title, rest) = crate::gist::headline(self);
        let detail = match (rest.is_empty(), self.detail.trim().is_empty()) {
            (true, _) => self.detail.clone(),
            (false, true) => rest,
            (false, false) => format!("{rest}\n\n{}", self.detail),
        };
        // (What a PR's own button sends stands with what the others do.)
        let prs: Vec<PrRef> = self.prs.iter().map(|p| PrRef { repair: None, ..p.clone() }).collect();
        let mut v = json!({
            "id": self.id,
            "key": self.key,
            "kind": self.kind.word(),
            "space": self.space,
            "sessions": sessions,
            "waiting": self.waiting(),
            "title": title,
            "title_full": self.title,
            "asked": crate::gist::own(self),
            "also": self.also,
            "detail": detail,
            "summary": crate::gist::summary(self),
            "full": crate::gist::more(self),
            "sends": self.sends_now(),
            "why": self.why,
            "does": crate::stakes::does(self),
            "options": options,
            "scores": self.scores,
            "pick": self.pick().map(|o| o.label.clone()),
            "prs": prs,
            "question_id": self.question_id,
            "task": self.task,
            "first_ms": self.first_ms,
            "last_ms": self.last_ms,
            "count": self.count,
            "state": self.state.word(),
            // Once it is over: what it was answered with (or why it ended), and when.
            "answer": Some(self.answer.as_str()).filter(|a| !a.is_empty()),
            "by": Some(self.by.as_str()).filter(|b| !b.is_empty()),
            "closed_ms": self.closed_ms,
            "muted": muted,
            "hold": self.hold.as_ref().map(|h| json!({ "reason": h.reason, "by": h.by, "since_ms": h.since_ms, "until_prs": h.until_prs, "merges": h.merges.as_ref().filter(|m| !m.is_empty()) })),
            "back": self.back.as_ref().map(|b| json!({ "why": b.why, "at_ms": b.at_ms })),
            "again": self.again.as_ref().map(|b| json!({ "why": b.why, "at_ms": b.at_ms })),
            "asked_back": self.asked_back.iter().filter(|a| !a.reading).map(AskedBack::view).collect::<Vec<_>>(),
            "notes": self.notes,
            "too": self.too,
        });
        // (Left out when it isn't so, as in its question set.)
        if self.cut {
            v["cut"] = json!(true);
        }
        v
    }

    /// One line for `tower decisions` on a terminal.
    pub fn row(&self) -> String {
        let who: Vec<&str> = self.sessions.iter().map(|w| if w.name.is_empty() { w.address.as_str() } else { w.name.as_str() }).collect();
        let pick = self.pick().map(|o| format!("  (pick: {})", o.label)).unwrap_or_default();
        // One that is over: how, and with what.
        let over = match (self.closed_ms, self.answer.trim()) {
            (Some(_), "") => format!("  -> {}", self.state.word()),
            (Some(_), a) if !self.by.is_empty() => format!("  -> {}: {} (by {})", self.state.word(), clip(a, 80), self.by),
            (Some(_), a) => format!("  -> {}: {}", self.state.word(), clip(a, 80)),
            _ => String::new(),
        };
        format!(
            "{}  {:<10} {:<16} {} waiting, {}  {}{}{}{over}",
            self.id,
            self.kind.word(),
            clip(self.space.as_deref().unwrap_or("-"), 16),
            self.waiting(),
            crate::phone::ago(self.first_ms),
            clip(&self.title, 120),
            if who.is_empty() { String::new() } else { format!("  [{}]", who.join(", ")) },
            pick
        )
    }
}

/// The tower's own cards, by their `why`: an answer there is something the
/// tower does itself (or the user), and no session is sent words.
fn towers_own(why: &str) -> bool {
    [REOPEN_WHY, ACCOUNTS_WHY, PLAN_WHY, HERDR_WHY, DISK_WHY, UNREAD_WHY, RESTART_WHY, ALWAYS_WHY, CLAUDE_CODE_WHY].contains(&why)
}

/// What the session of a failed task hears when it is to try again (`text`:
/// more words for it), in the user's words: the queue takes the same
/// instruction again for a retry of its own.
pub fn again(text: &str) -> String {
    if text.is_empty() { ONCE_MORE.into() } else { format!("{THEY_SAY}{text}") }
}

/// What the user always decides, whatever rule there is: deploys and
/// releases, deletes, production data, secrets, money. True when `text`
/// (a decision's title, why it is the user's, the answer given) is about one.
pub fn always_yours(text: &str) -> bool {
    // Words as they are, and words by how they begin ("deploys", "deleting", "pricing").
    const WORDS: &[&str] = &[
        "prod", "production", "key", "keys", "pay", "pays", "paid", "paying", "payment", "payments", "buy", "buying", "drop", "drops", "dropped", "dropping", "wipe", "wipes", "wiped", "wiping",
        // The same things as they are said at a shell or in passing: `rm -rf`, a force push, `reset --hard`, "ship it", "go live", `.env`.
        "rm", "force", "forced", "reset", "resets", "ship", "ships", "shipped", "shipping", "live", "main", "master", "env", "apikey", "creds", "passwd",
    ];
    const STEMS: &[&str] = &[
        "deploy", "redeploy", "releas", "publish", "delet", "remov", "destroy", "truncat", "overwrit", "secret", "token", "password", "credential", "money", "billing", "invoic", "pric",
        "charg", "refund", "purchas", "eras", "purg", "migrat", "rollout", "rollback", "push",
    ];
    let lower = text.to_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|w| WORDS.contains(&w) || STEMS.iter().any(|stem| w.strip_prefix(stem).is_some_and(|rest| rest.len() <= 5)))
        || crate::spend::spends(text)
}

/// What the user would say to make the answer they just gave a standing
/// rule: asked of the tower as any request, and the tower adds a behavior
/// (`tower behavior add`) in those words. `space`: where it was asked.
pub fn rule_request(space: Option<&str>, title: &str, answer: &str) -> String {
    let flat = |s: &str, n: usize| {
        let t = s.split_whitespace().collect::<Vec<_>>().join(" ").replace('"', "'");
        let t = t.trim().trim_end_matches('.').to_string();
        if t.chars().count() > n { format!("{}…", t.chars().take(n).collect::<String>().trim_end()) } else { t }
    };
    let whose = match space.map(str::trim).filter(|s| !s.is_empty()) {
        Some(space) => format!("a session in {space}"),
        None => "a session".to_string(),
    };
    format!("Make this a rule: when {whose} asks \"{}\", answer \"{}\" without asking me.", flat(title, 200), flat(answer, 200))
}

/// The rule an answered decision can be made into (`rule_request`), or None
/// when it is not offered: only for what a session asked (`question`) and a
/// choice the tower raised (`choice`), with an answer in words, and never
/// for what the user always decides (`always_yours`): no merge, no
/// permission, no failed task, nothing about a deploy, a delete, production
/// data, secrets or money.
pub fn rule_for(kind: Kind, why: &str, title: &str, space: Option<&str>, answer: &str) -> Option<String> {
    if !matches!(kind, Kind::Question | Kind::Choice) || answer.trim().is_empty() || title.trim().is_empty() {
        return None;
    }
    // What to put back after a restart, and waiting for an account's reset, are asked each time.
    if towers_own(why) {
        return None;
    }
    if always_yours(title) || always_yours(why) || always_yours(answer) {
        return None;
    }
    Some(rule_request(space, title, answer))
}

/// A decision as the user hears it: who it is about (`name`, when known),
/// what is asked, and what the tower would pick.
pub fn said(name: &str, what: &str, pick: Option<&str>) -> String {
    let what = what.trim().trim_end_matches('.');
    let line = if name.trim().is_empty() { what.to_string() } else { format!("{} needs you: {what}", name.trim()) };
    match pick.map(|p| p.trim().trim_end_matches('.')).filter(|p| !p.is_empty()) {
        Some(pick) => format!("{line}{} I'd say: {pick}", if line.ends_with('?') { "" } else { "." }),
        None => line,
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>().trim_end())
    }
}

/// A decision's `detail`: `text` trimmed and cut to about `DETAIL`
/// characters with an ellipsis. `end`: keep its end (a message that asks
/// something asks it last).
pub fn detail_cut(text: &str, end: bool) -> String {
    let t = text.trim();
    if t.chars().count() <= DETAIL {
        return t.to_string();
    }
    if end {
        let n = t.chars().count();
        format!("…{}", t.chars().skip(n - (DETAIL - 1)).collect::<String>().trim_start())
    } else {
        clip(t, DETAIL)
    }
}

/// All of a text `detail_cut` cuts, up to `READ` characters; empty when it cuts nothing.
pub fn full_cut(text: &str, end: bool) -> String {
    let t = text.trim();
    match t.chars().count() {
        n if n <= DETAIL => String::new(),
        n if n <= READ => t.to_string(),
        _ if end => crate::gist::end_of(t, READ),
        _ => clip(t, READ),
    }
}

/// What a question set's decision shows as its detail: the command a
/// permission or an approval would run, the plan to approve, the message
/// that asks (its end).
pub fn detail_of(set: &QuestionSet) -> String {
    detail_cut(&set.detail, set.kind == "text")
}

/// A decision's id (`d` and 12 hex digits), not a question set's or a session's address.
pub fn is_id(s: &str) -> bool {
    s.len() == 13 && s.starts_with('d') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn id_of(key: &str, first_ms: u64) -> String {
    format!("d{}", &crate::daemon::lan::auth::sha256_hex(format!("{key}|{first_ms}").as_bytes())[..12])
}

/// A line as a key has it: lowercase, punctuation and whitespace collapsed,
/// so the same thing asked twice reads the same.
pub fn normalise(text: &str) -> String {
    let mut out = String::new();
    for w in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w.to_lowercase());
    }
    out.chars().take(KEY_TEXT).collect()
}

fn space_part(space: Option<&str>) -> String {
    space.unwrap_or("").trim().to_lowercase()
}

/// What a session asks: its space and the question's words.
pub fn ask_key(space: Option<&str>, text: &str) -> String {
    format!("ask:{}:{}", space_part(space), normalise(text))
}

/// A question's or a raise's key without the session put behind it when
/// another card had the same words already (`Book::free_key`).
fn words_key(key: &str) -> &str {
    match key.rsplit_once(" @") {
        Some((words, session)) if ["ask:", "raise:", "account:"].iter().any(|k| key.starts_with(k)) && !session.contains([' ', ':']) => words,
        _ => key,
    }
}

/// What a turn ended on, by what it asks (`questions::turn_asks`): the
/// same again is the same decision, anything else in it is another one.
fn turn_key(space: Option<&str>, asks: &str) -> String {
    let mut short: String = asks.chars().take(KEY_TEXT).collect();
    if short.len() < asks.len() {
        short = format!("{short} {}", &crate::daemon::lan::auth::sha256_hex(asks.as_bytes())[..12]);
    }
    format!("ask:{}:{short}", space_part(space))
}

/// The merges of one repo in one space.
pub fn merge_key(space: Option<&str>, repo: &str) -> String {
    format!("merge:{}:{}", space_part(space), repo.trim().to_lowercase())
}

/// `tower raise`: its space and the line.
pub fn raise_key(space: Option<&str>, line: &str) -> String {
    format!("raise:{}:{}", space_part(space), normalise(line))
}

/// The providers whose account-wide trouble reaches every space at once.
const PROVIDERS: &[&str] = &["github", "vercel", "aws", "openai", "anthropic", "stripe", "sentry", "youtrack", "npm", "cloudflare", "supabase", "google"];

/// An account-wide cause a raise is about, whatever space raised it and in
/// whatever words: one provider's billing (failed payments, a spending
/// limit), an expired or revoked token, or an outage. `github:billing`,
/// `vercel:token`, `github:outage`; None for anything else.
pub fn account_cause(text: &str, detail: &str) -> Option<String> {
    let flat = format!(" {} ", normalise(&format!("{text} {detail}")));
    let has = |w: &str| flat.contains(&format!(" {w} "));
    let any = |ws: &[&str]| ws.iter().any(|w| has(w));
    // GitHub Actions is GitHub's.
    let ci = any(&["ci", "workflow", "workflows", "runner", "runners", "job", "jobs", "checks", "check"]);
    let provider = PROVIDERS.iter().find(|p| has(p)).copied().or_else(|| (has("actions") && ci).then_some("github"))?;
    // Billing that stops the account, not a billing page or feature.
    let cause = if any(&["spending limit", "payment failed", "payments failed", "payments have failed", "payment has failed", "out of credits", "credit balance is too low", "quota exceeded", "past due", "card declined", "billing issue", "billing problem", "billing needs fixing", "billing is failing"]) {
        "billing"
    } else if any(&["token", "tokens", "credentials", "api key", "gh auth", "pat"]) && any(&["expired", "expires", "revoked", "invalid", "bad credentials", "401", "unauthorized"]) {
        "token"
    } else if any(&["outage", "is down", "are down", "degraded", "incident", "unavailable", "githubstatus", "status page"]) {
        "outage"
    } else {
        return None;
    };
    Some(format!("{provider}:{cause}"))
}

/// What every session on an account-wide card hears behind the user's answer: the same for all, so
/// that nobody is sent words the user didn't read. The line and the button were one session's
/// ("Merge #14 without its checks?"): a yes to them is no yes to what another one wants.
const ACCOUNT_WIDE_THEN: &str = " Several sessions hear this. It answers only what is quoted, and is no yes to anything of yours that isn't named there: ask for that on its own. Once the cause is out of the way, start again what it stopped of yours (a CI check that never ran: `gh run rerun <its run id> --repo <its repo>`) and report the result.";

/// One decision for an account-wide cause, across every space (`account_cause`).
pub fn account_key(cause: &str) -> String {
    format!("account:{cause}")
}

/// The line under a blocked card's title: how the user answers what its
/// session shows (nothing typed on the card reaches it).
pub fn blocked_hint(title: &str) -> &'static str {
    if title.starts_with(crate::daemon::asks::LOGIN_AGAIN) {
        "Log in again in the session: run /login there. Nothing typed here reaches it."
    } else if title.starts_with("Asks whether to trust its folder") {
        "Answer it in the session: nothing typed here reaches it."
    } else {
        "The tower can't read what it shows: answer it in the session."
    }
}

/// A session blocked on what the tower can't read: one decision per session.
pub fn blocked_key(space: Option<&str>, address: &str) -> String {
    format!("blocked:{}:{}", space_part(space), address.trim())
}

/// A task that failed twice: its space and the task.
pub fn failed_key(space: Option<&str>, task: &str) -> String {
    format!("failed:{}:{}", space_part(space), task.trim())
}

// ---- from a question set ----

/// What an escalated question set asks, as its decision has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    pub key: String,
    /// Its risk and confidence (`crate::scoring`), shown on its card.
    pub scores: Option<crate::scoring::Scores>,
    pub kind: Kind,
    pub space: Option<String>,
    /// Its session, with the set's id.
    pub who: Who,
    /// What a turn ended on, not a dialog its session stands still at.
    pub turn_end: bool,
    pub title: String,
    /// What it asked first, when `title` says it in other words.
    pub asked: String,
    /// The tower's words for it, when `title` keeps its own.
    pub also: String,
    /// What it asks with the sentence before it, for a title beside another
    /// card on the same words (`questions::asks_line`).
    pub line: String,
    /// The set's detail, as the decision shows it (`detail_of`).
    pub detail: String,
    /// All of it, when that is cut (a message whole, not only its end).
    pub full: String,
    /// The shell command it would run, what it does (once read), and whether it is being read.
    pub run: Option<Run>,
    pub does: Option<crate::command::Says>,
    pub reading: bool,
    pub why: String,
    pub cut: bool,
    pub options: Vec<Opt>,
    /// What they send beyond their labels (`sends_of`). A permission's has none.
    pub sends: Vec<Sends>,
    pub tabs: usize,
    /// Its answer is going in.
    pub answering: bool,
    pub at_ms: u64,
    /// The set this one replaces (the same dialog, read again).
    pub replaces: Option<String>,
}

/// The words that make two question sets the same question: what a message
/// or dialog asks; for a menu its title and what it is about (another
/// command or plan is another decision).
fn question_text(set: &QuestionSet) -> String {
    match set.kind.as_str() {
        "text" | "claude-ask" => {
            let asked: Vec<&str> = set.tabs.iter().map(|t| t.question.trim()).filter(|q| !q.is_empty()).collect();
            if asked.is_empty() { set.title.clone() } else { asked.join(" | ") }
        }
        _ if set.detail.trim().is_empty() => set.title.clone(),
        _ => format!("{} {}", set.title, &crate::daemon::lan::auth::sha256_hex(set.detail.trim().as_bytes())[..8]),
    }
}

/// The options of a question set's decision: the tower's recommendations
/// (the first is its pick; for several questions, one answer to each); else
/// a menu's own options, with no pick.
pub fn options_of(set: &QuestionSet) -> Vec<Opt> {
    let tabs = set.tabs.len();
    if let Some(recs) = &set.recommendations {
        let of = |t: usize| recs.iter().find(|r| r.tab == t).map(|r| r.options.as_slice()).unwrap_or(&[]);
        let n = (0..tabs).map(|t| of(t).len()).min().unwrap_or(0);
        // The dialog's own words for what a recommendation picks there (one number, or several to tick).
        let picks = |t: usize, r: &crate::questions::Rec| -> Vec<String> {
            let picked = picked(set, t, r).map(|(there, _)| there).unwrap_or_default();
            picked.into_iter().filter(|l| l != r.label.trim()).collect()
        };
        // What the answers to several questions were called first, under what they are called now.
        let was = |i: usize| -> String {
            let first = |t: usize| Some(of(t)[i].was.trim()).filter(|w| !w.is_empty());
            if (0..tabs).all(|t| first(t).is_none()) { String::new() } else { (0..tabs).map(|t| first(t).unwrap_or(of(t)[i].label.trim())).collect::<Vec<_>>().join(" · ") }
        };
        let why = |i: usize| -> String {
            let (one, was) = (&of(0)[i], was(i));
            if tabs < 2 || was.is_empty() {
                return one.why.clone();
            }
            let reason = if one.was.is_empty() { one.why.as_str() } else { one.why.split_once('\n').map_or("", |(_, r)| r) };
            format!("{}\n{reason}", crate::codes::first_called(&was)).trim_end().to_string()
        };
        if n > 0 {
            return (0..n)
                .map(|i| Opt {
                    label: (0..tabs).map(|t| of(t)[i].label.trim()).collect::<Vec<_>>().join(" · "),
                    why: why(i),
                    was: was(i),
                    pick: i == 0,
                    answers: Value::Array((0..tabs).map(|t| json!({ "tab": t, "choice": of(t)[i].choice })).collect()),
                    picks: (0..tabs).flat_map(|t| picks(t, &of(t)[i])).collect::<Vec<_>>().join(" · "),
                    text: String::new(),
                })
                .collect();
        }
    }
    match set.tabs.as_slice() {
        [tab] if set.kind != "text" && !tab.multi => tab
            .options
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let (label, why) = crate::questions::own_button(set, tab, i);
                Opt { label, why, answers: json!([{ "tab": 0, "choice": i }]), ..Default::default() }
            })
            .collect(),
        _ => vec![],
    }
}

/// What the recommendation `r` picks in the dialog's question `t`, in the
/// dialog's words, and what it types there: read as its press reads it
/// (`questions::pick_of`), whatever form it was written in.
fn picked(set: &QuestionSet, t: usize, r: &crate::questions::Rec) -> Option<(Vec<String>, Option<String>)> {
    let tab = set.tabs.get(t)?;
    let answer = crate::questions::Answer { tab: t, choice: r.choice.clone(), attachments: vec![] };
    let p = crate::questions::pick_of(&answer, tab).ok()?;
    Some((p.options.iter().map(|i| tab.options[*i].label.trim().to_string()).collect(), p.other))
}

/// What the tower's answers to a question or a prompt send where that isn't
/// their label (`Sends::more`): the words they type, or what they pick in its
/// dialog, as a button with its own words says it (`questions::own_button`).
/// In the order of the questions, whatever order the tower answered them in. Of
/// each question's every answer, as the card shows them (`options_of` keeps
/// only those all its questions have).
fn sends_of(set: &QuestionSet) -> Vec<Sends> {
    let of = |t: usize, n: usize, r: &crate::questions::Rec| {
        let tab = set.tabs.get(t)?;
        let answer = crate::questions::Answer { tab: t, choice: r.choice.clone(), attachments: vec![] };
        let p = crate::questions::pick_of(&answer, tab).ok()?;
        let says = |l: &str| crate::questions::says_there(set, tab, l).to_string();
        let picks = p.options.iter().map(|i| says(&crate::questions::own_button(set, tab, *i).0));
        let sent = picks.chain(p.other).collect::<Vec<_>>().join(" · ");
        let more = Sends::more(if set.tabs.len() > 1 { &tab.question } else { "" }, &says(&r.label), sent, "")?;
        Some(Sends { tab: Some(t), choice: Some(n), label: r.label.trim().into(), ..more })
    };
    let recs = set.recommendations.as_deref().unwrap_or_default();
    let by_question = (0..set.tabs.len()).filter_map(|t| recs.iter().find(|r| r.tab == t));
    by_question.flat_map(|r| r.options.iter().enumerate().filter_map(move |(n, o)| of(r.tab, n, o))).collect()
}

/// A question decision's title: what its dialog asks now. With several
/// questions, the one it is on (else the first still open), and how many
/// more are open; those the user answered in the terminal already say so;
/// all of them answered there: only Submit is left.
fn question_title(set: &QuestionSet) -> String {
    let asked = |t: &crate::questions::Tab| t.question.trim().to_string();
    let first = set.tabs.first().map(asked).filter(|q| !q.is_empty()).unwrap_or_else(|| set.title.trim().to_string());
    let n = set.tabs.len();
    if n < 2 {
        return first;
    }
    let there = crate::questions::answered_there(set).len();
    let open: Vec<usize> = (0..n).filter(|i| !set.tabs[*i].answered).collect();
    let cur = open.iter().copied().find(|i| *i == set.current_tab).or_else(|| open.iter().copied().find(|i| *i > set.current_tab)).or(open.first().copied());
    let Some(cur) = cur else {
        return format!("All {n} answered in the terminal, not submitted yet: {first}");
    };
    let q = Some(asked(&set.tabs[cur])).filter(|q| !q.is_empty()).unwrap_or(first);
    match (open.len() - 1, there) {
        (0, 0) => q,
        (more, 0) => format!("{q} (and {more} more)"),
        (0, there) => format!("{q} ({there} answered in the terminal)"),
        (more, there) => format!("{q} (and {more} more; {there} answered in the terminal)"),
    }
}

/// The words the questions of `set` have beside those on top: what each
/// asked first (`was`), or the tower's for it (`also`). One question's own,
/// or each one's in a line with its number.
fn other_words(set: &QuestionSet, of: fn(&crate::questions::Tab) -> &String) -> String {
    match set.tabs.as_slice() {
        [one] => of(one).clone(),
        many => many.iter().enumerate().filter(|(_, t)| !of(t).is_empty()).map(|(i, t)| format!("({}) {}", i + 1, of(t))).collect::<Vec<_>>().join("\n"),
    }
}

/// A question set that is the user's to answer, as a decision sees it. None:
/// the tower answers it, nobody has decided yet, or its answers are still
/// being read (`coming`).
pub fn asked(set: &QuestionSet) -> Option<Asked> {
    use crate::daemon::card::{Decision as Decided, Phase};
    if set.coming.is_some() || set.state.decision != Decided::Escalated || matches!(set.state.phase, Phase::Closed { .. } | Phase::Dismissed) {
        return None;
    }
    let kind = match set.kind.as_str() {
        "text" | "claude-ask" => Kind::Question,
        _ => Kind::Permission,
    };
    let title = match kind {
        Kind::Question => question_title(set),
        _ => set.title.clone(),
    };
    let run = match set.command.is_empty() {
        false => Some(Run { command: set.command.clone(), whole: true, dir: set.dir.clone() }),
        // (Codex asks about edits in such a menu too: only its `$ ` line is a command.)
        true if set.kind == "codex-menu" && !set.detail.lines().any(|l| l.trim_start().starts_with("$ ")) => None,
        true => crate::questions::shell_command(set).filter(|c| !c.trim().is_empty()).map(|command| Run { command, ..Default::default() }),
    };
    // What the card shows on request: the command itself when all of it is known, else what its prompt shows.
    let text = match &run {
        Some(r) if r.whole => &r.command,
        _ if set.message.is_empty() => &set.detail,
        _ => &set.message,
    };
    let detail = if run.as_ref().is_some_and(|r| r.whole) { detail_cut(text, false) } else { detail_of(set) };
    Some(Asked {
        key: match set.kind.as_str() {
            "text" => turn_key(set.space.as_deref(), &crate::questions::turn_asks(set)),
            _ => ask_key(set.space.as_deref(), &question_text(set)),
        },
        scores: set.scores.clone(),
        kind,
        turn_end: set.kind == "text",
        space: set.space.clone(),
        who: Who { address: set.session.clone(), name: set.name.clone(), waiting: true, question_id: Some(set.id.clone()) },
        title,
        asked: other_words(set, |t| &t.was),
        also: other_words(set, |t| &t.also),
        line: crate::questions::asks_line(set),
        detail,
        full: full_cut(text, set.kind == "text"),
        run,
        does: set.does.clone(),
        reading: set.reading,
        why: set.reason.clone(),
        cut: set.cut,
        options: options_of(set),
        sends: sends_of(set),
        tabs: set.tabs.len(),
        answering: matches!(set.state.phase, Phase::Answering { .. } | Phase::Answered | Phase::Queued),
        at_ms: set.at_ms,
        replaces: set.replaces.clone(),
    })
}

// ---- from `tower raise`, and a task that failed twice ----

/// `tower raise`: a decision the brain puts to the user.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raise {
    pub space: Option<String>,
    /// The session it is about (None: one that has ended).
    pub who: Option<Who>,
    /// Its category (merge, deploy, delete, data, secrets, money, design, failed, waiting).
    pub why: String,
    /// The decision, in one line.
    pub text: String,
    /// What it is about, more than the line says (`--detail`): the command,
    /// the plan, the change. Cut to about `DETAIL` characters.
    pub detail: String,
    pub options: Vec<Opt>,
    /// A tower put it to the user, not the session itself: only then is a
    /// cause of the whole account one card for all it is raised about.
    pub by_tower: bool,
}

impl Decision {
    /// Whether it is kept under `key`, with a session behind it or not
    /// (`Book::free_key`). A key may end on a name with an @ of its own
    /// ("… to @dana"): as it stands, it is the same key all the same.
    fn keyed(&self, key: &str) -> bool {
        self.key == key || words_key(&self.key) == key
    }

    /// Whether a question (kept under `key`, shown as `title`) asks just what a
    /// raise of `line` says: the line to the letter, and nothing else in its
    /// message. (Anything less may be about something else: "step 4", "off"
    /// for "on", "./shop" for "/shop".)
    fn says_just(key: &str, title: &str, space: Option<&str>, line: &str) -> bool {
        let words = words_key(key);
        title.trim() == line.trim() && (words == turn_key(space, &crate::questions::what_it_asks(line)) || words == ask_key(space, line))
    }
}

impl Raise {
    /// It says all that `d` says, to the letter: the line, the detail, the
    /// answers and the words behind them ("Go ahead" can send "Deploy to
    /// staging" or "… to production"). Then an answer to one is right for the other.
    fn word_for_word(&self, d: &Decision) -> bool {
        same_words((&self.text, &detail_cut(&self.detail, false), &full_cut(&self.detail, false), &self.options), (&d.title, &d.detail, &d.full, &d.options))
    }

    /// Whether the card `d` is this very raise, about just the sessions
    /// `who` and to the letter. Anything else is a card of its own, however
    /// alike it sounds.
    fn is(&self, who: &[Who], d: &Decision) -> bool {
        matches!(d.kind, Kind::Raised | Kind::Choice)
            && space_part(d.space.as_deref()) == space_part(self.space.as_deref())
            && who.len() == d.sessions.len()
            && who.iter().all(|w| d.sessions.iter().any(|s| s.address == w.address))
            && self.word_for_word(d)
    }
}

/// An agenda task that failed again after its retry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Failure {
    pub task: String,
    pub title: String,
    pub space: Option<String>,
    pub who: Option<Who>,
    /// How it failed.
    pub why: String,
}

/// What a sighting did: the decision it belongs to, and whether it opened it.
#[derive(Debug, Clone, PartialEq)]
pub struct Raised {
    pub id: String,
    /// It opened the decision (false: one more sighting of an open one).
    pub fresh: bool,
    /// It was folded into a decision about the same thing under another key
    /// (a merge the tower already shows, a question its session already asks).
    pub folded: bool,
    pub count: u32,
    pub waiting: usize,
}

/// The options `tower raise --options` gives: a list of `{"label", "why",
/// "text"}` (or plain words), the recommended one first.
pub fn options_from(v: &Value) -> Result<Vec<Opt>> {
    let Some(list) = v.as_array() else { bail!("--options is a list: '[{{\"label\":\"…\",\"why\":\"…\"}}]'") };
    let mut out = vec![];
    for (i, o) in list.iter().enumerate() {
        let (label, why, text) = match o {
            Value::String(s) => (s.trim().to_string(), String::new(), String::new()),
            _ => (
                o["label"].as_str().unwrap_or("").trim().to_string(),
                o["why"].as_str().unwrap_or("").trim().to_string(),
                o["text"].as_str().unwrap_or("").trim().to_string(),
            ),
        };
        if label.is_empty() {
            bail!("--options: choice {} has no label", i + 1);
        }
        out.push(Opt { label, why, pick: i == 0, text, ..Default::default() });
    }
    Ok(out)
}

/// What a card says that asks again what `c` asked, which the user answered.
fn asked_again(c: &Decision, now: u64) -> String {
    let ago = match c.closed_ms.map_or(0, |t| now.saturating_sub(t)) / 60_000 {
        0 => "just".to_string(),
        1 => "1 minute".to_string(),
        n => format!("{n} minutes"),
    };
    match c.answer.trim() {
        "" => format!("Asked again, {ago} after you answered it"),
        a => format!("Asked again, {ago} after you answered: {}", clip(a, 120)),
    }
}

/// Two raised cards (line, detail, all of a detail that is cut, answers) say
/// the same, to the letter. A text too long to be kept whole could differ in
/// what was cut: not the same.
fn same_words(a: (&str, &str, &str, &[Opt]), b: (&str, &str, &str, &[Opt])) -> bool {
    a.0.trim() == b.0.trim() && a.1 == b.1 && a.2 == b.2 && a.3 == b.3 && a.2.chars().count() < READ
}

/// What is tapped, and what that sends, is the same on both, in the same places.
fn same_options(a: &[Opt], b: &[Opt]) -> bool {
    a.iter().map(|o| (&o.label, &o.answers)).eq(b.iter().map(|o| (&o.label, &o.answers)))
}

/// The PR a merge raise is about.
#[derive(Debug, Clone, PartialEq)]
enum Subject {
    /// Linked (`github.com/<owner>/<repo>/pull/<n>`): their keys.
    Keys(Vec<String>),
    /// Only by number: the first one its line names.
    Number(u64),
    None,
}

/// What a merge raise is about: the PRs its line links to, else the first
/// link in its detail, else the first number its line names ("MediaRoom PR
/// #1578 into dev …"). A number it names after that is another's ("…, after
/// MediaRoom #1578").
fn merge_subject(text: &str, detail: &str) -> Subject {
    let keys: Vec<String> = merge_links(text, detail).into_iter().map(|(r, n)| crate::prs::key(&r, n)).collect();
    if !keys.is_empty() {
        return Subject::Keys(keys);
    }
    pr_numbers(text).first().map_or(Subject::None, |n| Subject::Number(*n))
}

/// The PRs a merge raise links to as its own (`merge_subject`), as (repo, number).
pub fn merge_links(text: &str, detail: &str) -> Vec<(String, u64)> {
    let in_line = crate::prs::links(text);
    if !in_line.is_empty() {
        return in_line;
    }
    crate::prs::links(detail).into_iter().take(1).collect()
}

/// Why the tower holds a merge raise itself.
pub const MERGE_RAISE_WAITS: &str = "until its PR's merge card: the merge is asked there";

/// Why the tower holds a session's wait for the user to merge a PR whose
/// review is at work: the merge is the user's only once the review agrees,
/// on its merge card, which the wait goes into (`questions::fold_waits_into_merges`).
pub const REVIEW_WAITS: &str = "until its PR's review is over: the merge is asked on its merge card, once the review agrees";

/// How long a held wait about a PR that merged stays held: the merge
/// settles the waits wholly about it (`settled_by_merge`), just after.
const CLOSED_GRACE_MS: u64 = 60_000;

/// A wait (`why`: `questions::is_wait`) that is the merge of `repo`#`number`
/// into its `base` and nothing else, so that its merge card can stand for it:
/// `asked`, the one thing it asks (of `questions`), and `message`, what its
/// session wrote.
/// In a session's own words `merge_ask` reads it; what the brain made of a
/// turn that may wait is a question, and `only_the_merge` reads that.
pub fn merge_asked(why: &str, asked: &str, questions: usize, message: &str, repo: &str, number: u64, base: &str) -> bool {
    if why == crate::questions::DOES_WAIT {
        return questions <= 1 && only_the_merge(asked, message, repo, number);
    }
    merge_ask(asked, message, repo, number, base)
}

/// The brain's question is wholly the merge of `repo`#`number`: each word of
/// it is one that "Should PR #12 be merged now?" is made of, and the PR is
/// that one, named there or else the only one `message` names. Any other
/// word may ask more than the merge card does ("… or close it?", "… with the
/// old prices?", "Approve …"): then it keeps a card of its own. A branch is
/// such a word: "Merge dev into main?" is a release, and "Merge main into PR
/// #12?" brings the PR up to date.
fn only_the_merge(asked: &str, message: &str, repo: &str, number: u64) -> bool {
    const WORDS: &[&str] = &[
        "merge", "merged", "pr", "pull", "request", "it", "this", "the", "now", "please", "should", "shall", "can", "could", "may", "will", "i", "we", "you", "be",
    ];
    let ours = |t: &str| {
        let links = crate::prs::links(t);
        let mut n = pr_numbers(t);
        n.extend(links.iter().map(|(_, n)| *n));
        (!n.is_empty()).then(|| n.iter().all(|n| *n == number) && links.iter().all(|(r, _)| r.eq_ignore_ascii_case(repo)))
    };
    // (Cut short: what it asks may be in the rest.)
    if asked.contains('…') || !ours(asked).or_else(|| ours(message)).unwrap_or(false) {
        return false;
    }
    let (n, short) = (format!("#{number}"), repo.rsplit('/').next().unwrap_or(repo).to_lowercase());
    let low = asked.to_lowercase().replace(&format!("https://github.com/{}/pull/{number}", repo.to_lowercase()), &n);
    let plain = low.replace(&format!("{}{n}", repo.to_lowercase()), &n).replace(&format!("{short}{n}"), &n);
    let mut words = plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).peekable();
    plain.contains("merge") && words.peek().is_some() && words.all(|w| WORDS.contains(&w) || w.parse() == Ok(number))
}

/// A "waits for you" ask that is the merge of `repo`#`number`, and only
/// that (`merge_request`): what it asks (`request`: its title and
/// questions) is a merge ask ("#41 is waiting for your merge", "once you
/// merge, I'll check the deploy", "merging #41 into dev, then I deploy
/// it"), and it is that PR's: named there, or, named nowhere there, the one
/// its message (`message`) names first where it speaks of the merge, else
/// the only one its message names. When unsure, it isn't: a merge ask shown
/// is a bother, one swallowed is lost. The tower's hold of a wait under
/// review, its fold into the merge card and the merge's settling all read
/// it this way. What is merged is that PR itself, into its `base`
/// (`merges_a_pr`): "merge dev into main" is a release, though the message
/// names no PR but this one. Nothing comes before it, either: not a yes to
/// something else, after which the session merges (`more_than_the_merge`).
pub fn merge_ask(request: &str, message: &str, repo: &str, number: u64, base: &str) -> bool {
    if !merge_request(request) || !merges_a_pr(request, base) || more_than_the_merge(request) {
        return false;
    }
    let names = |t: &str| crate::daemon::asks::names_pr(t, repo, number);
    if !pr_numbers(request).is_empty() || !crate::prs::links(request).is_empty() {
        return names(request);
    }
    merge_target(message) == Some(number) && names(message) && !branch_into_branch(message)
}

/// `request` without the look at the PR that it asks beside the merge
/// ("Please review and merge #12", "review #12 and merge it"); None when it
/// asks none. Where the PR has its merge card, the user looks at it there.
pub fn review_and_merge(request: &str) -> Option<String> {
    let words: Vec<&str> = request.split_whitespace().collect();
    let bare = |i: usize| words.get(i).map_or(String::new(), |w| w.to_lowercase().trim_matches(|c: char| !c.is_alphanumeric() && c != '#' && c != '&').to_string());
    let look = (0..words.len()).find(|i| ["review", "check", "reviewe", "prüfe"].contains(&bare(*i).as_str()))?;
    let what = look + 1..(look + 1..words.len()).find(|i| !["it", "them", "this", "the", "pr", "den"].contains(&bare(*i).as_str()) && !is_pr_word(&bare(*i)))?;
    let and = what.end;
    let merge = and + 1 + usize::from(bare(and + 1) == "then");
    if !["and", "&", "und"].contains(&bare(and).as_str()) || bare(merge) != "merge" {
        return None;
    }
    // ("Review #12 and merge it": the PR is said at the look.)
    let named = what.clone().any(|i| is_pr_word(&bare(i)));
    let rest = merge + 1 + usize::from(named && ["it", "them"].contains(&bare(merge + 1).as_str()));
    let said = if named { &words[what] } else { &[] };
    // (What ends the sentence after "it" ends it after the PR.)
    let end = if rest > merge + 1 { words[merge + 1].trim_start_matches(char::is_alphanumeric) } else { "" };
    let mut out = [&words[..look], &words[merge..=merge], said].concat().join(" ");
    out.push_str(end);
    words[rest..].iter().for_each(|w| out.extend([" ", w]));
    Some(out)
}

/// `request`, a merge ask by its words, has something else come first: the
/// session merges the PR itself then ("Waiting for your OK on the new prices,
/// then I merge #12"), or the user's part is said and is no merge ("#12 can
/// merge once you've seen the prices"). The merge card asks the merge alone.
fn more_than_the_merge(request: &str) -> bool {
    merges_itself(request) || their_part(request)
}

/// The session merges once the user did or said something ("Wenn die Preise
/// für dich passen, werde ich #12 mergen"): it waits for that.
pub fn merges_after_them(sentence: &str) -> bool {
    merges_itself(sentence) && their_part(sentence)
}

const USER: &[&str] = &["you", "you'll", "you've", "you're", "you'd", "your", "yours", "du", "dir", "dich", "dein", "deine", "deinem", "deinen", "deiner"];

/// `sentence` says that the session merges: "I" or "we" stands before the
/// "merge" and nobody else between them, or right after it ("dann merge ich").
fn merges_itself(sentence: &str) -> bool {
    const ITSELF: &[&str] = &["i", "i'll", "i'd", "i'm", "we", "we'll", "we'd", "we're", "ich", "wir"];
    // ("I'm done and #12 is ready to merge.")
    const OTHERS: &[&str] = &[
        "for", "after", "before", "until", "once", "when", "if", "ready", "please", "is", "are", "bitte", "nach", "bis", "wenn", "sobald", "ist", "sind", "bereit",
    ];
    // Before "merge", it is a thing ("I deploy it after the merge").
    const A_MERGE: &[&str] = &["the", "this", "that", "a", "its", "each", "every", "der", "dem", "den", "zum", "beim", "im"];
    // After it, it is no PR's merge ("I fixed merge conflicts").
    const NO_MERGE: &[&str] = &["conflict", "conflicts", "commit", "commits", "queue", "card", "cards"];
    let words = merge_words(sentence);
    words.split_inclusive(|(_, ends)| *ends).any(|clause| {
        let w: Vec<&str> = clause.iter().map(|(w, _)| w.as_str()).collect();
        (0..w.len()).filter(|i| ["merge", "merging", "mergen"].contains(&w[*i]) && !w.get(i + 1).is_some_and(|n| NO_MERGE.contains(n))).any(|i| {
            let who = w[..i].iter().rev().find(|w| ITSELF.contains(w) || USER.contains(w) || OTHERS.contains(w));
            w.get(i + 1).is_some_and(|n| ["ich", "wir"].contains(n)) || (who.is_some_and(|w| ITSELF.contains(w)) && !A_MERGE.contains(&w[i - 1]))
        })
    })
}

/// `sentence` waits for something of the user's that is no merge: "once
/// you've seen the prices", "if that is fine with you", "your OK on them".
fn their_part(sentence: &str) -> bool {
    const ONCE: &[&str] = &[
        "once", "when", "whenever", "after", "if", "until", "till", "before", "unless", "soon", "sobald", "wenn", "falls", "nachdem", "nach", "bis", "bevor",
    ];
    const WAITS: &[&str] = &["with", "wait", "waits", "waiting", "need", "needs", "mit", "warte", "wartet", "brauche", "braucht"];
    // Only the time they take ("when you're back, please merge #12").
    const TIME: &[&str] = &[
        "back", "ready", "free", "there", "here", "have", "get", "find", "a", "as", "minute", "moment", "time", "the", "chance", "can", "again", "today", "tomorrow",
    ];
    let words = merge_words(sentence);
    words.split_inclusive(|(_, ends)| *ends).any(|clause| {
        let w: Vec<&str> = clause.iter().map(|(w, _)| w.as_str()).collect();
        let after = |from: usize, list: &[&str]| w[from..].iter().position(|w| list.contains(w)).map(|i| from + i + 1);
        let more = |part: &[&str]| {
            let merge = part.iter().any(|w| ["merge", "merges", "merged", "merging", "mergen", "mergst", "gemergt"].contains(w));
            !merge && !part.iter().all(|w| TIME.contains(w) || USER.contains(w))
        };
        after(0, ONCE).is_some_and(|k| after(k, USER).is_some() && more(&w[k..]))
            // ("It waits for you: please merge #12" says no more.)
            || after(0, WAITS).and_then(|k| after(k, USER)).is_some_and(|k| more(&w[k..]))
    })
}

/// Branches that others are merged into, by the names they usually have.
const BRANCHES: &[&str] = &["main", "master", "dev", "develop", "development", "stage", "staging", "stable", "trunk", "prod", "production"];

/// `text` as words in lower case, "#12", "acme/shop#12" and "release/2.1"
/// whole; true for one that a comma, a bracket or a sentence's end follows.
fn merge_words(text: &str) -> Vec<(String, bool)> {
    text.to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{2192}', '\u{279c}'], " into ")
        .replace("->", " into ")
        .replace('(', " ")
        .split_whitespace()
        .filter_map(|w| {
            let bare = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '#');
            let bare = bare.strip_suffix("'s").unwrap_or(bare);
            (!bare.is_empty()).then(|| (bare.to_string(), w.ends_with([',', ';', ':', ')', '.', '!', '?'])))
        })
        .collect()
}

/// A word that names a PR: "#12", "acme/shop#12", its link.
fn is_pr_word(w: &str) -> bool {
    w.contains("/pull/") || w.rsplit_once('#').is_some_and(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Where what is merged goes, when word `i` says so ("into the main", "in
/// main"): the word that names it.
fn goes_into(words: &[(String, bool)], i: usize) -> Option<&str> {
    let to = |w: &str| BRANCHES.contains(&w) || is_pr_word(w);
    let next = words.get(i + 1..)?.iter().map(|(w, _)| w.as_str()).find(|w| !["the", "its", "our", "your", "den", "dem", "das", "pr", "branch"].contains(w))?;
    match words[i].0.as_str() {
        "into" | "onto" => Some(next),
        // ("in" and "to" say much else: only before a branch's name.)
        "in" | "to" | "nach" | "auf" if to(next) => Some(next),
        _ => None,
    }
}

/// `text` speaks of a branch merged into what `to` says ("dev into main",
/// "dev nach main"), as something to do ("merged dev into main" is over) and
/// not as what a PR is ("#41 (dev into main)", "#41 from dev into main").
fn branch_into(text: &str, to: impl Fn(&str) -> bool) -> bool {
    let words = merge_words(text);
    let w = |i: Option<usize>| i.and_then(|i| words.get(i)).map_or("", |(w, _)| w.as_str());
    (0..words.len()).any(|i| {
        let from = BRANCHES.contains(&w(Some(i))) && !words[i].1;
        let before = i.checked_sub(1).filter(|_| w(i.checked_sub(1)) != "from").or(i.checked_sub(2));
        from && goes_into(&words, i + 1).is_some_and(&to) && !is_pr_word(w(before)) && !["merged", "gemergt"].contains(&w(before))
    })
}

/// One branch into another: a release, or what goes with one.
pub fn branch_into_branch(text: &str) -> bool {
    branch_into(text, |to| BRANCHES.contains(&to))
}

/// `sentence`, in which something waits for the user, is about a merge that
/// no PR's merge card asks: of a branch into another or into a PR ("dev into
/// main", "main into #12"), or, with no PR named, of a branch ("your merge of
/// dev"), or it is a branch or a release that waits.
pub fn no_prs_merge(sentence: &str) -> bool {
    let words = merge_words(sentence);
    let is = |i: usize, w: &str| words[i].0 == w;
    // What "waits": said before it, and not in passing ("the fix for the release waits …").
    let waits = (0..words.len()).find(|i| is(*i, "waits") || is(*i, "wartet")).unwrap_or(0);
    let subject = |i: usize| {
        let before = words[..i].iter().rev().map(|(w, _)| w.as_str()).find(|w| !["the", "this", "a", "das", "dieses"].contains(w));
        i < waits && !before.is_some_and(|w| ["into", "onto", "in", "to", "on", "from", "with", "against", "of", "for", "before", "after", "vor", "nach", "auf", "von"].contains(&w))
    };
    let named = words.iter().any(|(w, _)| is_pr_word(w));
    branch_into(sentence, |to| BRANCHES.contains(&to) || is_pr_word(to) || to == "it")
        || (!named
            && (0..words.len()).any(|i| {
                let branch = BRANCHES.contains(&words[i].0.as_str());
                let of_it = branch && i > 1 && (is(i - 1, "of") || is(i - 1, "von")) && is(i - 2, "merge");
                // ("Dev is ready and waits", not "the dev check waits".)
                let itself = branch && words.get(i + 1).is_some_and(|(w, _)| ["is", "waits", "has", "still", "now", "also", "ist", "wartet", "hat"].contains(&w.as_str()));
                of_it || (subject(i) && (is(i, "release") || itself))
            }))
}

/// What `request` asks merged is a PR, into the branch it was made for: after
/// "merge" stands the PR ("it", "#41", "the PR") or nothing, and where it
/// goes, if that is said, is `base`. Not a branch ("your merge of dev",
/// "dev waits for your merge"), not something else by name, nothing that goes
/// into the PR ("merge main into it"), and no release for a PR that isn't one.
fn merges_a_pr(request: &str, base: &str) -> bool {
    const PR: &[&str] = &["it", "them", "both", "pr", "prs"];
    // Alone, or after a number, they mean what was named before.
    const NAMED: &[&str] = &["this", "that", "these", "those", "one", "two", "three"];
    // What stands after what is merged.
    const AFTER: &[&str] = &[
        "into", "onto", "in", "to", "on", "at", "as", "is", "are", "now", "today", "tonight", "tomorrow", "first", "next", "again", "when", "whenever", "once", "after", "afterwards", "before", "if", "and", "then",
        "so", "but", "or", "because", "while", "until", "since", "with", "via", "by", "through", "please", "here", "there", "only", "yourself", "yours", "cleanly", "whichever", "i", "i'll", "we", "we'll",
    ];
    // "Your merge decision", "its merge card": no merge of anything.
    const ABOUT: &[&str] = &["card", "cards", "decision", "decisions", "button", "queue", "conflict", "conflicts", "commit", "commits", "itself"];
    let base = base.to_lowercase();
    if branch_into_branch(request) {
        return false;
    }
    request.split_inclusive(['?', '!', ';', '\n']).flat_map(|s| s.split_inclusive(". ")).all(|sentence| {
        let words = merge_words(sentence);
        let named = words.iter().any(|(w, _)| is_pr_word(w));
        let merge = |w: &str| matches!(w, "merge" | "merging");
        words.iter().enumerate().all(|(i, (w, ends))| {
            let next = words.get(i + 1).map_or("", |(w, _)| w.as_str());
            let before = i.checked_sub(1).map_or("", |b| words[b].0.as_str());
            let asked_of = words[i + 1..].iter().any(|(w, _)| merge(w));
            match w.as_str() {
                // "The dev merge": of that branch.
                w if merge(w) && before.rsplit('-').next().is_some_and(|b| BRANCHES.contains(&b)) && !words[i - 1].1 => false,
                w if merge(w) && !ends && !ABOUT.contains(&next) => {
                    let rest = &words[i + 1..];
                    let end = rest.iter().position(|(_, ends)| *ends).map_or(rest.len(), |e| e + 1);
                    // ("Your merge" is of what "of" says; "the deploy after your merge starts …" says nothing more of it.)
                    let noun = w == "merge" && ["your", "the", "that", "this", "its"].contains(&before) && !["of", "from"].contains(&next);
                    let mut what: Vec<&str> = rest[..end].iter().map(|(w, _)| w.as_str()).take_while(|w| !noun && !AFTER.contains(w)).collect();
                    // ("Merging it deploys production": the PR is said, what follows is what comes of it.)
                    if let Some(said) = what.iter().position(|w| ["it", "them", "both"].contains(w) || is_pr_word(w)) {
                        what.truncate(said + 1);
                    }
                    let pr = what.last().is_none_or(|last| NAMED.contains(last)) || what.iter().any(|w| PR.contains(w) || is_pr_word(w));
                    // Where it goes is said there.
                    // (Right after it, or a word later: "merge them all into dev", "merge it now into dev".)
                    let to = (what.len()..end.min(what.len() + 3)).filter(|k| *k == what.len() || matches!(rest[*k].0.as_str(), "into" | "onto")).find_map(|k| goes_into(&words, i + 1 + k));
                    pr && !what.iter().any(|w| BRANCHES.contains(w)) && to.is_none_or(|to| to == base || to == "base")
                }
                // "Dev waits for your merge."
                w if asked_of && !ends && BRANCHES.contains(&w) => {
                    ["into", "onto", "in", "to", "on", "from", "with", "against", "behind", "of", "for", "nach", "auf", "von"].contains(&before)
                        || !["is", "waits", "has", "needs", "stays", "still", "also", "now", "can", "must", "branch"].contains(&next)
                }
                // A release, and this PR isn't one.
                "release" if asked_of => named || crate::prs::is_prod(&base),
                _ => true,
            }
        })
    })
}

/// What a wait asks is the user's merge and nothing else: one of its parts
/// asks the merge in so many words (`MERGE_ASKS`), and every other part is
/// a plain statement ("#41 is green", "the release, PR #41, …") or what
/// the session does itself after it ("I'll check the deploy"). Not a
/// question, not an offer ("if you want, I'll open …"), not a merge said
/// with "don't", "not" or "without", nothing more beside it ("… and the
/// release tag", "reply yes", "test the login", "confirm …", "checking
/// over and merging …"), nothing it only mentions ("the merge I did", "before
/// merging").
fn merge_request(request: &str) -> bool {
    // Said in so many words: the user's merge asked.
    const MERGE_ASKS: &[&str] = &[
        " you to merge ", " your merge ", " you merge ", " merging is yours ", " merge is yours ", " yours to merge ", " for the merge ", " please merge ", " merge it ", " merge #", " merging #",
        " merge now ", " can merge ", " merge pr ", " merge the pr ", " merge this ",
    ];
    // How a part may start that states something, or says what the session does itself.
    const STARTS: &[&str] = &[
        "i", "i'll", "i'm", "i've", "i'd", "we", "we'll", "we're", "you", "you've", "you're", "you'll", "your", "it", "it's", "its", "this", "that", "that's", "these", "those", "the", "a", "an",
        "pr", "prs", "release", "once", "when", "whenever", "after", "afterwards", "before", "if", "as", "now", "here", "there", "nothing", "everything", "all", "both", "my", "our", "waiting",
        "ready", "over", "up", "until", "while", "since", "because", "only", "still", "they", "there's", "here's", "every", "each", "ci", "checks", "either", "which", "who", "no",
    ];
    // A part that starts with one of these asks the user to do something.
    const TASK_VERBS: &[&str] = &[
        "test", "check", "approve", "add", "put", "label", "review", "rebase", "run", "start", "open", "close", "sign", "log", "read", "look", "confirm", "reply", "paste", "decide", "answer", "tell",
        "say", "click", "press", "deploy", "release", "install", "restart", "update", "set", "create", "delete", "remove", "push", "pull", "try", "verify", "accept", "choose", "pick", "send", "upload",
        "share", "give", "let", "write", "move", "copy", "fix", "ask", "bump", "publish", "tag", "rerun", "enable", "disable", "turn", "switch", "rotate", "grant", "revoke", "invite", "pay", "call",
        "email", "ping", "wait", "go", "make", "keep", "use", "do",
    ];
    // "-ing" words that are no task for the user.
    const NOT_A_TASK: &[&str] = &["waiting", "pending", "nothing", "everything", "something", "anything", "being", "going", "according", "including", "during", "remaining", "outstanding", "following", "carrying", "missing"];
    // A part with one of these states something.
    const STATES: &[&str] = &[" is ", " are ", " was ", " were ", " has ", " have ", " had ", " stays ", " sits ", " waits ", " remains ", " needs ", " goes ", " lands ", " carries "];
    // Words that say the merge is not asked (or is held off).
    const NOT: &[&str] = &["don't", "dont", "not", "never", "won't", "wont", "aren't", "isn't", "haven't", "hasn't", "shouldn't", "can't", "cannot", "without", "hold"];
    // More for the user to do beside the merge.
    const TASKS: &[&str] = &[" confirm ", " approve ", " label ", " reply ", " paste ", " decide ", " look at ", " read ", " test ", " sign in ", " log in ", " go ahead ", " go-ahead ", " your yes ", " answer ", " try ", " give the word "];
    // An offer of something else, the merge only after it.
    const OFFERS: &[&str] = &[" if you want ", " if you like ", " say so ", " say the word ", " when you want ", " whenever you want ", " do you want ", " want me to ", " shall i ", " should i ", " may i "];
    let words = |t: &str| {
        let w: String = t.to_lowercase().replace('\u{2019}', "'").chars().map(|c| if c.is_alphanumeric() || c == '#' || c == '\'' { c } else { ' ' }).collect();
        format!(" {} ", w.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    let mut asked = false;
    for sentence in request.split_inclusive(['.', '?', '!', ';', '\n']).map(str::trim).filter(|s| !s.is_empty()) {
        if sentence.ends_with('?') || OFFERS.iter().any(|o| words(sentence).contains(o)) {
            return false;
        }
        for part in sentence.split([',', ':', '(', ')']).flat_map(|p| p.split(" then ")) {
            let w = words(part);
            let w = ["so", "and", "but", "also", "just", "then", "or"].iter().fold(w, |w, lead| w.strip_prefix(&format!(" {lead} ")).map(|r| format!(" {r}")).unwrap_or(w));
            let Some(first) = w.split_whitespace().next() else { continue };
            let own = ["i", "i'll", "i'm", "i've", "i'd", "we", "we'll", "afterwards", "after"].contains(&first);
            if NOT.iter().any(|n| w.contains(&format!(" {n} "))) && says_merge(&w) {
                return false;
            }
            if !own && (TASKS.iter().any(|t| w.contains(t)) || w.split(" you to ").skip(1).any(|r| !r.starts_with("merge "))) {
                return false;
            }
            // A plain start, or a statement (a fragment beside it: "#41's fix", "trunk into stable") that is no task.
            let task = TASK_VERBS.contains(&first) || (first.ends_with("ing") && first != "merging" && !NOT_A_TASK.contains(&first));
            let plain = STARTS.contains(&first)
                || first.starts_with('#')
                || first.chars().next().is_some_and(|c| c.is_ascii_digit())
                || (!task && (STATES.iter().any(|v| w.contains(v)) || w.split_whitespace().count() <= 4));
            match MERGE_ASKS.iter().filter_map(|m| w.find(m).map(|i| i + m.len())).min() {
                Some(after) => {
                    if !(plain || first == "merge" || first == "merging" || w.starts_with(" please merge ")) {
                        return false;
                    }
                    // "… whenever you merge a branch with the ship tag": any PR, a fact about merges, no ask.
                    let rest = &w[after.saturating_sub(1)..];
                    if [" a ", " an ", " any ", " anything ", " the next ", " one of "].iter().any(|g| rest.starts_with(g)) {
                        return false;
                    }
                    // "… your merge and the release tag": more beside it, unless the session's own ("and I deploy it").
                    if rest.split(" and ").skip(1).any(|r| !["i ", "i'll ", "we ", "we'll ", "then "].iter().any(|o| r.starts_with(o))) {
                        return false;
                    }
                    asked = true;
                }
                None if plain => {}
                None => return false,
            }
        }
    }
    asked
}

/// A sentence speaks of the user's merge: "merge" (not "merge conflict",
/// "merge commit", …) or "merging".
fn says_merge(sentence: &str) -> bool {
    const NOT_THE_MERGE: [&str; 9] = ["conflict", "conflicts", "commit", "commits", "queue", "method", "base", "strategy", "request"];
    let words: Vec<&str> = sentence.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    words.iter().enumerate().any(|(i, w)| *w == "merging" || (*w == "merge" && !words.get(i + 1).is_some_and(|n| NOT_THE_MERGE.contains(n))))
}

/// The PR a message speaks of merging: the first one named in a sentence
/// that speaks of the merge, else the only one it names; None when it
/// can't tell.
fn merge_target(message: &str) -> Option<u64> {
    let named = |t: &str| {
        let mut out = pr_numbers(t);
        out.extend(crate::prs::links(t).into_iter().map(|(_, n)| n).filter(|n| !out.contains(n)).collect::<Vec<_>>());
        out
    };
    if let Some(n) = message.split_inclusive(['.', '?', '!', ';', '\n']).filter(|s| says_merge(&s.to_lowercase())).find_map(|s| named(s).first().copied()) {
        return Some(n);
    }
    let all = named(message);
    (all.len() == 1).then(|| all[0])
}

/// A PR whose review is at work, as the book keeps it for the waits that
/// ask its merge (`Book::at_review`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AtReview {
    pub repo: String,
    pub number: u64,
    pub base: String,
    pub space: Option<String>,
}

/// What a merge raise (`tower raise --why merge`) came to, in words for
/// whoever raised it and the session it is about: the tower doesn't put a
/// PR's merge to the user on its own, but on the PR's merge card, made once
/// its review agrees; the raise waits for that card and goes into it. None:
/// no merge raise, or one shown as it is (a PR the tower doesn't track,
/// once its wait ran out). (#157 and #158, 25 Nov: their raises left the
/// queue unanswered and nobody was told, so they were raised again.)
pub fn merge_raise_reply(d: &Decision, settled: Option<&str>) -> Option<String> {
    if !(d.key.starts_with("raise:") && d.why.trim().eq_ignore_ascii_case("merge")) {
        return None;
    }
    let pr = match merge_subject(&d.title, &d.detail) {
        Subject::Keys(keys) => keys.first().map(|k| format!("PR {k}")).unwrap_or_else(|| "its PR".into()),
        Subject::Number(n) => format!("PR #{n}"),
        Subject::None => "its PR".into(),
    };
    let not_again = "Nothing more to do for it: don't raise it again.";
    match settled.map(str::trim) {
        Some(a) if a.starts_with("in the merge card ") => Some(format!(
            "Not raised on its own: the merge of {pr} is asked on its merge card ({}), in front of the user already, and this raise went into it. The user's answer comes from that card. {not_again}",
            a.trim_start_matches("in the merge card ")
        )),
        Some("merged") => Some(format!("{pr} is merged already: nothing to ask. {not_again}")),
        Some(a) => Some(format!("Not raised: {a}. {not_again}")),
        None => d.hold.as_ref().filter(|h| h.by == "tower" && h.reason == MERGE_RAISE_WAITS).map(|_| {
            format!(
                "Not shown to the user yet, on purpose: the merge of {pr} is asked on its merge card, which the tower makes once its review agrees and its checks pass. This raise waits for that card and goes into it then (its words are the card's when it has none of its own). {not_again}"
            )
        }),
    }
}

/// The tracked PR a merge raise is about (`merge_subject`): by its link,
/// or by its number among its sessions' PRs, else its space's, when only
/// one there has it.
fn raised_pr<'a>(d: &Decision, prs: &'a [Pr]) -> Option<&'a Pr> {
    match merge_subject(&d.title, &d.detail) {
        Subject::Keys(keys) => keys.iter().find_map(|k| prs.iter().find(|p| p.key().eq_ignore_ascii_case(k))),
        Subject::Number(n) => {
            let with: Vec<&Pr> = prs.iter().filter(|p| p.number == n).collect();
            let mine: Vec<&&Pr> = with.iter().filter(|p| d.sessions.iter().any(|w| w.address == p.session)).collect();
            let near: Vec<&&Pr> = with.iter().filter(|p| space_part(p.space.as_deref()) == space_part(d.space.as_deref()) && d.space.is_some()).collect();
            match (mine.as_slice(), near.as_slice()) {
                ([one], _) | ([], [one]) => Some(**one),
                _ => None,
            }
        }
        Subject::None => None,
    }
}

pub(crate) fn pr_numbers(text: &str) -> Vec<u64> {
    let low = text.to_lowercase();
    let mut out = vec![];
    let mut take = |rest: &str| {
        let digits: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<u64>()
            && !out.contains(&n)
        {
            out.push(n);
        }
    };
    for (i, _) in low.match_indices('#') {
        take(&low[i + 1..]);
    }
    for (i, _) in low.match_indices("pr ") {
        if i == 0 || !low[..i].ends_with(|c: char| c.is_alphanumeric()) {
            take(low[i + 3..].trim_start_matches('#'));
        }
    }
    out
}

/// The PRs `text` names, each once: those it links to (their keys, in lower case), and those it says by number
/// ("#61", "PR 61", "gh pr merge 61").
fn named_prs(text: &str) -> (Vec<String>, Vec<u64>) {
    let mut links: Vec<String> = vec![];
    for (r, n) in crate::prs::links(text) {
        let key = crate::prs::key(&r, n).to_lowercase();
        if !links.contains(&key) {
            links.push(key);
        }
    }
    let mut numbers = pr_numbers(text);
    let words: Vec<&str> = text.split_whitespace().collect();
    numbers.extend(words.windows(2).filter(|w| w[0].eq_ignore_ascii_case("merge")).filter_map(|w| w[1].trim_end_matches(['.', ',', '?', '!']).parse::<u64>().ok()));
    let mut once: Vec<u64> = vec![];
    for n in numbers {
        if !once.contains(&n) && !links.iter().any(|k| k.ends_with(&format!("#{n}"))) {
            once.push(n);
        }
    }
    (links, once)
}

/// `text` asks for the merge of `pr` and can mean no other: each word of it is one that such a sentence is made of, in
/// its place, or its own title or repo ("Merge #61 (the cart's total) into dev?"). So "Merge #61 and the docs?", "… with
/// its follow-up?" and "… first?" aren't sure. (Not by the words that mean others: no list of those is ever whole.)
/// `more`: words that are fine there too.
fn asks_just_that_merge(text: &str, pr: &Pr, more: &[&str]) -> bool {
    const WORDS: &[&str] = &[
        "merge", "merging", "mergen", "squash", "rebase", "land", "ship", "approve", "go", "please", "now", "today", "just", "only", "the", "i", "we", "you", "me",
        "us", "can", "could", "may", "should", "shall", "will", "would", "do", "want", "is", "be", "ready", "green", "good", "ok", "okay", "yes", "to", "into", "your", "yours",
        "soll", "kann", "darf", "ich", "wir", "bitte", "jetzt", "den", "nach",
    ];
    const TO: &[&str] = &["to", "into", "in", "nach"];
    let (repo, n) = (pr.repo.to_lowercase(), format!("#{}", pr.number));
    let short = repo.rsplit('/').next().unwrap_or(&repo).to_string();
    let mut low = text.to_lowercase();
    for (said, plain) in [(format!("https://github.com/{repo}/pull/{}", pr.number), n.as_str()), (format!("{repo}{n}"), &n), (format!("{short}{n}"), &n)] {
        low = low.replace(&said, plain);
    }
    for (said, plain) in [("gh pr merge", "merge"), ("--delete-branch", ""), ("go ahead and merge", "merge"), ("squash and merge", "merge"), ("rebase and merge", "merge"), ("approve and merge", "merge"), ("is it ok to", ""), ("is it okay to", "")] {
        low = low.replace(said, plain);
    }
    let (title, whole) = (pr.title.to_lowercase(), low);
    let words = without_its_names(in_words(&whole), &title, &repo);
    let base = pr.base.to_lowercase();
    let base: Vec<&str> = base.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let number = |w: &str| w.parse() == Ok(pr.number);
    // (The word before the PR, or before its base, "pr" and "the" left out.)
    let before = |i: usize| words[..i].iter().rev().find(|w| !["pr", "pull", "request", "the", "den"].contains(w)).copied().unwrap_or("");
    let next = |i: usize| words.get(i + 1).copied().unwrap_or("");
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        // (Its base, after "into": "main" in "Merge main into #61?" is what goes in there.)
        if !base.is_empty() && words[i..].starts_with(&base) && TO.contains(&before(i)) {
            i += base.len();
            continue;
        }
        let fine = match w {
            _ if number(w) => ![TO, &["for", "from", "on"]].concat().contains(&before(i)),
            "pr" | "pull" | "request" => words[i..].iter().find(|w| !["pr", "pull", "request"].contains(w)).is_some_and(|w| number(w)),
            "in" => ["go", "goes", "going"].contains(&before(i)) || !base.is_empty() && words[i + 1..].starts_with(&base),
            "goes" | "going" => ["in", "into"].contains(&next(i)),
            "merged" => ["be", "get", "gets", "being"].contains(&before(i)),
            "get" | "gets" | "being" => next(i) == "merged",
            "waiting" | "waits" => ["for", "on"].contains(&next(i)),
            "for" | "on" => ["you", "your", "yours", "me", "us"].contains(&next(i)),
            _ => WORDS.contains(&w) || more.contains(&w),
        };
        if !fine {
            return false;
        }
        i += 1;
    }
    true
}

fn in_words(low: &str) -> Vec<&str> {
    low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// `words` without what is another name of a PR in them: its title, whole or after its "feat(cart): ", and its repo, each
/// with the "of" or "in" before it. Only word for word, and all of it: a part of a title may be another PR's.
fn without_its_names<'a>(words: Vec<&'a str>, title: &str, repo: &str) -> Vec<&'a str> {
    let after = title.split_once(": ").filter(|(kind, _)| kind.split_whitespace().count() <= 2).map_or("", |(_, t)| t);
    let names = [title, after, repo, repo.rsplit('/').next().unwrap_or("")].map(in_words);
    let mut out: Vec<&str> = vec![];
    let mut i = 0;
    while i < words.len() {
        match names.iter().filter(|n| !n.is_empty() && words[i..].starts_with(n)).map(Vec::len).max() {
            Some(n) => {
                out.pop_if(|w| ["of", "in", "from", "for", "on"].contains(w));
                i += n;
            }
            None => {
                out.push(words[i]);
                i += 1;
            }
        }
    }
    out
}

/// `text`, an answer to what asks for the merge of `pr`, is about no other: it names none, and each word of a yes, or
/// of what it says of a merge, is about that one. (Any other answer is free: "Look at the door first".)
fn is_of_that_merge(text: &str, pr: &Pr) -> bool {
    const FINE: &[&str] = &["it", "this", "that", "not", "yet", "later", "don", "t", "no", "wait", "commit", "a", "ja", "yeah", "yep", "sure", "ahead"];
    let (links, numbers) = named_prs(text);
    let words: Vec<String> = text.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(String::from).collect();
    let others = words.iter().any(|w| ["prs", "both", "all"].contains(&w.as_str())) || words.iter().any(|w| w == "pr") && links.is_empty() && numbers.is_empty();
    let yes = words.iter().find(|w| !w.is_empty()).is_some_and(|w| ["yes", "yeah", "yep", "ja", "ok", "okay", "sure", "go", "do", "please", "bitte"].contains(&w.as_str()));
    !others && links.iter().all(|k| *k == pr.key().to_lowercase()) && numbers.iter().all(|n| *n == pr.number) && (!yes && !speaks_of_a_merge(text) && !brings_in(text) || asks_just_that_merge(text, pr, FINE))
}

/// The sentences of a message: a wrapped line goes on, a list's item, a heading and a table's row each stand alone. A
/// code block says nothing.
fn message_sentences(text: &str) -> Vec<String> {
    let fence = |l: &str| l.starts_with("```") || l.starts_with("~~~");
    // (Cut off within one, what is in it can't be told.)
    let fenced = text.lines().filter(|l| fence(l.trim())).count() % 2 == 0;
    let (mut blocks, mut code, mut goes_on) = (Vec::<String>::new(), false, false);
    for line in text.lines().map(str::trim) {
        if fence(line) || line.is_empty() || code {
            code ^= fenced && fence(line);
            goes_on = false;
            continue;
        }
        let alone = line.starts_with('|') || line.starts_with('#') && line.trim_start_matches('#').starts_with(' ');
        match blocks.last_mut().filter(|_| goes_on && !alone && !crate::describe::listed(line)) {
            Some(b) => {
                b.push(' ');
                b.push_str(line);
            }
            None => blocks.push(line.into()),
        }
        goes_on = !alone;
    }
    let mut out = vec![];
    for b in &blocks {
        let mut from = 0;
        for (i, c) in b.char_indices() {
            let end = i + c.len_utf8();
            if matches!(c, '.' | '!' | '?' | '؟') && b[end..].starts_with(char::is_whitespace) {
                out.push(b[from..end].trim().to_string());
                from = end;
            }
        }
        out.push(b[from..].trim().to_string());
    }
    out
}

/// `text`, about a PR, speaks of its merge in other words: "Can #61 go in?", "Shall it land?", "#61 into dev?", "Is it
/// good to go?".
fn brings_in(text: &str) -> bool {
    let low = text.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let to = |w: &str| ["in", "into", "to", "nach"].contains(&w);
    words.iter().any(|w| ["land", "lands", "landing", "ship", "ships", "shipping", "squash", "approve", "rein"].contains(w))
        || words.last() == Some(&"go")
        || words.windows(2).any(|w| {
            ["go", "goes", "going", "get", "gets", "take", "bring", "let", "pull"].contains(&w[0]) && ["in", "into"].contains(&w[1])
                || to(w[0]) && ["dev", "develop", "main", "master", "staging", "production"].contains(&w[1])
        })
}

/// `text` has a word of a merge that may be to come: "merge", "merging", "be merged".
fn speaks_of_a_merge(text: &str) -> bool {
    let low = text.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    says_merge(&low) || words.contains(&"mergen") || words.windows(2).any(|w| w[1] == "merged" && ["be", "get", "gets", "being", "getting", "it", "them", "this"].contains(&w[0]))
}

/// PRs by their numbers, for a line about them: "#61", "#61 and #62"; with the repo's name when there are several.
pub fn in_numbers(keys: &[String]) -> String {
    let parts: Vec<(&str, &str)> = keys.iter().filter_map(|k| k.rsplit_once('#')).collect();
    let one = parts.windows(2).all(|w| w[0].0.eq_ignore_ascii_case(w[1].0));
    let names: Vec<String> = parts.iter().map(|(r, n)| if one { format!("#{n}") } else { format!("{}#{n}", r.rsplit('/').next().unwrap_or(r)) }).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    }
}

/// What changed in a round: decisions that opened, and those that closed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    pub fresh: Vec<String>,
    pub closed: Vec<Decision>,
}

// ---- the book ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub open: Vec<Decision>,
    /// The last ones that closed, newest last.
    pub closed: Vec<Decision>,
    /// Only in its file: kept by a tower whose buttons send no more than their
    /// card shows (an older one's file has none: `Decision::labelled`).
    #[serde(skip_serializing)]
    pub labels: bool,
    /// Waiting PRs that make no merge decision again, by their key: the user
    /// dismissed theirs (`dismissed_prs`), or their space was closed or
    /// archived. Forgotten once the PR no longer waits.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub settled_prs: BTreeMap<String, State>,
    /// How those stood whose merge card the user dismissed, by their key: once one stands otherwise (`Stood`) it is
    /// a card again.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed_prs: BTreeMap<String, Stood>,
    /// Decisions on hold that came back in this change (id, why), for the
    /// daemon to tell once (`Decisions::change` takes them).
    #[serde(skip)]
    pub came_back: Vec<(String, String)>,
    /// What is still to be said of words nobody got (`Decisions::change` does).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owed: Vec<Owed>,
    /// The open PRs whose review is at work, as the PRs last stood (`sync_merges`).
    #[serde(skip)]
    pub at_review: Vec<AtReview>,
    /// The PRs a running "Merge all" still has to merge (`daemon::merges::Merges::holding`).
    #[serde(skip)]
    pub in_chain: Vec<String>,
    /// Waits the tower held in this change because their PR's review is at
    /// work (id, `owner/name#n`), for the daemon to write down (`Decisions::change`).
    #[serde(skip)]
    pub review_held: Vec<(String, String)>,
    /// Its file couldn't be read, so which merges the user holds isn't known: every open PR's counts as
    /// held until that is on the PRs (`Prs::holds_unknown`) and in their file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub holds_lost: bool,
    /// PRs whose merge the user held, and their own file couldn't be written with it: it goes on them from here once
    /// more, also after a new start, until that file has it or the user presses for them. Their card may have let go
    /// of it long since.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub marks_owed: BTreeMap<String, Mark>,
    /// With `holds_lost`: it is on the PRs, and their file may not have it yet. (Not again on one the user pressed for
    /// since. After a new start it is.)
    #[serde(skip)]
    pub holds_marked: bool,
}

/// What became of the answer of a card that is open again (`Book::answer_back`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reopened {
    /// It never went in: the card is as it was, on hold when it was.
    AsItWas,
    /// As `AsItWas`, but it was a tower's own: it had the place of nothing they typed, so
    /// what they typed before an answer of theirs stays answered by that one.
    Own,
    /// It went in and never arrived. The user can't know: their phone rings (it does for
    /// `back`), and the card is on hold no longer.
    Lost,
    /// The tower stopped as it went in, and nobody can tell whether it did. As `Lost`, but nothing says that it isn't there.
    Untold,
    /// It is there, and the user gave another one, which the card offers: on hold no longer either.
    Another,
}

impl Book {
    /// The book in `path`. A file that doesn't parse is kept aside and the book starts empty.
    pub fn load(path: &Path) -> Book {
        let lost = || Book { holds_lost: true, ..Default::default() };
        let mut book: Book = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                let aside = path.with_extension(format!("bad-{}.json", crate::history::now_ms()));
                let _ = std::fs::copy(path, &aside);
                eprintln!("[decisions] {} unreadable ({e}); kept as {}", path.display(), aside.display());
                lost()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Book::default(),
            Err(e) => {
                eprintln!("[decisions] {} can't be read: {e}", path.display());
                lost()
            }
        };
        if !std::mem::take(&mut book.labels) {
            book.open.iter_mut().chain(&mut book.closed).for_each(Decision::labelled);
        }
        // (Whoever carried them out stopped with the last run. A card that was over by then gives its own back now.)
        for d in book.open.iter_mut().chain(&mut book.closed) {
            for n in d.nobodys.iter_mut().filter(|n| n.going) {
                (n.going, n.cut_off) = (false, true);
                if d.closed_ms.is_some() && d.state != State::Dismissed && !n.are_in(&d.answer) {
                    book.owed.push(Owed { card: d.id.clone(), of: n.clone(), why: OVER.into(), ..Default::default() });
                }
            }
        }
        book
    }

    /// Written whole: a temporary file, then a rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut kept = serde_json::to_value(self)?;
        kept["labels"] = true.into();
        std::fs::write(&tmp, serde_json::to_vec_pretty(&kept)?)?;
        crate::kept::make_way(path)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// A decision by its id: an open one, else one that closed lately.
    pub fn find(&self, id: &str) -> Option<&Decision> {
        self.open.iter().find(|d| d.id == id).or_else(|| self.closed.iter().rev().find(|d| d.id == id))
    }

    /// The open decisions in queue order: heaviest first (sessions waiting x
    /// how long they have), then oldest first.
    pub fn ordered(&self, now: u64) -> Vec<&Decision> {
        let mut v: Vec<&Decision> = self.open.iter().collect();
        v.sort_by(|a, b| b.weight(now).cmp(&a.weight(now)).then(a.first_ms.cmp(&b.first_ms)).then(a.id.cmp(&b.id)));
        v
    }

    fn add(&mut self, mut d: Decision, now: u64) -> String {
        // Closed minutes ago and asked again under its key (a merge card that
        // stopped, a dialog that came back after its answer): the same card,
        // which says so, not a new one beside the old.
        if !d.key.is_empty()
            && let Some(i) = self.closed.iter().rposition(|c| {
                let ago = c.closed_ms.map(|t| now.saturating_sub(t)).unwrap_or(u64::MAX);
                // Those still on it when it closed: a question's have left it by then, so a prompt asked
                // again is a new card, notified (what a turn ended on: `unanswered_again`).
                let same_who = c.sessions.iter().any(|w| d.sessions.iter().any(|x| x.address == w.address));
                // A raise: only word for word, and once answered it is a new card (`answered_lately`), so that no
                // answer on its way to the old one counts for it.
                let raise = matches!(d.kind, Kind::Raised | Kind::Choice);
                let same = !raise || c.state != State::Answered && same_words((&c.title, &c.detail, &c.full, &c.options), (&d.title, &d.detail, &d.full, &d.options));
                (c.key == d.key || same_who && (c.keyed(&d.key) || c.keyed(words_key(&d.key))))
                    && same
                    && !self.open.iter().any(|o| o.id == c.id)
                    && match c.state {
                        // (Not a prompt the tower can't read: it may be another one, and is said, so under an id the phone has not seen.)
                        _ if c.kind == Kind::Blocked => false,
                        // (What a turn ended on, with other answers: it isn't told again, so it is a new card.)
                        State::Stopped if d.turn_end && !same_options(&c.options, &d.options) => false,
                        State::Stopped => ago < AGAIN_MS && (c.kind == Kind::Merge || same_who),
                        State::Answered => ago < AGAIN_ANSWERED_MS && same_who,
                        _ => false,
                    }
            })
        {
            let old = self.closed.remove(i);
            let how = match (old.state, old.answer.trim()) {
                (State::Answered, a) if !a.is_empty() => format!("you answered \"{}\"", clip(a, 120)),
                (State::Answered, _) => "you answered it".to_string(),
                (_, a) if !a.is_empty() => format!("it ended: {}", clip(a, 120)),
                (s, _) => format!("it was {}", s.word()),
            };
            // One that only stopped isn't said again; one the user answered is a new ask, said as one.
            d.told = old.told && old.state != State::Answered;
            return self.back(old, d, &how, now);
        }
        if d.first_ms == 0 || d.first_ms > now {
            d.first_ms = now;
        }
        d.last_ms = now;
        d.count = d.count.max(1);
        d.id = id_of(&d.key, d.first_ms);
        // The same key opened in the same millisecond as one that closed: still its own id.
        while self.find(&d.id).is_some() {
            d.first_ms += 1;
            d.id = id_of(&d.key, d.first_ms);
        }
        let id = d.id.clone();
        self.open.push(d);
        id
    }

    /// `key` for a new card of `session`'s: with the session behind it when
    /// another open card has the same words, about something else.
    fn free_key(&self, key: &str, session: &str) -> String {
        let free = |k: &String| !self.open.iter().any(|d| &d.key == k);
        let own = (2..).map(|n| format!("{key} @{session}-{n}"));
        [key.to_string(), format!("{key} @{session}")].into_iter().chain(own).find(free).unwrap_or_default()
    }

    /// `old`, over, is asked again as `d`: the same card (its id), which says so.
    fn back(&mut self, old: Decision, mut d: Decision, how: &str, now: u64) -> String {
        d.id = old.id.clone();
        d.first_ms = old.first_ms;
        d.count = old.count + 1;
        d.last_ms = now;
        d.again = Some(Back { why: format!("Asked again: {how}"), at_ms: now });
        self.open.push(d);
        old.id
    }

    /// The last card of what `a`, a turn's end, asks, when that went away with
    /// nobody's answer (`AGAIN_UNANSWERED_MS`).
    fn left_at(&self, a: &Asked, now: u64) -> Option<usize> {
        let i = self.closed.iter().rposition(|c| a.turn_end && c.turn_end && c.kind == a.kind && c.space == a.space && c.is_of(&a.who.address) && c.keyed(&a.key))?;
        let c = &self.closed[i];
        // (Not one that gave words of theirs back: they answered it, as far as they knew, so it is a new card, and said.)
        let lately = c.closed_ms.is_some_and(|t| now.saturating_sub(t) < AGAIN_UNANSWERED_MS) && c.unheard().is_empty();
        (lately && (c.unanswered() || c.state == State::Stopped) && !self.open.iter().any(|o| o.id == c.id)).then_some(i)
    }

    /// The card nobody answered that `a` asks again. Only with the answers that
    /// were on it: it isn't told again, and who knows it by its id taps what
    /// they saw there. With others it is a new card.
    fn unanswered_again(&self, a: &Asked, now: u64) -> Option<usize> {
        self.left_at(a, now).filter(|i| self.closed[*i].unanswered() && same_options(&self.closed[*i].options, &a.options))
    }

    /// The card whose answers `a` is to be asked with: what it asks may come
    /// back as that card.
    pub fn left_open(&self, a: &Asked, now: u64) -> Option<&Decision> {
        self.left_at(a, now).map(|i| &self.closed[i])
    }

    /// The answer of `id` was taken back before it went in to `who`: it
    /// waits for the user again, asked by those, and says so (`why`). They
    /// answered it, so it isn't said again. False: no decision has that id,
    /// or it is asked anew under another by now. `how`: what
    /// became of the answer.
    pub fn answer_back(&mut self, id: &str, who: &[Who], why: &str, now: u64, how: Reopened) -> bool {
        if let Some(i) = self.closed.iter().rposition(|d| d.id == id) {
            if self.open.iter().any(|o| o.id == id || o.key == self.closed[i].key) {
                return false;
            }
            let mut d = self.closed.remove(i);
            (d.closed_ms, d.left) = (None, None);
            // (What nobody had was given back as it closed, but for what this answer took the place
            // of: it is back with it, as this one isn't in. No tower was asked those meanwhile.)
            d.before = None;
            let since = d.else_ms;
            let given = |at_ms: u64| since.is_none_or(|t| at_ms > t);
            d.asked_back.retain(|a| !(a.with_nobody() && given(a.at_ms)));
            d.nobodys.retain(|n| !n.going && !given(n.at_ms));
            for a in d.asked_back.iter_mut().filter(|a| a.with_nobody() && a.unreached.is_empty()) {
                (a.unreached, a.unreached_ms) = ("you answered it meanwhile".into(), Some(a.at_ms + 1));
            }
            d.sessions = who.to_vec();
            d.told = true;
            self.open.push(d);
        }
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return false };
        d.state = State::Open;
        d.answer.clear();
        d.via.retain(|v| !who.iter().any(|w| w.address == v.session));
        // (Its own line, with the time. `back` is "Back from hold", and rings the phone.)
        let line = Back { why: why.into(), at_ms: now };
        let unasked = matches!(how, Reopened::Lost | Reopened::Untold);
        (d.back, d.again) = (unasked.then(|| line.clone()), Some(line));
        if !matches!(how, Reopened::AsItWas | Reopened::Own) {
            d.hold = None;
        }
        // (That answer isn't in, so it has no place of theirs. While another one is carried out, that one has.)
        if !matches!(how, Reopened::Another | Reopened::Own) {
            if let Some(b) = &mut d.before {
                b.else_ms = None;
                return true;
            }
            d.else_ms = None;
            // (Taken back by themselves, nothing is said: they are at the card. It gives them back when it is over by itself.)
            if unasked {
                let that = if how == Reopened::Lost { "that one isn't in either" } else { "nobody can tell whether that one went in" };
                self.unread_back(id, &format!("you gave another answer meanwhile, and {that} (its card is open again)"));
            }
        }
        true
    }

    /// The open card `id` has the answers of `set` as it is now, with what they send, when
    /// it is the question that stands on it: its first session's (`sync_questions`).
    pub fn offers(&mut self, id: &str, set: &QuestionSet) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id)
            && d.sessions.first().is_some_and(|w| w.question_id.as_deref() == Some(&set.id))
        {
            (d.options, d.sends) = (options_of(set), sends_of(set));
        }
    }

    /// The decision answered with the reply to the question set `set`, or
    /// the one that stands for it: the newest.
    pub fn of_question(&self, set: &str) -> Option<&Decision> {
        self.open.iter().rev().chain(self.closed.iter().rev()).find(|d| {
            d.question_id.as_deref() == Some(set) || d.via.iter().any(|v| v.question.as_deref() == Some(set)) || d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set))
        })
    }

    /// Closes an open decision as `state`. None: it isn't open.
    /// A plan's open question cards, as its questions are now (`questions`:
    /// each one's id and its card, if it has one): a card whose question is
    /// there under another id (renumbered) follows it; one whose question
    /// the plan no longer has at all is over (stopped, and says why). One
    /// whose question is there (asked, answered: its answer closes it) stays,
    /// as does a revision's card (`rev:N`). What moved (card, from, to), and what closed.
    pub fn plan_follow(&mut self, plan: &str, questions: &[(String, Option<String>)], gone_why: &str, now: u64) -> (Vec<(String, String, String)>, Vec<Decision>) {
        let prefix = format!("{PLAN_KEY}{}:", plan.trim());
        let mut moved = vec![];
        let mut over = vec![];
        let cards: Vec<(String, String)> = self.open.iter().filter(|d| d.key.starts_with(&prefix)).map(|d| (d.id.clone(), d.key[prefix.len()..].to_string())).collect();
        for (id, q) in cards {
            if q.starts_with("rev:") {
                continue;
            }
            match questions.iter().find(|(_, card)| card.as_deref() == Some(id.as_str())) {
                Some((now_q, _)) if now_q.eq_ignore_ascii_case(&q) => {}
                Some((now_q, _)) => {
                    if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
                        d.key = plan_key(plan, now_q);
                        moved.push((id.clone(), q.clone(), now_q.clone()));
                    }
                }
                // Its question is there (its card not written on it yet, or another's): it stays.
                None if questions.iter().any(|(x, _)| x.eq_ignore_ascii_case(&q)) => {}
                None => {
                    if let Some(i) = self.open.iter().position(|d| d.id == id) {
                        self.open[i].answer = gone_why.to_string();
                    }
                    if let Some(d) = self.close(&id, State::Stopped, now) {
                        over.push(d);
                    }
                }
            }
        }
        (moved, over)
    }

    pub fn close(&mut self, id: &str, state: State, now: u64) -> Option<Decision> {
        let i = self.open.iter().position(|d| d.id == id)?;
        let mut d = self.open.remove(i);
        d.state = state;
        d.closed_ms = Some(now);
        for w in d.sessions.iter_mut() {
            w.waiting = false;
        }
        if state != State::Dismissed {
            self.owed.extend(d.unheard().into_iter().map(|of| Owed { card: d.id.clone(), of, why: OVER.into(), ..Default::default() }));
        }
        self.closed.push(d.clone());
        // (Not one that has words of theirs behind an answer that may still come to nothing.)
        let mut over = self.closed.len().saturating_sub(KEEP_CLOSED);
        self.closed.retain(|d| {
            let goes = over > 0 && !d.hides(now);
            over -= usize::from(goes);
            !goes
        });
        Some(d)
    }

    /// The user answered it (`with`: the option's label, or their words).
    pub fn answered(&mut self, id: &str, with: &str, now: u64) -> Option<Decision> {
        self.close(id, State::Answered, now)?;
        let d = self.closed.iter_mut().rev().find(|c| c.id == id)?;
        d.answer = with.trim().to_string();
        Some(d.clone())
    }

    /// Where the answer to `id` went.
    pub fn note_via(&mut self, id: &str, via: Vec<Via>) {
        if let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut()).find(|d| d.id == id) {
            d.via = via;
        }
    }

    /// What an open decision is being answered with (a question's answer
    /// goes in through its dialog, and the decision closes when that does):
    /// kept, so the answer can be made a rule afterwards.
    pub fn note_answer(&mut self, id: &str, with: &str) {
        if let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut()).find(|d| d.id == id) {
            d.answer = with.trim().to_string();
        }
    }

    /// More the user asked for on merge card `id`'s PRs, as sent (`Decision::notes`).
    pub fn note_pr(&mut self, id: &str, note: PrNote) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
            d.notes.push(note);
        }
    }

    /// The user typed `words` on `id`, and they are being read: until it is
    /// known whether they settle it, it is shown as one whose answer goes in
    /// (a merge card stays as it is: words never close it). When they were
    /// typed, which names this reading; words typed before are read no longer
    /// (not on a merge card: each says something of its own there): these take
    /// their place when they are an answer, else the user has those back. The
    /// very same words that nobody has yet are these: said once more, not twice.
    pub fn read_words(&mut self, id: &str, words: &str, files: &[String], now: u64) -> Option<u64> {
        let d = self.open.iter_mut().find(|d| d.id == id)?;
        // (Before any goes: whoever still reads one of those names it by its time, and never means these.)
        let last = d.asked_back.iter().map(|a| a.at_ms).chain(d.nobodys.iter().map(|n| n.at_ms)).max();
        if d.kind != Kind::Merge {
            d.says_again(words, files);
            d.reads_no_more();
        }
        let at_ms = last.map_or(now, |t| now.max(t + 1));
        d.asked_back.push(AskedBack { words: words.trim().to_string(), files: files.to_vec(), at_ms, reading: true, ..Default::default() });
        if d.kind != Kind::Merge {
            d.state = State::Answering;
        }
        Some(at_ms)
    }

    /// The words typed on `id` at `at` were read: they settle it (`settle`:
    /// they are carried out now), or ask something back and the card waits for
    /// that. None: the card is over, or the user did something else with it
    /// meanwhile. Put on hold since they typed them, nothing is carried out,
    /// and the card says so; what they asked is still asked. Until an answer is
    /// in (`went_in`), or known not to be (`not_in`), it is one of the card's `nobodys`.
    pub fn words_read(&mut self, id: &str, at: u64, settle: bool) -> Option<Decision> {
        let d = self.open.iter_mut().find(|d| d.id == id)?;
        let i = d.asked_back.iter().position(|a| a.reading && a.at_ms == at)?;
        if d.kind != Kind::Merge {
            d.state = State::Open;
        }
        if settle {
            let a = d.asked_back.remove(i);
            d.nobodys.push(Nobodys { words: a.words.clone(), files: a.files.clone(), at_ms: at, going: !a.stopped, ..Default::default() });
            if a.stopped {
                (d.back, d.again) = (None, Some(Back { why: crate::asked_back::held_line(&a.words), at_ms: at }));
                if d.nobodys.last().is_some_and(|n| !n.on_a_line()) {
                    self.give_back(id, at, "it was put on hold meanwhile");
                }
                self.unread_back(id, "it was put on hold meanwhile");
                return None;
            }
            // (What they typed before that is over with it. On a merge card each says something of its own.)
            if d.kind != Kind::Merge {
                d.takes_place(at - 1);
            }
        } else {
            let n = d.asked_back.iter().map(|a| a.n).max().unwrap_or(0) + 1;
            let a = &mut d.asked_back[i];
            (a.reading, a.n) = (false, n);
            d.say_asked();
            self.unread_back(id, "you typed something else on it meanwhile (its card is still open)");
        }
        self.open.iter().find(|d| d.id == id).cloned()
    }

    /// What was no longer read on the open card `id` as something newer came,
    /// and nothing of the user's has the place of: they have it back (`why`).
    fn unread_back(&mut self, id: &str, why: &str) {
        let Some(d) = self.open.iter().find(|d| d.id == id) else { return };
        let back: Vec<u64> = d.unheard().iter().filter(|n| n.unread).map(|n| n.at_ms).collect();
        back.into_iter().for_each(|at| self.give_back(id, at, why));
    }

    /// The answer typed on `id` at `at` is not the card's any more: it went
    /// in, or it was said already what became of it. (What it does to the words
    /// before it is said by `answers_in` or `answers_not_else`.)
    pub fn went_in(&mut self, id: &str, at: u64) {
        if let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut().rev()).find(|d| d.id == id) {
            d.nobodys.retain(|n| n.at_ms != at);
        }
    }

    /// The answer typed on `id` at `at` goes nowhere: the user has it back
    /// (`why`), unless they dismissed the card, or typed the same in the
    /// terminal since. (A card that is over keeps it: asked again it is a new one, `left_at`.)
    pub fn give_back(&mut self, id: &str, at: u64, why: &str) {
        let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut().rev()).find(|d| d.id == id) else { return };
        let Some(n) = d.nobodys.iter_mut().find(|n| n.at_ms == at) else { return };
        n.going = false;
        if d.state != State::Dismissed {
            self.owed.push(Owed { card: id.to_string(), of: n.clone(), why: why.to_string(), ..Default::default() });
        }
        if d.closed_ms.is_none() {
            d.nobodys.retain(|n| n.at_ms != at);
        }
    }

    /// The answer typed on `id` at `at` couldn't go in (`why`): the card says
    /// so, and keeps the words until somebody has them. The user has them back
    /// at once when the card is over by now, or its line cuts them.
    pub fn not_in(&mut self, id: &str, at: u64, why: &str, now: u64) {
        self.answers_not_else(id);
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return self.give_back(id, at, OVER) };
        let Some(n) = d.nobodys.iter_mut().find(|n| n.at_ms == at) else { return };
        n.going = false;
        let (line, whole) = (crate::asked_back::not_in_line(&n.words, why), n.on_a_line());
        self.say_on(id, &line, now);
        if !whole {
            self.give_back(id, at, &format!("{} (its card is still open)", why.trim_end_matches('.')));
        }
    }

    /// The user answers `id` otherwise now: what they typed on it before is
    /// over, and what of it is still being read is read no longer (not on a
    /// merge card). Until it is in (`answers_in`) or refused (`answers_not_else`).
    pub fn answers_else(&mut self, id: &str, now: u64) {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id && d.kind != Kind::Merge) else { return };
        let last = d.asked_back.iter().map(|a| a.at_ms).chain(d.nobodys.iter().map(|n| n.at_ms)).max().unwrap_or(0);
        d.takes_place(now.max(last));
        if d.reads_no_more() {
            d.state = State::Open;
        }
    }

    /// That answer is in: what they typed before is over.
    pub fn answers_in(&mut self, id: &str) {
        if let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut().rev()).find(|d| d.id == id) {
            d.before = None;
        }
    }

    /// That answer was refused: what they typed before counts again. Nobody
    /// reads on what was being read, so the user has it back; all of it, when
    /// the card is over by now.
    pub fn answers_not_else(&mut self, id: &str) {
        self.as_before(id, "that one couldn't go in either");
    }

    /// The answer that had the place of what the user typed on `id` before
    /// isn't in after all (`how`: "that one didn't reach shop app either"),
    /// and nothing brings its card back: what they typed before is theirs
    /// again. (With the card back, `answer_back` does it.) Once: with several
    /// sessions, for the first of them that didn't get it.
    pub fn other_not_in(&mut self, id: &str, how: &str) {
        let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut().rev()).find(|d| d.id == id) else { return };
        // (While another one is carried out, that one has the place.)
        if let Some(b) = &mut d.before {
            b.else_ms = None;
            return;
        }
        let Some(until) = d.else_ms.take() else { return };
        let why = format!("you gave another answer meanwhile, and {how}");
        if d.closed_ms.is_none() {
            self.unread_back(id, &format!("{why} (its card is still open)"));
        } else if d.state != State::Dismissed {
            self.hidden_back(id, until, &why);
        }
    }

    /// What was typed on the card `id`, over by now, up to `until`: an answer
    /// had its place as the card closed, so nobody gave it back then. (What
    /// they typed later was given back as it closed.)
    fn hidden_back(&mut self, id: &str, until: u64, why: &str) {
        let Some(d) = self.closed.iter().rev().find(|d| d.id == id) else { return };
        let hidden = d.unheard().into_iter().filter(|n| n.at_ms <= until);
        self.owed.extend(hidden.map(|of| Owed { card: id.to_string(), of, why: why.into(), ..Default::default() }));
    }

    /// Nobody carries out any more what the last run did as it stopped, but
    /// for what is noted elsewhere (`noted_there`, called before this): as refused.
    pub fn nobody_carries_on(&mut self) {
        let left: Vec<String> = self.open.iter().chain(&self.closed).filter(|d| d.before.is_some()).map(|d| d.id.clone()).collect();
        for id in left {
            if let Some(d) = self.open.iter_mut().chain(&mut self.closed).find(|d| d.id == id) {
                // (Answered: it was in, and only that wasn't written down yet.)
                d.before = d.before.take().filter(|_| d.state != State::Answered).map(|b| Before { answers: 1, ..b });
            }
            self.as_before(&id, "the tower stopped just then");
        }
    }

    fn as_before(&mut self, id: &str, why: &str) {
        let Some(d) = self.open.iter_mut().chain(self.closed.iter_mut().rev()).find(|d| d.id == id) else { return };
        let Some(mut before) = d.before.take() else { return };
        before.answers -= 1;
        if before.answers > 0 {
            d.before = Some(before);
            return;
        }
        let until = std::mem::replace(&mut d.else_ms, before.else_ms);
        if d.closed_ms.is_none() {
            self.unread_back(id, &format!("you gave another answer meanwhile, and {why} (its card is still open)"));
        } else if let Some(until) = until.filter(|_| d.state != State::Dismissed) {
            self.hidden_back(id, until, OVER);
        }
    }

    /// The user said `words` in the session's terminal: the same words, typed
    /// on `id` and with nobody yet, are where they belong.
    pub fn said_there(&mut self, id: &str, words: &str) {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return };
        let same = |w: &str| crate::daemon::typed::words(w) == crate::daemon::typed::words(words);
        let read = d.asked_back.iter().filter(|a| a.reading).count();
        d.asked_back.retain(|a| !(a.with_nobody() && same(&a.words)));
        d.nobodys.retain(|n| !same(&n.words));
        if read > 0 && !d.asked_back.iter().any(|a| a.reading) && d.kind != Kind::Merge {
            d.state = State::Open;
        }
    }

    /// The answers the last run was carrying out as it stopped (`noted_there`
    /// has those that are looked for elsewhere): the card says so, and the
    /// user has the words back. (A card that is over by now gave them back as it closed.)
    pub fn cut_off(&mut self) {
        let mut cut: Vec<(String, u64)> = vec![];
        for d in &mut self.open {
            for n in d.nobodys.iter().filter(|n| n.cut_off) {
                (d.back, d.again) = (None, Some(Back { why: crate::asked_back::cut_off_line(&n.words), at_ms: n.at_ms }));
                cut.push((d.id.clone(), n.at_ms));
            }
        }
        for (id, at) in cut {
            self.give_back(&id, at, "its card is open again. Look there before you answer again");
        }
    }

    /// No session is there for the answer `said` to `id`: a tower is to act on it.
    pub fn reached_nobody(&mut self, id: &str, said: &str, now: u64) {
        self.owed.push(Owed { card: id.to_string(), of: Nobodys { words: said.trim().to_string(), at_ms: now, ..Default::default() }, to_a_tower: true, ..Default::default() });
    }

    /// The user's answer to `id` waited in the queue as `sent`, and its task was dropped: they hear that it isn't sent.
    pub fn dropped(&mut self, id: &str, sent: &str, now: u64) {
        let pressed = sent == ONCE_MORE;
        let words = if pressed { "Try again" } else { sent.strip_prefix(THEY_SAY).unwrap_or(sent) };
        self.owed.push(Owed { card: id.to_string(), of: Nobodys { words: words.into(), at_ms: now, ..Default::default() }, why: "its task was dropped before it was sent".into(), pressed, ..Default::default() });
    }

    /// What is to be said now of words nobody got, each with its card. (To a
    /// tower only when one can be told, `towers`.) It is owed until `said`.
    pub fn to_say(&mut self, towers: bool) -> Vec<(Decision, Owed)> {
        let mut all = vec![];
        for i in 0..self.owed.len() {
            let o = &self.owed[i];
            if o.saying || o.to_a_tower && !towers {
                continue;
            }
            let card = self.find(&o.card).cloned().unwrap_or_else(|| Decision { id: o.card.clone(), title: o.card.clone(), ..Default::default() });
            all.push((card, o.clone()));
            (self.owed[i].saying, self.owed[i].begun) = (true, true);
        }
        all
    }

    /// `o` was said.
    pub fn said(&mut self, o: &Owed) {
        self.owed.retain(|x| !(x.saying && x.card == o.card && x.of == o.of && x.to_a_tower == o.to_a_tower));
    }

    /// The question `set` has an answer that is noted as going in, or waits
    /// (`said`): what becomes of it is told there. The same words of a run
    /// that stopped are no longer the card's.
    pub fn noted_there(&mut self, set: &str, said: &str) {
        let has = |n: &Nobodys| n.cut_off && n.are_in(said);
        let of = |d: &Decision| d.question_id.as_deref() == Some(set) || d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set)) || d.via.iter().any(|v| v.question.as_deref() == Some(set));
        for d in self.open.iter_mut().chain(&mut self.closed).filter(|d| of(d)) {
            d.nobodys.retain(|n| !has(n));
            // (It has the place of what they typed before.)
            d.before = None;
            self.owed.retain(|o| o.card != d.id || !has(&o.of));
        }
    }

    /// A tower has the question that was typed on `id` at `at`.
    pub fn asked_on(&mut self, id: &str, at: u64) {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return };
        let own = d.says_asked();
        let Some(a) = d.asked_back.iter_mut().find(|a| a.at_ms == at) else { return };
        a.told = true;
        let was = std::mem::take(&mut a.unreached);
        a.unreached_ms = None;
        // (A newer line, "Back from hold …", stays.)
        if !was.is_empty() && own {
            d.say_asked();
        }
    }

    /// No tower could be reached (`why`) with the question typed on `id` at
    /// `at`: its line on the card says so. Not when it is answered by now.
    pub fn asked_nobody(&mut self, id: &str, at: u64, why: &str, now: u64) {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return };
        let own = d.says_asked();
        // (No other question's time, nor an answer's.)
        let taken: Vec<u64> = d.asked_back.iter().flat_map(|a| [Some(a.at_ms), a.answered_ms]).flatten().collect();
        let Some(a) = d.asked_back.iter_mut().find(|a| a.at_ms == at && a.answer.is_empty()) else { return };
        // Tried in vain once more, at a start: the user knows it, and a newer line stays.
        let known = !a.unreached.is_empty();
        a.unreached = why.trim().to_string();
        a.unreached_ms = a.unreached_ms.or_else(|| (now..).find(|t| !taken.contains(t)));
        if own || !known {
            d.say_asked();
        }
    }

    /// The user did something else with `id` while their words were being
    /// read: those are over. False: none were.
    pub fn stop_reading(&mut self, id: &str) -> bool {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id && d.asked_back.iter().any(|a| a.reading)) else { return false };
        d.asked_back.retain(|a| !a.reading);
        d.nobodys.retain(|n| !n.unread);
        if d.kind != Kind::Merge {
            d.state = State::Open;
        }
        true
    }

    /// The words being read on `id` were taken back, and not by the user's own
    /// tap: the card says so (`why`), unless a question of theirs waits on it.
    pub fn say_taken(&mut self, id: &str, why: &str, now: u64) {
        if self.open.iter().any(|d| d.id == id && !d.asked_back.iter().any(|a| !a.reading && a.answer.is_empty())) {
            self.say_on(id, why, now);
        }
    }

    /// The words that were being read when the daemon stopped, and the
    /// questions no tower had by then: (card, when they were typed) each.
    pub fn unasked(&self) -> Vec<(String, u64)> {
        self.open.iter().flat_map(|d| d.asked_back.iter().filter(|a| a.reading || !a.told && a.answer.is_empty()).map(|a| (d.id.clone(), a.at_ms))).collect()
    }

    /// Question `n` that the user asked back on `id` is answered by `by`: on
    /// the card, with when. An answer to one that has one takes its place.
    pub fn explain(&mut self, id: &str, n: u32, answer: &str, by: &str, now: u64) -> Option<Decision> {
        let d = self.open.iter_mut().find(|d| d.id == id)?;
        let a = d.asked_back.iter_mut().find(|a| !a.reading && a.n == n)?;
        (a.answer, a.by, a.answered_ms, a.told) = (answer.trim().to_string(), by.trim().to_string(), Some(now), true);
        (a.unreached, a.unreached_ms) = (String::new(), None);
        d.say_asked();
        Some(d.clone())
    }

    /// A line of its own on the open card `id` (`Decision::again`).
    pub fn say_on(&mut self, id: &str, why: &str, now: u64) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
            (d.back, d.again) = (None, Some(Back { why: why.trim().to_string(), at_ms: now }));
        }
    }

    /// The user's answer stopped on its way in to `who`, for `why`: the open card `id` says so until one goes in.
    pub fn answer_stopped(&mut self, id: &str, who: &str, why: &str, now: u64) {
        self.say_on(id, &format!("Your answer to {who} {STOPPED} ({})", why.trim().trim_end_matches('.')), now);
    }

    /// One went in, sent or not yet: that line is over. (Any other line of its own stays.)
    pub fn answer_went_in(&mut self, id: &str) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
            d.again.take_if(|a| a.why.starts_with("Your answer to ") && a.why.contains(STOPPED));
        }
    }

    /// Who is answering `id` (`Decision::by`), kept as it closes.
    pub fn note_by(&mut self, id: &str, by: &str) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
            d.by = by.trim().to_string();
        }
    }

    /// The user was told of a card that stands for the question set `set`, or stood for it.
    fn told_of(&self, set: &str) -> bool {
        self.open.iter().chain(&self.closed).any(|d| d.told && d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set)))
    }

    /// The user was told of `id` now, unless they were before: true the first time.
    pub fn claim_told(&mut self, id: &str) -> Option<bool> {
        let d = self.open.iter_mut().find(|d| d.id == id)?;
        let first = !d.told;
        d.told = true;
        Some(first)
    }

    /// The question sets that are the user's now, as decisions: each joins
    /// the decision of its key (a new session there counts once), a session
    /// that no longer asks leaves, and a decision nobody asks any more
    /// closes. `ended`: how a question set that is over ended, by its id.
    pub fn sync_questions(&mut self, asked: &[Asked], ended: &dyn Fn(&str) -> State, now: u64) -> Changes {
        let mut ch = Changes::default();
        // A turn ends on what its session asked just before, and that one is being answered, or was
        // a dialog: it is over, and this is asked anew.
        for a in asked.iter().filter(|a| a.turn_end) {
            if let Some(d) = self.open.iter_mut().find(|d| {
                d.keyed(&a.key) && (d.state == State::Answering || !d.turn_end) && d.sessions.len() == 1 && d.sessions[0].address == a.who.address && d.sessions[0].question_id != a.who.question_id
            }) {
                d.key.push_str(" (over)");
            }
        }
        // The same dialog read again under other words: its decision follows it.
        for a in asked {
            let Some(old) = a.replaces.as_deref() else { continue };
            if let Some(at) =
                self.open.iter().position(|d| d.kind.asks() && d.sessions.len() == 1 && d.sessions[0].question_id.as_deref() == Some(old))
                && !self.open[at].keyed(&a.key)
            {
                self.open[at].key = self.free_key(&a.key, &a.who.address);
            }
        }
        // Which card each set is on (set, card): its own, whatever other sessions ask in the same words
        // (its answer goes to who is on it). A card an older tower shared stays its first session's.
        let mut seats: Vec<(&Asked, String)> = vec![];
        for d in self.open.iter().filter(|d| d.kind.asks()) {
            // (Its very question may be under another key by now: the brain has read it, or an older tower kept it.)
            let its = |w: &Who, a: &Asked| a.who.address == w.address && (d.keyed(&a.key) || (w.question_id.is_some() && w.question_id == a.who.question_id));
            let here: Vec<&Asked> = d.sessions.iter().filter_map(|w| asked.iter().find(|a| its(w, a))).collect();
            let same = |a: &&&Asked| d.sessions.iter().any(|w| w.question_id == a.who.question_id);
            if let Some(a) = here.iter().find(same).or(here.first()) {
                seats.push((a, d.id.clone()));
            }
        }
        for i in 0..self.open.len() {
            let on: Vec<&Asked> = seats.iter().filter(|(_, id)| *id == self.open[i].id).map(|(a, _)| *a).collect();
            if let Some(first) = on.first().filter(|_| on.iter().all(|a| !self.open[i].keyed(&a.key))) {
                self.open[i].key = self.free_key(&first.key, &first.who.address);
            }
        }
        for a in asked {
            let on = seats.iter().find(|(s, _)| std::ptr::eq(*s, a)).map(|(_, id)| id.clone());
            match on.and_then(|id| self.open.iter_mut().find(|d| d.id == id)) {
                Some(d) => match d.sessions.iter_mut().find(|w| w.address == a.who.address) {
                    Some(w) => *w = a.who.clone(),
                    None => {
                        d.sessions.push(a.who.clone());
                        d.count += 1;
                        d.last_ms = now;
                    }
                },
                None => {
                    // It was on a card an older tower shared: this one is new to the user.
                    let parted = self.open.iter().any(|d| d.kind.asks() && d.keyed(&a.key) && d.is_of(&a.who.address));
                    let d = Decision {
                        key: self.free_key(&a.key, &a.who.address),
                        kind: a.kind,
                        space: a.space.clone(),
                        sessions: vec![a.who.clone()],
                        turn_end: a.turn_end,
                        options: a.options.clone(),
                        first_ms: a.at_ms,
                        // The same dialog under another key, beside others who asked its old words: told
                        // with them. Read again before it had a card: the user has heard nothing of it.
                        told: !parted && a.replaces.as_deref().is_some_and(|old| self.told_of(old)),
                        ..Default::default()
                    };
                    let id = match self.unanswered_again(a, now) {
                        Some(i) => {
                            let old = self.closed.remove(i);
                            let told = old.told || d.told;
                            self.back(old, Decision { told, ..d }, "its session went on without an answer", now)
                        }
                        None => self.add(d, now),
                    };
                    // A raise about just that session in the very same words, with nothing more to read:
                    // the question is where it is answered, and what was told of the raise is told of it.
                    // (Any other raise stays beside it, however alike: its answer is for what the user
                    // read. An answer that settles both closes both, `Decisions::answered_its_question`.)
                    let over: Vec<(String, bool)> = self
                        .open
                        .iter()
                        .filter(|r| {
                            matches!(r.kind, Kind::Raised | Kind::Choice)
                                && r.key.starts_with("raise:")
                                && r.full.trim().is_empty()
                                && r.detail.trim().is_empty()
                                && matches!(&r.sessions[..], [w] if w.address == a.who.address)
                                && Decision::says_just(&a.key, &a.title, r.space.as_deref(), &r.title)
                        })
                        .map(|r| (r.id.clone(), r.told))
                        .collect();
                    if over.iter().any(|(_, told)| *told)
                        && let Some(q) = self.open.iter_mut().find(|q| q.id == id)
                    {
                        q.told = true;
                    }
                    for (rid, _) in over {
                        if self.close(&rid, State::Stopped, now).is_some()
                            && let Some(c) = self.closed.iter_mut().rev().find(|c| c.id == rid)
                        {
                            c.answer = format!("asked in its session's own question {id}");
                            ch.closed.push(c.clone());
                        }
                    }
                    seats.push((a, id.clone()));
                    ch.fresh.push(id);
                }
            }
        }
        // Two cards that end on the same words, about different things: each says what it is about.
        let lead = |d: &Decision| seats.iter().filter(|(_, id)| *id == d.id).map(|(a, _)| *a).find(|a| d.sessions.iter().any(|w| w.address == a.who.address));
        let titles: Vec<String> = self.open.iter().filter(|d| d.kind.asks()).filter_map(|d| lead(d).map(|a| normalise(&a.title))).collect();
        let mut over = vec![];
        for d in self.open.iter_mut().filter(|d| d.kind.asks()) {
            let mine: Vec<&Asked> = seats.iter().filter(|(_, id)| *id == d.id).map(|(a, _)| *a).collect();
            // (Words that are only being read are no answer that goes in.)
            let answering = d.state == State::Answering && !d.asked_back.iter().any(|a| a.reading);
            let mut left = d.left;
            d.sessions.retain(|w| {
                let stays = mine.iter().any(|a| a.who.address == w.address);
                if !stays {
                    let how = w.question_id.as_deref().map(ended).unwrap_or(State::Stopped);
                    left = Some(left.map_or(how, |l| l.over(how)));
                    // (One that only moved to its own card has that one, not this.)
                    let moved = asked.iter().any(|a| a.who.question_id == w.question_id);
                    if !moved && !d.asked_by.contains(&w.address) {
                        d.asked_by.push(w.address.clone());
                    }
                }
                stays
            });
            d.left = left;
            // Its card is its first session's set.
            if let Some(lead) = d.sessions.first().and_then(|w| mine.iter().find(|a| a.who.address == w.address)) {
                (d.kind, d.turn_end, d.asked, d.also) = (lead.kind, lead.turn_end, lead.asked.clone(), lead.also.clone());
                let twin = titles.iter().filter(|t| **t == normalise(&lead.title)).count() > 1;
                d.title = if twin && !lead.line.is_empty() { lead.line.clone() } else { lead.title.clone() };
                d.detail = lead.detail.clone();
                d.full = lead.full.clone();
                (d.run, d.reading) = (lead.run.clone(), lead.reading);
                if let Some(s) = &lead.does {
                    d.gist = Some(crate::gist::Gist { ask: s.ask.clone(), summary: s.summary.clone(), of: crate::gist::hash(d) });
                }
                d.why = lead.why.clone();
                d.cut = lead.cut;
                d.options = lead.options.clone();
                d.sends = lead.sends.clone();
                d.scores = lead.scores.clone();
                d.tabs = lead.tabs;
                d.question_id = lead.who.question_id.clone();
            }
            d.state = if mine.iter().any(|a| a.answering) || d.asked_back.iter().any(|a| a.reading && !a.stopped) { State::Answering } else { State::Open };
            if d.sessions.is_empty() {
                // An answer was going in: never one nobody answered (`unanswered`).
                if answering && d.answer.is_empty() {
                    d.answer = "answered from the tower".into();
                }
                over.push((d.id.clone(), d.left.unwrap_or(State::Stopped)));
            }
        }
        for (id, state) in over {
            ch.closed.extend(self.close(&id, state, now));
        }
        // A wait for a merge under review is held as it comes: never shown, never said.
        self.hold_merge_waits(now);
        ch
    }

    /// The PRs a wait asks the user to merge (`merge_asked`), of `prs` (repo,
    /// number, base, space): those in the wait's space. Its message may name
    /// more than one ("release PR #41 … after #12 went out").
    fn merge_wait_prs<'a, T>(d: &Decision, prs: &'a [T], of: impl Fn(&T) -> (&str, u64, &str, Option<&str>)) -> Vec<&'a T> {
        if d.kind != Kind::Question || !crate::questions::is_wait(&d.why) {
            return vec![];
        }
        prs.iter()
            .filter(|p| {
                let (repo, n, base, space) = of(p);
                space_part(space) == space_part(d.space.as_deref()) && merge_asked(&d.why, &d.title, d.tabs, d.read(), repo, n, base)
            })
            .collect()
    }

    /// Waits that ask the user to merge a PR whose review is at work
    /// (`at_review`) go on hold, the tower's: out of the queue and unsaid
    /// until the review is over (`free_merge_waits`), or its merge card
    /// takes them in.
    fn hold_merge_waits(&mut self, now: u64) {
        let at = std::mem::take(&mut self.at_review);
        for d in self.open.iter_mut().filter(|d| d.hold.is_none()) {
            let Some(p) = Self::merge_wait_prs(d, &at, |p| (p.repo.as_str(), p.number, p.base.as_str(), p.space.as_deref())).into_iter().next() else { continue };
            d.hold = Some(Hold { reason: REVIEW_WAITS.into(), by: "tower".into(), since_ms: now, until_prs: vec![], weighed: vec![], seen: d.seen(), ..Default::default() });
            self.review_held.push((d.id.clone(), format!("{}#{}", p.repo, p.number)));
        }
        self.at_review = at;
    }

    /// Waits held for their PR's review come back once it is over and no
    /// merge card took them in (the review stuck or ended, and its PR makes
    /// no card: it doesn't wait, or its card was dismissed), its PR closed
    /// unmerged, merged a minute ago (one its merge didn't settle), or gone. One whose PR has its merge card stays: that card is where
    /// it goes. Of the PRs it names, any one still under way keeps it (one
    /// merged long ago, named beside it, doesn't let it go).
    fn free_merge_waits(&mut self, prs: &[Pr], now: u64) {
        let in_card = |b: &Book, key: &str| b.open.iter().any(|m| m.kind == Kind::Merge && m.prs.iter().any(|r| r.key.eq_ignore_ascii_case(key)));
        let mut back = vec![];
        for d in self.open.iter().filter(|d| d.hold.as_ref().is_some_and(|h| h.by == "tower" && h.reason == REVIEW_WAITS)) {
            let named = Self::merge_wait_prs(d, prs, |p| (p.repo.as_str(), p.number, p.base.as_str(), p.space.as_deref()));
            // Merged a moment ago: its merge settles it (`settled_by_merge`). One closed unmerged comes back at once.
            let just_closed = |p: &Pr| p.state == "merged" && p.closed_ms.is_some_and(|c| now.saturating_sub(c) < CLOSED_GRACE_MS);
            if named.iter().any(|p| (p.open() && p.under_review()) || in_card(self, &p.key()) || just_closed(p)) {
                continue;
            }
            let why = match named.iter().find(|p| p.open()).or(named.first()).copied() {
                Some(p) if !p.open() => format!("PR #{} was {}, and this still waits for you", p.number, if p.state == "merged" { "merged" } else { "closed" }),
                Some(p) => format!("PR #{}'s review is over without its merge card ({})", p.number, p.review.as_ref().map(|r| r.status.as_str()).unwrap_or("no review")),
                None => "the PR it waits on isn't followed any more".into(),
            };
            back.push((d.id.clone(), why));
        }
        for (id, why) in back {
            let _ = self.unhold(&id, &why, now);
        }
    }

    /// The PRs (`owner/name#n`) whose merge card the user put on hold:
    /// they said not yet, so the PR waits on them, not on its space.
    pub fn held_merge_prs(&self) -> Vec<String> {
        self.held_merges().flat_map(|d| d.prs.iter().map(|p| p.key.clone())).collect()
    }

    /// The merge cards on hold.
    pub fn held_merges(&self) -> impl Iterator<Item = &Decision> {
        self.open.iter().filter(|d| d.kind == Kind::Merge && d.held())
    }

    /// What is on hold on the user's word and asks for a merge, without being a merge card: which PRs wait with it
    /// (`Decision::merges_meant`). Looked up as it is put on hold, and again at each look: the PR may come later. One
    /// that isn't known at the moment stays.
    pub fn look_up_held(&mut self, prs: &[Pr]) {
        for d in self.open.iter_mut().filter(|d| d.asks_on_hold()) {
            let (meant, made) = d.merge_meant(prs);
            let (meant, made): (Vec<String>, bool) = (meant.into_iter().map(Pr::key).collect(), !made.is_empty());
            let Some(h) = &mut d.hold else { continue };
            // (What it asked for is in: it holds nothing more, also once nobody knows that PR any longer.)
            if made || h.merges.as_ref().is_some_and(Vec::is_empty) {
                h.merges = Some(vec![]);
                continue;
            }
            let mut keys = h.merges.take().unwrap_or_default();
            keys.retain(|k| prs.iter().find(|p| p.key() == *k).is_none_or(Pr::open));
            for k in meant {
                if !keys.contains(&k) && !h.pressed.contains(&k) {
                    keys.push(k);
                }
            }
            h.merges = Some(keys).filter(|k| !k.is_empty());
        }
    }

    /// The hold that goes into a new merge card of `list`: what a session asked is on hold, is the merge of just
    /// these, and goes into that card (`daemon::asks`, `fold_waits_into_merges`; a raise: `settle_merge_raises`). The
    /// user's "not now" goes with it.
    fn hold_for_card(&self, list: &[&Pr]) -> Option<Hold> {
        let raised = |d: &Decision, p: &Pr| matches!(d.kind, Kind::Raised | Kind::Choice) && d.why.trim().eq_ignore_ascii_case("merge") && raised_pr(d, std::slice::from_ref(p)).is_some();
        let waits = |d: &Decision, p: &&Pr| !Self::merge_wait_prs(d, std::slice::from_ref(p), |p| (p.repo.as_str(), p.number, p.base.as_str(), p.space.as_deref())).is_empty();
        let asks = |d: &Decision, p: &&Pr| waits(d, p) || raised(d, p);
        let d = self.open.iter().filter(|d| d.asks_on_hold()).find(|d| list.iter().all(|p| asks(d, p) && d.holds(p)))?;
        d.hold.clone()
    }

    /// The user pressed at `at_ms` to merge `keys`: a card of theirs that was on hold by then is on hold no
    /// longer. (Nobody is told: they did it.) The cards. What asked for those merges and is on hold holds them no
    /// longer either.
    pub fn pressed(&mut self, keys: &[String], at_ms: u64) -> Vec<Decision> {
        self.asks_let_go(keys, at_ms);
        let theirs = |d: &&mut Decision| d.kind == Kind::Merge && d.hold.as_ref().is_some_and(|h| h.since_ms <= at_ms) && d.prs.iter().any(|p| keys.contains(&p.key));
        self.open
            .iter_mut()
            .filter(theirs)
            .map(|d| {
                d.hold = None;
                d.clone()
            })
            .collect()
    }

    /// What asks for the merge of `keys` and was on hold by `at_ms` holds them no longer.
    fn asks_let_go(&mut self, keys: &[String], at_ms: u64) {
        self.marks_owed.retain(|k, m| m.since_ms > at_ms || !keys.contains(k));
        for d in self.open.iter_mut().filter(|d| d.asks_on_hold()) {
            let Some(h) = d.hold.as_mut().filter(|h| h.since_ms <= at_ms) else { continue };
            h.merges = h.merges.take().map(|m| m.into_iter().filter(|k| !keys.contains(k)).collect::<Vec<_>>()).filter(|m| !m.is_empty());
            h.pressed.extend(keys.iter().filter(|k| !h.pressed.contains(k)).cloned().collect::<Vec<_>>());
        }
    }

    /// The PRs that wait for a merge, as decisions: one per repo and space,
    /// its PRs in order (into `dev` before into `main`), changed in place. A
    /// decision whose PRs all merged or closed is over.
    pub fn sync_merges(&mut self, prs: &[Pr], now: u64) -> Changes {
        let mut ch = Changes::default();
        // One let go that was on hold under a key of its own (`hold_pr`) is its space's card now, when that has none.
        for i in 0..self.open.len() {
            let d = &self.open[i];
            let Some(r) = d.prs.first().filter(|_| d.kind == Kind::Merge && !d.held()) else { continue };
            let key = merge_key(d.space.as_deref(), &r.repo);
            if !self.open.iter().any(|o| o.key == key) {
                self.open[i].key = key;
            }
        }
        // A draft, or one still under review, waits for nobody yet: in when it is ready.
        // One a running "Merge all" still has to merge stays where the user pressed it, whatever it waits for.
        let pressed = |p: &Pr| self.in_chain.contains(&p.key()) && self.open.iter().any(|d| d.kind == Kind::Merge && d.prs.iter().any(|r| r.key == p.key()));
        // So does one whose card is on hold: the user's "not now" is on that card.
        let on_hold: Vec<(String, String)> = self.held_merges().flat_map(|d| d.prs.iter().map(|r| (r.key.clone(), d.key.clone()))).collect();
        let held_on = |p: &Pr| on_hold.iter().find(|(k, _)| *k == p.key()).map(|(_, card)| card.clone());
        let ready = |p: &Pr| p.waiting && p.ready_for_user();
        let of = |k: &str| prs.iter().find(|p| p.key() == k);
        let waiting: Vec<&Pr> = prs.iter().filter(|p| p.open() && (ready(p) || pressed(p) || held_on(p).is_some())).collect();
        self.settled_prs.retain(|k, _| waiting.iter().any(|p| p.key() == *k));
        // One they dismissed is theirs again once something changed on it. (How it stood isn't known of one an older
        // tower dismissed: as it stands now, then.)
        for p in &waiting {
            let (k, now) = (p.key(), Stood::of(&PrRef::of(p)));
            if self.settled_prs.get(&k) == Some(&State::Dismissed) && !self.dismissed_prs.entry(k.clone()).or_insert_with(|| now.clone()).is_still(&now) {
                self.settled_prs.remove(&k);
            }
        }
        self.dismissed_prs.retain(|k, _| self.settled_prs.contains_key(k));
        let mut groups: BTreeMap<String, Vec<&Pr>> = BTreeMap::new();
        for p in waiting.iter().filter(|p| !self.settled_prs.contains_key(&p.key())) {
            groups.entry(held_on(p).unwrap_or_else(|| merge_key(p.space.as_deref(), &p.repo))).or_default().push(p);
        }
        for (key, list) in groups.iter_mut() {
            list.sort_by_key(|p| (crate::prs::is_prod(&p.base), p.number));
            let mut refs: Vec<PrRef> = list.iter().map(|p| PrRef::of(p)).collect();
            let was = self.open.iter().find(|d| d.key == *key);
            // (One that isn't known at the moment is still held, at its place.)
            refs.extend(was.iter().filter(|d| d.held()).flat_map(|d| &d.prs).filter(|r| of(&r.key).is_none()).cloned());
            refs.sort_by_key(|r| (crate::prs::is_prod(&r.base), r.number));
            let mut sessions: Vec<Who> = vec![];
            for p in list.iter().filter(|p| !p.session.is_empty()) {
                if !sessions.iter().any(|w| w.address == p.session) {
                    let waiting = was.and_then(|d| d.sessions.iter().find(|w| w.address == p.session)).is_none_or(|w| w.waiting);
                    sessions.push(Who { waiting, ..Who::new(&p.session, &p.name) });
                }
            }
            let (title, options) = (merge_title(&refs), merge_options(&refs));
            match self.open.iter_mut().find(|d| d.key == *key) {
                Some(d) => {
                    if refs.iter().any(|r| !d.prs.iter().any(|o| o.key == r.key)) {
                        d.count += 1;
                        d.last_ms = now;
                    }
                    if let Some(h) = &mut d.hold {
                        h.resting = !list.iter().any(|p| ready(p));
                        let ended: Vec<String> = d.prs.iter().filter_map(|r| of(&r.key)).filter(|p| !p.open() && !h.out.contains(&p.key())).map(how_it_ended).collect();
                        if !ended.is_empty() {
                            h.due = ended.join("; ");
                        }
                        // (Nor does its title without them.)
                        if d.prs.iter().any(|r| h.out.contains(&r.key) && !refs.iter().any(|n| n.key == r.key)) {
                            h.seen.title = title.clone();
                        }
                    }
                    (d.sessions, d.prs, d.title, d.options) = (sessions, refs, title, options);
                }
                None => {
                    let mut d = Decision {
                        key: key.clone(),
                        kind: Kind::Merge,
                        space: list.first().and_then(|p| p.space.clone()),
                        sessions,
                        title,
                        why: "merge".into(),
                        options,
                        prs: refs,
                        first_ms: list.iter().map(|p| p.found_ms).filter(|m| *m > 0).min().unwrap_or(now),
                        ..Default::default()
                    };
                    // (On hold as it comes, it is nothing new to them: neither shown nor said.)
                    d.hold = self.hold_for_card(list).map(|h| Hold { merges: None, pressed: vec![], resting: false, due: String::new(), ..h });
                    let id = self.add(d, now);
                    match self.open.iter_mut().find(|d| d.id == id).filter(|d| d.held()) {
                        // (An update is what comes from here on.)
                        Some(d) => {
                            let seen = d.seen();
                            d.hold.iter_mut().for_each(|h| h.seen = seen.clone());
                        }
                        None => ch.fresh.push(id),
                    }
                }
            }
        }
        let over: Vec<(String, State, String)> = self
            .open
            .iter()
            .filter(|d| d.kind == Kind::Merge && !groups.contains_key(&d.key))
            .filter(|d| !d.held() || d.prs.iter().all(|r| of(&r.key).is_some()))
            .map(|d| {
                let merged = d.prs.iter().any(|r| of(&r.key).is_some_and(|p| p.state == "merged"));
                // (On hold, it doesn't go without a word: `Decisions::sync_prs` says it.)
                let how = d.held().then(|| d.prs.iter().filter_map(|r| of(&r.key)).map(how_it_ended).collect::<Vec<_>>().join("; "));
                (d.id.clone(), if merged { State::Answered } else { State::Stopped }, how.unwrap_or_else(|| if merged { "merged".into() } else { String::new() }))
            })
            .collect();
        for (id, state, how) in over {
            if self.close(&id, state, now).is_some()
                && let Some(d) = self.closed.iter_mut().rev().find(|c| c.id == id)
            {
                if !how.is_empty() {
                    d.answer = how;
                }
                ch.closed.push(d.clone());
            }
        }
        // Waits that ask a merge: held while its PR's review is at work, back when it is over without a card.
        self.at_review = prs.iter().filter(|p| p.open() && p.under_review()).map(|p| AtReview { repo: p.repo.clone(), number: p.number, base: p.base.clone(), space: p.space.clone() }).collect();
        self.hold_merge_waits(now);
        self.free_merge_waits(prs, now);
        self.settle_merge_raises(prs, now, &mut ch);
        // What a decision on hold waits for merged: it comes back.
        self.wake_on_merged(prs, now);
        // A PR whose session has a card of its own and hasn't read what is asked of it: that card says so.
        for d in &mut self.open {
            d.too = prs.iter().filter(|p| p.fix.as_ref().is_some_and(|f| f.beside.as_ref() == Some(&d.id))).filter_map(crate::fixes::beside_line).collect();
        }
        ch
    }

    /// The cards the session at `address` has open with the user itself: not on hold, no merge's, and nobody else's too.
    pub fn cards_of(&self, address: &str) -> Vec<String> {
        self.open.iter().filter(|d| d.state == State::Open && !d.held() && d.kind != Kind::Merge && d.sessions.len() == 1 && d.sessions[0].address == address).map(|d| d.id.clone()).collect()
    }

    /// The user dismissed it, or put it on hold.
    pub fn set_aside(&self, id: &str) -> bool {
        self.open.iter().any(|d| d.id == id && d.held()) || self.closed.iter().any(|d| d.id == id && d.state == State::Dismissed)
    }

    /// Merge raises (`tower raise --why merge`) about a PR the tower
    /// tracks: one whose PR merged or closed is over with it, and one whose
    /// PR has its merge card now goes into that card (its words become the
    /// card's detail when it has none), so the user answers the merge
    /// itself, once (19 Nov: #115 and #116 each had a raise and a merge
    /// card, and #116's raise stayed after the user merged it).
    fn settle_merge_raises(&mut self, prs: &[Pr], now: u64, ch: &mut Changes) {
        let mut over: Vec<(String, State, String, Option<String>)> = vec![];
        let mut tracked: Vec<String> = vec![];
        for d in self.open.iter().filter(|d| matches!(d.kind, Kind::Raised | Kind::Choice) && d.why.trim().eq_ignore_ascii_case("merge") && d.key.starts_with("raise:")) {
            let Some(p) = raised_pr(d, prs) else { continue };
            if p.state == "merged" {
                over.push((d.id.clone(), State::Answered, "merged".into(), None));
            } else if !p.open() {
                over.push((d.id.clone(), State::Stopped, "its PR was closed".into(), None));
            } else if let Some(m) = self.open.iter().find(|m| m.kind == Kind::Merge && m.prs.iter().any(|r| r.key.eq_ignore_ascii_case(&p.key()))) {
                over.push((d.id.clone(), State::Stopped, format!("in the merge card {}", m.id), Some(m.id.clone())));
            } else {
                tracked.push(d.id.clone());
            }
        }
        // A PR the tower tracks, with no merge card yet (its review runs): the raise waits for that card,
        // however long the review takes; its time runs out only for a PR the tower doesn't know.
        for id in tracked {
            if let Some(h) = self.open.iter_mut().find(|d| d.id == id).and_then(|d| d.hold.as_mut()).filter(|h| h.by == "tower") {
                h.expires_ms = None;
            }
        }
        for (id, state, why, into) in over {
            let said = self.open.iter().find(|d| d.id == id).map(|d| (if d.detail.trim().is_empty() { d.title.clone() } else { d.read().to_string() }, d.asks_on_hold()));
            if let (Some(into), Some((said, on_hold))) = (into, said)
                && let Some(m) = self.open.iter_mut().find(|m| m.id == into)
                && m.detail.trim().is_empty()
            {
                m.set_detail(&said, false);
                // (Theirs on hold: they know these words, so they don't bring the card back.)
                if on_hold && let Some(h) = &mut m.hold {
                    h.seen.detail = m.detail.clone();
                }
            }
            if self.close(&id, state, now).is_some()
                && let Some(d) = self.closed.iter_mut().rev().find(|c| c.id == id)
            {
                d.answer = why;
                ch.closed.push(d.clone());
            }
        }
    }

    /// The open merge card of the PR a merge raise is about (none named: its
    /// session's). A PR is the same one in any words.
    fn merge_card_of(&self, r: &Raise, who: &[Who]) -> Option<usize> {
        if !r.why.trim().eq_ignore_ascii_case("merge") {
            return None;
        }
        // Its own PR, not one it only names ("after shop #1578"): another's card is another merge.
        let subject = merge_subject(&r.text, &r.detail);
        self.open.iter().position(|d| {
            d.kind == Kind::Merge
                && space_part(d.space.as_deref()) == space_part(r.space.as_deref())
                && match &subject {
                    Subject::Keys(keys) => d.prs.iter().any(|p| keys.iter().any(|k| k.eq_ignore_ascii_case(&p.key))),
                    Subject::Number(n) => d.prs.iter().any(|p| p.number == *n),
                    Subject::None => who.iter().any(|w| d.sessions.iter().any(|s| s.address == w.address)),
                }
        })
    }

    /// The card offering back what a restart closed (`crate::reopen`): one
    /// at a time, in the main queue, changed in place as what it lists
    /// changes (sessions brought back by hand leave it). None: nothing is
    /// left to offer, and an open one stops. What it is now (None: none).
    pub fn reopen(&mut self, offer: Option<crate::reopen::Offer>, now: u64) -> Option<Raised> {
        let at = self.open.iter().position(|d| d.key == REOPEN_KEY);
        let Some(o) = offer else {
            if let Some(i) = at {
                let id = self.open[i].id.clone();
                self.close(&id, State::Stopped, now);
            }
            return None;
        };
        let options: Vec<Opt> =
            o.options.into_iter().map(|(label, why, pick, tower)| Opt { label, why, pick: tower, text: pick.code(), ..Default::default() }).collect();
        if let Some(i) = at {
            let d = &mut self.open[i];
            let detail = detail_cut(&o.detail, false);
            if d.title != o.title || d.detail != detail || d.options != options {
                (d.title, d.detail, d.options, d.last_ms) = (o.title, detail, options, now);
            }
            d.full = full_cut(&o.detail, false);
            return Some(Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: 0 });
        }
        let d = Decision {
            key: REOPEN_KEY.into(),
            kind: Kind::Choice,
            title: o.title,
            detail: detail_cut(&o.detail, false),
            full: full_cut(&o.detail, false),
            why: REOPEN_WHY.into(),
            options,
            ..Default::default()
        };
        Some(Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting: 0 })
    }

    /// A plan's question in the user's queue: one card per question (its
    /// key), changed in place when asked again.
    pub fn plan_question(&mut self, a: PlanAsk, now: u64) -> Raised {
        let key = plan_key(&a.plan, &a.question);
        let options: Vec<Opt> = a.options.into_iter().map(|(label, why, pick)| Opt { label, why, pick, ..Default::default() }).collect();
        let (detail, full) = (detail_cut(&a.detail, false), full_cut(&a.detail, false));
        if let Some(d) = self.open.iter_mut().find(|d| d.key == key) {
            (d.title, d.detail, d.full, d.options, d.last_ms) = (a.title, detail, full, options, now);
            return Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: 0 };
        }
        let d = Decision { key, kind: Kind::Choice, space: a.space, title: a.title, detail, full, why: PLAN_WHY.into(), options, ..Default::default() };
        Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting: 0 }
    }

    /// The card saying every Claude account is out of usage
    /// (`crate::failover::card`): one at a time, in the main queue, changed
    /// in place as what waits changes. None: nothing waits, and an open one
    /// stops. What it is now (None: none).
    pub fn accounts_out(&mut self, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        self.own_card(ACCOUNTS_KEY, ACCOUNTS_WHY, card, now)
    }

    /// The card saying Herdr's window isn't answering though Herdr runs
    /// (`daemon::herdr`), as it should stand now (None: it answers, or is
    /// closed: an open one stops).
    pub fn herdr_hung(&mut self, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        self.own_card(HERDR_KEY, HERDR_WHY, card, now)
    }

    /// The card saying the Mac's disk is almost full (`crate::disk`), as it
    /// should stand now (None: there is room again, an open one stops).
    pub fn disk_full(&mut self, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        self.own_card(DISK_KEY, DISK_WHY, card, now)
    }

    /// The card saying the tower's file `file` can't be read (`daemon::unread`),
    /// as it should stand now (None: it reads, an open one stops).
    pub fn unread(&mut self, file: &str, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        self.own_card(&format!("{UNREAD_KEY}{file}"), UNREAD_WHY, card, now)
    }

    /// The card for a session that isn't as it was after its restart on a
    /// Claude Code update (`crate::restart::card`).
    pub fn restarted_wrong(&mut self, conversation: &str, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        self.own_card(&format!("{RESTART_KEY}{conversation}"), RESTART_WHY, card, now)
    }

    /// "Always do this?" for the kind of question `kind`.
    pub fn always(&mut self, kind: &str, card: crate::failover::Card, now: u64) -> Option<Raised> {
        self.own_card(&format!("{ALWAYS_KEY}{kind}"), ALWAYS_WHY, Some(card), now)
    }

    /// What of Claude Code `version` may touch the tower (`crate::claude_code::card`):
    /// its card, raised or changed in place while it is open.
    pub fn claude_code(&mut self, version: &str, card: crate::failover::Card, now: u64) -> Option<Raised> {
        self.own_card(&format!("{CLAUDE_CODE_KEY}{}", version.trim()), CLAUDE_CODE_WHY, Some(card), now)
    }

    /// A card of the tower's own, one of its kind (`key`): raised, changed
    /// in place, or stopped (None).
    fn own_card(&mut self, key: &str, why: &str, card: Option<crate::failover::Card>, now: u64) -> Option<Raised> {
        let at = self.open.iter().position(|d| d.key == key);
        let Some(c) = card else {
            if let Some(i) = at {
                let id = self.open[i].id.clone();
                self.close(&id, State::Stopped, now);
            }
            return None;
        };
        let options: Vec<Opt> = c.options.into_iter().map(|(label, why, code, tower)| Opt { label, why, pick: tower, text: code, ..Default::default() }).collect();
        if let Some(i) = at {
            let d = &mut self.open[i];
            let detail = detail_cut(&c.detail, false);
            if d.title != c.title || d.detail != detail || d.options != options {
                (d.title, d.detail, d.options, d.last_ms) = (c.title, detail, options, now);
            }
            d.full = full_cut(&c.detail, false);
            return Some(Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: 0 });
        }
        let d = Decision { key: key.into(), kind: Kind::Choice, title: c.title, detail: detail_cut(&c.detail, false), full: full_cut(&c.detail, false), why: why.into(), options, ..Default::default() };
        Some(Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting: 0 })
    }

    /// `tower raise`: a card for the user. It is an open one only when that is
    /// this very raise (`Raise::is`), the merge card of the PR it is about, or
    /// what towers raise of one account-wide cause (billing, an expired token,
    /// an outage). Otherwise it is a card of its own, also when its session
    /// has one in like words: an answer is for what the user read. For the
    /// same reason no earlier answer counts for it: the card says when they
    /// gave one (`answered_lately`).
    pub fn raise(&mut self, r: Raise, now: u64) -> Raised {
        self.raise_for(r, vec![], now)
    }

    /// `raise`, for more sessions at once: `also` are on its card too and
    /// hear its answer. Only so does a card get several (but for that one
    /// account-wide cause), never by the words of a second raise.
    pub fn raise_for(&mut self, r: Raise, also: Vec<Who>, now: u64) -> Raised {
        let mut who: Vec<Who> = vec![];
        for w in r.who.iter().cloned().chain(also) {
            if !who.iter().any(|x| x.address == w.address) {
                who.push(w);
            }
        }
        // (One about a session that has ended is nobody's who lives: never on such a card.)
        let account = account_cause(&r.text, &r.detail).filter(|_| r.by_tower && !who.is_empty()).map(|c| account_key(&c));
        let at = match &account {
            Some(key) => self.open.iter().position(|d| d.by_tower && d.keyed(key)),
            None => self.open.iter().position(|d| r.is(&who, d)),
        };
        // Its session's own question says just that already, and the raise brings nothing more.
        let asked = || {
            let bare = account.is_none() && r.detail.trim().is_empty() && r.options.is_empty();
            self.open.iter().position(|d| bare && d.kind.asks() && matches!((&d.sessions[..], &who[..]), ([x], [y]) if x.address == y.address) && Decision::says_just(&d.key, &d.title, r.space.as_deref(), &r.text))
        };
        if let Some(i) = at.or_else(|| self.merge_card_of(&r, &who)).or_else(asked) {
            let d = &mut self.open[i];
            d.count += 1;
            d.last_ms = now;
            if d.kind == Kind::Merge {
                // Its own card has nothing to read: what its session says of it. (Its sessions are its PRs'.)
                if d.detail.trim().is_empty() && !r.detail.trim().is_empty() {
                    d.set_detail(&r.detail, false);
                }
            } else if account.is_some() {
                // What the user may have read stays; only what it had nothing of is filled in.
                if d.options.is_empty() && !r.options.is_empty() {
                    (d.options, d.kind) = (r.options.clone(), Kind::Choice);
                }
                if d.detail.trim().is_empty() && !r.detail.trim().is_empty() {
                    d.set_detail(&r.detail, false);
                }
                // Another space's: it is every space's now (the main queue's).
                if space_part(d.space.as_deref()) != space_part(r.space.as_deref()) {
                    d.space = None;
                }
                for w in &who {
                    if !d.sessions.iter().any(|s| s.address == w.address) {
                        d.sessions.push(w.clone());
                    }
                }
            }
            return Raised { id: d.id.clone(), fresh: false, folded: at.is_none(), count: d.count, waiting: d.waiting() };
        }
        let merge = r.why.trim().eq_ignore_ascii_case("merge") && merge_subject(&r.text, &r.detail) != Subject::None;
        let again = self.answered_lately(&r, &who, now).map(|c| Back { why: asked_again(c, now), at_ms: c.closed_ms.unwrap_or(now) });
        let key = self.free_key(&account.unwrap_or_else(|| raise_key(r.space.as_deref(), &r.text)), who.first().map_or("ended", |w| &w.address));
        let mut d = Decision {
            key,
            kind: if r.options.is_empty() { Kind::Raised } else { Kind::Choice },
            space: r.space,
            sessions: who,
            title: r.text.trim().to_string(),
            detail: detail_cut(&r.detail, false),
            full: full_cut(&r.detail, false),
            why: r.why.trim().to_string(),
            options: r.options,
            by_tower: r.by_tower,
            again,
            ..Default::default()
        };
        // A merge raise about a PR with no merge card yet (under review, its
        // checks running, not seen yet) waits for that card, out of the
        // queue, and goes into it (`settle_merge_raises`); with none in
        // `RAISE_WAITS_MS` it shows as it is.
        if merge {
            let seen = d.seen();
            d.hold = Some(Hold {
                reason: MERGE_RAISE_WAITS.into(),
                by: "tower".into(),
                since_ms: now,
                until_prs: vec![],
                weighed: vec![],
                seen,
                expires_ms: Some(now + RAISE_WAITS_MS),
                ..Default::default()
            });
        }
        let waiting = d.waiting();
        Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting }
    }

    /// The very same raise the user answered within `ANSWERED_LATELY_MS`: the
    /// new card says so.
    fn answered_lately(&self, r: &Raise, who: &[Who], now: u64) -> Option<&Decision> {
        self.closed.iter().rev().find(|c| c.state == State::Answered && c.closed_ms.is_some_and(|t| now.saturating_sub(t) < ANSWERED_LATELY_MS) && r.is(who, c))
    }

    /// A task failed again after its retry: the user's to say whether it is
    /// tried once more or dropped.
    pub fn failed(&mut self, f: Failure, now: u64) -> Raised {
        let key = failed_key(f.space.as_deref(), &f.task);
        if let Some(d) = self.open.iter_mut().find(|d| d.key == key) {
            d.count += 1;
            d.last_ms = now;
            return Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: d.waiting() };
        }
        let why = f.why.trim().trim_end_matches('.');
        let d = Decision {
            key,
            kind: Kind::Failed,
            space: f.space,
            sessions: f.who.into_iter().collect(),
            title: format!(
                "\"{}\" failed after a retry{}",
                clip(f.title.trim(), 120),
                if why.is_empty() { String::new() } else { format!(": {}", clip(why, 200)) }
            ),
            why: "failed".into(),
            options: vec![
                Opt { label: "Try again".into(), why: "its session is told to try it once more".into(), ..Default::default() },
                Opt { label: "Drop it".into(), why: "the task is abandoned".into(), ..Default::default() },
            ],
            task: Some(f.task),
            ..Default::default()
        };
        let waiting = d.waiting();
        Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting }
    }

    /// A session is blocked on something the tower can't read: the user's
    /// to look at in Herdr. One decision per session; seen again, it is that
    /// decision once more, its line brought up to date.
    pub fn blocked(&mut self, space: Option<String>, who: Who, title: &str, now: u64) -> Raised {
        let key = blocked_key(space.as_deref(), &who.address);
        if let Some(d) = self.open.iter_mut().find(|d| d.key == key) {
            d.count += 1;
            d.last_ms = now;
            if !title.trim().is_empty() {
                d.title = title.trim().to_string();
            }
            for w in d.sessions.iter_mut() {
                w.waiting = true;
            }
            return Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: d.waiting() };
        }
        let d = Decision {
            key,
            kind: Kind::Blocked,
            space,
            sessions: vec![Who { waiting: true, ..who }],
            title: title.trim().to_string(),
            why: "blocked".into(),
            ..Default::default()
        };
        let waiting = d.waiting();
        Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting }
    }

    /// A session as the radar sees it, blocked or not: once it is not, what
    /// it was blocked on is over (it was answered in its own terminal, or
    /// went away by itself).
    pub fn sync_blocked(&mut self, address: &str, blocked: bool, now: u64) -> Changes {
        if blocked {
            return Changes::default();
        }
        let over = self.blocked_cards(address);
        Changes { fresh: vec![], closed: over.iter().filter_map(|id| self.answered(id, "in its own terminal", now)).collect() }
    }

    /// What a session is blocked on can be read after all, and has a card of
    /// its own: the one that said it can't is over, and nobody answered it.
    pub fn blocked_is_read(&mut self, address: &str, now: u64) -> Changes {
        let over = self.blocked_cards(address);
        Changes { fresh: vec![], closed: over.iter().filter_map(|id| self.close(id, State::Stopped, now)).collect() }
    }

    fn blocked_cards(&self, address: &str) -> Vec<String> {
        self.open.iter().filter(|d| d.kind == Kind::Blocked && d.sessions.iter().any(|w| w.address == address)).map(|d| d.id.clone()).collect()
    }

    /// The question set `set` was answered in its session's own terminal: its
    /// session leaves the decision it stood in, as answered, and a decision
    /// nobody else asks any more is over, answered (other sessions that ask
    /// the same still wait on their own dialogs). What it was answered with
    /// is the caller's to say (`note_answer`), once it knows. The decisions
    /// it was in: (id, over now).
    pub fn answered_in_terminal(&mut self, set: &str, now: u64) -> Vec<(String, bool)> {
        self.answered_with(set, "", now)
    }

    /// `answered_in_terminal`, the answer known (`with`): one that is over
    /// closes with it.
    pub fn answered_with(&mut self, set: &str, with: &str, now: u64) -> Vec<(String, bool)> {
        let mut out = vec![];
        for d in self.open.iter_mut().filter(|d| d.kind.asks()) {
            if !d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set)) {
                continue;
            }
            for w in d.sessions.iter().filter(|w| w.question_id.as_deref() == Some(set)) {
                if !d.asked_by.contains(&w.address) {
                    d.asked_by.push(w.address.clone());
                }
            }
            d.sessions.retain(|w| w.question_id.as_deref() != Some(set));
            d.left = Some(d.left.map_or(State::Answered, |l| l.over(State::Answered)));
            out.push((d.id.clone(), d.sessions.is_empty()));
        }
        for (id, over) in &out {
            if *over {
                self.answered(id, with, now);
            }
        }
        out
    }

    /// The tasks that still stand failed after a retry: a `failed` decision
    /// about any other task is over (it was sent again, verified or dropped).
    pub fn sync_failed(&mut self, still: &[String], now: u64) -> Changes {
        let over: Vec<String> = self
            .open
            .iter()
            .filter(|d| d.kind == Kind::Failed && d.task.as_ref().is_none_or(|t| !still.contains(t)))
            .map(|d| d.id.clone())
            .collect();
        Changes { fresh: vec![], closed: over.iter().filter_map(|id| self.close(id, State::Answered, now)).collect() }
    }

    /// A session's conversation goes on in another terminal (`to`, resumed
    /// there): the decisions `from` was in are `to`'s now, waiting as it
    /// was. Not those that stand for its question sets: a question on its
    /// old screen is no longer on any. Whether any moved.
    /// One that is about that session alone goes with it to its space now
    /// (`space`: the one it went on in), as a raise is in its session's space.
    pub fn carry_over(&mut self, from: &str, to: &str, space: Option<&str>) -> bool {
        let mut moved = false;
        for d in self.open.iter_mut().filter(|d| !d.kind.asks()) {
            let had_to = d.sessions.iter().any(|w| w.address == to);
            let mut this = false;
            for w in d.sessions.iter_mut().filter(|w| w.address == from) {
                w.address = to.to_string();
                (moved, this) = (true, true);
            }
            if this
                && d.kind != Kind::Merge
                && let Some(sp) = space.filter(|s| !s.trim().is_empty())
                && d.sessions.iter().all(|w| w.address == to)
            {
                d.space = Some(sp.to_string());
            }
            // (Both in it already: one entry.)
            if had_to {
                let mut seen = false;
                d.sessions.retain(|w| w.address != to || !std::mem::replace(&mut seen, true));
            }
        }
        moved
    }

    /// A session is gone: it leaves its decisions, and a decision left with
    /// no session is over. (One that stands for question sets follows its
    /// sets: `sync_questions` takes the session out.) Not a merge: a PR that
    /// is still open and waiting is still the user's, whoever opened it. Its
    /// session only stops waiting on it; the decision goes when its PRs no
    /// longer wait, or with its space (`space_over`).
    pub fn session_gone(&mut self, address: &str, now: u64) -> Changes {
        let mut over = vec![];
        for d in self.open.iter_mut().filter(|d| !d.kind.asks() && d.sessions.iter().any(|w| w.address == address)) {
            if d.kind == Kind::Merge {
                for w in d.sessions.iter_mut().filter(|w| w.address == address) {
                    w.waiting = false;
                }
                continue;
            }
            d.sessions.retain(|w| w.address != address);
            d.left = Some(d.left.map_or(State::Stopped, |l| l.over(State::Stopped)));
            if d.sessions.is_empty() {
                over.push((d.id.clone(), d.left.unwrap_or(State::Stopped)));
            }
        }
        Changes { fresh: vec![], closed: over.iter().filter_map(|(id, s)| self.close(id, *s, now)).collect() }
    }

    /// A space has no session left (`merges` false), or was closed or
    /// archived (`merges` true): what was raised there, and its failed
    /// tasks, are over (`stopped`). Its merges only with `merges`: until
    /// then a waiting PR stays the user's. Those PRs make no decision again
    /// while they wait. (What a session asks follows its question sets; a merge the
    /// user put on hold outlives its space: `Decision::over_with`.)
    pub fn space_over(&mut self, space: &str, merges: bool, now: u64) -> Changes {
        let over: Vec<String> = self.open.iter().filter(|d| d.over_with(space, merges)).map(|d| d.id.clone()).collect();
        for d in self.open.iter().filter(|d| over.contains(&d.id)) {
            for p in &d.prs {
                self.settled_prs.insert(p.key.clone(), State::Stopped);
            }
        }
        Changes { fresh: vec![], closed: over.iter().filter_map(|id| self.close(id, State::Stopped, now)).collect() }
    }

    /// A session's turn ended waiting on the user while a decision the brain
    /// raised about that session is open: that decision is what it waits for
    /// (the brain read its screen and put it to the user), so the wait is
    /// that decision seen once more, not a second card beside it. Two cards
    /// for one approval got opposite answers within a minute (13 Nov). Its
    /// id, or None: nothing raised about it is open.
    pub fn waits_on_raised(&mut self, address: &str, now: u64) -> Option<String> {
        let d = self
            .open
            .iter_mut()
            .filter(|d| matches!(d.kind, Kind::Raised | Kind::Choice) && d.key.starts_with("raise:"))
            .find(|d| d.sessions.iter().any(|w| w.address == address))?;
        d.count += 1;
        d.last_ms = now;
        for w in d.sessions.iter_mut().filter(|w| w.address == address) {
            w.waiting = true;
        }
        Some(d.id.clone())
    }

    /// A session works (`waiting` false) or waits again: true when that changed a decision.
    /// The open cards a brain raised that the session at `address` waits on
    /// (a choice, a raised decision: not a dialog of its own, not a merge):
    /// the ones what the user types in its terminal may settle.
    pub fn raised_for(&self, address: &str) -> Vec<Decision> {
        self.open
            .iter()
            .filter(|d| matches!(d.kind, Kind::Choice | Kind::Raised) && d.hold.is_none())
            .filter(|d| d.sessions.iter().any(|w| w.address == address && w.question_id.is_none()))
            .cloned()
            .collect()
    }

    /// The user settled the card `id` in the terminal of `address` with
    /// `words` (they did what it asked, or decided it there): that session
    /// leaves it, and a card nobody else waits on is over, answered with
    /// their words. None: it isn't open (or that session isn't on it); else
    /// whether it is over.
    pub fn settled_in_terminal(&mut self, id: &str, address: &str, words: &str, now: u64) -> Option<bool> {
        self.settled_there(id, address, "in its terminal", words, now)
    }

    /// `settled_in_terminal`, the words given `place` ("in its terminal",
    /// "in its own question"): what the card closes with says where.
    pub fn settled_there(&mut self, id: &str, address: &str, place: &str, words: &str, now: u64) -> Option<bool> {
        let d = self.open.iter_mut().find(|d| d.id == id)?;
        if !d.sessions.iter().any(|w| w.address == address) {
            return None;
        }
        d.sessions.retain(|w| w.address != address);
        let over = !d.sessions.iter().any(|w| w.waiting);
        if over {
            self.said_there(id, words);
            self.answered(id, &format!("{place}: {}", words.trim()), now);
        }
        Some(over)
    }

    pub fn session_waits(&mut self, address: &str, waiting: bool) -> bool {
        let mut changed = false;
        // One that asks is blocked on its question for as long as it shows it.
        for w in self.open.iter_mut().filter(|d| !d.kind.asks()).flat_map(|d| d.sessions.iter_mut()).filter(|w| w.address == address) {
            changed |= w.waiting != waiting;
            w.waiting = waiting;
        }
        changed
    }

    /// Puts the open decision `id` on hold (see `Hold`): `reason`, the
    /// user's words (may be empty); `by`, who did. Held again, its reason is
    /// the new one and what counts as an update starts from now.
    pub fn hold(&mut self, id: &str, reason: &str, by: &str, now: u64) -> Result<Decision> {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else {
            match self.find(id) {
                Some(d) => bail!("{id} is {} already: only an open decision is put on hold", d.state.word()),
                None => bail!("no decision {id} (`tower decisions` lists them)"),
            }
        };
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        // The PRs its reason names (its own PRs aside: their updates bring it back anyway).
        let repo = d.prs.first().map(|p| p.repo.clone());
        let own: Vec<String> = d.prs.iter().map(|p| p.key.clone()).collect();
        let mut until: Vec<String> = crate::prs::links(&reason).into_iter().map(|(r, n)| format!("{r}#{n}")).collect();
        for n in pr_numbers(&reason) {
            let key = match &repo {
                Some(r) => format!("{r}#{n}"),
                None => format!("#{n}"),
            };
            if !until.iter().any(|u| u.ends_with(&format!("#{n}"))) {
                until.push(key);
            }
        }
        until.retain(|u| !own.contains(u));
        d.hold = Some(Hold { reason, by: by.trim().to_string(), since_ms: now, until_prs: until, weighed: vec![], seen: d.seen(), ..Default::default() });
        d.back = None;
        // Words typed on it are still being read: nothing of them goes in now (`words_read`).
        for a in d.asked_back.iter_mut().filter(|a| a.reading) {
            a.stopped = true;
            if d.state == State::Answering {
                d.state = State::Open;
            }
        }
        Ok(d.clone())
    }

    /// `hold` for a merge card that went before the user's word came: it is back, on hold at once, with those of
    /// its PRs that are still open (`prs`, as they are now), whatever it went for. Neither counted nor said.
    pub fn hold_over(&mut self, id: &str, prs: &[Pr], reason: &str, by: &str, now: u64) -> Result<Decision> {
        let has = |d: &Decision| d.kind == Kind::Merge && d.held() && d.prs.iter().any(|r| prs.iter().any(|p| p.key() == r.key));
        // (Open again by now, or another card has them on hold already. What that one doesn't have is held here, on the
        // card that went: else it would wait for a press with nothing to press on.)
        if let Some(at) = self.open.iter().find(|d| d.id == id || has(d)).map(|d| d.id.clone()) {
            let d = self.hold(&at, reason, by, now)?;
            let rest: Vec<Pr> = prs.iter().filter(|p| !self.open.iter().any(|d| d.kind == Kind::Merge && d.prs.iter().any(|r| r.key == p.key()))).cloned().collect();
            if at != id && !rest.is_empty() && self.closed.iter().any(|d| d.id == id) {
                self.hold_over(id, &rest, reason, by, now)?;
            }
            return Ok(d);
        }
        let Some(i) = self.closed.iter().rposition(|d| d.id == id) else { bail!("no decision {id} (`tower decisions` lists them)") };
        let old = self.closed.remove(i);
        for p in prs {
            self.settled_prs.remove(&p.key());
        }
        let mut refs: Vec<PrRef> = prs.iter().map(PrRef::of).collect();
        refs.sort_by_key(|r| (crate::prs::is_prod(&r.base), r.number));
        // (What came to the user there since is a card of its own, which they didn't put on hold.)
        let key = if self.open.iter().any(|d| d.key == old.key) { format!("{} {id}", old.key) } else { old.key.clone() };
        let d = Decision {
            key,
            kind: Kind::Merge,
            space: old.space.clone(),
            sessions: old.sessions.clone(),
            title: merge_title(&refs),
            why: old.why.clone(),
            options: merge_options(&refs),
            prs: refs,
            told: old.told,
            ..Default::default()
        };
        let id = self.back(old, d, "it is on hold", now);
        self.hold(&id, reason, by, now)?;
        let d = self.open.iter_mut().find(|d| d.id == id).expect("open");
        d.again = None;
        Ok(d.clone())
    }

    /// `tower pr hold`: the user said not to merge `pr` yet, wherever it stands (no card has it, it is a draft, a review
    /// is at work). It is on hold with their words, on a card of its own: the one it has alone, or a new one, and what
    /// it was on with it stays as it is. Neither counted nor said, until it comes back as any card on hold does.
    pub fn hold_pr(&mut self, pr: &Pr, reason: &str, by: &str, now: u64) -> Result<Decision> {
        let k = pr.key();
        self.settled_prs.remove(&k);
        self.dismissed_prs.remove(&k);
        let alone = |d: &&Decision| d.kind == Kind::Merge && matches!(&d.prs[..], [r] if r.key == k);
        let key = format!("{} #{}", merge_key(pr.space.as_deref(), &pr.repo), pr.number);
        let id = match self.open.iter().find(alone).map(|d| d.id.clone()) {
            Some(id) => id,
            None => {
                self.take_off(&k);
                let refs = vec![PrRef::of(pr)];
                let d = Decision {
                    key: key.clone(),
                    kind: Kind::Merge,
                    space: pr.space.clone(),
                    sessions: Some(Who::new(&pr.session, &pr.name)).filter(|w| !w.address.is_empty()).into_iter().collect(),
                    title: merge_title(&refs),
                    why: "merge".into(),
                    options: merge_options(&refs),
                    prs: refs,
                    first_ms: pr.found_ms,
                    ..Default::default()
                };
                self.add(d, now)
            }
        };
        let d = self.open.iter_mut().find(|d| d.id == id).expect("open");
        // (Under its own key: another PR of its space that waits by then is no part of what they said.)
        (d.key, d.again) = (key, None);
        self.hold(&id, reason, by, now)
    }

    /// `tower pr unhold`: the user said that `k` may go in after all, so nothing here holds it any more. Its card waits for
    /// them again, for as long as it is theirs to press; what else is on hold there stays so. (Nobody is told: they said it.)
    pub fn unhold_pr(&mut self, k: &str, now: u64) -> Vec<Decision> {
        self.settled_prs.remove(k);
        self.dismissed_prs.remove(k);
        self.asks_let_go(&[k.to_string()], now);
        let Some(d) = self.open.iter_mut().find(|d| d.kind == Kind::Merge && d.held() && d.prs.iter().any(|r| r.key == k)) else { return vec![] };
        if d.prs.len() > 1 {
            self.take_off(k);
            return vec![];
        }
        d.hold = None;
        vec![d.clone()]
    }

    /// `k` is on its merge card no more. The others there stay as they are; on hold, under a key of its own: else `k` would
    /// be back there at the next look.
    fn take_off(&mut self, k: &str) {
        let Some(d) = self.open.iter_mut().find(|d| d.kind == Kind::Merge && d.prs.iter().any(|r| r.key == k)) else { return };
        d.prs.retain(|r| r.key != k);
        (d.title, d.options) = (merge_title(&d.prs), merge_options(&d.prs));
        if let Some(h) = &mut d.hold {
            h.seen.title = d.title.clone();
            if d.prs.first().is_some_and(|r| d.key == merge_key(d.space.as_deref(), &r.repo)) {
                d.key = format!("{} {}", d.key, d.id);
            }
        }
    }

    /// Lets the decision `id` go from hold: it waits for the user again,
    /// counted, and is told once more (`told` is reset). `why`: what brought it back.
    pub fn unhold(&mut self, id: &str, why: &str, now: u64) -> Result<Decision> {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else {
            match self.find(id) {
                Some(d) => bail!("{id} is {} already", d.state.word()),
                None => bail!("no decision {id} (`tower decisions` lists them)"),
            }
        };
        if d.hold.is_none() {
            bail!("{id} isn't on hold");
        }
        d.hold = None;
        d.back = Some(Back { why: why.trim().to_string(), at_ms: now });
        d.told = false;
        let d = d.clone();
        self.came_back.push((d.id.clone(), d.back.as_ref().map(|b| b.why.clone()).unwrap_or_default()));
        Ok(d)
    }

    /// The decisions on hold that were updated since they were held (see
    /// `Decision::update_since`) come back: (id, why) each.
    pub fn wake(&mut self, now: u64) -> Vec<(String, String)> {
        let woke: Vec<(String, String)> = self
            .open
            .iter()
            .filter_map(|d| {
                let h = d.hold.as_ref().filter(|h| !h.resting)?;
                if !h.due.is_empty() {
                    return Some((d.id.clone(), h.due.clone()));
                }
                match (h.expires_ms, d.held_by_itself()) {
                    // The tower's own hold: only its time running out brings it back (none: its merge card will).
                    (Some(at), _) => (now >= at).then(|| (d.id.clone(), "its PR has no merge card yet, so it waits for you as it is".to_string())),
                    (None, true) => None,
                    (None, false) => d.update_since(&h.seen).map(|why| (d.id.clone(), why)),
                }
            })
            .collect();
        for (id, why) in &woke {
            let _ = self.unhold(id, why, now);
        }
        woke
    }

    /// `unhold`, for what brings a card back without the user's word. A merge card comes once one of its PRs is
    /// ready for them: before that it would come up and be gone, as any card of a draft or of a PR under review.
    pub fn comes_back(&mut self, id: &str, why: &str, now: u64) -> Result<Decision> {
        match self.open.iter_mut().find(|d| d.id == id) {
            Some(d) if d.hold.as_ref().is_some_and(|h| h.resting) => {
                d.hold.iter_mut().for_each(|h| h.due = why.trim().to_string());
                Ok(d.clone())
            }
            _ => self.unhold(id, why, now),
        }
    }

    /// The decisions on hold whose reason names a PR that merged now (in
    /// `prs`, the store's): they come back, what they waited for done.
    fn wake_on_merged(&mut self, prs: &[Pr], now: u64) {
        let merged = |u: &str, d: &Decision| {
            prs.iter().find(|p| {
                p.state == "merged"
                    && (p.key() == u || (u.starts_with('#') && u == format!("#{}", p.number) && space_part(p.space.as_deref()) == space_part(d.space.as_deref())))
            })
        };
        let done: Vec<(String, String)> = self
            .open
            .iter()
            .filter_map(|d| {
                let h = d.hold.as_ref()?;
                let p = h.until_prs.iter().find_map(|u| merged(u, d))?;
                Some((d.id.clone(), format!("PR #{} merged, which it waited for", p.number)))
            })
            .collect();
        for (id, why) in done {
            let _ = self.comes_back(&id, &why, now);
        }
    }

    /// `who` raised `id`. `joined`: it was open already; with nobody noted on
    /// it (from before this was kept, or the tower's own), somebody else's too.
    pub fn note_raiser(&mut self, id: &str, who: &str, joined: bool) {
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else { return };
        if joined && d.raised_by.is_empty() {
            d.raised_by.push("somebody else".into());
        }
        // (Whoever raised it last stands last: what comes of it is theirs.)
        d.raised_by.retain(|r| r != who);
        d.raised_by.push(who.to_string());
    }

    /// The tower `who` takes back what it raised itself, because `why` (it is
    /// moot): over with no answer, and it says who took it back and why. Only
    /// a raise no one else made: what a session asks, a PR's merge card and
    /// the tower's own cards stay, and so does what the user put on hold or
    /// is answering. Err: why it stays, in one sentence.
    pub fn take_back(&mut self, id: &str, who: &str, why: &str, now: u64) -> Result<Decision, String> {
        let no = |why: String| Err(format!("Not taken back: {why}."));
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(d) = self.open.iter_mut().find(|d| d.id == id) else {
            return no(match self.find(id) {
                Some(d) => format!("{id} is {} already", d.state.word()),
                None => format!("there is no decision {id} (tower decisions lists them)"),
            });
        };
        let others: Vec<&str> = d.raised_by.iter().map(String::as_str).filter(|r| *r != who).collect();
        let stays = match d.kind {
            Kind::Merge => Some("it is a PR's merge card, which goes when the PR is merged or closed".to_string()),
            Kind::Raised | Kind::Choice if d.raised_by.is_empty() => Some("no tower is known to have raised it, so it stays the user's".into()),
            Kind::Raised | Kind::Choice if !others.is_empty() => Some(format!("{} raised it, so it isn't {who}'s alone to take back", others.join(" and "))),
            Kind::Raised | Kind::Choice => None,
            _ => Some("no tower raised it: it is what a session asks or where one is stuck, so it stays the user's".into()),
        };
        if let Some(stays) = stays {
            return no(stays);
        }
        if d.state != State::Open {
            return no("the user's answer to it is on its way".into());
        }
        // (The main tower's hold on the user's words is by "tower" as well: the tower's own are known by why.)
        if d.hold.as_ref().is_some_and(|h| h.by != "tower" || ![MERGE_RAISE_WAITS, REVIEW_WAITS].contains(&h.reason.as_str())) {
            return no("the user put it on hold, so it stays there for them".into());
        }
        if why.is_empty() {
            return no("say why it is moot, with --why \"<what is so now>\"".into());
        }
        (d.by, d.answer) = (who.to_string(), format!("taken back: {}", clip(&why, 300)));
        Ok(self.close(id, State::Stopped, now).expect("open"))
    }

    /// The user dismissed it. A merge's PRs make no decision again until
    /// something changes on them (`Stood`); a question's sets are dismissed by the daemon.
    pub fn dismiss(&mut self, id: &str, now: u64) -> Result<Decision> {
        let Some(d) = self.open.iter().find(|d| d.id == id) else {
            match self.find(id) {
                Some(d) => bail!("{id} is {} already", d.state.word()),
                None => bail!("no decision {id} (`tower decisions` lists them)"),
            }
        };
        for p in d.prs.clone() {
            self.dismissed_prs.insert(p.key.clone(), Stood::of(&p));
            self.settled_prs.insert(p.key, State::Dismissed);
        }
        Ok(self.close(id, State::Dismissed, now).expect("open"))
    }
}

/// How a PR whose merge was on hold ended all the same.
fn how_it_ended(p: &Pr) -> String {
    match (p.state.as_str(), p.merged_by.as_deref()) {
        ("merged", Some("tower")) => format!("PR #{} was on its way in already when it was put on hold", p.number),
        ("merged", Some("github") | None) => format!("PR #{} was merged on GitHub", p.number),
        ("merged", Some(_)) => format!("you merged PR #{}", p.number),
        _ => format!("PR #{} was closed on GitHub, not merged", p.number),
    }
}

/// How a PR ended before it was put on hold.
pub fn ended_before(p: &Pr) -> String {
    match (p.state.as_str(), p.merged_by.as_deref()) {
        ("merged", Some("tower")) => format!("the tower merged PR #{} already", p.number),
        ("merged", Some("github") | None) => format!("PR #{} was merged on GitHub already", p.number),
        ("merged", Some(_)) => format!("you merged PR #{} already", p.number),
        _ => format!("PR #{} was closed on GitHub, not merged", p.number),
    }
}

/// What the card merges, and only that: a PR that can't go with the
/// others (a draft, conflicts, failing checks: `PrRef::held_back`) is left
/// out of it; its own row says why. None can go: they're named as not ready.
fn merge_title(refs: &[PrRef]) -> String {
    let repo = refs.first().map(|r| format!(" ({})", r.repo)).unwrap_or_default();
    let ready: Vec<String> = refs.iter().filter(|r| r.held_back().is_none()).map(PrRef::short).collect();
    if ready.is_empty() {
        let each: Vec<String> = refs.iter().map(PrRef::short).collect();
        return format!("Not ready to merge: {}{repo}", each.join(", "));
    }
    format!("Merge {}{repo}", ready.join(", then "))
}

/// One option per PR, in order. The tower's pick is the first that goes in the card's merge, when it can
/// be merged, its checks pass, it doesn't ship to production (that one is
/// the user's call alone), its score doesn't say a person must read it and
/// its plan's checks all passed. A PR that needs review, or whose planned
/// checks are missing, says so in its option.
fn merge_options(refs: &[PrRef]) -> Vec<Opt> {
    // The first that goes in (one left out comes after it, whatever its number).
    let first = refs.iter().position(|r| r.held_back().is_none());
    refs.iter()
        .enumerate()
        .map(|(i, p)| {
            let blocked = p.merge["blocked"].as_str();
            let review = p.score.as_ref().filter(|s| s.needs_review);
            let missing = p.validation.as_ref().filter(|v| !v.checks.is_empty() && !v.all_passed());
            let mut why = match (blocked, review) {
                (Some(b), _) => b.to_string(),
                (None, Some(s)) => format!("{}; {}", p.note, s.line),
                (None, None) => p.note.clone(),
            };
            if let Some(v) = missing.filter(|_| blocked.is_none()) {
                why += &format!("; {}", v.line());
            }
            // Left out of the card's merge: said so, never offered as a merge.
            let label = match p.held_back() {
                Some(r) => format!("#{} isn't in this merge: {r}", p.number),
                None => format!("Merge {}", p.short()),
            };
            Opt {
                label,
                why,
                pick: Some(i) == first && blocked.is_none() && p.checks == "pass" && !crate::prs::is_prod(&p.base) && review.is_none() && missing.is_none(),
                ..Default::default()
            }
        })
        .collect()
}

/// A merge card's title and answers for `refs`, as `Book::sync_merges` writes them: the window's tests draw those.
#[cfg(test)]
pub fn merge_card(refs: &[PrRef]) -> (String, Vec<Opt>) {
    (merge_title(refs), merge_options(refs))
}

// ---- answering ----

/// What an answer to a decision does.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// Its question sets (session, set id) are answered with `answers`.
    Questions { sets: Vec<(String, String)>, answers: Value, submit: bool },
    /// `text` goes to its sessions as an instruction (`label`: what was chosen).
    Send { to: Vec<Who>, text: String, label: String },
    /// Its failed task goes to its session once more (`text`: more words for it).
    Requeue { task: String, text: String },
    /// Its failed task is dropped.
    Abandon { task: String },
    /// What a restart closed is put back, or let go (`label`: what was chosen).
    Reopen { pick: crate::reopen::Pick, label: String },
    /// The sessions waiting for an account go on at the reset (`wait`), or are let go.
    Accounts { wait: bool, label: String },
    /// "Always do this?" for a kind of question: yes (a standing rule), or keep asking.
    Always { kind: String, yes: bool, label: String },
    /// Taken in, nothing to do (Herdr not answering: the user restarts it).
    Noted { label: String },
    /// A plan's question is answered: written into the plan.
    Plan { plan: String, question: String, answer: String, label: String },
    /// More for a merge card's PRs: each session gets its PRs' message (address, text); the card stays open for the merge.
    PrNote { to: Vec<(String, String)>, prs: Vec<String>, text: String },
    /// A file of the tower's can't be read: it goes on without it (`daemon::unread`), or waits.
    Unread { file: String, without: bool, label: String },
    /// A Claude Code update's changes: looked into (a finding in the tower's own repo), or dismissed.
    ClaudeCode { version: String, look: bool, label: String },
}

/// What a PR's session is sent when the user asks for more on its merge
/// card: which PRs, the user's words, and what to do with them.
pub fn pr_note_text(prs: &[&PrRef], text: &str) -> String {
    let which: Vec<String> = prs.iter().map(|p| format!("#{} ({}, branch {}, into {})", p.number, p.repo, crate::fixes::On::from(*p).branch(), if p.base.is_empty() { "?" } else { &p.base })).collect();
    let on: Vec<crate::fixes::On> = prs.iter().map(|p| (*p).into()).collect();
    let (prs, them, whose, it) = if prs.len() == 1 { ("PR", "it", "the PR's branch", "it") } else { ("your PRs", "them", "each PR's own branch", "each") };
    format!(
        "[tower] Before merging {prs} {}, the user wants more on {them}: {}\n\nOn {whose}, make this change: commit it and push, so {it} carries it. Then say in a line or two what you changed. Don't merge {them}: the user still does, from the merge card.\n\n{}",
        which.join(" and "),
        text.trim(),
        crate::fixes::on_its_branch(&on, false),
    )
}

/// The PRs of merge card `d` that typed words are about: the ones `pick`
/// names (keys or numbers; `body["pr"]`), else the ones the words name by
/// number (`#12`), else all of them.
fn note_targets<'a>(d: &'a Decision, pick: &[String], text: &str) -> Vec<&'a PrRef> {
    let named = |p: &PrRef, w: &str| {
        let w = w.trim().trim_start_matches('#');
        w == p.key || w == p.number.to_string()
    };
    if !pick.is_empty() {
        return d.prs.iter().filter(|p| pick.iter().any(|w| named(p, w))).collect();
    }
    let in_words: Vec<&PrRef> = d
        .prs
        .iter()
        .filter(|p| {
            let n = format!("#{}", p.number);
            text.match_indices(&n).any(|(i, _)| !text[i + n.len()..].starts_with(|c: char| c.is_ascii_digit()))
        })
        .collect();
    if in_words.is_empty() { d.prs.iter().collect() } else { in_words }
}

/// What answering `d` with `body` does: `{"choice": n}` (an option's index),
/// `{"other": "text"}`, or for a question the answers a question set takes
/// (`[{"tab", "choice"}]`, or `{"answers": […], "submit": bool}`).
pub fn act(d: &Decision, body: &Value, submit: bool) -> Result<Act> {
    let choice = body.get("choice").and_then(Value::as_u64).map(|n| n as usize);
    let other = body.get("other").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    let answers = if body.is_array() { Some(body.clone()) } else { body.get("answers").filter(|a| a.is_array()).cloned() };
    let submit = body.get("submit").and_then(Value::as_bool).unwrap_or(submit);
    let option = |n: usize| match d.options.get(n) {
        Some(o) => Ok(o),
        None if d.options.is_empty() => bail!("{} offers no options: answer it in words", d.id),
        None => bail!("{} has no option {n}: it has {} (0 to {})", d.id, d.options.len(), d.options.len() - 1),
    };
    match d.kind {
        Kind::Question | Kind::Permission => {
            let sets: Vec<(String, String)> =
                d.sessions.iter().filter_map(|w| w.question_id.clone().map(|q| (w.address.clone(), q))).collect();
            if sets.is_empty() {
                bail!("{} has no open question to answer", d.id);
            }
            let answers = match (answers, choice, other) {
                (Some(a), _, _) => a,
                (None, Some(n), _) => {
                    let o = option(n)?;
                    if !o.answers.is_array() {
                        bail!("{}: option {n} can't be answered by its number; give the answers", d.id);
                    }
                    o.answers.clone()
                }
                (None, None, Some(text)) if d.tabs <= 1 => json!([{ "tab": 0, "choice": { "other": text } }]),
                (None, None, Some(_)) => bail!("{} asks {} questions: answer each one ([{{\"tab\":0,\"choice\":…}}, …])", d.id, d.tabs),
                (None, None, None) => bail!("give {{\"choice\": n}}, {{\"other\": \"text\"}} or the answers"),
            };
            Ok(Act::Questions { sets, answers, submit })
        }
        // Words on a merge card: more for its PRs, sent to their sessions. The merge itself isn't answered here.
        Kind::Merge if other.is_some() && !d.prs.is_empty() => {
            let text = other.unwrap_or("").to_string();
            let pick: Vec<String> = match body.get("pr") {
                Some(Value::String(k)) => vec![k.clone()],
                Some(Value::Number(n)) => vec![n.to_string()],
                Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect(),
                _ => vec![],
            };
            let prs = note_targets(d, &pick, &text);
            if prs.is_empty() {
                bail!("{} has no PR {}: its PRs are {}", d.id, pick.join(", "), d.prs.iter().map(|p| p.key.as_str()).collect::<Vec<_>>().join(", "));
            }
            // Each PR's own session, else whoever waits on the card.
            let mut to: Vec<(String, Vec<&PrRef>)> = vec![];
            for p in &prs {
                let who: Vec<String> = if p.session.is_empty() { d.sessions.iter().map(|w| w.address.clone()).collect() } else { vec![p.session.clone()] };
                for a in who {
                    match to.iter_mut().find(|(x, _)| *x == a) {
                        Some((_, list)) => list.push(p),
                        None => to.push((a, vec![p])),
                    }
                }
            }
            if to.is_empty() {
                bail!("{}: no session to send it to (its PRs' sessions are gone): tell one in its terminal", d.id);
            }
            let to = to.into_iter().map(|(a, list)| (a, pr_note_text(&list, &text))).collect();
            Ok(Act::PrNote { to, prs: prs.iter().map(|p| p.key.clone()).collect(), text })
        }
        Kind::Merge => bail!(
            "a merge isn't answered here: the user merges its PR from the chat's chip or the phone ({}); words for its PR (`{{\"other\": \"…\"}}`, `tower answer {} --other \"…\"`) go to its session; `tower dismiss {}` takes it out of the queue",
            d.prs.iter().map(|p| p.key.as_str()).collect::<Vec<_>>().join(", "),
            d.id,
            d.id
        ),
        // Nothing typed reaches a dialog the tower can't read: the user answers it in the session.
        Kind::Blocked => bail!(
            "{} is answered in the session itself ({}): `tower show` brings it on screen; it closes by itself once the session goes on",
            d.id,
            d.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>().join(", ")
        ),
        // What was lost to a restart: the tower puts it back itself, nothing is sent.
        Kind::Choice if d.why == REOPEN_WHY => {
            let (pick, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    let Some(pick) = crate::reopen::Pick::of_code(&o.text) else { bail!("{}: option {n} says nothing to do", d.id) };
                    (pick, o.label.trim().to_string())
                }
                (None, Some(text)) => (crate::reopen::Pick::Words(text.to_string()), text.to_string()),
                (None, None) => bail!("give {{\"choice\": n}} or {{\"other\": \"the spaces to reopen\"}} (`tower dismiss {}`: not now)", d.id),
            };
            Ok(Act::Reopen { pick, label })
        }
        // Every account out: the tower goes on at the reset, or lets them go; nothing is sent.
        Kind::Choice if d.why == ACCOUNTS_WHY => {
            let (wait, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    let Some(wait) = crate::failover::of_code(&o.text) else { bail!("{}: option {n} says nothing to do", d.id) };
                    (wait, o.label.trim().to_string())
                }
                (None, Some(text)) => {
                    let l = text.to_lowercase();
                    let has = |all: &[&str]| l.split(|c: char| !c.is_alphanumeric() && c != '\'').any(|x| all.contains(&x));
                    let stop = has(&["stop", "leave", "no", "don't", "forget"]);
                    // (Both or neither: they mean more than one of the two, and nobody else reads it.)
                    if stop == has(&["wait", "reset", "continue", "resume", "go", "yes", "ok", "okay"]) {
                        bail!("{}: say \"wait\" or \"leave them stopped\" (tell the tower anything else)", d.id);
                    }
                    (!stop, text.to_string())
                }
                (None, None) => bail!("give {{\"choice\": n}} or {{\"other\": \"wait\" or \"leave them stopped\"}}"),
            };
            Ok(Act::Accounts { wait, label })
        }
        // "Always do this?": a rule, or nothing. Only a plain yes makes one.
        Kind::Choice if d.why == ALWAYS_WHY => {
            let kind = d.key.strip_prefix(ALWAYS_KEY).unwrap_or("").to_string();
            let (yes, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    (o.text == "always", o.label.trim().to_string())
                }
                (None, Some(text)) => {
                    let l = text.to_lowercase();
                    let ws: Vec<&str> = l.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
                    let plain = ws.len() <= 4 && ws.first().is_some_and(|w| matches!(*w, "yes" | "yep" | "ok" | "okay" | "sure" | "always" | "ja" | "do")) && !ws.iter().any(|w| matches!(*w, "not" | "don" | "no" | "never" | "ask" | "but"));
                    if !plain && !ws.first().is_some_and(|w| matches!(*w, "no" | "nope" | "keep" | "ask" | "don" | "never" | "not" | "nein")) {
                        bail!("{}: say \"always\" or \"keep asking me\" (it becomes a behavior you can edit afterwards)", d.id);
                    }
                    (plain, text.to_string())
                }
                (None, None) => bail!("give {{\"choice\": 0}} (always do this) or {{\"choice\": 1}} (keep asking me)"),
            };
            Ok(Act::Always { kind, yes, label })
        }
        // A file of the tower's that can't be read: put aside only on a plain word for that.
        Kind::Choice if d.why == UNREAD_WHY => {
            let file = d.key.strip_prefix(UNREAD_KEY).unwrap_or("").to_string();
            let (without, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    (o.text == crate::daemon::unread::WITHOUT, o.label.trim().to_string())
                }
                (None, Some(text)) => {
                    let said = text.trim().trim_end_matches(['.', '!']).to_lowercase();
                    let without = matches!(said.as_str(), "go on without it" | "go on without" | "without it" | "yes, go on without it");
                    if !without && !matches!(said.as_str(), "wait for it" | "wait" | "keep waiting" | "no" | "no, wait") {
                        bail!("{}: say \"wait for it\" or \"go on without it\"", d.id);
                    }
                    (without, text.to_string())
                }
                (None, None) => bail!("give {{\"choice\": 0}} (wait for it) or {{\"choice\": 1}} (go on without it)"),
            };
            Ok(Act::Unread { file, without, label })
        }
        // A Claude Code update's changes: a finding for the tower's own repo, or nothing.
        Kind::Choice if d.why == CLAUDE_CODE_WHY => {
            let version = d.key.strip_prefix(CLAUDE_CODE_KEY).unwrap_or("").to_string();
            let (look, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    (o.text == crate::claude_code::LOOK, o.label.trim().to_string())
                }
                (None, Some(text)) => {
                    let l = text.to_lowercase();
                    let ws: Vec<&str> = l.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
                    let no = ws.iter().any(|w| matches!(*w, "dismiss" | "no" | "nothing" | "ignore" | "skip" | "don" | "not" | "never"));
                    let yes = ws.iter().any(|w| matches!(*w, "look" | "yes" | "check" | "investigate" | "fix" | "finding" | "do"));
                    if no == yes {
                        bail!("{}: say \"look into it\" or \"dismiss\"", d.id);
                    }
                    (yes, text.to_string())
                }
                (None, None) => bail!("give {{\"choice\": 0}} (look into it) or {{\"choice\": 1}} (dismiss)"),
            };
            Ok(Act::ClaudeCode { version, look, label })
        }
        // Herdr not answering, a disk almost full, a session not as it was after its update: the user sees to it; nothing is sent, nothing done.
        Kind::Choice if d.why == HERDR_WHY || d.why == DISK_WHY || d.why == RESTART_WHY => {
            let label = match (choice, other) {
                (Some(n), _) => option(n)?.label.trim().to_string(),
                (None, Some(text)) => text.to_string(),
                (None, None) => bail!("give {{\"choice\": 0}} (`tower dismiss {}`: the same)", d.id),
            };
            Ok(Act::Noted { label })
        }
        // A plan's question: the answer goes into the plan, nothing is sent to a session.
        Kind::Choice if d.why == PLAN_WHY => {
            let Some((plan, question)) = plan_of_key(&d.key) else { bail!("{} names no plan question", d.id) };
            let (answer, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    let label = o.label.trim().to_string();
                    (if o.why.trim().is_empty() { label.clone() } else { format!("{label} ({})", o.why.trim()) }, label)
                }
                (None, Some(text)) => (text.to_string(), text.to_string()),
                (None, None) => bail!("give {{\"choice\": n}} or {{\"other\": \"the answer\"}}"),
            };
            Ok(Act::Plan { plan, question, answer, label })
        }
        Kind::Choice | Kind::Raised => {
            let about = clip(d.title.trim().trim_end_matches('.'), 240);
            let account = d.key.starts_with("account:");
            let then = if account { ACCOUNT_WIDE_THEN } else { "" };
            let (text, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    let label = o.label.trim().trim_end_matches('.').to_string();
                    (d.own_words(o).map_or_else(|| format!("About \"{about}\": the user decided: {label}.{then}"), String::from), label)
                }
                (None, Some(text)) => (format!("About \"{about}\": the user says: {text}{}{then}", if account && !text.ends_with(['.', '!', '?']) { "." } else { "" }), text.to_string()),
                (None, None) => {
                    bail!("give {{\"choice\": n}} or {{\"other\": \"text\"}} (`tower dismiss {}` closes it without an answer)", d.id)
                }
            };
            let mut to: Vec<Who> = d.sessions.iter().filter(|w| w.waiting).cloned().collect();
            // A PR's review the two sessions can't agree on (`reviews`): the user's word is for both.
            if to.is_empty() || d.why == "review" {
                to = d.sessions.clone();
            }
            Ok(Act::Send { to, text, label })
        }
        Kind::Failed => {
            let Some(task) = d.task.clone() else { bail!("{} names no task", d.id) };
            match (choice, other) {
                (Some(0), _) => Ok(Act::Requeue { task, text: String::new() }),
                (Some(1), _) => Ok(Act::Abandon { task }),
                (Some(n), _) => bail!("{} has no option {n}: 0 tries it again, 1 drops it", d.id),
                (None, Some(text)) => Ok(Act::Requeue { task, text: text.to_string() }),
                (None, None) => {
                    bail!("give {{\"choice\": 0}} (try again), {{\"choice\": 1}} (drop it) or {{\"other\": \"what to do instead\"}}")
                }
            }
        }
    }
}

/// Which of a question decision's sets an answer goes to, so nobody answers
/// what they didn't see. `open`: its sessions' sets that are still open.
/// The answer was put together on one card: the set `body["shown"]` names
/// (the windows say which they drew), else the decision's own (its first
/// session's). An option chosen by its number (`{"choice": n}`, with
/// `"label"` when the sender knows what it showed) must still be what that
/// card offers. Another session's set (a card an older tower shared) is left
/// open, with why. `Err`: the card changed since it was shown, and nothing is
/// to be typed anywhere.
pub fn takers<'a>(
    d: &Decision,
    body: &Value,
    open: &'a [QuestionSet],
) -> std::result::Result<(Vec<&'a QuestionSet>, Vec<(String, String)>), String> {
    let changed = || "Not sent: this card changed since it was shown (a session answered or moved on, or its answers were read again). Please look again.".to_string();
    let shown = body.get("shown").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let card = match shown {
        Some(id) => open.iter().find(|s| s.id == id).filter(|_| d.sessions.iter().any(|w| w.question_id.as_deref() == Some(id))),
        None => d.question_id.as_deref().and_then(|q| open.iter().find(|s| s.id == q)).or_else(|| open.first()),
    };
    let Some(card) = card else {
        // None of its sets is open (each says so itself), unless the one that was shown is the one that went.
        return if shown.is_some() { Err(changed()) } else { Ok((open.iter().collect(), vec![])) };
    };
    let by_number = body.get("answers").is_none() && !body.is_array();
    if let Some(n) = body.get("choice").and_then(Value::as_u64).filter(|_| by_number) {
        let (kept, now) = (d.options.get(n as usize), options_of(card));
        let same = matches!((kept, now.get(n as usize)), (Some(a), Some(b)) if a.label == b.label && a.answers == b.answers);
        let as_shown = body.get("label").and_then(Value::as_str).is_none_or(|l| kept.is_some_and(|o| o.label.trim() == l.trim()));
        if !same || !as_shown {
            return Err(changed());
        }
    }
    // One card, one question. Another session on a card an older tower shared keeps its own: it may ask about something else.
    let (take, others): (Vec<&QuestionSet>, Vec<&QuestionSet>) = open.iter().partition(|s| s.id == card.id);
    let skip = others.iter().map(|s| (s.session.clone(), "the answer is for the session whose question the card showed: this one stays open and gets its own card".to_string())).collect();
    Ok((take, skip))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A merge ask is the user's merge and nothing before it: not one the
    /// session does itself once the user said yes to something else.
    #[test]
    fn a_merge_that_waits_for_a_yes_to_something_else_is_no_merge_ask() {
        let ask = |request: &str| merge_ask(request, request, "acme/shop", 12, "dev");
        let wrong = |all: &[&str], is: bool| all.iter().filter(|r| ask(r) != is).map(|r| r.to_string()).collect::<Vec<_>>();
        let asks = [
            "I'm done, and #12 is ready for you to merge.",
            "I deploy it after your merge of #12.",
            "#12 waits for you: please merge it.",
            "I fixed merge conflicts, #12 needs your merge.",
            "I'm done so please merge #12.",
            "Once you merge #12, I check the merge.",
            "When you're back, please merge #12.",
        ];
        let more = [
            "Waiting for your OK on the new prices, then I merge #12.",
            "I merge #12 once you say the prices are right.",
            "Once you've checked the prices, I merge #12.",
            "I merge #12 once the prices are confirmed.",
            "We'll merge #12 after the bakery's yes.",
            "Once the prices are fine with you, I merge #12.",
            "#12 can merge once you've seen the new prices.",
            "#12 waits for your OK on the new prices, then it can merge.",
            "Merge #12 erst nach deinem OK zu den Preisen.",
            "Ich merge #12, sobald du zustimmst.",
            "Please check the prices and merge #12.",
            "Please review and merge #12.",
        ];
        assert_eq!((wrong(&asks, true), wrong(&more, false)), (vec![], vec![]));
        // The look beside the merge, left out.
        for (request, merge) in [
            ("Please review and merge #12.", Some("Please merge #12.")),
            ("Please review PR #12 and merge it, then I print.", Some("Please merge PR #12, then I print.")),
            ("Please check it and then merge it.", Some("Please merge it.")),
            ("Bitte prüfe und merge #12.", Some("Bitte merge #12.")),
            ("Please check the prices and merge #12.", None),
            ("Please review #12 and the prices and merge it.", None),
            ("Please merge #12.", None),
        ] {
            assert_eq!(review_and_merge(request).as_deref(), merge, "{request}");
        }
        // Heard as a wait for the user, in both languages.
        for sentence in [
            "If the prices are fine with you, I merge #12.",
            "Wenn die Preise für dich passen, werde ich #12 mergen.",
            "Passen die Preise, dann merge ich #12, sobald du es sagst.",
        ] {
            assert!(merges_after_them(sentence), "{sentence}");
        }
        for sentence in [
            "Once you've merged #12, I merge main into the next branch.",
            "Once CI is green, I merge #12.",
            "After your yes to the prices, the merge is next.",
        ] {
            assert!(!merges_after_them(sentence), "{sentence}");
        }
    }

    /// GitHub Actions for eyzhub stopped starting jobs (failed payments, a
    /// spending limit): three spaces raised it in their own words, and it was
    /// three cards (d7ad277fbca3a, d1c9e62997319, d40d95d8e4dcd). One
    /// account-wide cause is one decision, with every waiting session on it,
    /// whatever space raised it; cards open from before are folded on load.
    #[test]
    fn a_long_question_shows_a_short_line_and_a_summary_and_keeps_all_of_it_to_read() {
        let message = format!("Dev is ahead of production.\n\n{}\n\nMay I open the release PR now? The merge stays yours.", "- **One** change, tested on staging.\n".repeat(60));
        let question = format!("May I show the new list on the start page first, with {}and the rest after that?", "the small cards that stay closed, ".repeat(4));
        let mut set = questions::text_set("t5", "web", &message, "release it");
        assert!(set.detail.chars().count() == 1500 && set.message == message, "the set keeps the message whole");
        set.tabs[0].question = question.clone();
        set.title = question.clone();
        set.state.decision = crate::daemon::card::Decision::Escalated;
        let mut b = Book::default();
        let id = b.sync_questions(&[asked(&set).unwrap()], &|_| State::Stopped, 5).fresh[0].clone();
        let d = b.find(&id).unwrap().clone();
        assert!(d.detail.chars().count() <= DETAIL && d.read() == message);
        // Until its words are made: whole sentences of it, the question as it was asked.
        let v = d.view(false);
        assert!(v["summary"].as_str().unwrap().ends_with("The merge stays yours."), "{v}");
        assert!(v["summary"].as_str().unwrap().starts_with(&format!("As asked: {question}\n")) && !v["summary"].as_str().unwrap().contains(['*', '…']));
        assert_eq!((v["full"].as_str().unwrap(), v["title_full"].as_str().unwrap()), (message.as_str(), question.as_str()));
        assert!(v["title"].as_str().unwrap().ends_with('…') && v["asked"] == json!(question), "{v}");
        // Made: its headline and its summary, the question whole between them; it leads the detail too, for an app that knows neither.
        let of = crate::gist::hash(&d);
        b.open[0].gist = Some(crate::gist::Gist { ask: "Show the new list on the start page first?".into(), summary: "It carries one switch, still off.".into(), of });
        let v = b.find(&id).unwrap().view(false);
        assert_eq!((v["title"].as_str().unwrap(), v["summary"].as_str().unwrap()), ("Show the new list on the start page first?", format!("As asked: {question}\nIt carries one switch, still off.").as_str()));
        assert!(v["detail"].as_str().unwrap().starts_with(&question));
        // The same set seen again keeps them; they survive the file.
        b.sync_questions(&[asked(&set).unwrap()], &|_| State::Stopped, 9);
        assert!(crate::gist::of(b.find(&id).unwrap()).is_some());
        let back: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(back, b);
        // A book from before has neither, and reads the same.
        let old: Decision = serde_json::from_value(json!({ "id": "d1", "kind": "question", "title": "Ship it?", "detail": "The flag is in." })).unwrap();
        assert_eq!((old.read(), old.view(false)["summary"].as_str().unwrap(), old.view(false)["full"].as_str().unwrap()), ("The flag is in.", "The flag is in.", ""));
    }

    /// Whatever a raised card's answer sends, the card has it to read, whole
    /// and to the letter; and only to read: the card is about what it was.
    #[test]
    fn a_raised_card_says_what_each_answer_sends() {
        let long = format!("Put the summer menu online.\n\n{}Then tell the kitchen.", "- One more dish, with its picture.\n".repeat(300));
        let marks = "See [the plan](https://example.com/plan).\n<!-- close the old page -->\nDelete src/*.tmp and __init__.py.";
        // What stands behind "Yes", and whether that is more than "Yes".
        let texts = [("", false), ("Yes", false), (" Yes. ", false), ("Put it online, and open it to guests as well.", true), (marks, true), (&long, true)];
        let raise = |why: &str, text: &str, detail: &str, sends: &str| Raise {
            by_tower: true,
            space: Some("Shop".into()),
            who: who("t1"),
            why: why.into(),
            text: text.into(),
            detail: detail.into(),
            options: options_from(&json!([{ "label": "Yes", "text": sends }, "Not yet"])).unwrap(),
        };
        for detail in ["", "The menu has 40 dishes.", &"The menu has many dishes. ".repeat(60)] {
            let view = |sends: &str| {
                let mut b = Book::default();
                let id = b.raise(raise("deploy", "Put the summer menu online?", detail, sends), MIN).id;
                (b.find(&id).unwrap().clone(), b.find(&id).unwrap().view(false))
            };
            let (_, plain) = view("");
            for (sends, more) in texts {
                let (d, v) = view(sends);
                let Act::Send { text, .. } = act(&d, &json!({ "choice": 0 }), true).unwrap() else { panic!() };
                let entry = json!([{ "question": "", "choice": 0, "label": "Yes", "text": text, "note": "" }]);
                assert_eq!(v["sends"], if more { entry } else { json!([]) });
                assert!(d.sends_still(1, &json!("")) && d.sends_still(0, &json!("")) != more && (!more || d.sends_still(0, &json!(text))));
                assert_eq!((&v["detail"], &v["full"], &v["summary"]), (&plain["detail"], &plain["full"], &plain["summary"]));
            }
        }
        // Over, it sends nothing any more.
        let mut b = Book::default();
        let id = b.raise(raise("deploy", "Put the summer menu online?", "", "Put it online."), MIN).id;
        b.answered(&id, "Yes", 2 * MIN);
        assert_eq!(b.find(&id).unwrap().view(false)["sends"], json!([]));
    }

    /// On a card for the whole account a sentence goes with every answer. What
    /// its buttons send stays the same when another session adds to the card,
    /// so a press on it still counts.
    #[test]
    fn a_card_for_the_whole_account_says_what_every_answer_sends() {
        let raise = |who: &str, text: &str, detail: &str, sends: &str| Raise {
            by_tower: true,
            space: Some(who.into()),
            who: Some(Who::new(who, who)),
            why: "money".into(),
            text: text.into(),
            detail: detail.into(),
            options: options_from(&json!([{ "label": "Go on", "text": sends }, "Leave it"])).unwrap(),
        };
        let mut b = Book::default();
        let id = b.raise(raise("t1", "GitHub Actions billing: the payment failed and no job starts. Go on without checks?", "", "Go on, and skip the checks."), MIN).id;
        let sends = |b: &Book| b.find(&id).unwrap().view(false)["sends"].clone();
        let first = sends(&b);
        for (n, label) in ["Go on", "Leave it"].into_iter().enumerate() {
            let Act::Send { text, .. } = act(b.find(&id).unwrap(), &json!({ "choice": n }), true).unwrap() else { panic!() };
            assert_eq!(first[n], json!({ "question": "", "choice": n, "label": label, "text": text, "note": "" }));
            assert!(!text.contains("skip") && text.contains(&format!("the user decided: {label}. Several sessions hear this.")), "{text}");
        }
        let more = b.raise(raise("t2", "GitHub Actions won't start: the payment failed. Merge the menu without its checks?", "The menu's checks never ran.", "Merge it."), 2 * MIN);
        assert_eq!((more.id.as_str(), b.find(&id).unwrap().sessions.len()), (id.as_str(), 2));
        assert_eq!(sends(&b), first);
    }

    /// A merge card carries what the button of each of its PRs sends, once, and named by its PR.
    #[test]
    fn a_merge_card_says_what_a_prs_own_button_sends() {
        let back = crate::fixes::Fix { what: "conflicts".into(), back: Some("its session says it can't resolve it".into()), ..Default::default() };
        let stuck = Pr { mergeable: "conflicting".into(), merge_state: "dirty".into(), fix: Some(back), ..pr(12, "dev", "t1", "Shop", "passing") };
        let mut b = Book::default();
        b.sync_merges(&[stuck.clone(), pr(13, "dev", "t2", "Shop", "passing")], MIN);
        let v = b.open[0].view(false);
        let sends = v["sends"].as_array().unwrap();
        assert_eq!((sends.len(), v["prs"].as_array().unwrap().len()), (1, 2), "{v}");
        assert_eq!((sends[0]["question"].as_str(), sends[0]["label"].as_str()), (Some(stuck.key().as_str()), Some("Resolve conflicts")));
        assert!(v["prs"].as_array().unwrap().iter().all(|p| p.get("repair").is_none()));
    }

    /// The tower's answers to a question too, each question's every one.
    #[test]
    fn a_questions_card_says_what_each_answer_sends() {
        let message = "The booking page is ready.\n\nShall I open it to guests? And which colour do you want?";
        let mut set = questions::text_set("t5", "web", message, "the booking page");
        let (tabs, recs) = questions::text_recs(&json!([
            { "question": "Shall I open it to guests?", "options": [
                { "label": "Yes, open it", "why": "it is tested", "choice": { "other": "Yes, open it." } },
                { "label": "Not yet", "why": "", "choice": { "other": "Not yet. Close the old page too." } },
                { "label": "Ask me again tomorrow", "why": "", "choice": { "other": "Wait until tomorrow, then ask again." } },
            ] },
            { "question": "Which colour?", "options": [{ "label": "Blue", "why": "as in the shop", "choice": { "other": "Blue, and change the shop to it." } }] },
        ]))
        .unwrap();
        (set.tabs, set.recommendations) = (tabs, Some(recs));
        set.state.decision = crate::daemon::card::Decision::Escalated;
        let card = |set: &QuestionSet| {
            let mut b = Book::default();
            let id = b.sync_questions(&[asked(set).unwrap()], &|_| State::Stopped, 5).fresh[0].clone();
            let back: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
            assert_eq!(back, b);
            b.find(&id).unwrap().view(false)["sends"].clone()
        };
        let entry = |tab: usize, n: usize, question: &str, label: &str, text: &str| json!({ "question": question, "tab": tab, "choice": n, "label": label, "text": text, "note": "" });
        assert_eq!(
            card(&set),
            json!([
                entry(0, 1, "Shall I open it to guests?", "Not yet", "Not yet. Close the old page too."),
                entry(0, 2, "Shall I open it to guests?", "Ask me again tomorrow", "Wait until tomorrow, then ask again."),
                entry(1, 0, "Which colour?", "Blue", "Blue, and change the shop to it."),
            ])
        );
        // A press names what was shown for its number, in each question.
        let mut b = Book::default();
        let id = b.sync_questions(&[asked(&set).unwrap()], &|_| State::Stopped, 5).fresh[0].clone();
        let d = b.find(&id).unwrap();
        for (n, shown, same) in [
            (0, json!(["Blue, and change the shop to it."]), true),
            (0, json!(["", "Blue, and change the shop to it."]), true),
            (0, json!("Blue, and change the shop to it."), true),
            (0, json!(""), false),
            (0, json!(["Blue."]), false),
            (1, json!("Not yet. Close the old page too."), true),
            (1, json!("Not yet."), false),
        ] {
            assert_eq!(d.sends_still(n, &shown), same, "{n}: {shown}");
        }
        // In the order of the questions, whatever order the tower answered them in: an app goes by the questions.
        let mut other = set.clone();
        other.recommendations.as_mut().unwrap().reverse();
        assert_eq!(card(&other), card(&set));
        // In a session's dialog: what it picks there, in the dialog's words.
        let dialog = |choice: Value| {
            let options = ["Keep the page", "Delete the page"].map(|l| questions::Opt { label: l.into(), ..Default::default() }).to_vec();
            QuestionSet {
                kind: "claude-ask".into(),
                tabs: vec![questions::Tab { question: "What about the old page?".into(), options, allows_other: true, ..Default::default() }],
                recommendations: Some(vec![questions::TabRecs { tab: 0, options: vec![questions::Rec { label: "Keep the page".into(), why: String::new(), choice, ..Default::default() }] }]),
                ..set.clone()
            }
        };
        assert_eq!(card(&dialog(json!(0))), json!([]));
        // Whatever form it is written in, as its press reads it; and what it picks counts for what it does.
        for (choice, sends) in [
            (json!(1), "Delete the page"),
            (json!({ "option": 1 }), "Delete the page"),
            (json!({ "options": [1] }), "Delete the page"),
            (json!({ "spoken": "the second one" }), "Delete the page"),
            (json!("the second one"), "Delete the page"),
            (json!({ "other": "Keep it, and hide it" }), "Keep it, and hide it"),
            (json!("Keep it, and hide it"), "Keep it, and hide it"),
        ] {
            let set = dialog(choice.clone());
            assert_eq!(card(&set), json!([entry(0, 0, "", "Keep the page", sends)]), "{choice}");
            assert_eq!(options_of(&set)[0].picks, if sends == "Delete the page" { sends } else { "" }, "{choice}");
        }
        // A prompt's as well: a plain yes or no behind other words. One that is more than that has its own words,
        // whole, on the button already.
        let prompt = |label: &str, choice: usize| {
            let own = [("Yes", ""), ("Yes, and don't ask again", "for touch in /yard"), ("No", "")];
            let options = own.map(|(l, d)| questions::Opt { label: l.into(), description: d.into(), ..Default::default() }).to_vec();
            let bare = QuestionSet {
                kind: "claude-permission".into(),
                tabs: vec![questions::Tab { question: "Do you want to proceed?".into(), options, ..Default::default() }],
                recommendations: None,
                ..set.clone()
            };
            let recs = json!([{ "tab": 0, "options": [{ "label": "Yes", "choice": 0 }, { "label": label, "choice": choice }] }]);
            let recs = questions::plainly(&bare, questions::parse_recs(&recs, &bare).unwrap());
            QuestionSet { recommendations: Some(recs), ..bare }
        };
        for (label, choice, sends) in [("Leave the archive alone", 0, Some("Yes")), ("Clear the archive", 2, Some("No")), ("No", 2, None), ("Go on", 1, None)] {
            let set = prompt(label, choice);
            assert_eq!(card(&set), json!(sends.map(|s| entry(0, 1, "", label, s)).into_iter().collect::<Vec<_>>()), "{label}");
        }
        assert!(options_of(&prompt("Go on", 1))[1].label.contains("/yard"));
        // The key behind an option says nothing more, nor does what stands beside the prompt. (A question's
        // "Plan (B)" is no key.)
        for (label, own, sends) in [
            ("Yes, proceed", "Yes, proceed (y)", None),
            ("Yes, proceed (y)", "Yes, proceed (y)", None),
            ("Yes", "Yes      │   ↓ 18 more", None),
            ("Clear the archive", "Yes, proceed (y)", Some("Yes, proceed")),
        ] {
            let mut set = prompt(label, 0);
            (set.kind, set.tabs[0].options[0].label) = ("codex-exec".into(), own.into());
            set.recommendations.as_mut().unwrap()[0].options.remove(0);
            assert_eq!(card(&set), json!(sends.map(|s| entry(0, 0, "", label, s)).into_iter().collect::<Vec<_>>()), "{label}, {own}");
        }
        let mut plan = dialog(json!(0));
        plan.tabs[0].options[0].label = "Keep the page (B)".into();
        assert_eq!(card(&plan), json!([entry(0, 0, "", "Keep the page", "Keep the page (B)")]));
        let mut several = dialog(json!({ "options": [0, 1], "other": "and the old list" }));
        several.tabs[0].multi = true;
        assert_eq!(card(&several), json!([entry(0, 0, "", "Keep the page", "Keep the page · Delete the page · and the old list")]));
        assert_eq!(options_of(&several)[0].picks, "Delete the page");
    }

    #[test]
    fn one_account_wide_cause_raised_in_several_spaces_is_one_decision() {
        let raise = |space: &str, who: &str, text: &str, detail: &str, options: Vec<Opt>| Raise {
            by_tower: true,
            space: Some(space.into()),
            who: Some(Who::new(who, who)),
            why: "money".into(),
            text: text.into(),
            detail: detail.into(),
            options,
        };
        let first = (
            "support-inbox-video",
            "t1sv",
            "GitHub didn't start the CI checks on eyzflow PR #991: the GitHub billing or Actions spending limit needs fixing.",
            "The eyzflow session runs the same checks on this Mac meanwhile. GitHub's own checks won't run on the PRs until the billing or spending limit is fixed.",
        );
        let second = ("sooner-help-faqs", "t1nt", "GitHub Actions won't run eyzflow's CI: GitHub says recent payments failed or the spending limit needs raising. It's fixed in GitHub's Billing & plans; then the session re-runs verify on PR #990. The PR itself passes locally and was checked live on dev.", "");
        let third = (
            "eyzflow-colour-system",
            "t1sx",
            "GitHub Actions won't run for eyzhub: payments failed or the spending limit is reached, so PR #992's verify check (and every PR's since 19:32) never started. Settle it under the eyzhub organisation's Billing & plans, then I'll re-run the check.",
            "The run's only message: 'The job was not started because recent account payments have failed or your spending limit needs to be increased.'",
        );
        let opts = || vec![Opt { label: "I fixed billing: re-run the check".into(), pick: true, text: "Billing is fixed: re-run your PR's checks.".into(), ..Default::default() }, Opt { label: "Leave it for now".into(), ..Default::default() }];
        for (_, _, t, d) in [first, second, third] {
            assert_eq!(account_cause(t, d).as_deref(), Some("github:billing"), "{t}");
        }
        // Raised now: one decision, every session on it, in the main queue.
        let mut b = Book::default();
        let a = b.raise(raise(first.0, first.1, first.2, first.3, vec![]), 1);
        let c = b.raise(raise(second.0, second.1, second.2, second.3, vec![]), 2);
        let e = b.raise(raise(third.0, third.1, third.2, third.3, opts()), 3);
        assert!(a.fresh && !c.fresh && !e.fresh);
        assert!(c.id == a.id && e.id == a.id);
        assert_eq!(b.open.len(), 1);
        let d = &b.open[0];
        assert_eq!(d.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), ["t1sv", "t1nt", "t1sx"]);
        assert_eq!((d.space.clone(), d.count, d.kind, d.options.len()), (None, 3, Kind::Choice, 2), "every space's, with the answers one of them offered");
        // The space with eyzflow #993 waits on it too: its session raises it with its own re-run.
        let own = |t: &str| vec![Opt { label: "I fixed billing: re-run the check".into(), pick: true, text: t.into(), ..Default::default() }, Opt { label: "Leave it for now".into(), ..Default::default() }];
        let rerun993 = "Billing is sorted: re-run CI with gh run rerun 44602011182 --repo eyzhub/eyzflow, wait until every check on PR #993 is green, and report the result.";
        let joined = b.raise(raise("dashboard-date-format › bug-german-abgeschlossen", "t1t8", "GitHub Actions won't start eyzflow PR #993's CI: payments failed or the spending limit is reached", "", own(rerun993)), 4);
        assert_eq!(joined.id, a.id);
        let d = &b.open[0];
        assert_eq!(d.sessions.len(), 4);
        // Settled ("I fixed billing"), left, or answered in words: each session hears the same, which the user read.
        for (body, says) in [(json!({ "choice": 0 }), "the user decided: I fixed billing: re-run the check. "), (json!({ "choice": 1 }), "the user decided: Leave it for now. "), (json!({ "other": "Done, go on" }), "the user says: Done, go on. ")] {
            let Act::Send { to, text, .. } = act(d, &body, true).unwrap() else { panic!("{body}") };
            assert_eq!(to.len(), 4);
            assert!(text.contains(says) && text.contains("start again what it stopped of yours") && !text.contains("44602011182") && !text.contains("Billing is fixed"), "{text}");
        }
        // A card kept by an older tower, with what it would have told each: it loads, and that is gone.
        let mut kept = serde_json::to_value(&b).unwrap();
        kept["open"][0]["follow_ups"] = json!({ "t1t8": rerun993 });
        let back: Book = serde_json::from_value(kept).unwrap();
        assert_eq!(back.open, b.open);
        // A later one with other words and answers changes nothing the user may have read.
        let read = (b.open[0].title.clone(), b.open[0].detail.clone(), b.open[0].options.clone());
        b.raise(raise("Backups", "t1s4", "GitHub Actions jobs don't start: the spending limit is reached", "Merge without the checks?", own("Merge it.")), 5);
        assert_eq!((b.open.len(), b.open[0].sessions.len(), &read), (1, 5, &(b.open[0].title.clone(), b.open[0].detail.clone(), b.open[0].options.clone())));
        // One about a session that has ended isn't on it.
        assert!(b.raise(Raise { who: None, ..raise("Shop", "", first.2, "", vec![]) }, 6).fresh && b.open.len() == 2 && b.open[0].sessions.len() == 5);
        // Not account-wide: a billing feature, a page's own error, another cause of the same provider.
        assert_eq!(account_cause("The Stripe billing portal shows the wrong currency on the invoices page", ""), None);
        assert_eq!(account_cause("Billing actions in the dashboard need a design decision", ""), None);
        assert_eq!(account_cause("The login form says the CSRF token is invalid", ""), None);
        assert_eq!(account_cause("GitHub is down: githubstatus.com shows an incident for Actions", "").as_deref(), Some("github:outage"));
        assert_eq!(account_cause("The Vercel token expired: deploys fail with 401", "").as_deref(), Some("vercel:token"));
        let mut two = Book::default();
        let x = two.raise(raise("a", "t1", "GitHub Actions jobs don't start: payments failed", "", vec![]), 1).id;
        let y = two.raise(raise("b", "t2", "GitHub is down: githubstatus.com shows an incident", "", vec![]), 2).id;
        let z = two.raise(raise("c", "t3", "Pick tabs or a sidebar for the settings page", "", vec![]), 3).id;
        assert!(x != y && y != z && x != z, "another cause, and a space's own question, stay apart");
    }

    #[test]
    fn an_answer_goes_only_where_it_means_what_the_card_showed() {
        use crate::questions::{Opt as Offer, Tab};
        // Two sessions of one space ask the same words; their dialogs offer different things.
        let dialog = |id: &str, session: &str, labels: &[&str]| {
            let tab = Tab { title: "Next".into(), question: "How would you like to proceed?".into(), options: labels.iter().map(|l| Offer { label: l.to_string(), ..Default::default() }).collect(), allows_other: true, ..Default::default() };
            let mut set = QuestionSet { id: id.into(), session: session.into(), name: session.into(), kind: "claude-ask".into(), title: "How would you like to proceed?".into(), tabs: vec![tab], space: Some("Shop".into()), ..Default::default() };
            set.state.decision = crate::daemon::card::Decision::Escalated;
            set
        };
        let a = dialog("qa", "t1", &["Keep the table", "Drop the table"]);
        let b = dialog("qb", "t2", &["Drop the table", "Keep the table"]);
        let c = dialog("qc", "t3", &["Keep the table", "Drop the table"]);
        let mut book = Book::default();
        let sets = [a.clone(), b.clone(), c.clone()];
        book.sync_questions(&sets.iter().filter_map(asked).collect::<Vec<_>>(), &|_| State::Stopped, 1_000);
        assert_eq!(book.open.iter().map(|d| (d.sessions.len(), d.question_id.as_deref().unwrap())).collect::<Vec<_>>(), [(1, "qa"), (1, "qb"), (1, "qc")], "a dialog doesn't show what was said before it: each has its card");
        // One card for all three, as an older tower kept it.
        let who = |s: &QuestionSet| Who { question_id: Some(s.id.clone()), ..Who::new(&s.session, &s.name) };
        let d = Decision { sessions: sets.iter().map(who).collect(), ..book.open[0].clone() };
        // "1" on the card is "Keep the table": into the dialog it showed, and no other.
        let body = json!({ "choice": 0 });
        assert!(matches!(act(&d, &body, true), Ok(Act::Questions { .. })), "a question");
        let (take, skip) = takers(&d, &body, &sets).unwrap();
        assert_eq!(take.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["qa"]);
        assert_eq!(skip.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["t2", "t3"]);
        // Nor do words typed for it.
        assert_eq!(takers(&d, &json!({ "other": "keep it, and add an index" }), &sets).unwrap().0.len(), 1);
        // The first session answered in its own terminal meanwhile: the card a window drew is gone.
        let left = [b.clone(), c.clone()];
        let drawn = json!({ "answers": [{ "tab": 0, "choice": 0 }], "shown": "qa" });
        assert!(takers(&d, &drawn, &left).unwrap_err().contains("changed since it was shown"));
        // The decision's card was drawn again from the next session before the key came: its number is another answer now.
        book.sync_questions(&left.iter().filter_map(asked).collect::<Vec<_>>(), &|_| State::Answered, 2_000);
        let d2 = Decision { sessions: left.iter().map(who).collect(), ..book.open[0].clone() };
        assert_eq!((d2.question_id.as_deref(), d2.options[0].label.as_str()), (Some("qb"), "Drop the table"));
        assert!(takers(&d2, &json!({ "choice": 0, "label": "Keep the table" }), &left).is_err(), "what was shown at 1 isn't what 1 is now");
        let (take, _) = takers(&d2, &json!({ "choice": 0, "label": "Drop the table" }), &left).unwrap();
        assert_eq!(take.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["qb"]);
        // A set whose answers were read again (recommendations came) since the decision was kept: look again.
        let mut recommended = b.clone();
        recommended.recommendations = Some(vec![crate::questions::TabRecs { tab: 0, options: vec![crate::questions::Rec { label: "Keep it".into(), why: "it is in use".into(), choice: json!(1), ..Default::default() }] }]);
        assert!(takers(&d2, &json!({ "choice": 0 }), &[recommended, c.clone()]).is_err());
        // The answers a window sends for the set it drew go to that set.
        let (take, skip) = takers(&d2, &json!({ "answers": [{ "tab": 0, "choice": 0 }], "shown": "qc" }), &left).unwrap();
        assert_eq!((take.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), skip.len()), (vec!["qc"], 1));
    }

    #[test]
    fn an_answer_becomes_a_rule_only_where_that_is_safe() {
        // What a session asked, answered from its card: offered, in the user's words, for that space.
        let rule = rule_for(Kind::Question, "design", "Which chart library for the dashboard?", Some("sandbox"), "Recharts.").unwrap();
        assert_eq!(rule, "Make this a rule: when a session in sandbox asks \"Which chart library for the dashboard?\", answer \"Recharts\" without asking me.");
        // A choice the tower raised; no space: any session.
        assert_eq!(
            rule_for(Kind::Choice, "design", "Tabs or a sidebar for the \"settings\" page", None, "A sidebar").as_deref(),
            Some("Make this a rule: when a session asks \"Tabs or a sidebar for the 'settings' page\", answer \"A sidebar\" without asking me.")
        );
        // Never for a merge, a permission, a failed task, a plain raise; nor with nothing answered.
        for kind in [Kind::Merge, Kind::Permission, Kind::Failed, Kind::Raised] {
            assert_eq!(rule_for(kind, "design", "Which chart library?", Some("sandbox"), "Recharts"), None, "{kind:?}");
        }
        assert_eq!(rule_for(Kind::Question, "design", "Which chart library?", Some("sandbox"), "  "), None);
        // Never for what the user always decides: deploys, deletes, production data, secrets, money.
        for (why, title, answer) in [
            ("it deploys or releases", "Ship it now?", "Yes"),
            ("design", "Should I deploy the dashboard?", "Yes"),
            ("design", "Delete the old migrations?", "Yes"),
            ("design", "Run the backfill against production?", "Yes"),
            ("design", "Which API token goes into .env?", "The staging one"),
            ("money", "Upgrade the plan?", "Yes"),
            ("design", "Which tier?", "The paid one, charge the card"),
            ("design", "Drop the users table first?", "No"),
        ] {
            assert_eq!(rule_for(Kind::Question, why, title, Some("sandbox"), answer), None, "{title}");
        }
        assert!(always_yours("it deletes or overwrites") && always_yours("Deploying to PROD") && always_yours("secrets") && always_yours("a refund"));
        assert!(!always_yours("Which keyboard layout?") && !always_yours("Use a dropdown or tabs?") && !always_yours("Remote or local cache"));
        // As they are said at a shell or in passing: never a rule either.
        for text in ["Run rm -rf build first?", "Force push the branch?", "git reset --hard to origin?", "Push to main now?", "Ship it?", "Go live tonight?", "Erase the cache table?", "Purge the old rows?", "Run the migration?", "Put it in .env?", "Start the rollout?"] {
            assert!(always_yours(text), "{text}");
        }
        assert_eq!(rule_for(Kind::Question, "design", "Force push the branch?", Some("sandbox"), "Yes"), None);
        assert!(!always_yours("Which chart library for the dashboard?") && !always_yours("Tabs or a sidebar?") && !always_yours("Environment picker or a toggle?"));
        // A long question is cut, not dropped.
        let long = rule_request(Some("isa"), &"why ".repeat(100), "because");
        assert!(long.chars().count() < 320 && long.contains('…') && long.ends_with("answer \"because\" without asking me."), "{long}");
    }
    use crate::questions;

    const MIN: u64 = 60_000;

    /// A turn that ended waiting for the user, in `space`: a card that is theirs.
    fn waits(session: &str, name: &str, space: &str, request: &str) -> QuestionSet {
        let mut set = questions::wait_set(session, name, request, request, "");
        set.space = Some(space.into());
        crate::daemon::card::sync(&mut set);
        set
    }

    fn asked_all(sets: &[QuestionSet]) -> Vec<Asked> {
        sets.iter().filter_map(asked).collect()
    }

    fn pr(n: u64, base: &str, session: &str, space: &str, checks: &str) -> Pr {
        Pr {
            repo: "o/app".into(),
            number: n,
            base: base.into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            checks: crate::prs::Checks { state: checks.into(), ..Default::default() },
            session: session.into(),
            name: format!("s-{session}"),
            space: Some(space.into()),
            waiting: true,
            found_ms: 1_000,
            ..Default::default()
        }
    }

    fn who(address: &str) -> Option<Who> {
        Some(Who::new(address, &format!("s-{address}")))
    }

    /// 19 Dec: "still waiting on your answer" after each note the session
    /// got: every one a new card, and a new notification on the phone.
    #[test]
    fn what_nobody_answered_asked_again_within_the_hour_is_the_same_card_and_not_told_again() {
        let mut b = Book::default();
        let ask = |b: &mut Book, id: &str, session: &str, text: &str, now: u64| {
            let mut set = waits(session, "shop api", "Shop", text);
            set.id = id.into();
            let fresh = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Answered, now).fresh;
            let d = b.open.iter().find(|d| d.question_id.as_deref() == Some(id) || d.sessions.iter().any(|w| w.question_id.as_deref() == Some(id))).unwrap();
            (d.id.clone(), d.told, d.count, d.again.as_ref().map(|a| a.why.clone()), fresh.len())
        };
        // Its session goes on without an answer, then ends its turn on the same thing.
        let goes_on = |b: &mut Book, answer: &str, now: u64| {
            let ch = b.sync_questions(&[], &|_| State::Answered, now);
            assert_eq!(ch.closed.len(), 1);
            b.closed.last_mut().unwrap().answer = answer.into();
        };
        let (first, told, ..) = ask(&mut b, "q1", "t1", "Please confirm the price list for the spring sale.", MIN);
        assert!(!told);
        b.claim_told(&first);
        goes_on(&mut b, "", 5 * MIN);
        let again = ask(&mut b, "q2", "t1", "Please confirm the price list for the spring sale.", 9 * MIN);
        assert_eq!((again.0.as_str(), again.1, again.2), (first.as_str(), true, 2));
        assert_eq!(again.3.as_deref(), Some("Asked again: its session went on without an answer"));
        // In like words, half an hour on: the same card still, with its new words.
        goes_on(&mut b, "", 10 * MIN);
        let words = ask(&mut b, "q3", "t1", "Still open: please confirm the price list for the spring sale.", 40 * MIN);
        assert_eq!((words.0.as_str(), words.1, words.2), (first.as_str(), true, 3));
        assert_eq!(b.open.iter().find(|d| d.id == first).unwrap().title, "Still open: please confirm the price list for the spring sale.");
        // Another thing, or another session asking the same: cards of their own, told.
        goes_on(&mut b, "", 41 * MIN);
        let other = ask(&mut b, "q4", "t1", "Please sign in to the label printer.", 42 * MIN);
        assert!(other.0 != first && !other.1);
        goes_on(&mut b, "", 43 * MIN);
        let theirs = ask(&mut b, "q5", "t2", "Please confirm the price list for the spring sale.", 44 * MIN);
        assert!(theirs.0 != first && !theirs.1);
        // The user answered it: asked once more, it is a new question. So is one asked again hours later.
        goes_on(&mut b, "Confirmed", 45 * MIN);
        let after = ask(&mut b, "q6", "t2", "Please confirm the price list for the spring sale.", 50 * MIN);
        assert!(after.0 != theirs.0 && !after.1);
        goes_on(&mut b, "", 51 * MIN);
        let late = ask(&mut b, "q7", "t2", "Please confirm the price list for the spring sale.", 51 * MIN + AGAIN_UNANSWERED_MS);
        assert!(late.0 != after.0 && !late.1);
    }

    /// Words of theirs were being read on it as it went away, so they heard that those didn't go in:
    /// asked again it is a card of its own, and said. An answer that goes back onto the old one
    /// finds nothing being read there.
    #[test]
    fn a_question_whose_card_gave_words_back_is_said_when_it_is_asked_again() {
        for (words, how) in [(false, State::Answered), (true, State::Answered), (true, State::Stopped)] {
            let ask = |id: &str| QuestionSet { id: id.into(), ..waits("t1", "shop api", "Shop", "Please confirm the price list for the spring sale.") };
            let mut b = Book::default();
            let id = b.sync_questions(&asked_all(&[ask("q1")]), &|_| how, MIN).fresh[0].clone();
            b.claim_told(&id);
            if words {
                b.read_words(&id, "yes, but why in spring?", &[], MIN).unwrap();
            }
            assert_eq!(b.sync_questions(&[], &|_| how, 2 * MIN).closed.len(), 1);
            assert_eq!((b.owed.len(), b.find(&id).unwrap().answer.as_str()), (usize::from(words), ""));
            let mut late = b.clone();
            assert!(late.answer_back(&id, &[Who::new("t1", "shop api")], "it didn't reach the session", 3 * MIN, Reopened::Lost));
            assert_eq!((late.find(&id).unwrap().state, late.find(&id).unwrap().being_read()), (State::Open, None));
            let ch = b.sync_questions(&asked_all(&[ask("q2")]), &|_| how, 3 * MIN);
            let now = &b.open[0];
            assert_eq!((now.id != id, now.told, ch.fresh.contains(&now.id)), (words, !words, true), "{words} {how:?}");
        }
    }

    /// A session stands still at a prompt: asked again, even straight after
    /// the last one was over, it is a new card, which the phone notifies
    /// (by its id) and the Mac says. Only what a turn ended on may come back
    /// as the same card untold (`unanswered_again`).
    #[test]
    fn a_prompt_asked_again_straight_away_is_a_new_card_and_told() {
        let prompt = |id: &str| {
            let tab = questions::Tab { title: "Permission".into(), question: "Do you want to proceed?".into(), options: vec![questions::Opt { label: "Yes".into(), key: "1".into(), ..Default::default() }], ..Default::default() };
            let mut set = QuestionSet { id: id.into(), session: "t1".into(), name: "web".into(), kind: "claude-permission".into(), title: "Allow Bash: make labels?".into(), detail: "make labels".into(), tabs: vec![tab], ..Default::default() };
            set.space = Some("Shop".into());
            set.state.decision = crate::daemon::card::Decision::Escalated;
            set
        };
        // How the first one was over: answered (nothing known, on its card, in its terminal), or it only stopped.
        for (how, state, answer) in [("no answer known", State::Answered, ""), ("on its card", State::Answered, "Yes"), ("in its terminal", State::Answered, "in its terminal: Yes"), ("stopped", State::Stopped, "")] {
            let mut b = Book::default();
            let id = b.sync_questions(&asked_all(&[prompt("q1")]), &|_| state, MIN).fresh[0].clone();
            b.claim_told(&id);
            assert_eq!(b.sync_questions(&[], &|_| state, 2 * MIN).closed.len(), 1);
            b.closed.last_mut().unwrap().answer = answer.into();
            let again = b.sync_questions(&asked_all(&[prompt("q2")]), &|_| state, 3 * MIN).fresh;
            assert_eq!(again.len(), 1, "{how}");
            assert_ne!(again[0], id, "{how}: an id the phone has not seen");
            assert!(!b.find(&again[0]).unwrap().told, "{how}");
        }
    }

    /// The card is still up when its session's turn ends on the same thing
    /// again: it carries on, told already. Never another thing's card, nor
    /// a dialog's, nor one whose answer is going in.
    #[test]
    fn a_turn_that_ends_on_the_same_thing_again_keeps_the_card_that_is_up() {
        let ask = |session: &str, id: &str, text: &str| {
            let mut set = waits(session, "shop api", "Shop", text);
            set.id = id.into();
            set
        };
        let sync = |b: &mut Book, sets: &[QuestionSet], now: u64| b.sync_questions(&asked_all(sets), &|_| State::Stopped, now);
        let first = |others: &[QuestionSet]| {
            let mut b = Book::default();
            let mut sets = vec![ask("t1", "q1", "Please confirm the price list for the spring sale.")];
            sets.extend_from_slice(others);
            let id = sync(&mut b, &sets, MIN).fresh[0].clone();
            b.claim_told(&id);
            (b, id)
        };
        let (mut b, id) = first(&[]);
        let ch = sync(&mut b, &[ask("t1", "q2", "Still open: please confirm the price list for the spring sale.")], 2 * MIN);
        assert!(ch.fresh.is_empty() && ch.closed.is_empty(), "{ch:?}");
        let d = b.find(&id).unwrap();
        assert_eq!((b.open.len(), d.told, d.title.as_str(), d.question_id.as_deref()), (1, true, "Still open: please confirm the price list for the spring sale.", Some("q2")));
        // Another thing: a card of its own.
        let ch = sync(&mut b, &[ask("t1", "q3", "Please sign in to the label printer.")], 3 * MIN);
        assert_eq!((ch.fresh.len(), ch.closed.len()), (1, 1));
        assert!(ch.fresh[0] != id && !b.find(&ch.fresh[0]).unwrap().told);
        // Another session asks the same: a card of its own, and this one stays as it is.
        let (mut b, id) = first(&[]);
        let ch = sync(&mut b, &[ask("t1", "q1", "Please confirm the price list for the spring sale."), ask("t2", "q4", "Still open: please confirm the price list for the spring sale.")], 2 * MIN);
        assert!(ch.fresh.len() == 1 && ch.closed.is_empty() && b.open.len() == 2);
        assert_eq!((b.find(&id).unwrap().sessions[0].address.as_str(), b.find(&ch.fresh[0]).unwrap().sessions[0].address.as_str()), ("t1", "t2"));
        // What was up is a dialog (it only goes with an answer, or dismissed): a new question.
        let (mut b, id) = first(&[]);
        b.open[0].turn_end = false;
        let ch = sync(&mut b, &[ask("t1", "q8", "Still open: please confirm the price list for the spring sale.")], 2 * MIN);
        assert!(ch.fresh.len() == 1 && ch.fresh[0] != id);
        // The user's answer is going in: what comes after it is a new question.
        let (mut b, id) = first(&[]);
        b.open[0].state = State::Answering;
        let ch = sync(&mut b, &[ask("t1", "q7", "Still open: please confirm the price list for the spring sale.")], 2 * MIN);
        assert!(ch.fresh.len() == 1 && ch.fresh[0] != id);
    }

    /// The key of a turn's question changed with an update: a card from before
    /// it follows its own question, held or not, and nothing is told again.
    #[test]
    fn a_card_from_before_the_update_follows_its_own_question() {
        let set = |session: &str, id: &str, text: &str| QuestionSet { id: id.into(), ..waits(session, "shop api", "Shop", text) };
        let sets = [set("t1", "q1", "The menu page is done. Shall I put it online for the spring sale?"), set("t2", "q2", "Please sign in to the label printer.")];
        for held in [false, true] {
            let mut b = Book::default();
            let ids = b.sync_questions(&asked_all(&sets), &|_| State::Stopped, MIN).fresh;
            assert_eq!(ids.len(), 2);
            let keys: Vec<String> = b.open.iter().map(|d| d.key.clone()).collect();
            for (d, title) in b.open.iter_mut().zip(["the menu page is done shall i put it online for the spring sale", "please sign in to the label printer now"]) {
                (d.key, d.told) = (format!("ask:shop:{title}"), true);
            }
            if held {
                b.hold(&ids[0], "after the sale", "you", 2 * MIN).unwrap();
            }
            let before = b.open.clone();
            let ch = b.sync_questions(&asked_all(&sets), &|_| State::Stopped, 3 * MIN);
            assert!(ch.fresh.is_empty() && ch.closed.is_empty(), "{ch:?}");
            assert_eq!(b.open.iter().map(|d| d.key.clone()).collect::<Vec<_>>(), keys);
            assert_eq!(b.open.iter().map(|d| (d.id.clone(), d.told, d.hold.clone())).collect::<Vec<_>>(), before.iter().map(|d| (d.id.clone(), d.told, d.hold.clone())).collect::<Vec<_>>());
            assert_eq!(b.open.iter().filter(|d| d.hold.is_some()).count(), usize::from(held));
        }
    }

    /// The user's answer goes into a card while its session's turn ends on the
    /// same question again: the new one is a card of its own, and the first
    /// closes as answered, by its id, with nothing of it left open.
    #[test]
    fn the_same_question_after_an_answer_that_is_going_in_leaves_the_first_card_whole() {
        let set = |id: &str| QuestionSet { id: id.into(), ..waits("t1", "shop api", "Shop", "Please confirm the price list for the spring sale.") };
        let mut b = Book::default();
        let sync = |b: &mut Book, id: &str, now: u64| b.sync_questions(&asked_all(&[set(id)]), &|q| if q == "q1" { State::Answered } else { State::Stopped }, now);
        let first = sync(&mut b, "q1", MIN).fresh[0].clone();
        (b.open[0].state, b.open[0].told) = (State::Answering, true);
        let ch = sync(&mut b, "q2", 2 * MIN);
        assert_eq!((ch.fresh.len(), ch.closed.iter().map(|d| (d.id.clone(), d.state)).collect::<Vec<_>>()), (1, vec![(first.clone(), State::Answered)]));
        assert_eq!((b.open.len(), b.open[0].id == first, b.open[0].question_id.as_deref()), (1, false, Some("q2")));
        // The next look finds the new one under the question's own key: nothing more is said.
        let ch = sync(&mut b, "q2", 3 * MIN);
        assert!(ch.fresh.is_empty() && ch.closed.is_empty() && b.open.len() == 1);
    }

    /// A second prompt the tower can't read is said on the Mac: under an id
    /// the phone has not seen, or the phone stays silent.
    #[test]
    fn a_second_prompt_the_tower_cant_read_is_a_card_the_phone_notifies() {
        // One the tower can't read, then another in the same session.
        let mut b = Book::default();
        let one = b.blocked(Some("Shop".into()), Who::new("t1", "web"), "Asks to use the label printer", MIN);
        b.claim_told(&one.id);
        assert_eq!(b.sync_blocked("t1", false, MIN + 10_000).closed.len(), 1);
        let two = b.blocked(Some("Shop".into()), Who::new("t1", "web"), "Asks to use the stamp machine", MIN + 20_000);
        assert!(two.fresh && two.id != one.id && !b.find(&two.id).unwrap().told);
        // A wait that went into its merge card, and the turn ends on it again: the phone isn't rung for it each time.
        let mut set = waits("t2", "shop api", "Shop", "Shall I merge the price list?");
        set.id = "q1".into();
        let id = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Answered, 2 * MIN).fresh[0].clone();
        b.claim_told(&id);
        assert!(b.answered(&id, "in the merge card d7", 2 * MIN + 1).is_some());
        let again = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Answered, 2 * MIN + 5_000).fresh;
        assert_eq!(again, [id]);
    }

    /// 13 Nov: the brain raised "build the search layer?" for t12v, then
    /// t12v's turn ended waiting for the same approval and became a second
    /// card; the user said yes on one and "Not yet" on the other. A wait from
    /// a session the brain raised something about is that decision again.
    #[test]
    fn a_wait_from_a_session_with_a_raised_decision_joins_it() {
        let mut b = Book::default();
        let options = vec![Opt { label: "Yes, build it".into(), ..Default::default() }, Opt { label: "Not yet".into(), ..Default::default() }];
        let r = b.raise(Raise { space: Some("search-llm".into()), who: who("t12v"), why: "data".into(), text: "Build the search layer?".into(), options, ..Default::default() }, MIN);
        assert_eq!(b.waits_on_raised("t12v", 2 * MIN), Some(r.id.clone()));
        let d = b.find(&r.id).unwrap();
        assert_eq!((d.count, d.last_ms, b.open.len()), (2, 2 * MIN, 1));
        assert!(d.sessions[0].waiting);
        assert_eq!(b.waits_on_raised("t9", 2 * MIN), None, "nothing raised about it: its own card");
        // Over once answered: the next wait is a card of its own.
        b.answered(&r.id, "Yes, build it", 3 * MIN);
        assert_eq!(b.waits_on_raised("t12v", 4 * MIN), None);
        // Only what the brain raised: a blocked session's decision isn't one.
        b.blocked(Some("search-llm".into()), Who::new("t12t", "sooner"), "Asks to edit its Claude notes", 5 * MIN);
        assert_eq!(b.waits_on_raised("t12t", 5 * MIN), None);
    }

    /// A session waits for the merge of a PR: only when that PR is what is
    /// merged, into its own base. A branch into a branch (a release) or into
    /// the PR is another merge, though the message names this PR alone.
    #[test]
    fn a_wait_is_a_prs_merge_only_when_that_pr_is_what_is_merged() {
        const ONE: &str = "PR #12 has the price list: https://github.com/acme/shop/pull/12";
        let is = |asks: &str, base: &str| merge_asked(questions::WAITS, asks, 1, &format!("{ONE}\n\n{asks}"), "acme/shop", 12, base);
        for (asks, base) in [
            ("Please merge #12.", "dev"),
            ("Please merge #12 into dev.", "dev"),
            ("Please merge PR #12 into main.", "main"),
            ("Bitte merge #12.", "dev"),
            ("It is ready for you to merge into dev.", "dev"),
            ("PR #12 into release/2.1 is waiting for your merge into release/2.1.", "release/2.1"),
            ("Waiting for you to merge this one.", "dev"),
            ("It's waiting for your merge decision, and the tower shows its merge card.", "dev"),
            ("I merged main into it, so it's ready for your merge.", "dev"),
            ("#12 is waiting for your merge, and prod is still on the old prices until then.", "dev"),
            ("Once you merge it, the merge itself starts the deploy.", "dev"),
            ("PR #12 is ready for you to merge, and merging it deploys production.", "main"),
            ("Please merge it now into dev.", "dev"),
            ("The release, PR #12 (dev into main), is waiting for your merge.", "main"),
            ("Release PR #12 from dev into main is ready for your merge.", "main"),
            ("The release #12 (dev \u{2192} main) waits for your merge.", "main"),
            ("The release is waiting for your merge.", "main"),
        ] {
            assert!(is(asks, base), "its merge: {asks}");
        }
        for asks in [
            "Please merge dev into main.",
            "Waiting for you to merge dev into main.",
            "Once you merge main into it, I go on.",
            "You can merge dev into main now.",
            "It waits for your merge of dev into main.",
            "It waits for your merge of dev.",
            "Waiting for your merge: dev \u{2192} main.",
            "Waiting for your merge from dev into main.",
            "Waiting for your dev merge.",
            "Waiting for your dev-to-main merge.",
            "Please merge the dev branch.",
            "Please merge main into PR #12.",
            "Please merge main into #12.",
            "Dev is waiting for your merge.",
            "Dev is ready and waits for your merge into main.",
            "#12 is in, and dev into main is waiting for your merge.",
            "The release branch is ready for you to merge.",
            "Please merge #12 and dev into main.",
            "Please merge the new shop name.",
            "Please merge #12 into staging.",
            "Please merge it now into staging.",
            "Bitte merge #12 in staging.",
            "Bitte merge dev in main.",
            "Bitte merge main in #12.",
        ] {
            for base in ["dev", "main"] {
                assert!(!is(asks, base) || (base == "main" && asks.starts_with("The release branch")), "another merge, #12 into {base}: {asks}");
            }
        }
        // "The release" is this PR only when it goes to production; into another branch than its own it is another merge.
        assert!(!is("The release is waiting for your merge.", "dev"));
        assert!(!is("#12 is waiting for your merge into main.", "dev"));
        // What it asks names no merge but its own, and the message says it is the release's.
        assert!(!merge_asked(questions::WAITS, "Over to you for the merge now.", 1, "#12 is in dev. Next is dev into main. Over to you for the merge now.", "acme/shop", 12, "dev"));
        assert!(merge_asked(questions::WAITS, "Over to you for the merge now.", 1, "I merged main into dev, then into #12. Over to you for the merge now.", "acme/shop", 12, "dev"));
    }

    /// "… waits for your …" is heard for a merge that no merge card asks, and
    /// for nothing else: a PR's merge has its card, and the rest mostly says
    /// again what was asked before, or stands beside the question itself.
    #[test]
    fn what_waits_for_the_user_is_heard_for_a_release_and_not_said_twice_for_a_pr() {
        for heard in [
            "It waits for your merge of dev into main.",
            "It waits for your merge of dev.",
            "Dev is ready and waits for your merge into main.",
            "The release waits for your go.",
            "The release waits for you.",
            "The next step waits for you: merge main into #12.",
            "Das Release wartet auf dich.",
            "Dev wartet auf deinen Merge nach main.",
        ] {
            assert!(questions::waits_for_user(heard).is_some(), "nobody hears of it: {heard}");
        }
        for not in [
            "PR #12 still waits for your merge and the deploy label.",
            "Release PR #12 is still open and waits for your merge.",
            "The PR into dev waits for your merge.",
            "The PR still waits for your merge and the deploy label, then the dev smoke test.",
            "The dev check waits for your merge, and the fix for the release waits for your look.",
            "Nothing runs before Monday, and step 2 waits for your go.",
            "Some sentences no longer make a card, for example \"#13 waits for your yes\".",
            "Nothing waits for you: the release is out.",
            "Nichts wartet auf dich, dev ist in main gemergt.",
        ] {
            assert_eq!(questions::waits_for_user(not), None, "{not}");
        }
        // The question beside it is what is asked.
        let both = "Step 2 waits for your go. Should I keep the old prices or drop them?";
        assert_eq!(questions::waits_for_user(both), None);
        assert!(questions::turn_question("t1", "web", both, "").is_some_and(|q| q.title.contains("old prices")));
    }

    /// What the brain asks for a turn that may wait goes into the merge card
    /// only when no word of it is more than that merge.
    #[test]
    fn only_a_question_made_of_nothing_but_the_merge_goes_into_its_card() {
        const ONE: &str = "PR #12 is ready: https://github.com/acme/shop/pull/12";
        let is = |asked: &str, message: &str| merge_asked(crate::questions::DOES_WAIT, asked, 1, message, "acme/shop", 12, "main");
        let merges = ["Merge PR #12?", "Merge PR #12 now?", "Shall I merge #12?", "Should it be merged?", "Merge it?", "Can you merge acme/shop#12, please?", "Merge shop#12?", "Merge https://github.com/acme/shop/pull/12?"];
        for m in merges {
            assert!(is(m, ONE), "{m}");
            assert!(!merge_asked(crate::questions::DOES_WAIT, m, 2, ONE, "acme/shop", 12, "main"), "one of two questions: {m}");
            assert!(!is(&format!("{m}…"), ONE), "cut short: {m}");
            // One word more, wherever it stands.
            for more in ["or", "oder", "close", "without", "not", "don't", "after", "once", "approve", "delete", "production", "tonight", "13", "#13", "yourself", "into", "main", "dev"] {
                let words: Vec<&str> = m.split(' ').collect();
                for at in 0..=words.len() {
                    let mut w = words.clone();
                    w.insert(at, more);
                    assert!(!is(&w.join(" "), ONE), "{}", w.join(" "));
                }
            }
        }
        // Between two branches, or into the PR: another merge, though the message names no PR but this one.
        for asked in ["Merge dev into main?", "Can dev be merged into main?", "Should main be merged now?", "Merge main into PR #12?", "Merge main into it now?", "Merge PR #12 into dev, main?"] {
            assert!(!is(asked, ONE), "{asked}");
        }
        // It isn't that PR, or can't be told.
        for (asked, message) in [("Merge it?", "Nothing to do for #12. #13 is ready."), ("Merge it?", "It is ready."), ("Merge #1?", ONE), ("Merge #120?", ONE), ("Merge https://github.com/acme/docs/pull/12?", ONE), ("Approve it?", ONE), ("Now?", ONE), ("", ONE)] {
            assert!(!is(asked, message), "{asked} | {message}");
        }
    }

    #[test]
    fn keys_read_the_same_thing_the_same() {
        assert_eq!(normalise("  Should I   deploy to PRODUCTION?! "), "should i deploy to production");
        assert_eq!(normalise("Merging #1273 into dev."), normalise("merging 1273 -- into: dev"));
        assert_eq!(ask_key(Some("Shop"), "Deploy now?"), ask_key(Some("shop "), "deploy   now"));
        assert_ne!(ask_key(Some("Shop"), "Deploy now?"), ask_key(Some("Docs"), "Deploy now?"), "another space is another decision");
        assert_ne!(ask_key(Some("Shop"), "Deploy now?"), raise_key(Some("Shop"), "Deploy now?"));
        assert_eq!(merge_key(Some("Shop"), "O/App"), "merge:shop:o/app");
        assert!(is_id(&id_of("ask:shop:x", 5)) && !is_id("q2bd2c2bc9b6a") && !is_id("t5") && !is_id("decisions"));
    }

    fn ends(session: &str, message: &str) -> QuestionSet {
        let mut set = questions::text_set(session, session, message, "");
        set.space = Some("Shop".into());
        set.state.decision = crate::daemon::card::Decision::Escalated;
        set
    }

    /// Who is on which card, in the order they came.
    fn seated(b: &Book) -> Vec<(String, Vec<String>)> {
        b.open.iter().map(|d| (d.id.clone(), d.sessions.iter().map(|w| w.address.clone()).collect())).collect()
    }

    /// A card today's tower shares: the first session keeps it, the other
    /// gets its own and is told. A card with one session stays as it is.
    #[test]
    fn a_card_shared_by_an_older_tower_is_parted_once() {
        let (a, b2) = (ends("t1", "The staging database is full. Shall I delete the old backups?"), ends("t2", "The production database is full. Shall I delete the old backups?"));
        let one = ends("t3", "Shall I sort the list by name?");
        let key = asked(&a).unwrap().key;
        let who = |s: &QuestionSet| Who { question_id: Some(s.id.clone()), ..Who::new(&s.session, &s.name) };
        let mut b = Book::default();
        for (id, key, sessions) in [("d000000000001", key.clone(), vec![who(&a), who(&b2)]), ("d000000000002", asked(&one).unwrap().key, vec![who(&one)])] {
            b.open.push(Decision { id: id.into(), key, kind: Kind::Question, space: Some("Shop".into()), sessions, told: true, first_ms: MIN, ..Default::default() });
        }
        let sets = asked_all(&[a.clone(), b2.clone(), one.clone()]);
        let ch = b.sync_questions(&sets, &|_| State::Stopped, 2 * MIN);
        let now = seated(&b);
        assert_eq!((now[0].clone(), now[1].clone()), (("d000000000001".into(), vec!["t1".into()]), ("d000000000002".into(), vec!["t3".into()])));
        assert_eq!((now.len(), &now[2].1, ch.fresh.clone(), b.open[2].told), (3, &vec!["t2".to_string()], vec![now[2].0.clone()], false), "said to the user, as its own");
        assert!(ch.closed.is_empty() && b.open[2].key != key);
        let again = b.clone();
        assert!(b.sync_questions(&sets, &|_| State::Stopped, 3 * MIN).fresh.is_empty());
        assert_eq!(b, again, "once");
    }

    /// What was on a card counts when the same is asked again by the session it was of, within the
    /// hour, and when nobody answered or dismissed it.
    #[test]
    fn only_a_card_nobody_answered_is_left_open() {
        let asks = |session: &str| asked(&ends(session, "Shall I sort the list by name?")).unwrap();
        for (over, left) in [(State::Answered, true), (State::Stopped, true), (State::Dismissed, false)] {
            let mut b = Book::default();
            b.sync_questions(&[asks("t1")], &|_| State::Stopped, MIN);
            assert!(b.left_open(&asks("t1"), MIN).is_none(), "it is up");
            b.sync_questions(&[], &|_| over, 2 * MIN);
            assert_eq!(b.left_open(&asks("t1"), 3 * MIN).is_some(), left, "{over:?}");
            assert!(b.left_open(&asks("t2"), 3 * MIN).is_none(), "another session's");
            assert!(b.left_open(&asks("t1"), 2 * MIN + AGAIN_UNANSWERED_MS).is_none(), "long ago");
            b.closed[0].answer = "Yes, by name.".into();
            assert_eq!(b.left_open(&asks("t1"), 3 * MIN).is_some(), over == State::Stopped, "{over:?}, with an answer");
        }
    }

    /// A card that isn't told again has the answers it had: with others, what is asked again is a new card.
    #[test]
    fn a_card_comes_back_under_its_id_only_with_the_answers_it_had() {
        let asks = |label: &str, sends: &str, id: &str| {
            let rec = crate::questions::Rec { label: label.into(), why: String::new(), choice: json!({ "other": sends }), ..Default::default() };
            let set = QuestionSet { id: id.into(), recommendations: Some(vec![crate::questions::TabRecs { tab: 0, options: vec![rec] }]), ..ends("t1", "Shall I sort the list by name?") };
            asked(&set).unwrap()
        };
        // (Stopped with its session still on it: it went into the PR's merge card.)
        for (over, on_it) in [(State::Answered, false), (State::Stopped, false), (State::Stopped, true)] {
            for (label, sends, same) in [("Sort it", "Sort it.", true), ("Keep it", "Keep it.", false), ("Sort it", "Sort it by date.", false)] {
                let mut b = Book::default();
                let id = b.sync_questions(&[asks("Sort it", "Sort it.", "q1")], &|_| State::Stopped, MIN).fresh[0].clone();
                b.claim_told(&id);
                if on_it {
                    b.close(&id, over, 2 * MIN);
                } else {
                    b.sync_questions(&[], &|_| over, 2 * MIN);
                }
                let again = b.sync_questions(&[asks(label, sends, "q2")], &|_| State::Stopped, 3 * MIN).fresh[0].clone();
                let back = same && (over == State::Answered || on_it);
                assert_eq!((again == id, b.open[0].told), (back, back), "{over:?}, on it: {on_it}, {label}: {sends}");
                assert_eq!((b.open.len(), b.open[0].options[0].label.as_str()), (1, label));
            }
        }
    }

    /// A question that ends on a name with an @: that is no session's address put behind a key.
    #[test]
    fn a_question_that_ends_on_a_name_keeps_its_card() {
        let ask = |session: &str, id: &str| QuestionSet { id: id.into(), ..ends(session, "The menu page is done.\n\nShall I give it to @dana?") };
        let mut b = Book::default();
        let sync = |b: &mut Book, sets: &[QuestionSet], now: u64| b.sync_questions(&asked_all(sets), &|_| State::Stopped, now).fresh.len();
        assert_eq!(sync(&mut b, &[ask("t1", "q1"), ask("t2", "q2")], MIN), 2);
        let was = seated(&b);
        // Each asks it again at the end of its next turn, one after the other: the cards they have.
        assert_eq!(sync(&mut b, &[ask("t1", "q3"), ask("t2", "q2")], 2 * MIN), 0);
        assert_eq!(sync(&mut b, &[ask("t1", "q3"), ask("t2", "q4")], 3 * MIN), 0);
        assert_eq!(seated(&b), was);
        // Over with nobody's answer (it was typed into by the tower), and asked again: the same card comes back.
        b.sync_questions(&asked_all(&[ask("t1", "q3")]), &|_| State::Answered, 4 * MIN);
        sync(&mut b, &[ask("t1", "q3"), ask("t2", "q5")], 5 * MIN);
        assert_eq!(seated(&b), was);
    }

    #[test]
    fn a_session_keeps_its_card_when_its_words_change() {
        let mut b = Book::default();
        let first = ends("t1", "PR #12 is green. Shall I merge it?");
        b.sync_questions(&asked_all(std::slice::from_ref(&first)), &|_| State::Stopped, MIN);
        let card = b.open[0].id.clone();
        // The same message once more, only set another way: its card, nothing new.
        let later = ends("t1", "**PR #12** is green.\n\nShall I merge it?");
        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&later)), &|_| State::Stopped, 2 * MIN);
        assert!(ch.fresh.is_empty() && ch.closed.is_empty() && b.open[0].id == card);
        // Another session on the very same words: a card of its own, and the first one's stays as it is.
        let second = ends("t2", "**PR #12** is green.\n\nShall I merge it?");
        let ch = b.sync_questions(&asked_all(&[later.clone(), second.clone()]), &|_| State::Stopped, 3 * MIN);
        assert_eq!(seated(&b), [(card.clone(), vec!["t1".to_string()]), (ch.fresh[0].clone(), vec!["t2".to_string()])]);
        // The first one is gone: only its card is.
        b.sync_questions(&asked_all(std::slice::from_ref(&second)), &|_| State::Stopped, 4 * MIN);
        assert_eq!(seated(&b), [(ch.fresh[0].clone(), vec!["t2".to_string()])]);
        // It says something new before the same question: a new one to the user, and told.
        let old = b.open[0].id.clone();
        let red = ends("t2", "The order tests of PR #12 fail.\n\nShall I merge it?");
        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&red)), &|_| State::Stopped, 5 * MIN);
        assert!(ch.fresh.len() == 1 && b.open.len() == 1 && b.open[0].id != old && !b.open[0].told);
    }

    /// A raise is a card of its own, however alike it sounds and whoever
    /// raised it: only the very same one, of the same session, is the card it
    /// has. Several sessions are on a card only when it was put for them all.
    #[test]
    fn a_raise_is_its_own_card_and_several_are_on_one_only_as_a_list() {
        for by_tower in [true, false] {
            let raise = |a: &str, detail: &str| Raise { by_tower, space: Some("Shop".into()), who: who(a), why: "delete".into(), text: "Delete the old backups?".into(), detail: detail.into(), options: vec![] };
            let to = |b: &Book, id: &str| match act(b.find(id).unwrap(), &json!({ "other": "yes" }), true).unwrap() {
                Act::Send { to, .. } => to.into_iter().map(|w| w.address).collect::<Vec<_>>(),
                other => panic!("{other:?}"),
            };
            let mut b = Book::default();
            let staging = b.raise(raise("t1", "The 40 GB on the staging database."), MIN);
            // Of another session: its own card, word for word the same though it is.
            for (n, a) in ["t2", "t3"].into_iter().enumerate() {
                let same = b.raise(raise(a, "The 40 GB on the staging database."), 2 * MIN);
                assert!(same.fresh && b.open.len() == n + 2);
                assert_eq!((to(&b, &same.id), to(&b, &staging.id)), (vec![a.to_string()], vec!["t1".to_string()]));
            }
            // Its own once more: that card. With anything else in it: another one, and the first stays as it was read.
            let again = b.raise(raise("t1", "The 40 GB on the staging database."), 3 * MIN);
            assert_eq!((again.id.as_str(), again.fresh, again.count), (staging.id.as_str(), false, 2));
            let was = b.find(&staging.id).unwrap().clone();
            for (n, other) in [
                raise("t1", "The 40 GB on the production database."),
                raise("t1", ""),
                Raise { text: "Delete the old backups now?".into(), ..raise("t1", "The 40 GB on the staging database.") },
                Raise { options: vec![Opt { label: "Yes".into(), ..Default::default() }], ..raise("t1", "The 40 GB on the staging database.") },
                Raise { options: vec![Opt { label: "Yes".into(), text: "Delete them everywhere.".into(), ..Default::default() }], ..raise("t1", "The 40 GB on the staging database.") },
                Raise { who: None, ..raise("", "The 40 GB on the staging database.") },
                Raise { who: None, ..raise("", "") },
            ]
            .into_iter()
            .enumerate()
            {
                let own = b.raise(other.clone(), 4 * MIN);
                assert!(own.fresh && !own.folded && b.open.len() == n + 4, "{other:?}");
                assert_eq!(b.raise(other.clone(), 5 * MIN).id, own.id, "again: its own card {other:?}");
                assert_eq!(b.find(&staging.id).unwrap(), &was);
            }
            let mut keys: Vec<&str> = b.open.iter().map(|d| d.key.as_str()).collect();
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), b.open.len(), "no key twice");
            // Put to the user for two at once: one card, and both hear the answer. One of them alone is another matter.
            let both = |b: &mut Book| b.raise_for(raise("t4", "The 40 GB on the test database."), vec![Who::new("t5", "api"), Who::new("t4", "web")], 6 * MIN);
            let two = both(&mut b);
            assert_eq!((two.fresh, to(&b, &two.id)), (true, vec!["t4".to_string(), "t5".to_string()]));
            assert_eq!((both(&mut b).id, b.raise(raise("t5", "The 40 GB on the test database."), 7 * MIN).fresh), (two.id, true));
        }
    }

    #[test]
    fn three_sessions_asking_the_same_thing_are_three_decisions() {
        let ask = "Still waiting on you: merging #1273 into dev.";
        let sets = vec![waits("t1", "web", "Shop", ask), waits("t2", "api", "Shop", ask), waits("t3", "sdk", "Shop", ask), waits("t9", "docs", "Docs", ask)];
        let mut b = Book::default();
        // They come in one after the other, as their turns end.
        let first = b.sync_questions(&asked_all(&sets[..1]), &|_| State::Stopped, 10 * MIN);
        assert_eq!(first.fresh.len(), 1, "the first one opens it");
        let more = b.sync_questions(&asked_all(&sets), &|_| State::Stopped, 11 * MIN);
        assert!(more.fresh.len() == 3 && more.closed.is_empty() && b.open[0].id == first.fresh[0]);
        for (d, set) in b.open.iter().zip(&sets) {
            assert_eq!((d.kind, d.waiting(), d.count, d.sessions.len()), (Kind::Question, 1, 1, 1));
            assert_eq!((d.title.as_str(), d.why.as_str(), d.space.as_deref(), d.question_id.as_deref()), (ask, questions::WAITS, set.space.as_deref(), Some(set.id.as_str())));
        }
        let keys: std::collections::BTreeSet<&str> = b.open.iter().map(|d| d.key.as_str()).collect();
        assert_eq!(keys.len(), 4, "each its own key");
        // The same round again changes nothing.
        let again = b.clone();
        assert!(b.sync_questions(&asked_all(&sets), &|_| State::Stopped, 12 * MIN).fresh.is_empty());
        assert_eq!(b, again);
    }

    #[test]
    fn a_questions_decision_carries_the_towers_pick_and_closes_with_its_sets() {
        let mut set = questions::text_set("t5", "web", "Deploy to production now, or wait for Monday?", "release the tickets change");
        set.space = Some("Shop".into());
        set.recommendations = Some(vec![questions::TabRecs {
            tab: 0,
            options: vec![
                questions::Rec {
                    label: "Wait for Monday".into(),
                    why: "nobody is on call tonight".into(),
                    choice: json!({ "other": "Wait for Monday." }),
                    ..Default::default()
                },
                questions::Rec { label: "Deploy now".into(), why: "the checks pass".into(), choice: json!({ "other": "Deploy now." }), ..Default::default() },
            ],
        }]);
        // Not the user's yet: the brain hasn't said.
        assert!(asked(&set).is_none());
        set.state.decision = crate::daemon::card::Decision::Escalated;
        set.reason = "it deploys to production".into();
        let mut b = Book::default();
        b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, MIN);
        let d = b.open[0].clone();
        assert_eq!(
            (d.pick().map(|o| o.label.as_str()), d.options.len(), d.why.as_str()),
            (Some("Wait for Monday"), 2, "it deploys to production")
        );
        assert_eq!(d.view(false)["options"][0], json!({ "label": "Wait for Monday", "why": "nobody is on call tonight", "pick": true }));
        assert_eq!(d.view(false)["pick"], "Wait for Monday");
        // By its number, in words, or with the answers a question set takes.
        let sets = vec![("t5".to_string(), set.id.clone())];
        assert_eq!(
            act(&d, &json!({ "choice": 1 }), true).unwrap(),
            Act::Questions { sets: sets.clone(), answers: json!([{ "tab": 0, "choice": { "other": "Deploy now." } }]), submit: true }
        );
        assert_eq!(
            act(&d, &json!({ "other": " Friday " }), true).unwrap(),
            Act::Questions { sets: sets.clone(), answers: json!([{ "tab": 0, "choice": { "other": "Friday" } }]), submit: true }
        );
        let own = json!([{ "tab": 0, "choice": { "other": "x" } }]);
        assert_eq!(
            act(&d, &json!({ "answers": own, "submit": false }), true).unwrap(),
            Act::Questions { sets, answers: own, submit: false }
        );
        assert!(act(&d, &json!({ "choice": 7 }), true).is_err() && act(&d, &json!({}), true).is_err());
        // Its reply waits for the session to stop: answering. Then the set closes, answered.
        set.state.phase = crate::daemon::card::Phase::Queued;
        b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, 2 * MIN);
        assert_eq!(b.open[0].state, State::Answering);
        let ch = b.sync_questions(&[], &|id| if id == set.id { State::Answered } else { State::Stopped }, 3 * MIN);
        assert_eq!((ch.closed.len(), ch.closed[0].state, ch.closed[0].closed_ms), (1, State::Answered, Some(3 * MIN)));
        assert!(b.open.is_empty());
        assert_eq!(b.find(&d.id).map(|d| d.state), Some(State::Answered), "a late answer hears how it ended");
        // Asked again later: another decision, with its own id.
        set.state.phase = crate::daemon::card::Phase::Open;
        let again = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, 9 * MIN);
        assert!(again.fresh.len() == 1 && again.fresh[0] != d.id);
    }

    #[test]
    fn a_menu_is_a_permission_and_another_command_is_another_decision() {
        let menu = |session: &str, cmd: &str| {
            let tab = questions::Tab {
                title: "Permission".into(),
                question: "Do you want to proceed?".into(),
                options: vec![
                    questions::Opt { label: "Yes".into(), key: "1".into(), ..Default::default() },
                    questions::Opt { label: "No".into(), description: "tell it what to do instead".into(), key: "2".into() },
                ],
                ..Default::default()
            };
            let mut set = QuestionSet {
                id: format!("q{session}{}", cmd.len()),
                session: session.into(),
                name: session.into(),
                kind: "claude-permission".into(),
                title: "Allow Bash: git push?".into(),
                detail: cmd.into(),
                tabs: vec![tab],
                ..Default::default()
            };
            set.state.decision = crate::daemon::card::Decision::Escalated;
            set
        };
        let a = asked(&menu("t1", "git push origin main")).unwrap();
        assert_eq!((a.kind, a.title.as_str()), (Kind::Permission, "Allow Bash: git push?"));
        // No recommendation came: the menu's own options, with no pick.
        assert_eq!(a.options.iter().map(|o| (o.label.as_str(), o.pick)).collect::<Vec<_>>(), [("Yes", false), ("No", false)]);
        assert_eq!(a.options[1].answers, json!([{ "tab": 0, "choice": 1 }]));
        assert_eq!(a.key, asked(&menu("t2", "git push origin main")).unwrap().key, "the same command in another session");
        assert_ne!(a.key, asked(&menu("t2", "git push --force origin main")).unwrap().key, "another command");
    }

    /// A decision carries what it is about to read before deciding: the
    /// command a permission would run, the plan, the message that asks (its
    /// end), `tower raise --detail`; cut to about 600 characters. A merge has none.
    #[test]
    fn a_decision_carries_its_detail_cut_short() {
        let mut perm = QuestionSet {
            id: "qperm1".into(),
            session: "t1".into(),
            name: "web".into(),
            kind: "claude-permission".into(),
            title: "Allow Bash?".into(),
            detail: "  $ rm -rf build && npm run deploy -- --prod  ".into(),
            tabs: vec![questions::Tab { title: "Permission".into(), question: "Do you want to proceed?".into(), ..Default::default() }],
            ..Default::default()
        };
        perm.state.decision = crate::daemon::card::Decision::Escalated;
        let mut b = Book::default();
        b.sync_questions(&asked_all(&[perm.clone()]), &|_| State::Stopped, MIN);
        let d = &b.open[0];
        assert_eq!(d.detail, "$ rm -rf build && npm run deploy -- --prod", "the command it would run");
        assert_eq!(d.view(false)["detail"], "$ rm -rf build && npm run deploy -- --prod");
        // A plan longer than a card holds: its start, cut with an ellipsis.
        let plan = format!("Plan: {}", "move the billing page to the new router. ".repeat(40));
        let mut p = QuestionSet { id: "qplan1".into(), session: "t2".into(), kind: "claude-plan".into(), title: "Approve the plan?".into(), detail: plan.clone(), ..perm.clone() };
        p.tabs[0].title = "Plan".into();
        let a = asked(&p).unwrap();
        assert!(a.detail.starts_with("Plan: move the billing page") && a.detail.ends_with('…'), "{}", a.detail);
        assert!(a.detail.chars().count() <= DETAIL, "{}", a.detail.chars().count());
        // A message that asks at its end: its end is kept.
        let long = format!("{} Want me to open the PR, or wait?", "I changed the login form and its tests. ".repeat(60));
        let text = crate::questions::text_set("t3", "api", &long, "");
        let a = Asked { ..asked(&QuestionSet { state: perm.state.clone(), ..text }).unwrap() };
        assert!(a.detail.starts_with('…') && a.detail.ends_with("Want me to open the PR, or wait?"), "{}", a.detail);
        assert!(a.detail.chars().count() <= DETAIL);
        // Raised with a detail; raised again with another, or with none: a card of its own each, and none of them changes.
        let mut b = Book::default();
        let r = Raise { by_tower: true, space: Some("Shop".into()), who: None, why: "deploy".into(), text: "Deploy the tickets change?".into(), detail: "x".repeat(900), options: vec![] };
        let id = b.raise(r.clone(), MIN).id;
        let d = b.find(&id).unwrap();
        assert_eq!((d.detail.chars().count(), d.detail.ends_with('…')), (DETAIL, true));
        let was = d.detail.clone();
        let id2 = b.raise(Raise { detail: "kubectl rollout restart deploy/tickets".into(), ..r.clone() }, 2 * MIN).id;
        let id3 = b.raise(Raise { detail: String::new(), ..r }, 3 * MIN).id;
        assert_eq!([&id, &id2, &id3].map(|i| b.find(i).unwrap().detail.clone()), [was, "kubectl rollout restart deploy/tickets".into(), String::new()]);
        let id = id2;
        // A merge says it with its PRs.
        let ch = b.sync_merges(&[pr(12, "dev", "t1", "Shop", "passing")], 4 * MIN);
        let m = b.find(&ch.fresh[0]).unwrap();
        assert_eq!((m.kind, m.view(false)["detail"].as_str()), (Kind::Merge, Some("")));
        // Kept across a restart.
        let back: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(back.find(&id).unwrap().detail, "kubectl rollout restart deploy/tickets");
    }

    /// A merge card is built again from its PR each time the PRs are read:
    /// its CI fixed, the same card (the phone reads it) offers the merge
    /// with no "Merge anyway"; failing once more, it asks for that again.
    #[test]
    fn a_merge_cards_options_follow_its_prs_checks() {
        let mut b = Book::default();
        let mut failing = pr(1621, "dev", "t1t0", "support", "failing");
        failing.checks.failing = vec!["Unit tests and migrations".into()];
        let id = b.sync_merges(std::slice::from_ref(&failing), MIN).fresh[0].clone();
        let v = b.find(&id).unwrap().view(false);
        assert!(v["prs"][0]["merge"]["needs_override"].as_str().is_some_and(|w| w.contains("Unit tests and migrations")), "{v}");
        assert_eq!((v["title"].as_str(), v["options"][0]["pick"].as_bool()), (Some("Not ready to merge: PR #1621 into dev (o/app)"), Some(false)));
        let mut fixed = pr(1621, "dev", "t1t0", "support", "passing");
        fixed.head_sha = "d8dcb591".into();
        let ch = b.sync_merges(&[fixed], 2 * MIN);
        assert!(ch.fresh.is_empty(), "the same card");
        let v = b.find(&id).unwrap().view(false);
        assert!(v["prs"][0]["merge"]["needs_override"].is_null(), "{v}");
        assert_eq!(v["prs"][0]["checks"], "pass");
        assert_eq!((v["title"].as_str(), v["options"][0]["label"].as_str(), v["options"][0]["pick"].as_bool()), (Some("Merge PR #1621 into dev (o/app)"), Some("Merge PR #1621 into dev"), Some(true)));
        b.sync_merges(&[failing], 3 * MIN);
        let v = b.find(&id).unwrap().view(false);
        assert!(v["prs"][0]["merge"]["needs_override"].is_string() && v["options"][0]["pick"] == false, "{v}");
    }

    #[test]
    fn the_same_dialog_read_again_keeps_its_decision() {
        let mut old = waits("t1", "web", "Shop", "Please review the plan.");
        old.id = "qold".into();
        let mut b = Book::default();
        b.sync_questions(&asked_all(std::slice::from_ref(&old)), &|_| State::Stopped, MIN);
        let id = b.open[0].id.clone();
        b.claim_told(&id);
        let mut new = waits("t1", "web", "Shop", "Please review the plan and the migration.");
        new.id = "qnew".into();
        new.replaces = Some("qold".into());
        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&new)), &|_| State::Stopped, 2 * MIN);
        assert!(ch.fresh.is_empty() && ch.closed.is_empty(), "nothing opens, nothing closes");
        let d = &b.open[0];
        assert_eq!(
            (d.id.as_str(), d.question_id.as_deref(), d.title.as_str(), d.told, d.count),
            (id.as_str(), Some("qnew"), "Please review the plan and the migration.", true, 1)
        );
    }

    /// A dialog read again beside others on its card gets one of its own:
    /// told, when the user was told of the one they shared. One that had no
    /// card yet is new to them.
    #[test]
    fn a_dialog_read_again_is_told_only_when_its_card_was() {
        let was = |t: &str, id: &str| QuestionSet { id: id.into(), ..waits(t, "web", "Shop", "Please review the plan.") };
        let now = QuestionSet { id: "qnew".into(), replaces: Some("qold".into()), ..waits("t1", "web", "Shop", "Please review the plan and the migration.") };
        for told in [true, false] {
            let mut b = Book::default();
            b.sync_questions(&asked_all(&[was("t1", "qold")]), &|_| State::Stopped, MIN);
            b.open[0].sessions.push(Who { question_id: Some("qtwo".into()), ..Who::new("t2", "api") });
            b.open[0].told = told;
            let ch = b.sync_questions(&asked_all(&[now.clone(), was("t2", "qtwo")]), &|_| State::Stopped, 2 * MIN);
            assert_eq!(ch.fresh.len(), 1);
            assert_eq!(b.find(&ch.fresh[0]).map(|d| d.told), Some(told));
        }
        let mut b = Book::default();
        let ch = b.sync_questions(&asked_all(&[now]), &|_| State::Stopped, MIN);
        assert_eq!(b.find(&ch.fresh[0]).map(|d| d.told), Some(false), "nobody heard of the first reading");
    }

    #[test]
    fn the_same_line_raised_three_times_is_one_decision() {
        let mut b = Book::default();
        let raise = |a: &str, text: &str| Raise {
            by_tower: true,
            detail: "The two new columns, on for everybody.".into(),
            space: Some("Shop".into()),
            who: who(a),
            why: "deploy".into(),
            text: text.into(),
            options: vec![],
        };
        let first = b.raise(raise("t1", "Deploy the tickets change to production?"), MIN);
        assert!(first.fresh && !first.folded);
        let second = b.raise(raise("t1", "Deploy the tickets change to production?"), 2 * MIN);
        let third = b.raise(raise("t1", " Deploy the tickets change to production? "), 3 * MIN);
        assert_eq!((second.id.as_str(), second.fresh, third.fresh, third.count, third.waiting), (first.id.as_str(), false, false, 3, 1));
        assert_eq!(b.open.len(), 1);
        let d = &b.open[0];
        assert_eq!((d.kind, d.first_ms, d.last_ms, d.why.as_str()), (Kind::Raised, MIN, 3 * MIN, "deploy"));
        assert_eq!(said("s-t1", &d.title, None), "s-t1 needs you: Deploy the tickets change to production?");
        // Another line is another decision; with options it is a choice, the first one the pick.
        let options = options_from(&json!([{ "label": "Keep the old schema", "why": "no migration" }, "Migrate now"])).unwrap();
        let c = b.raise(Raise { detail: String::new(), options, ..raise("t1", "Which schema for tickets") }, 5 * MIN);
        assert!(c.fresh);
        let d = b.find(&c.id).unwrap();
        assert_eq!((d.kind, d.pick().map(|o| o.label.as_str())), (Kind::Choice, Some("Keep the old schema")));
        assert_eq!(
            said("s-t1", &d.title, d.pick().map(|o| o.label.as_str())),
            "s-t1 needs you: Which schema for tickets. I'd say: Keep the old schema"
        );
        assert_eq!(said("", "Deploy now?", Some("Wait.")), "Deploy now? I'd say: Wait", "about no session it can name");
        assert!(options_from(&json!([{ "why": "no label" }])).is_err() && options_from(&json!({})).is_err());
    }

    #[test]
    fn a_raised_decision_is_answered_with_words_for_its_sessions() {
        let mut b = Book::default();
        let options =
            options_from(&json!([{ "label": "Wait for Monday." }, { "label": "Deploy now", "text": "Deploy the tickets change now." }]))
                .unwrap();
        let raise = Raise { by_tower: true, detail: "The two new columns.".into(), space: None, who: who("t1"), why: "deploy".into(), text: "Deploy the tickets change?".into(), options: options.clone() };
        let r = b.raise_for(raise, vec![Who::new("t2", "s-t2")], MIN);
        // One of them works on something else meanwhile: the other is who waits.
        assert!(b.session_waits("t2", false) && !b.session_waits("t2", false));
        let d = b.find(&r.id).unwrap().clone();
        assert_eq!(d.waiting(), 1);
        let to = vec![Who::new("t1", "s-t1")];
        assert_eq!(
            act(&d, &json!({ "choice": 0 }), true).unwrap(),
            Act::Send {
                to: to.clone(),
                text: "About \"Deploy the tickets change?\": the user decided: Wait for Monday.".into(),
                label: "Wait for Monday".into()
            }
        );
        assert_eq!(
            act(&d, &json!({ "choice": 1 }), true).unwrap(),
            Act::Send { to: to.clone(), text: "Deploy the tickets change now.".into(), label: "Deploy now".into() }
        );
        assert_eq!(
            act(&d, &json!({ "other": "Friday morning" }), true).unwrap(),
            Act::Send {
                to,
                text: "About \"Deploy the tickets change?\": the user says: Friday morning".into(),
                label: "Friday morning".into()
            }
        );
        assert!(act(&d, &json!({}), true).is_err() && act(&d, &json!({ "choice": 2 }), true).is_err());
        // Nobody waits: it goes to all of them.
        b.session_waits("t1", false);
        assert!(matches!(act(b.find(&r.id).unwrap(), &json!({ "choice": 0 }), true).unwrap(), Act::Send { to, .. } if to.len() == 2));
    }

    #[test]
    fn a_stuck_review_is_answered_to_its_owner_and_its_reviewer_alike() {
        let mut b = Book::default();
        let r = crate::reviews::Review { key: "acme/shop#12".into(), repo: "acme/shop".into(), number: 12, owner: "t1".into(), reviewer: "t2".into(), rounds: 3, critical: 1, line: "totals lose cents".into(), ..Default::default() };
        let (title, detail, options) = crate::reviews::stuck_decision(&r);
        let first = b.raise_for(Raise { by_tower: true, space: Some("shop".into()), who: who("t1"), why: "review".into(), text: title, detail, options }, vec![Who::new("t2", "s-t2")], MIN);
        assert_eq!((first.fresh, b.open.len()), (true, 1), "one decision about both");
        let d = b.find(&first.id).unwrap().clone();
        assert_eq!((d.kind, d.pick().is_none(), d.sessions.len()), (Kind::Choice, true, 2));
        // The owner works on something meanwhile: the user's word still goes to both.
        b.session_waits("t1", false);
        match act(b.find(&first.id).unwrap(), &json!({ "choice": 1 }), true).unwrap() {
            Act::Send { to, text, label } => {
                assert_eq!(to.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
                assert_eq!(label, "Side with the reviewer");
                assert!(text.starts_with("About the review of PR #12 (acme/shop): the user sides with the reviewer."), "{text}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_merge_decision_carries_each_prs_review_score() {
        let mut b = Book::default();
        let ev = |files: &[&str]| crate::prscore::Evidence { title: "x".into(), files: files.iter().map(|f| f.to_string()).collect(), ..Default::default() };
        let migration = Pr { score: Some(crate::prscore::score(&ev(&["db/migrations/0042_orders.sql"]))), ..pr(88, "dev", "t1", "Shop", "passing") };
        let ui = Pr { score: Some(crate::prscore::score(&ev(&["src/Cart.tsx"]))), ..pr(89, "dev", "t2", "Shop", "passing") };
        let id = b.sync_merges(&[migration, ui], MIN).fresh[0].clone();
        let d = b.find(&id).unwrap();
        let v = d.view(false);
        assert_eq!(v["prs"][0]["score"]["needs_review"], true);
        assert_eq!(v["prs"][0]["score"]["line"], "Needs review: a database migration (db/migrations/0042_orders.sql)");
        assert_eq!(v["prs"][1]["score"]["needs_review"], false);
        // The tower doesn't pick a PR a person must read; its option says why.
        assert!(d.pick().is_none(), "{:?}", d.options);
        assert_eq!(d.options[0].why, "checks passing; Needs review: a database migration (db/migrations/0042_orders.sql)");
        assert_eq!(d.options[1].why, "checks passing");
    }

    /// "Wait for the ingest filters, then we go for prod": the merge card
    /// stays, on hold, until its PR changes, what it waits for merges, or
    /// it is let go; held, nothing about it counts as an update but that.
    #[test]
    fn a_held_decision_comes_back_when_it_is_updated() {
        let mut b = Book::default();
        let release = |checks: &str, sha: &str| Pr { head_sha: sha.into(), ..pr(830, "main", "t1", "isa", checks) };
        let id = b.sync_merges(&[release("failing", "aaa")], MIN).fresh[0].clone();
        let d = b.hold(&id, "wait for the ingest   filters then we go for prod", "tower-isa", 2 * MIN).unwrap();
        let h = d.hold.as_ref().unwrap();
        assert_eq!((h.reason.as_str(), h.by.as_str(), h.since_ms, h.until_prs.len()), ("wait for the ingest filters then we go for prod", "tower-isa", 2 * MIN, 0));
        assert!(d.held() && d.state == State::Open, "still open: answered, merged or dismissed as any other");
        let v = d.view(false);
        assert_eq!((v["hold"]["reason"].as_str(), v["back"].is_null()), (Some("wait for the ingest filters then we go for prod"), true));
        // Seen again as it was (a review or score moving is no update): still on hold.
        let mut same = release("failing", "aaa");
        same.review = Some(Default::default());
        b.sync_merges(&[same], 3 * MIN);
        assert!(b.wake(3 * MIN).is_empty() && b.find(&id).unwrap().held());
        // Its checks change: it comes back, why said, told once more.
        b.sync_merges(&[release("passing", "aaa")], 4 * MIN);
        assert_eq!(b.wake(4 * MIN), [(id.clone(), "PR #830's checks pass now".to_string())]);
        let d = b.find(&id).unwrap();
        assert!(!d.held() && !d.told && d.back.as_ref().is_some_and(|x| x.why == "PR #830's checks pass now" && x.at_ms == 4 * MIN));
        assert_eq!(std::mem::take(&mut b.came_back), [(id.clone(), "PR #830's checks pass now".to_string())]);
        // Held again: new commits bring it back.
        b.hold(&id, "", "mac", 5 * MIN).unwrap();
        assert!(b.find(&id).unwrap().back.is_none(), "held again: the old \"back\" is gone");
        b.sync_merges(&[release("passing", "bbb")], 6 * MIN);
        assert_eq!(b.wake(6 * MIN), [(id.clone(), "PR #830 has new commits".to_string())]);
        // Held until a PR its words name: that PR merging brings it back (another one doesn't).
        let d = b.hold(&id, "wait for #829 to land", "mac", 7 * MIN).unwrap();
        assert_eq!(d.hold.as_ref().unwrap().until_prs, ["o/app#829"]);
        let ingest = |state: &str, n: u64| Pr { state: state.into(), waiting: false, ..pr(n, "dev", "t2", "isa", "passing") };
        b.sync_merges(&[release("passing", "bbb"), ingest("merged", 828), ingest("open", 829)], 8 * MIN);
        assert!(b.find(&id).unwrap().held(), "another PR merged; #829 is still open");
        b.came_back.clear();
        b.sync_merges(&[release("passing", "bbb"), ingest("merged", 829)], 9 * MIN);
        assert_eq!(b.came_back, [(id.clone(), "PR #829 merged, which it waited for".to_string())]);
        assert!(!b.find(&id).unwrap().held());
        // Its own PR named in its words isn't something it waits for.
        assert!(b.hold(&id, "until #830's checks pass", "mac", 10 * MIN).unwrap().hold.unwrap().until_prs.is_empty());
        // Let go by the user; then there is no hold to let go of.
        assert_eq!(b.unhold(&id, "you let it go from hold", 11 * MIN).unwrap().back.unwrap().why, "you let it go from hold");
        assert!(b.unhold(&id, "x", 12 * MIN).unwrap_err().to_string().contains("isn't on hold"));
        // A raise held, raised again (its session posted something new about it): back.
        let r = b.raise(Raise { space: Some("isa".into()), who: who("t3"), why: "design".into(), text: "Tabs or a sidebar?".into(), ..Default::default() }, 13 * MIN);
        b.hold(&r.id, "after the demo", "mac", 14 * MIN).unwrap();
        b.raise(Raise { space: Some("isa".into()), who: who("t3"), why: "design".into(), text: "Tabs or a sidebar?".into(), ..Default::default() }, 15 * MIN);
        assert_eq!(b.wake(15 * MIN), [(r.id.clone(), "it came up again".to_string())]);
        // A blocked session seen again on the same screen is no update; another screen is.
        let blocked = b.blocked(Some("isa".into()), Who::new("t4", "api"), "Asks to use Frobnicate", 16 * MIN).id;
        b.hold(&blocked, "", "mac", 16 * MIN).unwrap();
        b.blocked(Some("isa".into()), Who::new("t4", "api"), "Asks to use Frobnicate", 17 * MIN);
        assert!(b.wake(17 * MIN).is_empty());
        b.blocked(Some("isa".into()), Who::new("t4", "api"), "Asks to delete the cache", 18 * MIN);
        assert_eq!(b.wake(18 * MIN), [(blocked, "what it asks changed".to_string())]);
        // Only an open one is held.
        b.dismiss(&r.id, 16 * MIN).unwrap();
        assert!(b.hold(&r.id, "", "mac", 17 * MIN).unwrap_err().to_string().contains("is dismissed already"));
        assert!(b.hold("d000000000000", "", "mac", 17 * MIN).unwrap_err().to_string().contains("no decision"));
    }

    /// 14 Nov: eyzflow's card in sooner-chatbot-answers listed #840 and
    /// #841, drafts, beside #839 and #842. A draft, or a PR still under
    /// review, waits for nobody: it is in no merge decision (nor its count)
    /// until it is ready, then comes in, dev before main. One that can't go
    /// with the others (checks fail) is on the card, said to be left out.
    #[test]
    fn a_merge_decision_takes_its_prs_once_they_are_ready() {
        let mut b = Book::default();
        let draft = |n| Pr { draft: true, ..pr(n, "dev", "t1", "Sooner", "pending") };
        let reviewing = |n, base| Pr { review: Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() }), ..pr(n, base, "t1", "Sooner", "passing") };
        let mut prs = vec![pr(839, "dev", "t1", "Sooner", "passing"), draft(840), draft(841), reviewing(842, "dev"), reviewing(830, "main")];
        let id = b.sync_merges(&prs, 5 * MIN).fresh[0].clone();
        let d = b.find(&id).unwrap();
        assert_eq!(d.prs.iter().map(|p| p.number).collect::<Vec<_>>(), [839], "drafts and PRs under review aren't the user's yet");
        assert_eq!(d.title, "Merge PR #839 into dev (o/app)");
        // Only drafts: no decision at all.
        assert!(Book::default().sync_merges(&[draft(840), draft(841)], 5 * MIN).fresh.is_empty());
        // #842's review agreed, #841 marked ready, #830 (into main) agreed: in, dev before main.
        prs[3].review.as_mut().unwrap().status = "agreed".into();
        prs[2].draft = false;
        prs[4].review.as_mut().unwrap().status = "agreed".into();
        let ch = b.sync_merges(&prs, 6 * MIN);
        assert!(ch.fresh.is_empty(), "the same card, more on it");
        let d = b.find(&id).unwrap();
        assert_eq!(d.prs.iter().map(|p| p.number).collect::<Vec<_>>(), [839, 841, 842, 830]);
        assert_eq!(d.title, "Merge PR #839 into dev, then PR #841 into dev, then PR #842 into dev, then PR #830 into main (o/app)");
        // Checks that fail: on the card, but not in its merge, and said so.
        prs[2].checks.state = "failing".into();
        b.sync_merges(&prs, 7 * MIN);
        let d = b.find(&id).unwrap();
        assert_eq!(d.title, "Merge PR #839 into dev, then PR #842 into dev, then PR #830 into main (o/app)");
        assert_eq!(
            d.options.iter().map(|o| (o.label.as_str(), o.pick)).collect::<Vec<_>>(),
            [("Merge PR #839 into dev", true), ("#841 isn't in this merge: its checks fail", false), ("Merge PR #842 into dev", false), ("Merge PR #830 into main", false)]
        );
        // The first in order failing: the pick is the first that merges.
        let mut b = Book::default();
        let id = b.sync_merges(&[pr(838, "dev", "t1", "Sooner", "failing"), pr(839, "dev", "t1", "Sooner", "passing")], 5 * MIN).fresh[0].clone();
        assert_eq!(b.find(&id).unwrap().pick().map(|o| o.label.as_str()), Some("Merge PR #839 into dev"));
        // None can merge: named as not ready.
        let mut b = Book::default();
        let id = b.sync_merges(&[pr(840, "dev", "t1", "Sooner", "failing")], 5 * MIN).fresh[0].clone();
        assert_eq!(b.find(&id).unwrap().title, "Not ready to merge: PR #840 into dev (o/app)");
    }

    /// The card's PRs carry their description and its summary (for the Mac's card and the phone's).
    #[test]
    fn a_merge_decisions_prs_carry_what_they_do() {
        let mut b = Book::default();
        let body = "Adds the Knowledge gaps column.";
        let described = Pr {
            body: Some(body.into()),
            described: Some(crate::describe::Described { summary: "Support staff see open gaps.".into(), of: crate::describe::hash(body) }),
            ..pr(839, "dev", "t1", "Sooner", "passing")
        };
        let stale = Pr { body: Some("Edited.".into()), ..described.clone() };
        let empty = Pr { body: Some(String::new()), asked_body: true, ..pr(842, "dev", "t1", "Sooner", "passing") };
        let id = b.sync_merges(&[described, Pr { number: 840, ..stale }, empty], 5 * MIN).fresh[0].clone();
        let v = b.find(&id).unwrap().view(false);
        assert_eq!((v["prs"][0]["body"].as_str(), v["prs"][0]["summary"].as_str()), (Some(body), Some("Support staff see open gaps.")));
        assert_eq!(v["prs"][1]["summary"], serde_json::Value::Null, "a summary of an older text isn't passed on");
        assert_eq!((v["prs"][2]["body"].as_str(), v["prs"][2]["asked_body"].as_bool()), (Some(""), Some(true)));
    }

    /// "Merge all" had its session repair the last PR, and its reviewer reads the repair: the card the user
    /// pressed stays, is the same one after, and no card comes of it for one that had none.
    #[test]
    fn a_pr_a_running_chain_still_has_to_merge_stays_on_its_card() {
        let at = |head: &str, status: &str, sha: &str| Pr { head_sha: head.into(), review: Some(crate::reviews::Brief { status: status.into(), sha: sha.into(), ..Default::default() }), ..pr(7, "dev", "t1", "Shop", "passing") };
        for held in [true, false] {
            let mut b = Book::default();
            let first = b.sync_merges(&[at("a1", "agreed", "a1")], MIN).fresh[0].clone();
            b.in_chain = if held { vec!["o/app#7".into()] } else { vec![] };
            let closed = b.sync_merges(&[at("a2", "reviewing", "a1")], 2 * MIN).closed.len();
            let fresh = b.sync_merges(&[at("a2", "agreed", "a2")], 22 * MIN).fresh;
            assert_eq!((closed, fresh.len(), b.open[0].id == first), if held { (0, 0, true) } else { (1, 1, false) });
        }
        let mut b = Book { in_chain: vec!["o/app#7".into()], ..Default::default() };
        assert!(b.sync_merges(&[at("a2", "reviewing", "a1")], MIN).fresh.is_empty());
        // Merged: over, as ever.
        b.in_chain = vec![];
        b.sync_merges(&[at("a1", "agreed", "a1")], 2 * MIN);
        b.in_chain = vec!["o/app#7".into()];
        assert_eq!(b.sync_merges(&[Pr { state: "merged".into(), ..at("a1", "agreed", "a1") }], 3 * MIN).closed.len(), 1);
    }

    #[test]
    fn a_repos_waiting_prs_are_one_merge_decision_in_order() {
        let mut b = Book::default();
        let mut prs = vec![pr(89, "main", "t1", "Shop", "pending")];
        let first = b.sync_merges(&prs, 5 * MIN);
        assert_eq!(first.fresh.len(), 1);
        // Another session's PR of the same repo, into dev: the same decision, dev first.
        prs.push(pr(88, "dev", "t2", "Shop", "passing"));
        // A third session's, and one in another repo and one in another space: their own.
        prs.push(pr(90, "dev", "t3", "Shop", "failing"));
        prs.push(Pr { repo: "o/sdk".into(), ..pr(7, "main", "t4", "Shop", "passing") });
        prs.push(pr(91, "dev", "t5", "Docs", "passing"));
        // One nobody waits on, and one that is merged: not the user's to merge now.
        prs.push(Pr { waiting: false, ..pr(92, "dev", "t1", "Shop", "passing") });
        prs.push(Pr { state: "merged".into(), ..pr(93, "dev", "t1", "Shop", "passing") });
        let more = b.sync_merges(&prs, 6 * MIN);
        assert_eq!(more.fresh.len(), 2, "the other repo, the other space");
        assert_eq!(b.open.len(), 3);
        let d = b.find(&first.fresh[0]).unwrap();
        assert_eq!((d.kind, d.key.as_str(), d.why.as_str(), d.first_ms), (Kind::Merge, "merge:shop:o/app", "merge", 1_000));
        assert_eq!(
            d.prs.iter().map(|p| (p.number, p.base.as_str(), p.checks.as_str())).collect::<Vec<_>>(),
            [(88, "dev", "pass"), (90, "dev", "fail"), (89, "main", "pending")]
        );
        // #90's checks fail: it isn't in the card's merge, and its answer says so.
        assert_eq!(d.title, "Merge PR #88 into dev, then PR #89 into main (o/app)");
        assert_eq!(d.options[1].label, "#90 isn't in this merge: its checks fail");
        assert_eq!((d.waiting(), d.count, d.last_ms), (3, 2, 6 * MIN), "three sessions wait on one card");
        assert_eq!(d.pick().map(|o| o.label.as_str()), Some("Merge PR #88 into dev"), "the first in order, its checks pass");
        let v = d.view(false);
        assert_eq!(v["prs"][0]["key"], "o/app#88");
        assert_eq!(
            (v["prs"][0]["repo"].as_str(), v["prs"][0]["number"].as_u64(), v["prs"][0]["base"].as_str(), v["prs"][0]["checks"].as_str()),
            (Some("o/app"), Some(88), Some("dev"), Some("pass"))
        );
        assert_eq!(v["prs"][0]["merge"]["can"], true);
        assert!(act(d, &json!({ "choice": 0 }), true).unwrap_err().to_string().contains("o/app#88"), "a merge is its PR's own flow");
        // Its checks move: changed in place, nothing new.
        prs[0].checks.state = "passing".into();
        let id = d.id.clone();
        let ch = b.sync_merges(&prs, 7 * MIN);
        assert!(ch.fresh.is_empty() && ch.closed.is_empty());
        assert_eq!(b.find(&id).unwrap().prs[2].checks, "pass");
        // Into production with passing checks alone: the tower picks nothing there.
        let sdk = b.open.iter().find(|d| d.key == "merge:shop:o/sdk").unwrap();
        assert!(sdk.pick().is_none());
        // They merge one by one; the decision goes with the last.
        prs[1].state = "merged".into();
        prs[1].waiting = false;
        prs[2].state = "closed".into();
        b.sync_merges(&prs, 8 * MIN);
        assert_eq!(b.find(&id).unwrap().prs.iter().map(|p| p.number).collect::<Vec<_>>(), [89]);
        assert_eq!(b.find(&id).unwrap().waiting(), 1);
        prs[0].state = "merged".into();
        let ch = b.sync_merges(&prs, 9 * MIN);
        assert_eq!(ch.closed.iter().map(|d| (d.id.as_str(), d.state)).collect::<Vec<_>>(), [(id.as_str(), State::Answered)]);
        assert_eq!(b.find(&id).unwrap().answer, "merged");
        assert_eq!(b.open.len(), 2);
    }

    #[test]
    fn a_merge_raise_joins_its_prs_card_and_no_other_raise_joins_what_only_sounds_like_it() {
        let mut b = Book::default();
        let merge = b.sync_merges(&[pr(88, "dev", "t1", "Shop", "passing")], MIN).fresh[0].clone();
        let wait = waits("t2", "api", "Shop", "Please test the APK on your phone.");
        let asks = b.sync_questions(&asked_all(std::slice::from_ref(&wait)), &|_| State::Stopped, MIN).fresh[0].clone();
        let failed = b
            .failed(
                Failure {
                    task: "a3.2".into(),
                    title: "fix the login".into(),
                    space: Some("Shop".into()),
                    who: who("t3"),
                    why: "the tests fail".into(),
                },
                MIN,
            )
            .id;
        let raise = |a: &str, why: &str, text: &str| Raise {
            by_tower: true,
            detail: String::new(),
            space: Some("Shop".into()),
            who: who(a),
            why: why.into(),
            text: text.into(),
            options: vec![],
        };
        // The brain raises the merge the tower already shows: by its number, or as its session's.
        let r = b.raise(raise("t7", "merge", "Merge PR #88 into dev: the checks pass"), 2 * MIN);
        assert_eq!((r.id.as_str(), r.fresh, r.folded), (merge.as_str(), false, true));
        assert_eq!(b.raise(raise("t1", "merge", "Its release PR waits for the merge"), 2 * MIN).id, merge);
        assert_eq!(b.find(&merge).unwrap().sessions.len(), 1, "a merge's sessions are its PRs'");
        // About a session that has ended: the PR's card, when it names the PR; else a card of its own.
        let ended = |text: &str| Raise { who: None, ..raise("t1", "merge", text) };
        assert_eq!(b.raise(ended("Merge PR #88 into dev"), 2 * MIN).id, merge);
        let own = b.raise(ended("Its release PR waits for the merge"), 2 * MIN);
        assert!(own.fresh && b.dismiss(&own.id, 2 * MIN).is_ok());
        assert_eq!(b.open.len(), 3, "no fourth decision");
        // A session that waits for the user already, on something else as a rule: "upgrade the library?" went into
        // "shall I push the branch?" and was never seen. Nor into a failure, or by its words.
        for (n, r) in [raise("t2", "waiting", "The library has a known hole; upgrade it?"), raise("t2", "question", "The api session needs the APK tested"), raise("t3", "failed", "The login fix failed again"), raise("t2", "money", "Turn on the paid SMS provider?")].into_iter().enumerate() {
            let own = b.raise(r, 2 * MIN);
            assert!(own.fresh && own.id != asks && own.id != failed && b.open.len() == n + 4);
        }
        assert!(b.raise(raise("t7", "merge", "Merge PR #99 into dev"), 2 * MIN).fresh, "a PR the tower doesn't show");
        assert_eq!(pr_numbers("Merge PR #88, pr 89 and PR#90; not the spr 7 or #x"), [88, 90, 89]);
    }

    #[test]
    fn a_task_that_failed_twice_is_tried_again_or_dropped() {
        let mut b = Book::default();
        let f = Failure {
            task: "a3.2".into(),
            title: "fix the login".into(),
            space: Some("Shop".into()),
            who: who("t5"),
            why: "it says it couldn't: the tests fail.".into(),
        };
        let r = b.failed(f.clone(), MIN);
        assert!(r.fresh && !b.failed(f, 2 * MIN).fresh, "once per task");
        let d = b.find(&r.id).unwrap().clone();
        assert_eq!((d.kind, d.task.as_deref(), d.why.as_str()), (Kind::Failed, Some("a3.2"), "failed"));
        assert_eq!(d.title, "\"fix the login\" failed after a retry: it says it couldn't: the tests fail");
        assert!(d.pick().is_none());
        assert_eq!(act(&d, &json!({ "choice": 0 }), true).unwrap(), Act::Requeue { task: "a3.2".into(), text: String::new() });
        assert_eq!(act(&d, &json!({ "choice": 1 }), true).unwrap(), Act::Abandon { task: "a3.2".into() });
        assert_eq!(
            act(&d, &json!({ "other": "use the staging database" }), true).unwrap(),
            Act::Requeue { task: "a3.2".into(), text: "use the staging database".into() }
        );
        // Still failed: it stays. Sent again, verified or dropped by someone: it is over.
        assert!(b.sync_failed(&["a3.2".into()], 3 * MIN).closed.is_empty());
        assert_eq!(b.sync_failed(&[], 4 * MIN).closed[0].state, State::Answered);
        assert!(b.open.is_empty());
    }

    #[test]
    fn the_queue_is_heaviest_first_then_oldest() {
        let d = |id: &str, first_ms: u64, waiting: usize, working: usize| Decision {
            id: id.into(),
            first_ms,
            sessions: (0..waiting + working)
                .map(|i| Who { address: format!("{id}-{i}"), waiting: i < waiting, ..Default::default() })
                .collect(),
            ..Default::default()
        };
        let now = 100 * MIN;
        let b = Book {
            open: vec![
                d("one-short", now - 2 * MIN, 1, 0),   // 2
                d("three-short", now - 2 * MIN, 3, 0), // 6
                d("one-long", now - 10 * MIN, 1, 0),   // 10
                d("two-mid", now - 5 * MIN, 2, 0),     // 10, and newer than one-long
                d("busy-old", now - 90 * MIN, 0, 2),   // nobody waits: 0
                d("busy-new", now - MIN, 0, 1),        // 0, and newer
            ],
            ..Default::default()
        };
        let order: Vec<&str> = b.ordered(now).iter().map(|d| d.id.as_str()).collect();
        assert_eq!(order, ["one-long", "two-mid", "three-short", "one-short", "busy-old", "busy-new"]);
        assert_eq!((b.open[1].weight(now), b.open[4].weight(now)), (3 * 2 * MIN, 0));
        // Later the three sessions outweigh the one that has waited longer.
        let order: Vec<&str> = b.ordered(now + 10 * MIN).iter().map(|d| d.id.as_str()).take(2).collect();
        assert_eq!(order, ["three-short", "two-mid"]);
    }

    #[test]
    fn a_decision_goes_when_its_sessions_are_gone() {
        let mut b = Book::default();
        let raise = |a: &str| Raise {
            by_tower: true,
            detail: "The settings page has nine groups.".into(),
            space: Some("Shop".into()),
            who: who(a),
            why: "design".into(),
            text: "Tabs or a sidebar?".into(),
            options: vec![],
        };
        let id = b.raise_for(raise("t1"), vec![Who::new("t2", "s-t2")], MIN).id;
        // One of two leaves: it stays, with one session less.
        let ch = b.session_gone("t1", 2 * MIN);
        assert!(ch.closed.is_empty());
        assert_eq!(b.find(&id).unwrap().waiting(), 1);
        // The other too: it is over, stopped.
        let ch = b.session_gone("t2", 3 * MIN);
        assert_eq!(ch.closed.iter().map(|d| d.state).collect::<Vec<_>>(), [State::Stopped]);
        assert!(b.open.is_empty());
        // A session nobody knows changes nothing.
        assert!(b.session_gone("t99", 6 * MIN).closed.is_empty());
        // A decision about a session that had ended when it was raised stays until it is answered.
        let orphan = b
            .raise(
                Raise { detail: String::new(), who: None, text: "Delete the old staging database?".into(), why: "delete".into(), ..Default::default() },
                7 * MIN,
            )
            .id;
        assert!(b.session_gone("t1", 8 * MIN).closed.is_empty());
        assert_eq!(b.dismiss(&orphan, 9 * MIN).unwrap().state, State::Dismissed);
        assert!(b.dismiss(&orphan, 9 * MIN).unwrap_err().to_string().contains("dismissed already"));
        assert!(b.dismiss("d000000000000", 9 * MIN).is_err());
    }

    /// A PR that is still open and waiting is still the user's, whoever
    /// opened it: its session ending doesn't take the merge away.
    #[test]
    fn a_merge_outlives_its_sessions_and_goes_with_its_prs_or_its_space() {
        let mut b = Book::default();
        let prs = [pr(88, "dev", "t1", "Shop", "passing"), pr(89, "main", "t2", "Shop", "passing")];
        let merge = b.sync_merges(&prs, MIN).fresh[0].clone();
        assert_eq!(b.find(&merge).unwrap().waiting(), 2);
        // Both sessions end: the decision stays, with both PRs, and nobody waiting on it.
        assert!(b.session_gone("t1", 2 * MIN).closed.is_empty());
        assert!(b.session_gone("t2", 3 * MIN).closed.is_empty());
        let d = b.find(&merge).unwrap();
        assert_eq!((d.state, d.waiting(), d.prs.len(), d.closed_ms), (State::Open, 0, 2, None));
        assert_eq!(d.title, "Merge PR #88 into dev, then PR #89 into main (o/app)");
        assert!(b.settled_prs.is_empty());
        // The PRs as they are, read again: still that decision, and its gone sessions don't wait again.
        assert!(b.sync_merges(&prs, 4 * MIN).fresh.is_empty());
        assert_eq!((b.open.len(), b.find(&merge).unwrap().waiting()), (1, 0));
        // One merges: it changes in place. The other closes on GitHub: the decision is over.
        let one = [Pr { state: "merged".into(), ..prs[0].clone() }, prs[1].clone()];
        assert!(b.sync_merges(&one, 5 * MIN).closed.is_empty());
        assert_eq!(b.find(&merge).unwrap().prs.iter().map(|p| p.number).collect::<Vec<_>>(), [89]);
        let none = [one[0].clone(), Pr { state: "closed".into(), ..prs[1].clone() }];
        let ch = b.sync_merges(&none, 6 * MIN);
        assert_eq!(ch.closed.iter().map(|d| (d.id.as_str(), d.state)).collect::<Vec<_>>(), [(merge.as_str(), State::Stopped)]);

        // A space with no session left: what was raised there is over, its merge stays.
        let mut b = Book::default();
        let merge = b.sync_merges(&prs, MIN).fresh[0].clone();
        let raised = b.raise(Raise { by_tower: true, detail: String::new(), space: Some("Shop".into()), who: None, why: "design".into(), text: "Tabs?".into(), options: vec![] }, MIN).id;
        let other = b.raise(Raise { by_tower: true, detail: String::new(), space: Some("Docs".into()), who: None, why: "design".into(), text: "Tabs?".into(), options: vec![] }, MIN).id;
        let ch = b.space_over("shop", false, 2 * MIN);
        assert_eq!(ch.closed.iter().map(|d| (d.id.as_str(), d.state)).collect::<Vec<_>>(), [(raised.as_str(), State::Stopped)]);
        assert!(b.find(&merge).unwrap().closed_ms.is_none() && b.find(&other).unwrap().closed_ms.is_none());
        // The space is closed (or archived): the merge goes too, and its PRs make no decision again while they wait.
        let ch = b.space_over("Shop", true, 3 * MIN);
        assert_eq!(ch.closed.iter().map(|d| (d.id.as_str(), d.state)).collect::<Vec<_>>(), [(merge.as_str(), State::Stopped)]);
        assert_eq!(b.settled_prs.len(), 2);
        assert!(b.sync_merges(&prs, 4 * MIN).fresh.is_empty());
        assert_eq!(b.open.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), [other.as_str()], "another space's is left alone");
        // Once they no longer wait they are forgotten.
        b.sync_merges(&[], 5 * MIN);
        assert!(b.settled_prs.is_empty());
        assert!(b.space_over("Shop", true, 6 * MIN).closed.is_empty());
    }

    /// A PR whose session is too busy to hear of its conflict, and has a card with the user: that card says so.
    #[test]
    fn a_sessions_own_card_says_what_its_pr_waits_for() {
        let mut b = Book::default();
        let raised = |b: &mut Book, at: &str, text: &str| b.raise(Raise { who: who(at), space: Some("Shop".into()), text: text.into(), ..Default::default() }, MIN).id;
        let (own, other) = (raised(&mut b, "t1", "Tabs or a sidebar?"), raised(&mut b, "t2", "Which port?"));
        let p = pr(88, "dev", "t1", "Shop", "passing");
        b.sync_merges(std::slice::from_ref(&p), MIN);
        assert_eq!((b.cards_of("t1"), b.cards_of("t2"), b.cards_of("t3")), (vec![own.clone()], vec![other.clone()], vec![]), "its merge card is none of its own");
        let fix = crate::fixes::Fix { what: "conflicts".into(), to: "t1".into(), queued: Some(7), beside: Some(own.clone()), ..Default::default() };
        let conflicts = Pr { mergeable: "conflicting".into(), fix: Some(fix), ..p.clone() };
        b.sync_merges(&[conflicts.clone()], 2 * MIN);
        let too = |b: &Book, id: &str| b.open.iter().find(|d| d.id == id).unwrap().view(false)["too"].clone();
        assert_eq!((too(&b, &own), too(&b, &other)), (json!(["Its PR #88 has a conflict, too."]), json!([])));
        assert!(!b.open.iter().any(|d| d.kind == Kind::Merge), "and there is no second card");
        // What it says besides is nothing new of its own: a hold isn't ended by it.
        let d = b.open.iter().find(|d| d.id == own).unwrap();
        assert_eq!(d.update_since(&Decision { too: vec![], ..d.clone() }.seen()), None);
        // Merged by somebody, or no longer in the way: gone from it.
        b.sync_merges(&[Pr { state: "merged".into(), ..conflicts }], 3 * MIN);
        assert_eq!(too(&b, &own), json!([]));
        // One several sessions wait for is none of its own: "its PR" would say nothing there.
        let both = b.raise_for(Raise { who: who("t6"), space: Some("Shop".into()), text: "Is the account's limit raised?".into(), ..Default::default() }, vec![Who::new("t7", "s-t7")], 3 * MIN).id;
        assert!(b.open.iter().any(|d| d.id == both && d.sessions.len() == 2) && b.cards_of("t6").is_empty() && b.cards_of("t7").is_empty());
        // On hold, or dismissed: set aside. Answered is neither.
        assert!(!b.set_aside(&own));
        b.hold(&own, "later", "mac", 4 * MIN).unwrap();
        assert!(b.set_aside(&own) && b.cards_of("t1").is_empty());
        b.unhold(&own, "", 5 * MIN).unwrap();
        b.dismiss(&own, 6 * MIN).unwrap();
        b.answered(&other, "4040", 6 * MIN);
        assert_eq!((b.set_aside(&own), b.set_aside(&other), b.cards_of("t2").is_empty()), (true, false, true));
    }

    #[test]
    fn a_dismissed_merge_stays_away_while_its_prs_wait() {
        let mut b = Book::default();
        let prs = [pr(88, "dev", "t1", "Shop", "passing")];
        let id = b.sync_merges(&prs, MIN).fresh[0].clone();
        assert_eq!(b.dismiss(&id, 2 * MIN).unwrap().state, State::Dismissed);
        assert!(b.sync_merges(&prs, 3 * MIN).fresh.is_empty() && b.open.is_empty());
        // Another PR of the repo is a new decision, without the dismissed one.
        let more = [prs[0].clone(), pr(90, "dev", "t1", "Shop", "passing")];
        assert_eq!(b.sync_merges(&more, 4 * MIN).fresh.len(), 1);
        assert_eq!(b.open[0].prs.iter().map(|p| p.number).collect::<Vec<_>>(), [90]);
    }

    /// Once something changes on a PR they dismissed (a push, its checks, its review), it is a card again, a new one that
    /// is told as such, over a restart too: that PR alone, not the other one of that card. Nothing else brings it back.
    /// One an older tower dismissed goes by how it stands now.
    #[test]
    fn a_dismissed_merge_is_back_once_something_changed_on_it() {
        let said = |line: &str| Some(crate::reviews::Brief { status: "agreed".into(), sha: "s1".into(), line: line.into(), ..Default::default() });
        let own = |n: u64| Pr { head_sha: "s1".into(), review: said("Review: agreed"), ..pr(n, "dev", "t1", "Shop", "passing") };
        type To = fn(&mut Pr);
        let ways: [(&str, To, bool); 8] = [
            ("a push", |p| (p.head_sha, p.review.as_mut().unwrap().sha) = ("s2".into(), "s2".into()), true),
            ("its checks", |p| p.checks.state = "failing".into(), true),
            ("its review", |p| p.review.as_mut().unwrap().line = "Review: stuck after 3 rounds".into(), true),
            ("nothing", |_| (), false),
            ("its commit isn't known", |p| p.head_sha.clear(), false),
            ("its title", |p| p.title = "Another".into(), false),
            ("its score", |p| p.score = Some(Default::default()), false),
            ("on hold on its own now", |p| p.held_ms = Some(7), false),
        ];
        let path = std::env::temp_dir().join(format!("tower-decisions-dismissed-{}.json", std::process::id()));
        for (older, looked) in [(false, true), (false, false), (true, true)] {
            for (what, change, back) in ways {
                let mut b = Book::default();
                let id = b.sync_merges(&[own(88), own(89)], MIN).fresh[0].clone();
                b.dismiss(&id, 2 * MIN).unwrap();
                if older {
                    b.dismissed_prs.clear();
                }
                b.save(&path).unwrap();
                let mut b = Book::load(&path);
                if looked {
                    assert!(b.sync_merges(&[own(88), own(89)], 3 * MIN).fresh.is_empty(), "{what}");
                }
                let mut now = own(88);
                change(&mut now);
                let ch = b.sync_merges(&[now.clone(), own(89)], 4 * MIN);
                assert_eq!(b.open.iter().map(|d| (d.id != id, d.told, d.prs.iter().map(|p| p.number).collect::<Vec<_>>())).collect::<Vec<_>>(), if back { vec![(true, false, vec![88])] } else { vec![] }, "{what}, older {older}, looked at {looked}");
                assert_eq!((ch.fresh.len(), b.dismissed_prs.len()), if back { (1, 1) } else { (0, 2) }, "{what}");
                // It stays there, and the other one away.
                assert!(b.sync_merges(&[now, own(89)], 5 * MIN).fresh.is_empty() && b.open.len() == back as usize, "{what}");
                // Neither is known any more: nothing is kept of them.
                b.sync_merges(&[], 6 * MIN);
                assert!(b.dismissed_prs.is_empty() && b.settled_prs.is_empty());
            }
        }
        let _ = std::fs::remove_file(&path);
        // They say in the chat that it may go in after all: as if it had never been dismissed.
        let mut b = Book::default();
        let id = b.sync_merges(&[own(88), own(89)], MIN).fresh[0].clone();
        b.dismiss(&id, 2 * MIN).unwrap();
        b.unhold_pr("o/app#88", 3 * MIN);
        b.sync_merges(&[own(88), own(89)], 4 * MIN);
        assert!(matches!(&b.open[..], [d] if d.prs.iter().map(|p| p.number).eq([88])), "{:?}", b.open);
    }

    /// A card of before an update that is over keeps its answers too, for when its session asks the same
    /// again: they send their labels then. A dialog's and a raise's stay as they are, and so does all that
    /// this tower kept itself.
    #[test]
    fn answers_kept_with_a_card_that_is_over_send_their_labels() {
        let opt = |label: &str, choice: Value| Opt { label: label.into(), answers: json!([{ "tab": 0, "choice": choice }]), ..Default::default() };
        let hidden = || vec![Opt { pick: true, ..opt("Paint the gate", json!({ "other": "Paint the gate, then the fence." })) }, opt("Not yet", json!({ "other": "Not yet." }))];
        let card = |options: Vec<Opt>| Decision { kind: Kind::Question, turn_end: true, options, ..Default::default() };
        let raised = Decision { kind: Kind::Choice, turn_end: false, options: vec![Opt { label: "Paint".into(), text: "Paint it blue.".into(), ..Default::default() }], ..Default::default() };
        let dialog = Decision { turn_end: false, ..card(vec![opt("Yes", json!(0)), opt("Paint the gate", json!({ "other": "Paint both." }))]) };
        let path = std::env::temp_dir().join(format!("tower-decisions-labels-{}.json", std::process::id()));
        let kept = vec![raised, dialog];
        // One in the session's own words, and one whose question a tower worded: the session never saw that.
        let said = "The wood is dry. Please confirm how I paint the gate.";
        let asks = |title: &str| Decision { title: title.into(), detail: said.into(), why: crate::questions::WAITS.into(), ..card(hidden()) };
        let ours = vec![asks("Please confirm how I paint the gate."), asks("Blue for the gate?")];
        let book = Book { closed: [ours, kept.clone()].concat(), ..Default::default() };
        book.save(&path).unwrap();
        assert_eq!(Book::load(&path), book, "its own file");
        let mut older: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(older.as_object_mut().unwrap().remove("labels"), Some(json!(true)));
        std::fs::write(&path, older.to_string()).unwrap();
        let back = Book::load(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(back.closed[2..], kept);
        let sends = |i: usize| back.closed[i].options.iter().map(|o| (o.label.clone(), o.answers[0]["choice"]["other"].clone(), o.pick)).collect::<Vec<_>>();
        let (gate, not) = ("Paint the gate".to_string(), "Not yet".to_string());
        assert_eq!(sends(0), [(gate.clone(), json!("Paint the gate"), true), (not.clone(), json!("Not yet"), false)]);
        assert_eq!(sends(1), [(gate, json!("Blue for the gate? Paint the gate"), true), (not, json!("Blue for the gate? Not yet"), false)]);
    }

    #[test]
    fn the_book_is_kept_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("tower-decisions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("decisions.json");
        assert_eq!(Book::load(&path), Book::default(), "no file yet");
        let mut b = Book::default();
        let options = options_from(&json!([{ "label": "Tabs", "why": "less to build" }, { "label": "A sidebar" }])).unwrap();
        let id = b
            .raise(
                Raise { by_tower: true, detail: String::new(), space: Some("Shop".into()), who: who("t1"), why: "design".into(), text: "Tabs or a sidebar?".into(), options },
                MIN,
            )
            .id;
        b.claim_told(&id);
        b.sync_merges(&[pr(88, "dev", "t2", "Shop", "passing")], 2 * MIN);
        let gone = b.raise(Raise { detail: String::new(), who: who("t3"), text: "Something else".into(), ..Default::default() }, 3 * MIN).id;
        b.dismiss(&gone, 4 * MIN).unwrap();
        b.settled_prs.insert("o/app#7".into(), State::Dismissed);
        b.save(&path).unwrap();
        let back = Book::load(&path);
        assert_eq!(back, b);
        assert_eq!(back.find(&id).map(|d| d.told), Some(true), "told before the restart: not told again");
        assert_eq!(back.find(&gone).map(|d| d.state), Some(State::Dismissed));
        // A file that doesn't parse is kept aside, never lost; and which merges were on hold isn't known then.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Book::load(&path), Book { holds_lost: true, ..Default::default() });
        assert!(std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("bad-")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_user_is_told_once_per_decision() {
        let mut b = Book::default();
        let id = b.raise(Raise { detail: String::new(), who: who("t1"), text: "Deploy?".into(), ..Default::default() }, MIN).id;
        assert_eq!(b.claim_told(&id), Some(true));
        assert_eq!(b.claim_told(&id), Some(false));
        assert_eq!(b.claim_told("d000000000000"), None);
    }

    #[test]
    fn a_session_blocked_on_what_the_tower_cant_read_is_a_decision_until_it_goes_on() {
        let mut b = Book::default();
        let who = || Who::new("t4", "api");
        let first = b.blocked(Some("Shop".into()), who(), "Asks to use Frobnicate: a dialog the tower can't parse", MIN);
        assert!(first.fresh && first.waiting == 1);
        let d = b.find(&first.id).unwrap().clone();
        assert_eq!((d.kind, d.why.as_str(), d.state, d.space.as_deref()), (Kind::Blocked, "blocked", State::Open, Some("Shop")));
        assert_eq!(b.ordered(2 * MIN).len(), 1, "it stands in the queue, so it counts on the orb");
        // Seen again (a new status line): the same decision, its line brought up to date.
        let again = b.blocked(Some("Shop".into()), who(), "Asks to use Frobnicate: step 2", 2 * MIN);
        assert_eq!((again.id.as_str(), again.fresh, b.open.len()), (first.id.as_str(), false, 1));
        assert_eq!(b.find(&first.id).unwrap().title, "Asks to use Frobnicate: step 2");
        // Another session blocked the same way is its own card: each has to be looked at in its own terminal.
        let other = b.blocked(Some("Shop".into()), Who::new("t5", "web"), "Asks to use Frobnicate: step 2", 2 * MIN);
        assert!(other.fresh && other.id != first.id);
        // `tower raise` about it, which may say what it needs ("log in again"), is a card of its own.
        let r = b.raise(Raise { by_tower: true, detail: String::new(), space: Some("Shop".into()), who: Some(who()), why: "blocked".into(), text: "api is blocked on a dialog".into(), options: vec![] }, 3 * MIN);
        assert!(r.fresh && r.id != first.id && b.dismiss(&r.id, 3 * MIN).is_ok());
        // Nothing typed reaches it; no rule is made of it.
        assert!(act(&d, &json!({ "other": "yes" }), true).unwrap_err().to_string().contains("answered in the session itself"));
        assert!(rule_for(Kind::Blocked, "blocked", &d.title, Some("Shop"), "yes").is_none());
        // Still blocked: it stays. No longer blocked: over, answered in its own terminal.
        assert!(b.sync_blocked("t4", true, 4 * MIN).closed.is_empty());
        let ch = b.sync_blocked("t4", false, 5 * MIN);
        assert_eq!((ch.closed.len(), ch.closed[0].state, ch.closed[0].answer.as_str()), (1, State::Answered, "in its own terminal"));
        // The other one's session ends: over, stopped.
        let ch = b.session_gone("t5", 6 * MIN);
        assert_eq!((ch.closed.len(), ch.closed[0].state, b.open.len()), (1, State::Stopped, 0));
    }

    /// A question set answered in its session's own terminal: that session
    /// leaves its decision as answered; the decision ends with the last one.
    #[test]
    fn a_set_answered_in_its_terminal_leaves_its_decision_as_answered() {
        let mut b = Book::default();
        let sets = vec![waits("t1", "web", "Shop", "merge PR #12"), waits("t2", "api", "Shop", "merge PR #12")];
        b.sync_questions(&asked_all(&sets), &|_| State::Stopped, MIN);
        let (one, two) = (b.open[0].id.clone(), b.open[1].id.clone());
        assert_eq!(b.answered_in_terminal(&sets[0].id, 2 * MIN), [(one.clone(), true)]);
        assert_eq!(seated(&b), [(two.clone(), vec!["t2".to_string()])], "the other still waits on its own");
        assert!(b.answered_in_terminal("q000000000000", 2 * MIN).is_empty(), "a set no decision stands for");
        assert_eq!(b.answered_in_terminal(&sets[1].id, 3 * MIN), [(two.clone(), true)]);
        let d = b.find(&two).unwrap();
        assert_eq!((d.state, d.closed_ms, d.answer.as_str()), (State::Answered, Some(3 * MIN), ""), "what it was answered with comes from its screen or its words");
        // The next sync, without them: nothing more happens to it.
        assert!(b.sync_questions(&[], &|_| State::Stopped, 4 * MIN).closed.is_empty());
    }

    /// A question decision's title follows its dialog: the question it is
    /// on, what is open, what was answered in the terminal.
    #[test]
    fn a_questions_title_follows_its_dialog() {
        use crate::questions::Tab;
        let tab = |q: &str| Tab { title: q.into(), question: format!("{q}?"), ..Default::default() };
        let mut set = QuestionSet { id: "q1".into(), kind: "claude-ask".into(), tabs: vec![tab("Database"), tab("Features"), tab("Deploy"), tab("Region")], ..Default::default() };
        assert_eq!(question_title(&set), "Database? (and 3 more)");
        set.tabs[0].answered = true;
        set.tabs[1].answered = true;
        set.current_tab = 2;
        assert_eq!(question_title(&set), "Deploy? (and 1 more; 2 answered in the terminal)");
        set.tabs[2].answered = true;
        set.current_tab = 3;
        assert_eq!(question_title(&set), "Region? (3 answered in the terminal)");
        set.tabs[3].answered = true;
        set.current_tab = 4;
        assert_eq!(question_title(&set), "All 4 answered in the terminal, not submitted yet: Database?");
        let one = QuestionSet { kind: "claude-ask".into(), tabs: vec![tab("Color")], ..Default::default() };
        assert_eq!(question_title(&one), "Color?");
    }

    /// Only submitting (every tab answered in the terminal) goes to the card it was given on, nobody else's dialog.
    #[test]
    fn an_answer_goes_only_to_the_card_that_was_shown() {
        // A card an older tower shared, not parted yet.
        let sets = vec![waits("t1", "web", "Shop", "merge PR #12"), waits("t2", "api", "Shop", "merge PR #12")];
        let mut b = Book::default();
        b.sync_questions(&asked_all(&sets), &|_| State::Stopped, MIN);
        let who = |s: &QuestionSet| Who { question_id: Some(s.id.clone()), ..Who::new(&s.session, &s.name) };
        let d = Decision { sessions: sets.iter().map(who).collect(), ..b.open[0].clone() };
        for (body, to, left) in [(json!({ "answers": [], "shown": sets[1].id }), "t2", "t1"), (json!({ "other": "merged", "shown": sets[1].id }), "t2", "t1"), (json!({ "other": "merged" }), "t1", "t2")] {
            let (take, skip) = takers(&d, &body, &sets).unwrap();
            assert_eq!((take.len(), take[0].session.as_str(), skip.len(), skip[0].0.as_str()), (1, to, 1, left), "{body}");
        }
    }

    /// One answer to two questions: the first names of both, with room left for the reason.
    #[test]
    fn a_long_first_name_of_two_answers_leaves_room_for_the_reason() {
        let long = "(d) with the note under the total, after signing in, and the old field hidden";
        let rec = |tab: usize, label: &str, was: &str, why: &str| questions::TabRecs { tab, options: vec![questions::Rec { label: label.into(), was: was.into(), why: why.into(), choice: json!({ "other": label }) }] };
        let mut set = questions::text_set("t5", "shop api", "Which list, and which colour?", "");
        set.tabs = vec![questions::Tab::default(), questions::Tab::default()];
        set.recommendations = Some(vec![rec(0, "Members", long, &format!("{}\nsimpler", crate::codes::first_called(long))), rec(1, "Blue", "", "")]);
        let o = options_of(&set).remove(0);
        let (first, reason) = o.why.split_once('\n').unwrap();
        assert_eq!((o.was, reason), (format!("{long} · Blue"), "simpler"));
        assert!(first.starts_with("First called: (d) with") && first.ends_with('…') && first.chars().count() <= 95, "{first}");
    }

    #[test]
    fn every_account_out_is_one_card_the_tower_answers_itself() {
        let mut b = Book::default();
        let card = |title: &str| crate::failover::Card {
            title: title.into(),
            detail: "default: out until 15:00".into(),
            options: vec![
                ("Go on at 15:00".into(), "".into(), crate::failover::WAIT.into(), true),
                ("Leave them stopped".into(), "".into(), crate::failover::STOP.into(), false),
            ],
        };
        let r = b.accounts_out(Some(card("Every Claude account is out of usage: fix-login waits.")), 1).unwrap();
        assert!(r.fresh);
        // More waiting: the same card, changed in place.
        let again = b.accounts_out(Some(card("Every Claude account is out of usage: 2 sessions wait.")), 2).unwrap();
        assert_eq!((again.id.as_str(), again.fresh), (r.id.as_str(), false));
        let d = b.open.iter().find(|d| d.id == r.id).unwrap().clone();
        assert_eq!((d.kind, d.why.as_str(), d.title.as_str()), (Kind::Choice, ACCOUNTS_WHY, "Every Claude account is out of usage: 2 sessions wait."));
        assert!(matches!(act(&d, &json!({ "choice": 0 }), true).unwrap(), Act::Accounts { wait: true, .. }));
        assert!(matches!(act(&d, &json!({ "choice": 1 }), true).unwrap(), Act::Accounts { wait: false, .. }));
        assert!(matches!(act(&d, &json!({ "other": "leave them, I'll do it" }), true).unwrap(), Act::Accounts { wait: false, .. }));
        assert!(matches!(act(&d, &json!({ "other": "wait for it" }), true).unwrap(), Act::Accounts { wait: true, .. }));
        // More than one of the two, or neither: whoever wrote it reads so, and nothing is done.
        for more in ["wait, but leave the boat shed stopped", "use the other one"] {
            assert!(act(&d, &json!({ "other": more }), true).unwrap_err().to_string().contains("leave them stopped"), "{more}");
        }
        assert_eq!(rule_for(Kind::Choice, ACCOUNTS_WHY, &d.title, None, "Go on at 15:00"), None, "never made a rule");
        // Nothing waits any more: it stops.
        assert_eq!(b.accounts_out(None, 3), None);
        assert!(!b.open.iter().any(|d| d.key == ACCOUNTS_KEY));
    }

    // ---- 19 Nov, support-chat-attachments: merge raises and the tower's own merge cards ----

    const SPACE: &str = "support-chat-attachments";
    const BUG_SPACE: &str = "support-chat-attachments › bug-18-tests";

    fn their_pr(repo: &str, n: u64, session: &str, space: &str) -> Pr {
        Pr { repo: repo.into(), ..pr(n, "dev", session, space, "passing") }
    }

    fn merge_raise(space: &str, session: &str, text: &str, detail: &str) -> Raise {
        Raise { by_tower: true, space: Some(space.into()), who: who(session), why: "merge".into(), text: text.into(), detail: detail.into(), options: vec![] }
    }

    /// 19 Nov 20:26 (the user's screenshot): eyzflow opened release PR
    /// #989, dev into main, its reviewer started, and the space's brain
    /// raised "#989 … is ready for your merge … merge it from its chip in
    /// the chat" at once: a card with no Merge button. Now the raise waits
    /// for #989's merge card however long the review takes (the tower
    /// tracks #989), and the only card is that merge card, with its button.
    #[test]
    fn a_release_prs_merge_is_asked_on_its_merge_card_once_its_review_lets_it() {
        const SPACE: &str = "dashboard-date-format";
        let mut b = Book::default();
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let release = |status: &str| Pr { repo: "eyzhub/eyzflow".into(), review: Some(review(status)), ..pr(989, "main", "t1rc", SPACE, "passing") };
        // Found, under review: no merge card yet.
        assert!(b.sync_merges(&[release("reviewing")], MIN).fresh.is_empty());
        let line = "Dashboard release PR #989 from dev into main is ready for your merge: it carries the day/month/year dates (#983, #985), a year filter fix (#987) and two Storybook-only fixes. Merge it from its chip in the chat to go live.";
        let r = b.raise(merge_raise(SPACE, "t1rc", line, ""), MIN + 1_000);
        assert!(r.fresh && b.find(&r.id).unwrap().held());
        // The review takes long: the raise still waits, out of the queue, past its usual time.
        b.sync_merges(&[release("reviewing")], 2 * MIN);
        assert!(b.wake(MIN + RAISE_WAITS_MS + 10 * MIN).is_empty());
        assert!(b.find(&r.id).unwrap().held());
        assert_eq!(b.open.iter().filter(|d| !d.held()).count(), 0, "nothing in the queue while the review runs");
        // The review agrees: #989's merge card, with its button; the raise goes into it.
        let ch = b.sync_merges(&[release("agreed")], 20 * MIN);
        assert_eq!(ch.fresh.len(), 1);
        let card = b.find(&ch.fresh[0]).unwrap().clone();
        assert_eq!((card.kind, card.prs.iter().map(|p| (p.number, p.base.clone())).collect::<Vec<_>>()), (Kind::Merge, vec![(989, "main".to_string())]));
        assert!(card.options.iter().any(|o| o.label.starts_with("Merge ")), "{:?}", card.options);
        assert_eq!(b.closed.iter().find(|c| c.id == r.id).map(|c| (c.state, c.answer.starts_with("in the merge card"))), Some((State::Stopped, true)));
        assert_eq!(b.open.len(), 1);
    }

    /// 18 Dec: a release PR's reviewer was at work when its session ended
    /// its turn waiting for the user's merge, to watch the rollout after (the
    /// PR named only in its message): that wait was shown and said at once,
    /// and the user merged before the review was over. A wait that is the
    /// merge of a PR whose review is at work is now held by the tower as it
    /// comes (never in the queue, never said), stays held while the review
    /// runs, and its PR's merge card, once the review agrees, is where the
    /// merge is asked.
    #[test]
    fn a_wait_to_merge_a_pr_under_review_is_held_until_its_merge_card() {
        const SHOP: &str = "checkout-flow";
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let release = |status: &str| Pr { repo: "acme/shop-api".into(), review: Some(review(status)), ..pr(41, "main", "t7", SHOP, "passing") };
        let wait = |request: &str, message: &str| {
            let mut set = questions::wait_set("t7", "s-t7", message, request, "");
            set.space = Some(SHOP.into());
            crate::daemon::card::sync(&mut set);
            set
        };
        let merge_wait = wait("It needs your merge; after that I keep an eye on the sandbox and write up what I see.", "Release PR #41 (trunk into stable) is green. It needs your merge; after that I keep an eye on the sandbox and write up what I see.");
        let mut b = Book::default();
        assert!(b.sync_merges(&[release("reviewing")], MIN).fresh.is_empty(), "under review: no merge card");
        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&merge_wait)), &|_| State::Stopped, MIN + 1_000);
        assert_eq!(ch.fresh.len(), 1);
        let id = ch.fresh[0].clone();
        let d = b.find(&id).unwrap();
        assert_eq!(d.hold.as_ref().map(|h| (h.by.as_str(), h.reason.as_str())), Some(("tower", REVIEW_WAITS)), "held as it comes");
        assert_eq!(b.review_held, [(id.clone(), "acme/shop-api#41".to_string())], "written down once");
        assert_eq!(b.open.iter().filter(|d| !d.held()).count(), 0, "nothing in the queue while the review runs");
        // The review takes its rounds: still held, however long (no expiry, no wake).
        b.sync_merges(&[release("changes")], 5 * MIN);
        b.sync_merges(&[release("reviewing")], 30 * MIN);
        assert!(b.wake(3 * 60 * MIN).is_empty());
        assert!(b.find(&id).unwrap().held());
        // The review agrees: the merge card, and the wait stays held for it to take in (`fold_waits_into_merges`).
        let ch = b.sync_merges(&[release("agreed")], 40 * MIN);
        assert_eq!(ch.fresh.len(), 1);
        assert_eq!(b.find(&ch.fresh[0]).unwrap().kind, Kind::Merge);
        assert!(b.find(&id).unwrap().held(), "its card asks the merge, not the wait");
        assert!(b.came_back.is_empty());
    }

    /// What a wait asks is read as the user's merge only when it says so in
    /// so many words and asks nothing else (shapes from the waits the tower
    /// has seen, in other words). Whatever else it asks, holds off or only
    /// mentions keeps it shown.
    #[test]
    fn a_wait_is_a_merge_ask_only_when_it_asks_the_merge_and_nothing_else() {
        for merge in [
            "This one is good to go for you to merge.",
            "#41 got a thumbs-up from its reviewer and sits waiting for your merge.",
            "Once you merge, I'll compare the totals on the sandbox and write them up.",
            "Merging is yours. When you merge it, the sandbox rebuild kicks in; no schema change rides along.",
            "Still waiting on you: merging #41 into the trunk, then I ship the sandbox build.",
            "Over to you for the merge now; afterwards I keep an eye on the sandbox.",
            "Please merge #41 when you're ready.",
            "Nothing holds it up: the lint run is clean, the reviewer signed off, so it's ready for you to merge.",
            "It still needs two things: a second look from the reviewer, which has started, and your merge.",
                    "Our cart patch, #41, still sits there for you to merge it.",
            "Shop release #41 (trunk into stable, carrying #12) is waiting for your merge.",
            "#41 (two currencies) stays open for you to merge; its currency check follows once the build is out.",
            "Cart: I'll recount the basket after you merge, and I keep polling meanwhile.",
        ] {
            assert!(merge_request(merge), "a merge ask: {merge}");
        }
        for other in [
            "Please hold off on merging anything into the trunk while my dry run goes.",
            "You don't have to merge it before trying the sandbox build.",
            "Until the import finishes, these two aren't ready for you to merge.",
            "I'll cut the release branch whenever you say, and I won't merge it myself.",
            "After you merge, write back go and I'll build the new cluster.",
            "It needs your merge and the release tag first.",
            "Each of them needs your merge and a sandbox rebuild.",
            "The description notes your pick and asks you to confirm it as you merge.",
            "The sandbox stays up for you to look at before merging.",
            "That was the merge I made at noon, after your go.",
            "If you like, I can patch the config once you send the key.",
            "Test the login on staging and merge #41.",
            "Rebase onto dev and merge #41.",
            "Rebase onto dev, then merge #41.",
            "Still waiting on you: testing the login, then merging #41.",
            "Merge #41, and which colour should the new button be?",
            "Open a new thread for it. When you're set, tell me and I'll merge it.",
            "When the fixes should reach the sandbox, put the tag on the next PR you merge.",
            "This is an emergency: approve the hotfix deploy.",
            "#41 has a merge conflict with dev; which side wins?",
            "Checking over and merging #41 is your job.",
            "If you like, I can cut a release branch for you to merge.",
            "Bump the version and merge #41.",
            "Merging it, and putting the build on the tablet, is yours.",
            "The wiki pages sit until you merge #41 and give the word.",
            "You can merge now, or wait for the January run.",
            "Our image rebuilds whenever you merge a branch with the ship tag, or by hand.",
        ] {
            assert!(!merge_request(other), "not only the merge: {other}");
        }
    }

    /// A held wait is held exactly while the merge card is (its reviewer
    /// waiting for room too), and comes back to the user when the review is
    /// over and no merge card takes it in, the PR merged (after the minute
    /// its merge has to settle it), or it isn't followed any more. Never
    /// held, whenever unsure: a wait that asks more than the merge or
    /// speaks only of something merged, one about another PR or one in
    /// another space, and one about a PR with no review.
    #[test]
    fn a_held_merge_wait_comes_back_when_the_review_ends_without_a_merge_card() {
        const SHOP: &str = "checkout-flow";
        let review = |status: &str| crate::reviews::Brief { status: status.into(), ..Default::default() };
        let under = |n: u64| Pr { repo: "acme/shop-api".into(), review: Some(review("reviewing")), ..pr(n, "dev", "t7", SHOP, "passing") };
        let wait = |request: &str, space: &str| {
            let mut set = questions::wait_set("t7", "s-t7", request, request, "");
            set.space = Some(space.into());
            crate::daemon::card::sync(&mut set);
            set
        };
        let held_in = |prs: &[Pr], request: &str, space: &str| {
            let mut b = Book::default();
            b.sync_merges(prs, MIN);
            let ch = b.sync_questions(&asked_all(&[wait(request, space)]), &|_| State::Stopped, 2 * MIN);
            let id = ch.fresh[0].clone();
            (b, id)
        };
        let ask = "Please merge #41 when you're ready.";
        // Never held.
        for (prs, request, space, why) in [
            (vec![under(41)], "Merge #41, and which colour should the new button be?", SHOP, "asks more than the merge"),
            (vec![under(41)], "Still waiting on you: testing the login, then merging #41.", SHOP, "a task beside the merge"),
            (vec![under(41)], "Test the login on staging and merge #41.", SHOP, "an order beside the merge"),
            (vec![under(41)], "Still waiting on you: testing the login before #41 is merged.", SHOP, "speaks of it merged, asks a test"),
            (vec![under(41)], "#41 has a merge conflict with dev, which side wins?", SHOP, "a merge conflict"),
            (vec![under(41)], "This is an emergency for #41: approve the hotfix deploy.", SHOP, "no merge in it"),
            (vec![under(41)], "Please merge #42 when you're ready.", SHOP, "another PR"),
            (vec![under(41)], ask, "billing", "another space"),
            (vec![Pr { review: None, ..under(41) }], ask, SHOP, "no review"),
            (vec![under(41)], "Can you check the staging login works?", SHOP, "no merge asked"),
        ] {
            let (b, id) = held_in(&prs, request, space);
            assert!(!b.find(&id).unwrap().held(), "{why}: shown");
        }
        // Held: the merge alone, with what the session does after it.
        for request in ["Still waiting on you: merging #41 into dev, then I ship the sandbox build.", "Over to you for the merge of #41; after that I keep an eye on the sandbox.", ask] {
            let (b, id) = held_in(&[under(41)], request, SHOP);
            assert!(b.find(&id).unwrap().held(), "{request}: held");
        }
        // A session's question that isn't a wait (its dialog blocks it, and no merge card takes it in): shown.
        let mut dialog = questions::text_set("t7", "s-t7", "The fix is pushed, so #41 is ready for you to merge.", "");
        (dialog.state.decision, dialog.reason, dialog.space) = (crate::daemon::card::Decision::Escalated, "it asks you".into(), Some(SHOP.into()));
        crate::daemon::card::sync(&mut dialog);
        let mut b = Book::default();
        b.sync_merges(&[under(41)], MIN);
        let ch = b.sync_questions(&asked_all(&[dialog]), &|_| State::Stopped, 2 * MIN);
        assert!(!b.find(&ch.fresh[0]).unwrap().held(), "a dialog: shown");
        // Its reviewer waits for room to open: no merge card yet, so still held.
        let (mut b, id) = held_in(&[under(41)], ask, SHOP);
        b.sync_merges(&[under(41)], 3 * MIN);
        assert!(b.find(&id).unwrap().held() && b.came_back.is_empty());
        // The review is over (stuck) and no merge card comes (the PR doesn't wait for the user): back, said why.
        b.sync_merges(&[Pr { waiting: false, review: Some(review("stuck")), ..under(41) }], 4 * MIN);
        assert!(!b.find(&id).unwrap().held());
        assert!(b.came_back.iter().any(|(i, why)| *i == id && why.contains("review is over without its merge card (stuck)")), "{:?}", b.came_back);
        // Merged on GitHub: a minute for its merge to settle it, then back if it still waits.
        let (mut b, id) = held_in(&[under(41)], ask, SHOP);
        let merged = Pr { state: "merged".into(), closed_ms: Some(5 * MIN), review: Some(review("ended")), ..under(41) };
        b.sync_merges(std::slice::from_ref(&merged), 5 * MIN + 10_000);
        assert!(b.find(&id).unwrap().held(), "its merge settles it first");
        b.sync_merges(std::slice::from_ref(&merged), 6 * MIN + 1_000);
        assert!(b.came_back.iter().any(|(i, why)| *i == id && why.contains("was merged")), "{:?}", b.came_back);
        // Its message also names a PR merged long ago: still held while #41's review runs (the one it speaks of merging).
        let old = Pr { state: "merged".into(), closed_ms: Some(MIN / 2), number: 12, ..under(41) };
        let in_message = |message: &str| {
            let mut b = Book::default();
            b.sync_merges(&[old.clone(), under(41)], MIN);
            let set = QuestionSet { space: Some(SHOP.into()), ..questions::wait_set("t7", "s-t7", message, "Over to you for the merge now; then I keep an eye on the sandbox.", "") };
            let ch = b.sync_questions(&asked_all(&[set]), &|_| State::Stopped, 2 * MIN);
            b.sync_merges(&[old.clone(), under(41)], 10 * MIN);
            b.find(&ch.fresh[0]).unwrap().held()
        };
        assert!(in_message("Release PR #41 waits for your merge; #12's fix rides in it. Over to you for the merge now; then I keep an eye on the sandbox."));
        // Two PRs named and none where it speaks of the merge: unsure, shown.
        assert!(!in_message("Release PR #41 carries #12's fix. Over to you for the merge now; then I keep an eye on the sandbox."));
        // What it asks names both (the release and what it carries): held while #41's review runs, whichever comes first.
        let mut b = Book::default();
        b.sync_merges(&[old.clone(), under(41)], MIN);
        let ch = b.sync_questions(&asked_all(&[wait("Release PR #12 went out in #41, which is waiting for your merge.", SHOP)]), &|_| State::Stopped, 2 * MIN);
        b.sync_merges(&[old.clone(), under(41)], 10 * MIN);
        assert!(b.find(&ch.fresh[0]).unwrap().held(), "{:?}", b.came_back);
        // No longer followed: back.
        let (mut b, id) = held_in(&[under(41)], ask, SHOP);
        b.sync_merges(&[], 3 * MIN);
        assert!(!b.find(&id).unwrap().held());
        // The user's own hold is theirs: never let go of by the review (here: no merge card, nor a review at work).
        let over = Pr { waiting: false, review: Some(review("stuck")), ..under(41) };
        let (mut b, id) = held_in(std::slice::from_ref(&over), ask, SHOP);
        b.hold(&id, "after the demo", "user", 3 * MIN).unwrap();
        b.sync_merges(&[over], 4 * MIN);
        assert_eq!(b.find(&id).unwrap().hold.as_ref().map(|h| h.reason.as_str()), Some("after the demo"));
    }

    /// The same session asks again with another sign before a name: another
    /// question, told. ("Shall I delete ./shop?", then "… /shop?", was silent.)
    #[test]
    fn a_question_about_another_path_is_told() {
        for (x, y) in [("./shop", "/shop"), ("../shop", "./shop"), (".env", "env"), ("*.png", ".png"), ("_old", "old")] {
            let mut b = Book::default();
            let mut told = 0;
            for q in [x, y] {
                let set = ends("t1", &format!("Shall I delete {q}?"));
                let fresh = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, MIN).fresh;
                told += fresh.iter().filter(|id| b.claim_told(id) == Some(true)).count();
            }
            assert_eq!(told, 2, "{x}, then {y}");
        }
    }

    /// A raise and a question of its own session are two cards, each told,
    /// whichever comes first and however alike they sound. Only in the very same
    /// words, with nothing more in the raise, they are one, told once. The question took
    /// the raise's place when their lines were alike or both offered the same
    /// answer, and nothing was said: "try step 4" came silent in the place of
    /// "try step 3", and a deploy went away behind the name of a test page.
    /// (19 and 26 Nov the user answered the same thing on both cards: an answer
    /// that settles both closes both now, `Decisions::answered_its_question`.)
    #[test]
    fn a_sessions_own_question_takes_a_raises_place_only_in_the_very_same_words() {
        let plain = |r: &'static str, q: &'static str| (r, q, "");
        let same = "Please confirm the price list for the spring sale.";
        for (r, q, answer) in [
            plain("Please try step 3 of the checkout on your phone.", "Please try step 4 of the checkout on your phone."),
            plain("Please confirm that I switch the banner of the shop off.", "Please confirm that I switch the banner of the shop on."),
            plain("Please confirm that I delete the test copy of the price list.", "Please confirm that I delete the price list."),
            // The question says what the raise didn't.
            plain("Shall I deploy to production?", "The orders migration fails on two tables.\n\nShall I deploy to production?"),
            plain("Ship only the menu to production, or all of dev?", "The shop's production release: ship only the menu, or all of dev?"),
            // The words are the same, the signs aren't.
            plain("Shall I delete ./shop?", "Shall I delete /shop?"),
            plain("Shall I delete *.png?", "Shall I delete .png?"),
            // Both offer the same answer.
            ("Deploy the shop to production?", "Shall I rename the test page?", "Not yet, wait until I tell you."),
            ("The film is done: push it, and settle the font first?", "Push and publish the film?", "Keep the film local and unpushed for now; no PR."),
            // The very same words, and the raise has more to read (`detail`, below).
            (same, same, "detail"),
            // The very same words, and that is all: one card, told once.
            plain(same, same),
        ] {
            let (detail, answer) = if answer == "detail" { ("Two prices are below cost.", "") } else { ("", answer) };
            let cards = if r == q && detail.is_empty() { 1 } else { 2 };
            let options = if answer.is_empty() { vec![] } else { vec![Opt { label: "Not now".into(), text: answer.into(), ..Default::default() }] };
            let raise = Raise { space: Some("Shop".into()), who: who("t1"), why: "direction".into(), text: r.into(), detail: detail.into(), options, by_tower: true };
            let mut set = if answer.is_empty() && questions::waits_for_user(q).is_some() { waits("t1", "shop api", "Shop", q) } else { ends("t1", q) };
            if !answer.is_empty() {
                set.recommendations = Some(vec![questions::TabRecs { tab: 0, options: vec![questions::Rec { label: "Not now".into(), choice: json!({ "other": answer }), ..Default::default() }] }]);
            }
            for raise_first in [true, false] {
                let (mut b, mut told, mut raised) = (Book::default(), 0, String::new());
                // (The daemon looks at the questions again and again.)
                for (n, up) in [raise_first, !raise_first, false].into_iter().enumerate() {
                    let now = (n as u64 + 1) * MIN;
                    let ids = if up {
                        raised = b.raise(raise.clone(), now).id;
                        vec![raised.clone()]
                    } else {
                        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, now);
                        assert_eq!(ch.closed.len(), usize::from(cards == 1 && raise_first && n == 1), "{q}");
                        ch.fresh
                    };
                    told += ids.iter().filter(|id| b.claim_told(id) == Some(true)).count();
                }
                assert_eq!((b.open.len(), told), (cards, cards), "{r} / {q} (raise first: {raise_first})");
                assert!(cards == 1 || b.open.iter().any(|d| d.id == raised && d.title == r), "{r}");
            }
        }
    }

    /// 19 Nov, after aa96771: a merge raise still stood alone 1 to 4
    /// minutes before its PR's merge card came, and the user answered "go
    /// ahead" there and then merged again on the card. Now it waits for the
    /// card out of the queue (not counted, not told), and goes into it; with
    /// no card in `RAISE_WAITS_MS` it shows as it is.
    #[test]
    fn a_merge_raise_waits_out_of_the_queue_for_its_merge_card() {
        let mut b = Book::default();
        let r = b.raise(merge_raise(SPACE, "t1mv", "MediaRoom PR #1578 into dev waits for your merge: staff can attach files.", ""), MIN);
        assert!(r.fresh);
        let d = b.find(&r.id).unwrap().clone();
        assert!(d.held() && d.hold.as_ref().is_some_and(|h| h.by == "tower" && h.expires_ms == Some(MIN + RAISE_WAITS_MS)));
        assert_eq!(b.open.iter().filter(|d| !d.held()).count(), 0, "nothing in the queue yet");
        // Raised again meanwhile: still one card, still waiting (an update doesn't wake the tower's hold).
        b.raise(merge_raise(SPACE, "t1mv", "MediaRoom PR #1578 into dev waits for your merge: staff can attach files.", ""), 2 * MIN);
        b.wake(2 * MIN);
        assert!(b.find(&r.id).unwrap().held());
        // Its merge card comes: the raise goes into it; the user answers the merge, once.
        let ch = b.sync_merges(&[their_pr("eyzhub/eyz-mediaroom-serverless", 1578, "t1mv", SPACE)], 3 * MIN);
        assert_eq!(ch.fresh.len(), 1);
        assert_eq!(b.open.len(), 1);
        assert_eq!(b.open[0].kind, Kind::Merge);
        assert_eq!(b.closed.iter().find(|c| c.id == r.id).map(|c| c.state), Some(State::Stopped));
        // A raise whose PR never gets a card here: it shows once its time is up.
        let lone = b.raise(merge_raise(SPACE, "t1n0", "eyzflow PR #962 into dev waits for your merge.", ""), 4 * MIN);
        b.wake(4 * MIN + RAISE_WAITS_MS - 1);
        assert!(b.find(&lone.id).unwrap().held());
        let woke = b.wake(4 * MIN + RAISE_WAITS_MS);
        assert_eq!(woke.len(), 1);
        assert!(!b.find(&lone.id).unwrap().held());
        assert!(b.find(&lone.id).unwrap().back.as_ref().is_some_and(|x| x.why.contains("no merge card yet")));
    }



    /// "Delete the old backups?" of staging, answered yes; then of production,
    /// within half an hour: the yes was given to it, and nobody saw a card. Now
    /// anything that differs is a card of its own, with nothing of a yes on it.
    #[test]
    fn an_answer_is_not_passed_on_to_something_else_that_sounds_alike() {
        let opts = |o: &[(&str, &str)]| o.iter().map(|(l, t)| Opt { label: l.to_string(), text: t.to_string(), ..Default::default() }).collect::<Vec<_>>();
        let ask = |why: &str, text: &str, detail: &str, options: Vec<Opt>| Raise { by_tower: true, space: Some("Shop".into()), who: who("t1"), why: why.into(), text: text.into(), detail: detail.into(), options };
        let yes = || opts(&[("Yes", ""), ("No", "")]);
        let long = |end: &str| format!("{}{end}", "The list is long and says the same thing again. ".repeat(12));
        let whole = |end: &str| format!("{}{end}", "The list is long. ".repeat(READ / 18 + 4));
        for (first, then) in [
            // Another detail; one where there was none; none where there was one.
            (("Hide the old menu?", "On the test page."), ("Hide the old menu?", "On the front page.")),
            (("Hide the old menu?", ""), ("Hide the old menu?", "On the front page.")),
            (("Hide the old menu?", "On the test page."), ("Hide the old menu?", "")),
            // Another word in the line, and more after it.
            (("Hide the old menu on the test page?", ""), ("Hide the old menu on the front page?", "")),
            (("Test page: hide the old menu?", "It is long."), ("Front page: hide the old menu?", "It is long.")),
            (("Hide menu 12?", ""), ("Hide menu 14?", "")),
            (("Hide the old menu?", ""), ("Hide the old menu? The new one isn't there yet.", "")),
        ]
        .map(|((a, b), (c, d))| ((a.to_string(), b.to_string()), (c.to_string(), d.to_string())))
        .into_iter()
        .chain([
            // The difference after what a key, a detail, and all that is kept of a detail hold.
            ((long("Hide the test page's?"), String::new()), (long("Hide the front page's?"), String::new())),
            (("Hide it?".into(), long("The test page's.")), ("Hide it?".into(), long("The front page's."))),
            (("Hide it?".into(), whole("The test page's.")), ("Hide it?".into(), whole("The front page's."))),
        ]) {
            let mut b = Book::default();
            let one = b.raise(ask("design", &first.0, &first.1, yes()), MIN);
            b.answered(&one.id, "Yes", 2 * MIN);
            let two = b.raise(ask("design", &then.0, &then.1, yes()), 3 * MIN);
            assert!(two.fresh && two.id != one.id && b.open.len() == 1, "{first:?} / {then:?}");
            assert!(b.open[0].again.is_none(), "it doesn't say they answered it: {then:?}");
        }
        // Other answers, other words behind the same button, none at all, another pick's words.
        for then in [opts(&[("Yes", ""), ("Later", "")]), opts(&[("Yes", "Hide it on every page."), ("No", "")]), vec![]] {
            let mut b = Book::default();
            let one = b.raise(ask("design", "Hide the old menu?", "", yes()), MIN);
            b.answered(&one.id, "Yes", 2 * MIN);
            assert!(b.raise(ask("design", "Hide the old menu?", "", then.clone()), 3 * MIN).fresh, "{then:?}");
        }
    }

    /// No answer counts twice: what is raised again once it was answered is a
    /// new card, told, of any kind and in the very same words. It says when
    /// the user answered the last one, and an answer still on its way to that
    /// one doesn't reach it.
    #[test]
    fn what_was_answered_is_asked_again_and_says_when_it_was_answered() {
        for (why, text, detail, options) in [
            ("delete", "Delete the old backups?", "In staging.", vec![]),
            ("deploy", "Roll it out?", "Build 7 is green.", vec![]),
            ("design", "Tabs or a sidebar?", "Both are drawn.", vec![]),
            ("question", "Throw away my changes?", "", vec![]),
            ("waiting", "Shall I go on?", "", vec![Opt { label: "Yes".into(), text: "Go on.".into(), ..Default::default() }]),
            ("", "Reset the checkout?", "It has old changes.", vec![]),
        ] {
            let ask = |a: &str| Raise { by_tower: true, space: Some("Shop".into()), who: if a.is_empty() { None } else { who(a) }, why: why.into(), text: text.into(), detail: detail.into(), options: options.clone() };
            for session in ["t1", ""] {
                let mut b = Book::default();
                let one = b.raise(ask(session), MIN);
                b.claim_told(&one.id);
                b.answered(&one.id, "Yes", 2 * MIN);
                let mut other = b.clone();
                let two = b.raise(ask(session), 5 * MIN);
                assert!(two.fresh && two.id != one.id, "{why}: {text}");
                let d = b.find(&two.id).unwrap();
                assert_eq!(d.again.as_ref().map(|a| (a.why.as_str(), a.at_ms)), Some(("Asked again, 3 minutes after you answered: Yes", 2 * MIN)), "{why}: {text}");
                assert!(!d.told && d.state == State::Open && b.find(&one.id).is_some_and(|o| o.state == State::Answered), "{why}: {text}");
                // Another session's, or half an hour later: a card that says nothing of it.
                for (a, at) in [("t2", 5 * MIN), (session, 2 * MIN + ANSWERED_LATELY_MS)] {
                    let mut b = other.clone();
                    let r = b.raise(ask(a), at);
                    assert!(r.fresh && b.find(&r.id).unwrap().again.is_none(), "{why}: {text}");
                }
                // Dismissed is no answer: a card again, all the same.
                let r = other.raise(ask(session), 5 * MIN);
                other.dismiss(&r.id, 6 * MIN).unwrap();
                assert!(other.raise(ask(session), 7 * MIN).fresh);
            }
        }
    }

    /// A cause of the whole account is one card for all a tower raises it
    /// about; what a session raises of it itself stands for that session alone.
    #[test]
    fn only_what_towers_raise_of_an_account_wide_cause_is_one_card() {
        let raise = |a: &str, by_tower: bool| Raise {
            by_tower,
            space: Some("Shop".into()),
            who: who(a),
            why: "money".into(),
            text: "GitHub Actions billing: the payment failed and no job starts. Fix the billing?".into(),
            detail: "Every PR waits.".into(),
            options: vec![],
        };
        for (first, second, cards) in [(true, true, 1), (true, false, 2), (false, true, 2), (false, false, 2)] {
            let mut b = Book::default();
            let one = b.raise(raise("t1", first), MIN);
            let two = b.raise(raise("t2", second), 2 * MIN);
            assert_eq!((b.open.len(), two.fresh), (cards, cards == 2), "{first} {second}");
            assert_eq!(b.open.iter().map(|d| d.sessions.len()).sum::<usize>(), 2);
            // Again, each finds its own.
            assert_eq!((b.raise(raise("t1", first), 3 * MIN).id, b.raise(raise("t2", second), 3 * MIN).id), (one.id.clone(), two.id.clone()));
            // A third a tower raises joins what a tower raised, never a session's own.
            b.raise(raise("t3", true), 4 * MIN);
            assert!(b.open.iter().all(|d| d.by_tower || d.sessions.len() == 1), "{first} {second}");
            assert_eq!(b.open.iter().filter(|d| d.by_tower).count(), 1);
            // On it, one of them raises something else: its own, and it stays on that one.
            let shared = b.open.iter().find(|d| d.by_tower).unwrap().clone();
            assert!(b.raise(Raise { text: "Fix the failed payment job in the shop?".into(), detail: "It counts an order twice.".into(), ..raise("t3", true) }, 5 * MIN).fresh);
            assert_eq!(b.find(&shared.id), Some(&shared));
        }
    }

    /// Many raises at random, in lines, details and answers that sound alike,
    /// by three sessions and their tower, answered now and then: every one is
    /// on an open card that says just what it says, for its session alone, and
    /// no card ever says anything else than when it was raised.
    #[test]
    fn every_raise_is_on_an_open_card_that_says_just_that() {
        let mut seed = 7u64;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let (mut joined, mut again) = (0, 0);
        for _ in 0..400 {
            let mut b = Book::default();
            let mut read: BTreeMap<String, (String, String, Vec<Opt>, Vec<String>)> = BTreeMap::new();
            let says = |d: &Decision| (d.title.clone(), d.detail.clone(), d.options.clone(), d.sessions.iter().map(|w| w.address.clone()).collect::<Vec<_>>());
            for step in 1..=40u64 {
                let session = ["t1", "t2", "t3", ""][pick(4)];
                let r = Raise {
                    space: Some("Shop".into()),
                    who: if session.is_empty() { None } else { who(session) },
                    why: ["design", "waiting", "delete", "question"][pick(4)].into(),
                    text: ["Hide the old menu?", "Hide the old menu now?", "Hide the old menu on the front page?", "Delete the old menu?"][pick(4)].into(),
                    detail: ["", "On the test page.", "On the front page."][pick(3)].into(),
                    options: [vec![], vec![("Yes", "")], vec![("Yes", "Hide it everywhere.")]][pick(3)].iter().map(|(l, t)| Opt { label: l.to_string(), text: t.to_string(), ..Default::default() }).collect(),
                    by_tower: pick(3) > 0,
                };
                let got = b.raise(r.clone(), step * MIN);
                let d = b.open.iter().find(|d| d.id == got.id).expect("an open card");
                assert_eq!(says(d), (r.text.clone(), r.detail.clone(), r.options.clone(), r.who.iter().map(|w| w.address.clone()).collect()), "{r:?}");
                assert_eq!(got.fresh, read.insert(got.id.clone(), says(d)).is_none());
                joined += usize::from(!got.fresh);
                again += usize::from(got.fresh && d.again.is_some());
                assert!(b.open.iter().all(|d| read[&d.id] == says(d)));
                if pick(3) == 0 && !b.open.is_empty() {
                    let id = b.open[pick(b.open.len())].id.clone();
                    b.answered(&id, "Yes", step * MIN + 1);
                }
            }
        }
        assert!(joined > 200 && again > 50, "both came up: {joined}, {again}");
    }

    /// A merge the user merged, raised once more for the same PR: its PR says
    /// it is merged, so there is nothing to ask. No yes is passed on: with the
    /// PR still open, the raise waits for its merge card.
    #[test]
    fn a_merge_raised_again_is_settled_by_its_pr_and_not_by_an_earlier_yes() {
        let mut b = Book::default();
        let mut pr = their_pr("acme/shop", 1580, "t1", SPACE);
        let m = b.sync_merges(std::slice::from_ref(&pr), 40 * MIN).fresh[0].clone();
        b.answered(&m, "merged", 41 * MIN);
        let raise = || merge_raise(SPACE, "t1", "Shop PR #1580 into dev waits for your merge.", "");
        let r = b.raise(raise(), 42 * MIN);
        assert!(r.id != m && b.find(&r.id).unwrap().held(), "not shown: it waits for its PR's card");
        pr.state = "merged".into();
        let ch = b.sync_merges(std::slice::from_ref(&pr), 42 * MIN);
        assert!(ch.fresh.is_empty() && b.open.is_empty());
        assert_eq!(b.find(&r.id).map(|d| (d.state, d.answer.as_str())), Some((State::Answered, "merged")));
    }

    /// #884 (16 Nov) and #980 (19 Nov): a merge card stopped and came back
    /// minutes later under a new id. Now it is the same card, which says it
    /// is asked again, and isn't told again; a dialog the user answered that
    /// comes straight back is the same card too, told again.
    #[test]
    fn a_card_closed_minutes_ago_and_asked_again_is_the_same_card() {
        let mut b = Book::default();
        let prs = vec![their_pr("eyzhub/eyzflow", 884, "t7h", SPACE)];
        let id = b.sync_merges(&prs, MIN).fresh[0].clone();
        b.claim_told(&id);
        b.sync_merges(&[], 2 * MIN);
        assert!(b.open.is_empty());
        let back = b.sync_merges(&prs, 5 * MIN);
        assert_eq!(back.fresh, vec![id.clone()], "the same card");
        let d = b.find(&id).unwrap();
        assert!(d.again.as_ref().is_some_and(|a| a.why.starts_with("Asked again")) && d.told && d.count == 2);
        assert!(d.first_ms < 2 * MIN && d.asked_ms() == 5 * MIN, "it asks since then: {} {}", d.first_ms, d.asked_ms());
        // Long after: a new card.
        b.sync_merges(&[], 6 * MIN);
        assert_ne!(b.sync_merges(&prs, 6 * MIN + AGAIN_MS).fresh[0], id);
    }

    /// What they typed is behind an answer that waits for its session: their card is kept until that can't come
    /// to nothing any more, however many are closed meanwhile. Any other goes as before.
    #[test]
    fn a_closed_card_with_words_behind_an_answer_outlives_the_others() {
        for (typed, hours, kept) in [(true, 3, true), (true, 25, false), (false, 3, false)] {
            let mut b = Book::default();
            let mut close = |b: &mut Book, n: u64, now: u64, typed: bool| {
                let text = format!("Which colour has boat {n}?");
                let id = b.raise(Raise { detail: String::new(), space: Some("Shop".into()), who: who("t1"), why: "design".into(), text, options: vec![], by_tower: false }, now).id;
                if typed {
                    let at = b.read_words(&id, "blue, if there is any left", &[], now).unwrap();
                    b.words_read(&id, at, true);
                    b.not_in(&id, at, "the dialog was closed", now + 2);
                }
                b.answers_else(&id, now + 3);
                b.answers_in(&id);
                b.answered(&id, "Red", now + 4);
                id
            };
            let id = close(&mut b, 0, 1_000, typed);
            for n in 1..=(KEEP_CLOSED as u64 + 5) {
                close(&mut b, n, 1_000 + hours * 3_600_000, false);
            }
            assert_eq!((b.find(&id).is_some(), b.closed.len()), (kept, KEEP_CLOSED), "{typed} {hours}");
            b.other_not_in(&id, "that one didn't reach shop app");
            assert_eq!(b.owed.iter().map(|o| o.of.words.as_str()).collect::<Vec<_>>(), if kept { vec!["blue, if there is any left"] } else { vec![] }, "{typed} {hours}");
        }
    }

    /// A look at the PRs, and what it brings back, as in the daemon: twice, for what a card is by the next one.
    fn looks(b: &mut Book, prs: &[Pr], now: u64) -> Vec<Decision> {
        let mut over = vec![];
        for _ in 0..2 {
            over.extend(b.sync_merges(prs, now).closed);
            b.wake(now);
        }
        over
    }

    /// Whatever its PR waits for by now, a merge card on hold stays. It is back once something is new and the PR is
    /// ready for the user again, not before: it would come up and be gone.
    #[test]
    fn a_merge_card_on_hold_stays_while_its_pr_is_open() {
        let of = |status: &str, sha: &str| Some(crate::reviews::Brief { status: status.into(), sha: sha.into(), ..Default::default() });
        let was = || Pr { head_sha: "aaa".into(), review: of("agreed", "aaa"), waiting: true, ..pr(7, "dev", "t1", "shop", "passing") };
        let fix = crate::fixes::Fix { what: "conflicts".into(), to: "t1".into(), queued: Some(4), ..Default::default() };
        type Change = Box<dyn Fn(&mut Pr)>;
        let now: Vec<(&str, Change, Option<&str>)> = vec![
            ("a draft", Box::new(|p| p.draft = true), None),
            ("a push", Box::new(|p| p.head_sha = "bbb".into()), Some("PR #7 has new commits")),
            ("a push, and its review at work", Box::new(move |p| (p.head_sha, p.review) = ("bbb".into(), of("reviewing", "aaa"))), Some("PR #7 has new commits")),
            ("a conflict its session repairs", Box::new(move |p| (p.mergeable, p.fix) = ("conflicting".into(), Some(fix.clone()))), None),
            ("no longer waiting", Box::new(|p| p.waiting = false), None),
            ("another space", Box::new(|p| p.space = Some("harbour".into())), None),
        ];
        for (what, change, back) in now {
            let mut b = Book::default();
            let id = b.sync_merges(&[was()], MIN).fresh[0].clone();
            b.hold(&id, "not before Jo has seen it", "mac", 2 * MIN).unwrap();
            let mut p = was();
            change(&mut p);
            assert!(looks(&mut b, std::slice::from_ref(&p), 3 * MIN).is_empty(), "{what}");
            assert!(matches!(&b.open[..], [d] if d.id == id && d.held() && d.prs.len() == 1), "{what}: {:?}", b.open);
            // Ready for them again, at the commit it has by now.
            let sha = p.head_sha.clone();
            let ready = Pr { head_sha: sha.clone(), review: of("agreed", &sha), ..was() };
            assert!(looks(&mut b, &[ready], 4 * MIN).is_empty(), "{what}");
            assert!(matches!(&b.open[..], [d] if d.id == id && d.held() == back.is_none()), "{what}: {:?}", b.open);
            assert_eq!(b.came_back, back.iter().map(|w| (id.clone(), w.to_string())).collect::<Vec<_>>(), "{what}");
        }
    }

    /// On hold after it went, whatever it went for: the same card, on hold at once, with what is still open. Neither
    /// counted nor said, and it stays there with its PRs as they are now. What came to the user there since is a card
    /// of its own, which stays open; and let go, all are on the card there is.
    #[test]
    fn a_merge_card_that_went_is_back_on_hold() {
        let own = |n: u64| Pr { waiting: true, ..pr(n, "dev", "t1", "shop", "passing") };
        for (what, how, since) in [("taken over", "taken", false), ("a draft", "draft", false), ("dismissed", "dismiss", false), ("its space closed", "space", false), ("another since", "taken", true)] {
            let mut b = Book::default();
            let id = b.sync_merges(&[own(7), own(8)], MIN).fresh[0].clone();
            b.open[0].told = true;
            let gone = |n: u64| Pr { waiting: how != "taken", draft: how == "draft", checks: crate::prs::Checks { state: "failing".into(), ..Default::default() }, ..own(n) };
            match how {
                "dismiss" => drop(b.dismiss(&id, 2 * MIN).unwrap()),
                "space" => drop(b.space_over("shop", true, 2 * MIN)),
                _ => drop(b.sync_merges(&[gone(7), gone(8)], 2 * MIN)),
            }
            assert!(b.open.is_empty(), "{what}");
            // (Much later: under its key it would be another card by then.)
            let at = 3 * AGAIN_MS;
            let mut now = vec![gone(7), gone(8)];
            if since {
                now.push(own(9));
                b.sync_merges(&now, at);
            }
            let d = b.hold_over(&id, &now[..2], "not  before Jo has seen it", "mac", at + 1).unwrap();
            assert_eq!((d.id.as_str(), d.state, d.closed_ms, d.again.is_none() && d.told, d.hold.as_ref().unwrap().reason.as_str()), (id.as_str(), State::Open, None, true, "not before Jo has seen it"), "{what}");
            for at in [at + 2, at + MIN] {
                assert!(looks(&mut b, &now, at).is_empty(), "{what}");
                assert!(b.came_back.is_empty() && b.find(&id).unwrap().held(), "{what}: {:?}", b.came_back);
            }
            let cards = |b: &Book| b.open.iter().map(|d| (d.id == id, d.held(), d.prs.iter().map(|p| p.number).collect::<Vec<_>>())).collect::<Vec<_>>();
            let mut want = vec![(true, true, vec![7, 8])];
            if since {
                want.insert(0, (false, false, vec![9]));
            }
            assert_eq!(cards(&b), want, "{what}");
            // Let go, with its PRs the user's: in front of them.
            b.unhold(&id, "you let it go from hold", at + 2 * MIN).unwrap();
            let theirs: Vec<Pr> = now.iter().map(|p| own(p.number)).collect();
            looks(&mut b, &theirs, at + 3 * MIN);
            assert_eq!(cards(&b), if since { vec![(false, false, vec![7, 8, 9])] } else { vec![(true, false, vec![7, 8])] }, "{what}");
        }
    }

    /// "Don't merge #7 yet", said in the chat, wherever #7 stands: on hold with those words, on a card of its own, and what
    /// it was on a card with stays as it is. Neither counted nor said, also with another PR of its space that comes later.
    /// It comes back as any card on hold does. They say it may go in: nothing holds it here, and the rest is as it was.
    #[test]
    fn one_pr_is_put_on_hold_wherever_it_stands() {
        let own = |n: u64| Pr { waiting: true, head_sha: "s1".into(), ..pr(n, "dev", "t1", "shop", "passing") };
        let cards = |b: &Book| {
            let mut l: Vec<_> = b.open.iter().map(|d| (d.prs.iter().map(|p| p.number).collect::<Vec<_>>(), d.hold.as_ref().map(|h| h.reason.clone()))).collect();
            l.sort();
            l
        };
        let said = |s: &str| Some(s.to_string());
        for case in ["no card", "a draft", "alone", "with another", "on hold with another", "on hold alone", "dismissed"] {
            let of = |n: u64| Pr { waiting: n != 7 || case != "no card", draft: n == 7 && case == "a draft", ..own(n) };
            let mut now = vec![of(7)];
            if case.contains("another") {
                now.push(of(8));
            }
            let mut b = Book::default();
            let fresh = b.sync_merges(&now, MIN).fresh;
            b.open.iter_mut().for_each(|d| d.told = true);
            match case {
                "on hold with another" | "on hold alone" => drop(b.hold(&fresh[0], "after lunch", "mac", 2 * MIN).unwrap()),
                "dismissed" => drop(b.dismiss(&fresh[0], 2 * MIN).unwrap()),
                _ => (),
            }
            let d = b.hold_pr(&now[0], "don't merge  #7 yet", "tower-shop", 3 * MIN).unwrap();
            let title = if case == "a draft" { "Not ready to merge: PR #7 into dev (o/app)" } else { "Merge PR #7 into dev (o/app)" };
            assert_eq!((d.hold.as_ref().unwrap().by.as_str(), d.title.as_str(), d.again), ("tower-shop", title, None), "{case}");
            assert_eq!(fresh.first() == Some(&d.id), case.contains("alone"), "{case}: the card it had alone is that one");
            let words = said("don't merge #7 yet");
            let mut want = vec![(vec![7], words.clone())];
            match case {
                "with another" => want.push((vec![8], None)),
                "on hold with another" => want.push((vec![8], said("after lunch"))),
                _ => (),
            }
            assert_eq!(cards(&b), want, "{case}: at once");
            for at in [4, 5] {
                assert!(looks(&mut b, &now, at * MIN).is_empty() && b.came_back.is_empty(), "{case}: {:?}", b.came_back);
                assert_eq!(cards(&b), want, "{case}");
            }
            // Said once more, it is the same card, with the newer words.
            assert_eq!(b.hold_pr(&now[0], "don't merge #7 before Friday", "tower-shop", 6 * MIN).unwrap().id, d.id, "{case}");
            want[0].1 = said("don't merge #7 before Friday");
            // Another one waits by now: a card of its own, or on the one that is open.
            now.push(of(9));
            looks(&mut b, &now, 7 * MIN);
            match case {
                "with another" => want[1].0.push(9),
                _ => want.push((vec![9], None)),
            }
            assert_eq!(cards(&b), want, "{case}: another one came");
            assert!(b.came_back.is_empty(), "{case}: {:?}", b.came_back);
            // They say it may go in: only that. (Its PR is theirs to press here.)
            let gone = b.unhold_pr("o/app#7", 8 * MIN);
            assert_eq!(gone.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), [d.id.as_str()], "{case}");
            assert!(b.came_back.is_empty(), "{case}: they said it");
            now[0] = own(7);
            looks(&mut b, &now, 9 * MIN);
            let want: &[(Vec<u64>, Option<String>)] = match case {
                "with another" => &[(vec![7, 8, 9], None)],
                "on hold with another" => &[(vec![7, 9], None), (vec![8], said("after lunch"))],
                _ => &[(vec![7, 9], None)],
            };
            assert_eq!(cards(&b), want, "{case}: let go");
        }
    }

    /// One of two on a card on hold may go in: the other stays on hold, with the user's words, and neither look nor a new
    /// PR changes that. Let go too, it is on its space's card: the one there, or its own, when that has gone in.
    #[test]
    fn one_of_two_on_hold_may_go_in() {
        let own = |n: u64| Pr { waiting: true, head_sha: "s1".into(), ..pr(n, "dev", "t1", "shop", "passing") };
        let merged = |n: u64| Pr { state: "merged".into(), waiting: false, ..own(n) };
        for (what, before, after, own_card, left) in [
            ("the other went in first", merged(7), merged(7), true, vec![8]),
            ("it goes in as this one is let go", own(7), merged(7), false, vec![8]),
            ("both wait for the user", own(7), own(7), false, vec![7, 8]),
        ] {
            let mut b = Book::default();
            let id = b.sync_merges(&[own(7), own(8)], MIN).fresh[0].clone();
            b.hold(&id, "after lunch", "mac", 2 * MIN).unwrap();
            assert!(b.unhold_pr("o/app#7", 3 * MIN).is_empty() && b.unhold_pr("o/app#9", 3 * MIN).is_empty());
            let on = |b: &Book, held: bool| b.open.iter().filter(|d| d.held() == held).map(|d| (d.id == id, d.prs.iter().map(|p| p.number).collect::<Vec<_>>())).collect::<Vec<_>>();
            for at in [4, 5] {
                looks(&mut b, &[own(7), own(8)], at * MIN);
                assert_eq!((on(&b, true), on(&b, false)), (vec![(true, vec![8])], vec![(false, vec![7])]));
            }
            looks(&mut b, &[before, own(8)], 6 * MIN);
            assert_eq!(on(&b, true), [(true, vec![8])], "{what}");
            assert_eq!(b.unhold_pr("o/app#8", 7 * MIN).len(), 1);
            for at in [8, 9] {
                let over = looks(&mut b, &[after.clone(), own(8)], at * MIN);
                assert_eq!((on(&b, false), on(&b, true)), (vec![(own_card, left.clone())], vec![]), "{what}");
                assert_eq!(b.open[0].key, merge_key(Some("shop"), "o/app"), "{what}");
                // (Its own card went into that one: closed, as nobody's doing.)
                let went: Vec<_> = over.iter().filter(|d| d.id == id).map(|d| (d.state, d.held(), d.answer.as_str())).collect();
                assert_eq!(went, if own_card || at > 8 { vec![] } else { vec![(State::Stopped, false, "")] }, "{what}");
            }
            assert!(b.came_back.is_empty(), "{what}: {:?}", b.came_back);
        }
    }

    /// Open again as the word comes, or on hold already on another card: that is the one.
    #[test]
    fn a_hold_on_a_card_that_went_goes_to_the_card_that_has_it() {
        let own = |n: u64| Pr { waiting: true, ..pr(n, "dev", "t1", "shop", "passing") };
        let mut b = Book::default();
        let id = b.sync_merges(&[own(7)], MIN).fresh[0].clone();
        assert_eq!(b.hold_over(&id, &[own(7)], "not now", "mac", 2 * MIN).unwrap().id, id);
        b.unhold(&id, "", 3 * MIN).unwrap();
        b.sync_merges(&[Pr { waiting: false, ..own(7) }], 4 * MIN);
        let later = 5 * AGAIN_MS;
        let other = b.sync_merges(&[own(7)], later).fresh[0].clone();
        b.hold(&other, "not now", "phone:p1", later + 1).unwrap();
        let d = b.hold_over(&id, &[own(7)], "after the boats are in", "mac", later + 2).unwrap();
        assert_eq!((d.id.as_str(), d.hold.unwrap().reason.as_str(), b.open.len()), (other.as_str(), "after the boats are in", 1));
        assert_ne!(id, other);
        assert!(b.hold_over("d000000000000", &[own(7)], "", "mac", later + 3).is_ok_and(|d| d.id == other) && b.hold_over("d000000000000", &[own(8)], "", "mac", later + 4).is_err());
    }

    /// The card that went had two PRs, and only one of them is on another card on hold by now: the other one is held on the
    /// card that went. Each has a card to press on, none is on two, and one that waits on a card of its own stays there.
    #[test]
    fn a_hold_on_a_card_that_went_leaves_none_of_its_prs_without_a_card() {
        let own = |n: u64| Pr { waiting: true, ..pr(n, "dev", "t1", "shop", "passing") };
        for dismissed in [true, false] {
            let mut b = Book::default();
            let id = b.sync_merges(&[own(7), own(8)], MIN).fresh[0].clone();
            if dismissed {
                b.dismiss(&id, 2 * MIN).unwrap();
            }
            b.sync_merges(&[Pr { waiting: false, ..own(7) }, Pr { waiting: dismissed, ..own(8) }], 3 * MIN);
            let at = 5 * AGAIN_MS;
            let there = if dismissed { vec![own(7), own(8), own(9)] } else { vec![own(7), own(9)] };
            let other = b.sync_merges(&there, at).fresh[0].clone();
            b.hold(&other, "not now", "mac", at + 1).unwrap();
            let d = b.hold_over(&id, &[own(7), own(8)], "not yet", "mac", at + 2).unwrap();
            assert_eq!(d.id, other, "{dismissed}");
            b.sync_merges(&[own(7), own(8), own(9)], at + MIN);
            let mut cards: Vec<(bool, String, Vec<u64>)> = b.open.iter().map(|d| (d.held(), d.hold.as_ref().unwrap().reason.clone(), d.prs.iter().map(|p| p.number).collect())).collect();
            cards.sort_by_key(|c| c.2.clone());
            assert_eq!(cards, [(true, "not yet".to_string(), vec![7, 9]), (true, "not yet".to_string(), vec![8])], "{dismissed}");
            // (Said once more: nothing changes.)
            b.hold_over(&id, &[own(7), own(8)], "not yet", "mac", at + 2 * MIN).unwrap();
            assert_eq!(b.open.len(), 2, "{dismissed}");
        }
    }

    /// A hold that the PRs' file still lacks ends with a press for that PR, and only with one that came after it.
    #[test]
    fn a_press_ends_only_the_kept_holds_before_it() {
        let mark = |since_ms| Mark { since_ms, wiped: false };
        let mut b = Book { marks_owed: [("o/r#7".to_string(), mark(5)), ("o/r#8".to_string(), mark(5)), ("o/r#9".to_string(), mark(7))].into(), ..Default::default() };
        b.pressed(&["o/r#7".into(), "o/r#9".into()], 6);
        assert_eq!(b.marks_owed.keys().map(String::as_str).collect::<Vec<_>>(), ["o/r#8", "o/r#9"]);
        b.unhold_pr("o/r#9", 8);
        assert_eq!(b.marks_owed.keys().map(String::as_str).collect::<Vec<_>>(), ["o/r#8"]);
    }

    /// That an answer didn't go in is on its card until one does. What else the card says stays.
    #[test]
    fn an_answer_that_goes_in_ends_the_line_about_one_that_did_not() {
        let mut b = Book { open: vec![Decision { id: "d1".into(), ..Default::default() }], ..Default::default() };
        let line = |b: &Book| b.open[0].again.as_ref().map(|a| a.why.clone());
        b.answer_stopped("d1", "shop", "the prompt on screen isn't this one.", 5);
        assert_eq!(line(&b).as_deref(), Some("Your answer to shop didn't go in (the prompt on screen isn't this one)"));
        b.answer_went_in("d1");
        assert_eq!(line(&b), None);
        b.say_on("d1", "It may be answered already, a tower wrote there.", 6);
        b.answer_went_in("d1");
        assert!(line(&b).is_some());
    }

    /// What brings it back while its PR isn't ready is kept until it is: its session writes of it, a tower lets it go,
    /// a PR that it waited for merges.
    #[test]
    fn what_brings_a_held_merge_back_waits_until_its_pr_is_ready() {
        let own = |draft: bool| Pr { draft, waiting: true, ..pr(7, "dev", "t1", "shop", "passing") };
        let other = |state: &str| Pr { state: state.into(), waiting: false, ..pr(9, "dev", "t2", "yard", "passing") };
        for merged in [false, true] {
            let mut b = Book::default();
            let id = b.sync_merges(&[own(false), other("open")], MIN).fresh[0].clone();
            b.hold(&id, if merged { "after #9" } else { "not now" }, "mac", 2 * MIN).unwrap();
            looks(&mut b, &[own(true), other("open")], 3 * MIN);
            if !merged {
                assert!(b.comes_back(&id, "s-t1 posted about it: the boats are in", 4 * MIN).unwrap().held());
            }
            looks(&mut b, &[own(true), other("merged")], 5 * MIN);
            assert!(b.find(&id).unwrap().held() && b.came_back.is_empty(), "{merged}");
            looks(&mut b, &[own(false), other("merged")], 6 * MIN);
            let why = if merged { "PR #9 merged, which it waited for" } else { "s-t1 posted about it: the boats are in" };
            assert_eq!(b.came_back, [(id.clone(), why.to_string())]);
            assert!(!b.find(&id).unwrap().held());
        }
    }

    /// Its PR merged or closed all the same: over, and it says how. Of several, it comes back and says so of that one.
    /// A PR the tower doesn't know at the moment is neither.
    #[test]
    fn a_held_merge_that_ends_elsewhere_says_how() {
        let open = |n: u64| Pr { waiting: true, ..pr(n, "dev", "t1", "shop", "passing") };
        let ended = |n: u64, state: &str, by: Option<&str>| Pr { state: state.into(), waiting: false, merged_by: by.map(Into::into), ..open(n) };
        let held = |prs: &[Pr]| {
            let mut b = Book::default();
            let id = b.sync_merges(prs, MIN).fresh[0].clone();
            b.hold(&id, "not now", "mac", 2 * MIN).unwrap();
            (b, id)
        };
        for (state, by, how, over) in [
            ("merged", Some("github"), "PR #7 was merged on GitHub", State::Answered),
            ("merged", None, "PR #7 was merged on GitHub", State::Answered),
            ("merged", Some("phone:p1"), "you merged PR #7", State::Answered),
            ("merged", Some("tower"), "PR #7 was on its way in already when it was put on hold", State::Answered),
            ("closed", None, "PR #7 was closed on GitHub, not merged", State::Stopped),
        ] {
            let (mut b, id) = held(&[open(7)]);
            let closed = looks(&mut b, &[ended(7, state, by)], 3 * MIN);
            assert!(matches!(&closed[..], [d] if d.id == id && d.held() && d.answer == how && d.state == over), "{closed:?}");
            let (mut b, id) = held(&[open(7), open(8)]);
            assert!(looks(&mut b, &[ended(7, state, by), open(8)], 3 * MIN).is_empty());
            assert_eq!(b.came_back, [(id.clone(), how.to_string())]);
            assert_eq!(b.find(&id).unwrap().prs.iter().map(|p| p.number).collect::<Vec<_>>(), [8]);
        }
        for known in [vec![], vec![open(8)]] {
            let (mut b, id) = held(&[open(7), open(8)]);
            assert!(looks(&mut b, &known, 3 * MIN).is_empty());
            let mut keys = b.held_merge_prs();
            keys.sort();
            assert_eq!((keys.len(), b.find(&id).unwrap().held()), (2, true), "{keys:?}");
        }
        // One that wasn't on hold ends as ever.
        let mut b = Book::default();
        b.sync_merges(&[open(7)], MIN);
        assert_eq!(looks(&mut b, &[ended(7, "merged", Some("github"))], 2 * MIN)[0].answer, "merged");
    }

    /// The tower closes a space that has nothing else open. A merge on hold there, or back from it, stays the user's,
    /// and so does the new card of a PR that was on hold (something was pushed to it since, say).
    #[test]
    fn a_held_merge_outlives_its_space() {
        for how in ["held", "back", "marked", "open"] {
            let mut b = Book::default();
            let p = Pr { waiting: true, held_ms: (how == "marked").then_some(1), ..pr(7, "dev", "t1", "shop", "passing") };
            let id = b.sync_merges(std::slice::from_ref(&p), MIN).fresh[0].clone();
            if ["held", "back"].contains(&how) {
                b.hold(&id, "not before Monday", "mac", 2 * MIN).unwrap();
            }
            if how == "back" {
                b.unhold(&id, "it is Monday", 3 * MIN).unwrap();
            }
            let over = b.space_over("Shop", true, 4 * MIN).closed.len();
            looks(&mut b, &[p], 5 * MIN);
            assert_eq!((over, b.open.len()), if how == "open" { (1, 0) } else { (0, 1) }, "{how}");
        }
    }

    /// A press ends the hold of the card it is for, when that is older.
    #[test]
    fn a_press_ends_only_an_older_hold_of_its_own_card() {
        for (keys, at, ends) in [(["o/app#7"], 2 * MIN, true), (["o/app#7"], 2 * MIN - 1, false), (["o/app#8"], 3 * MIN, false)] {
            let mut b = Book::default();
            let id = b.sync_merges(&[Pr { waiting: true, ..pr(7, "dev", "t1", "shop", "passing") }], MIN).fresh[0].clone();
            b.hold(&id, "not now", "mac", 2 * MIN).unwrap();
            assert_eq!((b.pressed(&keys.map(String::from), at).len(), b.find(&id).unwrap().held()), (usize::from(ends), !ends), "{keys:?} {at}");
            assert!(b.came_back.is_empty(), "they did it: nobody is told");
        }
    }

    /// Held in the main tower's chat, on the user's words: theirs like any other, and it comes back as any other does.
    #[test]
    fn a_hold_by_the_main_tower_on_the_users_words_is_theirs() {
        let mut b = Book::default();
        let p = Pr { head_sha: "aaa".into(), waiting: true, ..pr(7, "dev", "t1", "shop", "passing") };
        let id = b.sync_merges(std::slice::from_ref(&p), MIN).fresh[0].clone();
        assert!(!b.hold(&id, "not before Jo has seen it", "tower", 2 * MIN).unwrap().held_by_itself());
        looks(&mut b, &[Pr { head_sha: "bbb".into(), ..p }], 3 * MIN);
        assert_eq!(b.came_back, [(id, "PR #7 has new commits".to_string())]);
    }

    #[test]
    fn a_long_title_shows_its_decision_and_the_rest_leads_its_detail() {
        assert_eq!(short_title("Merge PR #1578 into dev (eyzhub/eyz-mediaroom-serverless)"), ("Merge PR #1578 into dev (eyzhub/eyz-mediaroom-serverless)".to_string(), String::new()));
        let long = "Should the backend session turn the notification settings flag on in production for EYZMEDIA now? #1562 and the dashboard release are live, and with the flag off people keep getting every email.";
        let (t, rest) = short_title(long);
        assert_eq!(t, "Should the backend session turn the notification settings flag on in production for EYZMEDIA now?");
        assert!(rest.starts_with("#1562 and the dashboard release are live"));
        let flat = "a ".repeat(30) + &"word ".repeat(40);
        let (t, rest) = short_title(&flat);
        assert!(t.ends_with('…') && t.chars().count() <= TITLE_CHARS + 1 && rest.starts_with('…'), "{t} | {rest}");
        let d = Decision { title: long.into(), detail: "More below.".into(), ..Default::default() };
        let v = d.view(false);
        assert_eq!(v["title"], "Should the backend session turn the notification settings flag on in production for EYZMEDIA now?");
        assert!(v["detail"].as_str().unwrap().starts_with("#1562 and the dashboard") && v["detail"].as_str().unwrap().ends_with("\n\nMore below."));
        assert_eq!(v["title_full"], long);
    }

    /// t1mv raised "#1578 waits for your merge" twice while the tower had no
    /// merge card for it (its turn ends never registered). Once the PR is
    /// tracked, its merge card is what the user answers: the raise goes into
    /// it (its words as the card's detail), and a raise again joins it.
    #[test]
    fn a_merge_raise_goes_into_its_prs_merge_card() {
        let mut b = Book::default();
        let link = "https://github.com/eyzhub/eyz-mediaroom-serverless/pull/1578 into dev. Adds a staff upload route.";
        let line = "MediaRoom PR #1578 into dev waits for your merge: support staff can attach pictures and PDFs to replies.";
        let r = b.raise(merge_raise(SPACE, "t1mv", line, link), MIN);
        assert!(r.fresh);
        // The PR is tracked now: its merge card comes, and the raise is in it.
        let prs = vec![their_pr("eyzhub/eyz-mediaroom-serverless", 1578, "t1mv", SPACE)];
        let ch = b.sync_merges(&prs, 2 * MIN);
        assert_eq!(ch.fresh.len(), 1, "the tower's own merge card");
        let merge = b.find(&ch.fresh[0]).unwrap().clone();
        assert_eq!(merge.kind, Kind::Merge);
        assert_eq!(merge.detail, link, "what the session said of it, on the card the user merges from");
        let raised = b.closed.iter().find(|d| d.id == r.id).expect("the raise is over");
        assert_eq!((raised.state, raised.answer.clone()), (State::Stopped, format!("in the merge card {}", merge.id)));
        assert!(ch.closed.iter().any(|d| d.id == r.id));
        // Raised once more (the session didn't hear back): the same merge card, not a third card.
        let again = b.raise(merge_raise(SPACE, "t1mv", "MediaRoom PR #1578 into dev waits for your merge. A customer is waiting on it.", link), 3 * MIN);
        assert_eq!((again.id.clone(), again.fresh, again.folded), (merge.id.clone(), false, true));
        assert_eq!(b.open.len(), 1);
        // A raise without a link, by its number among its session's PRs, the same.
        b.sync_merges(&prs, 4 * MIN);
        let bare = b.raise(merge_raise(SPACE, "t1mv", "PR #1578 still waits for your merge", ""), 5 * MIN);
        assert_eq!(bare.id, merge.id);
    }

    /// #158 (25 Nov): the space's tower raised t22g's merge while its review
    /// ran; the raise left the queue (held for the merge card) and nobody was
    /// told, so it was raised again. Each answer now says where it went.
    #[test]
    fn a_merge_raise_says_it_waits_for_its_prs_merge_card_and_where_it_went() {
        let mut b = Book::default();
        let title = "Merge PR #158 into entitlment (sooner-app-web): German labels for the menu button and the skip link on /de pages";
        let detail = "eyzhub/sooner-app-web#158, commit 46eb605, base entitlment. https://github.com/eyzhub/sooner-app-web/pull/158 Translations only.";
        let r = b.raise(merge_raise(SPACE, "t22g", title, detail), MIN);
        // Under review: no merge card, the raise held for it, and the answer says so.
        let mut p = their_pr("eyzhub/sooner-app-web", 158, "t22g", SPACE);
        p.review = Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() });
        b.sync_merges(std::slice::from_ref(&p), 2 * MIN);
        let d = b.find(&r.id).unwrap().clone();
        assert_eq!(d.hold.as_ref().map(|h| h.reason.as_str()), Some(MERGE_RAISE_WAITS));
        let held = merge_raise_reply(&d, None).expect("a reply");
        assert!(held.starts_with("Not shown to the user yet, on purpose: the merge of PR eyzhub/sooner-app-web#158 is asked on its merge card, which the tower makes once its review agrees"), "{held}");
        assert!(held.ends_with("don't raise it again."));
        // Raised again while it waits, with more to say: it waits too, and the same answer.
        let again = b.raise(merge_raise(SPACE, "t22g", title, &format!("{detail} Still open.")), 3 * MIN);
        assert!(again.id != r.id && b.open.iter().all(Decision::held));
        assert_eq!(merge_raise_reply(b.find(&again.id).unwrap(), None), Some(held));
        // The review agrees: its merge card comes, the raise goes into it, and its answer names the card.
        p.review = Some(crate::reviews::Brief { status: "agreed".into(), ..Default::default() });
        let ch = b.sync_merges(std::slice::from_ref(&p), 4 * MIN);
        let card = ch.fresh.first().cloned().expect("its merge card");
        assert_eq!(b.open.iter().map(|d| &d.id).collect::<Vec<_>>(), [&card], "both went into it");
        let over = b.closed.iter().find(|c| c.id == r.id).unwrap().clone();
        let went = merge_raise_reply(&over, Some(&over.answer)).unwrap();
        assert_eq!(went, format!("Not raised on its own: the merge of PR eyzhub/sooner-app-web#158 is asked on its merge card ({card}), in front of the user already, and this raise went into it. The user's answer comes from that card. Nothing more to do for it: don't raise it again."));
        // Merged, or another kind of raise: said so, or nothing to add.
        assert!(merge_raise_reply(&over, Some("merged")).unwrap().starts_with("PR eyzhub/sooner-app-web#158 is merged already"));
        let other = b.raise(Raise { by_tower: true, space: Some(SPACE.into()), who: who("t22g"), why: "deploy".into(), text: "Deploy the German labels to production?".into(), detail: String::new(), options: vec![] }, 5 * MIN);
        assert_eq!(merge_raise_reply(b.find(&other.id).unwrap(), None), None);
    }

    #[test]
    fn a_merge_card_the_user_holds_is_the_only_held_merge() {
        let mut b = Book::default();
        let p = their_pr("eyzhub/sooner-app-web", 160, "t221", SPACE);
        // A session's merge raise the tower holds for the card: no merge card is held.
        b.raise(merge_raise(SPACE, "t221", "Merge PR #160 into entitlment", "https://github.com/eyzhub/sooner-app-web/pull/160"), MIN);
        let card = b.sync_merges(std::slice::from_ref(&p), 2 * MIN).fresh[0].clone();
        assert!(b.held_merge_prs().is_empty());
        // The user holds its merge card: that PR is held.
        b.hold(&card, "after the release", "mac", 3 * MIN).unwrap();
        assert_eq!(b.held_merge_prs(), ["eyzhub/sooner-app-web#160"]);
    }

    /// #116: t1mz raised its merge before its review was done (no merge card
    /// yet); the user merged it from the phone, the merge card closed, and
    /// the raise stayed until the session dismissed it itself.
    #[test]
    fn a_merge_raise_ends_when_its_pr_merges() {
        let mut b = Book::default();
        let r = b.raise(
            merge_raise(SPACE, "t1mz", "Sooner PR #116 into entitlment waits for your merge", "https://github.com/eyzhub/sooner-app-web/pull/116 into entitlment."),
            MIN,
        );
        // Still under review: no merge card, and the raise stays.
        let mut p = their_pr("eyzhub/sooner-app-web", 116, "t1mz", SPACE);
        p.review = Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() });
        assert!(b.sync_merges(std::slice::from_ref(&p), 2 * MIN).fresh.is_empty());
        assert!(b.find(&r.id).is_some_and(|d| d.closed_ms.is_none()));
        // Merged: the raise is over with it, answered "merged" as a merge card is.
        p.state = "merged".into();
        let ch = b.sync_merges(&[p.clone()], 3 * MIN);
        let raised = b.closed.iter().find(|d| d.id == r.id).expect("over");
        assert_eq!((raised.state, raised.answer.as_str()), (State::Answered, "merged"));
        assert!(ch.closed.iter().any(|d| d.id == r.id));
        // One closed without a merge: over as stopped.
        let r2 = b.raise(merge_raise(SPACE, "t1mz", "PR #117 waits for your merge", "https://github.com/eyzhub/sooner-app-web/pull/117"), 4 * MIN);
        let closed = Pr { state: "closed".into(), ..their_pr("eyzhub/sooner-app-web", 117, "t1mz", SPACE) };
        b.sync_merges(&[p, closed], 5 * MIN);
        assert_eq!(b.closed.iter().find(|d| d.id == r2.id).map(|d| d.state), Some(State::Stopped));
    }

    /// #962's raise names #1578 too ("after MediaRoom #1578"): it is eyzflow's
    /// own merge, never folded into MediaRoom's card, with or without a link.
    #[test]
    fn a_merge_raise_naming_another_pr_is_its_own() {
        let mut b = Book::default();
        let prs = vec![their_pr("eyzhub/eyz-mediaroom-serverless", 1578, "t1mv", SPACE)];
        let merge = b.sync_merges(&prs, MIN).fresh[0].clone();
        let line = "eyzflow PR #962 into dev waits for your merge, after MediaRoom #1578: the paperclip in the support inbox.";
        let linked = b.raise(merge_raise(SPACE, "t1n0", line, "https://github.com/eyzhub/eyzflow/pull/962 into dev. Merge #1578 first."), 2 * MIN);
        assert!(linked.fresh && linked.id != merge, "its own card");
        let bare = b.raise(merge_raise(SPACE, "t1n0", "eyzflow #962 waits for your merge, after #1578", ""), 3 * MIN);
        assert!(bare.fresh && bare.id != merge && bare.id != linked.id);
        // And MediaRoom's card settles nothing of eyzflow's.
        b.sync_merges(&prs, 4 * MIN);
        assert!(b.open.iter().any(|d| d.id == linked.id) && b.open.iter().any(|d| d.id == bare.id));
    }

    /// The report's second worry: a space named after another plus " › …"
    /// (a bug spun out of it) is another space. #115's raise there and
    /// #1578's here are two cards, and answering one leaves the other.
    #[test]
    fn a_spun_out_space_is_never_its_sources_decision() {
        let mut b = Book::default();
        let mediaroom = b.raise(merge_raise(SPACE, "t1mv", "MediaRoom PR #1578 into dev waits for your merge", "https://github.com/eyzhub/eyz-mediaroom-serverless/pull/1578"), MIN);
        let sooner = b.raise(merge_raise(BUG_SPACE, "t1n4", "PR #115 in sooner-app-web, into entitlment, waits for your merge", "PR https://github.com/eyzhub/sooner-app-web/pull/115"), 2 * MIN);
        assert_ne!(mediaroom.id, sooner.id);
        assert_ne!(raise_key(Some(SPACE), "x"), raise_key(Some(BUG_SPACE), "x"));
        let answered = b.answered(&sooner.id, "go ahead", 3 * MIN).unwrap();
        assert_eq!(answered.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), ["t1n4"], "the answer is t1n4's only");
        assert!(b.open.iter().any(|d| d.id == mediaroom.id), "#1578's card stays");
        // The same number in both spaces: each raise is its own space's, and so is each merge card.
        let prs = vec![their_pr("eyzhub/sooner-app-web", 115, "t1n4", BUG_SPACE)];
        let card = b.sync_merges(&prs, 4 * MIN).fresh[0].clone();
        let here = b.raise(merge_raise(SPACE, "t1mz", "PR #115 waits for your merge", ""), 5 * MIN);
        assert!(here.fresh && here.id != card, "a raise here is not the bug space's merge card");
    }

    /// `tower decisions --all` said `answer: null` for cards answered "go
    /// ahead": a closed one says what it was answered with, and when.
    #[test]
    fn a_closed_decision_says_how_it_ended() {
        let mut b = Book::default();
        let r = b.raise(merge_raise(SPACE, "t1mv", "MediaRoom PR #1578 into dev waits for your merge", ""), MIN);
        let open = b.find(&r.id).unwrap().view(false);
        assert_eq!((open["answer"].clone(), open["closed_ms"].clone()), (Value::Null, Value::Null));
        let d = b.answered(&r.id, "go ahead", 2 * MIN).unwrap();
        let v = d.view(false);
        assert_eq!((v["state"].as_str(), v["answer"].as_str(), v["closed_ms"].as_u64()), (Some("answered"), Some("go ahead"), Some(2 * MIN)));
        assert!(d.row().ends_with("-> answered: go ahead"), "{}", d.row());
    }

    /// A tower takes back what it alone raised, with a reason; everything else stays the user's.
    #[test]
    fn a_tower_takes_back_only_its_own_raise() {
        let raise = |text: &str| Raise { space: Some("Shop".into()), who: Some(Who::new("t1", "api")), why: "design".into(), text: text.into(), ..Default::default() };
        let mut b = Book::default();
        let id = b.raise(raise("Tabs or a sidebar?"), 1).id;
        b.note_raiser(&id, "tower-shop", false);
        b.note_raiser(&id, "tower-shop", false);
        let no = |b: &mut Book, id: &str, who: &str, why: &str| {
            let before = b.clone();
            let e = b.take_back(id, who, why, 9).unwrap_err();
            assert_eq!(*b, before, "nothing changes: {e}");
            assert!(e.starts_with("Not taken back: ") && e.ends_with('.') && e.matches(". ").count() == 0, "one sentence: {e}");
            e
        };
        assert!(no(&mut b, &id, "tower-shop", "  ").contains("--why"));
        assert!(no(&mut b, &id, "tower", "it is moot").contains("tower-shop raised it"));
        assert!(no(&mut b, "d000000000000", "tower-shop", "it is moot").contains("no decision"));
        let d = b.take_back(&id, "tower-shop", "the page was  dropped", 9).unwrap();
        assert_eq!((d.state, d.by.as_str(), d.answer.as_str(), d.closed_ms), (State::Stopped, "tower-shop", "taken back: the page was dropped", Some(9)));
        assert!(b.open.is_empty() && d.row().contains("taken back: the page was dropped (by tower-shop)"), "{}", d.row());
        assert!(no(&mut b, &id, "tower-shop", "again").contains("stopped already"));

        // Raised by another too, by nobody the tower knows (from before it noted that), or by a session.
        let two = b.raise(raise("Which logo?"), 20).id;
        b.note_raiser(&two, "tower-shop", false);
        b.note_raiser(&two, "t1", false);
        assert!(no(&mut b, &two, "tower-shop", "it is moot").contains("t1 raised it"));
        let old = b.raise(raise("Which font?"), 21).id;
        assert!(no(&mut b, &old, "tower-shop", "it is moot").contains("no tower is known"));
        let joined = b.raise(raise("Which font?"), 21);
        assert!(!joined.fresh && joined.id == old);
        b.note_raiser(&old, "tower-shop", !joined.fresh);
        assert!(no(&mut b, &old, "tower-shop", "it is moot").contains("somebody else raised it"));

        // The user has it in hand: on hold, or answering.
        let held = b.raise(raise("Which colour?"), 22).id;
        b.note_raiser(&held, "tower-shop", false);
        b.hold(&held, "after the fair", "mac", 23).unwrap();
        assert!(no(&mut b, &held, "tower-shop", "it is moot").contains("on hold"));
        // Told to the main tower, which held it: its name is the one the tower's own holds have.
        let main = b.raise(raise("Which paper?"), 23).id;
        b.note_raiser(&main, "tower", false);
        b.hold(&main, "after the fair", "tower", 24).unwrap();
        assert!(no(&mut b, &main, "tower", "it is moot").contains("on hold"));
        // The tower's own wait for a merge card is none of theirs: taken back, and the PR's card comes all the same.
        let merge = Raise { why: "merge".into(), text: "Merge PR #7 of o/app into dev?".into(), ..raise("") };
        let m = b.raise(merge, 25).id;
        b.note_raiser(&m, "tower-shop", false);
        assert!(b.find(&m).unwrap().hold.is_some());
        b.take_back(&m, "tower-shop", "it raised a merge itself", 26).unwrap();
        b.sync_merges(&[pr(7, "dev", "t1", "Shop", "passing")], 27);
        let card = b.open.iter().find(|d| d.kind == Kind::Merge).expect("the PR's merge card").id.clone();
        assert!(no(&mut b, &card, "tower-shop", "it is moot").contains("merge card"));
        let going = b.raise(raise("Which size?"), 24).id;
        b.note_raiser(&going, "tower-shop", false);
        b.open.iter_mut().find(|d| d.id == going).unwrap().state = State::Answering;
        assert!(no(&mut b, &going, "tower-shop", "it is moot").contains("on its way"));

        // Every other kind, whoever is said to have raised it.
        for kind in [Kind::Merge, Kind::Question, Kind::Permission, Kind::Failed, Kind::Blocked] {
            let x = b.raise(raise(&format!("Is it {}?", kind.word())), 30).id;
            b.note_raiser(&x, "tower-shop", false);
            b.open.iter_mut().find(|d| d.id == x).unwrap().kind = kind;
            let e = no(&mut b, &x, "tower-shop", "it is moot");
            assert!(e.contains(if kind == Kind::Merge { "merge card" } else { "no tower raised it" }), "{e}");
        }

        // Moot, taken back, and needed again a moment later: the same card, which says how it ended.
        let again = b.raise(raise("Tabs or a sidebar?"), 31);
        let d = b.find(&again.id).unwrap();
        assert!(d.raised_by.is_empty() && d.by.is_empty() && d.again.as_ref().is_some_and(|a| a.why.contains("the page was dropped")), "{d:?}");
    }

    /// The one with a wish of its own came first, so its line and its button are the card. A yes to them
    /// names whose it is, and says to the other that it is no yes to anything of its own.
    #[test]
    fn a_yes_on_an_account_wide_card_is_for_what_it_quotes() {
        let raise = |a: &str, ask: &str, label: &str, sends: &str| Raise { by_tower: true, who: who(a), why: "money".into(), text: format!("GitHub Actions billing: the payment failed and no job starts. {ask}"), options: vec![Opt { label: label.into(), text: sends.into(), ..Default::default() }], ..Default::default() };
        let mut b = Book::default();
        let card = b.raise(raise("t2", "Merge #14 without its checks?", "Merge without checks", "Merge #14 now, without waiting for its checks."), MIN);
        assert_eq!(b.raise(raise("t1", "Fix the billing?", "Fixed it", ""), 2 * MIN).id, card.id);
        let Act::Send { to, text, .. } = act(b.find(&card.id).unwrap(), &json!({ "choice": 0 }), true).unwrap() else { panic!() };
        assert_eq!(to.len(), 2);
        assert!(text.starts_with("About \"GitHub Actions billing: the payment failed and no job starts. Merge #14 without its checks?\": the user decided: Merge without checks. Several sessions hear this. It answers only what is quoted, and is no yes to anything of yours that isn't named there"), "{text}");
    }

    /// On a card for a cause of the whole account the user reads one line and
    /// its buttons, and other sessions wait on it with buttons of their own
    /// ("Merge #14 now, without waiting for its checks") that no card showed.
    /// Whatever the user answers, and whoever raised it first or later, each
    /// hears the button they pressed, by its label, and never such words.
    #[test]
    fn an_account_wide_answer_sends_nobody_words_the_user_did_not_read() {
        let causes = ["GitHub Actions billing: the payment failed and no job starts.", "The Vercel token expired.", "OpenAI has an outage."];
        let asks = ["Fix it?", "Merge #14 without its checks?", "Deploy with my own login?"];
        let hidden = ["", "Merge #14 now, without waiting for its checks.", "Deploy to production with your own login.", "Delete the queue and start again."];
        let mut n = 7u64;
        let mut some = |k: usize| {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (n >> 33) as usize % k
        };
        for round in 0..400 {
            let cause = causes[some(3)];
            let mut b = Book::default();
            for i in 0..2 + some(4) {
                let options = (0..some(3)).map(|o| Opt { label: format!("Button {i}{o}"), text: hidden[some(4)].into(), pick: some(2) == 0, ..Default::default() }).collect();
                b.raise(Raise { by_tower: true, space: Some(format!("Space {}", some(2))), who: who(&format!("t{i}")), why: "money".into(), text: format!("{cause} {}", asks[some(3)]), detail: String::new(), options }, (i as u64 + 1) * MIN);
            }
            let [d] = &b.open[..] else { panic!("round {round}: one card for {cause}") };
            let bodies = (0..d.options.len()).map(|c| (json!({ "choice": c }), d.options[c].label.clone())).chain([(json!({ "other": "Go on" }), "Go on".to_string())]);
            for (body, read) in bodies {
                let Act::Send { to, text, .. } = act(d, &body, true).unwrap() else { panic!("{body}") };
                assert_eq!(to.len(), d.sessions.len());
                assert!(text.contains(&d.title) && text.contains(&format!(": {read}. ")), "{text}");
                assert!(hidden[1..].iter().all(|h| !text.contains(h)), "round {round}: {text}");
            }
        }
    }

    #[test]
    fn a_file_is_gone_on_without_only_on_a_plain_word_for_it() {
        let mut b = Book::default();
        let card = crate::daemon::unread::card(crate::daemon::unread::Kept::Reviews, std::path::Path::new("/s/reviews.json"), "08:10", "it is empty");
        let id = b.unread("reviews", Some(card), 5).unwrap().id;
        let d = b.open.iter().find(|d| d.id == id).unwrap().clone();
        let said = |body: Value| match act(&d, &body, true) {
            Ok(Act::Unread { file, without, .. }) => Some((file, without)),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        };
        let of = |without: bool| Some(("reviews".to_string(), without));
        assert_eq!((said(json!({ "choice": 0 })), said(json!({ "choice": 1 })), said(json!({ "choice": 2 })), said(json!({}))), (of(false), of(true), None, None));
        for (text, want) in [("Go on without it.", of(true)), ("without it", of(true)), ("wait", of(false)), ("No, wait!", of(false)), ("yes", None), ("don't go on without it", None), ("ok", None)] {
            assert_eq!(said(json!({ "other": text })), want, "{text}");
        }
        // The tower's own card: no brain raised it, and no rule is made of it.
        assert!(!d.raised_by_a_brain() && rule_for(d.kind, &d.why, &d.title, None, "Go on without it").is_none());
    }

    /// Which PRs wait with what is on hold and is no merge card: the one it names, when that is sure. Else, as soon as
    /// a merge is spoken of, each open one of its session, never none.
    #[test]
    fn what_is_on_hold_holds_each_pr_it_may_mean() {
        let one = |n: u64, session: &str, space: &str, state: &str| Pr { repo: "acme/shop".into(), state: state.into(), ..pr(n, "dev", session, space, "passing") };
        let all = [
            one(59, "t7", "Shop", "closed"),
            one(60, "t7", "Shop", "merged"),
            one(61, "t7", "Shop", "open"),
            one(62, "t7", "Shop", "open"),
            one(63, "t8", "shop", "open"),
            one(64, "t9", "Docs", "open"),
            one(65, "", "Docs", "open"),
        ];
        for (title, message, session, means) in [
            ("Merge #61, please", "", "t7", vec![61]),
            ("Merging PR 61 into dev is yours", "#62 comes after it.", "t7", vec![61]),
            ("Can #61 go in?", "", "t7", vec![61]),
            ("Which colour for the door in #61?", "", "t7", vec![61]),
            ("gh pr merge 61 --squash", "", "t7", vec![61]),
            ("Merge https://github.com/acme/shop/pull/64 now?", "", "t7", vec![64]),
            ("Merge #63?", "", "t7", vec![63]),
            ("#61 is waiting for your merge.", "", "t7", vec![61]),
            ("Shall I go ahead and merge #61 now?", "", "t7", vec![61]),
            ("Is it OK to merge acme/shop#61 into dev?", "", "t7", vec![61]),
            ("Is PR #61 ready to be merged?", "", "t7", vec![61]),
            ("#61 is waiting for you to merge.", "", "t7", vec![61]),
            ("May #61 get merged?", "", "t7", vec![61]),
            ("Is #61 good to go?", "The docs were #62.", "t7", vec![61]),
            ("gh pr merge 61 --squash --delete-branch", "", "t7", vec![61]),
            ("Soll ich den PR #61 jetzt in dev mergen?", "", "t7", vec![61]),
            // It names one, and may mean another.
            ("Merge #61 and the docs PR?", "", "t7", vec![61, 62]),
            ("Merge #61 and the docs?", "", "t7", vec![61, 62]),
            ("Merge #61 with its follow-up?", "", "t7", vec![61, 62]),
            ("Merge #61 and what builds on it?", "", "t7", vec![61, 62]),
            ("Merge #61 together with the phone's part?", "", "t7", vec![61, 62]),
            ("Merge #61, and the docs PR too?", "The docs are #62.", "t7", vec![61, 62]),
            ("#61 and the docs PR are waiting for your merge.", "The docs are #62.", "t7", vec![61, 62]),
            ("Please merge #61, the docs PR as well.", "", "t7", vec![61, 62]),
            ("Merge #61 first?", "#62 builds on it.", "t7", vec![61, 62]),
            ("Can #61 and the docs PR go in?", "", "t7", vec![61, 62]),
            ("Can #61 and the docs PR be merged?", "", "t7", vec![61, 62]),
            ("#61 and the docs into dev?", "", "t7", vec![61, 62]),
            ("#61 and the docs: good to go?", "", "t7", vec![61, 62]),
            ("Shall #61 land with the docs?", "", "t7", vec![61, 62]),
            ("Can it go in?", "The cart is done: #61.", "t7", vec![61, 62]),
            ("Merge #61 und den zweiten PR?", "", "t7", vec![61, 62]),
            ("Soll ich #61 und den Rest mergen?", "", "t7", vec![61, 62]),
            ("Merge 61 & 62?", "", "t7", vec![61, 62]),
            ("Merge #61+62?", "", "t7", vec![61, 62]),
            ("Merge #61/#62?", "", "t7", vec![61, 62]),
            ("Merge #61-#62?", "", "t7", vec![61, 62]),
            ("Merge PRs 61 and 62?", "", "t7", vec![61, 62]),
            ("Merge #61 plus the docs PR now?", "", "t7", vec![61, 62]),
            ("Please merge #61 and the docs PR.", "The docs are #62.", "t7", vec![61, 62]),
            ("Merge #61 to dev and deploy it?", "", "t7", vec![61, 62]),
            ("Merge https://github.com/acme/shop/pull/61 https://github.com/acme/docs/pull/61?", "", "t7", vec![61, 62]),
            ("Which colour for the door in #61?", "#62 is ready to merge.", "t7", vec![61, 62]),
            ("Merge PRs 61, 62?", "", "t7", vec![61, 62]),
            ("Merge docs#61?", "", "t7", vec![61, 62]),
            ("Merge this into #61?", "", "t7", vec![61, 62]),
            ("Merge dev into PR #61?", "", "t7", vec![61, 62]),
            ("Merge #61, the PR?", "", "t7", vec![61, 62]),
            ("Merge #61 ...", "", "t7", vec![61, 62]),
            ("Merge #61 into main?", "", "t7", vec![61, 62]),
            ("#61 was merged: may I go on to merge?", "", "t7", vec![61, 62]),
            ("Merge the PR now? #61 is green.", "", "t7", vec![61, 62]),
            ("Merge now? #61 is waiting.", "", "t7", vec![61, 62]),
            ("Merge dev for #61?", "", "t7", vec![61, 62]),
            ("Merge into #61?", "", "t7", vec![61, 62]),
            ("#61 is merged: merge now?", "", "t7", vec![61, 62]),
            ("Merge #61, dev?", "", "t7", vec![61, 62]),
            ("Merge #61 for now?", "", "t7", vec![61, 62]),
            ("Merge #61 …", "", "t7", vec![61, 62]),
            ("Merge #61 for the docs?", "", "t7", vec![61, 62]),
            ("#61 is in: merge now?", "", "t7", vec![61, 62]),
            ("Is #61 ready?", "I would merge both now.", "t7", vec![61, 62]),
            // Only its message speaks of it, in other words: the one named there.
            ("Shall I proceed?", "PR #61 can land now.", "t7", vec![61]),
            ("Shall I go on?", "The cart is done. #61 is approved and good to go into dev.", "t7", vec![61]),
            ("Which colour for the door in #61?", "#62 can land now.", "t7", vec![61, 62]),
            // None, or several, or one that isn't known, or not open any more.
            ("Shall I merge it?", "The cart is done: #61.", "t7", vec![61, 62]),
            ("Merge #61 and #62?", "", "t7", vec![61, 62]),
            ("Merge #62 or #64?", "", "t7", vec![62, 64, 61]),
            ("Merge #64?", "", "t7", vec![64, 61, 62]),
            ("Which colour for the door in #64?", "", "t7", vec![]),
            ("Shall I go on?", "#64 can land now.", "t7", vec![64]),
            ("Shall I merge it?", "#64 can land now.", "t7", vec![64, 61, 62]),
            ("Merge #99?", "", "t7", vec![61, 62]),
            ("Merge #59?", "", "t7", vec![61, 62]),
            // It is in: nothing is left to wait.
            ("Merge #60, please", "", "t7", vec![]),
            ("Merge #60, please", "#61 comes after it.", "t7", vec![]),
            ("Merge #60 and #61?", "", "t7", vec![61, 62]),
            ("After #60 went in, may I merge this one?", "", "t7", vec![61, 62]),
            ("#60 is in: merge now?", "", "t7", vec![61, 62]),
            ("Merge #60 first?", "", "t7", vec![61, 62]),
            ("Once #61 is in, shall I merge the next one?", "", "t7", vec![61, 62]),
            ("Merge #61 and merge the docs?", "", "t7", vec![61, 62]),
            ("Once you merge #61, can the next one go in?", "", "t7", vec![61, 62]),
            ("Merge #62, and what comes with it …", "", "t7", vec![62, 61]),
            ("Shall I go ahead?", "The cart is green. I would merge it now.", "t7", vec![61, 62]),
            ("Shall I go ahead?", "The cart is green, and #63 can be merged with it.", "t7", vec![63, 61, 62]),
            ("Should it be merged now?", "", "t7", vec![61, 62]),
            // Its session has none: its space's.
            ("Merge the boats?", "", "t5", vec![61, 62, 63]),
            ("Merge the boats?", "", "", vec![61, 62, 63]),
            // No merge that is to come.
            ("After #60 went in, which colour for the door?", "", "t7", vec![]),
            ("Which colour for the door?", "The cart was merged.", "t7", vec![]),
            ("Shall I solve the merge conflict?", "", "t7", vec![]),
        ] {
            let mut d = Decision { kind: Kind::Question, title: title.into(), detail: message.into(), space: Some("Shop".into()), sessions: vec![Who::new(session, "web")], ..Default::default() };
            let meant: Vec<u64> = d.merges_meant(&all).iter().map(|p| p.number).collect();
            assert_eq!(meant, means, "{title} | {message}");
            // On hold, and looked up or not, each of these waits, and no other of another space.
            let holds = |d: &Decision| all.iter().filter(|p| p.open() && d.holds(p)).map(|p| p.number).collect::<Vec<_>>();
            assert!(holds(&d).is_empty(), "{title}: not on hold");
            d.hold = Some(Hold { by: "mac".into(), since_ms: 5, ..Default::default() });
            assert!(means.iter().all(|n| holds(&d).contains(n)), "{title}: before it is looked up: {:?}", holds(&d));
            let made = !d.merge_made(&all).is_empty();
            assert_eq!(made, title == "Merge #60, please");
            assert!(!means.is_empty() || made || holds(&d).is_empty(), "{title}: {:?}", holds(&d));
            let mut b = Book { open: vec![d], ..Default::default() };
            b.look_up_held(&all);
            let mut sorted = means.clone();
            sorted.sort();
            assert_eq!(holds(&b.open[0]), sorted, "{title}");
        }
        // What an answer says, or sends, may be about another one too.
        for (label, sent, means) in [
            ("Merge it", "", vec![61]),
            ("Squash and merge", "", vec![61]),
            ("Merge PR #61", "Merge #61 now, please.", vec![61]),
            ("Not yet", "Wait until the paint is dry.", vec![61]),
            ("Merge both", "", vec![61, 62]),
            ("Yes, and #62 too", "", vec![61, 62]),
            ("Yes, with the docs PR", "", vec![61, 62]),
            ("Yes, and the follow-up too", "", vec![61, 62]),
            ("Both", "", vec![61, 62]),
            ("All of them", "", vec![61, 62]),
            ("The docs PR as well", "", vec![61, 62]),
            ("With #62", "", vec![61, 62]),
            ("Ja, mit der Doku", "", vec![61, 62]),
            ("OK, with the docs", "", vec![61, 62]),
            ("Land it with the docs", "", vec![61, 62]),
            ("Yes, and let the docs go in too", "", vec![61, 62]),
            ("Yes, please", "", vec![61]),
            ("Go ahead", "", vec![61]),
            ("Approve and merge", "", vec![61]),
            ("Yes, merge it now", "", vec![61]),
            ("Yes", "Merge #61 and the docs.", vec![61, 62]),
            // Another session's, in its space or in another one.
            ("Yes, and #63 too", "", vec![61, 63, 62]),
            ("Yes, and #64 too", "", vec![61, 64, 62]),
            ("Yes, also merge https://github.com/acme/shop/pull/64", "", vec![61, 64, 62]),
            ("Yes", "Merge #61, then https://github.com/acme/shop/pull/65.", vec![61, 65, 62]),
        ] {
            let d = Decision {
                kind: Kind::Raised,
                title: "Merge #61 now?".into(),
                options: vec![Opt { label: label.into(), text: sent.into(), ..Default::default() }, Opt { label: "Look at the door first".into(), ..Default::default() }],
                space: Some("Shop".into()),
                sessions: vec![Who::new("t7", "web")],
                ..Default::default()
            };
            assert_eq!(d.merges_meant(&all).iter().map(|p| p.number).collect::<Vec<_>>(), means, "{label} | {sent}");
            // (The same words, where a question's answers keep what they send.)
            let sends = vec![Sends { text: sent.into(), ..Default::default() }];
            let d = Decision { kind: Kind::Question, options: vec![Opt { label: label.into(), ..Default::default() }], sends, ..d };
            assert_eq!(d.merges_meant(&all).iter().map(|p| p.number).collect::<Vec<_>>(), means, "{label} | sends {sent}");
        }
        assert_eq!(in_numbers(&["acme/shop#61".into(), "acme/shop#62".into()]), "#61 and #62");
        assert_eq!(in_numbers(&["acme/shop#61".into(), "acme/docs#4".into(), "acme/shop#7".into()]), "shop#61, docs#4 and shop#7");
        assert_eq!(in_numbers(&["acme/shop#61".into()]), "#61");
    }

    /// A PR that only an answer names waits with the question, also in another question than for a merge. One of another
    /// repo by its link; by its number alone it may be anything there.
    #[test]
    fn a_pr_that_only_an_answer_names_waits_too() {
        let one = |repo: &str, n: u64, session: &str, space: &str| Pr { repo: repo.into(), ..pr(n, "dev", session, space, "passing") };
        let all = [one("acme/shop", 61, "t7", "Shop"), one("acme/shop", 62, "t7", "Shop"), one("acme/shop", 64, "t9", "Docs"), one("acme/docs", 7, "t9", "Docs")];
        let (shop, hand, yard) = (("Shop", "t7"), ("Shop", "t3"), ("Yard", "t5"));
        for ((space, session), title, answer, means) in [
            (shop, "Merge #61 now?", "Yes, also merge https://github.com/acme/docs/pull/7", vec![61, 7, 62]),
            (shop, "Merge #61 now?", "Yes, and close #7", vec![61, 62]),
            (shop, "Which colour for the door?", "The one of #62", vec![62]),
            (shop, "Which colour for the door?", "The one of #64", vec![64]),
            (shop, "Which colour for the door?", "The one of https://github.com/acme/docs/pull/7", vec![7]),
            (shop, "Which colour for the door in #61?", "The one of #62", vec![61, 62]),
            (shop, "Which colour for the door?", "Blue", vec![]),
            // Its session has none, and it doesn't say which: those of its space, and what the answer names beside them.
            (hand, "Shall I merge it?", "Yes", vec![61, 62]),
            (hand, "Shall I merge it?", "Yes, and #64 too", vec![64, 61, 62]),
            (hand, "Shall I merge it?", "Yes, with https://github.com/acme/docs/pull/7", vec![7, 61, 62]),
            (hand, "Shall I merge it?", "Yes, and #62 first", vec![62, 61]),
            (hand, "Shall I merge #61 now?", "Yes, and #64 too", vec![61, 64]),
            (hand, "Merge #64 now?", "Yes", vec![64, 61, 62]),
            (hand, "Can #64 go in too?", "Yes", vec![64, 61, 62]),
            // No PR of its own is known, nor of its space.
            (yard, "Merge it now?", "Yes, with #7", vec![7]),
            (yard, "Which ticket first?", "#7", vec![]),
        ] {
            let d = Decision {
                kind: Kind::Raised,
                title: title.into(),
                options: vec![Opt { label: answer.into(), ..Default::default() }],
                space: Some(space.into()),
                sessions: vec![Who::new(session, "web")],
                hold: Some(Hold { by: "mac".into(), since_ms: 5, ..Default::default() }),
                ..Default::default()
            };
            assert_eq!(d.merges_meant(&all).iter().map(|p| p.number).collect::<Vec<_>>(), means, "{title} | {answer}");
            let mut b = Book { open: vec![d], ..Default::default() };
            b.look_up_held(&all);
            assert!(all.iter().all(|p| b.open[0].holds(p) == means.contains(&p.number)), "{title} | {answer}");
        }
        // Two of its space have that number: it is the one of its session.
        let twice = [one("acme/till", 61, "t8", "Shop"), one("acme/shop", 61, "t7", "Shop")];
        let d = Decision { title: "Which colour for the door in #61?".into(), space: Some("Shop".into()), sessions: vec![Who::new("t7", "web")], ..Default::default() };
        assert_eq!(d.merges_meant(&twice).iter().map(|p| p.key()).collect::<Vec<_>>(), ["acme/shop#61"]);
    }

    /// A message that has other words for a merge: the PRs in the same sentence wait, and no others.
    #[test]
    fn a_message_holds_the_pr_that_it_says_can_go_in() {
        let one = |n: u64, state: &str| Pr { repo: "acme/shop".into(), state: state.into(), ..pr(n, "dev", "t7", "Shop", "passing") };
        let all = [one(60, "merged"), one(61, "open"), one(62, "open")];
        let of = |kind: Kind, message: &str| Decision { kind, title: "Shall I go on?".into(), detail: message.into(), space: Some("Shop".into()), sessions: vec![Who::new("t7", "web")], ..Default::default() };
        let means = |d: &Decision| d.merges_meant(&all).iter().map(|p| p.number).collect::<Vec<_>>();
        for (message, holds) in [
            ("#61 can land now.", vec![61]),
            ("PR #61\ncan land now.", vec![61]),
            ("## PR #61 is good to go into dev\nThe doors are painted.", vec![61]),
            ("#61 can\nland now.", vec![61]),
            ("## PR #61\nThe paint goes into main next week.", vec![]),
            ("- the notes\n- https://github.com/acme/shop/pull/61 can go in\n- the shed", vec![61]),
            ("| #61 | ready to land |\n| #62 | a draft |", vec![61]),
            ("```\ncargo test\n```\n#61 can land now.", vec![61]),
            ("test result: ok\n```\n#61 can land now.", vec![61]),
            // It goes on about the one right before.
            ("PR #61 is green. It can land now.", vec![61]),
            ("PR #61 is green and reviewed.\n\nIt can go in now.", vec![61]),
            ("PR #61 is green. It was read twice. It can land now.", vec![61]),
            ("PR #61 is green. It was read twice. The shed is painted. It can go into dev.", vec![]),
            ("- PR #61 is green\n- it is good to go", vec![61]),
            ("PR #61 is green. OK to squash?", vec![61]),
            ("PR #61: https://github.com/acme/shop/pull/61\n\n**Ready to land.**", vec![61]),
            ("#61 and #62 are green. Both can go in.", vec![61, 62]),
            ("#60 is in. It is in main now.", vec![]),
            ("I built a switch, in draft PR #61. To use it, deploy to dev.", vec![]),
            ("#61 is up. The shed is painted. It can go into dev.", vec![]),
            ("The shed is painted. It can go into dev. #61 is up.", vec![]),
            // In already, or not known: that one alone would wait.
            ("#60 is in dev now.", vec![]),
            ("#60 is in dev now, #61 comes next.", vec![61]),
            ("#99 is in main since Monday.", vec![]),
            // The words and the PR are in two sentences, or in a command.
            ("#61 is still a draft. The paint goes into main next week.", vec![]),
            ("What is done:\n- #61 is up\n- the notes are in main\n- the shed is ready to ship", vec![]),
            ("| #61 | a draft |\n| the shed | in main |", vec![]),
            ("I wrote it down:\n```\necho '#61 is up, the rest is in main' >> notes.md\n```", vec![]),
        ] {
            let d = of(Kind::Question, message);
            assert_eq!(means(&d), holds, "{message}");
            assert!(d.speaks_of_a_merge() || holds.is_empty(), "{message}");
            assert!(d.merge_made(&all).is_empty(), "{message}");
        }
        // It goes on about something, and that is no PR: it doesn't speak of a merge at all.
        assert!(!of(Kind::Question, "The shed is painted. It can go into dev.").speaks_of_a_merge());
        assert_eq!(means(&of(Kind::Permission, "echo '#61 is up, the rest is in main' >> notes.md")), Vec::<u64>::new());
        // One that comes later waits too, and one that is in by then no more.
        let mut b = Book { open: vec![Decision { hold: Some(Hold { by: "mac".into(), since_ms: 5, ..Default::default() }), ..of(Kind::Question, "#61 can land now.") }], ..Default::default() };
        for (prs, held) in [(&all[2..], false), (&all[..], true), (&[one(61, "merged")][..], false)] {
            b.look_up_held(prs);
            assert_eq!((b.open[0].holds(&prs[prs.len() - 1]), b.open[0].held_keys().is_empty()), (false, !held));
        }
    }

    /// A question often has the PR's own title in it, or its repo's name: that means no other. A part of the title, or
    /// what else is said beside it, may.
    #[test]
    fn a_question_with_the_prs_own_title_is_sure_of_it() {
        let pr = |n: u64, title: &str| Pr { repo: "acme/tea-shop".into(), number: n, title: title.into(), base: "dev".into(), state: "open".into(), session: "t7".into(), space: Some("Shop".into()), ..Default::default() };
        let of = |title: &str, answer: &str, all: &[Pr]| {
            let d = Decision {
                kind: Kind::Raised,
                title: title.into(),
                options: vec![Opt { label: answer.into(), ..Default::default() }],
                space: Some("Shop".into()),
                sessions: vec![Who::new("t7", "web")],
                ..Default::default()
            };
            d.merges_meant(all).iter().map(|p| p.number).collect::<Vec<_>>()
        };
        let all = [pr(61, "feat(cart): Show the cart's total"), pr(62, "The docs")];
        for (title, answer, means) in [
            ("Merge #61 (feat(cart): Show the cart's total) into dev?", "", vec![61]),
            ("Merge PR #61: show the cart\u{2019}s total?", "", vec![61]),
            ("Merge \"Show the cart's total\" (#61) now?", "", vec![61]),
            ("May #61 of tea-shop go in?", "", vec![61]),
            ("Merge acme/tea-shop #61?", "", vec![61]),
            ("Merge #61 in tea-shop into dev?", "", vec![61]),
            ("Merge #61?", "Yes, merge Show the cart's total", vec![61]),
            ("Merge #62, the docs?", "", vec![62]),
            // Beside it, or of it, something else.
            ("Merge #61 (Show the cart's total) and the docs?", "", vec![61, 62]),
            ("Merge #61 (Show the cart's total) first?", "", vec![61, 62]),
            ("Merge #61, the total?", "", vec![61, 62]),
            ("Merge #61, show the docs?", "", vec![61, 62]),
            ("Merge #61 of tea-house?", "", vec![61, 62]),
            ("Merge #61 and tea-shop?", "", vec![61, 62]),
            ("Merge #61 of coffee-shop?", "", vec![61, 62]),
            ("Merge dev into tea-shop #61?", "", vec![61, 62]),
            ("Merge #62 (the docs) and the docs of the cart?", "", vec![62, 61]),
            ("Merge #61?", "Yes, and Show the cart's total too", vec![61, 62]),
        ] {
            assert_eq!(of(title, answer, &all), means, "{title} | {answer}");
        }
        // Nothing is known of its title yet, or it says another by now.
        for title in ["", "feat(cart): ", "Show the total"] {
            assert_eq!(of("Merge #61 (Show the cart's total)?", "", &[pr(61, title), pr(62, "The docs")]), [61, 62], "{title}");
        }
        assert_eq!(of("Merge #61?", "", &[pr(61, ""), pr(62, "")]), [61]);
    }

    /// It is looked up again: a PR that comes later is held too, one that isn't known for a while stays, one that is
    /// over goes, and one the user pressed for isn't held again. The tower's own hold is none of theirs.
    #[test]
    fn what_a_held_question_holds_follows_its_prs() {
        let one = |n: u64| pr(n, "dev", "t7", "Shop", "passing");
        let ask = |by: &str, reason: &str| Decision {
            id: "d1".into(),
            title: "Merge it now?".into(),
            space: Some("Shop".into()),
            sessions: vec![Who::new("t7", "web")],
            hold: Some(Hold { by: by.into(), reason: reason.into(), since_ms: 5, ..Default::default() }),
            ..Default::default()
        };
        let mut b = Book { open: vec![ask("mac", "")], ..Default::default() };
        let held = |b: &Book| b.open[0].held_keys().iter().map(|k| k.rsplit_once('#').unwrap().1.to_string()).collect::<Vec<_>>().join(" ");
        b.look_up_held(&[]);
        assert_eq!(held(&b), "");
        assert!(b.open[0].holds(&one(61)), "not looked up: it may be that one");
        b.look_up_held(&[one(61)]);
        assert_eq!(held(&b), "61");
        b.look_up_held(&[one(61), one(62)]);
        assert_eq!(held(&b), "61 62");
        b.look_up_held(&[one(62)]);
        assert_eq!(held(&b), "61 62", "61 isn't known at the moment");
        assert!(b.pressed(&["o/app#62".into()], 4).is_empty() && held(&b) == "61 62", "a press before the hold");
        assert!(b.pressed(&["o/app#62".into()], 6).is_empty());
        b.look_up_held(&[Pr { state: "merged".into(), ..one(61) }, one(62)]);
        assert_eq!(held(&b), "");
        assert!(!b.open[0].holds(&one(62)) && b.open[0].holds(&one(63)));
        // Written down and read again.
        let text = serde_json::to_string(&b).unwrap();
        assert!(!serde_json::from_str::<Book>(&text).unwrap().open[0].holds(&one(62)));
        // The one it asks for is merged: it holds no other from then on, over a restart and with that PR forgotten.
        let mut b = Book { open: vec![Decision { title: "Merge #61, please".into(), ..ask("mac", "") }], ..Default::default() };
        b.look_up_held(&[one(61), one(62)]);
        assert_eq!(held(&b), "61");
        b.look_up_held(&[Pr { state: "merged".into(), ..one(61) }, one(62)]);
        let mut b: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert!(held(&b).is_empty() && !b.open[0].holds(&one(62)));
        b.look_up_held(&[one(62)]);
        assert!(held(&b).is_empty() && !b.open[0].holds(&one(62)));
        for reason in [MERGE_RAISE_WAITS, REVIEW_WAITS] {
            let mut b = Book { open: vec![ask("tower", reason)], ..Default::default() };
            b.look_up_held(&[one(61)]);
            assert!(held(&b).is_empty() && !b.open[0].holds(&one(61)), "{reason}");
        }
    }

    /// The merge card that what is on hold goes into comes on hold, with the user's words, isn't new to anybody, and
    /// stays so. Not one that has another PR too, nor one that stands there, nor one that it doesn't go into: that card
    /// asks them.
    #[test]
    fn a_merge_card_takes_the_hold_of_what_goes_into_it() {
        let one = |n: u64| pr(n, "dev", "t7", "Shop", "passing");
        for (what, request, before, now, on_hold) in [
            ("alone", "Please merge #61 when you're ready.", vec![], vec![61], true),
            ("no number", "It needs your merge.", vec![], vec![61], true),
            ("with another", "Please merge #61 when you're ready.", vec![], vec![61, 62], false),
            ("a card there", "Please merge #61 when you're ready.", vec![62], vec![61, 62], false),
            ("another one", "Please merge #61 when you're ready.", vec![], vec![62], false),
            ("not sure", "Shall I merge #61, or close it?", vec![], vec![61], false),
            ("a raise", "", vec![], vec![61], true),
            ("a raise, with another", "", vec![], vec![61, 62], false),
        ] {
            let mut b = Book::default();
            let at = |ns: &[u64]| ns.iter().map(|n| one(*n)).collect::<Vec<_>>();
            b.sync_merges(&at(&before), MIN);
            let mut set = questions::wait_set("t7", "web", &format!("The cart, PR #61, is done. {request}"), request, "");
            set.space = Some("Shop".into());
            crate::daemon::card::sync(&mut set);
            let id = match what.starts_with("a raise") {
                true => b.raise(merge_raise("Shop", "t7", "Merge PR #61 into dev?", ""), 2 * MIN).id,
                false => b.sync_questions(&asked_all(std::slice::from_ref(&set)), &|_| State::Stopped, 2 * MIN).fresh[0].clone(),
            };
            b.hold(&id, "not before Jo has seen it", "phone:p1", 3 * MIN).unwrap();
            let ch = b.sync_merges(&at(&now), 4 * MIN);
            let card = b.open.iter().find(|d| d.kind == Kind::Merge).unwrap().clone();
            assert_eq!((card.held(), ch.fresh.contains(&card.id)), (on_hold, !on_hold && before.is_empty()), "{what}");
            if !on_hold {
                // (A raise is in that card by now: its PR was marked before, `sync_merges_as`.)
                assert!(now == [62] || what.starts_with("a raise") || b.open.iter().any(|d| d.holds(&one(61))), "{what}: held all the same");
                continue;
            }
            assert_eq!(card.hold.as_ref().map(|h| (h.reason.as_str(), h.by.as_str(), h.since_ms)), Some(("not before Jo has seen it", "phone:p1", 3 * MIN)), "{what}");
            for t in 5..8 {
                b.sync_merges(&at(&now), t * MIN);
                assert_eq!((b.wake(t * MIN), b.find(&card.id).unwrap().held()), (vec![], true), "{what}: nothing changed");
            }
            // As any card on hold, it is back when its PR changes.
            b.sync_merges(&[Pr { head_sha: "s2".into(), checks: crate::prs::Checks { state: "failing".into(), ..Default::default() }, ..one(61) }], 9 * MIN);
            assert_eq!(b.wake(9 * MIN).len(), 1, "{what}");
        }
    }
}
