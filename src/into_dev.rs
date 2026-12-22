//! What still holds a reviewed PR's merge into dev, and what is followed
//! after it (`docs/quiet-tower.md`, "Merges into dev").
//!
//! The user's rule (2026-12-22, wider the same day: "you should be able to
//! merge more prs without me"): the tower merges every PR into dev whose
//! reviewer agrees and whose CI passes, except what stays theirs: a
//! database migration, secrets, money, deleting data, a merge that by itself
//! changes production or anything outside dev, a break of code nobody has
//! adapted, or a hold they set. Into main or prod: always theirs.
//!
//! - **Flags** (`stands`): each reason a PR's score found (`prscore::Score`)
//!   has a source: a word of its title, a file's path, the search for
//!   dependents, or what its plan declares. The PR's reviewer rules on each
//!   (`tower review flag <pr> <kind> … "<reason>"`), and its ruling
//!   (`Ruling`) is kept beside the score, which is read again at every look,
//!   with the commit it was made at. A push asks again. It says that the diff
//!   doesn't do that (`clear`), that it does (`real`: the user's), or that it
//!   does and may go in: an auth change it `checked` itself, naming what; an
//!   infrastructure or deploy change whose merge is `dev-only` (`vouch`).
//!   A migration, secrets, money and deleted data have no such third answer,
//!   and one of those the plan declares is no guess to clear. An item of the
//!   plan's escalate list in words the tower doesn't know is the reviewer's,
//!   with a line of its own (`Line`): an item without one is the user's.
//! - **Breaks** (`Stand::With`, `group`): the reviewer says that nothing that
//!   uses it breaks (`tower impact <pr> clean`), or nothing does once other
//!   PRs are in (`tower impact <pr> adapted --by <pr>`): the tower merges
//!   those first, once all of them are ready.
//! - **Checks only dev can run** (`prscore::AFTER`): said so by the plan
//!   (`"when": "after_merge"`, `"why"`) or by the PR's session, with why (`claim`).
//!   They don't hold the merge. A check that runs on any checkout can't be
//!   put off so, and the reviewer can take a claim back (`tower review holds`).
//! - **After the merge** (`Follow`, `step`): once dev has the change, the
//!   PR's session is asked to run them there and report; one that fails is
//!   fixed or reverted by it, and a second failure, one it can't run, and no
//!   answer go to its space's tower, once.
//!
//! This file has no side effects; `daemon::automerge` runs it.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::prs::Pr;
use crate::prscore::{self, Check};

/// The reviewer's word on one kind of flag of a PR.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ruling {
    /// The flag's kind (`infrastructure`, `auth`, …).
    pub kind: String,
    /// The PR really does that; false: only a word or a path said so.
    pub real: bool,
    /// It does, and its reviewer vouches for its merge into dev all the same:
    /// `checked` or `dev-only` (`vouch`). Empty: it doesn't.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub vouched: String,
    pub reason: String,
    /// Its line on each item of the plan's escalate list (`escalate` only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Line>,
    /// The reviewer's address.
    pub by: String,
    /// The head commit it was made at: it counts at that one only.
    pub sha: String,
    pub at_ms: u64,
}

/// Why an item of a plan's escalate list isn't the user's, by the PR's reviewer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    pub item: String,
    pub why: String,
}

/// Where that line goes in the command the reviewer is given (`how`); left as it is, it says nothing.
const FILL_IN: &str = "<why it is none of these>";

/// What none of those items may be about, as the reviewer is told.
pub const NONE_OF: &str = "money, customers, data, access, law";

/// The user said to wait with a PR's merge: it stands until they say go.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Held {
    pub words: String,
    /// `mac`, `phone:<device>`, a tower that heard them say so; `deploys`:
    /// they said to wait with dev deploys, and a merge into dev may start one;
    /// `dev`: the tower itself, on a revert nobody needs.
    pub by: String,
    pub at_ms: u64,
    /// Put on it with its merge card: letting the card go ends it. (One said
    /// of the PR itself stays until they let the PR go.)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub card: bool,
}

/// `Held::by` of a hold that follows the user's word on dev deploys.
pub const BY_DEPLOYS: &str = "deploys";

/// Where a flag comes from.
pub const WORD: &str = "word";
pub const PATH: &str = "path";
pub const SEARCH: &str = "search";
pub const PLAN: &str = "plan";

impl Held {
    /// Why its merge waits, as its card and the merge's warnings say it.
    pub fn line(&self) -> String {
        match (self.by.as_str(), self.words.trim()) {
            (BY_DEPLOYS, w) => format!("it waits with the dev deploys: {w}"),
            (_, "") => "you put it on hold".into(),
            (_, w) => format!("you put it on hold: \u{201c}{w}\u{201d}"),
        }
    }
}

/// The kinds that stay the user's when they are real. New dependencies
/// aren't among them.
pub fn is_users(kind: &str) -> bool {
    kind != "dependencies"
}

/// The kinds only the user decides when the PR does them, whoever vouches.
const ALWAYS_USERS: &[&str] = &["migration", "secrets", "money", "customers", "data"];

/// Its reviewer looked at the auth change itself, and names what it checked.
pub const CHECKED: &str = "checked";
/// The merge changes nothing outside dev, whatever the code is for.
pub const DEV_ONLY: &str = "dev-only";

/// How a reviewer vouches for a real change of `kind`, so that the tower
/// merges it into dev; None: it can't, the user decides.
pub fn vouch(kind: &str) -> Option<&'static str> {
    match kind {
        "auth" | "security" | "escalate" => Some(CHECKED),
        "infrastructure" | "deploy" => Some(DEV_ONLY),
        _ => None,
    }
}

/// Where a reason comes from, for a score from before that was kept:
/// quoted words, a file's path, else what the plan declares.
pub fn source_of(reason: &str) -> &'static str {
    let inner = reason.split_once(" (").map(|(_, r)| r.trim_end_matches(')')).unwrap_or("");
    if inner.starts_with('\u{201c}') {
        return WORD;
    }
    let first = inner.split(" and ").next().unwrap_or("").split(": ").next().unwrap_or("").trim();
    let pathlike = !first.is_empty() && !first.contains(' ') && (first.contains('/') || first.contains('.'));
    // A name in a repo's root with no dot and no folder.
    let bare = matches!(first, "Dockerfile" | "Jenkinsfile" | "Procfile" | "Gemfile" | "Podfile" | "Pipfile");
    if pathlike || bare { PATH } else { PLAN }
}

/// How one flag of a PR stands with its merge into dev.
#[derive(Debug, Clone, PartialEq)]
pub enum Stand {
    /// It holds nothing: not on the user's list, or its reviewer cleared it or vouches for it (why).
    Free(String),
    /// The user's: the reviewer confirmed it, or the plan declares it.
    Users(String),
    /// Its reviewer hasn't ruled on it at this commit.
    Unruled(String),
    /// A break these PRs adapt, as its reviewer says (why): it goes in once they do.
    With(Vec<String>, String),
}

/// Each flag of `pr`'s score and how it stands: (kind, stand).
pub fn stands(pr: &Pr) -> Vec<(String, Stand)> {
    let Some(s) = &pr.score else { return vec![] };
    let mut out: Vec<(String, Stand)> = s.flags.iter().zip(&s.reasons).map(|(kind, reason)| (kind.clone(), stand(pr, kind, reason, from_of(s, kind, reason)))).collect();
    // What its reviewer found that the tower didn't: no flag says it, so its rulings do.
    for r in pr.rulings.iter().rev().filter(|r| is_users(&r.kind)) {
        if out.iter().any(|(k, _)| *k == r.kind) {
            continue;
        }
        let what = prscore::kind_words(&r.kind);
        out.push((
            r.kind.clone(),
            match (r.real, !r.sha.is_empty() && r.sha == pr.head_sha) {
                (true, true) if vouch(&r.kind) == Some(r.vouched.as_str()) => Stand::Free(r.reason.clone()),
                (true, true) => Stand::Users(format!("{what}, found by its reviewer: {}", r.reason)),
                (true, false) => Stand::Unruled(format!("{what}{}", before(r))),
                (false, _) => Stand::Free(String::new()),
            },
        ));
    }
    out
}

/// Where a flag of `s` comes from.
fn from_of<'a>(s: &'a prscore::Score, kind: &str, reason: &str) -> &'a str {
    s.from.get(kind).map(String::as_str).unwrap_or(if kind == "breaking" && s.from_impact { SEARCH } else { source_of(reason) })
}

/// What a reviewer is told of a ruling "real" made at an earlier commit.
fn before(r: &Ruling) -> String {
    let how = match r.vouched.as_str() {
        "" => String::new(),
        v => format!(" ({v})"),
    };
    format!("; a reviewer found it real{how} at {}: {}", r.sha.chars().take(7).collect::<String>(), r.reason)
}

/// A PR that adds or changes a migration file, as it is now: the user's,
/// and no reviewer's word changes that.
fn migration_file(kind: &str, from: &str, reason: &str) -> bool {
    kind == "migration" && from == PATH && !reason.ends_with(prscore::GONE)
}

/// The kinds a reviewer rules on, or adds.
fn ruled_kinds() -> Vec<&'static str> {
    prscore::kinds().filter(|k| is_users(k) && !matches!(*k, "breaking" | "escalate")).collect()
}

/// What its reviewer is told whatever the tower found: its words and file names see little.
pub fn add_line(pr: &Pr, tower: &str) -> String {
    format!(
        "The tower finds these by words and file names only. When the diff does one it didn't find, say so before you agree, in the same words: {tower} review flag {} <{}> real \"<why, from the diff>\" (auth and security: or checked; infrastructure and deploy: or dev-only).",
        pr.key(),
        ruled_kinds().join("|")
    )
}

fn stand(pr: &Pr, kind: &str, reason: &str, from: &str) -> Stand {
    if !is_users(kind) {
        return Stand::Free(String::new());
    }
    // Nobody can vouch for files nobody listed.
    if kind == prscore::UNLISTED {
        return Stand::Users(reason.to_string());
    }
    // What its plan put on the escalate list in words the tower doesn't know: item by item. One
    // its reviewer has no line on is the user's, also when a later look at the plan brought it.
    if kind == "escalate" {
        let items = pr.score.as_ref().map(|s| s.judged()).unwrap_or_default();
        return match ruling(pr, kind) {
            _ if items.is_empty() => Stand::Users(format!("{reason}, from before its items were kept one by one")),
            None => Stand::Unruled(reason.to_string()),
            Some(r) if r.real && r.vouched != CHECKED => Stand::Users(format!("{reason}, confirmed by its reviewer: {}", r.reason)),
            Some(r) => match items.iter().find(|i| !r.lines.iter().any(|l| l.item == **i)) {
                Some(i) => Stand::Users(format!("{reason}; its reviewer has no line on \u{201c}{i}\u{201d}")),
                None => Stand::Free(r.reason.clone()),
            },
        };
    }
    // A break is ruled on by compiling or running the code that uses it (`tower impact`), one its
    // plan declares too: one that was found stands until somebody other than the PR's own session
    // finds none at its head (its fix, or everything that uses it is adapted), or names the PRs
    // that adapt it. That clears a word or a path that said so as well. (What the search by name
    // found, any clean check at its head has cleared already: `Impact::cleared`.)
    if kind == "breaking" {
        let reports = pr.impact.as_ref().map(|i| i.reports.as_slice()).unwrap_or(&[]);
        let broke = reports.iter().rposition(|r| r.verdict == "breaks");
        let since = &reports[broke.map(|i| i + 1).unwrap_or(0)..];
        let word = since.iter().rev().find(|r| matches!(r.verdict.as_str(), "clean" | "adapted") && !r.sha.is_empty() && r.sha == pr.head_sha && !(r.by.is_empty() || r.by == pr.session));
        return match (word, broke) {
            (Some(r), _) if r.verdict == "adapted" => Stand::With(r.with.clone(), r.text.clone()),
            (Some(c), _) => Stand::Free(c.text.clone()),
            (None, Some(i)) => Stand::Users(format!("a breaking change nobody has adapted ({})", reports[i].text)),
            (None, None) => Stand::Unruled(reason.to_string()),
        };
    }
    if migration_file(kind, from, reason) {
        return Stand::Users(reason.to_string());
    }
    if let Some(r) = ruling(pr, kind) {
        return match r.real {
            true if vouch(kind) == Some(r.vouched.as_str()) => Stand::Free(r.reason.clone()),
            true => Stand::Users(format!("{reason}, confirmed by its reviewer: {}", r.reason)),
            // What the plan declares of these is no guess for the reviewer to clear.
            false if from == PLAN && ALWAYS_USERS.contains(&kind) => Stand::Users(reason.to_string()),
            false => Stand::Free(r.reason.clone()),
        };
    }
    match from {
        PLAN if ALWAYS_USERS.contains(&kind) => Stand::Users(reason.to_string()),
        // Asked again at this commit; what the last reviewer found real is said with it.
        _ => match pr.rulings.iter().rev().find(|r| r.kind == kind) {
            Some(r) if r.real => Stand::Unruled(format!("{reason}{}", before(r))),
            _ => Stand::Unruled(reason.to_string()),
        },
    }
}

/// The reviewer's ruling on `kind` at the PR's head (the latest).
pub fn ruling<'a>(pr: &'a Pr, kind: &str) -> Option<&'a Ruling> {
    pr.rulings.iter().rev().find(|r| r.kind == kind && !r.sha.is_empty() && r.sha == pr.head_sha)
}

/// What the PR's reviewer still has to rule on before it agrees: (kind,
/// what the tower found). Only for a PR into dev: nowhere else does it decide anything.
pub fn to_rule(pr: &Pr) -> Vec<(String, String)> {
    if !prscore::is_dev(&pr.base) {
        return vec![];
    }
    stands(pr)
        .into_iter()
        .filter_map(|(k, s)| match s {
            Stand::Unruled(r) => Some((k, r)),
            _ => None,
        })
        .collect()
}

/// What the reviewer of `pr` said of each flag that holds nothing any more,
/// for the merge's word: ("its reviewer checked the auth change", why).
pub fn cleared(pr: &Pr) -> Vec<(String, String)> {
    let lines = |k: &str| ruling(pr, k).map(|r| r.lines.as_slice()).unwrap_or(&[]);
    stands(pr)
        .into_iter()
        .flat_map(|(k, s)| match s {
            // Each item with its line.
            Stand::Free(_) if !lines(&k).is_empty() => lines(&k).iter().map(|l| (format!("its reviewer on \u{201c}{}\u{201d}, from its plan's escalate list", l.item), l.why.clone())).collect(),
            Stand::Free(why) if !why.is_empty() => {
                let said = match ruling(pr, &k).filter(|r| r.real).map(|r| r.vouched.as_str()) {
                    Some(CHECKED) => format!("its reviewer checked the {k} change itself"),
                    Some(DEV_ONLY) => format!("its reviewer found that its {k} change stays in dev"),
                    _ => format!("its reviewer cleared {k}"),
                };
                vec![(said, why)]
            }
            Stand::With(prs, why) => vec![(format!("it goes in with {}", prs.join(" and ")), why)],
            _ => vec![],
        })
        .collect()
}

/// How the reviewer of `pr` rules on one of its flags: `rule_how`, and for
/// the plan's escalate list a line to fill in for each item.
pub fn how(pr: &Pr, kind: &str, tower: &str) -> String {
    let key = pr.key();
    if kind != "escalate" {
        return rule_how(&key, kind, tower);
    }
    // (As it can stand between double quotes in a shell; read back by its words alone.)
    let plain = |x: &str| x.chars().map(|c| if matches!(c, '"' | '`' | '$' | '\\' | '!' | '\n') { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let items = pr.score.as_ref().map(|s| s.judged()).unwrap_or_default();
    let lines = items.iter().map(|i| format!("{}: {FILL_IN}", plain(i))).collect::<Vec<_>>().join(" | ");
    format!("{tower} review flag {key} escalate checked \"{lines}\" (or clear, the same way, when the diff doesn't do it), or: {tower} review flag {key} escalate real \"<which one, and why>\"")
}

/// The reviewer's line on each of `items` in `text`: "<the item's words>:
/// <why>", one after the other. Err: what is missing.
fn lines_of(items: &[&str], text: &str) -> Result<Vec<Line>> {
    let (mut lines, missing) = split_lines(items, text);
    if let Some(item) = missing.first() {
        bail!("there is no line on \u{201c}{item}\u{201d}");
    }
    for l in &mut lines {
        let (item, why) = (&l.item, l.why.as_str());
        if why.split_whitespace().count() < 5 || why.contains(FILL_IN) {
            bail!("the line on \u{201c}{item}\u{201d} doesn't say why it is none of these: {NONE_OF}");
        }
        if let Some(w) = doubt(why) {
            bail!("the line on \u{201c}{item}\u{201d} says {w:?}: in doubt it is the user's, so it is real");
        }
        l.why = why.chars().take(300).collect();
    }
    Ok(lines)
}

/// Each of `items` that `text` has a line on ("<the item's words>: <the
/// line>"), as they come in it, and the items it has none on. One like
/// "#12" is named with its mark.
pub fn split_lines(items: &[&str], text: &str) -> (Vec<Line>, Vec<String>) {
    // Its words, each with where it ends.
    let mut words: Vec<(String, usize, usize)> = vec![];
    for (i, c) in text.char_indices() {
        match words.last_mut() {
            Some((w, _, end)) if c.is_alphanumeric() && *end == i => {
                w.extend(c.to_lowercase());
                *end = i + c.len_utf8();
            }
            _ if c.is_alphanumeric() => words.push((c.to_lowercase().collect(), i, i + c.len_utf8())),
            _ => {}
        }
    }
    let names = |x: &str| x.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
    let mut by_length: Vec<&str> = items.to_vec();
    by_length.sort_by_key(|x| std::cmp::Reverse(names(x).len()));
    // Where each item is named, with a colon after it: (the item, from, to). The longest
    // first: "a licence" isn't named by "a new font licence: …".
    let (mut at, mut missing): (Vec<(&str, usize, usize)>, Vec<String>) = (vec![], vec![]);
    for item in by_length {
        let mark = item.starts_with('#');
        let want = names(item);
        let found = (0..(words.len() + 1).saturating_sub(want.len())).filter(|_| !want.is_empty()).find_map(|i| {
            let here = &words[i..i + want.len()];
            let (from, to) = (here[0].1, here[want.len() - 1].2);
            if mark && !text[..from].ends_with('#') {
                return None;
            }
            let from = from - usize::from(mark);
            let colon = text[to..].char_indices().find(|(_, c)| !(c.is_whitespace() || matches!(c, '"' | '\'' | '\u{201c}' | '\u{201d}' | '`' | ')' | '.')))?;
            (here.iter().map(|w| &w.0).eq(want.iter()) && colon.1 == ':' && !at.iter().any(|(_, a, b)| from < *b && to > *a)).then_some((from, to + colon.0 + 1))
        });
        match found {
            Some((from, to)) => at.push((item, from, to)),
            None => missing.push(item.to_string()),
        }
    }
    at.sort_by_key(|(_, from, _)| *from);
    let mut out = vec![];
    for (i, (item, _, to)) in at.iter().enumerate() {
        let end = at.get(i + 1).map_or(text.len(), |(_, from, _)| *from);
        let why = text[*to..end.max(*to)].trim_matches(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | ',' | '-' | '"' | '\u{201c}' | '\u{201d}'));
        out.push(Line { item: item.to_string(), why: why.to_string() });
    }
    (out, missing)
}

/// The words of somebody who isn't sure.
pub fn doubt(why: &str) -> Option<&'static str> {
    let said = format!(" {} ", why.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "));
    ["not sure", "unsure", "unclear", "not clear", "in doubt", "probably", "presumably", "maybe", "perhaps", "i think", "i guess", "i assume", "seems", "can't tell", "cannot tell", "don't know", "should be fine"]
        .into_iter()
        .find(|w| said.contains(&format!(" {w} ")))
}

/// How the reviewer rules on one: the command, for its instructions and a refused agreement.
pub fn rule_how(key: &str, kind: &str, tower: &str) -> String {
    if kind == "breaking" {
        return format!(
            "{tower} impact {key} breaks|clean \"<what you compiled or ran, and what it showed>\", or, when what uses it is adapted in PRs of its own: {tower} impact {key} adapted --by <owner/repo#n> \"<each repo that uses it, and what you ran>\""
        );
    }
    match vouch(kind) {
        Some(CHECKED) => format!("{tower} review flag {key} {kind} clear|checked|real \"<what it lets whom do now, and the files and functions you checked>\""),
        Some(v) => format!("{tower} review flag {key} {kind} clear|{v}|real \"<what the merge itself starts and changes>\""),
        None => format!("{tower} review flag {key} {kind} clear|real \"<why, from the diff>\""),
    }
}

/// What a reviewer is told of the flags it must rule on; empty: none.
pub fn rule_lines(pr: &Pr, tower: &str) -> String {
    let open = to_rule(pr);
    if open.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "The tower merges this PR into dev itself once you agree, unless it does something that stays the user's. It found these, most of them by a word, a file's name or a search by name only, so you say of each what the diff really does:\n\
- clear: it doesn't do that. A word in a title, a test, a doc or a tool nobody deploys isn't it.\n\
- real: it does, and the user decides the merge. Always for a migration, secrets or how one is kept, money (prices, charges, live payments), mails or messages to customers, and deleting data.\n",
    );
    let has = |v: &str| open.iter().any(|(k, _)| k != "escalate" && vouch(k) == Some(v));
    if has(CHECKED) {
        s += "- checked (auth, security): it does, and you looked at that change itself: who may do what before and after it, and what stops everyone else. Name the files and functions you checked. The tower then merges it.\n";
    }
    if open.iter().any(|(k, _)| k == "escalate") {
        s += &format!("- the plan's escalate list (escalate): the planner wanted a decision on these, and the tower doesn't know what they mean. Look at each, and say in one line of its own, after the item's words, why its merge into dev is none of these: {NONE_OF}. One that is any of them, or that you are in doubt about, makes it real, and an item without its line is the user's too. Put the same lines into your approval on the PR.\n");
    }
    if has(DEV_ONLY) {
        s += "- dev-only (infrastructure, deploy): it does, and its merge into dev changes nothing outside dev. Look at what a push to dev starts (.github/workflows, the host's settings) and at which account, stage and resources that touches. Code for production that only a later release applies is dev-only; a merge that by itself changes production, or a resource dev shares with it, is real. The tower then merges it.\n";
    }
    if open.iter().any(|(k, _)| k == "breaking") {
        s += "- a break: compile or run every repo named here against this PR, and name each in what you report. clean: nothing that uses it breaks, or it is adapted already. adapted: it breaks, and PRs into dev that the tower follows adapt it; the tower merges those right before this one. breaks: nobody has adapted it, and the user decides, so tell the owner first: with a PR that adapts it, it is adapted.\n";
    }
    s += "Not sure: real.\n";
    for (k, r) in &open {
        s += &format!("- {r}: {}\n", how(pr, k, tower));
    }
    s
}

/// Reads `<kind> real|clear <reason>` as a ruling on one of `pr`'s flags.
pub fn read_ruling(pr: &Pr, text: &str, by: &str, now: u64) -> Result<Ruling> {
    let mut w = text.trim().splitn(3, char::is_whitespace);
    let (kind, word, reason) = (w.next().unwrap_or("").to_lowercase(), w.next().unwrap_or("").to_lowercase(), w.next().unwrap_or("").trim());
    let kinds: Vec<String> = pr.score.as_ref().map(|s| s.flags.clone()).unwrap_or_default();
    if kind == "breaking" {
        bail!("a break is ruled on with {}", rule_how(&pr.key(), "breaking", "tower"));
    }
    if kind == crate::own_release::SHEET {
        bail!("that is said line by line: tower review release {}", pr.key());
    }
    if !kinds.contains(&kind) {
        // Real: what the tower's words and file names didn't catch. Clear: only what was found before.
        let known = ruled_kinds();
        let again = pr.rulings.iter().any(|r| r.kind == kind);
        let does = word.starts_with("real") || word == CHECKED || word.replace('_', "-") == DEV_ONLY;
        if !again && !(known.contains(&kind.as_str()) && does) {
            let has = if kinds.is_empty() { String::new() } else { format!(": its flags are {}", kinds.join(", ")) };
            bail!("{} has no flag {kind:?}{has}. What the diff does and the tower didn't find: tower review flag {} <{}> real \"<why>\"", pr.key(), pr.key(), known.join("|"));
        }
    }
    let vouched = [CHECKED, DEV_ONLY].into_iter().find(|v| *v == word || word.replace('_', "-") == *v);
    let real = match word.as_str() {
        _ if vouched.is_some() => true,
        "real" | "confirm" | "confirmed" => true,
        "clear" | "cleared" => false,
        w => bail!("a flag is clear, real{}, not {w:?}", vouch(&kind).map(|v| format!(" or {v}")).unwrap_or_default()),
    };
    if vouched.is_some() && vouched != vouch(&kind) {
        bail!("{kind} is {}: {}", vouch(&kind).map(|v| format!("clear, {v} or real")).unwrap_or_else(|| "clear or real, and when it is real the user decides".into()), how(pr, &kind, "tower"));
    }
    if let Some(s) = pr.score.as_ref().filter(|_| !real)
        && let Some((k, r)) = s.flags.iter().zip(&s.reasons).find(|(k, _)| **k == kind)
    {
        if k == prscore::UNLISTED {
            bail!("GitHub doesn't list all of {}'s files, or gives no diff of it: that merge is the user's, so there is nothing to clear", pr.key());
        }
        if migration_file(k, from_of(s, k, r), r) {
            bail!("{} adds or changes a migration file: that merge is always the user's, so there is nothing to clear", pr.key());
        }
        if from_of(s, k, r) == PLAN && ALWAYS_USERS.contains(&kind.as_str()) {
            bail!("{}'s plan declares it: that merge is the user's, so there is nothing to clear", pr.key());
        }
    }
    if reason.chars().filter(|c| c.is_alphanumeric()).count() < 8 {
        bail!("say why, from the diff: tower review flag {} {kind} {word} \"<why>\"", pr.key());
    }
    // The tower merges on this word alone, so it says what was looked at.
    let how = how(pr, &kind, "tower");
    let mut lines = vec![];
    if kind == "escalate" && (!real || vouched.is_some()) {
        let items = pr.score.as_ref().map(|s| s.judged()).unwrap_or_default();
        if items.is_empty() {
            bail!("{}'s plan put something on the escalate list that wasn't kept item by item: that merge is the user's", pr.key());
        }
        lines = lines_of(&items, reason).map_err(|e| anyhow::anyhow!("{e}. {how}"))?;
    }
    match vouched {
        Some(_) if reason.split_whitespace().count() < 6 => bail!("nobody looks at it after you, so say what you looked at: {how}"),
        Some(CHECKED) if kind != "escalate" && !names_code(reason) => bail!("name what you checked, the files or functions of the change: {how}"),
        _ => {}
    }
    if pr.head_sha.is_empty() {
        bail!("the tower doesn't know {}'s head commit yet: try again in a moment", pr.key());
    }
    let reason = if lines.is_empty() { reason.chars().take(600).collect() } else { lines.iter().map(|l| format!("{}: {}", l.item, l.why)).collect::<Vec<_>>().join("; ") };
    Ok(Ruling { kind, real, vouched: vouched.unwrap_or("").into(), reason, lines, by: by.into(), sha: pr.head_sha.clone(), at_ms: now })
}

/// Names something of the code: a path or a file, a function, a type.
fn names_code(text: &str) -> bool {
    text.split_whitespace().map(|w| w.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_' || c == '(' || c == ')' || c == '/'))).any(|w| {
        let cs: Vec<char> = w.chars().collect();
        // `src/auth/guard.ts`, `guard.ts`, `can_edit`, `Role::Admin`, `canEdit`, `check()`: not "and/or", "e.g", "9.30".
        let inner = |c: char| cs.windows(3).any(|x| x[1] == c && x[0].is_alphanumeric() && x[2].is_alphanumeric());
        w.ends_with("()") && cs.len() > 3
            || inner('_')
            || w.contains("::")
            || cs.windows(2).any(|x| x[0].is_lowercase() && x[1].is_uppercase())
            || inner('/') && (w.matches('/').count() > 1 || inner('.'))
            || inner('.') && w.rsplit('.').next().is_some_and(|e| (1..=5).contains(&e.len()) && e.chars().all(char::is_alphanumeric) && e.chars().any(char::is_alphabetic)) && w.split('.').next().is_some_and(|b| b.len() > 1)
    })
}

// ---- PRs that go in together ----

/// What the merge of a PR waits for in other PRs, as of the tower's last look (`group`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Behind {
    /// The PRs that adapt what it breaks (`Stand::With`), as they were looked at.
    pub with: Vec<String>,
    /// Those of them that are in already.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub done: Vec<String>,
    /// What it waits for in them; empty: nothing.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub waits: String,
    /// Why it is the user's because of one of them; empty: it isn't.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub yours: String,
}

/// The PRs that adapt what `pr` breaks, as its reviewer says at its head.
pub fn adapters(pr: &Pr) -> Vec<String> {
    stands(pr)
        .into_iter()
        .find_map(|(_, s)| match s {
            Stand::With(prs, _) => Some(prs),
            _ => None,
        })
        .unwrap_or_default()
}

/// Where `pr` stands with the PRs it goes into dev with: those that adapt
/// what it breaks, and the one it adapts something for. None merges before
/// every one of them is ready (dev would be broken in between for as long as
/// the last one takes), and then the adapting ones go first, one after the
/// other in the same look. `path`: whether each is the tower's to merge,
/// leaving this aside. None: it goes in alone.
pub fn group(pr: &Pr, all: &[Pr], path: &dyn Fn(&Pr) -> prscore::Path) -> Option<Behind> {
    use prscore::Path;
    let find = |k: &str| all.iter().find(|p| p.key() == k);
    let with = adapters(pr);
    let key = pr.key();
    for k in &with {
        let why = match find(k) {
            None => format!("{k}, which adapts what it breaks, isn't known to the tower any more"),
            Some(b) if b.state == "merged" => continue,
            Some(b) if !b.open() => format!("{k}, which adapted what it breaks, was closed without a merge"),
            Some(b) => match path(b) {
                Path::Yours(w) => format!("{k}, which adapts what it breaks, is yours to merge first: {w}"),
                _ => continue,
            },
        };
        return Some(Behind { with, yours: why, ..Default::default() });
    }
    let others = together(pr, all, path);
    // Those in already: its own merge is what is left of it.
    let done: Vec<String> = with.iter().filter(|k| find(k).is_some_and(|p| p.state == "merged")).cloned().collect();
    if others.is_empty() {
        return (!with.is_empty()).then(|| Behind { with, done, ..Default::default() });
    }
    for k in &others {
        let why = match find(k).map(path) {
            Some(Path::Ready) => continue,
            Some(Path::Waits(w)) => format!("{k}, which it goes in with (that one waits for {w})"),
            _ => format!("{k}, which it goes in with"),
        };
        return Some(Behind { with, done, waits: why, ..Default::default() });
    }
    let mut all_in = others;
    all_in.push(key.clone());
    all_in.sort();
    // All ready (but it, maybe: its own reasons say so). The first has nobody left to adapt
    // for it; where each needs the other, the first by its key.
    let left = |k: &str| find(k).map(adapters).unwrap_or_default().into_iter().find(|a| a != k && all_in.contains(a));
    let first = all_in.iter().find(|k| left(k).is_none()).unwrap_or(&all_in[0]).clone();
    let waits = if first == key { String::new() } else { format!("{first}, which goes in right before it") };
    Some(Behind { with, done, waits, ..Default::default() })
}

/// The open PRs `pr` goes into dev with: those that adapt what it breaks,
/// the ones it adapts something for, and theirs in turn. One that is the
/// user's to merge holds nobody it needs: they may go first.
pub fn together(pr: &Pr, all: &[Pr], path: &dyn Fn(&Pr) -> prscore::Path) -> Vec<String> {
    let find = |k: &str| all.iter().find(|p| p.key() == k);
    let needs = |k: &str| all.iter().filter(|q| q.open() && q.key() != k && !matches!(path(q), prscore::Path::Yours(_)) && adapters(q).iter().any(|a| a == k)).map(Pr::key).collect::<Vec<_>>();
    let mut out: Vec<String> = vec![pr.key()];
    let mut i = 0;
    while i < out.len() {
        let k = out[i].clone();
        let with = if i == 0 { adapters(pr) } else { find(&k).map(adapters).unwrap_or_default() };
        for m in with.into_iter().filter(|a| find(a).is_some_and(Pr::open)).chain(needs(&k)) {
            if !out.contains(&m) {
                out.push(m);
            }
        }
        i += 1;
    }
    out.remove(0);
    out.sort();
    out
}

// ---- checks only dev can run ----

/// The first of `phrases` (words in a row) that `text` says.
fn said<'a>(text: &str, phrases: &[&'a str]) -> Option<&'a str> {
    let t = format!(" {} ", text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "));
    phrases.iter().find(|p| t.contains(&format!(" {p} "))).copied()
}

fn says(text: &str, phrases: &[&str]) -> bool {
    said(text, phrases).is_some()
}

/// A reason that names the deployed dev. ("dev" alone says nothing: `npm
/// run dev`, a dev container, a dev server.)
/// A reason that says what dev alone has.
const ONLY_DEV: &[&str] = &["only dev", "only on dev", "only in dev", "only the dev", "dev only", "dev alone", "dev is the only", "only the deployed", "only deployed", "only staging", "only on staging", "staging only", "staging alone"];

/// What a reason says without naming what dev has: that it is deployed there,
/// when, by whom, and that something is looked at. Every merge brings that.
const NAMES_NOTHING: &[&str] = &[
    "only", "dev", "staging", "alone", "a", "an", "the", "this", "that", "it", "its", "itself", "there", "here", "is", "are", "be", "been", "was", "were", "has", "have", "had", "having", "can", "could", "will", "would", "do",
    "does", "did", "i", "we", "you", "my", "our", "to", "of", "for", "on", "in", "at", "by", "with", "from", "and", "or", "but", "so", "as", "if", "not", "no", "isn", "hasn", "doesn", "t", "s", "ll", "just", "still", "then", "than",
    "now", "yet", "later", "once", "when", "after", "afterwards", "before", "until", "while", "first", "soon", "new", "latest", "again", "deploy", "deploys", "deployed", "deploying", "deployment", "merge", "merges", "merged", "merging",
    "pr", "branch", "commit", "change", "changes", "changed", "code", "version", "release", "released", "build", "show", "shows", "shown", "see", "sees", "seen", "look", "looks", "looked", "check", "checks", "checked", "run", "runs",
    "ran", "running", "test", "tests", "tested", "testing", "verify", "verified", "work", "works", "working", "need", "needs", "needed", "because", "why", "what", "which", "waits", "wait", "waiting", "pending",
];

/// It runs on the machine of whoever runs it, whatever else it says.
const LOCAL: &[&str] = &["dev branch", "run dev", "yarn dev", "pnpm dev", "bun dev", "next dev", "dev server", "dev container", "devcontainer", "dev mode", "localhost", "127 0 0 1", "docker compose", "locally"];

/// What any checkout runs, whatever it is pointed at: a program that runs a
/// repo's own scripts, tests, builds or checks, by its name; and, where the
/// name is a common word too ("make sure", "go to"), with what it runs.
const ANYWHERE: &[&str] = &[
    // Package managers and test runners.
    "npm", "npx", "yarn", "pnpm", "pnpx", "bun", "bunx", "deno", "corepack", "playwright", "cypress", "puppeteer", "e2e", "storybook", "vitest", "jest", "mocha", "karma", "cargo", "nextest", "pytest", "unittest", "tox", "nox",
    "rspec", "minitest", "rubocop", "phpunit", "phpstan", "gradle", "gradlew", "mvn", "mvnw", "xcodebuild", "xctest", "junit", "ctest", "bazel", "turbo",
    // Type checks and linters.
    "tsc", "mypy", "pyright", "ruff", "flake8", "pylint", "eslint", "stylelint", "prettier", "biome", "clippy", "golangci", "shellcheck", "actionlint", "hadolint", "swiftlint", "ktlint", "typecheck", "typechecks", "type check",
    "type checks", "lint", "linter",
    // Said with what they run.
    "node test", "make test", "make tests", "make check", "make build", "make lint", "make all", "make ci", "go test", "go build", "go vet", "swift test", "swift build", "dotnet test", "dotnet build", "flutter test", "dart test",
    "mix test", "rake test", "rails test", "bundle exec", "composer test", "cmake build", "next build", "vite build", "docker build", "docker buildx", "terraform validate", "terraform fmt", "cdk synth", "sam build", "helm lint",
    "unit test", "unit tests", "integration test", "integration tests", "test suite", "end to end test", "end to end tests",
];

/// Why it wasn't run is what a run costs, not where it can run.
const COSTS: &[&str] = &["budget", "quota", "no time", "takes long", "takes too long", "too long", "too slow"];

/// It points a tool at dev ("--target dev"), as its words say.
fn against_dev(c: &Check) -> bool {
    says(&format!("{} {}", c.what, c.how), &["target dev", "env dev", "stage dev", "against dev", "against the dev", "against the deployed dev"])
}

/// What a session is told of such checks when they are missing: run from
/// its branch they need no merge. Empty: none of them is one.
pub fn run_against_dev<'a>(mut checks: impl Iterator<Item = &'a Check>) -> &'static str {
    if checks.any(against_dev) {
        " A tool pointed at dev (--target dev) needs no merge: run it now from your branch and report what it showed, but only when all it does there is read. Never write to dev with it; if it would, report it not-run and say that."
    } else {
        ""
    }
}

/// Whether a check may be put off until dev has the PR: why not. Only what
/// nothing before the merge can show. Its own words name neither a local run
/// nor a test, build or type check any checkout runs, whatever else they say
/// ("deploy script unit tests", "type check with the staging config"); and
/// `why` says what dev alone has ("only dev has the orders"), for every one of
/// them, its plan's too: that it runs after the deploy is when, not why. One
/// not run for what it costs could have run before the merge, and still holds
/// it (20 Dec: a smoke suite "--target dev", not run because the month's test
/// budget was gone).
pub fn claim(c: &Check, why: &str) -> Result<()> {
    let own = format!("{} {}", c.what, c.how);
    if says(why, COSTS) {
        bail!("{} waits for time or a budget, not for dev: it can run before the merge, so it holds it (report it not-run, with why, until it ran)", c.short());
    }
    if let Some(it) = said(&own, LOCAL).or_else(|| said(&own, ANYWHERE)) {
        bail!("{} runs on any checkout (\"{it}\"): run it before the merge and report it passed or failed (or not-run, with why: it then holds the merge).{}", c.short(), run_against_dev(std::iter::once(c)));
    }
    let names = || why.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| !w.is_empty() && !NAMES_NOTHING.contains(&w));
    if !says(why, ONLY_DEV) || !names() {
        bail!("say what only dev has that {} needs, by its name (\"only dev has the orders\"): \"after the deploy\" says when, not why it can't run before the merge", c.short());
    }
    Ok(())
}

/// What a session that reports a check as not run is told at once.
pub fn not_run_hint(key: &str, c: &Check) -> String {
    format!(
        "Not run, it holds the merge until it is, and the PR waits for the user.{} If only dev can show it, once this PR is merged and deployed there, say so and it no longer holds: tower validate {key} \"{}\" after-merge --evidence \"<what only dev has that it needs>\". The tower then asks you to run it on dev.",
        run_against_dev(std::iter::once(c)),
        c.id
    )
}

// ---- after the merge ----

/// The checks a merged PR still owes on dev, as they go.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Follow {
    /// `deploying` (dev doesn't have it yet), `asked` (its session runs
    /// them), `fixing` (one failed: its session fixes or reverts it),
    /// `handed` (its space's tower has it: why in `why`), `done`.
    pub state: String,
    /// When that began.
    pub since_ms: u64,
    /// Times one of them failed.
    pub failed: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// When its space's tower, which has it, was told once more (0: it wasn't).
    #[serde(skip_serializing_if = "is_zero")]
    pub reminded_ms: u64,
    /// The user's decision about it, once it stayed broken after that.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub card: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Follow {
    /// Something of it is still to be done on dev.
    pub fn open(&self) -> bool {
        !self.state.is_empty() && self.state != "done"
    }
}

/// Whether dev has a merged PR, as the release track says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDev {
    Yes,
    NotYet,
    /// The tower sees no deploys of this repo's dev.
    Unknown,
}

/// What the tower does next about a merged PR's checks on dev.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Nothing,
    /// Its session is told this.
    Tell(String),
    /// Its space's tower is told this, once.
    Hand(String),
    /// The user decides: the decision in one line, and what it is about.
    Raise(String, String),
}

/// How long a repo whose deploys the tower can't see is given to deploy.
pub const UNSEEN_MS: u64 = 15 * 60_000;
/// How long a deploy the tower watches for may take before its session looks itself.
pub const DEPLOY_MS: u64 = 2 * 60 * 60_000;
/// How long its session has to run them, or to fix one that failed, before its space's tower hears.
pub const ANSWER_MS: u64 = 4 * 60 * 60_000;
/// How long its space's tower has it before it is told once more; and,
/// while a check still fails on dev, before the user decides after that.
pub const SILENT_MS: u64 = 24 * 60 * 60_000;

/// The checks of `pr` that dev still owes an answer. (A look on dev that
/// showed it broken there is one: `crate::prod_ask`.)
pub fn owed(pr: &Pr) -> Vec<&Check> {
    let broken = crate::prod_ask::look(pr).filter(|c| c.status == prscore::FAILED);
    pr.validation.iter().flat_map(|v| v.checks.iter()).filter(|c| c.on_dev() && !c.passed()).chain(broken).collect()
}

/// It is merged into dev and something of it is still to be shown there:
/// its space is neither ready nor closed meanwhile.
pub fn owing(pr: &Pr) -> bool {
    pr.state == "merged" && prscore::is_dev(&pr.base) && pr.follow.as_ref().map_or_else(|| !owed(pr).is_empty(), Follow::open)
}

fn listed(cs: &[&Check]) -> String {
    cs.iter().map(|c| if c.id == c.what { format!("\"{}\"", c.what) } else { format!("{} {} (how: {})", c.id, c.what, c.how) }).collect::<Vec<_>>().join("; ")
}

/// Where a merged PR's checks on dev stand now, and what is done about it.
pub fn step(pr: &Pr, on_dev: OnDev, tower: &str, now: u64) -> (Follow, Step) {
    let f = pr.follow.clone().unwrap_or_default();
    let still = |f: &Follow| (f.clone(), Step::Nothing);
    let to = |state: &str, failed: u32, why: String| Follow { state: state.into(), since_ms: now, failed, why, reminded_ms: 0, card: f.card.clone() };
    if pr.state != "merged" || !prscore::is_dev(&pr.base) {
        return still(&f);
    }
    let left = owed(pr);
    if left.is_empty() {
        return if f.open() { (to("done", f.failed, String::new()), Step::Nothing) } else { still(&f) };
    }
    let key = pr.key();
    let name = format!("PR #{} ({})", pr.number, pr.repo);
    let report = format!("{tower} validate {key} \"<check>\" passed|failed|not-run --evidence \"<what you saw there: output, a screenshot's path, a log>\"");
    // One that failed since it was last told.
    let reported = |c: &&&Check, s: &str| c.status == s && c.at_ms.unwrap_or(0) > f.since_ms;
    let bad: Vec<&Check> = left.iter().filter(|c| reported(c, prscore::FAILED)).copied().collect();
    if !bad.is_empty() && f.state != "deploying" && !f.state.is_empty() {
        let proof = bad.iter().map(|c| format!("{}: {}", c.short(), crate::agenda::clip(&c.proof, 200))).collect::<Vec<_>>().join("; ");
        if f.failed >= 1 {
            let why = format!("failed on dev again after a fix ({proof})");
            return (to("handed", f.failed + 1, why.clone()), Step::Hand(format!("{name} is in dev and its check {why}. Its session is {} ({}). Change the approach or have it reverted; raise it to the user only if neither works.", pr.name, pr.session)));
        }
        return (
            to("fixing", 1, proof.clone()),
            Step::Tell(format!("[tower] {name} is in dev and a check of it failed there: {proof}. Dev is broken by it until that is fixed: fix it now in a new PR into {}, or, when a fix isn't quick, revert it (gh pr revert {} --repo {}, into {}). The tower merges either once its reviewer agrees. When dev has it, run the check again: {report}", pr.base, pr.number, pr.repo, pr.base)),
        );
    }
    // Its space's tower had it and settled each without a run (said why on it): over.
    if f.state == "handed" && left.iter().all(|c| reported(&c, prscore::NOT_RUN)) {
        let why = left.iter().map(|c| format!("{}: {}", c.short(), crate::agenda::clip(&c.proof, 200))).collect::<Vec<_>>().join("; ");
        return (to("done", f.failed, format!("left unrun ({why})")), Step::Nothing);
    }
    let unrun: Vec<&Check> = left.iter().filter(|c| reported(c, prscore::NOT_RUN)).copied().collect();
    // Dev is broken by it, whoever has it now.
    let broken: Vec<String> = left.iter().filter(|c| c.status == prscore::FAILED).map(|c| format!("{}: {}", c.short(), crate::agenda::clip(&c.proof, 200))).collect();
    match f.state.as_str() {
        // Its space's tower had it a day and nothing came: told once more, and after another day
        // with dev still broken the user decides. What only wasn't run is no more than said again.
        "handed" if f.reminded_ms == 0 && now.saturating_sub(f.since_ms) >= SILENT_MS => {
            let text = if broken.is_empty() {
                format!("{name} is in dev, and a day after you were told its checks there still have no result: {}. Have them run, or settle each without a run: {tower} validate {key} \"<check>\" not-run --evidence \"<why that is fine>\".", listed(&left))
            } else {
                format!("{name} is in dev and, a day after you were told, still broken there: {}. Its session is {} ({}). Have it fixed in a new PR or reverted now; if it still fails in a day, the user is asked.", broken.join("; "), pr.name, pr.session)
            };
            (Follow { reminded_ms: now, ..f.clone() }, Step::Hand(text))
        }
        "handed" if f.reminded_ms > 0 && f.card.is_empty() && !broken.is_empty() && now.saturating_sub(f.reminded_ms) >= SILENT_MS => (
            f.clone(),
            Step::Raise(
                format!("{name} is in dev and a check of it still fails there: revert it, or keep it and have it fixed?"),
                format!("{}\nFailing on dev: {}.\nIts session and its space's tower had it for two days without a result that passes.", pr.url, broken.join("; ")),
            ),
        ),
        "" => (to("deploying", 0, String::new()), Step::Nothing),
        "deploying" => {
            let waited = now.saturating_sub(f.since_ms);
            let how = match on_dev {
                OnDev::Yes => "is on dev now",
                OnDev::Unknown if waited >= UNSEEN_MS => "is merged into dev (the tower can't see this repo's deploys: make sure dev runs it first)",
                OnDev::NotYet if waited >= DEPLOY_MS => "was merged into dev two hours ago and the tower hasn't seen its deploy: find out why first, and start it if it never ran",
                _ => return still(&f),
            };
            (to("asked", 0, String::new()), Step::Tell(format!("[tower] {name} {how}. Run the checks you left for dev there, and report each: {}. {report}", listed(&left))))
        }
        // All that is left was looked at and couldn't be run: its space's tower hears, once; its session isn't asked again.
        "asked" if unrun.len() == left.len() => {
            let why = unrun.iter().map(|c| format!("{}: {}", c.short(), crate::agenda::clip(&c.proof, 200))).collect::<Vec<_>>().join("; ");
            (to("handed", f.failed, format!("not run on dev ({why})")), Step::Hand(format!("{name} is in dev and its session couldn't run its checks there: {why}. Don't ask it again for the same reason: clear what is in the way if you can; what only the user can decide, raise once (several PRs held by one reason are one decision). Settled without a run: {tower} validate {key} \"<check>\" not-run --evidence \"<why that is fine>\".")))
        }
        "asked" | "fixing" if now.saturating_sub(f.since_ms) >= ANSWER_MS => {
            let why = if f.state == "fixing" { "a check of it failed on dev and no fix or new result came" } else { "its checks on dev have no result yet" };
            (to("handed", f.failed, why.into()), Step::Hand(format!("{name} is in dev, and in four hours {why}: {}. Its session is {} ({}).", listed(&left), pr.name, pr.session)))
        }
        _ => still(&f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prscore::Validation;

    #[test]
    fn a_reason_says_where_it_comes_from() {
        for (reason, from) in [
            ("AWS or infrastructure (\u{201c}aws\u{201d})", WORD),
            ("auth or permissions (scripts/harness/auth/store.ts)", PATH),
            ("a database migration (db/migrations/0042_orders.sql and 2 more), which the plan didn't predict", PATH),
            ("AWS or infrastructure (Dockerfile)", PATH),
            ("a breaking change (openapi.yaml: an API contract or schema)", PATH),
            ("a database migration (the plan says so)", PLAN),
            ("a deploy or release (merging into dev builds and pushes the images)", PLAN),
            ("something", PLAN),
        ] {
            assert_eq!(source_of(reason), from, "{reason}");
        }
    }

    /// Each score made now says it itself, whatever its words.
    #[test]
    fn a_score_keeps_where_each_flag_comes_from() {
        let s = crate::prscore::score(&crate::prscore::Evidence { title: "Move the aws job".into(), files: vec!["src/auth/login.ts".into()], migration: true, ..Default::default() });
        let of = |k: &str| s.from.get(k).map(String::as_str);
        assert_eq!((of("migration"), of("auth"), of("infrastructure")), (Some(PLAN), Some(PATH), Some(WORD)), "{s:?}");
    }

    /// Files GitHub doesn't list are nobody's to vouch for, whatever the
    /// flag's source, and whatever ruling is on the record.
    #[test]
    fn no_ruling_clears_files_nobody_listed() {
        let cleared = Ruling { kind: prscore::UNLISTED.into(), real: false, reason: "read in the checkout".into(), sha: "h1".into(), ..Default::default() };
        let pr = Pr { head_sha: "h1".into(), rulings: vec![cleared], ..Default::default() };
        for from in [WORD, PATH, PLAN] {
            assert!(matches!(stand(&pr, prscore::UNLISTED, "GitHub lists only 120 of 130", from), Stand::Users(_)), "{from}");
        }
    }

    #[test]
    fn a_check_waits_for_dev_only_when_nothing_else_can_show_it() {
        let c = |what: &str, how: &str| Check { id: "c1".into(), what: what.into(), how: how.into(), ..Default::default() };
        for (check, why) in [
            (c("The totals match", "open the cart"), "only the dev database has the orders"),
            (c("Live on dev: the job runs", "start it there"), "only dev has the job's queue"),
            (c("The worker picks it up", "run it in the real images"), "only dev has the real images"),
            (c("The deployed route answers", "curl the deployed dev"), "the route is new: only the deployed dev answers there"),
            (c("The page is live", "make sure the header is there, then go to the cart"), "only dev has the deployed page"),
            (c("The queue drains", "watch it"), "after the deploy: the job's queue is only on dev"),
        ] {
            assert!(claim(&check, why).is_ok(), "{check:?} {why}");
        }
        for (check, why) in [
            (c("The unit tests pass", "npm test"), "I'll do it on dev"),
            (c("Types", "npx tsc --noEmit"), "after the deploy"),
            (c("The suite", "cargo test"), "it takes long"),
            (c("The smoke run", "scripts/smoke.sh"), "the test budget is spent"),
            (c("The smoke run", "scripts/smoke.sh"), "--target dev at the push: exit 4, over budget; only dev, after the deploy"),
            (c("The smoke run", "scripts/smoke.sh"), "I'd rather look on dev"),
            (c("The rail highlights it", "open it"), "not looked at running; it changes only for one cue, none known on dev"),
            (c("A look at it running", "open it"), "nothing to look at"),
            // Whatever its own words say, every one needs what only dev has for it.
            (c("Live on dev: the job runs", "start it there"), ""),
            (c("Live on dev: the job runs", "start it there"), "it isn't deployed yet"),
            (c("The worker picks it up", "run it in the real images"), "they are built when dev is deployed"),
            // "Only dev", and nothing of what it has.
            (c("Live on dev: the job runs", "start it there"), "only dev has it"),
            (c("Live on dev: the job runs", "start it there"), "only dev, once it is deployed"),
            (c("Live on dev: the job runs", "start it there"), "only dev has the new version after the merge"),
            (c("The deployed route answers", "npm test -- --url the deployed dev"), "only dev has the route"),
        ] {
            assert!(claim(&check, why).is_err(), "{check:?} {why}");
        }
    }

    /// A tool pointed at dev runs from the branch, before the merge: its session is told so wherever it is missing, and only to read there.
    #[test]
    fn a_check_pointed_at_dev_is_run_from_the_branch() {
        let c = |what: &str, how: &str| Check { id: "c1".into(), what: what.into(), how: how.into(), ..Default::default() };
        let (smoke, unit) = (c("The smoke run", "yarn smoke --target dev"), c("The totals add up", "npm test"));
        let told = |s: &str| s.contains("run it now from your branch") && s.contains("Never write to dev");
        // Refused as one for after the merge; reported not run; left out at the turn's end.
        let refused = |c: &Check| claim(c, "only dev has the deployed gateway").unwrap_err().to_string();
        assert!(told(&refused(&smoke)) && !told(&refused(&unit)), "{}", refused(&smoke));
        assert!(told(&not_run_hint("o/app#12", &smoke)) && !told(&not_run_hint("o/app#12", &unit)));
        let note = |missing: &[Check]| crate::prscore::unreported_note(&Pr { repo: "o/app".into(), number: 12, ..Default::default() }, missing, "tower");
        assert!(told(&note(&[unit.clone(), smoke.clone()])) && !told(&note(std::slice::from_ref(&unit))), "{}", note(&[smoke.clone()]));
        // Other words for the same; a local dev isn't it.
        for how in ["scripts/smoke.sh --env dev", "the probe against dev", "the probe against the deployed dev"] {
            assert!(!run_against_dev(std::iter::once(&c("The gateway answers", how))).is_empty(), "{how}");
        }
        for how in ["npm run dev", "open the dev server", "look at it on dev"] {
            assert!(run_against_dev(std::iter::once(&c("The page opens", how))).is_empty(), "{how}");
        }
    }

    #[test]
    fn a_plan_says_which_checks_run_on_dev() {
        let check = |when: &str, how: &str| Check { id: "c1".into(), what: "The totals match".into(), how: how.into(), when: when.into(), status: crate::prscore::PLANNED.into(), ..Default::default() };
        // Not reported when its session's turn ends: one for dev waits for the merge; any other is not run, and holds it.
        let mut v = Validation { checks: vec![check(crate::prscore::AFTER, "open dev"), Check { id: "c2".into(), ..check("", "npm test") }], ..Default::default() };
        assert_eq!(v.finished(1).iter().map(|c| c.id.clone()).collect::<Vec<_>>(), ["c2"]);
        assert_eq!(v.missing().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["c2"]);
        assert!(v.any_bad() && !v.all_passed());
        v.checks[1].status = crate::prscore::PASSED.into();
        assert!(!v.any_bad() && v.missing().is_empty() && !v.all_passed(), "one is still to run");
        assert_eq!(v.line(), "The planned check passed; 1 check runs on dev after the merge");
        // Its session says not run before the merge: that is what one for dev is.
        v.checks[0].status = crate::prscore::NOT_RUN.into();
        assert!(!v.any_bad() && v.missing().is_empty());
        // One that failed holds it, wherever it ran.
        v.checks[0].status = crate::prscore::FAILED.into();
        assert!(v.any_bad());
    }

    #[test]
    fn only_a_pr_into_dev_has_flags_to_rule_on() {
        // What the reviewer of a release says goes by lines of its own, never as a flag.
        let e = read_ruling(&Pr { base: "dev".into(), state: "open".into(), head_sha: "h1".into(), score: Some(prscore::Score { sha: "h1".into(), ..Default::default() }), ..Default::default() }, "release clear It only reads the orders.", "t9", 1).unwrap_err().to_string();
        assert!(e.contains("line by line"), "{e}");
        let score = crate::prscore::score(&crate::prscore::Evidence { title: "Move the aws job".into(), files: vec!["src/job.ts".into()], ..Default::default() });
        let pr = |base: &str| Pr { repo: "o/app".into(), number: 3, base: base.into(), head_sha: "h1".into(), state: "open".into(), score: Some(score.clone()), ..Default::default() };
        assert_eq!(to_rule(&pr("dev")).len(), 1);
        assert!(rule_lines(&pr("dev"), "tower").contains("tower review flag o/app#3 infrastructure clear|dev-only|real"));
        assert!(to_rule(&pr("main")).is_empty() && rule_lines(&pr("main"), "tower").is_empty());
    }

    /// What the rules make of PRs as the user got them, from a copy of a
    /// store given at run time (nothing is asked or merged):
    /// `HERDER_TOWER_REPLAY=<prs.json> HERDER_TOWER_REPLAY_CARDS=<decisions.json> HERDER_TOWER_REPLAY_PRS="owner/repo#1 …" cargo test replay_from_a_store -- --ignored --nocapture`.
    /// Each is put back to just before its merge, its checks as its closed
    /// merge card kept them (some were reported again after it). Where the answer turns on its reviewer's ruling, or on its
    /// session saying that only dev can show a check, each way is shown.
    /// `HERDER_TOWER_REPLAY_PRS=all`: every PR into dev the user merged, counted by what it would be now.
    #[test]
    #[ignore = "reads a store given at run time"]
    fn replay_from_a_store() {
        use crate::prscore::auto_path;
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("give {k}"));
        let (store, cards, keys) = (var("HERDER_TOWER_REPLAY"), var("HERDER_TOWER_REPLAY_CARDS"), var("HERDER_TOWER_REPLAY_PRS"));
        let book: crate::decisions::Book = serde_json::from_str(&std::fs::read_to_string(cards).unwrap()).unwrap();
        let card = |key: &str| book.closed.iter().rev().filter(|d| d.kind == crate::decisions::Kind::Merge).flat_map(|d| d.prs.iter()).find(|p| p.key == key).map(|p| p.validation.clone());
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(store).unwrap()).unwrap();
        let prs: Vec<Pr> = v["prs"].as_array().unwrap().iter().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect();
        // Reviews kept before December 2026 don't say for which branch, some not at which
        // commit: taken as agreed for its base, at its head.
        let whole = |p: &mut Pr| {
            let (base, head) = (p.base.clone(), p.head_sha.clone());
            if let Some(r) = p.review.as_mut().filter(|r| r.status == "agreed") {
                if r.base.is_empty() {
                    r.base = base;
                }
                if r.sha.is_empty() {
                    r.sha = head;
                }
            }
        };
        // Its reviewer's word on every flag: `how` for one it can vouch for, real for one it can't.
        let vouched = |p: &Pr| {
            let mut p = p.clone();
            for (kind, _) in to_rule(&p.clone()) {
                match vouch(&kind) {
                    _ if kind == "breaking" => {
                        let r = crate::impact::Report { verdict: "clean".into(), text: "as ruled".into(), by: "reviewer".into(), sha: p.head_sha.clone(), ..Default::default() };
                        p.impact.get_or_insert_with(Default::default).reports.push(r);
                    }
                    v => {
                        let lines = p.score.iter().filter(|_| kind == "escalate").flat_map(|s| s.judged()).map(|i| Line { item: i.into(), why: "as ruled".into() }).collect();
                        p.rulings.push(Ruling { real: v.is_some(), vouched: v.unwrap_or("").into(), kind, reason: "as ruled".into(), lines, by: "reviewer".into(), sha: p.head_sha.clone(), at_ms: 1 })
                    }
                }
            }
            p
        };
        let before = |pr: &Pr| {
            let mut p = pr.clone();
            (p.state, p.waiting, p.auto, p.merged_ms, p.mergeable, p.asked_validation, p.validation_wait_ms) = ("open".into(), true, None, None, "mergeable".into(), true, 0);
            if let Some(v) = card(&p.key()) {
                p.validation = v;
            }
            whole(&mut p);
            p
        };
        if keys.trim() == "all" {
            let mut n: std::collections::BTreeMap<String, usize> = Default::default();
            for pr in prs.iter().filter(|p| p.state == "merged" && prscore::is_dev(&p.base) && p.merged_by.as_deref() != Some("tower")) {
                let p = before(pr);
                let what = match (auto_path(&p, true), auto_path(&vouched(&p), true)) {
                    (crate::prscore::Path::Ready, _) => "the tower's, as it was".to_string(),
                    (_, crate::prscore::Path::Ready) => "the tower's, once its reviewer rules on its flags".into(),
                    (_, crate::prscore::Path::Yours(w)) => format!("the user's: {}", w.split(['(', ':', ',']).next().unwrap_or("").trim().replace("Needs review", "a flag that is always theirs, or unruled")),
                    (_, w) => format!("waits: {w:?}"),
                };
                *n.entry(what).or_default() += 1;
            }
            for (what, n) in n {
                println!("{n:>4}  {what}");
            }
            return;
        }
        for key in keys.split_whitespace() {
            let Some(pr) = prs.iter().find(|p| p.key() == key) else {
                println!("{key}: not in the store");
                continue;
            };
            let mut p = pr.clone();
            println!("\n{key} into {} · merged by {} · CI {} · review {:?}", p.base, p.merged_by.as_deref().unwrap_or("?"), p.checks.state, p.review.as_ref().map(|r| (r.status.as_str(), r.rounds)));
            (p.state, p.waiting, p.auto, p.merged_ms, p.mergeable) = ("open".into(), true, None, None, "mergeable".into());
            whole(&mut p);
            match card(key) {
                Some(v) => p.validation = v,
                None => println!("  (no closed card kept: its checks as they are now)"),
            }
            for (k, st) in stands(&p) {
                println!("  flag {k}: {st:?}");
            }
            for c in p.validation.iter().flat_map(|v| v.checks.iter()).filter(|c| !c.passed()) {
                println!("  check {} [{}] {}; for dev: {}", crate::agenda::clip(&c.short(), 90), c.status, crate::agenda::clip(&c.proof, 220), claim(c, &c.proof).map(|_| "yes".to_string()).unwrap_or_else(|e| format!("no ({})", crate::agenda::clip(&e.to_string(), 90))));
            }
            // Its session asked, and no answer yet.
            let asked = Pr { asked_validation: true, validation_wait_ms: 1, ..p.clone() };
            println!("  as its card came:            {:?}", auto_path(&asked, true));
            let answered = Pr { validation_wait_ms: 0, asked_validation: true, ..p };
            println!("  no answer from its session:  {:?}", auto_path(&answered, true));
            let ruled = |real: bool| {
                let mut p = answered.clone();
                for (kind, _) in to_rule(&answered) {
                    p.rulings.push(Ruling { kind, real, reason: "as ruled".into(), by: "reviewer".into(), sha: p.head_sha.clone(), at_ms: 1, ..Default::default() });
                }
                p
            };
            let on_dev = |mut p: Pr| {
                for c in p.validation.iter_mut().flat_map(|v| v.checks.iter_mut()).filter(|c| c.status == crate::prscore::NOT_RUN) {
                    if claim(c, &c.proof.clone()).is_ok() {
                        (c.status, c.when) = (crate::prscore::AFTER.into(), crate::prscore::AFTER.into());
                    }
                }
                p
            };
            println!("  its dev checks said so:      {:?}", auto_path(&on_dev(answered.clone()), true));
            if !to_rule(&answered).is_empty() {
                println!("  … and its flags cleared:     {:?}", auto_path(&on_dev(ruled(false)), true));
                println!("  … and its flags found real:  {:?}", auto_path(&on_dev(ruled(true)), true));
                println!("  … and vouched for:           {:?}", auto_path(&on_dev(vouched(&answered)), true));
            }
            if answered.score.iter().any(|s| s.flags.contains(&"breaking".to_string())) {
                let said = |verdict: &str, with: &[&str]| {
                    let mut p = on_dev(vouched(&answered));
                    let r = crate::impact::Report { verdict: verdict.into(), with: with.iter().map(|w| w.to_string()).collect(), text: "as ruled".into(), by: "reviewer".into(), sha: p.head_sha.clone(), ..Default::default() };
                    p.impact.get_or_insert_with(Default::default).reports = vec![r];
                    p
                };
                println!("  a break nobody has adapted:  {:?}", auto_path(&said("breaks", &[]), true));
                let mut p = said("adapted", &["o/web#1"]);
                for state in ["open", "merged", "closed"] {
                    let a = Pr { repo: "o/web".into(), number: 1, base: "dev".into(), state: state.into(), ..Default::default() };
                    p.behind = group(&p, &[a], &|_| crate::prscore::Path::Ready);
                    println!("  … adapted by a PR ({state}):   {:?}", auto_path(&p, true));
                }
            }
        }
    }

    /// Review of #47 (fails at 7fe0c9af9): a dev server, and a run against dev that only a budget stopped, run before the merge.
    #[test]
    fn r47_a_check_that_can_run_before_the_merge_isnt_left_for_dev() {
        let c = |what: &str, how: &str| Check { id: "c1".into(), what: what.into(), how: how.into(), ..Default::default() };
        let let_through: Vec<String> = [
            (c("The settings page renders", "npm run dev, open localhost:3000/settings, screenshot"), "no time now"),
            (c("The smoke run", "scripts/smoke.sh --target dev"), "the test budget is spent"),
            (c("The cart's unit tests", "npm test in the dev container"), "it takes long"),
        ]
        .iter()
        .filter(|(check, why)| claim(check, why).is_ok())
        .map(|(check, why)| format!("{} ({why})", check.how))
        .collect();
        assert!(let_through.is_empty(), "{let_through:#?}");
    }

    #[test]
    fn r47b_what_any_checkout_runs_isnt_left_for_dev() {
        let c = |what: &str, how: &str| Check { id: "c1".into(), what: what.into(), how: how.into(), ..Default::default() };
        let mut taken = vec![];
        for (what, how, why) in [
            ("Deploy script unit tests", "cargo test deploy", ""),
            ("The deployment config parses", "npm test -- deploy.test.ts", ""),
            ("Types are right in what the deploy ships", "tsc --noEmit -p shop.json", ""),
            ("Type check passes with the staging config", "tsc -p tsconfig.staging.json", ""),
            ("The import page lists the orders", "npm test on dev branch", ""),
            ("The import page lists the orders", "pnpm vitest run", "the deploy hasn't happened yet"),
        ] {
            if claim(&c(what, how), why).is_ok() {
                taken.push(format!("{what} | {how} | {why}"));
            }
        }
        assert!(taken.is_empty(), "{taken:#?}");
        // What only dev has goes, with why.
        for (what, how, why) in [
            ("Totals on dev", "open /cart on dev", "only dev has the orders"),
            ("Mail goes out", "send one", "only dev has the mail key"),
            ("Smoke run against the deployed dev", "scripts/smoke.sh --target dev after the deploy", "only dev has the deployed gateway"),
        ] {
            assert!(claim(&c(what, how), why).is_ok(), "{what}");
        }
    }


    // ---- r47c: third look at #47 ----

    /// What any checkout runs, with a reason that only names the deploy.
    #[test]
    fn r47c_a_run_of_any_checkout_isnt_left_for_dev_by_its_program() {
        let mut through = vec![];
        for how in [
            "npx playwright test", "yarn e2e", "make test", "bun test", "npm run check", "yarn typecheck", "pnpm lint", "pnpm run test", "pnpm build", "bun run build", "next build", "vite build", "rspec", "phpunit", "swift test",
            "./gradlew test", "xcodebuild test", "deno test", "node --test", "mypy .", "ruff check .", "prettier --check .", "cargo build", "cargo nextest run", "cargo fmt --check", "npm ci && npm run verify", "yarn migrations:check",
            "the integration tests", "the unit-test run", "docker build .", "terraform validate", "npm run test:unit",
        ] {
            for why in ["only dev has the deployed page", "after the deploy"] {
                let c = Check { id: "c1".into(), what: "It still works".into(), how: how.into(), ..Default::default() };
                if claim(&c, why).is_ok() {
                    through.push(format!("{how} ({why})"));
                }
            }
        }
        assert!(through.is_empty(), "{} of 64: {through:#?}", through.len());
    }

    /// A reason that says when, not why.
    #[test]
    fn r47c_a_reason_says_what_dev_has() {
        let c = Check { id: "c1".into(), what: "The totals are right".into(), how: "open the orders page and compare".into(), ..Default::default() };
        let mut through = vec![];
        for why in ["after the deploy", "once it is deployed", "I check it after deployment", "will look when staging has it", "deploy first", "deployed later", "needs a deploy", "no time before the deploy", "it isn't deployed yet", "it hasn't been deployed", "deploy pending", "waiting for the deploy"] {
            if claim(&c, why).is_ok() {
                through.push(why);
            }
        }
        assert!(through.is_empty(), "{through:#?}");
    }

    /// The real checks of a copy of the store (`R47C_STORE`), each with a lazy reason.
    #[test]
    #[ignore]
    fn r47c_real_checks() {
        let v: Vec<Check> = serde_json::from_str(&std::fs::read_to_string(std::env::var("R47C_STORE").unwrap()).unwrap()).unwrap();
        let lazy: Vec<&Check> = v.iter().filter(|c| claim(c, "after the deploy").is_ok()).collect();
        println!("R47C {} checks, {} let through with \"after the deploy\"", v.len(), lazy.len());
        std::fs::write(std::env::var("R47C_OUT").unwrap(), serde_json::to_string(&lazy).unwrap()).unwrap();
    }
}
