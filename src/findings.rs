//! Bugs found off a space's goal, spun out to a space of their own.
//!
//! A session that finds a bug while it works on something else reports it
//! to its tower (`tower queue tower "…"`), and doesn't chase it. The tower
//! judges it against the space's goal and done-when; one that is off them
//! is spun out (`tower finding report`):
//!
//! - **Judged** (`judge`): the bug's words against the goal's. A bug in
//!   what the goal is about is the session's own work; one that shares
//!   nothing with it is off goal. A space with no goal (a standing one) is
//!   the tower's call (`--off-goal`), as is any bug it judges off goal
//!   though some words match.
//! - **Once** (`same_bug`): the same bug found again, by this session or one
//!   of another space, is the finding there is: its reporter is added, and
//!   it is told where the bug went. Nothing new opens. Unless that finding's
//!   space has closed (or was resolved) since: nobody works on it there any
//!   more, so it is filed new, following the old one (`Finding::follows`),
//!   and opens a space of its own.
//! - **Learned since** (`Later`): what a later report of it says, and what
//!   `tower finding add <id>` adds, is kept with the finding, each with when
//!   and by whom, and stands in its write-up and its ticket. A space at work
//!   on it is told in one line. Its artifact is then older than the write-up,
//!   and the finding says so until `published` is run again.
//! - **Written up** (`writeup`, `findings/<id>.md`): what was found, where
//!   (repo, files and lines), how to reproduce it, the evidence, and which
//!   space and session found it. The tower publishes it as an artifact and
//!   says so (`tower finding published <id> --url <link>`).
//! - **Spun out** (`published`): a space for it opens (`tower launch`, its
//!   goal from the finding, in its own worktree), whose session gets the
//!   write-up and its link; the session that found it is told to note it
//!   and carry on with its own goal; the user is told once, in one line,
//!   with the new space's name and the link.
//! - **In line** (`[findings] max_open_spaces`, `max_open_sessions`): while
//!   as many bug spaces work as the cap allows (open: not quiet, ready,
//!   closed or archived; those opening counted), or as many sessions are
//!   live as the session cap allows (the towers' own included), a published
//!   finding doesn't open its space: it waits in line (`queued`, kept in
//!   `findings.json` with everything its space needs: its report, write-up
//!   and link), with no space and no tower of its own. Its finder is told to
//!   carry on all the same, and a repeat of it joins it there. When a bug
//!   space closes, goes quiet or ready, or is archived, the daemon opens the
//!   first in line (`open_next`), as `published` would have. The user sees
//!   the line (`tower finding queue`, `tower missions`, the panel, the
//!   phone), and can bump one to the front or drop it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::memory::{Guard, Memory, Thresholds};
use crate::{config, history};

/// What a session found: the tower's words for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    /// A line: what is wrong.
    pub title: String,
    /// What was found, in a few sentences.
    pub what: String,
    /// The repo's folder (its main checkout).
    pub repo: String,
    /// Files and lines: `src/auth.rs:120-140`.
    pub places: Vec<String>,
    /// How to reproduce it.
    pub repro: String,
    /// What shows it: an error, a log line, a failing test.
    pub evidence: String,
    /// Who found it: the space, the session's address and name.
    pub space: String,
    pub session: String,
    pub session_name: String,
}

/// What was said of a finding after it was filed: a report of the same bug
/// found again, or something learned about it since (`tower finding add`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Later {
    /// When it was seen or learned.
    pub at: u64,
    /// Added (`tower finding add`), not a report of the bug found again.
    pub added: bool,
    /// All of it as it was given, and who said it.
    pub report: Report,
    /// The space at work on the finding hasn't been told this yet (the
    /// daemon was away, the space was ready, the command was ended before it
    /// got there): it is, with what is learned next or when the same is said
    /// again (`tell_space`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub untold: bool,
}

impl Later {
    /// The same words of the same moment, told or not.
    fn is(&self, o: &Later) -> bool {
        (self.at, self.added, &self.report) == (o.at, o.added, &o.report)
    }

    /// Said from the space that works on `f`: it knows.
    fn from_space_of(&self, f: &Finding) -> bool {
        f.spun_to.trim().eq_ignore_ascii_case(self.report.space.trim())
    }
}

/// A finding, as kept (`findings.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Finding {
    pub id: String,
    pub report: Report,
    pub at: u64,
    /// `drafted` (written up, its artifact not yet published), `queued`
    /// (published, waiting in line for a space), `publishing` (its space
    /// opening), `spun-out`, `dropped` (taken out of the line by the user).
    pub state: String,
    /// When its space began to open (`publishing`): another `published` waits for it.
    pub publishing_at: u64,
    /// Its artifact.
    pub url: String,
    /// The space it was spun out to.
    pub spun_to: String,
    /// Whoever found it again: "space › session (address)".
    pub again: Vec<String>,
    /// What later reports of it said, and what was added to it, by when each
    /// was seen (`learn`). A tower older than this field reads the rest as
    /// before, and leaves this out when it writes the file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub later: Vec<Later>,
    /// The write-up says more than its artifact may (`later` grew since it
    /// was published): until `published` is run again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub artifact_older: bool,
    /// The finding it follows (`f2`): the same bug found before, whose
    /// space has closed since (fixed for the cause found then, resolved, or
    /// left). Nobody works on that one any more: this one opens a space of
    /// its own, and says where the first went.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub follows: String,
    /// That finding's space (closed) and link.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub follows_space: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub follows_url: String,
    /// The findings this one was told apart from (`--not-same`, `--new`):
    /// alike enough to be taken for it, but judged another bug. A report
    /// like both is this one's.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_same: Vec<String>,
    /// When it joined the line for a space (`queued`).
    #[serde(skip_serializing_if = "is_zero")]
    pub queued_at: u64,
    /// Its place in line, smaller first, when moved (`bump`, a launch that
    /// failed); 0: by when it joined, or (a file an older tower wrote) by
    /// when it was filed (`line_key`).
    #[serde(skip_serializing_if = "is_zero")]
    pub queue_rank: u64,
    /// When the user took it out of the line (`dropped`).
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_at: u64,
    /// When its space opened (`spun-out`): counted at work until the
    /// tower's missions have the space.
    #[serde(skip_serializing_if = "is_zero")]
    pub opened_at: u64,
    /// Why its space didn't open, the last time it was its turn.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub open_error: String,
    /// How many times its space didn't open in its turn: after `MAX_TRIES`
    /// its turn is skipped until the user bumps it.
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub open_tries: u32,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// A finding whose space didn't open this many times waits for the user
/// (`bump`): the daemon doesn't launch it again and again.
pub const MAX_TRIES: u32 = 3;

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub findings: Vec<Finding>,
    pub next: u64,
    /// The user paused the line: no bug space opens by itself, nor for a
    /// finding published now, until they play it again (`tower finding
    /// pause|play`, the panel's and the phone's Pause and Play). Bug spaces
    /// at work go on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// Since when it is paused (ms; 0: it plays).
    #[serde(skip_serializing_if = "is_zero")]
    pub paused_at: u64,
}

/// Why nothing opens while the user paused the line.
pub const PAUSED: &str = "the bug queue is paused";

/// Pauses the line (`on`) or plays it again. Whether that changed it.
pub fn set_paused(book: &mut Book, on: bool, now: u64) -> bool {
    if book.paused == on {
        return false;
    }
    (book.paused, book.paused_at) = (on, if on { now } else { 0 });
    true
}

// ---- the judgment ----

/// Words that say nothing of what a bug or a goal is about.
const PLAIN: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "when", "then", "than", "they", "them", "their", "there", "here", "have", "has", "had", "was",
    "were", "are", "is", "be", "been", "being", "not", "but", "all", "any", "some", "one", "two", "its", "it's", "our", "your", "you", "can", "could", "would",
    "should", "will", "does", "did", "doing", "done", "make", "made", "makes", "get", "gets", "got", "use", "used", "uses", "using", "new", "old", "also", "only",
    "just", "more", "most", "less", "very", "still", "after", "before", "while", "where", "what", "which", "who", "why", "how", "each", "every", "other", "same",
    "bug", "bugs", "issue", "error", "errors", "wrong", "broken", "fails", "fail", "failing", "fix", "fixed", "fixes", "found", "find", "work", "works", "working",
    "code", "file", "files", "line", "lines", "test", "tests", "repo", "project", "session", "space", "goal", "should", "instead", "returns", "return", "value",
    "values", "data", "case", "cases", "when", "time", "times", "way", "thing", "things", "sure", "need", "needs", "want", "wants", "like", "about", "over", "under",
];

/// A text's meaningful words, roughly stemmed (`tokens`, `token`: one);
/// a short one only as an acronym (`KB`, `S3`).
pub fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 || (w.chars().count() == 2 && w.chars().any(|c| c.is_ascii_uppercase()) && !w.chars().any(|c| c.is_lowercase())))
        .map(|w| w.to_lowercase())
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()) && !PLAIN.contains(&w.as_str()))
        .map(|w| stem(&w))
        .collect()
}

/// Two words alike: the same, or one the other's start (`translat`,
/// `translation`), or the same first five letters (`rebuild`, `rebuilt`).
fn alike(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    (short.chars().count() >= 4 && long.starts_with(short)) || a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count() >= 5
}

/// The words of `of` that are alike one of `in_`.
fn common<'a>(of: &'a BTreeSet<String>, in_: &BTreeSet<String>) -> Vec<&'a String> {
    of.iter().filter(|w| in_.iter().any(|v| alike(w, v))).collect()
}

fn stem(w: &str) -> String {
    for end in ["ings", "ing", "ies", "es", "ed", "s"] {
        if let Some(s) = w.strip_suffix(end)
            && s.chars().count() >= 4
        {
            return if end == "ies" { format!("{s}y") } else { s.to_string() };
        }
    }
    w.to_string()
}

/// The names a bug's places give (a file's name without its folder or
/// extension, the folders it is in): `src/kb/index.rs:12` is `kb`, `index`.
fn place_words(places: &[String]) -> BTreeSet<String> {
    places
        .iter()
        .flat_map(|p| {
            let path = p.split(':').next().unwrap_or(p);
            path.split('/').map(|part| part.rsplit_once('.').map(|(a, _)| a).unwrap_or(part).to_string()).collect::<Vec<_>>()
        })
        .flat_map(|part| words(&part).into_iter().chain((part.chars().count() == 2 && part.chars().all(|c| c.is_ascii_alphanumeric())).then(|| part.to_lowercase())))
        .collect()
}

/// The tower's judgment of a bug against its space's goal.
#[derive(Debug, Clone, PartialEq)]
pub struct Judged {
    /// Off the goal: spin it out.
    pub off: bool,
    /// None: the space has no goal to judge it by (the tower's call).
    pub known: bool,
    pub why: String,
}

/// A bug against its space's goal and done-when: on goal when it is about
/// what they are about (two of their words in its title and account, or
/// one in its title or places with a third of its title's words in them);
/// off goal when it shares nothing with them.
pub fn judge(goal: &str, done_when: &str, r: &Report) -> Judged {
    let aim = words(&format!("{goal} {done_when}"));
    if aim.is_empty() {
        return Judged { off: false, known: false, why: "the space has no goal to judge it by".into() };
    }
    let title = words(&r.title);
    let told: BTreeSet<String> = title.iter().cloned().chain(words(&r.what)).collect();
    let places = place_words(&r.places);
    let shared: Vec<&String> = common(&told, &aim);
    let in_title = common(&title, &aim).len();
    let in_places: Vec<&String> = common(&places, &aim);
    let on = shared.len() >= 2 && in_title >= 1 || (in_title + in_places.len() >= 1 && (in_title * 3 >= title.len().max(1) || !in_places.is_empty()) && shared.len() + in_places.len() >= 2);
    let named: Vec<String> = shared.iter().map(|w| w.to_string()).chain(in_places.iter().map(|w| w.to_string())).collect::<BTreeSet<_>>().into_iter().collect();
    if on {
        Judged { off: false, known: true, why: format!("on its goal: it is about {}", named.join(", ")) }
    } else if named.is_empty() {
        Judged { off: true, known: true, why: "off its goal: it shares nothing with the goal or what counts as done".into() }
    } else {
        Judged { off: true, known: true, why: format!("off its goal: only {} in common", named.join(", ")) }
    }
}

// ---- once per bug ----

fn repo_key(repo: &str) -> String {
    Path::new(repo.trim_end_matches('/')).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// A place's file, as written: `lib/user.js:17-21`, `lib/user.js (pickProfileFields)`
/// and `lib/user.js#L17` are `lib/user.js`; a bare name (`RegisterForm`) stays a name.
fn file_of(place: &str) -> String {
    let p = place.trim().split(|c: char| c.is_whitespace() || c == '(' || c == '#').next().unwrap_or("");
    let p = p.split(':').next().unwrap_or(p);
    p.trim_matches(|c: char| c == '`' || c == '"' || c == '\'' || c == ',').trim_start_matches("./").to_lowercase()
}

/// A file's name without its folders and extension: `components/auth/RegisterForm.js` is `registerform`.
fn file_stem(f: &str) -> &str {
    let name = f.rsplit('/').next().unwrap_or(f);
    name.split_once('.').map(|(a, _)| a).unwrap_or(name)
}

/// Two places the same file: the same path, one the other's end
/// (`user.js`, `lib/functions/user.js`), or a bare name of four letters or
/// more (`RegisterForm`: no folder, no extension) the other's file name.
fn same_file(a: &str, b: &str) -> bool {
    let ends = |long: &str, short: &str| long.strip_suffix(short).is_some_and(|rest| rest.ends_with('/'));
    let bare = |f: &str| !f.contains('/') && !f.contains('.') && f.chars().count() >= 4;
    a == b || ends(a, b) || ends(b, a) || (bare(a) && file_stem(b) == a) || (bare(b) && file_stem(a) == b)
}

/// The names in code a text gives: `pickProfileFields`, `marketing_email_opt_in`,
/// `RegisterForm`, `lib/functions/user.js`, `@sentry/nextjs`. Plain words
/// aren't, and nor is a folder (`src/core/agent-harness`): every file of
/// that part of a repo is in it, whatever its bug. A path is read whole,
/// hyphens too: `agent-harness/item-filter-tool.ts` gives no `src/core/agent`.
fn code_names(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '@')))
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | '/' | '-')))
        .filter(|w| w.chars().count() >= 4 && w.chars().any(|c| c.is_alphabetic()))
        .filter(|w| {
            let camel = w.chars().zip(w.chars().skip(1)).any(|(x, y)| x.is_lowercase() && y.is_uppercase());
            let snake = w.contains('_') && !w.starts_with('_');
            let file = w.rsplit('/').next().unwrap_or(w).rsplit_once('.').is_some_and(|(a, ext)| !a.is_empty() && (1..=4).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphabetic()));
            let package = w.starts_with('@') && w.matches('/').count() == 1;
            camel || snake || file || package
        })
        .map(|w| w.trim_start_matches('@').to_lowercase())
        .collect()
}

/// A place's lines: `a.js:12` is 12–12, `a.js:12-20` and `a.js#L12-L20`
/// 12–20; none when it gives none (`a.js`, `a.js (pickProfileFields)`).
fn lines_of(place: &str) -> Option<(u32, u32)> {
    let p = place.trim().trim_matches(|c: char| c == '`' || c == '"' || c == '\'');
    let rest = p.split_once(':').map(|(_, r)| r).or_else(|| p.split_once("#L").map(|(_, r)| r))?;
    let num = |s: &str| -> Option<u32> {
        let d: String = s.trim_start_matches('L').chars().take_while(|c| c.is_ascii_digit()).collect();
        d.parse().ok()
    };
    let start = num(rest)?;
    let end = rest.split_once('-').and_then(|(_, e)| num(e)).filter(|e| *e >= start).unwrap_or(start);
    Some((start, end))
}

/// The `file:line`s a text gives: `(components/client/Navbar.js:151)`,
/// and in words, `Navbar.js line 151`, `layout.js lines 30-38`: a path or a
/// file name with an extension, then a line.
fn text_places(text: &str) -> Vec<String> {
    let named = |f: &str| f.contains('/') || f.rsplit_once('.').is_some_and(|(a, ext)| !a.is_empty() && (1..=4).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphabetic()));
    let digit = |w: &str| w.starts_with(|c: char| c.is_ascii_digit());
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';' | '`' | '"' | '\''))
        .map(|w| w.trim_matches(['[', ']']).trim_end_matches(['.', ':']))
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = vec![];
    for (i, w) in tokens.iter().enumerate() {
        if let Some((f, line)) = w.split_once(':') {
            if named(f) && digit(line) {
                out.push(w.to_string());
            }
        } else if named(w)
            && tokens.get(i + 1).is_some_and(|l| l.eq_ignore_ascii_case("line") || l.eq_ignore_ascii_case("lines"))
            && let Some(n) = tokens.get(i + 2).filter(|n| digit(n))
        {
            out.push(format!("{w}:{n}"));
        }
    }
    out
}

/// The places a report names, with their lines when given: its places,
/// and any `file:line` its title or account gives.
fn spots(r: &Report) -> Vec<(String, Option<(u32, u32)>)> {
    r.places.iter().cloned().chain(text_places(&format!("{} {}", r.title, r.what))).map(|p| (file_of(&p), lines_of(&p))).filter(|(f, _)| !f.is_empty()).collect()
}

/// How alike two reports at other lines of the same files must be to be one
/// bug: their titles' words, or all their words (title and account).
pub const APART_TITLE: f32 = 0.8;
pub const APART_ALL: f32 = 0.7;

/// Lines this close are one place: the line above or below what the other gave.
pub const NEAR_LINES: u32 = 2;

/// Two reports' places, file by file.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Spots {
    /// No file in common.
    Elsewhere,
    /// A file in common, at the same lines (or one doesn't say which).
    Same,
    /// Files in common, but every one at other lines: other code in them.
    Apart,
}

fn compare_spots(a: &Report, b: &Report) -> Spots {
    let (sa, sb) = (spots(a), spots(b));
    let mut shared = false;
    for (fa, la) in &sa {
        for (fb, lb) in &sb {
            if !same_file(fa, fb) {
                continue;
            }
            shared = true;
            match (la, lb) {
                (Some((a0, a1)), Some((b0, b1))) if *a0 > b1 + NEAR_LINES || *b0 > a1 + NEAR_LINES => {}
                _ => return Spots::Same,
            }
        }
    }
    if shared { Spots::Apart } else { Spots::Elsewhere }
}

fn overlap(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    let (i, u) = (a.intersection(b).count(), a.union(b).count());
    if u == 0 { 0.0 } else { i as f32 / u as f32 }
}

/// The same bug: in the same repo (or one says none), and either in the
/// same files (however its places are written: `same_file`) or naming two
/// of the same names in code, with a title or account somewhat alike, or a
/// title and account alike enough on their own. Found by any session, in
/// any space, reported by any tower.
///
/// Files in common at other lines (`Navbar.js:148` and `Navbar.js:151`,
/// `Footer.js:95` and `Footer.js:110`) are other code in those files: a
/// title and account somewhat alike (both about German labels) aren't
/// enough then, only a title or account all but the same.
#[cfg(test)]
pub fn same_bug(a: &Report, b: &Report) -> bool {
    same_bug_in(a, b, &BTreeSet::new())
}

/// How alike two reports in the same files (or naming the same names in
/// code) must be in what they say is wrong (`defect_words`): their titles
/// this alike, or this many words of their accounts in common, a third or
/// more of the shorter one's.
pub const DEFECT_TITLE: f32 = 0.2;
pub const DEFECT_SHARED: usize = 3;

/// A repo's findings this many or more: the words a third of them use
/// (`repo_words`) say what the repo is about, not what is wrong.
pub const REPO_WORDS_MIN: usize = 8;

/// The words a third or more of a repo's findings use (`AI`, `answer`,
/// `harness` in a chat bot's repo): what the repo is about. None until it
/// has `REPO_WORDS_MIN` findings.
pub fn repo_words(book: &Book, repo: &str) -> BTreeSet<String> {
    let key = repo_key(repo);
    let of_repo: Vec<BTreeSet<String>> = book.findings.iter().filter(|f| !key.is_empty() && repo_key(&f.report.repo) == key).map(|f| words(&f.report.title).into_iter().chain(words(&f.report.what)).collect()).collect();
    if of_repo.len() < REPO_WORDS_MIN {
        return BTreeSet::new();
    }
    let mut count: std::collections::BTreeMap<&String, usize> = Default::default();
    for w in of_repo.iter().flatten() {
        *count.entry(w).or_default() += 1;
    }
    count.into_iter().filter(|(_, n)| n * 3 >= of_repo.len()).map(|(w, _)| w.clone()).collect()
}

/// What two reports say is wrong, each: their words but those of where
/// they both are (the names of the files both give and their folders, the
/// names in code both give, the repo's name) and those the repo's findings
/// all use (`repo_words`). A file only one gives is part of what it says.
/// `item-filter-tool.ts`, `item_filter`, `AI`: where, not what.
fn defect_words(a: &Report, b: &Report, common: &BTreeSet<String>) -> [(BTreeSet<String>, BTreeSet<String>); 2] {
    let names = |r: &Report| -> BTreeSet<String> { code_names(&format!("{} {} {}", r.title, r.what, r.places.join(" "))) };
    let shared = |x: &Report, y: &Report| -> Vec<String> { x.places.iter().filter(|p| y.places.iter().any(|q| same_file(&file_of(p), &file_of(q)))).cloned().collect() };
    let mut place: BTreeSet<String> = place_words(&shared(a, b)).into_iter().chain(place_words(&shared(b, a))).collect();
    for n in names(a).intersection(&names(b)) {
        place.extend(words(&n.replace(['/', '.', '_', '-'], " ")));
    }
    place.extend(words(&repo_key(&a.repo).replace(['-', '_', '.'], " ")));
    let keep = |text: &str| -> BTreeSet<String> { words(text).into_iter().filter(|w| !common.contains(w) && !place.iter().any(|p| alike(w, p))).collect() };
    let of = |r: &Report| {
        let title = keep(&r.title);
        let all = title.iter().cloned().chain(keep(&r.what)).collect();
        (title, all)
    };
    [of(a), of(b)]
}

/// `same_bug`, with the words the repo's findings all use (`repo_words`).
///
/// In the same files, or naming the same names in code, two reports
/// somewhat alike are one bug only when what they say is wrong is alike
/// too (`defect_words`): an
/// answer that doesn't name the item it found and a shop name cut
/// short, both in `item-filter-tool.ts`, both about `item_filter` and AI,
/// are two bugs.
pub fn same_bug_in(a: &Report, b: &Report, common: &BTreeSet<String>) -> bool {
    let (ra, rb) = (repo_key(&a.repo), repo_key(&b.repo));
    if !ra.is_empty() && !rb.is_empty() && ra != rb {
        return false;
    }
    let (ta, tb) = (words(&a.title), words(&b.title));
    let all_a: BTreeSet<String> = ta.iter().cloned().chain(words(&a.what)).collect();
    let all_b: BTreeSet<String> = tb.iter().cloned().chain(words(&b.what)).collect();
    let spots = compare_spots(a, b);
    if spots == Spots::Apart {
        return overlap(&ta, &tb) >= APART_TITLE || overlap(&all_a, &all_b) >= APART_ALL;
    }
    let same_files = spots == Spots::Same;
    // Two names in code in common (what it said, its places): as the same files.
    let names = |r: &Report| -> BTreeSet<String> { code_names(&format!("{} {} {}", r.title, r.what, r.places.join(" "))) };
    let same_names = names(a).intersection(&names(b)).count() >= 2;
    // Somewhat alike, and alike in what is wrong.
    let same_defect = || {
        let [(da, all_da), (db, all_db)] = defect_words(a, b, common);
        let shared = all_da.intersection(&all_db).count();
        overlap(&da, &db) >= DEFECT_TITLE || (shared >= DEFECT_SHARED && shared * 3 >= all_da.len().min(all_db.len()))
    };
    ((same_files || same_names) && (overlap(&ta, &tb) >= 0.25 || overlap(&all_a, &all_b) >= 0.25) && same_defect()) || overlap(&ta, &tb) >= 0.6 || overlap(&all_a, &all_b) >= 0.5
}

// ---- the write-up ----

fn tilde(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && p.starts_with(&h) => format!("~{}", &p[h.len()..]),
        _ => p.to_string(),
    }
}

/// The finding written up (markdown): what the artifact and the new space's session get.
pub fn writeup(f: &Finding) -> String {
    let r = &f.report;
    let or = |t: &str, none: &str| if t.trim().is_empty() { none.to_string() } else { t.trim().to_string() };
    let places = if r.places.is_empty() { "- (not given)".to_string() } else { r.places.iter().map(|p| format!("- `{p}`")).collect::<Vec<_>>().join("\n") };
    let mut s = format!("# {}\n\n", r.title.trim());
    if r.session.is_empty() && r.space.is_empty() {
        // Found by the tower itself (its Claude Code watch): no session, no space.
        s += &format!("Found {} by {}. Spun out by the tower ({}).\n\n", when(f.at), or(&r.session_name, "the tower"), f.id);
    } else {
        s += &format!("Found {} by {} ({}) in the space \"{}\", while it worked on that space's own goal. Spun out by the tower ({}).\n\n", when(f.at), or(&r.session_name, &r.session), r.session, r.space, f.id);
    }
    if !f.follows.is_empty() {
        s += &format!(
            "## Found before\n\nThe same bug, or the same symptom, was found before as {} and spun out to the space \"{}\"{}, which has closed since: fixed for the cause found then, resolved, or left. This report is what was found now: check it against that one's fix first.\n\n",
            f.follows,
            f.follows_space,
            if f.follows_url.is_empty() { String::new() } else { format!(" ({})", f.follows_url) }
        );
    }
    if !f.not_same.is_empty() {
        s += &format!("## Not {}\n\nAlike enough to be taken for {}, but judged another bug by the tower that filed it.\n\n", f.not_same.join(", "), f.not_same.join(", "));
    }
    s += &format!("## What was found\n\n{}\n\n", or(&r.what, "(not given)"));
    s += &format!("## Where\n\n- Repo: `{}`\n{places}\n\n", tilde(&or(&r.repo, "(not given)")));
    s += &format!("## How to reproduce\n\n{}\n\n", or(&r.repro, "(not given: find it from the evidence)"));
    s += &format!("## Evidence\n\n{}\n", or(&r.evidence, "(not given)"));
    if !f.again.is_empty() {
        s += &format!("\n## Found again by\n\n{}\n", f.again.iter().map(|a| format!("- {a}")).collect::<Vec<_>>().join("\n"));
    }
    if !f.later.is_empty() {
        s += "\n## Learned since\n";
    }
    for (i, l) in f.later.iter().enumerate() {
        // (Words that stand above already aren't said twice.)
        let new = new_in(&l.report, &said(f, i));
        s += &format!("\n### {}\n", seen(l));
        let parts = [("Reported as", &new.title), ("What", &new.what), ("Repo", &tilde(&new.repo)), ("How to reproduce", &new.repro), ("Evidence", &new.evidence)];
        for (name, text) in parts.into_iter().filter(|(_, t)| !t.is_empty()) {
            s += &format!("\n{name}: {text}\n");
        }
        if !new.places.is_empty() {
            s += &format!("\nWhere:\n\n{}\n", new.places.iter().map(|p| format!("- `{p}`")).collect::<Vec<_>>().join("\n"));
        }
    }
    s
}

/// The write-up as it is kept in its file: with its link once its space is open.
fn writeup_file(f: &Finding) -> String {
    if f.state == "spun-out" { format!("{}\nArtifact: {}\n", writeup(f), f.url) } else { writeup(f) }
}

/// "Seen again 2026-11-16 19:40, by api (t9) in the space "checkout"".
fn seen(l: &Later) -> String {
    let r = &l.report;
    let who = match (r.session_name.trim(), r.session.trim()) {
        ("", "") => String::new(),
        ("", one) | (one, "") => format!(", by {one}"),
        (name, address) => format!(", by {name} ({address})"),
    };
    let space = if r.space.trim().is_empty() { String::new() } else { format!(" in the space \"{}\"", r.space.trim()) };
    crate::plans::one_line(&format!("{} {}{who}{space}", if l.added { "Learned" } else { "Seen again" }, when(l.at)))
}

// ---- what is learned later ----

/// What was said of `f` before its later report `i`: the report it was
/// filed with, and the later ones up to there.
fn said(f: &Finding, i: usize) -> Vec<&Report> {
    std::iter::once(&f.report).chain(f.later[..i].iter().map(|l| &l.report)).collect()
}

/// What `r` says that isn't in `said` word for word (spaces and line ends
/// aside), part by part: the parts that are there already are empty.
fn new_in(r: &Report, said: &[&Report]) -> Report {
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let part = |of: fn(&Report) -> &str| if said.iter().any(|s| same(of(s), of(r))) { String::new() } else { of(r).trim().to_string() };
    let mut places: Vec<String> = vec![];
    for p in &r.places {
        if !p.trim().is_empty() && !places.iter().chain(said.iter().flat_map(|s| &s.places)).any(|q| same(p, q)) {
            places.push(p.trim().to_string());
        }
    }
    Report {
        title: part(|r| &r.title),
        what: part(|r| &r.what),
        // (Another worktree of the same repo is no other repo.)
        repo: if r.repo.trim().is_empty() || said.iter().any(|s| repo_key(&s.repo) == repo_key(&r.repo)) { String::new() } else { r.repo.trim().to_string() },
        places,
        repro: part(|r| &r.repro),
        evidence: part(|r| &r.evidence),
        ..r.clone()
    }
}

/// Keeps `l` with `f`, whole, in its place by when it was seen. Not when
/// every word of it stands there already. Whether it was kept. A space at
/// work on `f` has yet to be told of it, unless it comes from there.
fn learn(f: &mut Finding, mut l: Later) -> bool {
    let new = new_in(&l.report, &said(f, f.later.len()));
    if [&new.title, &new.what, &new.repo, &new.repro, &new.evidence].iter().all(|t| t.is_empty()) && new.places.is_empty() {
        return false;
    }
    l.untold = f.state == "spun-out" && !l.from_space_of(f);
    let at = f.later.iter().position(|o| o.at > l.at).unwrap_or(f.later.len());
    f.later.insert(at, l);
    f.artifact_older = true;
    true
}

/// The one line a space at work on `f` gets of what was learned since
/// (`new`: those of `f.later` it doesn't have), with the file that has all
/// of it. One line whatever stands in its parts; the more there is to say,
/// the less of each.
fn told_since(f: &Finding, new: &[&Later], md: &Path) -> String {
    let most = (2_800 / new.len().max(1)).clamp(120, 700);
    let one = |l: &&Later| {
        let i = f.later.iter().position(|o| o == *l).unwrap_or(0);
        let r = new_in(&l.report, &said(f, i));
        let places = r.places.join(", ");
        let parts = [("", &r.title), ("", &r.what), ("in ", &places), ("to reproduce: ", &r.repro), ("evidence: ", &r.evidence)];
        let text = parts.into_iter().filter(|(_, t)| !t.is_empty()).map(|(name, t)| format!("{name}{}", t.trim_end_matches('.'))).collect::<Vec<_>>().join("; ");
        format!("{}: {}", seen(l), clip(&crate::plans::one_line(&text), most))
    };
    crate::plans::one_line(&format!(
        "More about the bug this space works on ({}, \"{}\"). {}. All of it stands under \"Learned since\" in {}: take it into account, and carry on.",
        f.id,
        f.report.title.trim().trim_end_matches('.'),
        new.iter().map(one).collect::<Vec<_>>().join(". "),
        md.display()
    ))
}

fn when(at: u64) -> String {
    let secs = (at / 1000) as i64;
    chrono_like(secs)
}

/// "2026-11-16 19:40" (local time, by `date`): no date crate here.
fn chrono_like(secs: i64) -> String {
    std::process::Command::new("date")
        .args(["-r", &secs.to_string(), "+%Y-%m-%d %H:%M"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("at {secs}"))
}

/// The new space's goal (a line) and done-when.
pub fn goal_of(f: &Finding) -> (String, String) {
    let t = f.report.title.trim().trim_end_matches('.');
    let title: String = if t.chars().count() > 90 { format!("{}…", t.chars().take(89).collect::<String>().trim_end()) } else { t.to_string() };
    (format!("Fix: {title}"), "The bug is fixed with a test that reproduces it, and the fix is committed on this space's branch".to_string())
}

/// The new space's name: the space it was found in, then `bug-` and two
/// words of its title (`support › bug-stats-mean`), never one there is.
/// Herdr has no fork of a space: the name says where it comes from, and
/// it is placed right after that space (`fork_position`).
pub fn space_for(f: &Finding, taken: &[String]) -> String {
    let base = crate::launch::space_name(f.report.title.trim());
    let base = if base.is_empty() { "bug".to_string() } else { format!("bug-{base}") };
    // Under the space the line began in, never the whole chain: a bug found
    // in a bug space ("shop › bug-a") is "shop › bug-b", not "shop › bug-a ›
    // bug-b" (twelve deep made a branch GitHub refused). Where it came from
    // is kept on its mission (`Mission::spun_from`, `place_after`).
    let from = root_of(&f.report.space);
    let base = if from.is_empty() { base } else { format!("{from} {FORK_MARK} {base}") };
    crate::launch::unique(&base, taken)
}

/// The space a line of spun-out spaces began in: `space`'s name up to the
/// first `FORK_MARK` ("shop › bug-a › bug-b" is "shop").
pub fn root_of(space: &str) -> &str {
    space.split(FORK_MARK).next().unwrap_or(space).trim()
}

/// Between a spun-out space's source and its own name.
pub const FORK_MARK: &str = "\u{203a}";

/// Where `new` goes in Herdr's list of spaces (`order`, as `herdr-app ls`
/// has them) to sit right after `source`: its position (1 = first) for
/// `space.move`. None: either isn't there, or it is there already.
pub fn fork_position(order: &[String], source: &str, new: &str) -> Option<usize> {
    let at = |n: &str| order.iter().position(|s| s.eq_ignore_ascii_case(n.trim()));
    let (src, me) = (at(source)?, at(new)?);
    if me == src + 1 {
        return None;
    }
    // (Taken out first: a source after it moves up by one.)
    Some(if me < src { src + 1 } else { src + 2 })
}

/// The `space.move` that puts `new` right after `source` (its id and
/// position), from `herdr-app ls` (`v`): Herdr's own order, every space in
/// it (the planner's own too: `space.move` counts them all). None: nothing
/// to move.
pub fn fork_move(v: &Value, source: &str, new: &str) -> Option<(String, usize)> {
    let list = crate::spaces::windows_all_from(v);
    let order: Vec<String> = list.iter().map(|w| w.name.clone()).collect();
    let to = fork_position(&order, source, new)?;
    Some((list.iter().find(|w| w.name.eq_ignore_ascii_case(new.trim()))?.id.clone(), to))
}

/// The spun-out space `new` right after `source` in Herdr's window, and the
/// link kept on its mission (`Mission::spun_from`). Says what it did.
fn place_after(source: &str, new: &str) -> String {
    let source = source.trim();
    if source.is_empty() {
        return String::new();
    }
    // (Not kept: it is placed all the same, and only its link to where it came from is missing.)
    let linked = crate::spaces::update(|s| {
        if let Some(m) = s.missions.get_mut(new) {
            m.spun_from = Some(source.to_string());
        }
    });
    if let Err(e) = linked {
        eprintln!("[findings] {new} doesn't say it came from {source}: {e:#}");
    }
    let ls = std::process::Command::new(crate::config::herdr_app_bin()).arg("ls").stdin(std::process::Stdio::null()).output();
    let Some(v) = ls.ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok()).filter(|v| v["spaces"].is_array()) else {
        return "Herdr's window didn't answer: not placed".into();
    };
    let Some((id, to)) = fork_move(&v, source, new) else {
        return format!("right after {source}");
    };
    let index = to.to_string();
    let ok = std::process::Command::new(crate::config::herdr_app_bin())
        .args(["do", "space.move", "--id", &id, "--index", &index])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success());
    if ok { format!("right after {source}") } else { format!("not moved after {source}: herdr-app space.move failed") }
}

/// What the new space's session is asked first (`tower launch`'s goal): the finding, its link.
pub fn ticket(f: &Finding) -> String {
    let (goal, _) = goal_of(f);
    format!(
        "{goal}\n\nThis bug was found off its space's goal and spun out here by the tower. Its write-up: {}{}\n\n{}\n\nReproduce it first, fix it in this worktree with a test that shows it, and commit on this space's branch. When it is fixed, push this space's branch and open its PR into dev yourself, without asking (only merging it is the user's), then report to the tower.",
        f.url,
        if f.artifact_older { " (that page may be older than the write-up below: what was learned since stands here)" } else { "" },
        writeup(f)
    )
}

/// The line the finding session gets: note it, don't chase it.
pub fn told_finder(f: &Finding, again: bool) -> String {
    let title = f.report.title.trim().trim_end_matches('.');
    let first = if again {
        format!("The bug you reported (\"{title}\") was found before")
    } else if f.queued_at > 0 {
        format!("The bug you reported (\"{title}\"), which waited in line for a space, has one now")
    } else if !f.follows.is_empty() {
        format!("Thanks: the bug you reported (\"{title}\") is off this space's goal, and was found before ({}), but its space \"{}\" has closed since", f.follows, f.follows_space)
    } else {
        format!("Thanks: the bug you reported (\"{title}\") is off this space's goal")
    };
    format!(
        "{first}: the tower spun it out to the space \"{}\", where a session of its own works on it (write-up: {}). Note it in your report if it matters there, don't fix it here, and carry on with your own goal.",
        f.spun_to, f.url
    )
}

/// The line the finding session gets when its bug waits in line for a
/// space (`place`: its number in line; `why`: why no space opens now):
/// noted all the same, and it carries on.
pub fn told_finder_line(f: &Finding, again: bool, place: usize, why: &str) -> String {
    let title = f.report.title.trim().trim_end_matches('.');
    let link = if f.url.is_empty() { String::new() } else { format!(" (write-up: {})", f.url) };
    let first = if again {
        format!("The bug you reported (\"{title}\") was found before, as {}{link}, and waits in line for a space of its own", f.id)
    } else {
        format!("Thanks: the bug you reported (\"{title}\") is off this space's goal. The tower filed it as {}{link}, and it waits in line for a space of its own", f.id)
    };
    format!(
        "{first}: number {place} in line ({why}). A session of its own works on it once its space opens, by itself, with that write-up. Note it in your report if it matters there, don't fix it here, and carry on with your own goal."
    )
}

/// The line the finding session gets when its bug is one the user took out
/// of the line: nobody works on it, and it isn't this session's either.
pub fn told_finder_dropped(f: &Finding) -> String {
    let title = f.report.title.trim().trim_end_matches('.');
    format!(
        "The bug you reported (\"{title}\") was found before, as {}, and the user took it out of the line for a space: nobody works on it now. Note it in your report if it matters there, don't fix it here, and carry on with your own goal.",
        f.id
    )
}

/// The record's line when a finding joins the line (not said: the line is in
/// the panel, the phone and `tower finding queue`).
pub fn told_user_line(f: &Finding, place: usize, why: &str) -> String {
    let title = f.report.title.trim().trim_end_matches('.');
    format!("A bug {} found{} waits in line for a space, number {place} ({why}): {title} ({}, {}).", or_name(&f.report), found_in(&f.report), f.id, f.url)
}

/// The user's one line.
pub fn told_user(f: &Finding) -> String {
    let title = f.report.title.trim().trim_end_matches('.');
    let before = if f.follows.is_empty() { String::new() } else { format!(" It was found before as {}, whose space \"{}\" has closed since.", f.follows, f.follows_space) };
    format!("A bug {} found{} is spun out to the new space \"{}\": {title} ({}).{before}", or_name(&f.report), found_in(&f.report), f.spun_to, f.url)
}

/// " off its goal in <space>", or nothing for what the tower found itself (no space).
fn found_in(r: &Report) -> String {
    if r.space.trim().is_empty() { String::new() } else { format!(" off its goal in {}", r.space) }
}

fn or_name(r: &Report) -> String {
    if r.session_name.trim().is_empty() { r.session.clone() } else { r.session_name.clone() }
}

// ---- the store ----

pub fn path() -> PathBuf {
    config::state_dir().join("findings.json")
}

pub fn dir() -> PathBuf {
    config::state_dir().join("findings")
}

pub fn load_from(p: &Path) -> Book {
    std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// The lock `name` in the folder `dir`, held until it is dropped (or whoever holds it ends).
fn locked(dir: &Path, name: &str) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let _ = std::fs::create_dir_all(dir);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(name)).ok()?;
    // SAFETY: flock on a file we hold open; released when it closes.
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    Some(lock)
}

/// Reads the book, changes it, writes it back: one writer at a time.
pub fn update_at<R>(p: &Path, f: impl FnOnce(&mut Book) -> R) -> R {
    let dir = p.parent().unwrap_or(Path::new("."));
    let _lock = locked(dir, ".findings.lock");
    let mut b = load_from(p);
    let before = b.clone();
    let r = f(&mut b);
    if b != before {
        let tmp = dir.join(format!(".findings.json.{}", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&b).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
    r
}

/// What a report came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Filed {
    /// New: written up, to publish (`published`).
    New(Finding),
    /// Found before: this one.
    Again(Finding),
}

/// Files a report in `book` (the judgment made), every space open.
#[cfg(test)]
pub fn file(book: &mut Book, r: Report, now: u64) -> Filed {
    file_with(book, r, now, |_| true)
}

/// Files a report in `book` (the judgment made): new, or the finding there is.
///
/// A finding's own space (the one it was spun out to) works on that bug, so
/// whatever its sessions report off that space's goal is another bug.
///
/// `open`: whether a space is open (`space_open`). A finding spun out to a
/// space that has closed since is nobody's work any more: the same bug
/// found again is filed new, following it (the latest such one), and
/// opens a space of its own.
#[cfg(test)]
pub fn file_with(book: &mut Book, r: Report, now: u64, open: impl Fn(&str) -> bool) -> Filed {
    file_apart(book, r, now, open, &Apart::default())
}

/// The findings a report is judged not to be (`--not-same <id>`, `--new`):
/// whoever reports it has read them and says it is another bug.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Apart {
    /// Not any finding there is (`--new`).
    pub all: bool,
    /// Not these (`--not-same f102`).
    pub from: Vec<String>,
}

impl Apart {
    fn excludes(&self, id: &str) -> bool {
        self.all || self.from.iter().any(|f| f.eq_ignore_ascii_case(id))
    }
}

/// How alike two reports are, all their words: of several findings a
/// report is the same bug as, the likest is the one it is.
fn likeness(a: &Report, b: &Report) -> f32 {
    let all = |r: &Report| -> BTreeSet<String> { words(&r.title).into_iter().chain(words(&r.what)).collect() };
    overlap(&all(a), &all(b))
}

/// `file_with`, told which findings it isn't (`Apart`). The same bug as
/// one of them is filed new all the same, and says it was told apart
/// from it (`Finding::not_same`). Of several findings a report is like,
/// it is the likest (`likeness`): a repeat of a bug told apart from an
/// older one is that bug, not the older one again.
pub fn file_apart(book: &mut Book, r: Report, now: u64, open: impl Fn(&str) -> bool, apart: &Apart) -> Filed {
    let own_space = |f: &Finding| !f.spun_to.is_empty() && f.spun_to == r.space;
    let closed = |f: &Finding| f.state == "spun-out" && !open(&f.spun_to);
    let common = repo_words(book, &r.repo);
    let like = |f: &Finding| !own_space(f) && same_bug_in(&f.report, &r, &common);
    let not_same: Vec<String> = book.findings.iter().filter(|f| like(f) && apart.excludes(&f.id)).map(|f| f.id.clone()).collect();
    let alike: Vec<usize> = (0..book.findings.len()).filter(|&i| like(&book.findings[i]) && !apart.excludes(&book.findings[i].id)).collect();
    // The likest; of two as alike, the latest closed one (follows) and the first open one (again).
    let likest = |closed_ones: bool| {
        let mut best: Option<(usize, f32)> = None;
        for &i in alike.iter().filter(|&&i| closed(&book.findings[i]) == closed_ones) {
            let l = likeness(&book.findings[i].report, &r);
            if best.is_none_or(|(_, b)| l > b || (closed_ones && l == b)) {
                best = Some((i, l));
            }
        }
        best.map(|(i, _)| i)
    };
    let follows = likest(true).map(|i| {
        let f = &book.findings[i];
        (f.id.clone(), f.spun_to.clone(), f.url.clone())
    });
    let again = likest(false);
    if let Some(i) = again {
        let f = &mut book.findings[i];
        let who = format!("{} › {} ({})", r.space, or_name(&r), r.session);
        let first = format!("{} › {} ({})", f.report.space, or_name(&f.report), f.report.session);
        if who != first && !f.again.contains(&who) {
            f.again.push(who);
        }
        // What it says stays with the finding, also from the session that found it first.
        learn(f, Later { at: now, report: r, ..Default::default() });
        return Filed::Again(f.clone());
    }
    book.next += 1;
    let (follows, follows_space, follows_url) = follows.unwrap_or_default();
    let f = Finding { id: format!("f{}", book.next), report: r, at: now, state: "drafted".into(), follows, follows_space, follows_url, not_same, ..Default::default() };
    book.findings.push(f.clone());
    Filed::New(f)
}

/// Whether `space` is open, by the tower's missions: a spun-out finding's
/// space is one `tower launch` made, so one the tower doesn't know (any
/// more) is gone, as one closed (or resolved, which closes it) is.
pub fn space_open(s: &crate::spaces::Spaces, space: &str) -> bool {
    !space.trim().is_empty() && crate::missions::of(s, space).is_some_and(|(_, m)| m.state != crate::missions::State::Closed && m.closed_ms.is_none())
}

/// A draft older than this, or a space that began to open longer ago, is
/// let go: whoever filed it didn't publish it, or its launch died.
pub const CLAIM_MS: u64 = 10 * 60 * 1000;

/// What `published` may do with a finding.
#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// Its space is to open now: this call's (its link kept).
    Go(Finding),
    /// Spun out already: its link and space as they are.
    Done(Finding),
    /// Its space is opening, by another call: nothing to do.
    Opening(Finding),
    /// In line for a space (`place`, from 1), as `why` says: no space opens
    /// now. `now`: it joined the line with this call (its finder is told).
    Queued { f: Finding, place: usize, why: String, now: bool },
    /// Taken out of the line by the user: nothing opens.
    Dropped(Finding),
}

/// Claims finding `id` for its space to open, once: two towers that
/// reported one bug, or one that publishes twice, open one space. Every
/// space may open (no cap): `claim_or_queue` with room.
#[cfg(test)]
pub fn claim(book: &mut Book, id: &str, url: &str, now: u64) -> Option<Claim> {
    claim_or_queue(book, id, url, now, &|_| None)
}

/// `claim`, with a cap: `full` says why no bug space may open now (None:
/// one may). A finding that may not open waits in line, its link kept; so
/// does one published while others wait (first come, first opened).
/// One in line stays there (it opens in its turn, `take_next`), and one
/// the user dropped stays out (`bump` puts it back).
pub fn claim_or_queue(book: &mut Book, id: &str, url: &str, now: u64, full: &dyn Fn(&Book) -> Option<String>) -> Option<Claim> {
    // Full, or others already waiting (room a moment ago is theirs first: `take_next` opens them in turn).
    let ahead = line(book).iter().filter(|f| f.id != id && f.open_tries < MAX_TRIES).count();
    let why = full(book).or_else(|| (ahead > 0).then(|| format!("{ahead} waiting ahead of it")));
    let i = book.findings.iter().position(|f| f.id == id)?;
    let f = &mut book.findings[i];
    // Published once more, at its link (one in line takes a new link too):
    // its artifact has what was learned since. (Not the first time: that
    // page may be from before the last of it came in.)
    if f.artifact_older && !f.url.is_empty() && (f.url == url || (f.state == "queued" && !url.is_empty())) {
        (f.url, f.artifact_older) = (url.into(), false);
    }
    Some(match f.state.as_str() {
        "spun-out" => Claim::Done(f.clone()),
        "publishing" if now.saturating_sub(f.publishing_at) < CLAIM_MS => Claim::Opening(f.clone()),
        "dropped" => Claim::Dropped(f.clone()),
        "queued" => {
            if !url.is_empty() {
                f.url = url.into();
            }
            let place = place_in_line(book, id).unwrap_or(1);
            Claim::Queued { f: book.findings[i].clone(), place, why: why.unwrap_or_else(|| "its turn comes at the tower's next look".into()), now: false }
        }
        _ => match why {
            Some(why) => {
                (f.state, f.url, f.queued_at, f.queue_rank, f.publishing_at) = ("queued".into(), url.into(), now, 0, 0);
                let place = place_in_line(book, id).unwrap_or(1);
                Claim::Queued { f: book.findings[i].clone(), place, why, now: true }
            }
            None => {
                (f.state, f.url, f.publishing_at) = ("publishing".into(), url.into(), now);
                Claim::Go(f.clone())
            }
        },
    })
}

// ---- the line ----

/// The caps on bug spaces (`[findings]` in config.toml). 0: none.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Limits {
    /// Bug spaces at once.
    pub spaces: u64,
    /// Claude processes for bug work: the bug spaces' sessions, reviewers and towers.
    pub bug_sessions: u64,
    /// Live Claude Code and Codex sessions on this Mac, the towers' included.
    pub sessions: u64,
    /// When memory is too tight for more bug work.
    pub memory: Thresholds,
    /// Memory tight this many seconds: idle bug spaces' towers stop (0: never).
    pub stop_towers_s: u64,
}

impl Limits {
    /// As config.toml says now.
    pub fn now() -> Limits {
        let c = config::Config::live().findings;
        Limits {
            spaces: c.max_open_spaces,
            bug_sessions: c.max_bug_sessions,
            sessions: c.max_open_sessions,
            memory: Thresholds { pressure: Guard::of(&c.memory), min_free_percent: c.min_free_percent, max_swap_gb: c.max_swap_gb },
            stop_towers_s: c.stop_idle_towers_after_s,
        }
    }
}

/// Each bug space counts as at least this many Claude processes: its
/// session, its own tower and its reviewer to come.
pub const SPACE_FOOTPRINT: usize = 3;

/// How full bug work is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Room {
    /// The bug spaces holding their place (`bug_space_holds`), and those opening.
    pub at_work: Vec<String>,
    pub opening: Vec<String>,
    /// The live Claude processes of each bug space holding its place (its
    /// sessions, reviewers and own tower), when Herdr was asked.
    pub procs: BTreeMap<String, usize>,
    /// Those holding it only because something of theirs still runs
    /// (ready or quiet): closing them makes room.
    pub still_running: Vec<String>,
    /// Herdr's terminals couldn't be listed: what runs isn't known, so
    /// nothing new starts.
    pub unlisted: bool,
    /// The live sessions on this Mac, when they were counted (a session cap is set).
    pub sessions: Option<usize>,
    pub limits: Limits,
    /// What macOS says about memory, when it was read.
    pub memory: Option<Memory>,
    /// Why the disk has no room for more (`crate::disk::hold`).
    pub disk: Option<String>,
    /// Herdr didn't answer when asked just now: a space can't open.
    pub herdr_down: bool,
    /// The user paused the line (`Book::paused`).
    pub paused: bool,
}

impl Room {
    /// The bug spaces that count against the cap.
    pub fn taken(&self) -> usize {
        self.at_work.len() + self.opening.len()
    }

    /// One bug space's count: its live processes, at least `SPACE_FOOTPRINT`.
    fn footprint(&self, space: &str) -> usize {
        self.procs.get(space).copied().unwrap_or(0).max(SPACE_FOOTPRINT)
    }

    /// The Claude processes bug work counts: each bug space its own (at
    /// least 3), each one opening 3.
    pub fn bug_sessions(&self) -> usize {
        self.at_work.iter().map(|s| self.footprint(s)).sum::<usize>() + SPACE_FOOTPRINT * self.opening.len()
    }

    /// The Claude processes of bug work that run now.
    pub fn bug_processes(&self) -> usize {
        self.procs.values().sum()
    }

    /// Why memory is too tight for more bug work (None: it isn't).
    pub fn tight(&self) -> Option<String> {
        let m = self.memory.as_ref()?;
        self.limits.memory.tight(m).map(|w| format!("memory is tight: {w}"))
    }

    /// Why no bug space may open now (None: one may): first of all, that
    /// the user paused the line.
    pub fn full(&self) -> Option<String> {
        if self.paused {
            return Some(PAUSED.into());
        }
        self.room_full()
    }

    /// Why none may open by the room alone (Herdr, the disk, the caps, memory), a
    /// pause aside: what still holds the line once it plays.
    pub fn room_full(&self) -> Option<String> {
        if self.herdr_down {
            return Some("Herdr's window isn't answering".into());
        }
        if self.unlisted {
            return Some("Herdr's terminals couldn't be listed: what bug work runs isn't known".into());
        }
        if self.disk.is_some() {
            return self.disk.clone();
        }
        let n = self.taken();
        if self.limits.spaces > 0 && n as u64 >= self.limits.spaces {
            return Some(match self.still_running.len() {
                0 => format!("{n} bug space{} at work, at most {} at once", if n == 1 { "" } else { "s" }, self.limits.spaces),
                k => format!(
                    "{n} bug spaces hold their places, at most {} at once: {k} of them ready or quiet with a session still running ({}), closing one makes room",
                    self.limits.spaces,
                    self.still_running.iter().map(|s| s.rsplit(" › ").next().unwrap_or(s)).collect::<Vec<_>>().join(", ")
                ),
            });
        }
        let counted = self.bug_sessions();
        if self.limits.bug_sessions > 0 && (counted + SPACE_FOOTPRINT) as u64 > self.limits.bug_sessions {
            return Some(format!(
                "bug work counts {counted} Claude processes (sessions, reviewers, towers), at most {}: a new bug space needs room for {SPACE_FOOTPRINT}",
                self.limits.bug_sessions
            ));
        }
        if let Some(why) = self.tight() {
            return Some(why);
        }
        match self.sessions {
            Some(live) if self.limits.sessions > 0 && live as u64 >= self.limits.sessions => {
                Some(format!("{live} sessions live on this Mac, the towers' included, at most {} before a bug space opens", self.limits.sessions))
            }
            _ => None,
        }
    }

    /// Why one more Claude process for the bug space `space` (its tower, a
    /// reviewer, a session) must wait now (None: it may start). Within its
    /// space's 3 it waits only for the disk and memory; past them, for room too.
    pub fn hold_for(&self, space: &str) -> Option<String> {
        if self.unlisted {
            return Some("Herdr's terminals couldn't be listed: what bug work runs isn't known".into());
        }
        if self.disk.is_some() {
            return self.disk.clone();
        }
        if let Some(why) = self.tight() {
            return Some(why);
        }
        let cap = self.limits.bug_sessions as usize;
        if cap == 0 {
            return None;
        }
        let held = self.at_work.iter().any(|s| s == space);
        let was = if held { self.footprint(space) } else { 0 };
        let after = self.bug_sessions() - was + (self.procs.get(space).copied().unwrap_or(0) + 1).max(SPACE_FOOTPRINT);
        (after > cap).then(|| format!("bug work would count {after} Claude processes (sessions, reviewers, towers), at most {cap}"))
    }
}

/// The bug spaces in `book` that count against the cap: those holding
/// their place (`holds`: its live processes, and whether it is open, when
/// it does), and those opening (claimed a moment ago).
pub fn room_in(book: &Book, holds: &dyn Fn(&Finding) -> Option<(usize, bool)>, sessions: Option<usize>, limits: Limits, now: u64) -> Room {
    let mut procs: BTreeMap<String, usize> = BTreeMap::new();
    let mut still_running: Vec<String> = vec![];
    let mut opening: Vec<String> = vec![];
    for f in &book.findings {
        match f.state.as_str() {
            "spun-out" if !f.spun_to.trim().is_empty() => {
                if let Some((n, open)) = holds(f) {
                    if procs.insert(f.spun_to.clone(), n).is_none() && !open {
                        still_running.push(f.spun_to.clone());
                    }
                }
            }
            "publishing" if now.saturating_sub(f.publishing_at) < CLAIM_MS => opening.push(f.id.clone()),
            _ => {}
        }
    }
    Room { at_work: procs.keys().cloned().collect(), opening, procs, still_running, sessions, limits, paused: book.paused, ..Default::default() }
}

/// Whether a spun-out finding's space holds its place, by the tower's
/// missions and its live Claude processes (`procs`): open (not quiet,
/// ready, closed, closing or archived), or not closed and still running
/// any (a ready space woken by a note was never out). One the missions
/// don't have yet counts while it is new (`missions::GRACE_MS`) or runs any.
pub fn bug_space_holds(s: &crate::spaces::Spaces, f: &Finding, procs: usize, now: u64) -> bool {
    use crate::missions::State;
    match crate::missions::of(s, &f.spun_to) {
        Some((_, m)) => {
            let over = m.state == State::Closed || m.archived_ms.is_some() || m.closed_ms.is_some() || m.closing_ms.is_some();
            !over && (m.state == State::Open || procs > 0)
        }
        None => procs > 0 || (f.opened_at > 0 && now.saturating_sub(f.opened_at) < crate::missions::GRACE_MS),
    }
}

/// The live Claude processes of each space in `spaces`, from `hc ls`'s
/// terminals (`list`): the sessions in it, its own tower
/// (`brains::name_for`), and the reviewers the reviews book has for it
/// (`reviewers`: their space and address).
pub fn procs_in(list: &[crate::hc::Row], spaces: &[String], reviewers: &[(String, String)]) -> BTreeMap<String, usize> {
    let live: Vec<&crate::hc::Row> = list.iter().filter(|t| t.live && matches!(t.agent.as_str(), "claude-code" | "codex")).collect();
    let mut out = BTreeMap::new();
    for space in spaces {
        let tower = crate::brains::name_for(space);
        let mut at: BTreeSet<&str> = BTreeSet::new();
        for t in &live {
            let here = t.space().is_some_and(|w| w.eq_ignore_ascii_case(space));
            if here || t.name.as_ref() == Some(&tower) {
                at.insert(&t.address);
            }
        }
        for (sp, address) in reviewers {
            if sp.eq_ignore_ascii_case(space) && live.iter().any(|t| t.address == *address) {
                at.insert(address.as_str());
            }
        }
        out.insert(space.clone(), at.len());
    }
    out
}

/// Where a finding stands in line: its rank when moved, else when it
/// joined, else (an older tower's file) when it was filed.
fn line_key(f: &Finding) -> u64 {
    [f.queue_rank, f.queued_at, f.at].into_iter().find(|k| *k > 0).unwrap_or(0)
}

fn id_number(id: &str) -> u64 {
    id.trim_start_matches('f').parse().unwrap_or(u64::MAX)
}

/// The findings waiting for a space, first first.
pub fn line(book: &Book) -> Vec<&Finding> {
    let mut l: Vec<&Finding> = book.findings.iter().filter(|f| f.state == "queued").collect();
    l.sort_by_key(|f| (line_key(f), id_number(&f.id)));
    l
}

/// Its number in line (from 1).
pub fn place_in_line(book: &Book, id: &str) -> Option<usize> {
    line(book).iter().position(|f| f.id == id).map(|i| i + 1)
}

/// The first in line, claimed for its space to open now, when one may
/// (`full`: why not).
pub fn take_next(book: &mut Book, now: u64, full: &dyn Fn(&Book) -> Option<String>) -> Option<Finding> {
    if full(book).is_some() {
        return None;
    }
    // (One that failed too often waits for the user's bump.)
    let id = line(book).iter().find(|f| f.open_tries < MAX_TRIES)?.id.clone();
    let f = book.findings.iter_mut().find(|f| f.id == id)?;
    (f.state, f.publishing_at) = ("publishing".into(), now);
    Some(f.clone())
}

/// Moves `id` to the front of the line: one in line, or one the user
/// dropped (back in line). Its place: 1.
pub fn bump(book: &mut Book, id: &str) -> Result<Finding> {
    let id = id.trim().to_lowercase();
    let front = line(book).iter().filter(|f| f.id != id).map(|f| line_key(f)).min();
    let f = book.findings.iter_mut().find(|f| f.id == id).with_context(|| format!("no finding {id} (tower finding list)"))?;
    if !matches!(f.state.as_str(), "queued" | "dropped") {
        bail!("{} isn't in line for a space: it is {}", f.id, f.state);
    }
    if f.queued_at == 0 {
        f.queued_at = f.dropped_at.max(f.at);
    }
    (f.state, f.dropped_at, f.open_tries) = ("queued".into(), 0, 0);
    if let Some(front) = front
        && front <= line_key(f)
    {
        f.queue_rank = front.saturating_sub(1).max(1);
    }
    Ok(f.clone())
}

/// Takes `id` out of the line (`dropped`): its space never opens, unless it
/// is bumped back in.
pub fn drop_from_line(book: &mut Book, id: &str, now: u64) -> Result<Finding> {
    let id = id.trim().to_lowercase();
    let f = book.findings.iter_mut().find(|f| f.id == id).with_context(|| format!("no finding {id} (tower finding list)"))?;
    if f.state != "queued" {
        bail!("{} isn't in line for a space: it is {}", f.id, f.state);
    }
    (f.state, f.dropped_at) = ("dropped".into(), now);
    Ok(f.clone())
}

/// A finding whose space didn't open when its turn came: back in line,
/// last (one that fails again doesn't hold up the others), with why. After
/// `MAX_TRIES` its turn is skipped until the user bumps it.
pub fn back_in_line(book: &mut Book, id: &str, error: &str, counted: bool) {
    let last = line(book).iter().filter(|f| f.id != id).map(|f| line_key(f)).max();
    if let Some(f) = book.findings.iter_mut().find(|f| f.id == id && f.state == "publishing") {
        (f.state, f.publishing_at, f.open_error) = ("queued".into(), 0, error.chars().take(300).collect());
        // (Herdr down isn't the finding's fault: no try counted.)
        if counted {
            f.open_tries += 1;
        }
        if f.queued_at == 0 {
            f.queued_at = f.at;
        }
        f.queue_rank = last.map(|l| l + 1).unwrap_or(f.queue_rank);
    }
}

/// Its addresses of whoever found it again ("space › name (t1pd)"), but its own finder's.
fn again_addresses(f: &Finding) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in &f.again {
        if let Some(addr) = a.rsplit_once('(').and_then(|(_, r)| r.strip_suffix(')')).map(str::trim)
            && !addr.is_empty()
            && addr != f.report.session
            && !out.iter().any(|o| o == addr)
        {
            out.push(addr.to_string());
        }
    }
    out
}

// ---- the command ----

#[derive(Debug, Default)]
pub struct Args {
    pub action: String,
    pub id: Option<String>,
    pub from: Option<String>,
    pub title: Option<String>,
    pub what: Option<String>,
    pub repo: Option<String>,
    pub places: Vec<String>,
    pub repro: Option<String>,
    pub evidence: Option<String>,
    pub url: Option<String>,
    /// `add --space <space>`, `add --at "<YYYY-MM-DD HH:MM>"`: where and when
    /// it was learned, when that was another day (`who_adds`).
    pub space: Option<String>,
    pub at: Option<String>,
    pub off_goal: bool,
    /// Not these findings (`--not-same f102`): judged another bug.
    pub not_same: Vec<String>,
    /// Not any finding there is (`--new`).
    pub new: bool,
    /// What it would be filed as, changing nothing and telling no one.
    pub dry_run: bool,
    /// `cap --bug-sessions <n>`: the cap on bug work's Claude processes.
    pub bug_sessions: Option<u64>,
    /// `cap --sessions <n>`: the cap on all live sessions.
    pub sessions: Option<u64>,
    /// `cap --memory warning|critical|off`: waiting for memory pressure.
    pub memory: Option<String>,
    /// `cap --free-percent <n>`: waiting while less of the RAM is free.
    pub free_percent: Option<u64>,
    /// `cap --swap-gb <n>`: waiting while that much swap is in use (and little is free).
    pub swap_gb: Option<u64>,
    pub json: bool,
}

/// A folder's main checkout (a worktree's repo), so the new space gets a worktree of its own from it.
fn main_checkout(folder: &str) -> String {
    let out = std::process::Command::new("git").args(["-C", folder, "rev-parse", "--path-format=absolute", "--git-common-dir"]).output();
    match out {
        Ok(o) if o.status.success() => {
            let common = String::from_utf8_lossy(&o.stdout).trim().to_string();
            Path::new(&common).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| folder.to_string())
        }
        _ => folder.to_string(),
    }
}

fn session_info(address: &str) -> (String, String, String) {
    let t = crate::hc::get(address);
    let name = t.as_ref().and_then(|t| crate::hc::name(t).map(String::from)).unwrap_or_default();
    let space = t.as_ref().and_then(crate::spaces::space_of).unwrap_or_default();
    let folder = t.as_ref().and_then(|t| t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str()).map(String::from)).unwrap_or_default();
    (name, space, folder)
}

/// A queued message to a session, from the tower.
fn queue_to(session: &str, text: &str) -> Result<()> {
    let r = crate::protocol::send(&crate::protocol::Request::Queue {
        action: "add".into(),
        session: session.into(),
        text: text.into(),
        id: None,
        after: vec![],
        start: vec![],
        tag: None,
        from: None,
    })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    Ok(())
}

fn say(text: &str) {
    let _ = crate::protocol::send(&crate::protocol::Request::Say { text: text.into(), interrupt: false, kind: String::new(), from: None, brain: None });
}

/// How a report filed new was judged: its words' judgment, or, when the
/// tower filed it with `--off-goal` though its words say on goal, both.
fn judged_line(j: &Judged) -> String {
    if j.off {
        j.why.clone()
    } else if !j.known {
        format!("off its goal by the tower's call (--off-goal): {}", j.why)
    } else {
        format!("off its goal by the tower's call (--off-goal); by its words alone {}", j.why)
    }
}

/// `tower finding report --from <session> --title "…" --what "…" [--repo <folder>] [--place <file:lines>…] [--repro "…"] [--evidence "…"] [--off-goal]`.
pub fn report(a: &Args, now: u64) -> Result<Value> {
    let from = a.from.as_deref().map(str::trim).filter(|s| !s.is_empty()).context("--from <the session that found it>")?;
    let title = a.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).context("--title \"<what is wrong, in a line>\"")?;
    let (name, space, folder) = session_info(from);
    let repo = a.repo.as_deref().map(str::trim).filter(|r| !r.is_empty()).map(String::from).unwrap_or(folder);
    let r = Report {
        title: title.into(),
        what: a.what.clone().unwrap_or_default(),
        repo: if repo.is_empty() { repo } else { main_checkout(&repo) },
        places: a.places.clone(),
        repro: a.repro.clone().unwrap_or_default(),
        evidence: a.evidence.clone().unwrap_or_default(),
        space: space.clone(),
        session: from.into(),
        session_name: name,
    };
    // Against its space's goal and done-when.
    let s = crate::spaces::load();
    let (goal, done_when) = crate::missions::of(&s, &space).map(|(k, m)| (crate::missions::goal_of(&s, k).to_string(), m.done_when.clone())).unwrap_or_default();
    let j = judge(&goal, &done_when, &r);
    if !a.off_goal && !(j.off && j.known) {
        let why = if j.known { j.why.clone() } else { format!("{}: say --off-goal if it is off it", j.why) };
        return Ok(json!({ "filed": "on-goal", "space": space, "goal": goal, "done_when": done_when, "why": why,
            "next": format!("Not spun out ({why}). If it is the session's own work, let it fix it; if you judge it off goal, run this again with --off-goal.") }));
    }
    let apart = Apart { all: a.new, from: a.not_same.iter().flat_map(|i| i.split(',')).map(|i| i.trim().to_lowercase()).filter(|i| !i.is_empty()).collect() };
    let known = load_from(&path());
    if let Some(id) = apart.from.iter().find(|id| !known.findings.iter().any(|f| f.id == **id)) {
        bail!("--not-same {id}: no such finding (tower finding list)");
    }
    if a.dry_run {
        let mut b = known;
        let had = later_in(&b);
        let filed = file_apart(&mut b, r, now, |space| space_open(&s, space), &apart);
        return Ok(match filed {
            Filed::Again(f) => json!({ "dry_run": true, "filed": "again", "id": f.id, "title": f.report.title, "space": f.spun_to, "kept": later_in(&b) > had,
                "next": format!("Would be filed as {} again (\"{}\"), {}; nothing was changed. If it is another bug, file it with --not-same {}.", f.id, f.report.title, if later_in(&b) > had { "its words kept with it" } else { "every word of it there already" }, f.id) }),
            Filed::New(f) => json!({ "dry_run": true, "filed": "new", "id": f.id, "not_same": f.not_same, "follows": f.follows,
                "next": format!("Would be filed new, as {}; nothing was changed.", f.id) }),
        });
    }
    let later = Later { at: now, report: r.clone(), ..Default::default() };
    let (filed, kept) = file_in(&path(), r, now, |space| space_open(&s, space), &apart)?;
    match filed {
        // (Whether there is room matters only to one in line.)
        Filed::Again(f) => again_in(&path(), &mut if f.state == "queued" { Live::now() } else { Live::to_tell() }, &f, &later, &kept, now),
        Filed::New(f) => {
            let md = dir().join(format!("{}.md", f.id));
            if let Some(e) = kept.unwritten {
                bail!("{} is filed, but its write-up {} couldn't be written: {e}", f.id, md.display());
            }
            let before = if f.follows.is_empty() {
                String::new()
            } else {
                format!("Found before as {}, but its space \"{}\" has closed since, so nobody works on it: filed as a new finding, {}, that follows {} (its write-up says so). ", f.follows, f.follows_space, f.id, f.follows)
            };
            Ok(json!({ "filed": "new", "id": f.id, "judged": judged_line(&j), "writeup": md, "follows": f.follows, "follows_space": f.follows_space, "not_same": f.not_same,
                "next": format!("{before}Publish {} as an HTML page Artifact with your Artifact tool (its words as they are: what was found, where, how to reproduce, evidence, who found it), then run `tower finding published {} --url <its link>`: that opens its space and tells the session and the user, or, while the bug spaces are full, puts it in line for one and tells the session to carry on.", md.display(), f.id) }))
        }
    }
}

/// How many later reports the book's findings have.
fn later_in(book: &Book) -> usize {
    book.findings.iter().map(|f| f.later.len()).sum()
}

/// What became of a later report's words in the files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kept {
    /// It said something new, and that is in the book now.
    pub new: bool,
    /// Why the write-up file couldn't be written.
    pub unwritten: Option<String>,
}

/// Writes finding `f`'s write-up in the folder beside book `p`. Under the
/// book's lock (`update_at`), so that no older text comes after a newer one.
fn write_up(p: &Path, f: &Finding) -> std::io::Result<()> {
    let dir = writeups_of(p);
    std::fs::create_dir_all(&dir)?;
    crate::save::whole(dir.join(format!("{}.md", f.id)), writeup_file(f))
}

/// An error unless the book as it is on disk has finding `f` with all that
/// was learned of it: `update_at` doesn't say when a full disk took nothing.
fn saved(p: &Path, f: &Finding) -> Result<()> {
    if load_from(p).findings.iter().any(|o| o.id == f.id && f.later.iter().all(|l| o.later.iter().any(|k| k.is(l)))) {
        return Ok(());
    }
    bail!("{} couldn't be written (is the disk full?): nothing of this was kept with {}, run it again", p.display(), f.id)
}

/// Files a report in book `p` (`file_apart`) and writes its write-up; one
/// found before says what became of its words.
pub fn file_in(p: &Path, r: Report, now: u64, open: impl Fn(&str) -> bool, apart: &Apart) -> Result<(Filed, Kept)> {
    let (filed, kept) = update_at(p, |b| {
        let had = later_in(b);
        let filed = file_apart(b, r, now, open, apart);
        let new = later_in(b) > had;
        let (Filed::New(f) | Filed::Again(f)) = &filed;
        let unwritten = write_up(p, f).err().map(|e| e.to_string());
        (filed, Kept { new, unwritten })
    });
    let (Filed::New(f) | Filed::Again(f)) = &filed;
    saved(p, f)?;
    Ok((filed, kept))
}

/// The finding that the space of `f` is at work on now: a space's name is
/// given again once the space is gone, so it is the last one spun out to
/// a space of that name.
fn has_space_of<'a>(book: &'a Book, f: &Finding) -> Option<&'a Finding> {
    let there = |o: &&Finding| o.state == "spun-out" && o.spun_to.trim().eq_ignore_ascii_case(f.spun_to.trim());
    book.findings.iter().filter(there).max_by_key(|o| o.opened_at)
}

/// Tells `session` (none: who works in its space) in one line all that was
/// learned of finding `id` and that its space hasn't been told, and notes
/// that it was. One command at a time, so nobody hears a thing twice. Who
/// was told, and what; or why nobody was: then it stays to be told.
fn tell_space(p: &Path, w: &mut dyn World, id: &str, session: Option<&str>) -> std::result::Result<(String, Vec<Later>), String> {
    let _lock = locked(p.parent().unwrap_or(Path::new(".")), ".findings-telling.lock");
    let book = load_from(p);
    let f = book.findings.iter().find(|f| f.id == id).ok_or("the finding is gone")?;
    let untold: Vec<&Later> = f.later.iter().filter(|l| l.untold).collect();
    if untold.is_empty() {
        return Err(format!("another command has just told \"{}\" this with its own", f.spun_to));
    }
    let address = session.map_or_else(|| w.who_works(&f.spun_to), |s| Ok(s.to_string()))?;
    if !w.tell(&address, &told_since(f, &untold, &writeups_of(p).join(format!("{id}.md")))) {
        return Err(format!(
            "the message to {address} in \"{}\" didn't go out (the tower's daemon didn't take it). It goes out with what is learned next, or when this is run again",
            f.spun_to
        ));
    }
    update_at(p, |b| {
        for l in b.findings.iter_mut().filter(|f| f.id == id).flat_map(|f| &mut f.later) {
            l.untold &= !untold.iter().any(|t| t.is(l));
        }
    });
    Ok((address, untold.into_iter().cloned().collect()))
}

/// What came of the words of `l`, a later report of `f` or something added
/// to it, for whoever ran it: where they are kept, that the artifact is
/// older now, and the space at work on it told in one line, also of what
/// it wasn't told before.
fn since_in(p: &Path, w: &mut dyn World, f: &Finding, l: &Later, kept: &Kept) -> Value {
    let md = writeups_of(p).join(format!("{}.md", f.id));
    let mut says = if kept.new {
        format!("Its words are kept with {}, under \"Learned since\" in {}.", f.id, md.display())
    } else {
        format!("Every word of it stands in {} already ({}): nothing was added.", f.id, md.display())
    };
    if let Some(e) = &kept.unwritten {
        says += &format!(" That file couldn't be written, though ({e}): `tower finding show {}` has all of it.", f.id);
    }
    let untold = f.later.iter().any(|l| l.untold);
    if !kept.new && !untold {
        return json!({ "kept": false, "writeup": md, "says": says });
    }
    if let Some(note) = older_note(f, &md).filter(|_| kept.new) {
        says += &format!(" {note}");
    }
    let book = load_from(p);
    let its_space = has_space_of(&book, f).filter(|o| o.id != f.id);
    let mut told = None;
    let not_told = match f.state.as_str() {
        "spun-out" if let Some(o) = its_space => format!(
            "its space \"{}\" has closed, and the space of that name works on {} now. If the bug is still there, report it with --not-same {} (tower finding report): that files it new and opens a space",
            f.spun_to, o.id, f.id
        ),
        "spun-out" if !untold => format!("it comes from \"{}\", which works on it", f.spun_to),
        "spun-out" => match tell_space(p, w, &f.id, None) {
            Ok(it) => {
                told = Some(it);
                String::new()
            }
            Err(why) => why,
        },
        "publishing" => "its space is opening, and is told once it is open".into(),
        "queued" => "it waits in line, and its space gets this with the write-up when it opens".into(),
        "dropped" => "the user took it out of the line, so nobody works on it".into(),
        _ => "it isn't published yet, so no space works on it".into(),
    };
    says += &match &told {
        Some((address, all)) => {
            let what = match (all.iter().any(|t| t.is(l)), all.len()) {
                (true, 1) => "",
                (true, _) => ", with what was learned before and hadn't reached it",
                (false, _) => " what was learned before and hadn't reached it",
            };
            format!(" {address}, which works on it in \"{}\", is told in one line{what}.", f.spun_to)
        }
        None => format!(" No session is told: {not_told}."),
    };
    let told = told.map(|(address, _)| address);
    json!({ "kept": kept.new, "writeup": md, "artifact_older": f.artifact_older && !f.url.is_empty(), "told": told, "not_told": not_told, "says": says })
}

/// What to do about an artifact that is older than its write-up `md`:
/// nothing publishes it by itself, and only its own account can change it.
fn older_note(f: &Finding, md: &Path) -> Option<String> {
    (f.artifact_older && !f.url.is_empty()).then(|| {
        format!(
            "Its artifact ({}) may be older than that now, and the finding says so. If you published it, publish {} there once more (the same link), then run `tower finding published {} --url {}`; if not, leave it: its space gets the write-up itself.",
            f.url,
            md.display(),
            f.id,
            f.url
        )
    })
}

/// The answer to a report of a bug found before (`l`, filed as `f`): its
/// words are kept, a space at work on it is told of them, and its finder is
/// told where the bug went (or that it waits in line, or that the user
/// dropped it).
fn again_in(p: &Path, w: &mut dyn World, f: &Finding, l: &Later, kept: &Kept, now: u64) -> Result<Value> {
    let from = l.report.session.as_str();
    let since = since_in(p, w, f, l, kept);
    let md = writeups_of(p).join(format!("{}.md", f.id));
    let (place, why) = if f.state == "queued" {
        let b = load_from(p);
        (place_in_line(&b, &f.id).unwrap_or(1), w.full(&b, now).unwrap_or_else(|| "its turn comes at the tower's next look".into()))
    } else {
        Default::default()
    };
    let told = match f.state.as_str() {
        "spun-out" => w.tell(from, &told_finder(f, true)),
        "queued" => w.tell(from, &told_finder_line(f, true, place, &why)),
        "dropped" => w.tell(from, &told_finder_dropped(f)),
        _ => true,
    };
    let next = match f.state.as_str() {
        "spun-out" => format!("Found before ({}): {from} is told it is in \"{}\". Nothing new opens; nothing to tell the user.", f.id, f.spun_to),
        "queued" => format!("Found before ({}), which waits in line for a space, number {place} ({why}): {from} is told, and is listed with it. Nothing new opens: don't publish it as a new one or launch it yourself; nothing to tell the user.", f.id),
        "dropped" => format!("Found before ({}), which the user took out of the line for a space: nothing opens, and {from} is told. Only the user puts it back (tower finding bump {}).", f.id, f.id),
        _ if f.state == "publishing" || now.saturating_sub(f.at) < CLAIM_MS => format!(
            "Found before ({}, filed {} s ago): its space is opening or about to, by whoever filed it first, and {from} is told where it went when it opens. Nothing new opens: don't publish it again. Only if you filed {} yourself and haven't published it: publish {} and run `tower finding published {} --url <link>`.",
            f.id,
            now.saturating_sub(f.at) / 1000,
            f.id,
            md.display(),
            f.id
        ),
        _ => format!("Found before ({}), not yet published: publish {} and run `tower finding published {} --url <link>`.", f.id, md.display(), f.id),
    };
    if !told {
        bail!("Found before ({}), but {from} couldn't be told where it went (the tower's daemon didn't take the message). {}", f.id, since["says"].as_str().unwrap_or(""));
    }
    let mut out = json!({ "filed": "again", "id": f.id, "state": f.state, "space": f.spun_to, "url": f.url,
        "title": f.report.title, "other_bug": format!("If it is another bug than {} (\"{}\"), file it again with --not-same {}.", f.id, f.report.title, f.id),
        "next": format!("{next} {}", since["says"].as_str().unwrap_or("")) });
    for k in ["kept", "writeup", "artifact_older", "told", "not_told"] {
        if !since[k].is_null() {
            out[k] = since[k].clone();
        }
    }
    Ok(out)
}

/// `tower finding add <id> --what "…" [--place <file:lines>]… [--repro "…"]
/// [--evidence "…"] [--title "…"] [--repo <folder>] [--from <who>] [--space
/// <space>] [--at "<YYYY-MM-DD HH:MM>"]`: something learned about a finding
/// since it was filed. It is kept with it, judged by nothing, and opens nothing.
fn add(a: &Args, now: u64) -> Result<Value> {
    let id = a.id.as_deref().map(str::trim).filter(|i| !i.is_empty()).context("tower finding add <id> --what \"<what was learned>\"")?;
    let text = |t: &Option<String>| t.as_deref().unwrap_or("").trim().to_string();
    if a.url.is_some() {
        bail!("tower finding add keeps no --url: put the link into --evidence (or, for its artifact, tower finding published {id} --url <link>)");
    }
    let at = match a.at.as_deref() {
        Some(t) => at_ms(t).filter(|&at| at <= now).with_context(|| format!("--at is a time that was, as \"2026-11-16 19:40\", not {t:?}"))?,
        None => now,
    };
    let (space, session, session_name) = who_adds(a.from.as_deref(), a.space.as_deref(), a.at.is_some(), crate::peers::caller(), |address| {
        let (name, space, _) = session_info(address);
        (name, space)
    });
    let repo = text(&a.repo);
    let report = Report {
        title: text(&a.title),
        what: text(&a.what),
        repo: if repo.is_empty() { repo } else { main_checkout(&repo) },
        places: a.places.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
        repro: text(&a.repro),
        evidence: text(&a.evidence),
        space,
        session,
        session_name,
    };
    add_in(&path(), &mut Live::to_tell(), id, Later { at, added: true, report, ..Default::default() }, a.dry_run)
}

/// `add`, in book `p` and world `w`.
fn add_in(p: &Path, w: &mut dyn World, id: &str, l: Later, dry_run: bool) -> Result<Value> {
    let id = id.trim().to_lowercase();
    let r = &l.report;
    if [&r.title, &r.what, &r.repro, &r.evidence].iter().all(|t| t.trim().is_empty()) && r.places.is_empty() {
        bail!("say what was learned about {id}: --what \"…\", --place <file:lines>, --repro \"…\" or --evidence \"…\"");
    }
    let none = || format!("no finding {id} (tower finding list)");
    if dry_run {
        let mut f = load_from(p).findings.into_iter().find(|f| f.id == id).with_context(none)?;
        let new = learn(&mut f, l);
        return Ok(json!({ "dry_run": true, "id": f.id, "title": f.report.title, "kept": new,
            "next": format!("{} {} (\"{}\"); nothing was changed.", if new { "Would be kept with" } else { "Every word of it stands already in" }, f.id, f.report.title) }));
    }
    let (f, kept) = update_at(p, |b| {
        let f = b.findings.iter_mut().find(|f| f.id == id)?;
        let new = learn(f, l.clone());
        Some((f.clone(), Kept { new, unwritten: write_up(p, f).err().map(|e| e.to_string()) }))
    })
    .with_context(none)?;
    saved(p, &f)?;
    let since = since_in(p, w, &f, &l, &kept);
    let mut out = json!({ "id": f.id, "title": f.report.title, "state": f.state, "space": f.spun_to, "url": f.url, "next": since["says"] });
    for k in ["kept", "writeup", "artifact_older", "told", "not_told"] {
        if !since[k].is_null() {
            out[k] = since[k].clone();
        }
    }
    Ok(out)
}

/// Who learned what is added: its space, address and name. `--from` is an
/// address, or a name with one as a finding lists them ("api (t9)"); none:
/// whoever runs the command. An address goes to another session once its own
/// is gone, so one from another day (`--at`), or given with its name or its
/// space, is taken as it is said; any other is looked up.
fn who_adds(from: Option<&str>, space: Option<&str>, past: bool, caller: Option<String>, look: impl Fn(&str) -> (String, String)) -> (String, String, String) {
    let space = space.unwrap_or("").trim().to_string();
    let given = from.map(str::trim).filter(|f| !f.is_empty());
    let from = given.map(String::from).or(caller).unwrap_or_default();
    if let Some((name, address)) = from.strip_suffix(')').and_then(|f| f.rsplit_once(" (")) {
        return (space, address.trim().to_string(), name.trim().to_string());
    }
    if from.is_empty() || (given.is_some() && (past || !space.is_empty())) {
        return (space, from, String::new());
    }
    let (name, its) = look(&from);
    (if space.is_empty() { its } else { space }, from, name)
}

/// "2026-11-16 19:40" (local time, as `when` writes it) in Unix ms.
fn at_ms(text: &str) -> Option<u64> {
    let (day, time) = text.trim().split_once([' ', 'T'])?;
    let n = |t: &str| t.parse::<i32>().ok();
    let (ymd, hm) = (day.split('-').map(n).collect::<Option<Vec<_>>>()?, time.trim().split(':').map(n).collect::<Option<Vec<_>>>()?);
    let ([y, m, d], [h, min]) = (<[i32; 3]>::try_from(ymd).ok()?, <[i32; 2]>::try_from(hm).ok()?);
    if !((1970..=9999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) && (0..24).contains(&h) && (0..60).contains(&min)) {
        return None;
    }
    // SAFETY: mktime reads the struct we own and fills it in.
    let secs = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_isdst) = (y - 1900, m - 1, d, h, min, -1);
        let secs = libc::mktime(&mut tm);
        // (The 31st of a month that has 30 days is no day.)
        if tm.tm_mday == d { secs } else { -1 }
    };
    u64::try_from(secs).ok().map(|s| s * 1000)
}

/// Files a finding the tower made itself (its Claude Code watch: no
/// session found it, in no space) in book `p`, and writes it up beside it:
/// always a new one (`Apart::all`: a report like an older one is another
/// release's), to publish (`published`). `open`: as `file_apart` takes it.
pub fn file_own(p: &Path, r: Report, now: u64, open: impl Fn(&str) -> bool) -> Result<Value> {
    let filed = update_at(p, |b| file_apart(b, r, now, open, &Apart { all: true, from: vec![] }));
    let (Filed::New(f) | Filed::Again(f)) = filed;
    let dir = writeups_of(p);
    std::fs::create_dir_all(&dir)?;
    let md = dir.join(format!("{}.md", f.id));
    crate::save::whole(&md, writeup(&f))?;
    Ok(json!({ "filed": "new", "id": f.id, "writeup": md, "title": f.report.title,
        "next": format!("Publish {} as an HTML page Artifact (its words as they are), then run `tower finding published {} --url <its link>`: that opens its space.", md.display(), f.id) }))
}

// ---- opening spaces ----

/// What opening a finding's space touches: Herdr, the sessions, the user
/// (`Live`; tests have one of their own).
pub trait World {
    /// Why no bug space may open now (None: one may), for `book` as it is.
    fn full(&self, book: &Book, now: u64) -> Option<String>;
    /// Opens its space (`tower launch`, placed after the space it was found
    /// in): `{"space": <its name>, …}`.
    fn launch(&mut self, f: &Finding) -> Result<Value>;
    /// A message to a session, queued (true: it was).
    fn tell(&mut self, session: &str, text: &str) -> bool;
    /// Whether a session is in a turn now: a note only for its information
    /// (its finding waits in line) goes only to one that is, never waking an
    /// idle one (in a ready bug space, a turn there is bug work again).
    fn working(&mut self, session: &str) -> bool;
    /// The session that works on a finding in its space `space` now, or why
    /// there is none to tell (it closed, or is ready or quiet: a line there
    /// would start bug work again).
    fn who_works(&mut self, space: &str) -> std::result::Result<String, String>;
    /// A line for the user: into the record, and said when `say`.
    fn tell_user(&mut self, f: &Finding, text: &str, say: bool);
    /// Whether Herdr's window answers now (after a space didn't open: when
    /// it doesn't, Herdr was why, and the try isn't counted against it).
    fn herdr_answers(&mut self) -> bool;
}

/// The world as it is: the tower's missions, Herdr's sessions, config.toml.
pub struct Live {
    spaces: crate::spaces::Spaces,
    sessions: Option<usize>,
    /// Each bug space's live Claude processes (None: Herdr didn't answer).
    procs: Option<BTreeMap<String, usize>>,
    limits: Limits,
    memory: Option<Memory>,
    herdr_down: bool,
}

impl Live {
    /// The world as it is now, Herdr's window asked (`herdr-app ls`, what
    /// makes a space: `hc ls` can answer while it is hung or gone): before a
    /// space opens. A window that doesn't answer opens nothing, and nothing
    /// is tried.
    pub fn now() -> Live {
        let mut w = Live::seen(None);
        w.herdr_down = crate::spaces::windows_open().is_none();
        w
    }

    /// The world for telling a session something: the tower's missions alone.
    /// Whether a space may open isn't asked of it.
    fn to_tell() -> Live {
        Live { spaces: crate::spaces::load(), sessions: None, procs: None, limits: Limits::now(), memory: None, herdr_down: false }
    }

    /// The world as the tower's files, Herdr's terminals (`hc ls`) and macOS
    /// say, Herdr's window not asked (for showing the line: the daemon's look
    /// already asked it). `listed`: the live sessions, when known.
    pub fn seen(listed: Option<usize>) -> Live {
        let limits = Limits::now();
        let list = crate::hc::list_on(None).ok();
        let sessions = if limits.sessions > 0 { listed.or_else(|| list.as_deref().map(sessions_in)) } else { None };
        let procs = list.as_deref().map(|l| procs_in(l, &bug_spaces(&load_from(&path())), &reviewers()));
        // Read only when something waits on it (a sysctl).
        let memory = if limits.memory.on() { Memory::now() } else { None };
        Live { spaces: crate::spaces::load(), sessions, procs, limits, memory, herdr_down: false }
    }

    pub fn room(&self, book: &Book, now: u64) -> Room {
        let procs = |f: &Finding| self.procs.as_ref().and_then(|p| p.get(&f.spun_to).copied()).unwrap_or(0);
        let open = |f: &Finding| crate::missions::of(&self.spaces, &f.spun_to).is_some_and(|(_, m)| m.state == crate::missions::State::Open);
        let holds = |f: &Finding| {
            let n = procs(f);
            bug_space_holds(&self.spaces, f, n, now).then(|| (n, open(f) || n == 0))
        };
        let mut r = room_in(book, &holds, self.sessions, self.limits, now);
        (r.memory, r.herdr_down, r.unlisted) = (self.memory, self.herdr_down, self.procs.is_none());
        r.disk = crate::disk::hold();
        r
    }
}

/// The spaces findings were spun out to (any state but closed: the
/// missions say which hold their place).
pub fn bug_spaces(book: &Book) -> Vec<String> {
    let mut out: Vec<String> = book.findings.iter().filter(|f| f.state == "spun-out" && !f.spun_to.trim().is_empty()).map(|f| f.spun_to.clone()).collect();
    out.sort();
    out.dedup();
    out
}

/// Bug work as it stands now, for the daemon's look: the bug spaces and
/// the room (None in tests: they never read the user's files).
pub struct BugNow {
    pub spaces: Vec<String>,
    pub room: Room,
}

pub fn bug_now() -> Option<BugNow> {
    if cfg!(test) {
        return None;
    }
    let b = load_from(&path());
    let room = Live::seen(None).room(&b, history::now_ms());
    Some(BugNow { spaces: bug_spaces(&b), room })
}

/// Whether `space` is a bug space (a finding was spun out to it).
pub fn is_bug_space(book: &Book, space: &str) -> bool {
    book.findings.iter().any(|f| f.state == "spun-out" && f.spun_to.trim().eq_ignore_ascii_case(space.trim()))
}

/// The reviewers the reviews book has under way: their space and address.
fn reviewers() -> Vec<(String, String)> {
    crate::reviews::Book::load_from(&crate::reviews::path())
        .active()
        .filter(|r| !r.reviewer.is_empty())
        .map(|r| (r.space.clone(), r.reviewer.clone()))
        .collect()
}

/// Why one more Claude process for `space` must wait now, when it is a bug
/// space (None: it isn't one, or it may start): the bug spaces' towers,
/// reviewers and extra sessions ask this before they start. The disk isn't
/// in it: who asks here has asked for that (`crate::disk`), and a start of
/// the user's own opens in spite of it.
pub fn hold_for_space(space: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let b = load_from(&path());
    if !is_bug_space(&b, space) {
        return None;
    }
    let world = Live::seen(None);
    Room { disk: None, ..world.room(&b, history::now_ms()) }.hold_for(space)
}

/// The session at work in the bug space `space`, by the tower's missions
/// (`s`) and Herdr's terminals (`list`): one in a turn first, then the one
/// that had the most of them; never its tower or a reviewer. Or why there is
/// none to tell.
fn works_in(s: &crate::spaces::Spaces, list: Option<&[crate::hc::Row]>, reviewers: &[(String, String)], space: &str) -> std::result::Result<String, String> {
    use crate::missions::State;
    // (One the missions don't have yet has just opened: `bug_space_holds`.)
    if let Some((_, m)) = crate::missions::of(s, space) {
        if m.state == State::Closed || m.closed_ms.is_some() || m.closing_ms.is_some() || m.archived_ms.is_some() {
            return Err(format!("its space \"{space}\" has closed, so nobody works on it there any more. If the bug is still there, report it (tower finding report): that files it new and opens a space"));
        }
        if m.state != State::Open {
            return Err(format!("its space \"{space}\" is {}, and a line there would start bug work again", m.state.word()));
        }
    }
    let list = list.ok_or("Herdr's terminals couldn't be listed, so who works on it isn't known")?;
    list.iter()
        .filter(|t| t.live && matches!(t.agent.as_str(), "claude-code" | "codex") && t.space().is_some_and(|w| w.eq_ignore_ascii_case(space.trim())))
        .filter(|t| !t.name.as_deref().is_some_and(crate::brain::is_brain_name) && !reviewers.iter().any(|(_, r)| *r == t.address))
        .max_by_key(|t| (t.status() == crate::hc::SessionStatus::Working, t.turn))
        .map(|t| t.address.clone())
        .ok_or_else(|| format!("no session runs in its space \"{space}\""))
}

/// The live Claude Code and Codex sessions among `hc ls`'s terminals.
fn sessions_in(list: &[crate::hc::Row]) -> usize {
    list.iter().filter(|t| t.live && matches!(t.agent.as_str(), "claude-code" | "codex")).count()
}

impl World for Live {
    fn full(&self, book: &Book, now: u64) -> Option<String> {
        self.room(book, now).full()
    }

    fn launch(&mut self, f: &Finding) -> Result<Value> {
        let (goal, done_when) = goal_of(f);
        let repos: Vec<String> = if f.report.repo.is_empty() { vec![] } else { vec![f.report.repo.clone()] };
        let taken = crate::launch::world_now().map(|w| w.spaces.into_iter().chain(w.open).collect::<Vec<_>>()).unwrap_or_default();
        let name = space_for(f, &taken);
        let ask = crate::launch::Ask { name: Some(&name), title: Some(&goal), done_when: Some(&done_when), repos: &repos, ..Default::default() };
        let r = crate::launch::launch(&ticket(f), &ask, false)?;
        let space = r["space"].as_str().unwrap_or("").to_string();
        let opened = r["sessions"].as_array().is_some_and(|a| a.iter().any(|s| s["error"].is_null()));
        if space.is_empty() || !opened {
            // The launch took back what it made (`launch::open`): no space,
            // worktree or request is left with no session in it.
            let stays: Vec<String> = r["taken_back"]["worktrees"].as_array().into_iter().flatten().filter_map(|w| Some(format!("{} ({})", w["path"].as_str()?, w["kept"].as_str()?))).collect();
            let kept = match stays.is_empty() {
                false => format!("; its worktree stays: {}", stays.join(", ")),
                true if r["kept"] == false => "; nothing was kept".into(),
                true => String::new(),
            };
            bail!("its session didn't open ({}){kept}", first_error(&r));
        }
        // As a fork of the space it was found in would be: right after it, linked to it.
        let placed = place_after(&f.report.space, &space);
        let session = r["sessions"].as_array().into_iter().flatten().filter(|s| s["error"].is_null()).find_map(|s| s["address"].as_str());
        Ok(json!({ "space": space, "session": session, "placed": placed, "launch": r }))
    }

    fn tell(&mut self, session: &str, text: &str) -> bool {
        queue_to(session, text).is_ok()
    }

    /// (None is told: the queue gives a session the tower's line only after its
    /// turn, and that is a turn more. The record has it.)
    fn working(&mut self, _session: &str) -> bool {
        false
    }

    fn herdr_answers(&mut self) -> bool {
        crate::spaces::windows_open().is_some()
    }

    fn who_works(&mut self, space: &str) -> std::result::Result<String, String> {
        works_in(&self.spaces, crate::hc::list_on(None).ok().as_deref(), &reviewers(), space)
    }

    fn tell_user(&mut self, f: &Finding, text: &str, said: bool) {
        // Said, unless where it was found is muted (what happens there isn't said).
        if said && !crate::spaces::muted_in(&crate::spaces::load(), &f.report.space) {
            say(text);
        }
        history::append(history::Entry { kind: "finding".into(), space: Some(f.report.space.clone()), session: Some(f.report.session.clone()), text: text.into(), record: true, ..Default::default() });
    }
}

/// Where the write-ups of the findings in book `p` are kept.
fn writeups_of(p: &Path) -> PathBuf {
    p.parent().unwrap_or(Path::new(".")).join("findings")
}

/// `tower finding published <id> --url <link>`: its space opens, the finder and the user are told.
pub fn published(id: &str, url: &str) -> Result<Value> {
    published_in(&path(), &mut Live::now(), id, url, history::now_ms())
}

/// `published`, in book `p` and world `w`: its space opens, or (the bug
/// spaces full) it waits in line and its finder is told to carry on.
pub fn published_in(p: &Path, w: &mut dyn World, id: &str, url: &str, now: u64) -> Result<Value> {
    if !url.starts_with("https://") {
        bail!("--url is the artifact's link (https://claude.ai/…), not {url:?}");
    }
    let (claim, anew) = update_at(p, |b| {
        let older = |b: &Book| b.findings.iter().any(|f| f.id == id && f.artifact_older);
        let was = older(b);
        let claim = claim_or_queue(b, id, url, now, &|b| w.full(b, now));
        (claim, was && !older(b))
    });
    let f = match claim.with_context(|| format!("no finding {id} (tower finding list)"))? {
        // Its page has what was learned since: nothing opens for that, and nobody is told.
        Claim::Done(f) | Claim::Opening(f) | Claim::Dropped(f) | Claim::Queued { f, now: false, .. } if anew => {
            return Ok(json!({ "id": f.id, "state": f.state, "space": f.spun_to, "url": f.url, "artifact_older": false,
                "next": format!("The artifact of {} ({}) counts as up to date with its write-up again. Nothing opens for that, and nothing more to do.", f.id, f.url) }));
        }
        Claim::Go(f) => f,
        Claim::Done(f) => return Ok(json!({ "id": f.id, "space": f.spun_to, "url": f.url, "next": format!("Already spun out to \"{}\" ({}): nothing more to do.", f.spun_to, f.url) })),
        Claim::Opening(f) => return Ok(json!({ "id": f.id, "url": f.url, "next": format!("Its space is opening already ({}): nothing more to do.", f.url) })),
        Claim::Dropped(f) => {
            return Ok(json!({ "id": f.id, "state": f.state, "url": f.url,
                "next": format!("{} was taken out of the line by the user: no space opens for it. Only the user puts it back (tower finding bump {}).", f.id, f.id) }));
        }
        Claim::Queued { f, place, why, now: joined } => {
            let told = if joined {
                let told = w.working(&f.report.session) && w.tell(&f.report.session, &told_finder_line(&f, false, place, &why));
                w.tell_user(&f, &told_user_line(&f, place, &why), false);
                told
            } else {
                false
            };
            return Ok(json!({ "id": f.id, "state": f.state, "queued": true, "place": place, "why": why, "url": f.url, "finder_told": told, "artifact_older": f.artifact_older,
                "next": format!(
                    "Waiting in line for a space, number {place} ({why}). Its space opens by itself when there is room, with the same goal, worktree and write-up{}. {}, and say nothing about it.",
                    match (joined, told) {
                        (true, true) => ", and the session that found it was told to carry on",
                        (true, false) => "; the session that found it isn't told, so it isn't woken for this (the record has it)",
                        (false, _) => "",
                    },
                    first_older(&f, p).unwrap_or_else(|| "Don't publish it again or launch it yourself".into())
                ) }));
        }
    };
    match open_claimed(p, w, &f, now) {
        Ok(v) => Ok(v),
        // Its space didn't open (and left nothing behind): it waits in line
        // with why, as if it had been full, and opens when there is room.
        Err(e) => {
            let error = format!("{e:#}");
            let counted = w.herdr_answers();
            let Some((f, place)) = update_at(p, |b| {
                back_in_line(b, id, &error, counted);
                let f = b.findings.iter().find(|f| f.id == id && f.state == "queued")?.clone();
                Some((f, place_in_line(b, id).unwrap_or(1)))
            }) else {
                return Err(e);
            };
            let why = format!("its space didn't open: {}", clip(&error, 160));
            let told = w.working(&f.report.session) && w.tell(&f.report.session, &told_finder_line(&f, false, place, &why));
            w.tell_user(&f, &told_user_line(&f, place, &why), false);
            Ok(json!({ "id": f.id, "state": f.state, "queued": true, "place": place, "why": why, "error": error, "url": f.url, "finder_told": told,
                "next": format!(
                    "Its space didn't open ({}), so it waits in line, number {place}: it opens by itself when there is room{}. Don't publish it again or launch it yourself, and say nothing about it.",
                    clip(&error, 160),
                    if told { ", and the session that found it was told to carry on" } else { "; the session that found it isn't told, so it isn't woken for this (the record has it)" }
                ) }))
        }
    }
}

/// What whoever published a finding for the first time does when words came
/// in after it was filed: its page may be from before them.
fn first_older(f: &Finding, p: &Path) -> Option<String> {
    f.artifact_older.then(|| {
        format!(
            "Words came in after it was filed (\"Learned since\" in {}): publish that file there once more if your page doesn't have them, then run `tower finding published {} --url {}` again, which says it does; don't launch it yourself",
            writeups_of(p).join(format!("{}.md", f.id)).display(),
            f.id,
            f.url
        )
    })
}

/// The first error among a launch receipt's sessions.
fn first_error(r: &Value) -> String {
    r["sessions"].as_array().into_iter().flatten().find_map(|s| s["error"].as_str()).unwrap_or("no session was started").to_string()
}

/// `text`, at most `n` characters.
fn clip(text: &str, n: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= n { t.to_string() } else { format!("{}…", t.chars().take(n).collect::<String>()) }
}

/// Opens the space of the first finding in line, when there is room
/// (`tower finding next`, and the daemon after each look that leaves room):
/// as `published` would have, its session given the write-up and the link.
/// None: nothing waits, or there is no room.
pub fn open_next() -> Result<Option<Value>> {
    open_next_in(&path(), &mut Live::now(), history::now_ms())
}

/// `open_next`, in book `p` and world `w`. A space that doesn't open puts
/// its finding back in line, last, with why.
pub fn open_next_in(p: &Path, w: &mut dyn World, now: u64) -> Result<Option<Value>> {
    let Some(f) = update_at(p, |b| take_next(b, now, &|b| w.full(b, now))) else { return Ok(None) };
    match open_claimed(p, w, &f, now) {
        Ok(v) => Ok(Some(v)),
        Err(e) => {
            let counted = w.herdr_answers();
            update_at(p, |b| back_in_line(b, &f.id, &format!("{e:#}"), counted));
            Err(e.context(format!("{}'s space didn't open: back in line, last", f.id)))
        }
    }
}

/// Whether a finding waits in line and its space may open now (the
/// daemon's look, before `open_next`).
pub fn due() -> bool {
    let b = load_from(&path());
    line(&b).iter().any(|f| f.open_tries < MAX_TRIES) && Live::now().full(&b, history::now_ms()).is_none()
}

/// Opens a claimed finding's space and tells its finders and the user.
fn open_claimed(p: &Path, w: &mut dyn World, asked: &Finding, now: u64) -> Result<Value> {
    let id = asked.id.as_str();
    let r = w.launch(asked)?;
    let space = r["space"].as_str().unwrap_or("").to_string();
    let f = update_at(p, |b| {
        let f = b.findings.iter_mut().find(|f| f.id == id)?;
        (f.state, f.spun_to, f.opened_at, f.open_error, f.open_tries) = ("spun-out".into(), space.clone(), now, String::new(), 0);
        // Learned while its space opened: its session was asked without it.
        for l in f.later.iter_mut().filter(|l| !asked.later.iter().any(|a| a.is(l))) {
            l.untold = true;
        }
        // The write-up kept with the link, for whoever reads it from the folder.
        let _ = write_up(p, f);
        Some(f.clone())
    })
    .context("the finding went while its space opened")?;
    if f.later.iter().any(|l| l.untold)
        && let Some(session) = r["session"].as_str()
    {
        // (Not taken: it stays to be told.)
        let _ = tell_space(p, w, id, Some(session));
    }
    // (The tower's own findings have no session to tell.)
    let told = !f.report.session.is_empty() && w.tell(&f.report.session, &told_finder(&f, false));
    // Whoever found it again before it opened: where it went.
    for addr in again_addresses(&f) {
        let _ = w.tell(&addr, &told_finder(&f, true));
    }
    w.tell_user(&f, &told_user(&f), true);
    let mut out = json!({ "id": f.id, "space": space, "spun_from": f.report.space, "url": f.url, "finder_told": told });
    for k in ["placed", "launch"] {
        if !r[k].is_null() {
            out[k] = r[k].clone();
        }
    }
    if let Some(older) = first_older(&f, p) {
        out["artifact"] = json!(format!("{older}."));
    }
    if f.queued_at > 0 {
        out["waited_ms"] = json!(now.saturating_sub(f.queued_at));
    }
    Ok(out)
}

/// The line as `tower missions`, the state (the panel, the phone) and
/// `tower finding queue` carry it: the room, and each finding waiting,
/// with its number.
pub fn line_view(book: &Book, room: &Room, p: &Path) -> Value {
    let dir = writeups_of(p);
    let queued: Vec<Value> = line(book)
        .iter()
        .enumerate()
        .map(|(i, f)| {
            json!({
                "place": i + 1,
                "id": f.id,
                "title": f.report.title,
                "repo": f.report.repo,
                "places": f.report.places,
                "space": f.report.space,
                "session": f.report.session,
                "session_name": f.report.session_name,
                "url": f.url,
                "writeup": dir.join(format!("{}.md", f.id)),
                "queued_at": if f.queued_at > 0 { f.queued_at } else { f.at },
                "again": f.again.len(),
                "follows": f.follows,
                "error": f.open_error,
                "tries": f.open_tries,
                // Its turn is skipped until the user bumps it (`MAX_TRIES`).
                "stuck": f.open_tries >= MAX_TRIES,
            })
        })
        .collect();
    let m = room.memory;
    json!({
        "cap": room.limits.spaces,
        // Claude processes for bug work: counted (each bug space at least 3), of at most, and running now.
        "session_cap": room.limits.bug_sessions,
        "sessions": room.bug_sessions(),
        "processes": room.bug_processes(),
        "per_space": room.procs,
        // Live sessions on this whole Mac (a cap of its own, off by default).
        "mac_session_cap": room.limits.sessions,
        "mac_sessions": room.sessions,
        "at_work": room.taken(),
        "spaces": room.at_work,
        // Holding their place only because something of theirs still runs (ready or quiet).
        "still_running": room.still_running,
        "unlisted": room.unlisted,
        "full": room.full(),
        // What macOS says about memory, and from when on bug work waits for it.
        "memory": {
            "guard": room.limits.memory.pressure.word(),
            "min_free_percent": room.limits.memory.min_free_percent,
            "max_swap_gb": room.limits.memory.max_swap_gb,
            "pressure": m.map(|m| m.pressure.word()),
            "free_percent": m.and_then(|m| m.free_percent),
            "free_gb": m.and_then(|m| m.free_gb()).map(|g| (g * 10.0).round() / 10.0),
            "swap_used_gb": m.map(|m| (m.swap_used_gb() * 10.0).round() / 10.0),
            "tight": room.tight(),
        },
        // Why the disk has no room for more bug work (null: it has).
        "disk": room.disk,
        "herdr_down": room.herdr_down,
        // Paused by the user: nothing opens by itself until they play it.
        // `room_full`: what holds it besides (after Play), as `full` says it.
        "paused": book.paused,
        "paused_at": book.paused_at,
        "room_full": room.room_full(),
        "queued": queued,
    })
}

/// `line_view` as things are now (None in tests: they never read the user's files).
pub fn line_now() -> Option<Value> {
    if cfg!(test) {
        return None;
    }
    let b = load_from(&path());
    let room = Live::seen(None).room(&b, history::now_ms());
    Some(line_view(&b, &room, &path()))
}

/// What `tower finding cap` may set: each None is left as it is.
#[derive(Debug, Clone, Default)]
pub struct CapSet<'a> {
    pub spaces: Option<&'a str>,
    pub bug_sessions: Option<u64>,
    pub sessions: Option<u64>,
    pub memory: Option<&'a str>,
    pub free_percent: Option<u64>,
    pub swap_gb: Option<u64>,
}

/// `tower finding cap [<n>] [--bug-sessions <n>] [--sessions <n>] [--memory
/// warning|critical|off] [--free-percent <n>] [--swap-gb <n>]`: the caps,
/// set when given.
fn cap_cmd(set: CapSet) -> Result<Value> {
    let spaces = set.spaces.map(|n| n.trim().parse::<u64>().with_context(|| format!("tower finding cap <bug spaces at once, 0: no cap>, not {n:?}"))).transpose()?;
    let memory = match set.memory.map(|m| m.trim().to_ascii_lowercase()) {
        Some(m) if !matches!(m.as_str(), "warning" | "critical" | "off") => bail!("--memory warning|critical|off, not {m:?}"),
        m => m,
    };
    if set.free_percent.is_some_and(|p| p > 100) {
        bail!("--free-percent 0-100 (0: no floor)");
    }
    let ints = [
        ("max_open_spaces", spaces),
        ("max_bug_sessions", set.bug_sessions),
        ("max_open_sessions", set.sessions),
        ("min_free_percent", set.free_percent),
        ("max_swap_gb", set.swap_gb),
    ];
    if ints.iter().any(|(_, v)| v.is_some()) || memory.is_some() {
        config::Config::write_default_if_missing()?;
        let path = config::config_file();
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        for (key, v) in ints {
            if let Some(n) = v {
                text = config::with_table_key(&text, "findings", key, &n.to_string());
            }
        }
        if let Some(m) = &memory {
            text = config::with_table_key(&text, "findings", "memory", &format!("\"{m}\""));
        }
        if let Err(e) = config::Config::from_text(&text) {
            bail!("config.toml wouldn't read after that change, so it is left as it is: {e}");
        }
        crate::save::whole(&path, text)?;
    }
    let c = config::Config::load()?.findings;
    let b = load_from(&path());
    let room = Live::seen(None).room(&b, history::now_ms());
    let spaces_line = if c.max_open_spaces == 0 { "no cap on bug spaces".to_string() } else { format!("at most {} bug spaces at once", c.max_open_spaces) };
    let bug_line = match c.max_bug_sessions {
        0 => "no cap on bug work's Claude processes".to_string(),
        n => format!("at most {n} Claude processes for bug work (each bug space counts at least {SPACE_FOOTPRINT}: its session, tower and reviewer)"),
    };
    let sessions_line = if c.max_open_sessions == 0 { "no cap on all sessions".to_string() } else { format!("none opens while {} or more sessions are live (the towers' included)", c.max_open_sessions) };
    let memory_line = memory_line(room.limits);
    let now_line = room.memory.map(|m| format!(" macOS reports {}.", m.said())).unwrap_or_default();
    Ok(json!({ "max_open_spaces": c.max_open_spaces, "max_bug_sessions": c.max_bug_sessions, "max_open_sessions": c.max_open_sessions,
        "memory": room.limits.memory.pressure.word(), "min_free_percent": c.min_free_percent, "max_swap_gb": c.max_swap_gb,
        "at_work": room.taken(), "bug_sessions": room.bug_sessions(), "queued": line(&b).len(),
        "next": format!("{spaces_line}; {bug_line}; {sessions_line}; {memory_line}. {} at work now, counting {} Claude processes; {} waiting.{now_line}",
            room.taken(), room.bug_sessions(), line(&b).len()) }))
}

/// When bug work waits for memory, in words.
pub fn memory_line(l: Limits) -> String {
    let t = l.memory;
    let mut parts = vec![];
    match t.pressure {
        Guard::Off => {}
        g => parts.push(format!("macOS reports memory pressure {} or worse", g.word())),
    }
    if t.min_free_percent > 0 {
        parts.push(format!("under {}% of the RAM is free", t.min_free_percent));
    }
    if t.max_swap_gb > 0 {
        parts.push(format!("{} GB of swap or more is in use while under {}% is free", t.max_swap_gb, t.min_free_percent * 2));
    }
    match parts.len() {
        0 => "memory not watched".to_string(),
        _ => format!("nothing new starts for bug work while {}", parts.join(", or ")),
    }
}

/// `tower finding queue`, as a person reads it.
fn print_line(v: &Value) {
    let cap = v["cap"].as_u64().unwrap_or(0);
    let at_work = v["at_work"].as_u64().unwrap_or(0);
    let q = v["queued"].as_array().cloned().unwrap_or_default();
    println!(
        "Bug spaces at work: {at_work}{}. {} waiting for a space{}.",
        if cap == 0 { ", no cap".to_string() } else { format!(" of at most {cap}") },
        q.len(),
        v["full"].as_str().map(|w| format!(" ({w})")).unwrap_or_default()
    );
    let now = history::now_ms();
    for f in &q {
        let mins = now.saturating_sub(f["queued_at"].as_u64().unwrap_or(now)) / 60_000;
        println!(
            "  {}. {:<5} {}\n       from {} ({}), {}; waiting {mins} min{}; {}",
            f["place"],
            f["id"].as_str().unwrap_or(""),
            f["title"].as_str().unwrap_or(""),
            f["space"].as_str().unwrap_or(""),
            f["session_name"].as_str().filter(|n| !n.is_empty()).or(f["session"].as_str()).unwrap_or(""),
            tilde(f["repo"].as_str().unwrap_or("")),
            match f["again"].as_u64().unwrap_or(0) {
                0 => String::new(),
                n => format!("; found again {n}×"),
            },
            f["url"].as_str().unwrap_or("")
        );
        if let Some(e) = f["error"].as_str().filter(|e| !e.is_empty()) {
            println!("       last try: {e}");
        }
        if f["stuck"] == true {
            println!("       its space didn't open {} times: skipped until `tower finding bump {}`", f["tries"], f["id"].as_str().unwrap_or(""));
        }
    }
}

pub fn cmd(a: Args) -> Result<()> {
    let now = history::now_ms();
    let v = match a.action.as_str() {
        // (Only `add` takes these: anywhere else they would be dropped unsaid.)
        other if other != "add" && (a.space.is_some() || a.at.is_some()) => bail!("--space and --at are for tower finding add, not {other}"),
        "report" => report(&a, now)?,
        "add" => add(&a, now)?,
        "published" => published(a.id.as_deref().context("tower finding published <id> --url <link>")?, a.url.as_deref().unwrap_or(""))?,
        "list" => json!(load_from(&path()).findings),
        // Each bug space, and whether the tower closes it now its fix is merged (`crate::merged`).
        "merged" => return crate::merged::cmd(a.json),
        "show" => {
            let id = a.id.as_deref().context("tower finding show <id>")?;
            let b = load_from(&path());
            let f = b.findings.iter().find(|f| f.id == id).with_context(|| format!("no finding {id}"))?;
            json!({ "finding": f, "writeup": writeup(f), "place": place_in_line(&b, id) })
        }
        "queue" | "line" => {
            let b = load_from(&path());
            let room = Live::now().room(&b, now);
            let v = line_view(&b, &room, &path());
            if !a.json && std::io::stdout().is_terminal() {
                print_line(&v);
                return Ok(());
            }
            v
        }
        "next" => match open_next()? {
            Some(v) => v,
            None => {
                let b = load_from(&path());
                let why = Live::now().full(&b, now);
                json!({ "opened": null, "next": match (line(&b).len(), why) {
                    (0, _) => "Nothing waits for a space.".to_string(),
                    (n, _) if b.paused => format!("{n} waiting, and the bug queue is paused: tower finding play opens them again."),
                    (n, Some(why)) => format!("{n} waiting, and no room ({why})."),
                    (n, None) => format!("{n} waiting, but none was taken: try again."),
                } })
            }
        },
        "bump" => {
            let id = a.id.as_deref().context("tower finding bump <id>")?;
            let f = update_at(&path(), |b| bump(b, id))?;
            json!({ "id": f.id, "place": 1, "next": format!("{} is first in line for a space now (\"{}\").", f.id, f.report.title) })
        }
        "drop" => {
            let id = a.id.as_deref().context("tower finding drop <id>")?;
            let f = update_at(&path(), |b| drop_from_line(b, id, now))?;
            json!({ "id": f.id, "state": f.state, "next": format!("{} is out of the line: no space opens for it (\"{}\"). tower finding bump {} puts it back.", f.id, f.report.title, f.id) })
        }
        // The user's: no bug space opens by itself while it is paused.
        "pause" | "play" | "resume" => {
            let on = a.action == "pause";
            let changed = update_at(&path(), |b| set_paused(b, on, now));
            let b = load_from(&path());
            let n = line(&b).len();
            let waiting = match n {
                0 => "nothing waits".to_string(),
                n => format!("{n} waiting"),
            };
            let still = if on { None } else { Live::now().room(&b, now).room_full() };
            json!({ "paused": on, "changed": changed, "waiting": n, "room_full": still, "next": match (on, changed, still) {
                (true, true, _) => format!("The bug queue is paused ({waiting}): no bug space opens by itself until tower finding play. Bug spaces at work go on."),
                (true, false, _) => format!("The bug queue was paused already ({waiting})."),
                (false, _, Some(why)) => format!("The bug queue plays{} ({waiting}), but none opens yet: {why}.", if changed { " again" } else { " already" }),
                (false, _, None) => format!("The bug queue plays{} ({waiting}): the first opens at the tower's next look.", if changed { " again" } else { " already" }),
            } })
        }
        "cap" => cap_cmd(CapSet {
            spaces: a.id.as_deref(),
            bug_sessions: a.bug_sessions,
            sessions: a.sessions,
            memory: a.memory.as_deref(),
            free_percent: a.free_percent,
            swap_gb: a.swap_gb,
        })?,
        other => bail!("tower finding report|add|published|list|show|merged|queue|next|bump|drop|pause|play|cap, not {other:?}"),
    };
    // The line moved: the daemon looks again, so the state (the panel, the phone) has it now.
    if matches!(a.action.as_str(), "bump" | "drop" | "cap" | "pause" | "play" | "resume") && crate::protocol::is_running() {
        let _ = crate::protocol::send(&crate::protocol::Request::Missions);
    }
    if a.json || !std::io::stdout().is_terminal() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if let Some(next) = v["next"].as_str() {
        println!("{next}");
    } else if a.action == "published" || a.action == "next" {
        println!("Spun out to \"{}\": the session that found it and the user are told.", v["space"].as_str().unwrap_or(""));
    } else {
        println!("{}", serde_json::to_string_pretty(&v)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(title: &str, what: &str, repo: &str, places: &[&str]) -> Report {
        Report { title: title.into(), what: what.into(), repo: repo.into(), places: places.iter().map(|p| p.to_string()).collect(), space: "kb-refresh".into(), session: "t9".into(), ..Default::default() }
    }

    const KB_GOAL: &str = "Update KB for EYZFlow and EYZ MediaRoom; prepare io; herdr sandbox sessions; KB English, model translates";
    const KB_DONE: &str = "The knowledge base answers in English for both products, and its index is rebuilt";

    #[test]
    fn a_bug_off_the_goal_is_off_and_one_in_it_is_on() {
        // kb-refresh's session finds the mediaroom upload timing out: nothing to do with the KB.
        let upload = rep("Video upload times out after 30 s on large files", "The S3 multipart upload in the uploader retries forever when a part fails.", "/w/eyz-mediaroom-serverless", &["src/upload/multipart.ts:88-120"]);
        let j = judge(KB_GOAL, KB_DONE, &upload);
        assert!(j.off && j.known, "{j:?}");
        // A stale entry in the KB index it is rebuilding: its own work.
        let index = rep("KB index keeps stale entries after a rebuild", "Old knowledge base documents stay in the index.", "/w/eyz-kb", &["src/kb/index.ts:40"]);
        let j = judge(KB_GOAL, KB_DONE, &index);
        assert!(!j.off && j.known, "{j:?}");
        // Its places alone can say so: a file in the kb folder, its title about translation.
        let tr = rep("Translations come back empty for German questions", "", "/w/eyz-kb", &["src/kb/translate.ts:12"]);
        assert!(!judge(KB_GOAL, KB_DONE, &tr).off, "{:?}", judge(KB_GOAL, KB_DONE, &tr));
        // One plain word in common isn't enough ("update").
        let dep = rep("Dependabot update breaks the Android build", "Gradle plugin bump fails the CI build of the app.", "/w/eyz-android", &["app/build.gradle:3"]);
        let j = judge(KB_GOAL, KB_DONE, &dep);
        assert!(j.off, "{j:?}");
        // No goal (a standing space): the tower's call.
        let j = judge("", "", &upload);
        assert!(!j.known && !j.off);
    }

    /// 2026-11-28: a nightly smoke check was fixed for its first cause and
    /// its finding's space closed; a session then found a new cause of the
    /// same symptom, and it was filed "again" into the closed space, where
    /// nobody would work on it.
    #[test]
    fn a_bug_found_again_after_its_space_closed_opens_a_new_finding_that_follows_it() {
        use crate::missions::{Mission, State};
        let places = [".github/workflows/nightly.yml:40-60"];
        let mut b = Book { next: 1, ..Default::default() };
        let first = rep("The nightly's Dev smoke fails every night: its public upload link expired", "The nightly's Dev smoke step uploads a fixture and reads it back through a public link, which has expired.", "/w/media-api", &places);
        let Filed::New(f2) = file(&mut b, first, 1) else { panic!("new") };
        let Some(Claim::Go(_)) = claim(&mut b, &f2.id, "https://claude.ai/artifact/f2", 2) else { panic!("go") };
        (b.findings[0].state, b.findings[0].spun_to) = ("spun-out".into(), "bug-nightly-smoke".into());
        let mut again = rep("The nightly's Dev smoke fails every night: its default workflow times out", "The nightly's Dev smoke step fails again: the default workflow it starts times out.", "/w/media-api", &places);
        (again.space, again.session, again.session_name) = ("inbox".into(), "t41".into(), "mail".into());
        assert!(same_bug(&f2.report, &again), "the same symptom: a match");
        // The spaces as the tower's missions have them.
        let mut s = crate::spaces::Spaces::default();
        s.missions.insert("bug-nightly-smoke".into(), Mission::born(1));
        s.missions.insert("inbox".into(), Mission::born(1));
        // While its space is open, the same bug is the finding there is: nothing new opens.
        let mut open_book = b.clone();
        assert!(matches!(file_with(&mut open_book, again.clone(), 3, |sp| space_open(&s, sp)), Filed::Again(ref f) if f.id == "f2"));
        // Its space closes (fixed for its first cause, or resolved).
        let m = s.missions.get_mut("bug-nightly-smoke").unwrap();
        (m.state, m.closed_ms) = (State::Closed, Some(4));
        assert!(!space_open(&s, "bug-nightly-smoke") && space_open(&s, "inbox"));
        assert!(!space_open(&s, "never-made"), "a space the tower doesn't know is gone");
        // Reported again: a new finding, following the old one.
        let Filed::New(f) = file_with(&mut b, again.clone(), 5, |sp| space_open(&s, sp)) else { panic!("its space closed: a new finding") };
        assert_eq!((f.id.as_str(), f.follows.as_str(), f.follows_space.as_str(), f.follows_url.as_str()), ("f3", "f2", "bug-nightly-smoke", "https://claude.ai/artifact/f2"));
        assert!(b.findings[0].again.is_empty(), "not filed into the closed one");
        let w = writeup(&f);
        assert!(w.contains("## Found before") && w.contains("found before as f2 and spun out to the space \"bug-nightly-smoke\" (https://claude.ai/artifact/f2), which has closed since"), "{w}");
        // Spun out: the finder and the user are told it follows f2.
        b.findings[1].state = "publishing".into();
        let mut out = f.clone();
        (out.state, out.spun_to, out.url) = ("spun-out".into(), "inbox › bug-nightly-smoke".into(), "https://claude.ai/artifact/f3".into());
        assert!(told_user(&out).ends_with("It was found before as f2, whose space \"bug-nightly-smoke\" has closed since."), "{}", told_user(&out));
        assert!(told_finder(&out, false).contains("was found before (f2), but its space \"bug-nightly-smoke\" has closed since: the tower spun it out to the space \"inbox › bug-nightly-smoke\""), "{}", told_finder(&out, false));
        // Its new space open, the next report of it is that one, not a third.
        b.findings[1] = out.clone();
        s.missions.insert(out.spun_to.clone(), Mission::born(6));
        let mut third = again;
        (third.space, third.session, third.session_name) = ("sandbox".into(), "t40".into(), "api".into());
        assert!(matches!(file_with(&mut b, third, 7, |sp| space_open(&s, sp)), Filed::Again(ref f) if f.id == "f3"));
        assert_eq!(b.findings.len(), 2);
    }

    #[test]
    fn the_same_bug_is_one_finding_whoever_finds_it() {
        let mut b = Book::default();
        let first = rep("Video upload times out after 30 s on large files", "The multipart upload retries forever when a part fails.", "/w/eyz-mediaroom-serverless", &["src/upload/multipart.ts:88-120"]);
        let Filed::New(f1) = file(&mut b, first, 1) else { panic!("new") };
        // The same session reports it again, in other words: the same one.
        let again = rep("Large file upload hangs (timeout)", "multipart upload never gives up when a part fails", "/w/eyz-mediaroom-serverless", &["src/upload/multipart.ts:95"]);
        assert!(matches!(file(&mut b, again, 2), Filed::Again(ref f) if f.id == f1.id));
        // Another space's session, from its own worktree of the repo.
        let mut other = rep("Upload times out on large video files", "Large uploads time out after 30 s.", "/w/worktrees/eyz-mediaroom-serverless", &[]);
        (other.space, other.session, other.session_name) = ("sandbox".into(), "t40".into(), "api".into());
        let Filed::Again(f) = file(&mut b, other, 3) else { panic!("again") };
        assert_eq!(f.again, ["sandbox › api (t40)"], "the first finder isn't listed again; the other one is");
        // Another bug in the same repo and file: a finding of its own.
        let other_bug = rep("Thumbnail of a portrait video is cropped", "The thumbnail step crops portrait frames to landscape.", "/w/eyz-mediaroom-serverless", &["src/upload/thumbs.ts:10"]);
        assert!(matches!(file(&mut b, other_bug, 4), Filed::New(ref f) if f.id == "f2"));
        // The same words in another repo: not the same bug.
        let elsewhere = rep("Video upload times out after 30 s on large files", "", "/w/eyzflow", &["src/upload/multipart.ts:88"]);
        assert!(matches!(file(&mut b, elsewhere, 5), Filed::New(_)));
        assert_eq!(b.findings.len(), 3);
    }

    /// f31 and f32 (2026-11-19): one sign-up bug, reported by the main tower
    /// and then by the space's own tower, from one session's account, ten
    /// seconds apart, in other words and with its places written otherwise.
    fn sign_up_reports() -> (Report, Report) {
        let mut main_tower = rep(
            "Sign-up drops the newsletter opt-in on sooner-app-web",
            "RegisterForm sends the newsletter opt-in as 'mailing', but pickProfileFields in lib/functions/user.js only forwards marketing_email_opt_in to PATCH /auth/me, so a viewer who opts in at registration is stored as opted out.",
            "/w/eyz/sooner-app-web",
            &["lib/functions/user.js (pickProfileFields)", "RegisterForm"],
        );
        let mut space_tower = rep(
            "Sign-up drops the newsletter opt-in, so new viewers are saved with marketing_email_opt_in false",
            "A viewer who ticks the newsletter box at registration is saved with marketing_email_opt_in false. RegisterForm sends the opt-in as mailing; createUserData passes the input through pickProfileFields, whose allow-list has marketing_email_opt_in but not mailing, so PATCH /auth/me never gets the opt-in. Only the legacy AppSync mirror in lib/legacy/registerUser.js receives mailing.",
            "/w/eyz/sooner-app-web",
            &["components/auth/RegisterForm.js:109", "lib/functions/user.js:17-21"],
        );
        for r in [&mut main_tower, &mut space_tower] {
            (r.space, r.session, r.session_name) = ("sooner-help-faqs \u{203a} bug-account-settings".into(), "t1pd".into(), "sooner-app".into());
        }
        (main_tower, space_tower)
    }

    #[test]
    fn one_bug_reported_by_two_towers_is_one_finding() {
        let (first, second) = sign_up_reports();
        let mut b = Book { next: 30, ..Default::default() };
        let Filed::New(f31) = file(&mut b, first, 1) else { panic!("new") };
        assert_eq!(f31.id, "f31");
        // Not yet published when the second report comes: still the same one.
        assert_eq!(f31.state, "drafted");
        match file(&mut b, second, 2) {
            Filed::Again(f) => assert_eq!(f.id, "f31", "matched to the first"),
            Filed::New(f) => panic!("filed again as {}", f.id),
        }
        assert_eq!(b.findings.len(), 1);
        assert!(f31.again.is_empty() && b.findings[0].again.is_empty(), "one finder (t1pd), not listed twice");

        // Either of its signals alone: its places, however written ...
        let (first, mut second) = sign_up_reports();
        second.what = "A viewer who ticks the newsletter box at registration is saved as opted out.".into();
        assert!(same_bug(&first, &second), "the same files: user.js (pickProfileFields) and user.js:17-21, RegisterForm and RegisterForm.js:109");
        // ... or the names in code its accounts give, with no places at all.
        let (mut first, mut second) = sign_up_reports();
        (first.places, second.places) = (vec![], vec![]);
        assert!(same_bug(&first, &second), "pickProfileFields, RegisterForm, marketing_email_opt_in in both");

        // Another bug of the same repo and field (f30, the settings toggle): its own finding.
        let mut settings = rep(
            "Account settings shows the newsletter toggle off for every viewer",
            "Account Settings shows the newsletter toggle off for every viewer, because a mount effect resets it from user.mailing, a legacy field the eyzflow user object doesn't carry, while the form starts from and saves marketing_email_opt_in.",
            "/w/eyz/sooner-app-web",
            &["components/account/SettingsSection.js:22-25", "components/account/SettingsSection.js:16"],
        );
        settings.space = "sooner-help-faqs".into();
        let (first, second) = sign_up_reports();
        assert!(!same_bug(&settings, &first) && !same_bug(&settings, &second));
        // A place's note and a bare name, as places.
        assert_eq!(file_of("lib/functions/user.js (pickProfileFields)"), "lib/functions/user.js");
        assert_eq!(file_of("`src/a.rs:12-14`"), "src/a.rs");
        assert!(same_file("registerform", "components/auth/registerform.js") && same_file("user.js", "lib/functions/user.js"));
        assert!(!same_file("user.js", "lib/functions/superuser.js") && !same_file("lib", "lib/functions/user.js") && !same_file("index.js", "src/index.ts"));
    }

    /// f56 (2026-11-25): the logo link's English screen-reader label, spun
    /// out to "sooner-support-deploy › bug-logo-links".
    fn logo_finding() -> Finding {
        let mut r = rep(
            "Logo link's screen-reader label stays English on German pages",
            "The logo link's aria-label stays English (\"Sooner, home\") on German pages. No German translation exists: t() looks it up in the remote eyzflow translations and gets nothing back, and SupportTicketPage and Footer hardcode it.",
            "/w/eyz/sooner-app-web",
            &["components/client/HelpCenterBar.js:70", "components/client/Navbar.js:148", "components/client/SupportTicketPage.js:16", "components/server/Footer.js:95"],
        );
        (r.space, r.session, r.session_name) = ("sooner-support-deploy".into(), "t221".into(), "sooner-support-deploy-sooner-app-web".into());
        Finding { id: "f56".into(), report: r, at: 1, state: "spun-out".into(), url: "https://claude.ai/artifact/f56".into(), spun_to: "sooner-support-deploy \u{203a} bug-logo-links".into(), ..Default::default() }
    }

    /// What t224, a session of f56's own space, reported: another bug in
    /// two of f56's files, as its tower filed it four times (the first three
    /// came back as f56).
    fn nav_and_footer_reports() -> Vec<Report> {
        let navbar_footer = ["components/client/Navbar.js:151", "components/server/Footer.js:110"];
        let reports = [
            rep(
                "Navbar and Footer screen-reader labels stay English on German pages",
                "Two more screen-reader labels stay English on German pages: Navbar's nav aria-label t('Primary') has no entry in translations/sooner/de.json, and Footer hardcodes aria-label='Footer links N'. Not fixed in PR #156 (out of its scope, which was the logo link's label).",
                "/w/eyz/sooner-app-web",
                &navbar_footer,
            ),
            rep(
                "Main nav and footer link groups have English screen-reader names on German pages",
                "Not the logo link (f56): the Navbar's <nav aria-label={t('Primary')}> has no German entry in translations/sooner/de.json, so it renders 'Primary'; the Footer hardcodes aria-label='Footer links N' on its link groups, untranslated.",
                "/w/eyz/sooner-app-web",
                &navbar_footer,
            ),
            rep(
                "Main nav and footer link groups have English screen-reader names on German pages",
                "Not the logo link (f56): the Navbar's nav aria-label t('Primary') (components/client/Navbar.js:151) has no German entry in translations/sooner/de.json, so it renders 'Primary'; the Footer hardcodes aria-label='Footer links N' on its link groups (components/server/Footer.js:110), untranslated.",
                "/w/eyz/sooner-app-web",
                &[],
            ),
            rep(
                "Main nav and footer link groups have English screen-reader names on German pages",
                "Not the logo link (f56): the Navbar's nav aria-label t('Primary') (Navbar.js line 151) has no German entry in translations/sooner/de.json, so it renders 'Primary'; the Footer hardcodes aria-label='Footer links N' on its link groups (Footer.js line 110), untranslated.",
                "/w/eyz/sooner-app-web",
                &[],
            ),
        ];
        reports
            .into_iter()
            .map(|mut r| {
                (r.space, r.session, r.session_name) = ("sooner-support-deploy \u{203a} bug-logo-links".into(), "t224".into(), "sooner-support-deploy-bug-logo-links-sooner-app".into());
                r
            })
            .collect()
    }

    #[test]
    fn another_bug_in_a_findings_files_from_its_own_space_is_filed_new() {
        let f56 = logo_finding();
        for (i, r) in nav_and_footer_reports().into_iter().enumerate() {
            // From f56's own space: a new finding, f57, and f56 doesn't list t224 as finding it again.
            let mut b = Book { findings: vec![f56.clone()], next: 56, ..Default::default() };
            match file(&mut b, r.clone(), 2) {
                Filed::New(f) => assert_eq!(f.id, "f57", "report {i}"),
                Filed::Again(f) => panic!("report {i} filed again as {}", f.id),
            }
            assert!(b.findings[0].again.is_empty(), "report {i}");
            // The same report from any other space: new on what it says alone
            // (other lines of Navbar.js and Footer.js, another title and account).
            let mut elsewhere = r;
            (elsewhere.space, elsewhere.session) = ("sooner-help-faqs".into(), "t300".into());
            assert!(!same_bug(&f56.report, &elsewhere), "report {i}");
        }
        // The first one's title alone is as alike as before (7 of 11 words), but its lines are elsewhere.
        let first = &nav_and_footer_reports()[0];
        assert!(overlap(&words(&f56.report.title), &words(&first.title)) >= 0.6);

        // Its space alone can say so: the main nav's label, in Navbar.js
        // with no line, reads as f56 to a tower anywhere else (the same file,
        // titles somewhat alike), but from f56's own space it is another bug.
        let mut nav = nav_and_footer_reports().remove(1);
        nav.places = vec!["components/client/Navbar.js".into()];
        assert!(same_bug(&f56.report, &nav));
        let mut b = Book { findings: vec![f56.clone()], next: 56, ..Default::default() };
        assert!(matches!(file(&mut b, nav, 2), Filed::New(ref f) if f.id == "f57"));
        assert_eq!(compare_spots(&f56.report, first), Spots::Apart);
    }

    #[test]
    fn the_same_bug_in_the_same_files_is_still_found_again() {
        let f56 = logo_finding();
        let elsewhere = |title: &str, what: &str, places: &[&str]| {
            let mut r = rep(title, what, "/w/eyz/sooner-app-web", places);
            (r.space, r.session) = ("sooner-help-faqs".into(), "t300".into());
            r
        };
        // At its line, or the line next to it, in other words.
        for line in ["148", "150"] {
            let r = elsewhere("The logo's aria-label 'Sooner, home' is English on German pages", "On /de pages the logo link reads 'Sooner, home'.", &[&format!("components/client/Navbar.js:{line}")]);
            assert!(same_bug(&f56.report, &r), "line {line}");
        }
        // No line given on one side: the same file is enough, as before.
        let r = elsewhere("The logo's aria-label 'Sooner, home' is English on German pages", "", &["Navbar.js"]);
        assert!(same_bug(&f56.report, &r));
        // Its lines moved on another branch, its words all but the same.
        let r = elsewhere("Logo link's screen-reader label stays English on German pages", "", &["components/client/Navbar.js:162"]);
        assert!(same_bug(&f56.report, &r));
        let mut b = Book { findings: vec![f56.clone()], next: 56, ..Default::default() };
        assert!(matches!(file(&mut b, r, 2), Filed::Again(ref f) if f.id == "f56"));

        // A session of f56's own space that finds another finding's bug: that one, found again.
        let (sign_up, _) = sign_up_reports();
        let mut b = Book { findings: vec![f56.clone(), Finding { id: "f31".into(), report: sign_up.clone(), state: "spun-out".into(), ..Default::default() }], next: 56, ..Default::default() };
        let mut again = sign_up;
        (again.space, again.session) = (f56.spun_to.clone(), "t224".into());
        assert!(matches!(file(&mut b, again, 2), Filed::Again(ref f) if f.id == "f31"));
    }

    #[test]
    fn a_places_lines_are_read_from_places_and_accounts() {
        assert_eq!(lines_of("components/client/Navbar.js:151"), Some((151, 151)));
        assert_eq!(lines_of("lib/functions/user.js:17-21"), Some((17, 21)));
        assert_eq!(lines_of("src/a.rs#L12-L20"), Some((12, 20)));
        assert_eq!(lines_of("lib/functions/user.js (pickProfileFields)"), None);
        assert_eq!(lines_of("RegisterForm"), None);
        assert_eq!(text_places("aria-label t('Primary') (components/client/Navbar.js:151) has no entry; see Footer.js:110."), ["components/client/Navbar.js:151", "Footer.js:110"]);
        assert!(text_places("at 10:30, PATCH /auth/me, translations/sooner/de.json").is_empty());
        // In words, as f57 and t229 wrote them.
        assert_eq!(
            text_places("t('Primary') (Navbar.js line 151) has no entry; app/[locale]/layout.js line 38 hardcodes it; see Footer.js lines 108-112."),
            ["Navbar.js:151", "app/[locale]/layout.js:38", "Footer.js:108-112"]
        );
        assert!(text_places("the line 151 of it, a file line").is_empty());
        assert_eq!(lines_of("Footer.js:108-112"), Some((108, 112)));
    }

    /// f57 (2026-11-25): the main nav and footer link groups, spun out to
    /// "… › bug-logo-links › bug-main-nav"; its lines only in its account.
    fn nav_finding() -> Finding {
        let r = nav_and_footer_reports().remove(3);
        Finding { id: "f57".into(), report: r, at: 2, state: "spun-out".into(), url: "https://claude.ai/artifact/f57".into(), spun_to: "sooner-support-deploy \u{203a} bug-logo-links \u{203a} bug-main-nav".into(), ..Default::default() }
    }

    /// What t229, a session of f57's own space, reported: a third bug (the
    /// mobile-menu toggle at Navbar.js:287, the skip link at layout.js:38),
    /// as its towers filed it. The first two came back as f56, the third as
    /// f57; only the fourth, reworded, was filed new (f58).
    fn menu_and_skip_link_reports() -> Vec<Report> {
        let places = ["components/client/Navbar.js:287", "app/[locale]/layout.js:38"];
        let repo = "/w/eyz/sooner-app-web";
        [
            rep(
                "Mobile-menu button and skip link are announced in English on German pages",
                "On German pages the Navbar's mobile-menu toggle uses t('Open menu') / t('Close menu'), which have no entries in translations/sooner/de.json, so its aria-label stays English; the layout hardcodes the skip link's text 'Skip to main content'. Found while fixing the nav landmarks' names (PR #157 covers only the nav landmarks).",
                repo,
                &places,
            ),
            rep(
                "Mobile-menu toggle 'Open menu'/'Close menu' and the 'Skip to main content' skip link stay English on German pages (not the logo link, f56)",
                "Distinct from f56 (logo link label) and f57 (nav landmark names); PR #156 and #157 change neither. The Navbar's mobile-menu button uses t('Open menu') / t('Close menu') with no entries in translations/sooner/de.json, and app/[locale]/layout.js hardcodes the skip link text 'Skip to main content'.",
                repo,
                &places,
            ),
            rep(
                "Mobile menu button and skip link stay English on German pages",
                "Not the logo link (f56) nor the nav/footer labels (f57): the mobile-menu button's t('Open menu') / t('Close menu') (Navbar.js line 287) has no entry in translations/sooner/de.json, and app/[locale]/layout.js line 38 hardcodes 'Skip to main content'. Both stay English on German pages; neither PR #156 nor #157 touches them.",
                repo,
                &[],
            ),
            rep(
                "Hamburger toggle and skip-to-content link untranslated in the de locale",
                "The hamburger toggle's t('Open menu') / t('Close menu') (Navbar.js line 287) has no key in translations/sooner/de.json, and app/[locale]/layout.js line 38 hardcodes 'Skip to main content'. Separate from f56 and f57; PRs #156 and #157 don't touch either.",
                repo,
                &[],
            ),
        ]
        .into_iter()
        .map(|mut r| {
            (r.space, r.session, r.session_name) = ("sooner-support-deploy \u{203a} bug-logo-links \u{203a} bug-main-nav".into(), "t229".into(), "sooner-support-deploy-bug-logo-links-bug-main-na".into());
            r
        })
        .collect()
    }

    #[test]
    fn a_third_bug_from_a_spun_out_findings_space_is_filed_new() {
        let (f56, f57) = (logo_finding(), nav_finding());
        for (i, r) in menu_and_skip_link_reports().into_iter().enumerate() {
            // From f57's own space, with f56 (its parent's finding) in the book too: f58.
            let mut b = Book { findings: vec![f56.clone(), f57.clone()], next: 57, ..Default::default() };
            match file(&mut b, r.clone(), 3) {
                Filed::New(f) => assert_eq!(f.id, "f58", "report {i}"),
                Filed::Again(f) => panic!("report {i} filed again as {}", f.id),
            }
            assert!(b.findings.iter().all(|f| f.again.is_empty()), "report {i}");
            // From any other space too: other lines of Navbar.js (287, not
            // 148 or 151), and words in common (English, German pages,
            // label, translations/sooner/de.json) aren't enough.
            let mut elsewhere = r;
            (elsewhere.space, elsewhere.session) = ("sooner-help-faqs".into(), "t300".into());
            assert!(!same_bug(&f56.report, &elsewhere) && !same_bug(&f57.report, &elsewhere), "report {i}");
        }
        // f57's lines, though written in words, are read: Navbar.js 151 against 287.
        assert_eq!(compare_spots(&f57.report, &menu_and_skip_link_reports()[2]), Spots::Apart);
        // And f57's own reports from f56's space are still new beside f56.
        for r in nav_and_footer_reports() {
            let mut b = Book { findings: vec![f56.clone()], next: 56, ..Default::default() };
            assert!(matches!(file(&mut b, r, 2), Filed::New(_)));
        }
    }

    #[test]
    fn a_report_filed_off_goal_by_the_tower_says_so() {
        let on = Judged { off: false, known: true, why: "on its goal: it is about link, main".into() };
        assert_eq!(judged_line(&on), "off its goal by the tower's call (--off-goal); by its words alone on its goal: it is about link, main");
        let off = Judged { off: true, known: true, why: "off its goal: only label in common".into() };
        assert_eq!(judged_line(&off), "off its goal: only label in common");
        let none = Judged { off: false, known: false, why: "the space has no goal to judge it by".into() };
        assert!(judged_line(&none).starts_with("off its goal by the tower's call (--off-goal)"));
    }

    #[test]
    fn two_towers_publishing_one_finding_open_one_space() {
        let (first, second) = sign_up_reports();
        let mut b = Book { next: 30, ..Default::default() };
        let Filed::New(f) = file(&mut b, first, 1_000) else { panic!("new") };
        // The space tower's report of it comes while the main tower publishes it.
        let mut other = second;
        (other.session, other.session_name) = ("t1pm".into(), "other".into());
        assert!(matches!(file(&mut b, other, 2_000), Filed::Again(_)));
        let Some(Claim::Go(g)) = claim(&mut b, &f.id, "https://claude.ai/artifact/first", 3_000) else { panic!("the main tower's") };
        assert_eq!(g.url, "https://claude.ai/artifact/first");
        // The space tower publishes it too: its space is opening, its link isn't kept.
        let Some(Claim::Opening(o)) = claim(&mut b, &f.id, "https://claude.ai/artifact/second", 4_000) else { panic!("opening") };
        assert_eq!(o.url, "https://claude.ai/artifact/first");
        // Spun out: done, as it is.
        b.findings[0].state = "spun-out".into();
        assert!(matches!(claim(&mut b, &f.id, "https://claude.ai/artifact/third", 5_000), Some(Claim::Done(ref d)) if d.url == "https://claude.ai/artifact/first"));
        // A launch that died long ago is let go.
        b.findings[0].state = "publishing".into();
        assert!(matches!(claim(&mut b, &f.id, "https://claude.ai/artifact/again", 3_000 + CLAIM_MS), Some(Claim::Go(_))));
        assert!(claim(&mut b, "f99", "https://x", 0).is_none());
        // Whoever found it again is told where it went, its first finder once.
        let mut f = b.findings[0].clone();
        f.again.push("s › first (t1pd)".into());
        assert_eq!(again_addresses(&f), ["t1pm"]);
    }

    /// Herdr's `space.move` counts every space in its window, the planner's
    /// own too (which the tower lists as none of the user's): the position
    /// is counted in Herdr's own list.
    #[test]
    fn a_spun_out_space_is_placed_by_herdrs_own_order_the_planners_space_counted() {
        let sp = |id: &str, name: &str, terminal: Option<&str>| json!({ "id": id, "name": name, "tabs": [{ "id": format!("tb-{id}"), "terminals": [{ "terminal": "t1", "name": terminal }] }] });
        let v = json!({ "spaces": [
            sp("sp-plan", "planner: recipe-search", Some(crate::plans::PLANNER)),
            sp("sp-src", "support", None),
            sp("sp-b", "billing-report", None),
            sp("sp-new", "support \u{203a} bug-x", None),
        ]});
        assert_eq!(fork_move(&v, "support", "support \u{203a} bug-x"), Some(("sp-new".into(), 3)), "third in Herdr's list: right after support");
        assert_eq!(fork_move(&v, "support", "billing-report"), None, "right after it already");
        assert_eq!(fork_move(&v, "nowhere", "support \u{203a} bug-x"), None);
    }

    #[test]
    fn a_spun_out_space_goes_right_after_the_one_it_came_from() {
        let order = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        // Made last, as a new space is: moved to just after its source.
        let now = order(&["sandbox", "search-llm", "support", "M5 Pro", "support \u{203a} bug-x"]);
        assert_eq!(fork_position(&now, "support", "support \u{203a} bug-x"), Some(4));
        // Its source is the last one, or it is right after it already: nothing to move.
        assert_eq!(fork_position(&order(&["a", "support", "support \u{203a} bug-x"]), "support", "support \u{203a} bug-x"), None);
        // Before its source (moved by hand): its source moves up once it is taken out.
        assert_eq!(fork_position(&order(&["support \u{203a} bug-x", "a", "support", "b"]), "Support", "support \u{203a} bug-x"), Some(3));
        // Either not in the window: nothing.
        assert_eq!(fork_position(&now, "gone", "support \u{203a} bug-x"), None);
        assert_eq!(fork_position(&now, "support", "bug-y"), None);
        // Its tower is told where it was spun out of; its mission keeps the link through a reopen.
        let section = crate::brains::space_section("support \u{203a} bug-x", "tower-support-bug-x", std::path::Path::new("/b"), &serde_json::json!({ "goal": "Fix: x", "spun_from": "support" }));
        assert!(section.contains("spun out of the space \"support\""), "{section}");
        let mut m = crate::missions::Mission { spun_from: Some("support".into()), ..crate::missions::Mission::born(1) };
        m.reopen(2);
        assert_eq!(m.spun_from.as_deref(), Some("support"));
    }

    #[test]
    fn its_writeup_says_what_where_how_and_who() {
        let mut r = rep("Video upload times out", "Retries forever.", "/w/eyz-mediaroom-serverless", &["src/upload/multipart.ts:88-120"]);
        (r.repro, r.evidence, r.session_name) = ("Upload a 2 GB file on dev.".into(), "Lambda log: Task timed out after 30.00 seconds".into(), "kb".into());
        let f = Finding { id: "f1".into(), report: r, at: 0, url: "https://claude.ai/artifact/x".into(), spun_to: "fix-video".into(), ..Default::default() };
        let w = writeup(&f);
        for part in ["# Video upload times out", "## What was found\n\nRetries forever.", "`src/upload/multipart.ts:88-120`", "Repo: `/w/eyz-mediaroom-serverless`", "## How to reproduce\n\nUpload a 2 GB file", "Task timed out", "by kb (t9) in the space \"kb-refresh\""] {
            assert!(w.contains(part), "{part:?} in {w}");
        }
        assert_eq!(goal_of(&f).0, "Fix: Video upload times out");
        // Named after the space it was found in (Herdr has no fork of a space), never one there is.
        assert_eq!(space_for(&f, &[]), "kb-refresh \u{203a} bug-video-upload");
        assert_eq!(space_for(&f, &["kb-refresh \u{203a} bug-video-upload".to_string()]), "kb-refresh \u{203a} bug-video-upload-2", "never one there is");
        let mut odd = f.clone();
        odd.report.title = "stats.mean([]) raises ZeroDivisionError on an empty list".into();
        assert_eq!(space_for(&odd, &[]), "kb-refresh \u{203a} bug-stats-mean");
        // Found where no space is known: as before.
        let mut nowhere = odd.clone();
        nowhere.report.space = String::new();
        assert_eq!(space_for(&nowhere, &[]), "bug-stats-mean");
        // Its slug (worktrees, branches, its tower's name) stays plain.
        assert_eq!(crate::worktrees::slug(&space_for(&f, &[])), "kb-refresh-bug-video-upload");
        assert!(ticket(&f).contains("https://claude.ai/artifact/x") && ticket(&f).contains("## Evidence"));
        assert!(told_finder(&f, false).contains("carry on with your own goal") && told_finder(&f, false).contains("\"fix-video\""));
        let line = told_user(&f);
        assert!(line.contains("\"fix-video\"") && line.contains("https://claude.ai/artifact/x") && !line.contains('\n'), "{line}");
    }

    /// f102 and the bug folded into it (f130): the same tool in their
    /// accounts and files under one folder, nothing else. Neutral copies.
    fn naming_bug() -> Report {
        rep(
            "Harness scenario changes/04-find-items fails on dev: AI's item_filter answer doesn't name the item it found",
            "The harness scenario changes/04-find-items fails on dev. AI filters correctly (1 found) but answers 'One draft item matches … The list below shows it' without naming the item, and the scenario wants '[test] Harness item' in the reply. The meta loop passes the same task, so its grader and the scenario disagree.",
            "/w/shop-api",
            &["scripts/harness/scenarios/changes/04-find-items.yaml", "src/core/agent-harness/item-filter-tool.ts (the item_filter answer, results under the answer)"],
        )
    }

    fn wrong_tool_bug() -> Report {
        rep(
            "AI answers an item ID lookup on /items with item_find instead of item_filter, so the dashboard draws no row",
            "On an items list question on /items, AI still sometimes answers with item_find alone instead of item_filter, so the dashboard draws no row. item_find is offered on every chat turn through the reads bundle (READ_TOOL_NAMES), beside item_filter. Over 30 days of item-request:items questions without the catalogue's filter beside it, 11 of 291 called item_find alone: 10 ID lookups on /items, where item-filter.by-id asks for item_filter id EQ, and 'What stage is this item in?'. A deterministic fix would withhold item_find on a turn with item-filter + list-results that asks for items with nothing attached (new state, bundle split), keeping it for change turns and attached items ('Is this item on the X shop?' uses it daily). Found while fixing PR #52.",
            "/w/shop-api",
            &["src/core/agent-harness/instructions/info-chat.ts:260", "src/core/agent-harness/agent-harness.service.ts:3009"],
        )
    }

    #[test]
    fn bugs_that_share_a_tool_and_a_folder_are_two_findings() {
        let (f102, f130) = (naming_bug(), wrong_tool_bug());
        // What once folded them: no file in common, a title a quarter alike
        // (answer, filter, item, AI), and two "names in code": item_filter and
        // the folder fragment src/core/agent, cut from agent-harness at its hyphen.
        assert_eq!(compare_spots(&f102, &f130), Spots::Elsewhere);
        assert!(overlap(&words(&f102.title), &words(&f130.title)) >= 0.25);
        let names = |r: &Report| code_names(&format!("{} {} {}", r.title, r.what, r.places.join(" ")));
        assert_eq!(names(&f102).intersection(&names(&f130)).collect::<Vec<_>>(), ["item_filter"]);
        assert!(!same_bug(&f102, &f130) && !same_bug(&f130, &f102));

        // Filed one after the other, each is its own finding.
        let mut b = Book { next: 102, ..Default::default() };
        let Filed::New(first) = file(&mut b, f102.clone(), 1) else { panic!("new") };
        let mut other = f130.clone();
        other.space = "bug-items".into();
        let Filed::New(second) = file(&mut b, other, 2) else { panic!("f130 folded into {}", first.id) };
        assert_ne!(first.id, second.id);

        // The wrong-tool bug filed again by hand, worded anew (it names f102
        // to say it isn't that one): the same bug, folded.
        let mut again = rep(
            "AI picks the item_find tool instead of item_filter for item ID lookups on /items (reads bundle items both), so no row is drawn",
            "Not the changes/04 naming bug (f102): there item_filter is called but its answer doesn't name the item. Here item_filter is never called. item_find is offered on every chat turn through the reads bundle (READ_TOOL_NAMES) beside item_filter, and AI sometimes calls item_find alone on an items list question, so the dashboard draws no row. Over 30 days, 11 of 291 item-request:items questions without the catalogue filter beside it called item_find alone: 10 ID lookups on /items (where item-filter.by-id asks for item_filter id EQ) and 'What stage is this item in?'.",
            "/w/shop-api",
            &["src/core/agent-harness/instructions/info-chat.ts:260", "src/core/agent-harness/agent-harness.service.ts:3009"],
        );
        again.space = "bug-tools".into();
        assert!(same_bug(&f130, &again) && !same_bug(&f102, &again));
        match file(&mut b, again, 3) {
            Filed::Again(f) => assert_eq!(f.id, second.id),
            Filed::New(f) => panic!("a true repeat filed new as {}", f.id),
        }
        // And the naming bug found again by another session, in its file: folded.
        let mut naming = rep(
            "changes/04-find-items still fails: the item_filter reply names no item",
            "Scenario changes/04-find-items fails on dev: the item_filter answer says one item matches but never names '[test] Harness item', which the scenario asks for.",
            "/w/shop-api",
            &["src/core/agent-harness/item-filter-tool.ts"],
        );
        naming.space = "bug-scenarios".into();
        match file(&mut b, naming, 4) {
            Filed::Again(f) => assert_eq!(f.id, first.id),
            Filed::New(f) => panic!("a true repeat filed new as {}", f.id),
        }
        assert_eq!(b.findings.len(), 2);
    }

    #[test]
    fn a_folder_is_no_name_in_code_but_a_file_or_package_is() {
        let n = code_names("see src/core/agent-harness/item-filter-tool.ts, the src/core/agent-harness folder, @sentry/nextjs and tsc --noEmit");
        assert!(n.contains("src/core/agent-harness/item-filter-tool.ts") && n.contains("sentry/nextjs") && n.contains("noemit"), "{n:?}");
        assert!(!n.contains("src/core/agent-harness") && !n.contains("src/core/agent") && !n.contains("harness/item"), "{n:?}");
    }

    /// f102 (an answer that doesn't name the one item it found) and the bug
    /// filed into it three times (a shop name cut short): both in
    /// item-filter-tool.ts, both about item_filter and AI. Neutral copies.
    fn names_no_item() -> Report {
        let mut r = rep(
            "Harness scenario changes/04-find-items fails on dev: AI's item_filter answer doesn't name the item it found",
            "The harness scenario changes/04-find-items fails on dev. AI filters correctly (1 found) but answers 'One draft item matches … The list below shows it' without naming the item, and the scenario wants '[test] Harness item' in the reply. The meta loop passes the same task, so its grader and the scenario disagree.",
            "/w/shop-api",
            &["scripts/harness/scenarios/changes/04-find-items.yaml", "src/core/agent-harness/item-filter-tool.ts (the item_filter answer, results under the answer)"],
        );
        r.space = "bug-scenario".into();
        r
    }

    fn shop_name_cut() -> Report {
        let mut r = rep(
            "item_filter's shop name match: AI passes a partial shop name ('Harness'), gets 'fits more than one', then answers empty or asks which shop",
            "On /items, asked 'Which items are on the [test] Harness shop?', AI sometimes calls item_filter with shops='Harness' instead of the shop's full name '[test] Harness'. the shop lookup answers that the name fits more than one shop, and AI then filters again and replies with an empty answer, or asks the person which shop they meant, though they named it in full. Not the f102 bug (an answer that doesn't name the one item found): this is the shop name resolution in item_filter, or AI shortening the name it passes.",
            "/w/shop-api",
            &["src/core/agent-harness/item-filter-tool.ts:100-185"],
        );
        r.space = "bug-miscounts".into();
        r
    }

    /// Findings of the same repo, about the same bot (AI), its answers and names.
    fn shop_api_book() -> Book {
        let found = [
            ("AI's answer gives the wrong stage for a draft item", "Asked which stage an item is in, AI answers with the stage of the item before it."),
            ("AI answers a price question with the list price, not the sale price", "The answer gives the list price though a sale is on; the sale price is in the record."),
            ("Search results page shows no owner for shared items", "Shared items show no owner in the results, so AI's answer can't say whose they are."),
            ("AI's answer about a bundle repeats each item twice", "A bundle question gets an answer listing every item twice."),
            ("Export job times out on large catalogues", "The nightly export of a catalogue over 10k items times out after 15 minutes."),
            ("AI answers in English on German pages", "On a German page AI's answer is in English though the page language is German."),
            ("Upload of a cover image over 5 MB fails silently", "Covers over 5 MB are dropped with no error; AI then answers that the item has no cover."),
            ("Webhook retries never back off", "Failed webhooks are retried every second forever instead of backing off."),
        ];
        let findings = found
            .iter()
            .enumerate()
            .map(|(i, (title, what))| Finding { id: format!("f{}", 90 + i), report: rep(title, what, "/w/shop-api", &[]), state: "spun-out".into(), spun_to: format!("bug-{i}"), ..Default::default() })
            .collect();
        Book { findings, next: 101, ..Default::default() }
    }

    #[test]
    fn a_bug_that_only_shares_a_file_tool_and_the_repos_words_is_its_own_finding() {
        let mut b = shop_api_book();
        let Filed::New(f102) = file(&mut b, names_no_item(), 1) else { panic!("new") };
        assert_eq!(f102.id, "f102");
        // The same file (f102 gives no lines), item_filter and the file in
        // both, and AI and answer, which a third or more of the repo's
        // findings say. What is wrong: an item not named, a name cut short.
        assert_eq!(compare_spots(&f102.report, &shop_name_cut()), Spots::Same);
        assert!(same_bug(&f102.report, &shop_name_cut()), "alike, but for the repo's words");
        let common = repo_words(&b, "/w/shop-api");
        assert!(common.contains("ai") && common.contains("answer") && !common.contains("name"), "{common:?}");
        let [(da, _), (db, _)] = defect_words(&f102.report, &shop_name_cut(), &common);
        assert!(overlap(&da, &db) < DEFECT_TITLE, "{da:?} {db:?}");
        match file(&mut b, shop_name_cut(), 2) {
            Filed::New(f) => assert!(f.id == "f103" && f.not_same.is_empty(), "{f:?}"),
            Filed::Again(f) => panic!("filed again as {}", f.id),
        }
        // Each of the other two ways it was worded.
        for title in [
            "AI shortens a shop name to 'Harness' in item_filter, then hits an ambiguous match",
            "AI truncates a shop name the person gave in full ('[test] Harness shop' becomes 'Harness') when it calls item_filter, then asks which shop they meant",
        ] {
            let mut r = shop_name_cut();
            r.title = title.into();
            assert!(!same_bug_in(&f102.report, &r, &common), "{title}");
        }

        // A true repeat of f102, from another space, in its file: found again.
        let mut again = rep(
            "changes/04-find-items still fails: the item_filter reply names no item",
            "Scenario changes/04-find-items fails on dev: the item_filter answer says one item matches but never names '[test] Harness item', which the scenario asks for.",
            "/w/shop-api",
            &["src/core/agent-harness/item-filter-tool.ts"],
        );
        again.space = "bug-scenarios".into();
        match file(&mut b, again, 3) {
            Filed::Again(f) => assert_eq!(f.id, "f102"),
            Filed::New(f) => panic!("a true repeat filed new as {}", f.id),
        }
    }

    #[test]
    fn a_finding_told_apart_is_filed_new_and_its_repeats_are_its_own() {
        // A young repo (no words of its own yet): the shop bug is taken for f102.
        let mut b = Book { next: 101, ..Default::default() };
        let Filed::New(f102) = file(&mut b, names_no_item(), 1) else { panic!("new") };
        assert!(repo_words(&b, "/w/shop-api").is_empty());
        let Filed::Again(f) = file(&mut b.clone(), shop_name_cut(), 2) else { panic!("taken for f102 in a young repo") };
        assert_eq!(f.id, "f102");

        // Told it isn't f102: new, and says so.
        let apart = Apart { all: false, from: vec!["f102".into()] };
        let Filed::New(f103) = file_apart(&mut b, shop_name_cut(), 2, |_| true, &apart) else { panic!("told apart: new") };
        assert_eq!((f103.id.as_str(), f103.not_same.clone()), ("f103", vec!["f102".to_string()]));
        assert!(b.findings[0].again.is_empty(), "nothing added to f102");
        assert!(writeup(&f103).contains("## Not f102"), "{}", writeup(&f103));

        // The shop bug again, worded anew by another session: the one told apart, not f102.
        let mut repeat = shop_name_cut();
        repeat.title = "AI truncates a shop name the person gave in full ('[test] Harness shop' becomes 'Harness') when it calls item_filter, then asks which shop they meant".into();
        (repeat.space, repeat.session) = ("bug-other".into(), "t12".into());
        match file(&mut b, repeat, 3) {
            Filed::Again(f) => assert_eq!(f.id, "f103"),
            Filed::New(f) => panic!("filed new as {}", f.id),
        }
        // And f102 found again is still f102.
        let mut again = names_no_item();
        (again.space, again.session) = ("bug-scenarios".into(), "t13".into());
        match file(&mut b, again, 4) {
            Filed::Again(f) => assert_eq!(f.id, f102.id),
            Filed::New(f) => panic!("a true repeat filed new as {}", f.id),
        }
        // --new: not any finding there is; it names all it was alike to.
        let all = Apart { all: true, from: vec![] };
        let Filed::New(f104) = file_apart(&mut b, names_no_item(), 5, |_| true, &all) else { panic!("--new: new") };
        assert_eq!(f104.not_same, ["f102", "f103"]);
    }

    // ---- the line ----

    /// Herdr, the sessions and the user, as the tests have them: a space
    /// launched is at work until the test closes it.
    #[derive(Default)]
    struct Fake {
        limits: Limits,
        sessions: Option<usize>,
        at_work: BTreeSet<String>,
        /// Each launch: the finding and what its session was asked first.
        launched: Vec<(String, String)>,
        told: Vec<(String, String)>,
        user: Vec<(String, bool)>,
        fail: bool,
        /// A failed launch takes Herdr's window down with it (it hung).
        fail_downs_herdr: bool,
        memory: Option<Memory>,
        herdr_down: bool,
        /// Sessions not in a turn (idle finders are not woken for a line note).
        idle: BTreeSet<String>,
        /// Each bug space's live Claude processes, as Herdr would list them.
        procs: BTreeMap<String, usize>,
        /// Bug spaces that went ready (or quiet): they hold their place only while a process runs.
        ready: BTreeSet<String>,
        /// The daemon takes no message.
        deaf: bool,
        /// Learned while the next space opens: book, finding, words.
        meanwhile: Option<(PathBuf, String, Later)>,
    }

    impl Fake {
        /// As `Live::room` has it: a space at work holds its place; a ready one only while a process runs.
        fn room(&self, book: &Book, now: u64) -> Room {
            let holds = |f: &Finding| {
                let n = self.procs.get(&f.spun_to).copied().unwrap_or(0);
                let open = self.at_work.contains(&f.spun_to) && !self.ready.contains(&f.spun_to);
                (open || (self.at_work.contains(&f.spun_to) && n > 0)).then_some((n, open))
            };
            let mut r = room_in(book, &holds, self.sessions, self.limits, now);
            (r.memory, r.herdr_down) = (self.memory, self.herdr_down);
            r.disk = crate::disk::hold();
            r
        }
    }

    impl World for Fake {
        fn full(&self, book: &Book, now: u64) -> Option<String> {
            self.room(book, now).full()
        }
        fn launch(&mut self, f: &Finding) -> Result<Value> {
            if self.fail {
                self.herdr_down |= self.fail_downs_herdr;
                bail!("Herdr didn't answer");
            }
            let taken: Vec<String> = self.launched.iter().map(|(_, _)| String::new()).chain(self.at_work.iter().cloned()).collect();
            let name = space_for(f, &taken);
            self.at_work.insert(name.clone());
            self.launched.push((f.id.clone(), ticket(f)));
            if let Some((p, id, l)) = self.meanwhile.take() {
                add_in(&p, &mut Fake::default(), &id, l, false).unwrap();
            }
            Ok(json!({ "space": name, "session": format!("fix-{}", f.id) }))
        }
        fn tell(&mut self, session: &str, text: &str) -> bool {
            if !self.deaf {
                self.told.push((session.into(), text.into()));
            }
            !self.deaf
        }
        fn who_works(&mut self, space: &str) -> std::result::Result<String, String> {
            match self.at_work.contains(space) && !self.ready.contains(space) {
                true => Ok("t90".into()),
                false => Err(format!("its space \"{space}\" is ready")),
            }
        }
        fn working(&mut self, session: &str) -> bool {
            !self.idle.contains(session)
        }
        fn herdr_answers(&mut self) -> bool {
            !self.herdr_down
        }
        fn tell_user(&mut self, _: &Finding, text: &str, say: bool) {
            self.user.push((text.into(), say));
        }
    }

    /// A book in a folder of its own, as `findings.json` is kept.
    fn book_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tower-findings-line-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("findings.json")
    }

    /// Four bugs a checkout space's sessions found off its goal, each with
    /// all its report says, filed and written up as `report` does it.
    fn four_bugs(p: &Path) -> Vec<Finding> {
        let bugs = [
            ("Invoice PDF renders totals in the wrong currency", "The PDF renderer formats every total in EUR.", "src/invoice/pdf.ts:40-58", "t31"),
            ("Search index drops accented titles", "Titles with accents never reach the index.", "src/search/index.ts:12", "t32"),
            ("Password reset mail links to the staging host", "The reset mail's link points at staging.", "src/auth/mail.ts:88", "t33"),
            ("Thumbnails of portrait photos are cropped", "The thumbnail step crops portrait frames.", "src/media/thumbs.ts:10-30", "t34"),
        ];
        let mut out = vec![];
        for (i, (title, what, place, session)) in bugs.into_iter().enumerate() {
            let mut r = rep(title, what, "/w/shop-api", &[place]);
            (r.space, r.session, r.session_name) = ("checkout".into(), session.into(), format!("checkout-{i}"));
            (r.repro, r.evidence) = (format!("Steps for {title}."), format!("Log line for {title}."));
            let Filed::New(f) = update_at(p, |b| file_apart(b, r, 1_000 + i as u64, |_| true, &Apart { all: true, from: vec![] })) else { panic!("new") };
            std::fs::create_dir_all(writeups_of(p)).unwrap();
            std::fs::write(writeups_of(p).join(format!("{}.md", f.id)), writeup(&f)).unwrap();
            out.push(f);
        }
        out
    }

    fn url(id: &str) -> String {
        format!("https://claude.ai/artifact/{id}")
    }

    #[test]
    fn more_findings_than_the_cap_open_only_the_cap_and_the_rest_wait_in_line_whole() {
        let p = book_file("cap");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 2, sessions: 0, ..Default::default() }, ..Default::default() };
        let out: Vec<Value> = filed.iter().enumerate().map(|(i, f)| published_in(&p, &mut w, &f.id, &url(&f.id), 10_000 + i as u64).unwrap()).collect();
        // Only the cap opens: two launches, two spaces at work.
        assert_eq!(w.launched.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["f1", "f2"]);
        assert_eq!(w.at_work.len(), 2);
        assert!(out[0]["space"].as_str().is_some_and(|s| s.starts_with("checkout \u{203a} bug-")), "{}", out[0]);
        // The rest wait in line, in the order they were published, saying why.
        assert_eq!((out[2]["queued"].as_bool(), out[2]["place"].as_u64(), out[3]["place"].as_u64()), (Some(true), Some(1), Some(2)));
        assert_eq!(out[3]["why"], "2 bug spaces at work, at most 2 at once");
        assert!(out[3]["next"].as_str().unwrap().contains("Don't publish it again or launch it yourself"));
        // Kept whole, on disk: everything its space needs later.
        let b = load_from(&p);
        assert_eq!(line(&b).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f3", "f4"]);
        for (f, was) in line(&b).iter().zip(&filed[2..]) {
            assert_eq!(f.state, "queued");
            assert_eq!(f.report, was.report, "title, what, repo, places, repro, evidence, the space it came from and its finder: all kept");
            assert_eq!((f.url.as_str(), f.spun_to.as_str()), (url(&f.id).as_str(), ""), "its link kept, no space");
            let md = std::fs::read_to_string(writeups_of(&p).join(format!("{}.md", f.id))).unwrap();
            assert!(md.contains(&f.report.title) && md.contains(&f.report.repro) && md.contains(&f.report.evidence), "its write-up file: {md}");
        }
        // No space and no tower for those in line: nothing was launched for them.
        assert!(!w.launched.iter().any(|(id, _)| id == "f3" || id == "f4"));
        assert!(!w.at_work.iter().any(|s| s.contains("password") || s.contains("thumbnails")), "{:?}", w.at_work);
        // Each finder is told: the two spun out where theirs went, the two in line to carry on, with their number.
        let to = |w: &Fake, s: &str| w.told.iter().filter(|(a, _)| a == s).map(|(_, t)| t.clone()).collect::<Vec<_>>();
        assert!(to(&w, "t31")[0].contains("spun it out to the space"));
        let t33 = to(&w, "t33");
        assert_eq!(t33.len(), 1);
        assert!(t33[0].contains("number 1 in line") && t33[0].contains("carry on with your own goal") && t33[0].contains(&url("f3")), "{}", t33[0]);
        assert!(to(&w, "t34")[0].contains("number 2 in line"));
        // The user hears of the two that opened; the two in line go into the record, unsaid.
        assert_eq!(w.user.iter().filter(|(_, said)| *said).count(), 2);
        assert!(w.user.iter().any(|(t, said)| !*said && t.contains("waits in line for a space, number 1")));
        // Published again while in line: still in line, nobody told twice, its new link kept.
        let again = published_in(&p, &mut w, "f3", "https://claude.ai/artifact/f3-b", 20_000).unwrap();
        assert_eq!((again["place"].as_u64(), w.launched.len(), to(&w, "t33").len()), (Some(1), 2, 1));
        assert_eq!(load_from(&p).findings[2].url, "https://claude.ai/artifact/f3-b");
        // A cap of 0 is no cap.
        let p0 = book_file("nocap");
        let filed = four_bugs(&p0);
        let mut free = Fake::default();
        for f in &filed {
            published_in(&p0, &mut free, &f.id, &url(&f.id), 10_000).unwrap();
        }
        assert_eq!(free.launched.len(), 4);
    }

    /// The user pauses the line: nothing opens by itself, nor for a finding
    /// published now, whatever room there is; First and Drop still order
    /// it; bug spaces at work go on. Play lets the first in at the next
    /// look, the caps still holding.
    #[test]
    fn a_paused_line_opens_nothing_until_it_plays() {
        let p = book_file("paused");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 2, sessions: 0, bug_sessions: 12, ..Default::default() }, ..Default::default() };
        published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!(w.launched.len(), 1, "room: it opens");
        let first = load_from(&p).findings[0].spun_to.clone();
        assert!(update_at(&p, |b| set_paused(b, true, 11_000)));
        assert!(!update_at(&p, |b| set_paused(b, true, 11_500)), "paused already");
        // Room for one more, but paused: the rest wait in line, each finder told why.
        for f in &filed[1..] {
            let v = published_in(&p, &mut w, &f.id, &url(&f.id), 12_000).unwrap();
            assert_eq!(v["queued"], true, "{v}");
        }
        assert_eq!(w.launched.len(), 1);
        assert!(w.told.iter().any(|(a, t)| a == "t32" && t.contains(PAUSED)), "{:?}", w.told);
        let ids = |p: &Path| line(&load_from(p)).iter().map(|f| f.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&p), ["f2", "f3", "f4"]);
        // The daemon's look opens nothing, nor does `next`.
        assert_eq!(open_next_in(&p, &mut w, 60_000).unwrap(), None);
        // First and Drop still order it.
        update_at(&p, |b| bump(b, "f4")).unwrap();
        update_at(&p, |b| drop_from_line(b, "f3", 61_000)).unwrap();
        assert_eq!(ids(&p), ["f4", "f2"]);
        // The view says it is paused, and that nothing else holds it.
        let b = load_from(&p);
        let room = w.room(&b, 62_000);
        let v = line_view(&b, &room, &p);
        assert_eq!((v["paused"].as_bool(), v["paused_at"].as_u64(), v["full"].as_str(), v["room_full"].is_null()), (Some(true), Some(11_000), Some(PAUSED), true));
        // A bug space at work isn't held by it.
        assert_eq!(room.hold_for(&first), None);
        // Play: the first in line opens at the next look...
        assert!(update_at(&p, |b| set_paused(b, false, 63_000)));
        assert_eq!(open_next_in(&p, &mut w, 64_000).unwrap().unwrap()["id"], "f4");
        // ...and the caps still hold: two at work, at most two.
        assert_eq!(open_next_in(&p, &mut w, 65_000).unwrap(), None);
        let b = load_from(&p);
        assert_eq!((b.paused, b.paused_at, ids(&p)), (false, 0, vec!["f2".to_string()]));
        let v = line_view(&b, &w.room(&b, 66_000), &p);
        assert_eq!((v["paused"].as_bool(), v["full"].as_str(), v["room_full"].as_str()), (Some(false), Some("2 bug spaces at work, at most 2 at once"), Some("2 bug spaces at work, at most 2 at once")));
        // A book from before plays; a playing one writes no such key.
        let old: Book = serde_json::from_str(r#"{"findings": [], "next": 3}"#).unwrap();
        assert!(!old.paused);
        assert!(!serde_json::to_string(&old).unwrap().contains("paused"));
    }

    /// A bug found in a bug space found in another, twelve deep: each space
    /// is named under the space the line began in, never the whole chain,
    /// and its worktree's branch stays far under GitHub's 255 bytes.
    #[test]
    fn a_bug_found_in_a_bug_space_is_named_under_the_first_space_not_the_chain() {
        let p = book_file("chain");
        let titles = [
            "Cart total skips the coupon",
            "Coupon field accepts negative amounts",
            "Negative refunds post twice",
            "Refund mail shows the wrong date",
            "Date picker starts on Sunday",
            "Week view drops the last day",
            "Calendar export loses time zones",
            "Time zone list misses half-hour offsets",
            "Offset parser rejects plus signs",
            "Plus sign in search breaks the query",
            "Query cache never expires",
            "Cache warmup runs twice on deploy",
        ];
        let mut w = Fake::default();
        let (mut from, mut names) = ("checkout".to_string(), vec![]);
        for (i, title) in titles.iter().enumerate() {
            let mut r = rep(title, "It does.", "/w/shop-api", &["src/a.ts:1"]);
            (r.space, r.session) = (from.clone(), format!("t{}", 40 + i));
            let Filed::New(f) = update_at(&p, |b| file_apart(b, r, 1_000 + i as u64, |_| true, &Apart { all: true, from: vec![] })) else { panic!("new") };
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000 + i as u64).unwrap();
            let space = load_from(&p).findings.iter().find(|x| x.id == f.id).unwrap().spun_to.clone();
            assert_eq!(space.matches(FORK_MARK).count(), 1, "one level, whatever it was found in: {space:?}");
            assert_eq!(root_of(&space), "checkout");
            names.push(space.clone());
            from = space;
        }
        assert_eq!(names[0], "checkout \u{203a} bug-cart-total");
        assert_eq!(names[11], "checkout \u{203a} bug-cache-warmup");
        // Each its own, and each a branch far under GitHub's limit.
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), 12);
        for n in &names {
            let b = crate::worktrees::place(Path::new("/w/shop-api"), n).branch;
            assert!(b.len() < 100, "{b}");
        }
        assert_eq!(root_of("shop"), "shop");
        assert_eq!(root_of(" shop \u{203a} bug-a \u{203a} bug-b"), "shop");
    }

    #[test]
    fn a_bug_space_that_closes_opens_the_next_in_line_with_its_writeup() {
        let p = book_file("next");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 2, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        // Full: nothing opens.
        assert_eq!(open_next_in(&p, &mut w, 30_000).unwrap(), None);
        // f1's space closes (or goes quiet or ready, or is archived: no longer at work).
        let first = load_from(&p).findings[0].spun_to.clone();
        assert!(w.at_work.remove(&first));
        let v = open_next_in(&p, &mut w, 40_000).unwrap().expect("the first in line opens");
        assert_eq!(v["id"], "f3");
        assert_eq!(v["waited_ms"], 30_000);
        // Its session gets the same goal, the write-up and the link as `published` gives.
        let (id, asked) = w.launched.last().unwrap();
        assert_eq!(id, "f3");
        for part in ["Fix: Password reset mail links to the staging host", &url("f3"), "## How to reproduce\n\nSteps for Password reset", "## Evidence\n\nLog line for Password reset", "Repo: `/w/shop-api`", "`src/auth/mail.ts:88`"] {
            assert!(asked.contains(part), "{part:?} in {asked}");
        }
        let b = load_from(&p);
        let f3 = b.findings.iter().find(|f| f.id == "f3").unwrap();
        assert_eq!((f3.state.as_str(), f3.opened_at), ("spun-out", 40_000));
        assert!(std::fs::read_to_string(writeups_of(&p).join("f3.md")).unwrap().ends_with(&format!("Artifact: {}\n", url("f3"))));
        // Its finder hears it has a space now; the user hears it once.
        let (_, text) = w.told.iter().rev().find(|(a, _)| a == "t33").unwrap();
        assert!(text.contains("which waited in line for a space, has one now") && text.contains("carry on with your own goal"), "{text}");
        assert!(w.user.last().is_some_and(|(t, said)| *said && t.contains("is spun out to the new space")));
        // f4 is first now, and waits: full again.
        assert_eq!(place_in_line(&b, "f4"), Some(1));
        assert_eq!(open_next_in(&p, &mut w, 50_000).unwrap(), None);
        // A space that doesn't open puts its finding back in line, last, saying why.
        let second = b.findings[1].spun_to.clone();
        w.at_work.remove(&second);
        w.fail = true;
        assert!(open_next_in(&p, &mut w, 60_000).is_err());
        let b = load_from(&p);
        let f4 = b.findings.iter().find(|f| f.id == "f4").unwrap();
        assert_eq!((f4.state.as_str(), f4.open_error.as_str(), place_in_line(&b, "f4")), ("queued", "Herdr didn't answer", Some(1)));
        w.fail = false;
        assert_eq!(open_next_in(&p, &mut w, 70_000).unwrap().unwrap()["id"], "f4");
        assert!(line(&load_from(&p)).is_empty());
    }

    /// Room a moment ago is the line's first: one published while others
    /// wait goes behind them, though a slot is free.
    #[test]
    fn a_finding_published_while_others_wait_goes_behind_them() {
        let p = book_file("fifo");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 2, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed[..3] {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        assert_eq!(line(&load_from(&p)).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f3"]);
        // A bug space goes ready: a slot is free, and f3 waits for the daemon's next look.
        let first = load_from(&p).findings[0].spun_to.clone();
        w.at_work.remove(&first);
        let v = published_in(&p, &mut w, "f4", &url("f4"), 20_000).unwrap();
        assert_eq!((v["queued"].as_bool(), v["place"].as_u64(), v["why"].as_str()), (Some(true), Some(2), Some("1 waiting ahead of it")));
        assert_eq!(w.launched.len(), 2, "f4 didn't jump the line");
        assert_eq!(open_next_in(&p, &mut w, 30_000).unwrap().unwrap()["id"], "f3");
    }

    /// A finding whose space doesn't open isn't launched again and again:
    /// after `MAX_TRIES` its turn is skipped until the user bumps it.
    #[test]
    fn a_space_that_never_opens_is_tried_three_times_then_waits_for_the_user() {
        let p = book_file("tries");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed[..2] {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        w.at_work.clear();
        w.fail = true;
        for t in 0..MAX_TRIES as u64 {
            assert!(open_next_in(&p, &mut w, 20_000 + t).is_err());
        }
        let b = load_from(&p);
        let f2 = b.findings.iter().find(|f| f.id == "f2").unwrap();
        assert_eq!((f2.state.as_str(), f2.open_tries), ("queued", MAX_TRIES));
        // Skipped now: nothing is launched, and the line says why.
        w.fail = false;
        assert_eq!(open_next_in(&p, &mut w, 30_000).unwrap(), None);
        assert!(w.launched.len() == 1);
        let room = room_in(&b, &|_| None, None, w.limits, 30_000);
        assert_eq!(line_view(&b, &room, &p)["queued"][0]["stuck"], true);
        // One published after it isn't held up by it.
        let v = published_in(&p, &mut w, "f3", &url("f3"), 31_000).unwrap();
        assert_eq!(v["space"].as_str().map(|s| s.contains("bug-")), Some(true), "{v}");
        // The user bumps it: tried again, in its turn.
        w.at_work.clear();
        update_at(&p, |b| bump(b, "f2")).unwrap();
        assert_eq!(load_from(&p).findings[1].open_tries, 0);
        assert_eq!(open_next_in(&p, &mut w, 40_000).unwrap().unwrap()["id"], "f2");
    }

    /// A publish whose space can't open (Herdr hung) doesn't fall back to a
    /// draft: it waits in line with why, its finder told to carry on, and
    /// opens with its write-up once a space can.
    #[test]
    fn a_publish_whose_space_cant_open_waits_in_line_instead() {
        let p = book_file("publish-fails");
        four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 4, ..Default::default() }, fail: true, ..Default::default() };
        let v = published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!((v["queued"].as_bool(), v["place"].as_u64(), v["finder_told"].as_bool()), (Some(true), Some(1), Some(true)), "{v}");
        assert!(v["why"].as_str().unwrap().starts_with("its space didn't open: Herdr didn't answer"), "{v}");
        let b = load_from(&p);
        let f = b.findings.iter().find(|f| f.id == "f1").unwrap();
        assert_eq!((f.state.as_str(), f.url.as_str(), f.open_tries), ("queued", url("f1").as_str(), 1), "not drafted, its link kept");
        assert!(f.open_error.contains("Herdr didn't answer"));
        assert!(w.told.iter().any(|(_, t)| t.contains("number 1 in line") && t.contains("carry on")), "{:?}", w.told);
        // Herdr's window hung during the try: it waits all the same, and the
        // try isn't counted against it (Herdr was why).
        w.fail_downs_herdr = true;
        let v = published_in(&p, &mut w, "f2", &url("f2"), 11_000).unwrap();
        assert_eq!((v["queued"].as_bool(), v["place"].as_u64()), (Some(true), Some(2)), "{v}");
        assert_eq!(load_from(&p).findings.iter().find(|f| f.id == "f2").unwrap().open_tries, 0);
        // Herdr is back: it opens, its session given the write-up.
        (w.fail, w.herdr_down) = (false, false);
        let opened = open_next_in(&p, &mut w, 20_000).unwrap().unwrap();
        assert_eq!(opened["id"], "f1");
        assert!(w.launched[0].1.contains("Its write-up: https://claude.ai/artifact/f1") && w.launched[0].1.contains("totals in the wrong currency"), "{:?}", w.launched);
        assert_eq!(load_from(&p).findings[0].state, "spun-out");
    }

    /// Memory pressure (as macOS reports it) and a Herdr that doesn't answer
    /// hold the line as the cap does: nothing is tried, it waits with why.
    #[test]
    fn memory_pressure_or_a_silent_herdr_holds_the_line() {
        use crate::memory::Pressure;
        let p = book_file("memory");
        four_bugs(&p);
        let tight = crate::memory::fake_of("pressure=warning,free=12,swap=11.5,ram=64");
        let guard = |pressure: Guard, min_free_percent: u64, max_swap_gb: u64| Thresholds { pressure, min_free_percent, max_swap_gb };
        let mut w = Fake { limits: Limits { spaces: 4, memory: guard(Guard::Warning, 0, 0), ..Default::default() }, memory: Some(tight), ..Default::default() };
        let v = published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!(v["why"], "memory is tight: macOS reports memory pressure warning, 7.7 of 64 GB free (12%), 11.5 GB of swap in use");
        assert!(w.launched.is_empty(), "nothing tried");
        // Only from critical on: warning lets it open; so does no guard at all.
        w.limits.memory = guard(Guard::Critical, 0, 0);
        assert_eq!(open_next_in(&p, &mut w, 20_000).unwrap().unwrap()["id"], "f1");
        // Too little free holds it too, whatever the level.
        w.limits.memory = guard(Guard::Off, 15, 0);
        let v = published_in(&p, &mut w, "f2", &url("f2"), 30_000).unwrap();
        assert!(v["why"].as_str().unwrap().ends_with("7.7 of 64 GB free (12%), 11.5 GB of swap in use, under 15% free"), "{v}");
        // So does swap, while free memory is low too (under twice the floor).
        w.limits.memory = guard(Guard::Off, 10, 8);
        let v = published_in(&p, &mut w, "f3", &url("f3"), 31_000).unwrap();
        assert!(v["why"].as_str().unwrap().ends_with("at most 8 GB of swap while under 20% is free"), "{v}");
        // Herdr not answering: nothing tried, and no try counted against it.
        w.limits.memory = guard(Guard::Off, 0, 0);
        w.herdr_down = true;
        assert_eq!(open_next_in(&p, &mut w, 40_000).unwrap(), None);
        let v = published_in(&p, &mut w, "f4", &url("f4"), 41_000).unwrap();
        assert_eq!((v["why"].as_str(), v["place"].as_u64()), (Some("Herdr's window isn't answering"), Some(3)));
        assert_eq!(w.launched.len(), 1);
        assert!(load_from(&p).findings.iter().all(|f| f.open_tries == 0));
        // The line says what macOS says, and from when on it waits.
        let mut room = room_in(&load_from(&p), &|_| None, None, Limits { spaces: 4, memory: guard(Guard::Warning, 15, 8), ..Default::default() }, 50_000);
        room.memory = Some(tight);
        let view = line_view(&load_from(&p), &room, &p);
        let m = &view["memory"];
        assert_eq!((m["guard"].as_str(), m["pressure"].as_str(), m["swap_used_gb"].as_f64()), (Some("warning"), Some("warning"), Some(11.5)));
        assert_eq!((m["free_percent"].as_u64(), m["free_gb"].as_f64(), m["min_free_percent"].as_u64(), m["max_swap_gb"].as_u64()), (Some(12), Some(7.7), Some(15), Some(8)));
        assert!(view["full"].as_str().unwrap().starts_with("memory is tight") && m["tight"] == view["full"]);
        assert_eq!(
            memory_line(room.limits),
            "nothing new starts for bug work while macOS reports memory pressure warning or worse, or under 15% of the RAM is free, or 8 GB of swap or more is in use while under 30% is free"
        );
    }

    #[test]
    fn the_line_survives_a_restart() {
        let p = book_file("restart");
        let filed = four_bugs(&p);
        {
            let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
            for (i, f) in filed.iter().enumerate() {
                published_in(&p, &mut w, &f.id, &url(&f.id), 10_000 + i as u64).unwrap();
            }
            update_at(&p, |b| bump(b, "f4")).unwrap();
        }
        // The tower restarts: everything in memory is gone; the file is what there is.
        let b = load_from(&p);
        assert_eq!(line(&b).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f4", "f2", "f3"]);
        assert!(line(&b).iter().all(|f| !f.url.is_empty() && !f.report.repro.is_empty() && !f.report.session.is_empty()));
        // A tower from before the line rewrote the file (its book has no places in line): still in line, by when filed.
        let mut old: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        for f in old["findings"].as_array_mut().unwrap() {
            let o = f.as_object_mut().unwrap();
            o.remove("queued_at");
            o.remove("queue_rank");
        }
        std::fs::write(&p, serde_json::to_vec(&old).unwrap()).unwrap();
        let b = load_from(&p);
        assert_eq!(line(&b).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f2", "f3", "f4"]);
        // A new tower, with room: the first in line opens.
        let mut w = Fake { limits: Limits { spaces: 4, sessions: 0, ..Default::default() }, ..Default::default() };
        assert_eq!(open_next_in(&p, &mut w, 90_000).unwrap().unwrap()["id"], "f2");
        assert_eq!(place_in_line(&load_from(&p), "f3"), Some(1));
    }

    #[test]
    fn a_repeat_of_a_bug_in_line_joins_it_there() {
        let p = book_file("repeat");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        // Another space's session finds the reset mail's link again, in its own words.
        let mut repeat = rep("Reset password email links to staging", "The password reset mail sends users to the staging host.", "/w/shop-api", &["src/auth/mail.ts:90"]);
        (repeat.space, repeat.session, repeat.session_name) = ("admin".into(), "t50".into(), "admin-ui".into());
        let filed_as = update_at(&p, |b| file_apart(b, repeat, 20_000, |_| true, &Apart::default()));
        let Filed::Again(f) = filed_as else { panic!("again, not new: {filed_as:?}") };
        assert_eq!((f.id.as_str(), f.state.as_str(), f.again.as_slice()), ("f3", "queued", &["admin › admin-ui (t50)".to_string()][..]));
        // It joins f3's place: the line is as long as it was, f3 where it was.
        let b = load_from(&p);
        assert_eq!((b.findings.len(), line(&b).len(), place_in_line(&b, "f3")), (4, 3, Some(2)));
        assert!(told_finder_line(&f, true, 2, "1 bug space at work, at most 1 at once").starts_with("The bug you reported (\"Password reset mail links to the staging host\") was found before, as f3"));
        // When it opens, whoever found it again is told where it went.
        let first = b.findings[0].spun_to.clone();
        w.at_work.remove(&first);
        open_next_in(&p, &mut w, 30_000).unwrap();
        w.at_work.clear();
        open_next_in(&p, &mut w, 40_000).unwrap();
        assert!(w.told.iter().any(|(a, t)| a == "t50" && t.contains("was found before: the tower spun it out")), "{:?}", w.told);
    }

    #[test]
    fn the_user_bumps_one_to_the_front_or_drops_it() {
        let p = book_file("bump");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        assert_eq!(line(&load_from(&p)).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f2", "f3", "f4"]);
        update_at(&p, |b| bump(b, "F4")).unwrap();
        assert_eq!(line(&load_from(&p)).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f4", "f2", "f3"]);
        // First already: it stays first.
        update_at(&p, |b| bump(b, "f4")).unwrap();
        assert_eq!(place_in_line(&load_from(&p), "f4"), Some(1));
        // Dropped: out of the line, and its space never opens.
        let d = update_at(&p, |b| drop_from_line(b, "f2", 20_000)).unwrap();
        assert_eq!((d.state.as_str(), d.dropped_at), ("dropped", 20_000));
        assert_eq!(line(&load_from(&p)).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f4", "f3"]);
        assert!(update_at(&p, |b| drop_from_line(b, "f1", 0)).is_err(), "only one in line is dropped");
        assert!(update_at(&p, |b| bump(b, "f1")).is_err(), "only one in line or dropped is bumped");
        // Published again: still out; reported again: the finding it is, not opened again.
        let again = published_in(&p, &mut w, "f2", &url("f2"), 30_000).unwrap();
        assert_eq!(again["state"], "dropped");
        let mut repeat = filed[1].report.clone();
        (repeat.space, repeat.session) = ("admin".into(), "t51".into());
        assert!(matches!(update_at(&p, |b| file_apart(b, repeat, 31_000, |_| true, &Apart::default())), Filed::Again(ref f) if f.id == "f2" && f.state == "dropped"));
        assert!(told_finder_dropped(&filed[1]).contains("the user took it out of the line"));
        // Bumped back in: first in line.
        update_at(&p, |b| bump(b, "f2")).unwrap();
        assert_eq!(line(&load_from(&p)).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f2", "f4", "f3"]);
        // The view the panel and the phone read: the room and each one waiting, numbered.
        let b = load_from(&p);
        let room = w.room(&b, 40_000);
        let v = line_view(&b, &room, &p);
        assert_eq!((v["cap"].as_u64(), v["at_work"].as_u64(), v["full"].as_str()), (Some(1), Some(1), Some("1 bug space at work, at most 1 at once")));
        assert_eq!(v["queued"].as_array().unwrap().iter().map(|q| (q["place"].as_u64().unwrap(), q["id"].as_str().unwrap())).collect::<Vec<_>>(), [(1, "f2"), (2, "f4"), (3, "f3")]);
        assert_eq!(v["queued"][0]["url"], url("f2"));
        assert_eq!(v["queued"][0]["space"], "checkout");
    }

    #[test]
    fn a_session_cap_counts_the_towers_and_spaces_opening_count_too() {
        let p = book_file("sessions");
        let filed = four_bugs(&p);
        // No cap on spaces, at most 40 live sessions; 40 live (the towers' included).
        let mut w = Fake { limits: Limits { spaces: 0, sessions: 40, ..Default::default() }, sessions: Some(40), ..Default::default() };
        let v = published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!(v["why"], "40 sessions live on this Mac, the towers' included, at most 40 before a bug space opens");
        assert!(w.launched.is_empty());
        w.sessions = Some(39);
        assert_eq!(open_next_in(&p, &mut w, 20_000).unwrap().unwrap()["id"], "f1");
        // A space claimed a moment ago (opening) counts against the cap: two towers publishing at once open one.
        let mut b = load_from(&p);
        let Some(Claim::Go(_)) = claim_or_queue(&mut b, "f2", &url("f2"), 30_000, &|b| room_in(b, &|_| None, None, Limits { spaces: 1, sessions: 0, ..Default::default() }, 30_000).full()) else { panic!("room for one") };
        let Some(Claim::Queued { place, .. }) = claim_or_queue(&mut b, "f3", &url("f3"), 30_001, &|b| room_in(b, &|_| None, None, Limits { spaces: 1, sessions: 0, ..Default::default() }, 30_001).full()) else {
            panic!("f2 is opening: f3 waits")
        };
        assert_eq!(place, 1);
        // One opening longer ago than a launch takes doesn't hold a place.
        assert_eq!(room_in(&b, &|_| None, None, Limits { spaces: 1, sessions: 0, ..Default::default() }, 30_000 + CLAIM_MS).full(), None);
        let _ = filed;
    }

    /// More bugs than room: each waits with its whole write-up (what was
    /// found, where, how to reproduce, the evidence, its Artifact link and
    /// the session that found it), through a restart, and opens one by one
    /// as spaces close, first first, with that write-up unchanged: the
    /// session asked first gets word for word what it would have got at once.
    #[test]
    fn a_queued_finding_opens_in_order_with_its_whole_write_up_unchanged() {
        let p = book_file("context");
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, ..Default::default() }, ..Default::default() };
        // The first opens; the other three wait.
        assert!(published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap()["space"].is_string());
        let mut would: Vec<(String, String)> = vec![];
        for (i, id) in ["f2", "f3", "f4"].into_iter().enumerate() {
            let v = published_in(&p, &mut w, id, &url(id), 20_000 + i as u64).unwrap();
            assert_eq!((v["queued"].as_bool(), v["place"].as_u64()), (Some(true), Some(i as u64 + 1)));
            // What it would have been asked had there been room: the ticket as it was published.
            let f = load_from(&p).findings.iter().find(|f| f.id == id).unwrap().clone();
            would.push((id.to_string(), ticket(&f)));
        }
        // The tower restarts: a new world, the book read back from its file.
        let mut w = Fake { limits: w.limits, at_work: w.at_work.clone(), ..Default::default() };
        let mut opened = vec![];
        for (n, (id, text)) in would.iter().enumerate() {
            // Full: nothing opens.
            assert_eq!(open_next_in(&p, &mut w, 30_000 + n as u64 * 10).unwrap(), None);
            // A bug space closes: the first in line opens, with its write-up word for word.
            w.at_work.clear();
            let v = open_next_in(&p, &mut w, 30_001 + n as u64 * 10).unwrap().unwrap();
            assert_eq!(v["id"].as_str(), Some(id.as_str()));
            let (launched, asked) = w.launched.last().unwrap();
            assert_eq!(launched, id);
            assert_eq!(asked, text, "{id} opens with the write-up it was published with");
            opened.push(launched.clone());
        }
        assert_eq!(opened, ["f2", "f3", "f4"], "first first");
        // Everything the finder reported is in what its session was asked first.
        for (f, (_, asked)) in filed[1..].iter().zip(&w.launched) {
            let r = &f.report;
            for part in [&r.title, &r.what, &r.repro, &r.evidence, &r.session, &r.session_name, &r.space] {
                assert!(asked.contains(part.trim()), "{}: {part:?} missing from {asked}", f.id);
            }
            assert!(r.places.iter().all(|pl| asked.contains(pl.as_str())) && asked.contains(&url(&f.id)), "{asked}");
        }
        // Its write-up file is kept beside the book all the while.
        assert!(filed.iter().all(|f| writeups_of(&p).join(format!("{}.md", f.id)).exists()));
    }

    #[test]
    fn a_bug_space_holds_its_place_while_open_or_while_any_of_its_processes_runs() {
        use crate::missions::{Mission, State};
        let mut s = crate::spaces::Spaces::default();
        let f = |space: &str, opened_at: u64| Finding { state: "spun-out".into(), spun_to: space.into(), opened_at, ..Default::default() };
        s.missions.insert("a › bug-x".into(), Mission::born(1));
        assert!(bug_space_holds(&s, &f("a › bug-x", 0), 0, 10));
        for state in [State::Quiet, State::Ready] {
            s.missions.get_mut("a › bug-x").unwrap().state = state;
            assert!(!bug_space_holds(&s, &f("a › bug-x", 0), 0, 10), "{state:?} with nothing running frees its place");
            // Its session (or tower) still runs: woken by a note, it was never out.
            assert!(bug_space_holds(&s, &f("a › bug-x", 0), 2, 10), "{state:?} with a live session holds it");
        }
        s.missions.get_mut("a › bug-x").unwrap().state = State::Closed;
        assert!(!bug_space_holds(&s, &f("a › bug-x", 0), 2, 10), "closed frees it, whatever still runs");
        let m = s.missions.get_mut("a › bug-x").unwrap();
        (m.state, m.archived_ms) = (State::Open, Some(5));
        assert!(!bug_space_holds(&s, &f("a › bug-x", 0), 1, 10), "archived frees it");
        // Launched a moment ago, its mission not there yet: holds it; one from long ago the tower forgot: not, unless it runs.
        assert!(bug_space_holds(&s, &f("a › bug-new", 100), 0, 200));
        assert!(!bug_space_holds(&s, &f("a › bug-new", 100), 0, 100 + crate::missions::GRACE_MS));
        assert!(!bug_space_holds(&s, &f("a › bug-old", 0), 0, 200));
        assert!(bug_space_holds(&s, &f("a › bug-old", 0), 1, 200));
    }

    /// `hc ls`'s terminals, counted per bug space: the sessions in it (by
    /// where they are), its own tower (by name) and its reviewers (by the
    /// reviews book), never another space's of a longer name.
    #[test]
    fn a_bug_spaces_processes_are_its_sessions_its_tower_and_its_reviewers() {
        let space = "shop › bug-totals".to_string();
        let other = "shop › bug-totals › bug-rounding".to_string();
        let tower = crate::brains::name_for(&space);
        let list = [
            json!({ "address": "t1", "agent": "claude-code", "state": "live", "where": "shop › bug-totals / fix" }),
            json!({ "address": "t2", "agent": "claude-code", "state": "live", "name": tower }),
            json!({ "address": "t3", "agent": "claude-code", "state": "live", "where": "elsewhere / review" }),
            json!({ "address": "t4", "agent": "zsh", "state": "live", "where": "shop › bug-totals / shell" }),
            json!({ "address": "t5", "agent": "claude-code", "state": "live", "where": "shop › bug-totals › bug-rounding / fix" }),
            json!({ "address": "t6", "agent": "codex", "state": "exited", "where": "shop › bug-totals / old" }),
            json!({ "address": "t7", "agent": "claude-code", "state": "live", "where": "shop › bug-totals / reviewer" }),
        ]
        .map(crate::hc::row);
        // t3 reviews it from a folder of its own; t7 is in the space and in the book: counted once.
        let reviewers = vec![(space.clone(), "t3".to_string()), (space.clone(), "t7".to_string()), (space.clone(), "t9-gone".to_string())];
        let p = procs_in(&list, &[space.clone(), other.clone()], &reviewers);
        assert_eq!((p[&space], p[&other]), (4, 1), "{p:?}");
    }

    /// The live case: three bug spaces open, one ready whose session still
    /// lives; one publish takes the last place, then the ready one is woken
    /// by a note. Counted by what runs, the ready one never let go of its
    /// place: the publish waits, and the line never reads over the cap.
    #[test]
    fn a_ready_bug_space_woken_by_a_note_never_puts_the_line_over_its_cap() {
        let p = book_file("woken");
        four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 2, ..Default::default() }, ..Default::default() };
        // f1 opens; its space goes ready, its session still live (it was never closed).
        assert!(published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap()["space"].is_string());
        let first = w.at_work.iter().next().unwrap().clone();
        w.ready.insert(first.clone());
        w.procs.insert(first.clone(), 2);
        // f2 opens beside it (one place was free), then f3 must wait: the ready one holds its place.
        assert!(published_in(&p, &mut w, "f2", &url("f2"), 20_000).unwrap()["space"].is_string());
        let v = published_in(&p, &mut w, "f3", &url("f3"), 30_000).unwrap();
        assert_eq!(v["queued"].as_bool(), Some(true));
        let tail = first.rsplit(" › ").next().unwrap().to_string();
        assert_eq!(
            v["why"].as_str().unwrap(),
            format!("2 bug spaces hold their places, at most 2 at once: 1 of them ready or quiet with a session still running ({tail}), closing one makes room")
        );
        // A note wakes the ready one (it is open again): the count stays at the cap.
        w.ready.remove(&first);
        let room = w.room(&load_from(&p), 31_000);
        assert_eq!(room.taken(), 2);
        // Its session ends (the user closed it, or it went quiet with nothing left): the place frees, f3 opens.
        w.ready.insert(first.clone());
        w.procs.insert(first.clone(), 0);
        assert_eq!(open_next_in(&p, &mut w, 40_000).unwrap().unwrap()["id"], "f3");
        assert_eq!(w.room(&load_from(&p), 41_000).taken(), 2);
        // Herdr's terminals can't be listed: what runs isn't known, so nothing opens, nor starts in a bug space.
        let mut room = w.room(&load_from(&p), 42_000);
        room.unlisted = true;
        room.limits.spaces = 0;
        assert_eq!(room.full().as_deref(), Some("Herdr's terminals couldn't be listed: what bug work runs isn't known"));
        assert!(room.hold_for(&first).is_some());
    }

    /// Bug work's Claude processes: each bug space counts as at least 3 (its
    /// session, its tower, its reviewer to come); a new one opens only with
    /// room for its 3. A reviewer within its space's 3 never waits for room
    /// (else no review, no merge, no space closing, no room: a deadlock);
    /// past them it does, and memory holds them all.
    #[test]
    fn bug_work_counts_processes_and_a_reviewer_within_its_spaces_three_never_deadlocks() {
        let p = book_file("procs");
        four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 0, bug_sessions: 7, ..Default::default() }, ..Default::default() };
        assert!(published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap()["space"].is_string());
        assert!(published_in(&p, &mut w, "f2", &url("f2"), 20_000).unwrap()["space"].is_string());
        // 2 spaces × 3 = 6 counted; a third needs 3 more of 7: it waits, though no space cap is set.
        let v = published_in(&p, &mut w, "f3", &url("f3"), 30_000).unwrap();
        assert_eq!(v["why"], "bug work counts 6 Claude processes (sessions, reviewers, towers), at most 7: a new bug space needs room for 3");
        let spaces: Vec<String> = w.at_work.iter().cloned().collect();
        // Each runs its session and tower (2 of its 3): a reviewer opens within its 3, with the cap full.
        for s in &spaces {
            w.procs.insert(s.clone(), 2);
        }
        let room = w.room(&load_from(&p), 31_000);
        assert_eq!((room.bug_sessions(), room.bug_processes()), (6, 4));
        assert_eq!(room.hold_for(&spaces[0]), None, "a reviewer within its space's 3 opens");
        // A 4th in one space (a second session, a second reviewer) needs room past the 3: 7 of 7 fits, 8 doesn't.
        w.procs.insert(spaces[0].clone(), 3);
        assert_eq!(w.room(&load_from(&p), 32_000).hold_for(&spaces[0]), None, "7 of at most 7");
        w.procs.insert(spaces[0].clone(), 4);
        assert_eq!(
            w.room(&load_from(&p), 33_000).hold_for(&spaces[1]).as_deref(),
            None,
            "the other space's reviewer is within its own 3, whatever the first runs"
        );
        assert!(w.room(&load_from(&p), 33_000).hold_for(&spaces[0]).is_some_and(|why| why.contains("would count 8 Claude processes")));
        // Memory tight: nothing new starts for bug work, within its 3 or not.
        w.memory = Some(crate::memory::fake_of("free=5"));
        w.limits.memory = Thresholds { pressure: Guard::Warning, min_free_percent: 15, max_swap_gb: 8 };
        assert!(w.room(&load_from(&p), 34_000).hold_for(&spaces[1]).is_some_and(|why| why.starts_with("memory is tight")));
        // The line's view says what is counted, of what, and what runs.
        let view = line_view(&load_from(&p), &w.room(&load_from(&p), 35_000), &p);
        assert_eq!((view["session_cap"].as_u64(), view["sessions"].as_u64(), view["processes"].as_u64()), (Some(7), Some(7), Some(6)));
    }

    #[test]
    fn bug_work_waits_for_room_on_the_disk_and_stops_no_tower_for_it() {
        let p = book_file("disk");
        four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 4, ..Default::default() }, ..Default::default() };
        crate::disk::tests::LEFT.set(Some(9.4));
        let v = published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!(v["queued"].as_bool(), Some(true), "{v}");
        let room = w.room(&load_from(&p), 11_000);
        let why = "the disk has 9.4 GB left, under 10";
        assert_eq!((room.full().as_deref(), room.hold_for("Shop › bug-cart").as_deref()), (Some(why), Some(why)));
        // Not memory: no idle tower of a bug space is stopped for it (that frees no disk).
        assert_eq!(room.tight(), None);
        let view = line_view(&load_from(&p), &room, &p);
        assert_eq!((view["full"].as_str(), view["disk"].as_str()), (Some(why), Some(why)));
        crate::disk::tests::LEFT.set(Some(12.0));
        assert_eq!(w.room(&load_from(&p), 12_000).full(), None);
        crate::disk::tests::LEFT.set(None);
    }

    /// A finding waiting in line for its space is told nothing that would
    /// wake it: a finder not in a turn isn't sent the line note (a turn in a
    /// ready bug space is bug work again); one in a turn is.
    #[test]
    fn the_line_note_never_wakes_an_idle_finder() {
        let p = book_file("idle-finder");
        let bugs = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, ..Default::default() }, ..Default::default() };
        assert!(published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap()["space"].is_string());
        let told = w.told.len();
        w.idle.insert(bugs[1].report.session.clone());
        let v = published_in(&p, &mut w, "f2", &url("f2"), 20_000).unwrap();
        assert_eq!((v["queued"].as_bool(), v["finder_told"].as_bool()), (Some(true), Some(false)));
        assert!(v["next"].as_str().unwrap().contains("isn't told, so it isn't woken for this"));
        assert_eq!(w.told.len(), told, "nothing sent to the idle finder");
        // The line itself still has it, and the record says it.
        assert_eq!(place_in_line(&load_from(&p), "f2"), Some(1));
        assert!(w.user.iter().any(|(t, _)| t.contains("waits in line for a space, number 1")));
        // A finder in a turn is told.
        let v = published_in(&p, &mut w, "f3", &url("f3"), 30_000).unwrap();
        assert_eq!(v["finder_told"].as_bool(), Some(true));
    }

    // ---- what is learned later ----

    /// A later report of the reset mail bug (f3 of `four_bugs`), or words
    /// added to it, by `name` of the space "admin".
    fn since(at: u64, added: bool, name: &str, what: &str, place: &str, evidence: &str) -> Later {
        let title = if added { "" } else { "Password reset mail links to the staging host" };
        let mut r = rep(title, what, if added { "" } else { "/w/shop-api" }, if place.is_empty() { &[] } else { std::slice::from_ref(&place) });
        (r.space, r.session, r.session_name, r.evidence) = ("admin".into(), format!("t-{name}"), name.into(), evidence.into());
        Later { at, added, report: r, ..Default::default() }
    }

    /// `tower finding report`, once the bug was judged off its goal.
    fn report_again(p: &Path, w: &mut Fake, l: &Later) -> Value {
        let (filed, kept) = file_in(p, l.report.clone(), l.at, |_| true, &Apart::default()).unwrap();
        let Filed::Again(f) = filed else { panic!("again, not new: {filed:?}") };
        again_in(p, w, &f, l, &kept, l.at).unwrap()
    }

    fn md(p: &Path, id: &str) -> String {
        std::fs::read_to_string(writeups_of(p).join(format!("{id}.md"))).unwrap()
    }

    /// Each part of `parts` stands in `text`, once, in this order.
    fn once_in_order(text: &str, parts: &[&str]) {
        let mut from = 0;
        for part in parts {
            assert_eq!(text.matches(part).count(), 1, "{part:?} once in {text}");
            let at = text.find(part).unwrap();
            assert!(at >= from, "{part:?} after the one before it in {text}");
            from = at;
        }
    }

    /// The four bugs published with room for no more than one space: f1 has it, f2 to f4 wait.
    fn three_in_line(name: &str) -> (PathBuf, Fake) {
        let p = book_file(name);
        let filed = four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
        for f in &filed {
            published_in(&p, &mut w, &f.id, &url(&f.id), 10_000).unwrap();
        }
        w.told.clear();
        (p, w)
    }

    /// 2026-12-24: two reports of bugs that waited in line were filed as
    /// found before, and what they said was thrown away: the space that took
    /// the bug up later never saw what was learned since.
    #[test]
    fn what_was_learned_while_a_bug_waited_reaches_the_session_of_its_space() {
        let (p, mut w) = three_in_line("since");
        // Found again by another session, with a place and evidence of its own.
        let v = report_again(&p, &mut w, &since(20_000, false, "ui", "The link is built from MAIL_HOST, which staging sets.", "src/config/hosts.ts:7", "A mail of today links to staging."));
        assert_eq!((v["filed"].as_str(), v["id"].as_str(), v["kept"].as_bool()), (Some("again"), Some("f3"), Some(true)));
        let kept_at = format!("Its words are kept with f3, under \"Learned since\" in {}.", writeups_of(&p).join("f3.md").display());
        assert!(v["next"].as_str().unwrap().contains(&kept_at), "{v}");
        // Found again by the session that found it first: its address was there, its words weren't.
        let mut own = since(30_000, false, "x", "It happens for invited users only.", "", "");
        (own.report.space, own.report.session, own.report.session_name) = ("checkout".into(), "t33".into(), "checkout-2".into());
        assert_eq!(report_again(&p, &mut w, &own)["kept"], true);
        // Added by its id: not judged, nothing opened, nobody told (it waits).
        let told = w.told.len();
        let v = add_in(&p, &mut w, " F3 ", since(40_000, true, "ops", "Cause: the worker reads the host once, at its start.", "src/worker/env.ts:12", ""), false).unwrap();
        assert_eq!((v["id"].as_str(), v["kept"].as_bool(), v["state"].as_str(), v["told"].is_null()), (Some("f3"), Some(true), Some("queued"), true));
        assert!(v["next"].as_str().unwrap().contains(&kept_at) && v["next"].as_str().unwrap().contains("it waits in line, and its space gets this with the write-up when it opens"), "{v}");
        assert_eq!((w.told.len(), w.launched.len(), load_from(&p).findings.len(), place_in_line(&load_from(&p), "f3")), (told, 1, 4, Some(2)));
        // All of it stands in the write-up, in order, each with when and by whom.
        let parts = [
            "## Learned since".to_string(),
            format!("### Seen again {}, by ui (t-ui) in the space \"admin\"", when(20_000)),
            "The link is built from MAIL_HOST, which staging sets.".into(),
            "Evidence: A mail of today links to staging.".into(),
            "- `src/config/hosts.ts:7`".into(),
            ", by checkout-2 (t33) in the space \"checkout\"\n".into(),
            "It happens for invited users only.".into(),
            format!("### Learned {}, by ops (t-ops)", when(40_000)),
            "Cause: the worker reads the host once, at its start.".into(),
            "- `src/worker/env.ts:12`".into(),
        ];
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        once_in_order(&md(&p, "f3"), &parts);
        // Its turn comes: its session is asked with all of it, and that the page may be older.
        w.at_work.clear();
        open_next_in(&p, &mut w, 50_000).unwrap();
        w.at_work.clear();
        assert_eq!(open_next_in(&p, &mut w, 60_000).unwrap().unwrap()["id"], "f3");
        let (_, asked) = w.launched.last().unwrap();
        once_in_order(asked, &parts);
        assert!(!w.told.iter().any(|(a, _)| a == "fix-f3") && untold(&p) == 0, "its ticket has it: not told once more");
        assert!(asked.contains(&format!("Its write-up: {} (that page may be older than the write-up below", url("f3"))), "{asked}");
        once_in_order(&md(&p, "f3"), &parts);
        assert!(md(&p, "f3").ends_with(&format!("\nArtifact: {}\n", url("f3"))));
        // Nothing learned: the ticket says nothing of an older page.
        assert!(!w.launched[0].1.contains("older") && !w.launched[0].1.contains("Learned since"), "{}", w.launched[0].1);
    }

    #[test]
    fn the_very_same_words_are_kept_once() {
        let (p, mut w) = three_in_line("same-words");
        let f3 = |p: &Path| load_from(p).findings[2].clone();
        // Word for word what it was filed with, line ends aside, by its own finder and by another.
        let mut same = f3(&p).report;
        same.what = same.what.replace(' ', "\n ");
        let before = md(&p, "f3");
        for (at, who) in [(20_000, "t33"), (21_000, "t50")] {
            same.session = who.into();
            let v = report_again(&p, &mut w, &Later { at, report: same.clone(), ..Default::default() });
            assert_eq!((v["kept"].as_bool(), v["artifact_older"].is_null()), (Some(false), true));
            assert!(v["next"].as_str().unwrap().contains("Every word of it stands in f3 already"), "{v}");
        }
        assert_eq!((f3(&p).later.len(), f3(&p).artifact_older, f3(&p).again.len()), (0, false, 1), "its second finder is listed all the same");
        assert_eq!(md(&p, "f3").split("\n## Found again by").next().unwrap(), before.as_str());
        // New evidence with words that stand there: kept whole, the old words not said twice.
        let mut more = since(30_000, false, "ui", &same.what, "src/auth/mail.ts:88", "The mail of the 3rd.");
        assert_eq!(report_again(&p, &mut w, &more)["kept"], true);
        assert_eq!(f3(&p).later[0].report.what, same.what, "kept as it was given");
        once_in_order(&md(&p, "f3"), &["The reset mail's link points at staging.", "- `src/auth/mail.ts:88`", "The mail of the 3rd."]);
        // A part of what was learned since, once more: nothing new.
        more.report.evidence = "The mail  of the 3rd.".into();
        more.added = true;
        let v = add_in(&p, &mut w, "f3", more, false).unwrap();
        assert_eq!((v["kept"].as_bool(), f3(&p).later.len()), (Some(false), 1));
    }

    #[test]
    fn a_space_at_work_on_it_is_told_in_one_line_and_no_other_is() {
        let (p, mut w) = three_in_line("told-since");
        let space = load_from(&p).findings[0].spun_to.clone();
        let words = |at: u64, what: &str| {
            let mut l = since(at, false, "ui", what, "src/invoice/money.ts:4", "Total: 12,00 EUR\nfor a shop in USD.");
            l.report.title = "Invoice PDF renders totals in the wrong currency".into();
            l
        };
        let to_fix = |w: &Fake| w.told.iter().filter(|(a, _)| a == "t90").map(|(_, t)| t.clone()).collect::<Vec<_>>();
        // f1's space is at work: its session gets the words, in one line, and where all of it is.
        let v = report_again(&p, &mut w, &words(20_000, "The currency is read from the server's locale."));
        assert_eq!((v["id"].as_str(), v["told"].as_str()), (Some("f1"), Some("t90")));
        assert!(v["next"].as_str().unwrap().contains(&format!("t90, which works on it in \"{space}\", is told in one line.")), "{v}");
        let line = to_fix(&w).remove(0);
        assert!(!line.contains('\n'), "{line}");
        for part in ["f1", "by ui (t-ui)", "The currency is read from the server's locale", "in src/invoice/money.ts:4", "Total: 12,00 EUR for a shop in USD", "f1.md"] {
            assert!(line.contains(part), "{part:?} in {line}");
        }
        // The same words again: not told again.
        report_again(&p, &mut w, &words(21_000, "The currency is read from the server's locale."));
        assert_eq!(to_fix(&w).len(), 1);
        // Added from that space itself: it knows.
        let mut own = since(22_000, true, "fix", "Only the total is wrong, the lines are right.", "", "");
        own.report.space = space.clone();
        let v = add_in(&p, &mut w, "f1", own, false).unwrap();
        assert_eq!((v["kept"].as_bool(), v["told"].is_null(), to_fix(&w).len()), (Some(true), true, 1));
        // The daemon takes no message: kept, and said that nobody was told.
        w.deaf = true;
        let v = add_in(&p, &mut w, "f1", since(23_000, true, "ops", "Refunds have it too.", "", ""), false).unwrap();
        assert_eq!((v["kept"].as_bool(), v["told"].is_null()), (Some(true), true));
        assert!(v["next"].as_str().unwrap().contains("No session is told: the message to t90"), "{v}");
        w.deaf = false;
        // Ready: kept, and not woken for it.
        w.ready.insert(space);
        let v = add_in(&p, &mut w, "f1", since(24_000, true, "ops", "Credit notes have it too.", "", ""), false).unwrap();
        assert_eq!((v["kept"].as_bool(), v["told"].is_null(), to_fix(&w).len()), (Some(true), true, 1));
        assert!(v["next"].as_str().unwrap().contains("No session is told: its space"), "{v}");
        assert_eq!(load_from(&p).findings[0].later.len(), 4);
    }

    #[test]
    fn what_comes_in_while_its_space_opens_is_told_to_its_session() {
        let p = book_file("meanwhile");
        four_bugs(&p);
        let mut w = Fake { meanwhile: Some((p.clone(), "f1".into(), since(11_000, true, "ops", "Refunds have it too.", "", ""))), ..Default::default() };
        published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert!(!w.launched[0].1.contains("Refunds have it too"));
        let told: Vec<&String> = w.told.iter().filter(|(a, _)| a == "fix-f1").map(|(_, t)| t).collect();
        assert!(told.len() == 1 && told[0].contains("Refunds have it too"), "{:?}", w.told);
        assert!(md(&p, "f1").contains("Refunds have it too.") && md(&p, "f1").ends_with(&format!("Artifact: {}\n", url("f1"))));
        // Nothing came in: its session is asked, and told nothing more.
        published_in(&p, &mut w, "f2", &url("f2"), 12_000).unwrap();
        assert!(!w.told.iter().any(|(a, _)| a == "fix-f2"));
    }

    /// What the session at work in the bug's space was told.
    fn to_fix(w: &Fake) -> Vec<String> {
        w.told.iter().filter(|(a, _)| a == "t90" || a == "fix-f1").map(|(_, t)| t.clone()).collect()
    }

    fn untold(p: &Path) -> usize {
        load_from(p).findings.iter().flat_map(|f| &f.later).filter(|l| l.untold).count()
    }

    /// The daemon was away for a moment: the words were kept, and the same
    /// command again said that every word stood there and told nobody.
    #[test]
    fn a_line_nobody_took_goes_out_with_the_next_one_or_the_same_command() {
        let (p, mut w) = three_in_line("untold");
        let space = load_from(&p).findings[0].spun_to.clone();
        let add = |w: &mut Fake, at: u64, what: &str| add_in(&p, w, "f1", since(at, true, "ops", what, "", ""), false).unwrap();
        w.deaf = true;
        let v = add(&mut w, 20_000, "Refunds have it too.");
        assert_eq!((v["kept"].as_bool(), v["told"].is_null(), untold(&p)), (Some(true), true, 1));
        assert!(v["next"].as_str().unwrap().contains("It goes out with what is learned next, or when this is run again."), "{v}");
        // Still away: still to be told.
        assert_eq!((add(&mut w, 21_000, "Refunds have it too.")["kept"].as_bool(), untold(&p)), (Some(false), 1));
        // The same command once it is back: told, once.
        w.deaf = false;
        let v = add(&mut w, 22_000, "Refunds have it too.");
        assert_eq!((v["kept"].as_bool(), v["told"].as_str(), untold(&p), load_from(&p).findings[0].later.len()), (Some(false), Some("t90"), 0, 1));
        assert!(v["next"].as_str().unwrap().contains("nothing was added. t90, which works on it in") && v["next"].as_str().unwrap().contains("is told in one line what was learned before and hadn't reached it."), "{v}");
        assert!(to_fix(&w).len() == 1 && to_fix(&w)[0].contains("Refunds have it too"), "{:?}", w.told);
        assert!(!std::fs::read_to_string(&p).unwrap().contains("untold"), "a file with nothing to tell has not a word of it");
        assert!(add(&mut w, 23_000, "Refunds have it too.")["told"].is_null());
        assert_eq!(to_fix(&w).len(), 1);
        // With the next one: both in one line, in order, each once.
        w.deaf = true;
        add(&mut w, 24_000, "Credit notes have it too.");
        w.deaf = false;
        let v = add(&mut w, 25_000, "Only the total is wrong.");
        assert!(v["next"].as_str().unwrap().contains("is told in one line, with what was learned before and hadn't reached it."), "{v}");
        assert_eq!((to_fix(&w).len(), untold(&p)), (2, 0));
        once_in_order(&to_fix(&w)[1], &["Credit notes have it too", "Only the total is wrong"]);
        assert!(!to_fix(&w)[1].contains("Refunds"), "{:?}", to_fix(&w));
        // Its space was ready: told once it is at work again, also when what comes next comes from there.
        w.ready.insert(space.clone());
        add(&mut w, 26_000, "Drafts have it too.");
        assert_eq!((to_fix(&w).len(), untold(&p)), (2, 1));
        w.ready.clear();
        let mut own = since(27_000, true, "fix", "The renderer has the currency fixed.", "", "");
        own.report.space = format!(" {}", space.to_uppercase());
        let v = add_in(&p, &mut w, "f1", own, false).unwrap();
        assert_eq!((v["kept"].as_bool(), v["told"].as_str(), untold(&p)), (Some(true), Some("t90"), 0));
        assert!(v["next"].as_str().unwrap().contains("is told in one line what was learned before and hadn't reached it."), "{v}");
        assert!(to_fix(&w)[2].contains("Drafts have it too") && !to_fix(&w)[2].contains("The renderer"), "{:?}", to_fix(&w));
        // The command was ended between keeping the words and telling them.
        update_at(&p, |b| learn(&mut b.findings[0], since(28_000, true, "ops", "Since the 3rd.", "", "")));
        add(&mut w, 29_000, "Since the 3rd.");
        assert!(to_fix(&w).len() == 4 && to_fix(&w)[3].contains("Since the 3rd"), "{:?}", to_fix(&w));
        // Another command told it between this one's look and its turn: nothing goes out.
        assert!(tell_space(&p, &mut w, "f1", None).unwrap_err().contains("another command has just told"));
        assert_eq!(to_fix(&w).len(), 4);
        // And words are kept whether that has been told by then or not.
        let mut f = load_from(&p).findings[0].clone();
        f.later[0].untold = true;
        assert!(saved(&p, &f).is_ok());
        f.later[0].report.what += " And more.";
        assert!(saved(&p, &f).is_err());
        // What waits in line has nobody to tell: its ticket has it.
        add_in(&p, &mut w, "f3", since(30_000, true, "ops", "It began with the last release.", "", ""), false).unwrap();
        assert_eq!(untold(&p), 0);
    }

    /// A bug reported again while the daemon was away: the command fails
    /// (its finder isn't told), and run again it tells both.
    #[test]
    fn a_report_nobody_was_told_of_is_told_when_it_is_made_again() {
        let (p, mut w) = three_in_line("untold-report");
        let mut l = since(20_000, false, "ui", "The currency is read from the server's locale.", "", "");
        l.report.title = "Invoice PDF renders totals in the wrong currency".into();
        w.deaf = true;
        let (Filed::Again(f), kept) = file_in(&p, l.report.clone(), l.at, |_| true, &Apart::default()).unwrap() else { panic!("again") };
        assert!(again_in(&p, &mut w, &f, &l, &kept, l.at).is_err());
        w.deaf = false;
        l.at = 21_000;
        assert_eq!(report_again(&p, &mut w, &l)["told"], "t90");
        assert_eq!((to_fix(&w).len(), w.told.iter().filter(|(a, _)| a == "t-ui").count(), untold(&p)), (1, 1, 0));
    }

    /// What came in while its space opened, and its session didn't take.
    #[test]
    fn what_a_new_space_didnt_take_is_told_later() {
        let p = book_file("untold-opening");
        four_bugs(&p);
        let l = since(11_000, true, "ops", "Refunds have it too.", "", "");
        let mut w = Fake { deaf: true, meanwhile: Some((p.clone(), "f1".into(), l.clone())), ..Default::default() };
        published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert_eq!(untold(&p), 1);
        w.deaf = false;
        add_in(&p, &mut w, "f1", l, false).unwrap();
        assert!(to_fix(&w).len() == 1 && to_fix(&w)[0].contains("Refunds have it too") && untold(&p) == 0, "{:?}", w.told);
        // Taken: told once, and no more.
        w.meanwhile = Some((p.clone(), "f2".into(), since(12_000, true, "ops", "Since the 3rd.", "", "")));
        published_in(&p, &mut w, "f2", &url("f2"), 12_000).unwrap();
        assert_eq!((w.told.iter().filter(|(a, t)| a == "fix-f2" && t.contains("Since the 3rd")).count(), untold(&p)), (1, 0));
    }

    #[test]
    fn several_at_once_are_each_told_once() {
        let (p, w) = three_in_line("at-once");
        let told: Vec<String> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..8)
                .map(|i| {
                    let (p, mut w) = (p.clone(), Fake { at_work: w.at_work.clone(), ..Default::default() });
                    s.spawn(move || {
                        for n in 0..3 {
                            let v = add_in(&p, &mut w, "f1", since(20_000 + n, true, "ops", &format!("Seen on host-{i}-{n}-."), "", ""), false).unwrap();
                            assert_eq!(v["kept"], true, "{v}");
                        }
                        to_fix(&w)
                    })
                })
                .collect();
            runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
        });
        for (i, n) in (0..8).flat_map(|i| (0..3).map(move |n| (i, n))) {
            assert_eq!(told.iter().map(|t| t.matches(&format!("host-{i}-{n}-")).count()).sum::<usize>(), 1, "host-{i}-{n} in {told:?}");
        }
        assert_eq!((load_from(&p).findings[0].later.len(), untold(&p)), (24, 0));
    }

    /// A space's name is free again once the space is gone: what is learned
    /// of the first finding is nothing for the session of the second one's.
    #[test]
    fn a_name_given_again_is_the_last_findings_space() {
        let (p, mut w) = three_in_line("name-again");
        let space = load_from(&p).findings[0].spun_to.clone();
        let spun = |i: usize, name: &str, at: u64| update_at(&p, |b| (b.findings[i].state, b.findings[i].spun_to, b.findings[i].opened_at) = ("spun-out".into(), name.into(), at));
        let add = |w: &mut Fake, id: &str, at: u64, what: &str| add_in(&p, w, id, since(at, true, "ops", what, "", ""), false).unwrap();
        spun(1, &format!("{} ", space.to_uppercase()), 30_000);
        let v = add(&mut w, "f1", 40_000, "Refunds have it too.");
        assert_eq!((v["kept"].as_bool(), v["told"].is_null(), to_fix(&w).len()), (Some(true), true, 0));
        let says = format!("No session is told: its space \"{space}\" has closed, and the space of that name works on f2 now. If the bug is still there, report it with --not-same f1");
        assert!(v["next"].as_str().unwrap().contains(&says), "{v}");
        // Also not when the second one's session says it: it doesn't work on the first.
        let mut own = since(41_000, true, "fix", "Seen while I looked at the index.", "", "");
        own.report.space = space.clone();
        assert!(add_in(&p, &mut w, "f1", own, false).unwrap()["next"].as_str().unwrap().contains(&says));
        // The second one's is told, of its own.
        w.at_work.insert(load_from(&p).findings[1].spun_to.clone());
        assert_eq!(add(&mut w, "f2", 42_000, "Umlauts are dropped too.")["told"], "t90");
        assert!(to_fix(&w).len() == 1 && to_fix(&w)[0].contains("Umlauts") && !to_fix(&w)[0].contains("Refunds"), "{:?}", to_fix(&w));
        // The last is the one that opened last, not the one filed last; of two that don't say when, the one filed last.
        spun(0, &space, 50_000);
        assert_eq!(add(&mut w, "f1", 60_000, "Credit notes have it too.")["told"], "t90");
        spun(0, &space, 0);
        spun(1, &space, 0);
        assert!(add(&mut w, "f1", 61_000, "Drafts have it too.")["told"].is_null());
        assert_eq!(add(&mut w, "f2", 62_000, "Ligatures too.")["told"], "t90");
        // One that waits in line has no space, whatever its field says.
        update_at(&p, |b| (b.findings[2].spun_to, b.findings[2].opened_at) = (space.clone(), 90_000));
        assert_eq!(add(&mut w, "f2", 63_000, "Digits too.")["told"], "t90");
    }

    #[test]
    fn what_a_space_is_told_is_one_line_whatever_its_parts_have() {
        for br in ["\n", "\r", "\r\n", "\u{2028}", "\u{85}", "\u{b}"] {
            let p = book_file("one-line");
            four_bugs(&p);
            update_at(&p, |b| b.findings[0].report.title = format!("Invoice PDF{br}renders totals"));
            let part = |name: &str| format!("{name}-a{br}{name}-b");
            let l = |at: u64| {
                let report = Report {
                    title: part("title"),
                    what: part(&format!("what{at}")),
                    repo: part("repo"),
                    places: vec![part("place")],
                    repro: part("repro"),
                    evidence: part("evidence"),
                    space: part("space"),
                    session: part("address"),
                    session_name: part("name"),
                };
                Later { at, added: true, report, ..Default::default() }
            };
            // To a space that has just opened, and to one at work.
            let mut w = Fake { meanwhile: Some((p.clone(), "f1".into(), l(11_000))), ..Default::default() };
            published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
            add_in(&p, &mut w, "f1", l(20_000), false).unwrap();
            let lines = to_fix(&w);
            let more: Vec<&String> = lines.iter().filter(|t| t.starts_with("More about")).collect();
            assert_eq!(more.len(), 2, "{lines:?}");
            for t in &more {
                assert!(!t.contains(|c: char| c.is_control() || c == '\u{2028}'), "{t:?}");
                for name in ["address", "name", "space"] {
                    assert!(t.contains(&format!("{name}-a {name}-b")), "{name} in {t:?}");
                }
                assert!(t.contains("Invoice PDF renders totals"), "{t:?}");
            }
            for name in ["title", "what11000", "place", "repro", "evidence"] {
                assert!(more[0].contains(&format!("{name}-a {name}-b")), "{name} in {:?}", more[0]);
            }
            // And who said it is one line in the write-up.
            assert_eq!(md(&p, "f1").lines().filter(|t| t.starts_with("### Learned") && t.ends_with("in the space \"space-a space-b\"")).count(), 2);
        }
    }

    /// A ready space can have much to be told once it is at work again.
    #[test]
    fn the_more_there_is_to_tell_the_less_of_each() {
        let (p, mut w) = three_in_line("much");
        let space = load_from(&p).findings[0].spun_to.clone();
        let long = |i: u64| since(20_000 + i, true, "ops", &format!("Case-{i}- {}", "and so on ".repeat(100)), "", "");
        add_in(&p, &mut w, "f1", long(0), false).unwrap();
        w.ready.insert(space);
        for i in 1..=30 {
            add_in(&p, &mut w, "f1", long(i), false).unwrap();
        }
        w.ready.clear();
        add_in(&p, &mut w, "f1", long(30), false).unwrap();
        let lines = to_fix(&w);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].chars().count() > 700 && lines[1].chars().count() < 7_000, "{} {}", lines[0].chars().count(), lines[1].chars().count());
        for i in 1..=30 {
            assert_eq!(lines[1].matches(&format!("Case-{i}-")).count(), 1, "{i} in {}", lines[1]);
        }
    }

    #[test]
    fn an_artifact_older_than_its_write_up_says_so_until_it_is_published_again() {
        let (p, mut w) = three_in_line("older");
        let older = |p: &Path, i: usize| load_from(p).findings[i].artifact_older;
        drop_from_line_at(&p, "f4");
        for (i, id) in [(0, "f1"), (2, "f3"), (3, "f4")] {
            let v = add_in(&p, &mut w, id, since(20_000, true, "ops", "It began with the last release.", "", ""), false).unwrap();
            assert_eq!((v["artifact_older"].as_bool(), older(&p, i)), (Some(true), true), "{id}");
            assert!(v["next"].as_str().unwrap().contains(&format!("run `tower finding published {id} --url {}`", url(id))), "{v}");
        }
        assert!(!older(&p, 1), "f2 as it was");
        // Another page of it, by another tower: the finding keeps its own, and stays as it is.
        published_in(&p, &mut w, "f1", "https://claude.ai/artifact/other", 25_000).unwrap();
        assert_eq!((load_from(&p).findings[0].url.clone(), older(&p, 0)), (url("f1"), true));
        // Published again under the same link (its page made anew), at work, in line or dropped.
        let (told, user, launched, before) = (w.told.len(), w.user.len(), w.launched.len(), load_from(&p));
        for (i, id) in [(0, "f1"), (2, "f3"), (3, "f4")] {
            let v = published_in(&p, &mut w, id, &url(id), 30_000).unwrap();
            assert!(v["next"].as_str().unwrap().contains("counts as up to date with its write-up again"), "{v}");
            let mut was = before.findings[i].clone();
            was.artifact_older = false;
            assert_eq!(load_from(&p).findings[i], was, "nothing else of it changed");
        }
        assert_eq!((w.told.len(), w.user.len(), w.launched.len()), (told, user, launched), "nothing opened, nobody told");
        // And once more: as before.
        assert!(published_in(&p, &mut w, "f1", &url("f1"), 31_000).unwrap()["next"].as_str().unwrap().contains("Already spun out"));
    }

    fn drop_from_line_at(p: &Path, id: &str) {
        update_at(p, |b| drop_from_line(b, id, 15_000)).unwrap();
    }

    /// The page of a finding published for the first time may be from
    /// before the words that came in after it was filed.
    #[test]
    fn a_first_publish_after_more_was_learned_asks_for_a_look() {
        let p = book_file("first-older");
        four_bugs(&p);
        let mut w = Fake { limits: Limits { spaces: 1, sessions: 0, ..Default::default() }, ..Default::default() };
        for id in ["f1", "f2"] {
            add_in(&p, &mut w, id, since(5_000, true, "ops", "It began with the last release.", "", ""), false).unwrap();
        }
        let opened = published_in(&p, &mut w, "f1", &url("f1"), 10_000).unwrap();
        assert!(opened["artifact"].as_str().unwrap().contains("Words came in after it was filed"), "{opened}");
        assert!(w.launched[0].1.contains("that page may be older"));
        let queued = published_in(&p, &mut w, "f2", &url("f2"), 10_000).unwrap();
        assert!(queued["next"].as_str().unwrap().contains("Words came in after it was filed"), "{queued}");
        published_in(&p, &mut w, "f2", &url("f2"), 11_000).unwrap();
        assert!(!load_from(&p).findings[1].artifact_older);
        let plain = published_in(&p, &mut w, "f3", &url("f3"), 12_000).unwrap();
        assert!(plain["next"].as_str().unwrap().contains("Don't publish it again or launch it yourself, and say nothing"), "{plain}");
    }

    /// A finding as the towers before `later` had it.
    #[derive(Debug, Default, PartialEq, Deserialize)]
    #[serde(default)]
    struct Before {
        id: String,
        report: Report,
        at: u64,
        state: String,
        publishing_at: u64,
        url: String,
        spun_to: String,
        again: Vec<String>,
        follows: String,
        follows_space: String,
        follows_url: String,
        not_same: Vec<String>,
        queued_at: u64,
        queue_rank: u64,
        dropped_at: u64,
        opened_at: u64,
        open_error: String,
        open_tries: u32,
    }

    #[test]
    fn an_old_file_reads_as_before_and_an_older_tower_reads_a_new_one() {
        let (p, mut w) = three_in_line("old-file");
        // Nothing learned: the file has not a word of it, so it is an old one.
        let old = std::fs::read_to_string(&p).unwrap();
        assert!(!old.contains("\"later\"") && !old.contains("artifact_older"), "{old}");
        let read = load_from(&p);
        assert_eq!((read.findings.len(), read.findings.iter().all(|f| f.later.is_empty() && !f.artifact_older)), (4, true));
        assert_eq!(serde_json::to_string_pretty(&read).unwrap(), old, "read and written: the same file");
        // Learned since: an older tower has every finding, and all it knows of each.
        let was: Vec<Before> = serde_json::from_value(serde_json::from_str::<Value>(&old).unwrap()["findings"].clone()).unwrap();
        for id in ["f1", "f3"] {
            add_in(&p, &mut w, id, since(20_000, true, "ops", "It began with the last release.", "src/a.ts:1", "log"), false).unwrap();
        }
        let new = std::fs::read_to_string(&p).unwrap();
        assert!(new.contains("\"later\"") && new.contains("\"artifact_older\": true"));
        let reads: Vec<Before> = serde_json::from_value(serde_json::from_str::<Value>(&new).unwrap()["findings"].clone()).unwrap();
        assert_eq!(reads, was);
        assert_eq!(reads.iter().map(|f| (f.id.as_str(), f.state.as_str())).collect::<Vec<_>>(), [("f1", "spun-out"), ("f2", "queued"), ("f3", "queued"), ("f4", "queued")]);
    }

    #[test]
    fn words_that_couldnt_be_written_are_not_said_to_be_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (p, mut w) = three_in_line("unwritten");
        let dir = p.parent().unwrap().to_path_buf();
        let mode = |m: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
        let l = since(20_000, false, "ui", "The link is built from MAIL_HOST.", "", "");
        mode(0o555);
        let added = add_in(&p, &mut w, "f3", l.clone(), false);
        let filed = file_in(&p, l.report.clone(), l.at, |_| true, &Apart::default());
        mode(0o755);
        for e in [added.unwrap_err(), filed.unwrap_err()] {
            assert!(format!("{e:#}").contains("nothing of this was kept with f3, run it again"), "{e:#}");
        }
        assert!(load_from(&p).findings[2].later.is_empty());
        // The book took it, its write-up file didn't: said, and where all of it is.
        let v = crate::save::tests::with_room(10, || add_in(&p, &mut w, "f3", l, false)).unwrap();
        assert_eq!((v["kept"].as_bool(), load_from(&p).findings[2].later.len()), (Some(true), 1));
        assert!(v["next"].as_str().unwrap().contains("couldn't be written") && v["next"].as_str().unwrap().contains("`tower finding show f3` has all of it"), "{v}");
    }

    #[test]
    fn adding_needs_words_and_a_finding_and_a_dry_run_changes_nothing() {
        let (p, mut w) = three_in_line("add");
        let old = std::fs::read_to_string(&p).unwrap();
        let l = since(20_000, true, "ops", "It began with the last release.", "", "");
        let e = add_in(&p, &mut w, "f3", since(20_000, true, "ops", " ", "", ""), false).unwrap_err();
        assert!(e.to_string().starts_with("say what was learned about f3"), "{e}");
        assert!(add_in(&p, &mut w, "f9", l.clone(), false).unwrap_err().to_string().contains("no finding f9"));
        let v = add_in(&p, &mut w, "f3", l.clone(), true).unwrap();
        assert_eq!((v["dry_run"].as_bool(), v["kept"].as_bool()), (Some(true), Some(true)));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), old);
        assert!(!md(&p, "f3").contains("last release"));
        // A place alone is something.
        assert_eq!(add_in(&p, &mut w, "f3", since(20_000, true, "ops", "", "src/auth/mail.ts:120", ""), false).unwrap()["kept"], true);
        // Its place among the others is when it was seen, not when it was added.
        add_in(&p, &mut w, "f3", l, false).unwrap();
        add_in(&p, &mut w, "f3", since(12_000, true, "ops", "Seen first on the 2nd.", "", ""), false).unwrap();
        once_in_order(&md(&p, "f3"), &["Seen first on the 2nd.", "src/auth/mail.ts:120", "It began with the last release."]);
    }

    #[test]
    fn who_learned_it_and_when() {
        let look = |a: &str| (format!("name-of-{a}"), format!("space-of-{a}"));
        let who = |from: Option<&str>, space: Option<&str>, past: bool| who_adds(from, space, past, Some("t2".into()), look);
        let is = |s: &str, a: &str, n: &str| (s.to_string(), a.to_string(), n.to_string());
        assert_eq!(who(None, None, false), is("space-of-t2", "t2", "name-of-t2"), "whoever runs it");
        assert_eq!(who(Some("t9"), None, false), is("space-of-t9", "t9", "name-of-t9"));
        // Of another day: that address may be another session's by now.
        assert_eq!(who(Some("t9"), None, true), is("", "t9", ""));
        assert_eq!(who(Some("t9"), Some("shop"), false), is("shop", "t9", ""));
        assert_eq!(who(Some("api (t9)"), Some("shop \u{203a} bug-a"), true), is("shop \u{203a} bug-a", "t9", "api"));
        assert_eq!(who_adds(None, None, false, None, look), is("", "", ""), "a plain shell");
        // The time as the write-up has it.
        let at = at_ms("2026-11-16 19:40").unwrap();
        assert_eq!((when(at).as_str(), at_ms(" 2026-11-16T19:40 ")), ("2026-11-16 19:40", Some(at)));
        for no in ["", "2026-11-16", "19:40", "2026-13-01 10:00", "2026-11-31 10:00", "2026-11-16 25:00", "2026-11-16 10:00:00", "yesterday 10:00"] {
            assert_eq!(at_ms(no), None, "{no:?}");
        }
    }

    #[test]
    fn the_session_at_work_in_a_space_is_neither_its_tower_nor_a_reviewer() {
        use crate::missions::{Mission, State};
        let row = |address: &str, name: &str, status: &str, turn: u64, place: &str| crate::hc::Row {
            address: address.into(),
            agent: "claude-code".into(),
            live: true,
            status: Some(status.into()),
            turn: Some(turn),
            place: format!("{place} / tab"),
            name: Some(name.to_string()).filter(|n| !n.is_empty()),
            ..Default::default()
        };
        let bug = "shop \u{203a} bug-mail";
        let mut list = vec![
            row("t1", "tower-shop-bug-mail", "working", 90, bug),
            row("t2", "shop-review-api-3", "working", 80, bug),
            row("t3", "", "idle", 2, bug),
            row("t4", "", "idle", 7, bug),
            row("t5", "", "working", 99, "shop"),
        ];
        let reviewers = [(bug.to_string(), "t2".to_string())];
        let mut s = crate::spaces::Spaces::default();
        s.missions.insert(bug.into(), Mission::born(1));
        let works = |s: &crate::spaces::Spaces, list: &[crate::hc::Row]| works_in(s, Some(list), &reviewers, bug);
        assert_eq!(works(&s, &list), Ok("t4".into()), "the one with the most turns");
        list[2].status = Some("working".into());
        assert_eq!(works(&s, &list), Ok("t3".into()), "one in a turn first");
        assert!(works(&s, &list[..2]).unwrap_err().contains("no session runs in its space"));
        assert!(works_in(&s, None, &reviewers, bug).unwrap_err().contains("couldn't be listed"));
        // Ready or quiet: not woken. Closed: nobody works on it, and what to do then.
        for (state, says) in [(State::Ready, "is ready"), (State::Quiet, "is quiet"), (State::Closed, "report it (tower finding report)")] {
            s.missions.get_mut(bug).unwrap().state = state;
            assert!(works(&s, &list).unwrap_err().contains(says), "{state:?}");
        }
    }
}
