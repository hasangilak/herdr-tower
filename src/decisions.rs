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
}

impl PrRef {
    pub fn of(p: &Pr) -> PrRef {
        PrRef {
            key: p.key(),
            repo: p.repo.clone(),
            number: p.number,
            base: p.base.clone(),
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
            review: p.review.clone(),
            score: p.score.clone(),
            validation: p.validation.clone(),
            impact: p.impact.clone(),
            body: p.body.clone(),
            summary: p.described.as_ref().filter(|d| p.body.as_deref().is_some_and(|b| crate::describe::hash(b) == d.of)).map(|d| d.summary.clone()).unwrap_or_default(),
            asked_body: p.asked_body,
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
}

/// A merge raise about a PR with no merge card yet waits this long for
/// one (its PR under review, or its checks running) before it shows.
pub const RAISE_WAITS_MS: u64 = 5 * 60_000;
/// A raise of what the user answered this recently is no new card: the
/// brain hears their answer.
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

/// Why a decision that was on hold came back, and when: its card says so.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Back {
    pub why: String,
    pub at_ms: u64,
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
    pub options: Vec<Opt>,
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
    /// It closed and was asked again soon after, under its key: how it
    /// ended then (its card says so, and stays the same card).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again: Option<Back>,
    /// A merge card: what the user asked to have added to its PRs, as sent
    /// to their sessions (`Act::PrNote`), oldest first. The card stays open.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<PrNote>,
    /// An account-wide decision's (`account_key`): what each session is told
    /// when the user settles it (its address: its own raise's pick, as "re-run
    /// gh run 446… for #992"); a session with none hears what to do in general.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub follow_ups: BTreeMap<String, String>,
    /// A tower raised it (`Raise::by_tower`): only such a card may stand for several sessions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_tower: bool,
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
        matches!(self.kind, Kind::Raised | Kind::Choice) && ![REOPEN_WHY, ACCOUNTS_WHY, HERDR_WHY, PLAN_WHY, ALWAYS_WHY, CLAUDE_CODE_WHY, "review"].contains(&self.why.as_str())
    }

    /// Whether the session at `address` asks it, or asked it.
    fn is_of(&self, address: &str) -> bool {
        self.sessions.iter().any(|w| w.address == address) || self.asked_by.iter().any(|a| a == address)
    }

    /// Over as answered, but with no answer known: its session only went on.
    pub fn unanswered(&self) -> bool {
        self.state == State::Answered && self.answer.trim().is_empty()
    }

    /// On hold: out of the count and never told (see `Hold`).
    pub fn held(&self) -> bool {
        self.hold.is_some()
    }

    /// What it is about, all of it.
    pub fn read(&self) -> &str {
        if self.full.is_empty() { &self.detail } else { &self.full }
    }

    /// What it is about is `text` now (`end`: as `detail_cut` takes it).
    pub fn set_detail(&mut self, text: &str, end: bool) {
        (self.detail, self.full) = (detail_cut(text, end), full_cut(text, end));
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
        if said.is_empty() && self.detail != was.detail && !self.detail.trim().is_empty() {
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
        let options: Vec<Value> = self.options.iter().map(|o| json!({ "label": o.label, "why": o.why, "pick": o.pick })).collect();
        // A long title shows its decision, in the short line made of it, else as much of it as
        // reads whole; the rest (all of it, when the headline is other words) leads the detail.
        let (title, rest) = match crate::gist::ask(self) {
            Some(ask) => (ask, self.title.trim().to_string()),
            None => short_title(&self.title),
        };
        let detail = match (rest.is_empty(), self.detail.trim().is_empty()) {
            (true, _) => self.detail.clone(),
            (false, true) => rest,
            (false, false) => format!("{rest}\n\n{}", self.detail),
        };
        json!({
            "id": self.id,
            "key": self.key,
            "kind": self.kind.word(),
            "space": self.space,
            "sessions": sessions,
            "waiting": self.waiting(),
            "title": title,
            "title_full": self.title,
            "detail": detail,
            "summary": crate::gist::summary(self),
            "full": crate::gist::more(self),
            "why": self.why,
            "does": crate::stakes::does(self),
            "options": options,
            "scores": self.scores,
            "pick": self.pick().map(|o| o.label.clone()),
            "prs": self.prs,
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
            "hold": self.hold.as_ref().map(|h| json!({ "reason": h.reason, "by": h.by, "since_ms": h.since_ms, "until_prs": h.until_prs })),
            "back": self.back.as_ref().map(|b| json!({ "why": b.why, "at_ms": b.at_ms })),
            "again": self.again.as_ref().map(|b| json!({ "why": b.why, "at_ms": b.at_ms })),
            "notes": self.notes,
        })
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
    if why == REOPEN_WHY || why == ACCOUNTS_WHY || why == PLAN_WHY || why == HERDR_WHY || why == ALWAYS_WHY || why == CLAUDE_CODE_WHY {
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

/// What choosing a raise's own pick tells its session: that option's words (else its label).
fn pick_text(options: &[Opt]) -> Option<String> {
    let o = options.iter().find(|o| o.pick).or(options.first())?;
    let t = if o.text.trim().is_empty() { o.label.trim() } else { o.text.trim() };
    (!t.is_empty()).then(|| t.to_string())
}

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
    pub options: Vec<Opt>,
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
            let picked = r.choice.as_array().cloned().unwrap_or_else(|| vec![r.choice.clone()]);
            picked.iter().filter_map(|c| set.tabs[t].options.get(c.as_u64()? as usize)).map(|o| o.label.trim().to_string()).filter(|l| l != r.label.trim()).collect()
        };
        if n > 0 {
            return (0..n)
                .map(|i| Opt {
                    label: (0..tabs).map(|t| of(t)[i].label.trim()).collect::<Vec<_>>().join(" · "),
                    why: of(0)[i].why.clone(),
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
            .map(|(i, o)| Opt {
                label: o.label.clone(),
                why: o.description.clone(),
                answers: json!([{ "tab": 0, "choice": i }]),
                ..Default::default()
            })
            .collect(),
        _ => vec![],
    }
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

/// A question set that is the user's to answer, as a decision sees it. None:
/// the tower answers it, or nobody has decided yet.
pub fn asked(set: &QuestionSet) -> Option<Asked> {
    use crate::daemon::card::{Decision as Decided, Phase};
    if set.state.decision != Decided::Escalated || matches!(set.state.phase, Phase::Closed { .. } | Phase::Dismissed) {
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
        line: crate::questions::asks_line(set),
        detail,
        full: full_cut(text, set.kind == "text"),
        run,
        does: set.does.clone(),
        reading: set.reading,
        why: set.reason.clone(),
        options: options_of(set),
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
    /// A tower put it to the user, not the session itself: only then may it
    /// stand for several sessions on one card (`same_as`).
    pub by_tower: bool,
}

impl Decision {
    /// Whether it is kept under `key`, with a session behind it or not
    /// (`Book::free_key`). A key may end on a name with an @ of its own
    /// ("… to @dana"): as it stands, it is the same key all the same.
    fn keyed(&self, key: &str) -> bool {
        self.key == key || words_key(&self.key) == key
    }
}

impl Raise {
    /// It says all that `d` says, to the letter: the line, the detail, the
    /// answers and the words behind them ("Go ahead" can send "Deploy to
    /// staging" or "… to production"). Then an answer to one is right for the other.
    fn word_for_word(&self, d: &Decision) -> bool {
        same_words((&self.text, &detail_cut(&self.detail, false), &full_cut(&self.detail, false), &self.options), (&d.title, &d.detail, &d.full, &d.options))
    }

    /// Whether this one and `d`, of other sessions, may be one card: a tower
    /// raised both, on purpose, word for word. Never what a session raised
    /// itself: what "the test database" is there, it alone knows. (With no
    /// detail nobody can tell what the line stands on: never.)
    fn same_as(&self, d: &Decision) -> bool {
        self.by_tower && d.by_tower && !self.detail.trim().is_empty() && self.word_for_word(d)
    }

    /// Raised about a session that has ended, with nothing but its line: it
    /// changes nothing on a card that has the line already.
    fn only_its_line(&self) -> bool {
        self.who.is_none() && self.detail.trim().is_empty()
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
        a => format!("Asked again, {ago} after you answered \"{}\"", clip(a, 120)),
    }
}

/// Two raised cards (line, detail, all of a detail that is cut, answers) say
/// the same, to the letter. A text too long to be kept whole could differ in
/// what was cut: not the same.
fn same_words(a: (&str, &str, &str, &[Opt]), b: (&str, &str, &str, &[Opt])) -> bool {
    a.0.trim() == b.0.trim() && a.1 == b.1 && a.2 == b.2 && a.3 == b.3 && a.2.chars().count() < READ
}

/// The words of a line that say something, numbers aside.
fn telling_words(t: &str) -> std::collections::BTreeSet<String> {
    t.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() > 2 && !w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| !["the", "and", "for", "you", "your", "with", "this", "that", "into", "from", "now", "its", "are", "was"].contains(&w.as_str()))
        .collect()
}

/// Two lines that ask the same thing in other words: most of their words
/// alike (numbers aside), and no PR number one names that the other doesn't.
pub fn like_words(a: &str, b: &str) -> bool {
    let (x, y) = (telling_words(a), telling_words(b));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    let (na, nb) = (pr_numbers(a), pr_numbers(b));
    if !na.is_empty() && !nb.is_empty() && na.iter().all(|n| !nb.contains(n)) {
        return false;
    }
    let both = x.intersection(&y).count() as f64;
    both / (x.union(&y).count() as f64) >= 0.55
}

/// Two cards about one session that ask it the same thing: their lines in
/// like words (`like_words`), or an answer of four words or more that both
/// offer word for word. 26 Nov (a launched film space): the space's tower
/// raised "should it be pushed and published, … the font and the boat's
/// size?" while the session's own turn-end question asked "Push and publish
/// …? (and 2 more)": other words, but the raise's "Keep it local for now"
/// was the first answer the question offered too, so the user had two
/// cards, two alerts, and answered both.
pub fn same_ask(a_title: &str, a_options: &[Opt], b_title: &str, b_options: &[Opt]) -> bool {
    if like_words(a_title, b_title) {
        return true;
    }
    let theirs = offered(b_options);
    offered(a_options).iter().any(|o| theirs.contains(o))
}

/// What a card's options offer, each answer as a key has it (`normalise`):
/// a raise's labels and the words it sends; a question's labels (one per
/// question, ` · ` between them) and the replies they type. Answers of
/// fewer than four words ("Yes", "Not yet") say nothing about what is asked.
fn offered(options: &[Opt]) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for o in options {
        let mut add = |s: &str| {
            let n = normalise(s);
            if n.split(' ').count() >= 4 {
                out.insert(n);
            }
        };
        o.label.split(" · ").for_each(&mut add);
        add(&o.text);
        for a in o.answers.as_array().into_iter().flatten() {
            if let Some(words) = a["choice"]["other"].as_str() {
                add(words);
            }
        }
    }
    out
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

/// A "waits for you" ask that is the merge of `repo`#`number`, and only
/// that (`merge_request`): what it asks (`request`: its title and
/// questions) is a merge ask ("#41 is waiting for your merge", "once you
/// merge, I'll check the deploy", "merging #41 into dev, then I deploy
/// it"), and it is that PR's: named there, or, named nowhere there, the one
/// its message (`message`) names first where it speaks of the merge, else
/// the only one its message names. When unsure, it isn't: a merge ask shown
/// is a bother, one swallowed is lost. The tower's hold of a wait under
/// review, its fold into the merge card and the merge's settling all read
/// it this way.
pub fn merge_ask(request: &str, message: &str, repo: &str, number: u64) -> bool {
    if !merge_request(request) {
        return false;
    }
    let names = |t: &str| crate::daemon::asks::names_pr(t, repo, number);
    if !pr_numbers(request).is_empty() || !crate::prs::links(request).is_empty() {
        return names(request);
    }
    merge_target(message) == Some(number) && names(message)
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
    /// Waiting PRs that make no merge decision again, by their key: the user
    /// dismissed theirs, or their space was closed or archived. Forgotten
    /// once the PR no longer waits.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub settled_prs: BTreeMap<String, State>,
    /// Decisions on hold that came back in this change (id, why), for the
    /// daemon to tell once (`Decisions::change` takes them).
    #[serde(skip)]
    pub came_back: Vec<(String, String)>,
    /// The open PRs whose review is at work, as the PRs last stood (`sync_merges`).
    #[serde(skip)]
    pub at_review: Vec<AtReview>,
    /// Waits the tower held in this change because their PR's review is at
    /// work (id, `owner/name#n`), for the daemon to write down (`Decisions::change`).
    #[serde(skip)]
    pub review_held: Vec<(String, String)>,
}

impl Book {
    /// The book in `path`. A file that doesn't parse is kept aside and the book starts empty.
    pub fn load(path: &Path) -> Book {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                let aside = path.with_extension(format!("bad-{}.json", crate::history::now_ms()));
                let _ = std::fs::copy(path, &aside);
                eprintln!("[decisions] {} unreadable ({e}); kept as {}", path.display(), aside.display());
                Book::default()
            }),
            Err(_) => Book::default(),
        }
    }

    /// Written whole: a temporary file, then a rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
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
                        State::Stopped => ago < AGAIN_MS && (c.kind == Kind::Merge || same_who),
                        // (Not a prompt the tower can't read: it may be another one, and is said, so under an id the phone has not seen.)
                        State::Answered => ago < AGAIN_ANSWERED_MS && same_who && c.kind != Kind::Blocked,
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
        if self.open.iter().any(|d| d.key == key) { format!("{key} @{session}") } else { key.to_string() }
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

    /// The card nobody answered that `a`, a turn's end, asks again (`AGAIN_UNANSWERED_MS`).
    fn unanswered_again(&self, a: &Asked, now: u64) -> Option<usize> {
        self.closed.iter().rposition(|c| {
            a.turn_end
                && c.kind == a.kind
                && c.unanswered()
                && c.space == a.space
                && c.closed_ms.is_some_and(|t| now.saturating_sub(t) < AGAIN_UNANSWERED_MS)
                && c.is_of(&a.who.address)
                && c.keyed(&a.key)
                && !self.open.iter().any(|o| o.id == c.id)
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
        self.closed.push(d.clone());
        if self.closed.len() > KEEP_CLOSED {
            let n = self.closed.len() - KEEP_CLOSED;
            self.closed.drain(..n);
        }
        Some(d)
    }

    /// Open cards raised about one account-wide cause (`account_cause`) in
    /// several spaces, from before raises were matched so: one each, the
    /// oldest, with every session on it (the rest stopped, each saying which
    /// it joined). The cards kept and those folded into them.
    pub fn fold_account_wide(&mut self, now: u64) -> Vec<(String, Vec<String>)> {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for d in self.open.iter().filter(|d| matches!(d.kind, Kind::Raised | Kind::Choice) && d.hold.is_none() && d.by_tower) {
            if let Some(c) = account_cause(&d.title, &d.detail) {
                groups.entry(account_key(&c)).or_default().push(d.id.clone());
            }
        }
        let mut out = vec![];
        for (key, mut ids) in groups {
            ids.sort_by_key(|id| self.open.iter().find(|d| &d.id == id).map(|d| d.first_ms).unwrap_or(u64::MAX));
            let keep = ids.remove(0);
            let others: Vec<Decision> = ids.iter().filter_map(|id| self.open.iter().find(|d| &d.id == id).cloned()).collect();
            let Some(k) = self.open.iter_mut().find(|d| d.id == keep) else { continue };
            k.key = key;
            for o in &others {
                for w in &o.sessions {
                    if !k.sessions.iter().any(|s| s.address == w.address) {
                        k.sessions.push(w.clone());
                    }
                    // Its own card's pick is what it is told when it is settled.
                    if let Some(t) = pick_text(&o.options) {
                        k.follow_ups.entry(w.address.clone()).or_insert(t);
                    }
                }
                for (a, t) in &o.follow_ups {
                    k.follow_ups.entry(a.clone()).or_insert_with(|| t.clone());
                }
                k.count += o.count;
                k.last_ms = k.last_ms.max(o.last_ms);
                if k.options.is_empty() && !o.options.is_empty() {
                    k.options = o.options.clone();
                    k.kind = Kind::Choice;
                }
                if k.detail.trim().is_empty() && !o.detail.trim().is_empty() {
                    (k.detail, k.full) = (o.detail.clone(), o.full.clone());
                }
                if space_part(k.space.as_deref()) != space_part(o.space.as_deref()) {
                    k.space = None;
                }
            }
            for o in &ids {
                if self.close(o, State::Stopped, now).is_some()
                    && let Some(c) = self.closed.iter_mut().rev().find(|c| &c.id == o)
                {
                    c.answer = format!("joined {keep}: the same account-wide cause");
                }
            }
            if !ids.is_empty() {
                out.push((keep, ids));
            }
        }
        out
    }

    /// The user answered it (`with`: the option's label, or their words).
    pub fn answered(&mut self, id: &str, with: &str, now: u64) -> Option<Decision> {
        self.close(id, State::Answered, now)?;
        let d = self.closed.iter_mut().rev().find(|c| c.id == id)?;
        d.answer = with.trim().to_string();
        Some(d.clone())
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

    /// Who is answering `id` (`Decision::by`), kept as it closes.
    pub fn note_by(&mut self, id: &str, by: &str) {
        if let Some(d) = self.open.iter_mut().find(|d| d.id == id) {
            d.by = by.trim().to_string();
        }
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
                        first_ms: a.at_ms,
                        // The same dialog under another key, beside others who asked its old words: told with them.
                        told: a.replaces.is_some() && !parted,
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
                    // A raise about the same session asking the same (its tower raised what its
                    // dialog asks now, `same_ask`): the dialog is where it is answered, once.
                    let over: Vec<(String, bool)> = self
                        .open
                        .iter()
                        .filter(|r| {
                            matches!(r.kind, Kind::Raised | Kind::Choice)
                                && r.key.starts_with("raise:")
                                && r.sessions.iter().any(|w| w.address == a.who.address)
                                && same_ask(&r.title, &r.options, &a.title, &a.options)
                        })
                        .map(|r| (r.id.clone(), r.told))
                        .collect();
                    // The user was told of it as the raise: the question that takes its place is not told again.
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
            let answering = d.state == State::Answering;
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
                (d.kind, d.turn_end) = (lead.kind, lead.turn_end);
                let twin = titles.iter().filter(|t| **t == normalise(&lead.title)).count() > 1;
                d.title = if twin && !lead.line.is_empty() { lead.line.clone() } else { lead.title.clone() };
                d.detail = lead.detail.clone();
                d.full = lead.full.clone();
                (d.run, d.reading) = (lead.run.clone(), lead.reading);
                if let Some(s) = &lead.does {
                    d.gist = Some(crate::gist::Gist { ask: s.ask.clone(), summary: s.summary.clone(), of: crate::gist::hash(d) });
                }
                d.why = lead.why.clone();
                d.options = lead.options.clone();
                d.scores = lead.scores.clone();
                d.tabs = lead.tabs;
                d.question_id = lead.who.question_id.clone();
            }
            d.state = if mine.iter().any(|a| a.answering) { State::Answering } else { State::Open };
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

    /// The PRs a wait asks the user to merge (`merge_ask`), of `prs` (repo,
    /// number, space): those in the wait's space. Its message may name
    /// more than one ("release PR #41 … after #12 went out").
    fn merge_wait_prs<'a, T>(d: &Decision, prs: &'a [T], of: impl Fn(&T) -> (&str, u64, Option<&str>)) -> Vec<&'a T> {
        if d.kind != Kind::Question || !crate::questions::is_wait(&d.why) {
            return vec![];
        }
        prs.iter()
            .filter(|p| {
                let (repo, n, space) = of(p);
                space_part(space) == space_part(d.space.as_deref()) && merge_ask(&d.title, d.read(), repo, n)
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
            let Some(p) = Self::merge_wait_prs(d, &at, |p| (p.repo.as_str(), p.number, p.space.as_deref())).into_iter().next() else { continue };
            d.hold = Some(Hold { reason: REVIEW_WAITS.into(), by: "tower".into(), since_ms: now, until_prs: vec![], weighed: vec![], seen: d.seen(), expires_ms: None });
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
            let named = Self::merge_wait_prs(d, prs, |p| (p.repo.as_str(), p.number, p.space.as_deref()));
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
        self.open.iter().filter(|d| d.kind == Kind::Merge && d.hold.is_some()).flat_map(|d| d.prs.iter().map(|p| p.key.clone())).collect()
    }

    /// The PRs that wait for a merge, as decisions: one per repo and space,
    /// its PRs in order (into `dev` before into `main`), changed in place. A
    /// decision whose PRs all merged or closed is over.
    pub fn sync_merges(&mut self, prs: &[Pr], now: u64) -> Changes {
        let mut ch = Changes::default();
        // A draft, or one still under review, waits for nobody yet: in when it is ready.
        let waiting: Vec<&Pr> = prs.iter().filter(|p| p.open() && p.waiting && p.ready_for_user()).collect();
        self.settled_prs.retain(|k, _| waiting.iter().any(|p| p.key() == *k));
        let mut groups: BTreeMap<String, Vec<&Pr>> = BTreeMap::new();
        for p in waiting.iter().filter(|p| !self.settled_prs.contains_key(&p.key())) {
            groups.entry(merge_key(p.space.as_deref(), &p.repo)).or_default().push(p);
        }
        for (key, list) in groups.iter_mut() {
            list.sort_by_key(|p| (crate::prs::is_prod(&p.base), p.number));
            let refs: Vec<PrRef> = list.iter().map(|p| PrRef::of(p)).collect();
            let was = self.open.iter().find(|d| d.key == *key);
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
                    (d.sessions, d.prs, d.title, d.options) = (sessions, refs, title, options);
                }
                None => {
                    let d = Decision {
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
                    ch.fresh.push(self.add(d, now));
                }
            }
        }
        let over: Vec<(String, State)> = self
            .open
            .iter()
            .filter(|d| d.kind == Kind::Merge && !groups.contains_key(&d.key))
            .map(|d| {
                let merged = d.prs.iter().any(|r| prs.iter().any(|p| p.key() == r.key && p.state == "merged"));
                (d.id.clone(), if merged { State::Answered } else { State::Stopped })
            })
            .collect();
        for (id, state) in over {
            ch.closed.extend(if state == State::Answered { self.answered(&id, "merged", now) } else { self.close(&id, state, now) });
        }
        // Waits that ask a merge: held while its PR's review is at work, back when it is over without a card.
        self.at_review = prs.iter().filter(|p| p.open() && p.under_review()).map(|p| AtReview { repo: p.repo.clone(), number: p.number, space: p.space.clone() }).collect();
        self.hold_merge_waits(now);
        self.free_merge_waits(prs, now);
        self.settle_merge_raises(prs, now, &mut ch);
        // What a decision on hold waits for merged: it comes back.
        self.wake_on_merged(prs, now);
        ch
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
            let said = self.open.iter().find(|d| d.id == id).map(|d| if d.detail.trim().is_empty() { d.title.clone() } else { d.read().to_string() });
            if let (Some(into), Some(said)) = (into, said)
                && let Some(m) = self.open.iter_mut().find(|m| m.id == into)
                && m.detail.trim().is_empty()
            {
                m.set_detail(&said, false);
            }
            if self.close(&id, state, now).is_some()
                && let Some(d) = self.closed.iter_mut().rev().find(|c| c.id == id)
            {
                d.answer = why;
                ch.closed.push(d.clone());
            }
        }
    }

    /// An open decision about the same thing as a raise, under another key:
    /// the merge it names (or its session's), the question its session
    /// already asks, the failure the tower already put to the user.
    fn same_thing(&self, r: &Raise) -> Option<usize> {
        let why = r.why.trim().to_lowercase();
        let about = |d: &Decision| r.who.as_ref().is_some_and(|w| d.sessions.iter().any(|s| s.address == w.address));
        let same_space = |d: &Decision| space_part(d.space.as_deref()) == space_part(r.space.as_deref());
        match why.as_str() {
            "merge" => {
                // Its own PR, not one it only names ("after MediaRoom #1578"): another's card is another merge.
                let subject = merge_subject(&r.text, &r.detail);
                self.open.iter().position(|d| {
                    d.kind == Kind::Merge
                        && same_space(d)
                        && match &subject {
                            Subject::Keys(keys) => d.prs.iter().any(|p| keys.iter().any(|k| k.eq_ignore_ascii_case(&p.key))),
                            Subject::Number(n) => d.prs.iter().any(|p| p.number == *n),
                            Subject::None => about(d),
                        }
                })
            }
            "waiting" | "blocked" | "question" => self
                .open
                .iter()
                .position(|d| (d.kind.asks() || d.kind == Kind::Blocked) && about(d))
                .or_else(|| self.open.iter().position(|d| matches!(d.kind, Kind::Raised | Kind::Choice) && about(d) && d.why.eq_ignore_ascii_case(&why) && like_words(&d.title, &r.text))),
            "failed" => self.open.iter().position(|d| d.kind == Kind::Failed && about(d)),
            // The same session raising what it raised, in other words: that card, its words brought up to date;
            // or what its own dialog asks already (19 Nov 12:46: the release scope twice; `same_ask`).
            _ => self
                .open
                .iter()
                .position(|d| matches!(d.kind, Kind::Raised | Kind::Choice) && about(d) && d.why.eq_ignore_ascii_case(&why) && like_words(&d.title, &r.text))
                .or_else(|| self.open.iter().position(|d| d.kind.asks() && about(d) && same_ask(&d.title, &d.options, &r.text, &r.options))),
        }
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

    /// `tower raise`: one decision per space and line. The same line again,
    /// or a raise about something already in front of the user, is that
    /// decision once more (`count`, `last_ms`, its session), never a second one.
    pub fn raise(&mut self, r: Raise, now: u64) -> Raised {
        // An account-wide cause (billing, an expired token, an outage): one decision whatever space raised it.
        let account = account_cause(&r.text, &r.detail);
        let key = match &account {
            Some(c) => account_key(c),
            None => raise_key(r.space.as_deref(), &r.text),
        };
        // Another session's raise in the same words is this one only when it stands on the same (`Raise::same_as`).
        let on = |d: &Decision| r.who.as_ref().is_some_and(|w| d.sessions.iter().any(|s| s.address == w.address));
        let by_key = match &account {
            // (What a session raised itself of it is its own card: only a tower knows that the cause is one.)
            Some(_) => {
                let cause = |d: &Decision| d.keyed(&key);
                self.open.iter().position(|d| cause(d) && on(d)).or_else(|| self.open.iter().position(|d| cause(d) && r.by_tower && d.by_tower))
            }
            None => {
                let words = |d: &Decision| d.keyed(&key);
                self.open.iter().position(|d| words(d) && on(d)).or_else(|| self.open.iter().position(|d| words(d) && (r.only_its_line() || r.who.is_none() && d.sessions.is_empty() || r.same_as(d))))
            }
        };
        let mut at = by_key.or_else(|| self.same_thing(&r));
        // A card with others on it never takes one session's new words, detail or answers: they would get the yes to
        // those. It leaves that card for its own. (One for a cause of the whole account it stays on, and what a tower
        // raises of that cause goes onto it.)
        if let (Some(i), Some(w)) = (at, &r.who)
            && matches!(self.open[i].kind, Kind::Raised | Kind::Choice)
            && self.open[i].sessions.len() > 1
            && (account.is_none() || !r.by_tower)
            && !r.word_for_word(&self.open[i])
            && !(account.is_none() && by_key.is_some() && r.detail.trim().is_empty() && r.options.is_empty())
        {
            if !self.open[i].key.starts_with("account:") {
                self.open[i].sessions.retain(|s| s.address != w.address);
            }
            at = None;
        }
        if let Some(i) = at {
            let d = &mut self.open[i];
            d.count += 1;
            d.last_ms = now;
            // Another space's: it is every space's now (the main queue's).
            if account.is_some() && space_part(d.space.as_deref()) != space_part(r.space.as_deref()) {
                d.space = None;
            }
            // What this session is to be told when it is settled: its own pick.
            if account.is_some()
                && let (Some(w), Some(t)) = (r.who.as_ref(), pick_text(&r.options))
            {
                d.follow_ups.insert(w.address.clone(), t);
            }
            // A merge's or a question's sessions are its PRs' and its sets'.
            if !d.kind.asks()
                && d.kind != Kind::Merge
                && let Some(w) = &r.who
                && !d.sessions.iter().any(|s| s.address == w.address)
            {
                d.sessions.push(w.clone());
            }
            let was = (d.detail.clone(), d.full.clone(), d.options.clone());
            if d.options.is_empty() && d.kind == Kind::Raised && !r.options.is_empty() {
                d.options = r.options.clone();
                d.kind = Kind::Choice;
            }
            // Raised again with more to read: the card shows it (a question's or a merge's own stays,
            // but a merge card with nothing to read takes what its session says of it).
            let reads = matches!(d.kind, Kind::Raised | Kind::Choice) || (d.kind == Kind::Merge && d.detail.trim().is_empty());
            if reads && !r.detail.trim().is_empty() {
                d.set_detail(&r.detail, false);
            }
            // It says something else now, a part of it from an earlier raise perhaps: another session's may join it
            // only when that is, to the letter, what a tower raised. (A cause of the whole account is shared in any words.)
            if was != (d.detail.clone(), d.full.clone(), d.options.clone()) {
                d.by_tower = r.by_tower && if account.is_some() { d.by_tower } else { r.word_for_word(d) };
            }
            return Raised { id: d.id.clone(), fresh: false, folded: by_key.is_none(), count: d.count, waiting: d.waiting() };
        }
        // Asked again of what the user answered lately: no card, whoever raised it hears their answer. Where a yes does
        // something that matters it is for one time: a card, which says when they answered it before.
        let before = self.answered_lately(&r, now).map(|c| (c.id.clone(), crate::stakes::each_time(c), Back { why: asked_again(c, now), at_ms: c.closed_ms.unwrap_or(now) }));
        if let Some((id, false, _)) = before {
            return Raised { id, fresh: false, folded: true, count: 1, waiting: 0 };
        }
        let merge = r.why.trim().eq_ignore_ascii_case("merge") && merge_subject(&r.text, &r.detail) != Subject::None;
        let follow_ups: BTreeMap<String, String> = match (&account, r.who.as_ref(), pick_text(&r.options)) {
            (Some(_), Some(w), Some(t)) => [(w.address.clone(), t)].into(),
            _ => BTreeMap::new(),
        };
        let key = self.free_key(&key, r.who.as_ref().map_or("ended", |w| &w.address));
        let mut d = Decision {
            follow_ups,
            key,
            kind: if r.options.is_empty() { Kind::Raised } else { Kind::Choice },
            space: r.space,
            sessions: r.who.into_iter().collect(),
            title: r.text.trim().to_string(),
            detail: detail_cut(&r.detail, false),
            full: full_cut(&r.detail, false),
            why: r.why.trim().to_string(),
            options: r.options,
            by_tower: r.by_tower,
            again: before.map(|(_, _, back)| back),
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
            });
        }
        let waiting = d.waiting();
        Raised { id: self.add(d, now), fresh: true, folded: false, count: 1, waiting }
    }

    /// The raised card the user answered within `ANSWERED_LATELY_MS` that
    /// `r` asks again: raised by or about the same session, under the same
    /// category, word for word (`Raise::word_for_word`). A line that only
    /// sounds alike, or stands on another detail, is something they haven't
    /// read: "Delete the old backups?" of staging, then of production.
    fn answered_lately(&self, r: &Raise, now: u64) -> Option<&Decision> {
        let who = r.who.as_ref()?;
        self.closed.iter().rev().find(|c| {
            matches!(c.kind, Kind::Raised | Kind::Choice)
                && c.state == State::Answered
                && c.closed_ms.is_some_and(|t| now.saturating_sub(t) < ANSWERED_LATELY_MS)
                && space_part(c.space.as_deref()) == space_part(r.space.as_deref())
                && c.sessions.iter().any(|s| s.address == who.address)
                && c.why.trim().eq_ignore_ascii_case(r.why.trim())
                && r.word_for_word(c)
        })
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
                Opt { label: "Try again".into(), why: "its instruction goes to its session once more".into(), ..Default::default() },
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
        let over: Vec<String> =
            self.open.iter().filter(|d| d.kind == Kind::Blocked && d.sessions.iter().any(|w| w.address == address)).map(|d| d.id.clone()).collect();
        Changes { fresh: vec![], closed: over.iter().filter_map(|id| self.answered(id, "in its own terminal", now)).collect() }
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
    /// while they wait. (What a session asks follows its question sets.)
    pub fn space_over(&mut self, space: &str, merges: bool, now: u64) -> Changes {
        let over: Vec<String> =
            self.open.iter().filter(|d| d.in_space(space) && !d.kind.asks() && (merges || d.kind != Kind::Merge)).map(|d| d.id.clone()).collect();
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
        d.hold = Some(Hold { reason, by: by.trim().to_string(), since_ms: now, until_prs: until, weighed: vec![], seen: d.seen(), expires_ms: None });
        d.back = None;
        Ok(d.clone())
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
                let h = d.hold.as_ref()?;
                match (h.expires_ms, h.by == "tower") {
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
            let _ = self.unhold(&id, &why, now);
        }
    }

    /// The user dismissed it. A merge's PRs make no decision again while
    /// they wait; a question's sets are dismissed by the daemon.
    pub fn dismiss(&mut self, id: &str, now: u64) -> Result<Decision> {
        let Some(d) = self.open.iter().find(|d| d.id == id) else {
            match self.find(id) {
                Some(d) => bail!("{id} is {} already", d.state.word()),
                None => bail!("no decision {id} (`tower decisions` lists them)"),
            }
        };
        for p in d.prs.clone() {
            self.settled_prs.insert(p.key, State::Dismissed);
        }
        Ok(self.close(id, State::Dismissed, now).expect("open"))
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
    /// Each session its own words (an account-wide decision settled: each re-runs its own PR's CI).
    SendEach { to: Vec<(Who, String)>, label: String },
    /// More for a merge card's PRs: each session gets its PRs' message (address, text); the card stays open for the merge.
    PrNote { to: Vec<(String, String)>, prs: Vec<String>, text: String },
    /// A Claude Code update's changes: looked into (a finding in the tower's own repo), or dismissed.
    ClaudeCode { version: String, look: bool, label: String },
}

/// What a PR's session is sent when the user asks for more on its merge
/// card: which PRs, the user's words, and what to do with them.
pub fn pr_note_text(prs: &[&PrRef], text: &str) -> String {
    let which: Vec<String> = prs.iter().map(|p| format!("PR #{} ({}, into {})", p.number, p.repo, if p.base.is_empty() { "?" } else { &p.base })).collect();
    let (one, it) = if prs.len() == 1 { (which.join(""), "it") } else { (format!("your PRs {}", which.join(" and ")), "them") };
    format!(
        "[tower] Before merging {one}, the user wants more on {it}: {}\n\nMake this change on {it}: commit it on the PR's branch and push, so {it} carries it. Then say in a line or two what you changed. Don't merge {it}: the user still does, from its merge card.",
        text.trim()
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
                    let stop = ["stop", "leave", "no", "don't", "forget"].iter().any(|w| l.split(|c: char| !c.is_alphanumeric() && c != '\'').any(|x| x == *w));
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
        // Herdr not answering: the user restarts it; nothing is sent, nothing done.
        Kind::Choice if d.why == HERDR_WHY => {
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
            let (text, label) = match (choice, other) {
                (Some(n), _) => {
                    let o = option(n)?;
                    let label = o.label.trim().trim_end_matches('.').to_string();
                    (if o.text.is_empty() { format!("About \"{about}\": the user decided: {label}.") } else { o.text.clone() }, label)
                }
                (None, Some(text)) => (format!("About \"{about}\": the user says: {text}"), text.to_string()),
                (None, None) => {
                    bail!("give {{\"choice\": n}} or {{\"other\": \"text\"}} (`tower dismiss {}` closes it without an answer)", d.id)
                }
            };
            let mut to: Vec<Who> = d.sessions.iter().filter(|w| w.waiting).cloned().collect();
            // A PR's review the two sessions can't agree on (`reviews`): the user's word is for both.
            if to.is_empty() || d.why == "review" {
                to = d.sessions.clone();
            }
            // One account-wide cause, many sessions: an option's words were one session's (its PR, its run).
            if d.key.starts_with("account:") && choice.is_some() {
                let n = choice.unwrap_or(0);
                let settled = d.options.iter().position(|o| o.pick).unwrap_or(0) == n;
                let each = to
                    .into_iter()
                    .map(|w| {
                        let words = match d.follow_ups.get(&w.address) {
                            Some(own) if settled => own.clone(),
                            _ if settled => format!(
                                "About \"{about}\": the user settled it ({label}). Re-run your own PR's CI checks that didn't start (`gh run rerun <its run id> --repo <its repo>`), wait until they are green, and report the result."
                            ),
                            _ => format!("About \"{about}\": the user decided: {label}."),
                        };
                        (w, words)
                    })
                    .collect();
                return Ok(Act::SendEach { to: each, label });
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

    /// GitHub Actions for eyzhub stopped starting jobs (failed payments, a
    /// spending limit): three spaces raised it in their own words, and it was
    /// three cards (d7ad277fbca3a, d1c9e62997319, d40d95d8e4dcd). One
    /// account-wide cause is one decision, with every waiting session on it,
    /// whatever space raised it; cards open from before are folded on load.
    #[test]
    fn a_long_question_shows_a_short_line_and_a_summary_and_keeps_all_of_it_to_read() {
        let message = format!("Dev is ahead of production.\n\n{}\n\nMay I open the release PR now? The merge stays yours.", "- **One** change, tested on staging.\n".repeat(60));
        let question = format!("May I open the release PR from dev into main now, carrying {}and leaving the merge to you?", "the cache switch that stays off, ".repeat(4));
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
        assert!(!v["summary"].as_str().unwrap().contains(['*', '…']));
        assert_eq!((v["full"].as_str().unwrap(), v["title_full"].as_str().unwrap()), (message.as_str(), question.as_str()));
        // Made: its headline and its summary; the question whole leads the detail, for an app that knows neither.
        let of = crate::gist::hash(&d);
        b.open[0].gist = Some(crate::gist::Gist { ask: "Open the release PR from dev into main now?".into(), summary: "It carries one switch, still off.".into(), of });
        let v = b.find(&id).unwrap().view(false);
        assert_eq!((v["title"].as_str().unwrap(), v["summary"].as_str().unwrap()), ("Open the release PR from dev into main now?", "It carries one switch, still off."));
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
        // Settled ("I fixed billing"): each waiting session hears its own re-run; one that gave none, what to do with its own PR.
        let Act::SendEach { to, label } = act(d, &json!({ "choice": 0 }), true).unwrap() else { panic!("each its own") };
        let said: BTreeMap<&str, &str> = to.iter().map(|(w, t)| (w.address.as_str(), t.as_str())).collect();
        assert_eq!(label, "I fixed billing: re-run the check");
        assert_eq!(said["t1t8"], rerun993);
        assert_eq!(said["t1sx"], "Billing is fixed: re-run your PR's checks.", "its own raise's pick");
        for w in ["t1sv", "t1nt"] {
            assert!(said[w].contains("Re-run your own PR's CI checks that didn't start") && !said[w].contains("44602011182"), "{w}: {}", said[w]);
        }
        // Left for now: the same plain word to each, no one's run.
        let Act::SendEach { to, .. } = act(d, &json!({ "choice": 1 }), true).unwrap() else { panic!() };
        assert!(to.iter().all(|(_, t)| t.ends_with("the user decided: Leave it for now.")));
        // Three a tower raised, each under its own space's key: folded into the oldest when the tower loads.
        let mut old = Book::default();
        for (n, (sp, who, t, dt)) in [first, second, third].into_iter().enumerate() {
            let d = Decision {
                key: raise_key(Some(sp), t),
                kind: if n == 2 { Kind::Choice } else { Kind::Raised },
                space: Some(sp.into()),
                sessions: vec![Who::new(who, who)],
                title: t.into(),
                detail: dt.into(),
                why: "money".into(),
                options: if n == 2 { opts() } else { vec![] },
                first_ms: 10 + n as u64,
                by_tower: true,
                ..Default::default()
            };
            old.add(d, 10 + n as u64);
        }
        let keep = old.open[0].id.clone();
        let folded = old.fold_account_wide(100);
        // What the folded cards' own sessions are told when it's settled: their own pick (t1sx's, here).
        assert_eq!(old.open[0].follow_ups.get("t1sx").map(String::as_str), Some("Billing is fixed: re-run your PR's checks."));
        assert_eq!(folded.len(), 1);
        assert_eq!((folded[0].0.as_str(), folded[0].1.len()), (keep.as_str(), 2));
        assert_eq!(old.open.len(), 1);
        let k = &old.open[0];
        assert_eq!((k.key.as_str(), k.space.clone(), k.sessions.len(), k.kind), ("account:github:billing", None, 3, Kind::Choice));
        assert!(old.closed.iter().all(|c| c.state == State::Stopped && c.answer == format!("joined {keep}: the same account-wide cause")));
        assert!(old.fold_account_wide(101).is_empty(), "once");
        // A later raise of it, from yet another space, joins that one.
        assert_eq!(old.raise(raise("kb-full-dump", "t1s4", "GitHub Actions jobs don't start: the eyzhub spending limit is reached", "", vec![]), 200).id, keep);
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
        recommended.recommendations = Some(vec![crate::questions::TabRecs { tab: 0, options: vec![crate::questions::Rec { label: "Keep it".into(), why: "it is in use".into(), choice: json!(1) }] }]);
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

    #[test]
    fn a_raise_is_shared_only_word_for_word() {
        let raise = |a: &str, detail: &str| Raise { by_tower: true, space: Some("Shop".into()), who: who(a), why: "delete".into(), text: "Delete the old backups?".into(), detail: detail.into(), options: vec![] };
        let mut b = Book::default();
        let staging = b.raise(raise("t1", "The 40 GB on the staging database."), MIN);
        let production = b.raise(raise("t2", "The 40 GB on the production database."), 2 * MIN);
        assert!(staging.fresh && production.fresh && staging.id != production.id);
        let to = |b: &Book, id: &str| match act(b.find(id).unwrap(), &json!({ "other": "yes" }), true).unwrap() {
            Act::Send { to, .. } => to.into_iter().map(|w| w.address).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        assert_eq!((to(&b, &staging.id), to(&b, &production.id)), (vec!["t1".to_string()], vec!["t2".to_string()]));
        // The same, word for word: one card, one answer. Raised again by its own session: its card.
        let same = b.raise(raise("t3", "The 40 GB on the staging database."), 3 * MIN);
        assert_eq!((same.id.clone(), same.fresh, to(&b, &same.id).len()), (staging.id.clone(), false, 2));
        assert_eq!(b.raise(raise("t2", "The 40 GB on the production database, and the logs."), 4 * MIN).id, production.id);
        // One of the two means something else now: it leaves the card.
        let moved = b.raise(raise("t3", "The 40 GB on the test database."), 5 * MIN);
        assert!(moved.fresh);
        assert_eq!((to(&b, &staging.id), to(&b, &moved.id)), (vec!["t1".to_string()], vec!["t3".to_string()]));
        // With nothing but its line, nobody can tell: its own.
        assert!(b.raise(raise("t4", ""), 6 * MIN).fresh && b.raise(raise("t5", ""), 7 * MIN).fresh);
        // About a session that has ended: never the words on another session's card.
        let ended = b.raise(Raise { who: None, ..raise("", "The 40 GB on the archive.") }, 7 * MIN);
        assert!(ended.fresh && b.find(&production.id).unwrap().detail.contains("production") && b.find(&staging.id).unwrap().detail.contains("staging"));
        assert!(b.dismiss(&ended.id, 7 * MIN).is_ok());
        // The answer given for staging isn't passed on for another database.
        assert!(b.answered(&staging.id, "yes", 8 * MIN).is_some());
        assert!(b.raise(raise("t6", "The 40 GB on the billing database."), 9 * MIN).fresh);
        assert!(b.raise(Raise { who: None, ..raise("", "The 40 GB on the photo store.") }, 9 * MIN).fresh);
        // Nor to another session, word for word though it is; nor to its own: a deletion is asked every time.
        for a in ["t6b", "t1"] {
            let mut b = b.clone();
            let again = b.raise(raise(a, "The 40 GB on the staging database."), 9 * MIN);
            assert!(again.fresh && again.id != staging.id, "{a}");
        }
    }

    /// Two sessions share a raise; one of them raises again in like words about something else, or the same line sends
    /// other words. On the shared card the yes would go to both.
    #[test]
    fn a_shared_raise_never_takes_one_sessions_new_words() {
        let raise = |a: &str, text: &str, detail: &str, sends: &str| Raise {
            by_tower: true,
            space: Some("Shop".into()),
            who: who(a),
            why: "delete".into(),
            text: text.into(),
            detail: detail.into(),
            options: vec![Opt { label: "Yes".into(), text: sends.into(), ..Default::default() }],
        };
        for (text, detail) in [("Delete the old backups?", "In production."), ("Delete the old backups now?", "In production."), ("Delete the old backups now?", "")] {
            let mut b = Book::default();
            let one = b.raise(raise("t1", "Delete the old backups?", "In staging.", ""), MIN);
            assert_eq!(b.raise(raise("t2", "Delete the old backups?", "In staging.", ""), 2 * MIN).id, one.id);
            let new = b.raise(raise("t2", text, detail, ""), 3 * MIN);
            assert!(new.fresh, "{text} {detail}");
            assert_eq!(seated(&b), [(one.id.clone(), vec!["t1".to_string()]), (new.id.clone(), vec!["t2".to_string()])], "{text} {detail}");
            assert_eq!(b.find(&one.id).unwrap().detail, "In staging.");
        }
        let mut b = Book::default();
        let one = b.raise(raise("t1", "Roll it out?", "Build 7 is green.", "Deploy to staging"), MIN);
        let two = b.raise(raise("t2", "Roll it out?", "Build 7 is green.", "Deploy to production"), 2 * MIN);
        assert!(two.fresh && one.id != two.id, "another answer behind the same button");
        // A cause of the whole account stays every waiting session's, whatever one of them raises next.
        let mut b = Book::default();
        let billing = "GitHub Actions billing: the payment failed and no job starts. Fix the billing?";
        let one = b.raise(raise("t1", billing, "", ""), MIN);
        assert_eq!(b.raise(raise("t2", billing, "", ""), 2 * MIN).id, one.id);
        assert!(b.open[0].key.starts_with("account:"));
        let own = b.raise(raise("t2", "Fix the failed payment job in the shop?", "It counts an order twice.", ""), 3 * MIN);
        assert!(own.fresh);
        assert_eq!(b.find(&one.id).unwrap().sessions.len(), 2);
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
                },
                questions::Rec { label: "Deploy now".into(), why: "the checks pass".into(), choice: json!({ "other": "Deploy now." }) },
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
        // Raised with a detail; raised again with another: the card shows the latest.
        let mut b = Book::default();
        let r = Raise { by_tower: true, space: Some("Shop".into()), who: None, why: "deploy".into(), text: "Deploy the tickets change?".into(), detail: "x".repeat(900), options: vec![] };
        let id = b.raise(r.clone(), MIN).id;
        let d = b.find(&id).unwrap();
        assert_eq!((d.detail.chars().count(), d.detail.ends_with('…')), (DETAIL, true));
        b.raise(Raise { detail: "kubectl rollout restart deploy/tickets".into(), ..r.clone() }, 2 * MIN);
        assert_eq!(b.find(&id).unwrap().detail, "kubectl rollout restart deploy/tickets");
        b.raise(Raise { detail: String::new(), ..r }, 3 * MIN);
        assert_eq!(b.find(&id).unwrap().detail, "kubectl rollout restart deploy/tickets", "raised again with none: it keeps it");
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
        let second = b.raise(raise("t2", "Deploy the tickets change to production?"), 2 * MIN);
        let third = b.raise(raise("t3", " Deploy the tickets change to production? "), 3 * MIN);
        assert_eq!((second.id.as_str(), second.fresh, third.fresh, third.count, third.waiting), (first.id.as_str(), false, false, 3, 3));
        assert_eq!(b.open.len(), 1);
        let d = &b.open[0];
        assert_eq!((d.kind, d.first_ms, d.last_ms, d.why.as_str()), (Kind::Raised, MIN, 3 * MIN, "deploy"));
        assert_eq!(said("s-t1", &d.title, None), "s-t1 needs you: Deploy the tickets change to production?");
        // The same session raising it again adds nobody.
        assert_eq!(b.raise(raise("t1", "Deploy the tickets change to production?"), 4 * MIN).waiting, 3);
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
        let r =
            b.raise(Raise { by_tower: true, detail: "The two new columns.".into(), space: None, who: who("t1"), why: "deploy".into(), text: "Deploy the tickets change?".into(), options: options.clone() }, MIN);
        b.raise(
            Raise { by_tower: true, detail: "The two new columns.".into(), space: None, who: who("t2"), why: "deploy".into(), text: "Deploy the tickets change?".into(), options: options.clone() },
            MIN,
        );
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
        let raise = |w: &str| Raise { by_tower: true, space: Some("shop".into()), who: who(w), why: "review".into(), text: title.clone(), detail: detail.clone(), options: options.clone() };
        let first = b.raise(raise("t1"), MIN);
        let second = b.raise(raise("t2"), MIN);
        assert_eq!((first.id.clone(), first.fresh, second.fresh), (second.id.clone(), true, false), "one decision about both");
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
        b.raise(Raise { space: Some("isa".into()), who: who("t3"), why: "design".into(), text: "tabs or a sidebar".into(), ..Default::default() }, 15 * MIN);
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
    fn a_raise_about_what_is_already_in_front_of_the_user_joins_it() {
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
        // A session that already waits for the user, and a failure already put to them.
        assert_eq!(b.raise(raise("t2", "waiting", "The api session needs the APK tested"), 2 * MIN).id, asks);
        assert_eq!(b.raise(raise("t3", "failed", "The login fix failed again"), 2 * MIN).id, failed);
        assert_eq!(b.open.len(), 3, "no fourth decision");
        // Something else about the same session is its own decision.
        assert!(b.raise(raise("t2", "money", "Turn on the paid SMS provider?"), 2 * MIN).fresh);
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
        let id = b.raise(raise("t1"), MIN).id;
        b.raise(raise("t2"), MIN);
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
        // A file that doesn't parse is kept aside, never lost.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Book::load(&path), Book::default());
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
        // `tower raise` about it joins it.
        let r = b.raise(Raise { by_tower: true, detail: String::new(), space: Some("Shop".into()), who: Some(who()), why: "blocked".into(), text: "api is blocked on a dialog".into(), options: vec![] }, 3 * MIN);
        assert_eq!((r.id.as_str(), r.fresh), (first.id.as_str(), false));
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
        for request in ["Still waiting on you: merging #41 into the trunk, then I ship the sandbox build.", "Over to you for the merge of #41; after that I keep an eye on the sandbox.", ask] {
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

    /// 19 Nov 12:46–12:47 (found by t13z): the space's tower raised the
    /// release scope about t1mv while t1mv's own dialog asked it, and the
    /// user answered "All of dev" on both. Whichever comes second joins the
    /// first: a raise joins the session's open question in like words, and
    /// a dialog that comes after a raise takes its place.
    #[test]
    fn a_raise_and_its_sessions_own_question_about_the_same_are_one_card() {
        let scope = "MediaRoom's production release: ship only the support attachments, or all of dev?";
        let raise = |text: &str| Raise { by_tower: true, space: Some(SPACE.into()), who: who("t1mv"), why: "deploy".into(), text: text.into(), detail: String::new(), options: vec![] };
        // The raise first, then the dialog: the dialog's card, and the raise is over in it.
        let mut b = Book::default();
        let r = b.raise(raise(scope), MIN);
        let dialog = waits("t1mv", "mediaroom", SPACE, "Ship only the support attachments to production, or all of dev?");
        let ch = b.sync_questions(&asked_all(std::slice::from_ref(&dialog)), &|_| State::Stopped, 2 * MIN);
        assert_eq!(ch.fresh.len(), 1);
        assert_eq!(b.open.len(), 1);
        assert!(b.open[0].kind.asks());
        let over = b.closed.iter().find(|c| c.id == r.id).unwrap();
        assert!(over.state == State::Stopped && over.answer.starts_with("asked in its session's own question"));
        // The dialog first, then the raise: the raise joins the dialog's card.
        let mut b = Book::default();
        b.sync_questions(&asked_all(std::slice::from_ref(&dialog)), &|_| State::Stopped, MIN);
        let q = b.open[0].id.clone();
        let r = b.raise(raise(scope), 2 * MIN);
        assert_eq!((r.id, r.fresh, b.open.len()), (q, false, 1));
        // Another session's raise, or other words: its own card.
        assert!(b.raise(Raise { who: who("t1n0"), ..raise(scope) }, 3 * MIN).fresh);
        assert!(b.raise(raise("Turn the notification flag on in production?"), 4 * MIN).fresh);
    }

    /// 26 Nov (a launched space's lone session, its first turn over): its
    /// turn-end message asked three things (publish? the homepage? the
    /// font and the boat's size?), and the space's tower raised them too, in
    /// other words: "should it be pushed and published, and … the font and
    /// the boat's final size first?". The question's card came 18 s later,
    /// once its answers were scored, beside the raise: two cards and two
    /// alerts ("needs you: …", then "asks: … (and 2 more)") for one thing.
    /// The user answered the question in their words, then the raise's
    /// first option, and the session was sent that option's words again.
    /// Now the question takes the raise's place (the raise's first answer
    /// is the question's first, word for word), and as the user was told of
    /// the raise, the question isn't told again.
    #[test]
    fn a_raise_and_its_sessions_turn_end_question_in_other_words_with_the_same_answers_are_one_card_told_once() {
        const SPACE: &str = "paper-boat-film";
        let keep = "Keep the film local and unpushed for now; no PR.";
        let raise = Raise {
            by_tower: true,
            space: Some(SPACE.into()),
            who: who("t9"),
            why: "design".into(),
            text: "The paper boat film is done locally; the quote is still under copyright, so should it be pushed and published, and do you want to settle the font and the boat's final size first?".into(),
            detail: "Three local commits, not pushed.".into(),
            options: vec![
                Opt { label: "Keep it local for now".into(), why: "nothing goes public".into(), pick: true, text: keep.into(), ..Default::default() },
                Opt { label: "Push and open a PR into dev".into(), text: "Push your branch and open the PR into dev; keep the page unlisted.".into(), ..Default::default() },
                Opt { label: "Tweak first".into(), text: "Try a handwriting font first and show me stills.".into(), ..Default::default() },
            ],
        };
        let mut b = Book::default();
        let r = b.raise(raise.clone(), MIN);
        assert!(r.fresh);
        // Its line was told: "needs you: …".
        assert_eq!(b.claim_told(&r.id), Some(true));
        // The session's own question, from the same turn's end, read and scored a little later.
        let message = "My part is finished: three local commits, not pushed.\n\nWhat's left is your call:\n- Publishing: the quote is under copyright.\n- Placement: whether it ever goes on the homepage.\n- Look: which font, and how small the boat ends up.";
        let mut set = questions::text_set("t9", "film", message, "make the paper boat film");
        set.space = Some(SPACE.into());
        set.tabs = ["Push and publish the film, given the quote is under copyright?", "Should a version ever go on the homepage?", "Keep this font or a handwriting one, and how small should the boat end?"]
            .iter()
            .map(|q| questions::Tab { title: "Reply".into(), question: q.to_string(), allows_other: true, ..Default::default() })
            .collect();
        let rec = |label: &str, words: &str| questions::Rec { label: label.into(), why: String::new(), choice: json!({ "other": words }) };
        set.recommendations = Some(vec![
            questions::TabRecs { tab: 0, options: vec![rec("Keep it local for now", keep), rec("Push and open a PR into dev", "Push your branch and open the PR into dev.")] },
            questions::TabRecs { tab: 1, options: vec![rec("No, its own page", "Keep it as its own page."), rec("Yes, later", "Plan a short version later.")] },
            questions::TabRecs { tab: 2, options: vec![rec("Keep the font", "Keep the font and make the boat smaller at the end."), rec("Try another", "Try a handwriting font.")] },
        ]);
        set.state.decision = crate::daemon::card::Decision::Escalated;
        set.reason = "it deploys or releases".into();
        let a = asked_all(std::slice::from_ref(&set));
        // Not like words: only their answers say it is the same thing.
        assert!(!like_words(&raise.text, &a[0].title), "{}", a[0].title);
        let ch = b.sync_questions(&a, &|_| State::Stopped, MIN + 18_000);
        // One card: the session's own question, where it is answered once.
        assert_eq!(ch.fresh.len(), 1);
        assert_eq!(b.open.len(), 1, "{:?}", b.open.iter().map(|d| &d.title).collect::<Vec<_>>());
        assert!(b.open[0].kind.asks() && b.open[0].title.starts_with("Push and publish the film"));
        let over = b.closed.iter().find(|c| c.id == r.id).unwrap();
        assert!(over.state == State::Stopped && over.answer.starts_with("asked in its session's own question"), "{over:?}");
        assert!(ch.closed.iter().any(|c| c.id == r.id));
        // Told as the raise: the question's "asks: …" isn't said again.
        assert_eq!(b.claim_told(&ch.fresh[0]), Some(false));
        // The question first, the raise after it: the raise joins the question's card.
        let mut b = Book::default();
        b.sync_questions(&a, &|_| State::Stopped, MIN);
        let q = b.open[0].id.clone();
        let again = b.raise(raise.clone(), 2 * MIN);
        assert_eq!((again.id, again.fresh, b.open.len()), (q, false, 1));
        // Short answers alike ("Not yet", "Yes") are no sign: another question stays its own card.
        let mut b = Book::default();
        let short = |l: &str| Opt { label: l.into(), ..Default::default() };
        let r = b.raise(Raise { options: vec![short("Yes"), short("Not yet")], text: "Turn the beta flag on for everyone?".into(), ..raise.clone() }, MIN);
        let mut other = questions::text_set("t9", "film", "Which port should the preview use, 3000 or 3001?", "");
        other.space = Some(SPACE.into());
        other.recommendations = Some(vec![questions::TabRecs { tab: 0, options: vec![rec("Yes", "Yes"), rec("Not yet", "Not yet")] }]);
        other.state.decision = crate::daemon::card::Decision::Escalated;
        b.sync_questions(&asked_all(std::slice::from_ref(&other)), &|_| State::Stopped, 2 * MIN);
        assert_eq!(b.open.len(), 2);
        assert!(b.find(&r.id).is_some_and(|d| d.closed_ms.is_none()));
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

    /// 19 Nov 12:04–12:12: #1578 was raised four times, the release scope
    /// twice, each after the user had answered the one before. The same
    /// session asking the same in other words while its card is open joins
    /// that card. Once answered, a raise word for word is no card (whoever
    /// raised it hears the answer) only where a yes does nothing that matters.
    #[test]
    fn what_the_user_answered_lately_is_passed_on_only_word_for_word_and_where_nothing_hangs_on_it() {
        let ask = |why: &str, text: &str, session: &str| Raise { by_tower: true, space: Some(SPACE.into()), who: who(session), why: why.into(), text: text.into(), detail: "Both are drawn.".into(), options: vec![] };
        let line = "Tabs or a sidebar for the menu page?";
        let mut b = Book::default();
        let r = b.raise(ask("design", line, "t1"), MIN);
        let again = b.raise(ask("design", "Tabs or a sidebar for the menu page? The sidebar is wider.", "t1"), 2 * MIN);
        assert_eq!((again.id.clone(), again.fresh, b.open.len()), (r.id.clone(), false, 1), "other words, the same card");
        b.answered(&r.id, "Tabs", 3 * MIN);
        let late = b.raise(ask("design", line, "t1"), 4 * MIN);
        assert_eq!((late.id.clone(), late.fresh, b.open.len()), (r.id.clone(), false, 0), "answered: no card, the answer stands");
        assert_eq!(b.find(&r.id).map(|d| d.answer.clone()), Some("Tabs".to_string()));
        // Another session, another category, half an hour later: a card.
        assert!(b.clone().raise(ask("design", line, "t2"), 5 * MIN).fresh);
        assert!(b.raise(ask("question", line, "t1"), 5 * MIN).fresh);
        let mut b = Book::default();
        let r = b.raise(ask("design", line, "t1"), MIN);
        b.answered(&r.id, "Tabs", 3 * MIN);
        let later = b.raise(ask("design", line, "t1"), 3 * MIN + ANSWERED_LATELY_MS);
        assert!(later.fresh && b.find(&later.id).unwrap().again.is_none());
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

    /// What can't be taken back is asked every time, word for word the same
    /// though it is: a new card, told, that says when the user answered the
    /// last one. An answer still on its way to that one doesn't reach it.
    #[test]
    fn what_matters_is_asked_again_and_says_when_it_was_answered() {
        for (why, text, detail, options) in [
            ("merge", "Merge the price list?", "It is green.", vec![]),
            ("deploy", "Roll out build 7?", "It is green.", vec![]),
            ("delete", "Delete the old backups?", "In staging.", vec![]),
            ("data", "Go on with the import?", "The menu's rows.", vec![]),
            ("secrets", "Go on?", "The shop's sign-in.", vec![]),
            ("money", "Go on?", "The bigger plan.", vec![]),
            // Raised under a category that says nothing of it, or a new one.
            ("waiting", "Delete the old backups?", "", vec![]),
            ("waiting", "Go on?", "Then the old orders are wiped.", vec![]),
            ("design", "Which one?", "", vec![Opt { label: "The first".into(), text: "Deploy the first one to production.".into(), ..Default::default() }]),
            ("question", "Soll ich die alten Bestellungen löschen?", "", vec![]),
            ("waiting", "The plan with more seats?", "It is 40 € a month.", vec![]),
            ("waiting", "GitHub's token expired: go on with yours?", "", vec![]),
            ("something new", "Go on?", "", vec![]),
        ] {
            let ask = || Raise { by_tower: true, space: Some("Shop".into()), who: who("t1"), why: why.into(), text: text.into(), detail: detail.into(), options: options.clone() };
            let mut b = Book::default();
            let one = b.raise(ask(), MIN);
            b.claim_told(&one.id);
            b.answered(&one.id, "Yes", 2 * MIN);
            let two = b.raise(ask(), 5 * MIN);
            assert!(two.fresh && two.id != one.id, "{why}: {text}");
            let d = b.find(&two.id).unwrap();
            assert_eq!(d.again.as_ref().map(|a| a.why.as_str()), Some("Asked again, 3 minutes after you answered \"Yes\""), "{why}: {text}");
            assert_eq!(d.again.as_ref().map(|a| a.at_ms), Some(2 * MIN), "the time beside it is when they answered");
            assert!(!d.told && d.state != State::Answered && b.find(&one.id).is_some_and(|o| o.state == State::Answered), "{why}: {text}");
        }
    }

    /// What a session raises itself stands for that session alone, word for
    /// word the same as another's though it is, and also for a cause of the
    /// whole account; a tower's raise about both is one card.
    #[test]
    fn a_sessions_own_raise_never_joins_another_sessions() {
        let billing = "GitHub Actions billing: the payment failed and no job starts. Fix the billing?";
        for (text, detail) in [("Reset the test database?", "It has last week's orders."), (billing, "Every PR waits.")] {
            let raise = |a: &str, by_tower: bool| Raise { by_tower, space: Some("Shop".into()), who: who(a), why: "data".into(), text: text.into(), detail: detail.into(), options: vec![] };
            for (first, second, cards) in [(true, true, 1), (true, false, 2), (false, true, 2), (false, false, 2)] {
                let mut b = Book::default();
                let one = b.raise(raise("t1", first), MIN);
                let two = b.raise(raise("t2", second), 2 * MIN);
                assert_eq!((b.open.len(), two.fresh), (cards, cards == 2), "{text}: {first} {second}");
                assert_eq!(seated(&b).iter().map(|(_, s)| s.len()).sum::<usize>(), 2);
                // Again, each finds its own.
                assert_eq!((b.raise(raise("t1", first), 3 * MIN).id, b.raise(raise("t2", second), 3 * MIN).id), (one.id.clone(), two.id.clone()));
                // A restart joins none of them either.
                b.fold_account_wide(4 * MIN);
                assert_eq!(b.open.len(), cards, "{text}: {first} {second}");
                // On a card a tower raised about both, one raises just that itself: it is on it already.
                if cards == 1 {
                    let own = b.raise(raise("t2", false), 5 * MIN);
                    assert_eq!((own.id, b.open.len(), b.open[0].sessions.len()), (one.id.clone(), 1, 2));
                    // Anything else it raises is its own.
                    let other = b.raise(Raise { detail: "And this month's.".into(), ..raise("t2", false) }, 6 * MIN);
                    assert!(other.fresh && b.find(&other.id).unwrap().sessions.len() == 1);
                    assert_eq!(b.find(&one.id).unwrap().detail, detail);
                    assert!(!b.find(&one.id).unwrap().follow_ups.contains_key("t2"));
                }
            }
        }
    }

    /// Many raises at random, in lines, details and answers that sound alike,
    /// by three sessions and their tower, answered now and then: nobody gets
    /// an answer to anything but what they raised, word for word, and a card
    /// of several says just what a tower raised about each of them.
    #[test]
    fn no_raise_gets_an_answer_that_was_for_another() {
        let mut seed = 7u64;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let (mut passed_on, mut shared) = (0, 0);
        for _ in 0..400 {
            let mut b = Book::default();
            // What each session raised last on a card, and all it ever raised there.
            let mut raised: BTreeMap<(String, String), Vec<Raise>> = BTreeMap::new();
            for step in 1..=40u64 {
                let session = ["t1", "t2", "t3"][pick(3)];
                let r = Raise {
                    space: Some("Shop".into()),
                    who: who(session),
                    why: ["design", "waiting", "delete"][pick(3)].into(),
                    text: ["Hide the old menu?", "Hide the old menu now?", "Hide the old menu on the front page?", "Delete the old menu?"][pick(4)].into(),
                    detail: ["", "On the test page.", "On the front page."][pick(3)].into(),
                    options: [vec![], vec![("Yes", "")], vec![("Yes", "Hide it everywhere.")]][pick(3)].iter().map(|(l, t)| Opt { label: l.to_string(), text: t.to_string(), ..Default::default() }).collect(),
                    by_tower: pick(3) > 0,
                };
                let said = |r: &Raise| (r.text.clone(), r.detail.clone(), r.options.clone());
                let got = b.raise(r.clone(), step * MIN);
                let d = b.find(&got.id).unwrap().clone();
                let mine = raised.entry((got.id.clone(), session.to_string())).or_default();
                if d.state == State::Answered {
                    passed_on += 1;
                    assert!(!mine.is_empty() && said(&r) == (d.title.clone(), d.detail.clone(), d.options.clone()) && r.why == d.why, "{r:?} got the answer to {d:?}");
                    assert!(r.why != "delete" && !r.text.contains("Delete"), "{r:?}");
                    continue;
                }
                mine.push(r.clone());
                if d.sessions.len() > 1 {
                    shared += 1;
                    for w in &d.sessions {
                        let theirs = &raised[&(d.id.clone(), w.address.clone())];
                        assert!(theirs.iter().any(|m| m.by_tower && said(m) == (d.title.clone(), d.detail.clone(), d.options.clone())), "{} never had {d:?}", w.address);
                    }
                }
                if pick(3) == 0 && !b.open.is_empty() {
                    let id = b.open[pick(b.open.len())].id.clone();
                    b.answered(&id, "Yes", step * MIN + 1);
                }
            }
        }
        assert!(passed_on > 50 && shared > 200, "both came up: {passed_on}, {shared}");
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
        // Long after: a new card.
        b.sync_merges(&[], 6 * MIN);
        assert_ne!(b.sync_merges(&prs, 6 * MIN + AGAIN_MS).fresh[0], id);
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
        // Raised again while it waits: the same raise, the same answer.
        let again = b.raise(merge_raise(SPACE, "t22g", title, &format!("{detail} Still open.")), 3 * MIN);
        assert_eq!((again.id.clone(), again.fresh), (r.id.clone(), false));
        assert_eq!(merge_raise_reply(b.find(&r.id).unwrap(), None), Some(held));
        // The review agrees: its merge card comes, the raise goes into it, and its answer names the card.
        p.review = Some(crate::reviews::Brief { status: "agreed".into(), ..Default::default() });
        let ch = b.sync_merges(std::slice::from_ref(&p), 4 * MIN);
        let card = ch.fresh.first().cloned().expect("its merge card");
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
}
