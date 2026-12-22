//! The tower drives a space to its goal (`[drive]` in config.toml, `tower
//! drive`, on by default): when every session there has stopped short of
//! what counts as done, and nothing is at work or on its way, the space's
//! own tower gets one note (`note`): the goal, each done-when with its
//! state and evidence, what each session last said is left, and what waits
//! for the user. It answers by handing out the next step, by raising what
//! only the user can decide, or by saying the goal is met, with evidence.
//!
//! - **What is kept** (`Drive`, in the space's mission): the done-whens met
//!   and how that was shown, the steps handed out, today's notes, what it
//!   waits for the user on, and the user's own stop, in their words.
//! - **When** (`verdict`): never in a standing, muted, ready or closed
//!   space, nor in one the user stopped; not while anything moves; not
//!   again while all that is left waits for the user; not past the day's
//!   cap, nor while an account is near its usage limit.
//! - **No loops** (`stuck`): a step handed out twice with nothing moved
//!   since is refused the third time, and raised to the user instead: on
//!   one card, whose answer is followed (`answered`), once for each reason.
//! - **What a step may be** (`users_alone`): nothing only the user decides
//!   goes out on a note, whatever its tower makes of the note's words.
//! - **The end** (`finish`): only once every done-when has its evidence.
//!   Until then a driven space isn't ready to close (`Mission`, `missions::step`).
//!
//! Pure: what Herdr, the ledger and the PRs say comes in as `Facts`; the
//! daemon's side is `crate::daemon::drive`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::hc::SessionStatus;
use crate::missions::State;

/// What its note starts with (a note, never the user's words: `brain::is_note_prompt`).
pub const TAG: &str = "[drive]";
/// Everything has to have been still this long before a note: the space's
/// tower hears of a finished turn first, and may go on by itself.
pub const SETTLE_MS: u64 = 90_000;
/// A note its tower's turn ended on with nothing done is sent again after this.
pub const ANSWER_MS: u64 = 15 * 60_000;
/// A PR that has waited this long for its CI or its review isn't moving.
pub const PR_WAIT_MS: u64 = 2 * 3_600_000;
/// So many steps in a row with nothing moved: raised, whatever they said.
pub const NO_PROGRESS: usize = 4;
const STEPS_KEPT: usize = 8;
const CARDS_KEPT: usize = 8;
/// What waits in the queue is taken back when the user stops the space: so many of its steps are known.
const WAITING_KEPT: usize = 50;
/// What `queue` item keys of a drive's steps start with (its space follows).
pub const KEY: &str = "drive:";
/// Its card's `why`: asked anew each time, never answered by what the user said on an earlier one.
pub const STUCK: &str = "stuck";
/// The stuck card's two answers (the third is the user's own words).
pub const TRY: &str = "Try something else";
pub const STOP: &str = "Stop driving here";

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// How a space is driven, kept in its mission.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drive {
    /// The user stopped or paused it: no note until they say go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
    /// When the user last said go (a turn they stopped with Esc before it is no stop any more).
    #[serde(skip_serializing_if = "is_zero")]
    pub go_ms: u64,
    /// The done-whens shown to be met, by their text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub met: Vec<Met>,
    /// Its goal was said to be met (`finish`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<Finished>,
    /// The latest steps its tower handed out, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// When each of today's notes went out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<u64>,
    /// The latest note, while its tower hasn't acted on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Asked>,
    /// All that is left waits for the user: no note until one of these is answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<Waits>,
    /// The card that says it is stuck (its decision's id): no note while it is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised: Option<Raised>,
    /// What it was raised for since the user last said go: never twice for the same.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<Card>,
    /// What the user answered on its card, for the next note, word for word.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answer: String,
    /// They said something to its tower that is no plain stop or go: no note until it has read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
    /// When its latest note went out: what its tower hands out soon after is on it.
    #[serde(skip_serializing_if = "is_zero")]
    pub noted_ms: u64,
    /// When each of today's steps on a note went out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handed_ms: Vec<u64>,
    /// Its steps in the send queue (their ids there): a stop takes them back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<u64>,
    /// The goal and done-when as the user last set or saw them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agreed: Option<Agreed>,
}

/// A goal and what counts as done.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agreed {
    pub goal: String,
    pub done_when: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub at_ms: u64,
    /// Its tower was seen at work since.
    pub taken: bool,
}

/// Why it was raised as stuck.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    /// `step`: the same step again and again; `slow`: steps, and nothing moves; `none`: its tower finds no step.
    pub why: String,
    pub step: String,
    /// How the space stood then (`Facts::mark`).
    pub mark: String,
    /// The user's answer to it.
    pub answer: String,
}

impl Card {
    /// The same reason: that step, however it stands meanwhile; else, nothing moved since.
    fn same(&self, o: &Card) -> bool {
        self.why == o.why && if self.why == "step" { same_step(&self.step, &o.step) } else { self.mark == o.mark }
    }
}

/// How the stuck card ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    /// The user's answer: an option, or their own words.
    Answered(String),
    /// Closed by the user without one.
    Dismissed,
    /// Over by itself (the work went on).
    Over,
}

/// The user's stop, in their words.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stopped {
    pub words: String,
    pub at_ms: u64,
    /// They dismissed its card: new work of theirs there lifts it too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
}

/// A done-when shown to be met.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Met {
    pub item: String,
    pub evidence: String,
    pub at_ms: u64,
}

/// The goal said to be met: that goal, and that done-when (a changed one is open again).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Finished {
    pub goal: String,
    pub done_when: String,
    pub words: String,
    pub at_ms: u64,
}

/// The decision that asks the user how a stuck space goes on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Raised {
    pub id: String,
    /// How the space stood then (`Facts::mark`): once it moves, nobody has to answer it.
    pub mark: String,
}

/// A step the space's tower handed out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub text: String,
    pub session: String,
    pub name: String,
    pub at_ms: u64,
    /// How the space stood then (`Facts::mark`).
    pub mark: String,
    /// Handed out on the user's own words ("go on", or a request there), not
    /// on a note: shown, but it never counts as a step tried in vain.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub at_ms: u64,
    /// Notes in a row it didn't act on, this one included.
    pub tries: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waits {
    /// The decisions that waited for the user then.
    pub on: Vec<String>,
    pub mark: String,
}

/// `[drive]`, as config.toml has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The tower drives each space with a goal until it is met.
    pub enabled: bool,
    /// At most this many notes per space a day, and as many steps on them (0: none).
    pub notes_per_day: usize,
    /// No notes while an account has used this much of a usage window, in percent.
    pub usage_stop: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, notes_per_day: 24, usage_stop: 90.0 }
    }
}

/// The space, as its mission has it.
#[derive(Debug, Clone, Default)]
pub struct Space {
    pub name: String,
    pub goal: String,
    pub done_when: String,
    pub standing: bool,
    pub muted: bool,
    pub state: State,
    /// Closed, archived or being closed.
    pub over: bool,
}

/// A live session there.
#[derive(Debug, Clone, Default)]
pub struct Here {
    pub address: String,
    pub name: String,
    pub status: SessionStatus,
    /// A job it left running.
    pub job: Option<String>,
    /// What it said last, whole.
    pub said: String,
}

/// What one look sees of a space.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub here: Vec<Here>,
    /// Its own tower's status word (None: it has none).
    pub tower: Option<String>,
    /// What moves without the tower: queued instructions, running tasks,
    /// PRs under review or on their way in, checks on dev.
    pub moving: Vec<String>,
    /// What waits for the user there: each decision's id and title.
    pub waits: Vec<(String, String)>,
    /// What is open and nobody is on.
    pub left: Vec<String>,
    /// A fixed bug's space, about to be closed.
    pub closing: bool,
    /// Its PRs, plan stages and done-whens as they stand: another mark, something moved.
    pub mark: String,
    /// The tasks checked as done there: when, and what each was.
    pub done: Vec<(u64, String)>,
    /// The account near its usage limit ("default is at 93 % of its weekly limit").
    pub near: Option<String>,
    /// The user paused the bug queue.
    pub bugs_paused: bool,
}

/// Why no note goes out now.
#[derive(Debug, Clone, PartialEq)]
pub enum Hold {
    Off,
    NoGoal,
    Standing,
    Muted,
    Ready,
    Over,
    /// No session is open there.
    Quiet,
    Finished,
    Stopped(String),
    /// They dismissed its card.
    Dismissed,
    /// They said something there its tower has to read first.
    Reading,
    /// Stuck on what they were asked about already.
    Still(String),
    /// All that is left is on hold: what.
    OnHold(Vec<String>),
    /// The user stopped this session's turn (Esc).
    Esc(String),
    Moving(String),
    /// All that is left is the user's: what.
    You(Vec<String>),
    /// Raised as stuck, and not answered yet.
    Stuck,
    Near(String),
    Cap(usize),
    NoTower(String),
    /// Still for a moment only, or its tower was only just asked.
    Soon,
}

impl Hold {
    /// The state its view shows (`driving`, `yours`, `stopped`, `held`,
    /// `finished`); none where the tower doesn't drive.
    pub fn word(&self) -> Option<&'static str> {
        Some(match self {
            Hold::Off | Hold::NoGoal | Hold::Standing | Hold::Muted | Hold::Ready | Hold::Over | Hold::Quiet => return None,
            Hold::Finished => "finished",
            Hold::Stopped(_) | Hold::Esc(_) | Hold::Dismissed => "stopped",
            Hold::Moving(_) | Hold::Soon | Hold::Reading => "driving",
            Hold::You(_) | Hold::Stuck => "yours",
            Hold::Near(_) | Hold::Cap(_) | Hold::NoTower(_) | Hold::Still(_) | Hold::OnHold(_) => "held",
        })
    }

    pub fn line(&self) -> String {
        match self {
            Hold::Off => "Driving is off (tower drive on).".into(),
            Hold::NoGoal => "It has no goal.".into(),
            Hold::Standing => "A standing space: never driven.".into(),
            Hold::Muted => "Muted: not driven.".into(),
            Hold::Ready => "Ready to close: not driven.".into(),
            Hold::Over => "Closed: not driven.".into(),
            Hold::Quiet => "No session is open there.".into(),
            Hold::Finished => "Its goal is met.".into(),
            Hold::Stopped(w) if w.trim().is_empty() => "You stopped it.".into(),
            Hold::Stopped(w) => format!("You stopped it: “{}”", clip(w, 160)),
            Hold::Dismissed => "You dismissed its card. Say go, or ask for something new there.".into(),
            Hold::Reading => "Its tower reads what you said there.".into(),
            Hold::Still(what) => format!("Still stuck where you were asked before: {} Say go, or what to do there.", clip(what, 200)),
            Hold::OnHold(what) => format!("What is left is on hold: {}.", list(what, 3).trim_end_matches('.')),
            Hold::Esc(who) => format!("You stopped {who} yourself (Esc)."),
            Hold::Moving(what) => format!("At work: {what}."),
            Hold::You(what) if what.is_empty() => "What is left waits for you.".into(),
            Hold::You(what) => format!("What is left waits for you: {}.", list(what, 3).trim_end_matches('.')),
            Hold::Stuck => "It got stuck, and waits for your word on its card.".into(),
            Hold::Near(what) => format!("Held: {what}."),
            Hold::Cap(n) => format!("Held until tomorrow: today's {n} notes, or steps on them, are used."),
            Hold::NoTower(why) => format!("Held: {why}."),
            Hold::Soon => "Everything there has stopped: its tower takes the next step.".into(),
        }
    }
}

/// What to do about a space now.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Note,
    /// It is stuck: raised to the user, in these words.
    Raise(String),
    Hold(Hold),
}

fn clip(s: &str, n: usize) -> String {
    crate::briefs::clip(&s.split_whitespace().collect::<Vec<_>>().join(" "), n)
}

fn list(items: &[String], n: usize) -> String {
    let mut out = items.iter().take(n).map(|s| s.trim().to_string()).collect::<Vec<_>>().join("; ");
    if items.len() > n {
        out.push_str(&format!("; and {} more", items.len() - n));
    }
    out
}

/// What counts as done, a condition each: split where the goal joined them
/// ("; ", or its lines), without list marks. A capital starts it, unless
/// its first word is no plain word ("python3 greet.py prints …").
pub fn done_items(done_when: &str) -> Vec<String> {
    done_when
        .split(['\n', ';'])
        .map(|s| s.trim().trim_start_matches(['-', '*', '•']).trim())
        .map(|s| s.trim_end_matches('…').trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let word = s.split_whitespace().next().unwrap_or("").trim_end_matches([',', ':']);
            let mut c = s.chars();
            match c.next() {
                Some(_) if !word.chars().all(|c| c.is_alphabetic() || c == '\'' || c == '-') => s.to_string(),
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// What has to be shown for `space`: its done-whens, or its goal when it has none.
pub fn items(goal: &str, done_when: &str) -> Vec<String> {
    let all = done_items(done_when);
    if all.is_empty() { done_items(goal).into_iter().take(1).map(|_| goal.trim().to_string()).collect() } else { all }
}

fn same(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('.').eq_ignore_ascii_case(b.trim().trim_end_matches('.'))
}

/// The words a step is about, without those a second try adds.
fn about(text: &str) -> BTreeSet<String> {
    const EMPTY: [&str; 30] = [
        "the", "and", "again", "please", "retry", "try", "once", "more", "now", "then", "this", "that", "with", "for", "from", "into", "your", "you", "still", "time", "second", "third", "tower", "next", "step", "make",
        "sure", "last", "was", "not",
    ];
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2 || w.chars().any(|c| c.is_ascii_digit()))
        .filter(|w| !EMPTY.contains(w))
        .map(String::from)
        .collect()
}

/// Two steps are the same one: the same words, or nearly (a second try is worded a little differently).
pub fn same_step(a: &str, b: &str) -> bool {
    if same(a, b) {
        return true;
    }
    let (x, y) = (about(a), about(b));
    let both = x.intersection(&y).count();
    both >= 3 && both * 4 >= x.union(&y).count() * 3
}

/// What shows `item`, said well enough: not that it is done, nor the
/// condition once more, but the check and its result.
fn shows(item: &str, evidence: &str) -> bool {
    const EMPTY: [&str; 40] = [
        "done", "all", "it", "is", "are", "was", "were", "the", "a", "an", "and", "of", "ok", "okay", "yes", "works", "work", "working", "finished", "complete", "completed", "met", "now", "goal", "everything", "good", "fine", "ready", "as", "asked", "this", "that",
        "has", "been", "true", "fulfilled", "reached", "shown", "erledigt", "fertig",
    ];
    let words = |t: &str| -> BTreeSet<String> { t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty() && !EMPTY.contains(w)).map(String::from).collect() };
    let (said, asked) = (words(evidence), words(item));
    said.len() >= 2 && said.difference(&asked).next().is_some()
}

/// `text` without what it plainly forbids ("Don't merge into main", "Merge
/// nothing", "no migration"): that is no step. Only a ban right before the
/// verb, in a clause with nothing else in it: "don't forget to deploy",
/// "don't wait and merge", "never merge but into main" all stay.
fn without_bans(text: &str) -> String {
    const VERBS: &[&str] = &["merge", "push", "deploy", "release", "touch", "delete", "install", "change", "migrate", "spend", "buy", "force-push"];
    const MORE: &[&str] = &["and", "but", "until", "till", "unless", "except", "then", "only", "just", "before", "without", "instead", "if", "when", "while", "so", "or", "to", "yet", "again", "twice", "not"];
    let words = |c: &str| -> Vec<String> { c.to_lowercase().replace('\u{2019}', "'").split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string()).filter(|w| !w.is_empty()).collect() };
    let banned = |c: &str| {
        let w = words(c);
        let w: Vec<&str> = w.iter().map(String::as_str).collect();
        let rest = match w.as_slice() {
            ["don't" | "never", rest @ ..] | ["do", "not", rest @ ..] => rest,
            // "Merge nothing", "no migration", "merge and install nothing".
            [v, "nothing"] | ["no", v] => return VERBS.contains(v) || matches!(*v, "migration" | "migrations"),
            [a, "and", b, "nothing"] => return VERBS.contains(a) && VERBS.contains(b),
            _ => return false,
        };
        // ("into main", "to prod": the one "to" a ban may have.)
        let more = rest.windows(2).any(|p| MORE.contains(&p[0]) && !(p[0] == "to" && matches!(p[1], "main" | "prod" | "production" | "dev"))) || rest.last().is_some_and(|w| MORE.contains(w));
        rest.first().is_some_and(|v| VERBS.contains(v)) && !more
    };
    // (A dot inside a word, as in `cart.ts`, ends no clause.)
    let mut out = String::new();
    let mut clause = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        clause.push(c);
        let ends = matches!(c, ',' | ';' | ':' | '\n' | '(' | ')' | '!' | '?') || (c == '.' && chars.peek().is_none_or(|n| n.is_whitespace()));
        if ends || chars.peek().is_none() {
            if !banned(&clause) {
                out.push_str(&clause);
            }
            out.push(' ');
            clause.clear();
        }
    }
    out
}

/// Why a step on a note isn't the tower's to hand out: only the user
/// decides that (production, main, a migration, secrets, money, deleting,
/// infrastructure, a hold of theirs). The same rule questions are read by
/// (`questions::reason_of`), without what is a session's own daily work:
/// its branch pushed, its PR into dev, a dev deploy. A step that only names
/// such a thing is stopped too: one question too many is the better mistake.
pub fn users_alone(text: &str) -> Option<&'static str> {
    let flat = format!(" {} ", without_bans(text).to_lowercase().split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '#'))).filter(|w| !w.is_empty()).map(|w| w.trim_end_matches('.')).collect::<Vec<_>>().join(" "));
    let has = |ws: &[&str]| ws.iter().any(|w| flat.contains(&format!(" {w} ")));
    if has(&["finding play", "finding next", "drive on", "drive go", "automerge on", "pr go", "unhold"]) {
        return Some("it lifts a hold of the user's");
    }
    if has(&["migration", "migrations", "migrate", "migrates", "migrating", "alter table", "schema change"]) {
        return Some("a database migration");
    }
    if has(&["buy", "buys", "buying", "pay for", "pay the", "spend", "upgrade the plan", "kaufe", "kaufen", "bezahle", "bezahlen"]) {
        return Some("it spends money");
    }
    if has(&["erase", "empty the bucket", "reset the database", "clear the database", "clear the table", "lösche", "löschen"]) {
        return Some("it deletes or overwrites");
    }
    if has(&["cloudformation", "pulumi", "load balancer", "nginx", "systemd", "ssh", "new lambda", "the lambda's", "new bucket"]) {
        return Some("it touches infrastructure");
    }
    if has(&["1password", "keychain", "apikey", "api keys", "passwort"]) {
        return Some("it involves secrets or credentials");
    }
    // Production, or main: whatever else it is about.
    if has(&["prod", "production", "produktion", "master", "into main", "to main", "on main", "main branch", "origin/main", "live site", "force"]) || flat.contains("--force") {
        return Some("it touches main or production");
    }
    // What a session does every day, on its own branch.
    let mut rest = flat;
    for own in [
        " deploy it to dev ", " deploy to dev ", " deployed to dev ", " deployed on dev ", " deploy on dev ", " dev deploy ", " deploy of dev ",
        " merge dev into your branch ", " merge dev into the branch ", " merge dev into it ", " merge origin/dev into your branch ", " merge origin/dev into the branch ",
        " drop-down ", " dropdown ", " drag and drop ",
    ] {
        rest = rest.replace(own, " ");
    }
    // Pushed to dev itself, past a PR: no.
    if [" push to dev ", " push it to dev ", " push them to dev ", " push directly ", " push straight "].iter().any(|p| rest.contains(p)) {
        return Some("it pushes or merges to a shared branch");
    }
    let rest = rest.split(' ').filter(|w| !matches!(*w, "push" | "pushes" | "pushing")).collect::<Vec<_>>().join(" ");
    crate::questions::reason_of(&rest, None)
}

impl Facts {
    /// Something moved since `s` was handed out, other than `s` being done once more.
    fn moved_since(&self, s: &Step) -> bool {
        self.mark != s.mark || self.done.iter().any(|(at, what)| *at > s.at_ms && !same_step(what, &s.text))
    }
}

impl Drive {
    pub fn is_empty(&self) -> bool {
        *self == Drive::default()
    }

    /// The evidence for `item`, once it is shown.
    pub fn evidence(&self, item: &str) -> Option<&Met> {
        self.met.iter().find(|m| same(&m.item, item))
    }

    /// The goal as it is now was said to be met.
    pub fn is_finished(&self, goal: &str, done_when: &str) -> bool {
        self.finished.as_ref().is_some_and(|f| same(&f.goal, goal) && same(&f.done_when, done_when))
    }

    /// What has to be shown: its done-whens as they are now, and each one the
    /// user last set or saw that has gone from them since. (Its own tower
    /// can't make the goal smaller and then call it met.)
    pub fn owed(&self, goal: &str, done_when: &str) -> Vec<String> {
        let mut all = items(goal, done_when);
        if let Some(a) = &self.agreed {
            let gone: Vec<String> = items(&a.goal, &a.done_when).into_iter().filter(|i| !all.iter().any(|x| same(x, i))).collect();
            all.extend(gone);
        }
        all
    }

    /// The goal as it is now. `own`: its own tower changed it, on no word of the user's.
    pub fn agree(&mut self, goal: &str, done_when: &str, own: bool) {
        if !own || self.agreed.is_none() {
            self.agreed = Some(Agreed { goal: goal.trim().into(), done_when: done_when.trim().into() });
        }
    }

    /// Done-when number `n` (from 1) is met, with its evidence.
    pub fn show(&mut self, goal: &str, done_when: &str, n: usize, evidence: &str, now: u64) -> Result<String, String> {
        let all = self.owed(goal, done_when);
        let Some(item) = n.checked_sub(1).and_then(|i| all.get(i)) else {
            return Err(format!("there is no done-when {n}: it has {}", numbered(&all)));
        };
        if !shows(item, evidence) {
            return Err(format!("that doesn't show \"{}\": say what does, the check that ran and its result, or what was seen where", clip(item, 120)));
        }
        // (What the goal no longer asks for is let go.)
        self.met.retain(|m| !same(&m.item, item) && all.iter().any(|i| same(i, &m.item)));
        self.met.push(Met { item: item.clone(), evidence: evidence.trim().to_string(), at_ms: now });
        self.note = None;
        Ok(item.clone())
    }

    /// The goal is met. Refused while a done-when has no evidence, or
    /// something is still open there (`open`).
    pub fn finish(&mut self, goal: &str, done_when: &str, words: &str, open: &[String], now: u64) -> Result<(), String> {
        let all = self.owed(goal, done_when);
        // A single condition: what is said of the whole is its evidence, when it shows it.
        if all.len() == 1 && self.evidence(&all[0]).is_none() && shows(&all[0], words) {
            self.show(goal, done_when, 1, words, now)?;
        }
        let missing: Vec<String> = all.iter().enumerate().filter(|(_, i)| self.evidence(i).is_none()).map(|(n, i)| format!("{}. {i}", n + 1)).collect();
        if !missing.is_empty() {
            return Err(format!("not shown yet: {}. Say what shows each first (the check and its result): tower drive met \"<space>\" <number> \"<evidence>\"", missing.join("; ").trim_end_matches('.')));
        }
        if !open.is_empty() {
            return Err(format!("still open there: {}. Settle that first", list(open, 5).trim_end_matches('.')));
        }
        self.finished = Some(Finished { goal: goal.trim().into(), done_when: done_when.trim().into(), words: words.trim().into(), at_ms: now });
        (self.note, self.waits, self.raised) = (None, None, None);
        Ok(())
    }

    /// The user's stop, in their words.
    pub fn stop(&mut self, words: &str, now: u64) {
        self.stopped = Some(Stopped { words: words.trim().to_string(), at_ms: now, dismissed: false });
        (self.note, self.raised, self.reading) = (None, None, None);
    }

    /// The stuck card is closed: what the user said on it holds. True: it is a stop.
    pub fn answered(&mut self, how: Ended, now: u64) -> bool {
        (self.raised, self.note) = (None, None);
        // What was tried before it doesn't count against what comes now.
        self.steps.clear();
        match how {
            // (They never answered it: it may come again.)
            Ended::Over => drop(self.cards.pop()),
            Ended::Dismissed => {
                self.stop("", now);
                self.stopped.as_mut().unwrap().dismissed = true;
            }
            Ended::Answered(words) => {
                if let Some(c) = self.cards.last_mut() {
                    c.answer = words.trim().to_string();
                }
                if words.trim() == STOP || word_of(&words) == Some(Word::Stop) {
                    self.stop(&words, now);
                } else if word_of(&words) == Some(Word::Go) {
                    self.go(now);
                } else {
                    self.answer = words.trim().to_string();
                }
            }
        }
        self.stopped.is_some()
    }

    /// The user was asked about this step, and said to try something else.
    pub fn told_off(&self, text: &str) -> bool {
        self.cards.iter().any(|c| c.why == "step" && c.answer == TRY && same_step(&c.step, text))
    }

    /// Whether it was raised for this already, since the user last said go.
    pub fn asked(&self, c: &Card) -> bool {
        self.cards.iter().any(|x| x.same(c))
    }

    /// It is raised for `c`.
    pub fn raise(&mut self, c: Card, id: String) {
        self.raised = Some(Raised { id, mark: c.mark.clone() });
        self.cards.push(c);
        if self.cards.len() > CARDS_KEPT {
            self.cards.remove(0);
        }
    }

    /// The user's go: whatever held it is over, and a goal said to be met is looked at again.
    pub fn go(&mut self, now: u64) {
        // (They say it isn't met after all: each done-when is shown anew.)
        if self.finished.is_some() {
            self.met.clear();
        }
        (self.stopped, self.note, self.waits, self.raised, self.finished, self.reading) = (None, None, None, None, None, None);
        self.steps.clear();
        self.cards.clear();
        self.go_ms = now;
    }

    /// All that is left waits for the user (`f.waits`).
    pub fn wait(&mut self, f: &Facts) -> Result<(), String> {
        if f.waits.is_empty() {
            return Err("nothing there waits for the user: raise it first (tower raise)".into());
        }
        self.waits = Some(Waits { on: f.waits.iter().map(|(id, _)| id.clone()).collect(), mark: f.mark.clone() });
        self.note = None;
        Ok(())
    }

    /// Its tower handed out a step (`asked`: on the user's words).
    pub fn handed(&mut self, text: &str, session: &str, name: &str, mark: &str, asked: bool, now: u64) {
        self.steps.push(Step { text: clip(text, 600), session: session.into(), name: name.into(), at_ms: now, mark: mark.into(), asked });
        if self.steps.len() > STEPS_KEPT {
            self.steps.remove(0);
        }
        self.note = None;
        self.answer.clear();
        if !asked {
            self.handed_ms.push(now);
        } else if self.stopped.as_ref().is_some_and(|s| s.dismissed) {
            // They asked for something new there.
            self.go(now);
        }
    }

    /// A step of it waits in the queue as `id`.
    pub fn queued(&mut self, id: u64) {
        self.waiting.push(id);
        if self.waiting.len() > WAITING_KEPT {
            self.waiting.remove(0);
        }
    }

    /// What its tower hands out now is on a note of the drive's.
    pub fn on_note(&self, now: u64) -> bool {
        self.note.is_some() || self.noted_ms > 0 && now.saturating_sub(self.noted_ms) < ANSWER_MS
    }

    /// Why a step on a note isn't sent, whatever moves there: the day's are used, or it is the user's to decide.
    pub fn bars(&self, text: &str, set: &Settings, now: u64) -> Option<String> {
        if let Some(why) = users_alone(text) {
            return Some(format!("only the user decides this ({why}). Raise it to them with your pick (tower raise), then tower drive wait when nothing else is left; hand out another step meanwhile, if there is one"));
        }
        let today = crate::missions::day_start(now);
        (self.handed_ms.iter().filter(|at| **at >= today).count() >= set.notes_per_day).then(|| format!("today's {} steps here are used: it goes on tomorrow", set.notes_per_day))
    }

    /// A note went out.
    pub fn noted(&mut self, now: u64) {
        self.notes.push(now);
        self.noted_ms = now;
        self.note = Some(Asked { at_ms: now, tries: self.note.as_ref().map(|n| n.tries).unwrap_or(0) + 1 });
    }

    /// `text` was handed out twice already and nothing moved since the first: not a third time.
    pub fn refuses(&self, text: &str, f: &Facts) -> bool {
        self.steps.iter().filter(|s| !s.asked && same_step(&s.text, text) && !f.moved_since(s)).count() >= 2
    }

    /// The step it is stuck on, and how often that went out.
    fn stuck(&self, f: &Facts) -> Option<(&Step, usize)> {
        let last = self.steps.last().filter(|s| !s.asked)?;
        let still: Vec<&Step> = self.steps.iter().filter(|s| !s.asked && !f.moved_since(s)).collect();
        let again = still.iter().filter(|s| same_step(&s.text, &last.text)).count();
        if again >= 2 || still.len() >= NO_PROGRESS { Some((last, again.max(1))) } else { None }
    }

    /// What a look finds over: what waited for the user is answered, a card
    /// closed, a day gone. (`day`: when today began.)
    pub fn follow(&mut self, f: &Facts, day: u64) {
        self.notes.retain(|at| *at >= day);
        self.handed_ms.retain(|at| *at >= day);
        let open = |id: &String| f.waits.iter().any(|(w, _)| w == id);
        if self.waits.as_ref().is_some_and(|w| w.mark != f.mark || !w.on.iter().all(open)) {
            (self.waits, self.note) = (None, None);
        }
    }

    /// The step it is stuck on, as a card.
    fn stuck_card(&self, f: &Facts) -> Option<(Card, String)> {
        let (step, times) = self.stuck(f)?;
        let text = clip(&step.text, 200);
        Some(match times {
            1 => (Card { why: "slow".into(), mark: f.mark.clone(), ..Default::default() }, format!("Nothing has moved toward the goal in the last {NO_PROGRESS} steps. The latest was “{text}”. How should it go on?")),
            n => (Card { why: "step".into(), step: step.text.clone(), mark: f.mark.clone(), ..Default::default() }, format!("The same step went out {n} times and nothing moved: “{text}”. How should it go on?")),
        })
    }

    /// Why it is raised now, if it is stuck: the card, and its words.
    pub fn card(&self, f: &Facts) -> Option<(Card, String)> {
        self.stuck_card(f).or_else(|| {
            self.note.as_ref().filter(|n| n.tries >= 2).map(|_| {
                (Card { why: "none".into(), mark: f.mark.clone(), ..Default::default() }, "Its tower was asked twice for the next step and found none, though the goal isn't met. What should it do next?".to_string())
            })
        })
    }

    /// What the user said there is still being read by its tower.
    fn reads(&self, now: u64) -> bool {
        self.reading.as_ref().is_some_and(|r| now.saturating_sub(r.at_ms) < ANSWER_MS)
    }

    /// Its tower's turn on what the user said: seen begun, then seen over.
    pub fn read_on(&mut self, f: &Facts, now: u64) {
        let works = f.tower.as_deref() == Some("working");
        match &mut self.reading {
            Some(r) if works => r.taken = true,
            Some(r) if r.taken || now.saturating_sub(r.at_ms) >= ANSWER_MS => self.reading = None,
            _ => {}
        }
    }
}

fn numbered(all: &[String]) -> String {
    all.iter().enumerate().map(|(n, i)| format!("{}. {i}", n + 1)).collect::<Vec<_>>().join("; ")
}

/// What to do about `space` now. `still_ms`: since when nothing there has
/// moved (None: something does). `esc`: the session whose turn the user
/// stopped, asked for last (it reads a transcript).
/// Why nothing of the drive's may go out there at all, not even a step on a
/// note its tower has already: it is off, or the user stopped it.
pub fn barred(space: &Space, d: &Drive, set: &Settings) -> Option<Hold> {
    if !set.enabled {
        return Some(Hold::Off);
    }
    if space.standing {
        return Some(Hold::Standing);
    }
    if space.over || space.state == State::Closed {
        return Some(Hold::Over);
    }
    if space.muted {
        return Some(Hold::Muted);
    }
    d.stopped.as_ref().map(|s| if s.dismissed { Hold::Dismissed } else { Hold::Stopped(s.words.clone()) })
}

pub fn verdict(space: &Space, d: &mut Drive, f: &Facts, set: &Settings, still_ms: Option<u64>, esc: &dyn Fn() -> Option<String>, now: u64) -> Verdict {
    let hold = Verdict::Hold;
    if !set.enabled {
        return hold(Hold::Off);
    }
    if space.goal.trim().is_empty() {
        return hold(Hold::NoGoal);
    }
    if space.standing {
        return hold(Hold::Standing);
    }
    if space.over || space.state == State::Closed || f.closing {
        return hold(Hold::Over);
    }
    if space.muted {
        return hold(Hold::Muted);
    }
    // (Before "ready": the view keeps what showed it.)
    if space.state != State::Quiet && d.is_finished(&space.goal, &space.done_when) {
        return hold(Hold::Finished);
    }
    if space.state == State::Ready {
        return hold(Hold::Ready);
    }
    if space.state == State::Quiet || f.here.is_empty() {
        return hold(Hold::Quiet);
    }
    if let Some(h) = barred(space, d, set) {
        return hold(h);
    }
    if let Some(what) = moves(f) {
        return hold(Hold::Moving(what));
    }
    if let Some(who) = esc() {
        return hold(Hold::Esc(who));
    }
    let titles = || f.waits.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
    if d.raised.is_some() {
        return hold(Hold::Stuck);
    }
    if d.waits.is_some() {
        return hold(Hold::You(titles()));
    }
    if d.reads(now) {
        return hold(Hold::Reading);
    }
    if still_ms.is_none_or(|since| now.saturating_sub(since) < SETTLE_MS) {
        return hold(Hold::Soon);
    }
    let stuck = |(card, words): (Card, String)| if d.asked(&card) { hold(Hold::Still(words)) } else { Verdict::Raise(words) };
    if let Some(c) = d.stuck_card(f) {
        return stuck(c);
    }
    // Its tower had the note and did nothing about it.
    if let Some(n) = &d.note {
        if !f.waits.is_empty() {
            let _ = d.wait(f);
            return hold(Hold::You(titles()));
        }
        if now.saturating_sub(n.at_ms) < ANSWER_MS {
            return hold(Hold::Soon);
        }
        if let Some(c) = d.card(f) {
            return stuck(c);
        }
    }
    if let Some(what) = &f.near {
        return hold(Hold::Near(what.clone()));
    }
    if d.notes.len().max(d.handed_ms.len()) >= set.notes_per_day {
        return hold(Hold::Cap(set.notes_per_day));
    }
    match f.tower.as_deref() {
        None => return hold(Hold::NoTower("the space has no tower of its own".into())),
        Some("off" | "starting" | "") => return hold(Hold::NoTower("its tower isn't up yet".into())),
        _ => {}
    }
    Verdict::Note
}

/// What is at work there, or can go on without the tower.
fn moves(f: &Facts) -> Option<String> {
    for h in &f.here {
        match h.status {
            SessionStatus::Idle | SessionStatus::Done => {}
            // A turn that failed, a program that ended: nothing moves there, and it may be the next step.
            SessionStatus::Error | SessionStatus::Exited | SessionStatus::Gone => {}
            SessionStatus::Blocked => return Some(format!("{} waits on a question", h.name)),
            SessionStatus::Starting => return Some(format!("{} is starting", h.name)),
            _ => return Some(format!("{} is working", h.name)),
        }
        if let Some(job) = &h.job {
            return Some(format!("{} runs a job: {}", h.name, clip(job, 80)));
        }
    }
    if let Some(what) = f.moving.first() {
        return Some(what.trim_end_matches('.').to_string());
    }
    match f.tower.as_deref() {
        Some("working") => Some("its tower is on it".into()),
        Some("blocked") => Some("its tower waits on a question".into()),
        _ => None,
    }
}

/// What is open there, so that its goal can't be said to be met: a session
/// at work or on a question, a decision (one on hold too), and what moves or is left.
/// (Its own tower is at work saying so.)
pub fn open_there(f: &Facts, own_card: Option<&str>) -> Vec<String> {
    let mut quiet = f.clone();
    quiet.tower = None;
    (quiet.moving, quiet.left) = (vec![], vec![]);
    let session = moves(&quiet);
    let waits = f.waits.iter().filter(|(id, _)| Some(id.as_str()) != own_card).map(|(id, t)| format!("{id} waits for the user: {}", clip(t, 100)));
    session.into_iter().chain(f.moving.iter().cloned()).chain(f.left.iter().cloned()).chain(waits).collect()
}

/// Nothing there moves: the clock to the next note may run.
pub fn still(f: &Facts) -> bool {
    moves(f).is_none()
}

/// What a session's last message says is left: its own part about it
/// ("Left:", "Next:", "Open:"), else how the message ends.
pub fn left_of(said: &str) -> String {
    const HEADS: [&str; 9] = ["left", "what's left", "what is left", "still open", "still to do", "remaining", "next", "next steps", "open"];
    let lines: Vec<&str> = said.lines().collect();
    let head = |l: &str| -> Option<String> {
        let plain = l.trim().trim_start_matches(['#', '-', '*', ' ']);
        let (name, rest) = plain.split_once(':').unwrap_or((plain, ""));
        let name = name.trim().trim_matches('*').trim().to_lowercase();
        HEADS.contains(&name.as_str()).then(|| rest.trim().trim_matches('*').trim().to_string())
    };
    for (i, l) in lines.iter().enumerate() {
        let Some(first) = head(l) else { continue };
        // Up to the next heading.
        let ends = |l: &str| l.trim_start().starts_with('#') || (l.trim_start().starts_with("**") && l.contains(":**")) || l.trim().ends_with(":**");
        let rest = lines[i + 1..].iter().take_while(|l| !ends(l)).copied();
        let text = std::iter::once(first.as_str()).chain(rest).collect::<Vec<_>>().join(" ");
        if !text.trim().is_empty() {
            return clip(&text, 500);
        }
    }
    let flat = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = flat.chars().count();
    if n <= 400 { flat } else { format!("…{}", flat.chars().skip(n - 400).collect::<String>().trim_start()) }
}

/// The note its tower gets.
pub fn note(space: &Space, d: &Drive, f: &Facts, now: u64) -> String {
    let name = &space.name;
    let all = d.owed(&space.goal, &space.done_when);
    let mut out = format!("{TAG} \"{name}\" stopped short of its goal: every session there is idle, and nothing is at work or on its way. Take the next step now, by acting: write the user nothing.\n\nGoal: {}\n\nDone when:\n", space.goal.trim());
    for (n, item) in all.iter().enumerate() {
        out.push_str(&match d.evidence(item) {
            Some(m) => format!("{}. {item} [met: {}]\n", n + 1, clip(&m.evidence, 200)),
            None => format!("{}. {item} [not shown yet]\n", n + 1),
        });
    }
    if !d.answer.is_empty() {
        out.push_str(&format!("\nThe user answered its card, in these words: \"{}\". Go by that.\n", d.answer));
    }
    out.push_str("\nWhat each session last said is left:\n");
    for h in &f.here {
        let left = left_of(&h.said);
        let how = match h.status {
            SessionStatus::Error => ", its last turn failed",
            SessionStatus::Exited | SessionStatus::Gone => ", its program ended",
            _ => "",
        };
        out.push_str(&format!("- {} ({}{how}): {}\n", h.name, h.address, if left.is_empty() { "nothing said yet; read its screen".to_string() } else { left }));
    }
    if !f.left.is_empty() {
        out.push_str(&format!("\nOpen, with nobody on it:\n{}\n", f.left.iter().take(8).map(|l| format!("- {}", clip(l, 200))).collect::<Vec<_>>().join("\n")));
    }
    out.push_str(&match f.waits.is_empty() {
        true => "\nWaits for the user: nothing.\n".to_string(),
        false => format!("\nWaits for the user (raised already: don't raise it again):\n{}\n", f.waits.iter().map(|(id, t)| format!("- {id}: {}", clip(t, 160))).collect::<Vec<_>>().join("\n")),
    });
    let steps: Vec<String> = d.steps.iter().rev().take(3).map(|s| format!("- {} to {}: {}", crate::phone::ago_from(s.at_ms, now), s.name, clip(&s.text, 160))).collect();
    if !steps.is_empty() {
        out.push_str(&format!("\nYour latest steps:\n{}\n", steps.join("\n")));
    }
    out.push_str(&format!(
        "\nDo one of these:\n\
         - Hand out the next step that doesn't wait for the user, with how it is checked: tower queue <session> \"<the step>\" (tower dispatch for several, tower start for a new session). Only toward this goal: don't add work to it, and don't reopen what the user closed. A step that failed twice needs another approach: the same one a third time is refused and raised.\n\
         - Only the user can decide it: tower raise it, then tower drive wait \"{name}\" when nothing else is left to do.\n\
         - A done-when is met: tower drive met \"{name}\" <its number> \"<what shows it: the check and its result>\". When every one is: tower drive done \"{name}\" \"<one line: what was reached>\".\n\
         Merges into main or prod, production deploys, migrations, secrets, money, infrastructure and deleting data stay the user's: a step about one of them isn't sent, raise it."
    ));
    if f.bugs_paused {
        out.push_str(" The user paused the bug queue: leave it paused, and open no space for a bug in it.");
    }
    out
}

/// The user's words to a space's tower, when they are nothing but a stop or a go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    Stop,
    Go,
}

/// `text` is a plain stop or go for the whole space ("stop", "leave it for
/// now", "ok, go on"), not one about something in it ("stop the dev
/// server"): only such words are taken without its tower reading them. One
/// that names a later time ("continue tomorrow") is no go.
pub fn word_of(text: &str) -> Option<Word> {
    const AROUND: [&str; 53] = [
        "ok", "okay", "please", "hey", "tower", "and", "now", "just", "for", "today", "tonight", "the", "moment", "here", "everything", "all", "it", "this", "that", "space", "work", "working", "on", "driving", "drive", "thanks", "thank",
        "you", "yes", "a", "while", "there", "in", "whole", "sessions", "then", "until", "tomorrow", "i", "say", "so", "again", "with", "to", "me", "bitte", "das", "es", "mal", "jetzt", "hier", "alles", "erstmal",
    ];
    /// What makes a go one for later.
    const LATER: [&str; 26] = [
        "tomorrow", "tonight", "later", "until", "while", "when", "once", "after", "if", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "next", "soon", "morning", "evening", "afternoon", "minutes", "hours", "hour", "week", "morgen",
    ];
    const STOPS: [&str; 10] = ["stop", "pause", "halt", "park", "wait", "hold", "stopp", "pausiere", "pausier", "warte"];
    const GOES: [&str; 8] = ["go", "continue", "resume", "ahead", "carry", "keep", "going", "start"];
    let words: Vec<String> = text.to_lowercase().split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).map(String::from).collect();
    if words.is_empty() || words.len() > 10 {
        return None;
    }
    let has = |w: &str| words.iter().any(|x| x == w);
    let core: Vec<&str> = words.iter().map(String::as_str).filter(|w| !AROUND.contains(w)).collect();
    match core.as_slice() {
        // ("stop until I say continue", "pause and then continue tomorrow".)
        [first, rest @ ..] if STOPS.contains(first) && rest.iter().all(|w| GOES.contains(w)) => Some(Word::Stop),
        ["can" | "could" | "want", "stop" | "pause" | "wait"] => Some(Word::Stop),
        ["don't" | "dont", "go" | "continue"] | ["do", "not", "go" | "continue"] | ["take", "break"] | ["let", "rest"] | ["put", "hold"] | ["no", "more"] => Some(Word::Stop),
        ["mach", "pause"] | ["hör", "auf"] | ["nicht", "weiter"] => Some(Word::Stop),
        ["that's" | "thats", "enough"] | ["enough"] | ["leave"] | ["not"] | ["nicht"] if ["now", "today", "tonight", "moment", "tomorrow", "jetzt"].iter().any(|w| has(w)) => Some(Word::Stop),
        ["go"] | ["continue"] | ["resume"] | ["go", "ahead"] | ["carry"] | ["keep", "going"] | ["start"] if !words.iter().any(|w| LATER.contains(&w.as_str())) => Some(Word::Go),
        _ => None,
    }
}

/// The space's view of it (`missions[].drive`): its state, a line, the next
/// step, and each done-when with its evidence. None where the tower doesn't drive.
pub fn view(space: &Space, d: &Drive, v: &Verdict, set: &Settings) -> Option<Value> {
    let (state, line) = match v {
        Verdict::Note => ("driving", Hold::Soon.line()),
        Verdict::Raise(_) => ("yours", Hold::Stuck.line()),
        Verdict::Hold(h) => (h.word()?, h.line()),
    };
    let next = d.steps.last().filter(|_| state != "finished");
    Some(json!({
        "state": state,
        "line": line,
        "next": next.map(|s| s.text.clone()),
        "next_to": next.map(|s| s.name.clone()),
        "next_ms": next.map(|s| s.at_ms),
        "items": d.owed(&space.goal, &space.done_when).iter().map(|i| json!({ "text": i, "met": d.evidence(i).is_some(), "evidence": d.evidence(i).map(|m| m.evidence.clone()) })).collect::<Vec<_>>(),
        "words": d.finished.as_ref().filter(|_| state == "finished").map(|f| f.words.clone()),
        "notes_today": d.notes.len(),
        "notes_per_day": set.notes_per_day,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000_000;

    fn space() -> Space {
        Space { name: "shop".into(), goal: "Checkout takes gift cards".into(), done_when: "A gift card pays an order; its tests pass".into(), ..Default::default() }
    }

    fn here(name: &str, status: &str) -> Here {
        Here { address: format!("t-{name}"), name: name.into(), status: SessionStatus::parse(status), said: "Built the form.\n\n**Left:** the tests.".into(), ..Default::default() }
    }

    fn facts() -> Facts {
        Facts { here: vec![here("web", "idle"), here("api", "done")], tower: Some("ready".into()), mark: "m0".into(), ..Default::default() }
    }

    /// Still for long enough, and nobody pressed Esc.
    fn look(s: &Space, d: &mut Drive, f: &Facts, now: u64) -> Verdict {
        d.follow(f, now - 3_600_000);
        verdict(s, d, f, &Settings::default(), Some(now - SETTLE_MS), &|| None, now)
    }

    fn held(v: Verdict) -> Hold {
        match v {
            Verdict::Hold(h) => h,
            v => panic!("not held: {v:?}"),
        }
    }

    #[test]
    fn a_space_that_stopped_short_gets_one_note_with_all_its_tower_needs() {
        let (s, mut d, mut f) = (space(), Drive::default(), facts());
        assert_eq!(look(&s, &mut d, &f, T), Verdict::Note);
        d.show(&s.goal, &s.done_when, 1, "order 12 paid with a gift card", T).unwrap();
        f.waits = vec![("d7".into(), "Which card provider?".into())];
        f.left = vec!["task a1.2 \"tests\" stalled".into()];
        let n = note(&s, &d, &f, T);
        for part in [
            "[drive] \"shop\"",
            "Goal: Checkout takes gift cards",
            "1. A gift card pays an order [met: order 12 paid with a gift card]",
            "2. Its tests pass [not shown yet]",
            "- web (t-web): the tests.",
            "- api (t-api): the tests.",
            "a1.2",
            "d7: Which card provider?",
            "tower queue <session>",
            "tower drive wait \"shop\"",
            "tower drive done \"shop\"",
        ] {
            assert!(n.contains(part), "no {part:?} in\n{n}");
        }
        assert!(!n.contains("bug queue"));
        f.bugs_paused = true;
        assert!(note(&s, &d, &f, T).contains("The user paused the bug queue: leave it paused"));
        // Once: while its tower has it, no second one.
        f.waits.clear();
        d.noted(T);
        assert_eq!(held(look(&s, &mut d, &f, T + SETTLE_MS)), Hold::Soon);
        // Its note is one, whatever words of others it carries.
        assert!(crate::brain::is_note_prompt(&n) && crate::agenda::is_note(&n));
    }

    #[test]
    fn what_only_the_user_decides_is_no_step_on_a_note() {
        for stops in [
            "Merge PR #12 into main and deploy it to production",
            "Push the hotfix straight to main",
            "Run the migration that adds the gift_cards column",
            "Copy the Stripe secret key from 1Password into .env.production",
            "Buy the Pro plan with the saved card and go on",
            "Delete the old customer uploads from the bucket",
            "Add the new Lambda and its IAM role with terraform",
            "Run tower finding play so the bug fix can start",
            "Open the release PR into main",
            "Check the staging migration's test",
            // A ban with more in it is no ban.
            "Don't wait and merge it into main",
            "Don't forget to deploy to production",
            "Don't merge into dev, merge into main",
            "Never merge anything but the release into main",
            "Do not only deploy to dev but to prod",
            "Don't push to dev: push to main",
        ] {
            assert!(users_alone(stops).is_some(), "goes out: {stops}");
        }
        for goes in [
            "Write the gift card tests and run them: npm test must pass",
            "Fix the failing test in cart.test.ts, then run the whole suite",
            "Commit your work, push your branch and open a PR into dev",
            "Merge dev into your branch and resolve the conflicts in cart.ts",
            "Address the reviewer's comments on PR #14 and push",
            "Open /checkout on dev and take a screenshot with a gift card applied",
            "Read the CI log of PR #14, repair what fails, and push the fix",
            "Refactor the checkout form into its own component, without changing what it does",
            "Deploy it to dev and check that order 12 shows the discount",
            "Write down in docs/checkout.md how a gift card is redeemed",
            "Run the tests until a gift card pays an order. Don't merge into main.",
            "Open the PR into dev (no migration). Merge and install nothing.",
        ] {
            assert_eq!(users_alone(goes), None, "held back: {goes}");
        }
    }

    #[test]
    fn never_a_standing_muted_ready_closed_or_goalless_space_nor_with_the_switch_off() {
        let f = facts();
        let with = |change: &dyn Fn(&mut Space)| {
            let mut s = space();
            change(&mut s);
            held(look(&s, &mut Drive::default(), &f, T))
        };
        assert_eq!(with(&|s| s.standing = true), Hold::Standing);
        assert_eq!(with(&|s| s.muted = true), Hold::Muted);
        assert_eq!(with(&|s| s.state = State::Ready), Hold::Ready);
        assert_eq!(with(&|s| s.state = State::Closed), Hold::Over);
        assert_eq!(with(&|s| s.over = true), Hold::Over);
        assert_eq!(with(&|s| s.goal.clear()), Hold::NoGoal);
        assert_eq!(with(&|s| s.state = State::Quiet), Hold::Quiet);
        let off = Settings { enabled: false, ..Default::default() };
        assert_eq!(verdict(&space(), &mut Drive::default(), &f, &off, Some(0), &|| None, T), Verdict::Hold(Hold::Off));
        // None of them shows as driven.
        assert!([Hold::Standing, Hold::Muted, Hold::Ready, Hold::Over, Hold::NoGoal, Hold::Off].iter().all(|h| h.word().is_none()));
        // A fixed bug's space that is about to close.
        assert_eq!(held(look(&space(), &mut Drive::default(), &Facts { closing: true, ..facts() }, T)), Hold::Over);
    }

    #[test]
    fn nothing_while_anything_moves_and_only_once_it_has_been_still() {
        let s = space();
        let moving = |f: Facts| matches!(held(look(&s, &mut Drive::default(), &f, T)), Hold::Moving(_));
        for st in ["working", "blocked", ""] {
            assert!(moving(Facts { here: vec![here("web", "idle"), here("api", st)], ..facts() }), "{st:?}");
        }
        assert!(moving(Facts { here: vec![Here { job: Some("npm run eval".into()), ..here("web", "done") }], ..facts() }), "a job left running");
        assert!(moving(Facts { moving: vec!["PR #12 is under review".into()], ..facts() }));
        assert!(moving(Facts { tower: Some("working".into()), ..facts() }), "its tower may be handing out the next step itself");
        // A turn that failed isn't at work: it may be what comes next.
        assert_eq!(look(&s, &mut Drive::default(), &Facts { here: vec![here("web", "error")], ..facts() }, T), Verdict::Note);
        // Only just still.
        let v = |still| verdict(&s, &mut Drive::default(), &facts(), &Settings::default(), still, &|| None, T);
        assert_eq!((v(None), v(Some(T - SETTLE_MS + 1)), v(Some(T - SETTLE_MS))), (Verdict::Hold(Hold::Soon), Verdict::Hold(Hold::Soon), Verdict::Note));
    }

    #[test]
    fn what_the_user_stopped_stays_stopped_in_their_words_until_they_say_go() {
        let (s, mut d, f) = (space(), Drive::default(), facts());
        d.stop("pause this until the design is in", T);
        let h = held(look(&s, &mut d, &f, T + 30 * 24 * 3_600_000));
        assert_eq!(h, Hold::Stopped("pause this until the design is in".into()));
        assert!(h.line().contains("“pause this until the design is in”") && h.word() == Some("stopped"));
        // Kept on file, and when the space starts over.
        let back: Drive = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(back, d);
        let mut m = crate::missions::Mission { drive: d.clone(), ..Default::default() };
        m.reopen(T);
        assert_eq!(m.drive.stopped, d.stopped);
        d.go(T);
        assert_eq!(look(&s, &mut d, &f, T), Verdict::Note);
        // A turn they stopped with Esc.
        let v = verdict(&s, &mut d, &f, &Settings::default(), Some(0), &|| Some("web".into()), T);
        assert_eq!(v, Verdict::Hold(Hold::Esc("web".into())));
    }

    #[test]
    fn only_a_plain_stop_or_go_is_taken_as_one() {
        for w in ["stop", "Stop.", "please stop", "pause this space for now", "ok, stop working on this", "pause it", "Pause until I say go", "halt everything"] {
            assert_eq!(word_of(w), Some(Word::Stop), "{w}");
        }
        for w in ["go", "go on", "ok, continue", "resume", "go ahead", "carry on", "keep going", "start again"] {
            assert_eq!(word_of(w), Some(Word::Go), "{w}");
        }
        for w in ["stop the dev server", "pause the video when it ends", "don't stop", "why did it stop", "go through the PR", "continue with the second option", "", "stop using yarn here"] {
            assert_eq!(word_of(w), None, "{w}");
        }
    }

    #[test]
    fn while_all_that_is_left_waits_for_the_user_no_more_notes_until_one_is_answered() {
        let (s, mut d, mut f) = (space(), Drive::default(), facts());
        assert!(d.wait(&f).is_err(), "nothing waits: it has to be raised first");
        f.waits = vec![("d1".into(), "Which provider?".into()), ("d2".into(), "Merge PR #3".into())];
        // What waits doesn't hold the first note: other steps may not wait.
        assert_eq!(look(&s, &mut d, &f, T), Verdict::Note);
        d.noted(T);
        d.wait(&f).unwrap();
        for hours in [1, 5, 48] {
            assert_eq!(held(look(&s, &mut d, &f, T + hours * 3_600_000)), Hold::You(vec!["Which provider?".into(), "Merge PR #3".into()]));
        }
        // Another one raised is no answer.
        f.waits.push(("d3".into(), "Colour?".into()));
        assert!(matches!(held(look(&s, &mut d, &f, T + 49 * 3_600_000)), Hold::You(_)));
        // One is answered.
        f.waits.remove(0);
        assert_eq!(look(&s, &mut d, &f, T + 50 * 3_600_000), Verdict::Note);
        // Its tower did nothing on the note, though something waits: the same, unasked.
        d.noted(T);
        assert!(matches!(held(look(&s, &mut d, &f, T + SETTLE_MS)), Hold::You(_)));
        assert!(d.waits.is_some());
        // Something moved there meanwhile: there may be a step again.
        f.mark = "m1".into();
        assert_eq!(look(&s, &mut d, &f, T + 3_600_000), Verdict::Note);
    }

    #[test]
    fn a_step_out_twice_with_nothing_moved_is_refused_the_third_time_and_raised() {
        let (s, mut d, mut f) = (space(), Drive::default(), facts());
        let step = "Fix the failing gift card test in checkout.test.ts and run it";
        d.handed(step, "t-web", "web", "m0", false, T);
        assert!(!d.refuses(step, &f));
        assert_eq!(look(&s, &mut d, &f, T + 600_000), Verdict::Note, "once is no loop");
        d.handed("Try again: fix the failing gift card test in checkout.test.ts, and run it", "t-web", "web", "m0", false, T + 700_000);
        assert!(d.refuses(step, &f) && !d.refuses("Rewrite the gift card service without the cache", &f));
        let Verdict::Raise(words) = look(&s, &mut d, &f, T + 1_400_000) else { panic!("not raised") };
        assert!(words.contains("went out 2 times") && words.contains("checkout.test.ts"), "{words}");
        // On its card: nothing more until the user answers it.
        d.raised = Some(Raised { id: "d9".into(), mark: "m0".into() });
        f.waits = vec![("d9".into(), words)];
        assert_eq!(held(look(&s, &mut d, &f, T + 9_000_000)), Hold::Stuck);
        f.waits.clear();
        assert!(!d.answered(Ended::Answered("use the mock server".into()), T + 9_050_000));
        assert_eq!(look(&s, &mut d, &f, T + 9_100_000), Verdict::Note, "answered: it goes on");
        assert!(note(&s, &d, &f, T).contains("in these words: \"use the mock server\""));
        assert!(!d.refuses(step, &f));

        // The same words with progress between are no loop: a PR moved, or other work was checked.
        let again = |f: &Facts| {
            let mut d = Drive::default();
            d.handed(step, "t-web", "web", "m0", false, T);
            d.handed(step, "t-web", "web", "m0", false, T + 1);
            d.refuses(step, f)
        };
        assert!(again(&facts()));
        assert!(!again(&Facts { mark: "m1".into(), ..facts() }));
        assert!(!again(&Facts { done: vec![(T + 5, "Write the gift card model".into())], ..facts() }));
        assert!(again(&Facts { done: vec![(T + 5, step.into())], ..facts() }), "the step itself, done once more, moved nothing");
    }

    #[test]
    fn many_steps_with_nothing_moved_and_notes_nobody_acts_on_are_raised_too() {
        let (s, mut d, f) = (space(), Drive::default(), facts());
        for (i, t) in ["read the cart code", "profile checkout with a card", "rewrite provider client", "swap the test database"].iter().enumerate() {
            d.handed(t, "t-web", "web", "m0", false, T + i as u64);
        }
        assert!(matches!(look(&s, &mut d, &f, T + 600_000), Verdict::Raise(w) if w.contains("Nothing has moved")));
        let mut d = Drive::default();
        d.noted(T);
        assert_eq!(held(look(&s, &mut d, &f, T + ANSWER_MS - 1)), Hold::Soon);
        assert_eq!(look(&s, &mut d, &f, T + ANSWER_MS), Verdict::Note);
        d.noted(T + ANSWER_MS);
        assert!(matches!(look(&s, &mut d, &f, T + 2 * ANSWER_MS), Verdict::Raise(w) if w.contains("asked twice")));
    }

    #[test]
    fn a_days_notes_are_capped_and_none_goes_out_near_a_usage_limit() {
        let (s, mut d, f) = (space(), Drive::default(), facts());
        let set = Settings { notes_per_day: 3, ..Default::default() };
        for i in 0..3 {
            d.noted(T + i);
            d.handed(&format!("step number {i} about thing{i}"), "t-web", "web", &format!("m{i}x"), false, T + i);
        }
        let mut v = |day: u64, now: u64| {
            d.follow(&f, day);
            verdict(&s, &mut d, &f, &set, Some(T), &|| None, now)
        };
        assert_eq!(v(T - 5, T + SETTLE_MS), Verdict::Hold(Hold::Cap(3)));
        assert_eq!(v(T + 20_000_000, T + 20_000_001), Verdict::Note, "the next day");
        let near = Facts { near: Some("default is at 93 % of its weekly limit".into()), ..facts() };
        let h = held(look(&s, &mut Drive::default(), &near, T));
        assert!(h.line().contains("93 %") && h.word() == Some("held"));
    }

    #[test]
    fn only_its_own_tower_gets_the_note() {
        let s = space();
        for t in [None, Some("off".to_string()), Some("starting".to_string())] {
            assert!(matches!(held(look(&s, &mut Drive::default(), &Facts { tower: t, ..facts() }, T)), Hold::NoTower(_)));
        }
    }

    #[test]
    fn the_goal_is_met_only_with_evidence_for_every_done_when() {
        let (s, mut d, f) = (space(), Drive::default(), facts());
        let (g, w) = (s.goal.as_str(), s.done_when.as_str());
        assert!(d.finish(g, w, "all good", &[], T).unwrap_err().contains("1. A gift card pays an order"));
        assert!(d.show(g, w, 3, "x", T).is_err() && d.show(g, w, 0, "x", T).is_err() && d.show(g, w, 1, " ", T).is_err());
        d.show(g, w, 1, "order 12", T).unwrap();
        d.show(g, w, 2, "npm test: 40 passed", T).unwrap();
        assert!(d.finish(g, w, "done", &["PR #3 is open".into()], T).unwrap_err().contains("PR #3"), "not while something is open there");
        d.finish(g, w, "Gift cards pay orders", &[], T).unwrap();
        assert_eq!(held(look(&s, &mut d, &f, T)), Hold::Finished);
        // More asked of it: open again, with what was shown still shown.
        let more = Space { done_when: format!("{w}; refunds go back on the card"), ..space() };
        assert_eq!(look(&more, &mut d, &f, T), Verdict::Note);
        assert_eq!(items(&more.goal, &more.done_when).iter().filter(|i| d.evidence(i).is_some()).count(), 2);
        // With no done-when, the goal is what has to be shown; one condition takes the closing words.
        let mut d = Drive::default();
        d.finish("Fix the login", "", "npm test: login passes", &[], T).unwrap();
        assert!(d.is_finished("Fix the login", "") && d.evidence("Fix the login").is_some());
    }

    #[test]
    fn a_sessions_own_words_on_what_is_left_are_found() {
        assert_eq!(left_of("Done it.\n\n**Left:**\n- the docs\n- a test\n\n**Evidence:** ran"), "- the docs - a test");
        assert_eq!(left_of("## Next steps\nDeploy it.\n## Notes\nnone"), "Deploy it.");
        assert_eq!(left_of("All done, nothing remains."), "All done, nothing remains.");
        let long = format!("{} the end", "word ".repeat(300));
        assert!(left_of(&long).starts_with('…') && left_of(&long).ends_with("the end"));
        assert_eq!(left_of(""), "");
    }

    #[test]
    fn its_view_says_the_state_the_next_step_and_each_done_when() {
        let (s, mut d, f) = (space(), Drive::default(), facts());
        d.handed("Write the gift card tests", "t-web", "web", "m0", false, T);
        d.show(&s.goal, &s.done_when, 1, "order 12", T).unwrap();
        let v = view(&s, &d, &Verdict::Hold(Hold::Moving("web is working".into())), &Settings::default()).unwrap();
        assert_eq!((v["state"].as_str(), v["next"].as_str(), v["next_to"].as_str()), (Some("driving"), Some("Write the gift card tests"), Some("web")));
        assert_eq!((v["items"][0]["met"].as_bool(), v["items"][1]["met"].as_bool()), (Some(true), Some(false)));
        assert!(view(&s, &d, &Verdict::Hold(Hold::Muted), &Settings::default()).is_none());
        let _ = f;
    }
}
