//! "Always do this?": what the user answers the same way five times in a row
//! can become the tower's to answer.
//!
//! `scoring::Learned` moves a confidence, by the space and a question's first
//! words; this keeps the user's answers by **what is asked** (`kind`), in
//! whatever space and words: "create the ticket", "commit and open a PR into
//! dev", "where does the ticket go". Only what it can read whole has a kind:
//! one question, every action in it known. Anything else has none, is never
//! counted and never offered.
//!
//! - After `STREAK` answers of one kind in a row that mean the same, the
//!   tower asks once ("Always do this?", a card of its own).
//! - "Always do this" writes a behavior (the user reads, edits or removes it
//!   like any other) and the tower answers that kind itself from then on,
//!   while the behavior is there and on. "Keep asking me", or letting the
//!   card go, is never asked again.
//! - Never for what the user always decides: production, releases and merges,
//!   spending, secrets, deletions (`theirs`), nor for permission prompts.
//!   That is read in every one of the five answers, and again each time the
//!   rule would answer (`daemon/asks.rs`: the hard list and the risk too).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::questions;

/// So many answers in a row that mean the same.
pub const STREAK: usize = 5;
/// Answers kept per kind.
const KEEP: usize = 10;
/// The same question answered again within this long is the same answer.
const ONE_MS: u64 = 60_000;
/// Names in use the brain is shown.
const NAMES: usize = 40;

/// One answer of the user's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    pub at_ms: u64,
    /// What it means (`meaning`): `yes`, `no`, `pick: current sprint`. Empty: something else.
    pub meaning: String,
    /// The question and the answer, cut short.
    pub question: String,
    pub answer: String,
    /// The question or the answer touches what is always the user's (`theirs`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub theirs: bool,
}

/// A kind of question, as the user has answered it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    /// Answers of theirs, all told.
    pub count: u32,
    /// The latest, newest last.
    pub last: Vec<Said>,
    /// When "always do this?" was asked (0: never): it is asked once.
    pub offered_ms: u64,
    /// As the brain says it ("create a ticket"); empty: `phrase` says it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The behavior their yes wrote, and the answer it stands for.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub behavior: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub meaning: String,
}

/// `standing.json` in the state dir.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Standing {
    pub kinds: BTreeMap<String, Row>,
}

pub fn path() -> PathBuf {
    crate::config::state_dir().join("standing.json")
}

impl Standing {
    /// What is kept at `path`; the first time, what `learned` kept of the
    /// user's answers by space (nothing is offered for those alone).
    pub fn load(path: &Path, learned: &crate::scoring::Learned) -> Standing {
        match std::fs::read_to_string(path) {
            Ok(t) => serde_json::from_str(&t).unwrap_or_default(),
            Err(_) => Standing::from_learned(learned),
        }
    }

    pub fn from_learned(learned: &crate::scoring::Learned) -> Standing {
        // (A permission prompt's kind is its tool: no question's.)
        let mut seen: Vec<&crate::scoring::Seen> = learned.kinds.iter().filter(|(k, _)| k.contains("|text:") || k.contains("|claude-ask:")).flat_map(|(_, k)| k.last.iter()).collect();
        seen.sort_by_key(|s| s.at_ms);
        let mut me = Standing::default();
        for s in seen {
            let answer = serde_json::from_str::<serde_json::Value>(&s.chose).ok().and_then(|v| v["other"].as_str().map(String::from)).unwrap_or_else(|| s.chose.clone());
            me.learn(&s.question, "", &answer, s.agreed, s.at_ms);
        }
        me
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        Ok(std::fs::rename(&tmp, path)?)
    }

    /// The user answered `question` (`asks`: the brain's name for what it
    /// asks) with `answer` (`agreed`: the tower's own first pick, whose words
    /// are the tower's). Its key, when it has one. One answer given to
    /// several sessions at once, or sent again, is one.
    pub fn learn(&mut self, question: &str, asks: &str, answer: &str, agreed: bool, now: u64) -> Option<String> {
        let key = key_of(question, asks)?;
        let row = self.kinds.entry(key.clone()).or_default();
        // (Words known here say it themselves.)
        if row.name.is_empty() && kind(question).is_none() && key.split([' ', '+']).any(|w| !w.ends_with(':') && !VERBS.iter().any(|(k, _)| *k == w) && !NOUNS.iter().any(|(k, _)| *k == w)) {
            row.name = name_of(asks);
        }
        let said = Said {
            at_ms: now,
            meaning: meaning(&key, answer, agreed).unwrap_or_default(),
            question: crate::agenda::clip(question, 160),
            answer: crate::agenda::clip(answer, 120),
            theirs: theirs(question) || theirs(asks) || theirs(answer),
        };
        match row.last.last_mut().filter(|l| l.question == said.question && now.saturating_sub(l.at_ms) < ONE_MS) {
            Some(l) => *l = said,
            None => {
                row.count += 1;
                row.last.push(said);
            }
        }
        if row.last.len() > KEEP {
            let n = row.last.len() - KEEP;
            row.last.drain(..n);
        }
        Some(key)
    }

    /// The names in use, for the brain to use again: the most answered first.
    pub fn names(&self) -> Vec<String> {
        let mut rows: Vec<(&String, &Row)> = self.kinds.iter().collect();
        rows.sort_by_key(|(k, r)| (std::cmp::Reverse(r.count), k.as_str()));
        rows.iter().take(NAMES).map(|(k, r)| said_as(k, r)).collect()
    }

    /// The last five answers of `key` mean the same and touch nothing that is
    /// always the user's, and they weren't asked about it yet: what they mean.
    pub fn ripe(&self, key: &str) -> Option<&Said> {
        let row = self.kinds.get(key)?;
        if row.offered_ms != 0 || !row.behavior.is_empty() || row.last.len() < STREAK {
            return None;
        }
        let last = &row.last[row.last.len() - STREAK..];
        let one = last.last()?;
        (!one.meaning.is_empty() && last.iter().all(|s| s.meaning == one.meaning && !s.theirs)).then_some(one)
    }

    /// Their standing answer to `question`, when it has one: its row.
    pub fn rule(&self, question: &str, asks: &str) -> Option<(String, &Row)> {
        let key = key_of(question, asks)?;
        let row = self.kinds.get(&key).filter(|r| !r.behavior.is_empty())?;
        Some((key, row))
    }
}

/// The behavior `id` is there and on: its rule stands.
pub fn live(id: &str) -> bool {
    !id.is_empty() && crate::behaviors::Store::open().get(id).is_some_and(|b| b.enabled)
}

/// What is always the user's, whatever they answered before: production,
/// releases, merges and pushes, deletions, secrets, spending.
pub fn theirs(text: &str) -> bool {
    let lower = text.to_lowercase();
    crate::decisions::always_yours(text)
        || questions::reason_of(text, None).is_some()
        || crate::spend::spends(text)
        || text.contains(['$', '€', '£'])
        || lower.split(|c: char| !c.is_alphanumeric()).any(|w| {
            matches!(w, "merge" | "merges" | "merging" | "release" | "budget" | "cost" | "costs" | "credit" | "credits" | "spend" | "spending" | "dollar" | "dollars" | "euro" | "euros" | "cap" | "caps" | "allowance" | "undo" | "irreversible" | "permanently" | "label")
        })
}

// ---- what a question asks, from its words ----

/// Actions as one word each. A question with any other has no kind.
const VERBS: &[(&str, &[&str])] = &[
    ("create", &["create", "file", "write", "make", "draft"]),
    ("open", &["open"]),
    ("commit", &["commit"]),
    ("run", &["run", "rerun", "repeat", "start"]),
    ("check", &["check", "recheck", "verify", "test", "validate"]),
    ("review", &["review", "rereview"]),
    ("fix", &["fix"]),
    ("update", &["update", "refresh", "align", "sync"]),
    ("move", &["move"]),
    ("add", &["add", "attach", "include", "put"]),
    ("save", &["save", "record", "note", "log"]),
    ("tell", &["tell", "relay", "ask", "hand", "pass"]),
    ("close", &["close"]),
    ("rebase", &["rebase"]),
    ("split", &["split"]),
];

/// What they act on.
const NOUNS: &[(&str, &[&str])] = &[
    ("ticket", &["ticket", "tickets", "issue", "issues"]),
    ("PR", &["pr", "prs"]),
    ("branch", &["branch", "branches"]),
    ("worktree", &["worktree", "worktrees"]),
    ("tests", &["test", "tests", "suite", "spec", "specs"]),
    ("smoke", &["smoke"]),
    ("lint", &["lint", "linter", "typecheck"]),
    ("build", &["build"]),
    ("docs", &["doc", "docs", "readme", "documentation"]),
    ("report", &["report"]),
    ("page", &["page", "pages"]),
    ("screenshot", &["screenshot", "screenshots"]),
    ("memory", &["memory"]),
    ("note", &["note", "notes"]),
    ("comment", &["comment", "comments"]),
    ("plan", &["plan"]),
    ("reviewer", &["reviewer", "reviewers"]),
    ("session", &["session", "sessions"]),
    ("request", &["request", "requests", "agenda"]),
    ("space", &["space", "spaces"]),
    ("changes", &["change", "changes", "fix", "fixes", "files", "work"]),
    ("time", &["time", "estimate"]),
    ("sprint", &["sprint"]),
    ("storybook", &["storybook"]),
    ("dev", &["dev", "staging"]),
];

/// Other people, accounts and their data: no rule, whoever names the question.
const OUTSIDE: &[&str] = &[
    "email", "emails", "mail", "slack", "invite", "invites", "customer", "customers", "client", "clients", "public", "publicly", "account", "accounts", "org", "organisation", "organization", "permission", "permissions", "admin", "aws", "iam", "database",
    "db", "migration", "migrations", "password", "login", "sign", "dns", "domain", "sudo", "kill", "infrastructure", "server", "servers", "everyone",
];

/// Words that make a question more than its verb and noun: read from its
/// words alone (`kind`), such a question has no kind (the brain may name it).
const NEVER: &[&str] = &[
    "email", "emails", "mail", "slack", "invite", "customer", "customers", "client", "public", "publicly", "post", "send", "share", "account", "accounts", "org", "organisation", "organization", "permission", "permissions", "access", "role",
    "admin", "aws", "iam", "database", "db", "migration", "migrations", "schema", "setting", "settings", "config", "flag", "domain", "dns", "password", "login", "install", "upgrade", "restart", "stop", "kill", "cancel", "skip", "without", "disable",
    "enable", "switch", "turn", "everyone", "team", "upload", "download",
];

/// Words that say nothing of what is done.
const FILLERS: &[&str] = &[
    "the", "a", "an", "it", "its", "this", "that", "these", "those", "them", "my", "your", "our", "their", "new", "now", "next", "first", "also", "then", "too", "as", "well", "again", "here", "there", "please", "just", "all", "both", "two", "three", "four",
    "five", "one", "more", "rest", "of", "for", "to", "in", "on", "into", "with", "from", "against", "about", "up", "out", "by", "at", "and", "or", "full", "whole", "draft", "small", "separate", "own", "same", "current", "ahead", "through", "back", "over",
    "is", "are", "be", "will", "would", "i", "you", "we", "me", "do", "does", "youtrack", "github", "local", "locally", "proposed", "drafted", "follow", "followup", "missing", "open", "bug", "feature", "task",
];

/// How a question begins before it says what: cut, longest first.
const LEADS: &[&str] = &[
    "do you want me to", "would you like me to", "do you want the session to", "is it ok to", "is it okay to", "ok to", "okay to", "want me to", "shall i", "should i", "should we", "shall we", "may i", "can i", "could i", "should the session", "may the session", "should it", "ready to", "want to", "allow me to",
];

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().replace("pull request", "pr").replace("re-run", "rerun").replace("re-check", "recheck").replace("re-review", "rereview").replace("follow-up", "followup").split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn of(table: &[(&'static str, &[&str])], w: &str) -> Option<&'static str> {
    table.iter().find(|(_, forms)| forms.contains(&w)).map(|(k, _)| *k)
}

/// A name, an id, a number, a path, a quoted title: which one, not what.
fn without_names(text: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let open = matches!(c, '"' | '“' | '`' | '(') || (c == '\'' && chars.get(i.wrapping_sub(1)).is_none_or(|p| p.is_whitespace()));
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if open => {
                quote = Some(match c {
                    '“' => '”',
                    '(' => ')',
                    c => c,
                })
            }
            None => out.push(c),
        }
    }
    // Unbalanced: as it was.
    let out = if quote.is_some() { text.to_string() } else { out };
    out.split_whitespace().filter(|w| !w.chars().any(|c| c.is_ascii_digit()) && !w.contains(['/', '#', '_'])).collect::<Vec<_>>().join(" ")
}

/// The one question `text` asks; None: none, or several.
fn one_question(text: &str) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.matches('?').count() != 1 || !flat.ends_with('?') {
        return None;
    }
    let body = flat.trim_end_matches('?');
    let start = [". ", "! ", "; ", "\u{2022} ", ": "].iter().filter_map(|m| body.rfind(m).map(|i| i + m.len())).max().unwrap_or(0);
    Some(body[start..].trim().to_string())
}

/// What `question` asks, as a key: its actions and what they act on
/// (`commit+open PR dev`), or for a question with a pick, what is picked
/// (`where: ticket`). None: not read whole.
pub fn kind(question: &str) -> Option<String> {
    // (A comma says "and": "commit, open the PR".)
    let q = without_names(&one_question(question)?).replace([',', ';'], " and ");
    let ws = words(&q);
    if ws.is_empty() || ws.iter().any(|w| NEVER.contains(&w.as_str())) {
        return None;
    }
    let nouns = |ws: &[String]| {
        let mut n: Vec<&str> = ws.iter().filter_map(|w| of(NOUNS, w)).collect();
        n.sort_unstable();
        n.dedup();
        n
    };
    if matches!(ws[0].as_str(), "where" | "which" | "what" | "how" | "who") {
        // "Where should the ticket go?": a pick, of a kind when every word of it is known.
        let known = ws[1..].iter().all(|w| FILLERS.contains(&w.as_str()) || of(NOUNS, w).is_some() || matches!(w.as_str(), "should" | "go" | "goes" | "much" | "state" | "priority" | "type" | "board"));
        let n = nouns(&ws);
        let about = ws.iter().find(|w| matches!(w.as_str(), "state" | "priority" | "type" | "board")).map(|w| format!(" {w}")).unwrap_or_default();
        return (known && !n.is_empty()).then(|| format!("{}:{about} {}", ws[0], n.join(" ")));
    }
    let flat = ws.join(" ");
    let mut leads: Vec<&&str> = LEADS.iter().collect();
    leads.sort_by_key(|l| std::cmp::Reverse(l.len()));
    let rest = leads.iter().find_map(|l| flat.strip_prefix(**l).filter(|r| r.starts_with(' '))).unwrap_or(&flat).trim().to_string();
    let ws: Vec<String> = rest.split(' ').map(String::from).collect();
    // Its first word says what to do, and so does each one after "and": all of them known.
    let mut verbs: Vec<&str> = vec![];
    let mut things: Vec<String> = vec![];
    for (i, w) in ws.iter().enumerate() {
        let leads = i == 0 || (matches!(ws[i - 1].as_str(), "and" | "then" | "or" | "also") && of(VERBS, w).is_some());
        if leads {
            // "Make …", "start …" of something that isn't known says too little.
            verbs.push(of(VERBS, w)?);
        } else if of(NOUNS, w).is_some() || FILLERS.contains(&w.as_str()) {
            if let Some(n) = of(NOUNS, w) {
                things.push(n.to_string());
            }
        } else {
            return None;
        }
    }
    things.sort_unstable();
    things.dedup();
    // "Create it?", "Go on?" don't say what.
    if things.is_empty() {
        return None;
    }
    Some(format!("{} {}", verbs.join("+"), things.join(" ")).trim().to_string())
}

/// The key `question` is kept by: read from its words (`kind`), or the
/// brain's name for what it asks (`asks`), in the same known words. None: it
/// has no name, the name says too little ("continue", "decide"), or it is
/// about what never gets a rule.
pub fn key_of(question: &str, asks: &str) -> Option<String> {
    if let Some(k) = kind(question) {
        return Some(k);
    }
    let name = without_names(asks).replace([',', ';', '+'], " and ");
    let ws: Vec<String> = words(&name).into_iter().filter(|w| !matches!(w.as_str(), "a" | "an" | "the" | "its" | "it" | "to" | "into" | "on" | "in" | "for" | "of" | "this" | "that" | "new" | "session" | "sessions" | "session's")).collect();
    // Other people, accounts, data: never by a rule, in the question's words or the name's.
    if ws.len() < 2 || ws.len() > 8 || ws.iter().chain(words(question).iter()).any(|w| OUTSIDE.contains(&w.as_str())) {
        return None;
    }
    let dev = words(question).iter().any(|w| w == "dev");
    if matches!(ws[0].as_str(), "where" | "which" | "what" | "how" | "who") {
        return Some(format!("{}: {}", ws[0], ws[1..].iter().map(|w| of(NOUNS, w).unwrap_or(w)).collect::<Vec<_>>().join(" ")));
    }
    if matches!(ws[0].as_str(), "continue" | "proceed" | "go" | "decide" | "choose" | "answer" | "approve" | "confirm" | "allow" | "do" | "wait") {
        return None;
    }
    let (mut verbs, mut things): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for (i, w) in ws.iter().enumerate() {
        match w.as_str() {
            "and" | "then" => {}
            _ if i == 0 || matches!(ws[i - 1].as_str(), "and" | "then") && of(NOUNS, w).is_none() => verbs.push(of(VERBS, w).unwrap_or(w).to_string()),
            _ => things.push(of(NOUNS, w).unwrap_or(w).to_string()),
        }
    }
    // "Create the ticket and close the PR?" named "create a ticket" leaves something out: no name.
    let spoken = words(&question.replace([',', ';'], " and "));
    if spoken.windows(2).any(|p| matches!(p[0].as_str(), "and" | "then") && of(VERBS, &p[1]).is_some_and(|v| of(NOUNS, &p[1]).is_none() && !verbs.iter().any(|x| x == v))) {
        return None;
    }
    // It says where, whether the brain did or not.
    if dev {
        things.push("dev".into());
    }
    things.sort_unstable();
    things.dedup();
    (!things.is_empty()).then(|| format!("{} {}", verbs.join("+"), things.join(" ")))
}

/// The brain's name, as it is shown: one short line, in lower case.
fn name_of(asks: &str) -> String {
    let t = asks.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::agenda::clip(t.trim_end_matches(['?', '.']), 60)
}

/// What a row's questions ask, in plain words.
pub fn said_as(key: &str, row: &Row) -> String {
    if row.name.is_empty() { phrase(key) } else { row.name.clone() }
}

/// What `answer` to a question of kind `key` means: `yes`, `no`, or which
/// pick. `agreed`: they took the tower's own first pick, whose words may say
/// more than yes; in their own words, a yes with more to it is no plain yes.
/// None: something else.
pub fn meaning(key: &str, answer: &str, agreed: bool) -> Option<String> {
    let t = answer.replace("(Recommended)", "").replace("(recommended)", "");
    let ws = words(&t);
    let first = ws.first()?.as_str();
    if let Some((_, _)) = key.split_once(':') {
        return (ws.len() <= 6).then(|| format!("pick: {}", ws.join(" ")));
    }
    if matches!(first, "no" | "nope" | "don't" | "dont" | "not" | "skip" | "leave" | "wait" | "later" | "never" | "hold") {
        return (agreed || ws.len() <= 6).then(|| "no".into());
    }
    let does = of(VERBS, first).is_some_and(|v| key.split(' ').next().is_some_and(|vs| vs.split('+').next() == Some(v)));
    if !(does || matches!(first, "yes" | "yep" | "yeah" | "ok" | "okay" | "sure" | "go" | "do" | "ja")) {
        return None;
    }
    let more = !agreed && (ws.len() > 8 || ws.iter().any(|w| matches!(w.as_str(), "but" | "except" | "only" | "instead" | "first" | "unless" | "if" | "don't" | "not" | "also" | "after" | "when" | "once")));
    (!more).then(|| "yes".into())
}

/// `commit+open PR dev` as a person says it: "commit and open a PR into dev".
pub fn phrase(key: &str) -> String {
    let list = |v: &[String]| match v {
        [] => String::new(),
        [a] => a.clone(),
        [a @ .., z] => format!("{} and {z}", a.join(", ")),
    };
    let (head, rest) = match key.split_once(": ") {
        Some((wh, rest)) => (Some(wh), rest),
        None => (None, key),
    };
    let named = |n: &str| match n {
        "tests" | "docs" | "changes" => format!("the {n}"),
        "lint" | "storybook" | "memory" => n.to_string(),
        "smoke" => "the smoke check".into(),
        "time" => "time".into(),
        // (A word of the brain's own.)
        n if !NOUNS.iter().any(|(k, _)| *k == n) => n.to_string(),
        _ => format!("a {n}"),
    };
    if let Some(wh) = head {
        let (about, thing): (Vec<&str>, Vec<&str>) = rest.split(' ').filter(|w| !w.is_empty()).partition(|w| matches!(*w, "state" | "priority" | "type" | "board"));
        let things = list(&thing.iter().map(|n| named(n)).collect::<Vec<_>>());
        return match (wh, about.first()) {
            (_, Some(a)) => format!("which {a} {things} gets"),
            ("where", _) => format!("where {things} goes"),
            (wh, _) => format!("{wh} {things}"),
        };
    }
    let mut parts = rest.split(' ');
    let verbs: Vec<String> = parts.next().unwrap_or("").split('+').map(String::from).collect();
    let nouns: Vec<&str> = parts.collect();
    let dev = nouns.contains(&"dev");
    let things = list(&nouns.iter().filter(|n| **n != "dev").map(|n| named(n)).collect::<Vec<_>>());
    let on = match (dev, nouns.contains(&"PR")) {
        (true, true) => " into dev",
        (true, false) => " on dev",
        _ => "",
    };
    format!("{} {things}{on}", list(&verbs)).replace("  ", " ").trim().to_string()
}

/// The answer, as the card and the rule say it: "yes", "no", "Current sprint".
fn answer_word(said: &Said) -> String {
    match said.meaning.as_str() {
        "yes" | "no" => said.meaning.clone(),
        _ => said.answer.replace("(Recommended)", "").trim().to_string(),
    }
}

/// The card: "always do this?", for `key`, answered so five times.
pub fn card(key: &str, row: &Row, said: &Said) -> crate::failover::Card {
    let what = said_as(key, row);
    let title = match said.meaning.as_str() {
        "yes" => format!("You've said yes {STREAK} times in a row when a session asks to {what}. Always do this?"),
        "no" => format!("You've said no {STREAK} times in a row when a session asks to {what}. Always say no?"),
        _ => format!("You've picked \"{}\" {STREAK} times in a row when a session asks {what}. Always pick it?", answer_word(said)),
    };
    let asked: Vec<String> = row.last.iter().rev().take(STREAK).map(|s| format!("- {} → {}", s.question, s.answer)).collect();
    let detail = format!(
        "The tower would answer this itself from now on, in every space. Production, spending, secrets and deletions stay yours, also when a question like this touches one.\n\nYour last {STREAK}:\n{}\n\nIt becomes a behavior you can read, change or remove. You're asked this once.",
        asked.join("\n")
    );
    crate::failover::Card {
        title,
        detail,
        options: vec![
            ("Always do this".into(), "The tower answers it for you from now on.".into(), "always".into(), true),
            ("Keep asking me".into(), "Nothing changes, and you aren't asked this again.".into(), "ask".into(), false),
        ],
    }
}

/// The behavior their yes writes: title, summary, text.
pub fn behavior(key: &str, row: &Row, said: &Said) -> (String, String, String) {
    let what = said_as(key, row);
    let (when, answer) = match said.meaning.as_str() {
        "yes" => (format!("When a session asks to {what}"), "say yes".to_string()),
        "no" => (format!("When a session asks to {what}"), "say no".to_string()),
        _ => (format!("When a session asks {what}"), format!("pick \"{}\"", answer_word(said))),
    };
    let title = format!("Always: {what}");
    let summary = format!("{when}, the tower answers for you: {answer}.");
    let text = format!(
        "{when}, {answer} for the user: make it your first pick (`--decision auto`), and don't raise it. They answered it so {STREAK} times in a row and then said to always do this.\n\nThis holds only for a question that asks that and nothing more. One that also touches production, a release or merge, spending, secrets or a deletion is still theirs. When their later words say otherwise, make those your first pick: then it goes to them."
    );
    (title, summary, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_ask_in_other_words_is_one_kind() {
        for (want, all) in [
            ("create ticket", &["Create the ticket?", "Should I create a ticket for this now?", "Want me to file the issue 'Dates are wrong' in YouTrack?", "Shall I write the tickets for both?", "The fix is in. Do you want me to create a follow-up ticket?"][..]),
            ("commit+open PR dev", &["Commit this and open a PR into dev?", "Commit, then open the PR into dev?"]),
            ("run tests", &["Should I run the full test suite again?", "Re-run the tests now?"]),
            ("check dev page", &["Should I check the page on dev?", "Verify the two pages on dev now?"]),
            ("where: ticket", &["Where should this ticket go?", "Where should the new 'Oven' ticket go?"]),
        ] {
            for q in all {
                assert_eq!(kind(q).as_deref(), Some(want), "{q}");
            }
        }
    }

    #[test]
    fn what_it_cant_read_whole_has_no_kind() {
        for q in [
            // More than one question, or none.
            "Create the ticket? And who gets it?",
            "I'm waiting for your yes to create the ticket.",
            // An action or a thing it doesn't know, beside one it does.
            "Create the ticket and frobnicate the index?",
            "Create the ticket and email it to the customer?",
            "Create the ticket, then switch the flag?",
            "Run the tests and the import?",
            "Create it?",
            "Should I continue?",
            "Proceed?",
            "Make the heading bigger?",
            "Which colour should the button be?",
            "Should dates be day first?",
        ] {
            assert_eq!(kind(q), None, "{q}");
        }
    }

    #[test]
    fn an_answer_means_yes_no_or_its_pick_and_a_yes_with_more_to_it_means_neither() {
        for (a, agreed, want) in [
            ("Yes", false, Some("yes")),
            ("Create", true, Some("yes")),
            ("Yes, create the ticket as drafted; don't start on it.", true, Some("yes")),
            ("go ahead", false, Some("yes")),
            ("yes but put it in the next sprint", false, None),
            ("yes, and also fix the date", false, None),
            ("No, leave it", false, Some("no")),
            ("Wait", false, Some("no")),
            ("what does it say?", false, None),
            ("show me the text", false, None),
        ] {
            assert_eq!(meaning("create ticket", a, agreed).as_deref(), want, "{a}");
        }
        assert_eq!(meaning("where: ticket", "Current sprint (Recommended)", true).as_deref(), Some("pick: current sprint"));
    }

    const HOUR: u64 = 3_600_000;

    fn five(q: &str, a: &str) -> (Standing, String) {
        let mut s = Standing::default();
        let mut key = String::new();
        for i in 0..STREAK as u64 {
            key = s.learn(q, "", a, true, (i + 1) * HOUR).unwrap();
        }
        (s, key)
    }

    #[test]
    fn five_answers_in_a_row_that_mean_the_same_are_ripe_once() {
        let (mut s, key) = five("Should I create the ticket?", "Yes, create it");
        assert_eq!(s.ripe(&key).unwrap().meaning, "yes");
        // Four aren't, nor five with another between them.
        let mut four = s.clone();
        four.kinds.get_mut(&key).unwrap().last.pop();
        assert!(four.ripe(&key).is_none());
        let mut broken = s.clone();
        broken.learn("Should I create a ticket for this?", "", "No, not this one", false, 9 * HOUR);
        assert!(broken.ripe(&key).is_none());
        broken.learn("Should I create a ticket for this?", "", "Yes", false, 10 * HOUR);
        assert!(broken.ripe(&key).is_none(), "the streak starts again");
        // Asked once, whatever they said.
        s.kinds.get_mut(&key).unwrap().offered_ms = 20;
        assert!(s.ripe(&key).is_none());
    }

    #[test]
    fn production_spending_secrets_and_deletions_are_never_offered() {
        for (q, a) in [
            ("Run the tests on dev?", "Yes, up to $5"),
            ("Open the PR?", "Yes, open it against main"),
            ("Update the docs?", "Yes, and the production key page"),
            ("Create the ticket?", "Yes, then delete the old one"),
            ("Should I open the PR?", "Yes, and merge it"),
        ] {
            let (s, key) = five(q, a);
            assert!(s.kinds[&key].last.iter().all(|s| s.theirs), "{q} -> {a}");
            assert!(s.ripe(&key).is_none(), "{q} -> {a}");
        }
        for q in ["Deploy to production?", "Delete the branch?", "Merge the PR?", "Rotate the API key?", "Release it now?", "Run the paid check for about 3 dollars?"] {
            assert!(kind(q).is_none() || theirs(q), "{q}");
        }
    }

    #[test]
    fn the_card_and_the_behavior_say_it_in_plain_words() {
        for (key, want) in [
            ("create ticket", "create a ticket"),
            ("commit+open PR dev", "commit and open a PR into dev"),
            ("run tests", "run the tests"),
            ("check dev page", "check a page on dev"),
            ("where: ticket", "where a ticket goes"),
            ("what: state ticket", "which state a ticket gets"),
            ("install dependencies", "install dependencies"),
        ] {
            assert_eq!(phrase(key), want);
        }
        let (s, key) = five("Should I create the ticket?", "Yes, create it");
        let row = &s.kinds[&key];
        let c = card(&key, row, row.last.last().unwrap());
        assert_eq!(c.title, "You've said yes 5 times in a row when a session asks to create a ticket. Always do this?");
        assert!(c.detail.contains("stay yours") && c.options.len() == 2, "{}", c.detail);
        let (title, summary, text) = behavior(&key, row, row.last.last().unwrap());
        assert_eq!(title, "Always: create a ticket");
        assert!(summary.ends_with("the tower answers for you: say yes."), "{summary}");
        assert!(text.contains("still theirs"), "{text}");
    }

    #[test]
    fn a_rule_stands_only_once_it_has_a_behavior() {
        let (mut s, key) = five("Should I create the ticket?", "Yes, create it");
        assert!(s.rule("Create the ticket?", "").is_none());
        let row = s.kinds.get_mut(&key).unwrap();
        (row.behavior, row.meaning) = ("always-create-a-ticket".into(), "yes".into());
        assert_eq!(s.rule("Want me to file an issue for it?", "").unwrap().0, key);
        assert!(s.rule("Create the ticket and close the PR?", "").is_none());
    }

    #[test]
    fn the_brains_name_groups_what_the_words_alone_dont_say() {
        for (q, asks, want) in [
            ("Create it? Bug · Normal · current sprint", "create a ticket", Some("create ticket")),
            ("It has a title and a reason now, file it?", "file the issue", Some("create ticket")),
            ("The lockfile changed. Shall I run npm ci before the tests?", "install dependencies", Some("install dependencies")),
            ("Two tests fail on dev only. Look at them there?", "run tests", Some("run dev tests")),
            ("Current sprint, or the next one?", "which sprint for the ticket", Some("which: sprint ticket")),
            ("Keep the oven commit and open a PR with it?", "commit and open a PR", Some("commit+open PR")),
            // It leaves out an action the question has.
            ("The date bug is clear now: create a ticket for it and close the old PR?", "create a ticket", None),
            // It says too little, or nothing.
            ("Should I go on with it?", "continue", None),
            ("Shall I do what I proposed?", "approve the proposal", None),
            ("Shall I do what I proposed?", "", None),
            // Other people, accounts, data.
            ("Send the summary to the customer?", "send a summary", None),
            ("It is ready, shall I tell them?", "email the team", None),
            ("Run the backfill on the dev database?", "run a backfill", None),
        ] {
            assert_eq!(key_of(q, asks).as_deref(), want, "{q} / {asks}");
        }
        // The words known here win over the name; the names are what the brain is shown.
        assert_eq!(key_of("Create the ticket?", "do the thing").as_deref(), Some("create ticket"));
        let mut s = Standing::default();
        s.learn("The lockfile changed. Shall I run npm ci before the tests?", "install dependencies", "Yes", false, HOUR);
        s.learn("Create the ticket?", "", "Yes", false, HOUR);
        s.learn("Should I create the ticket?", "", "Yes", false, 2 * HOUR);
        assert_eq!(s.names(), ["create a ticket", "install dependencies"]);
    }

    /// Three sessions ask the same and one answer goes to all; one is sent again after it failed.
    #[test]
    fn one_answer_to_several_sessions_counts_once() {
        let mut s = Standing::default();
        for i in 0..STREAK as u64 {
            s.learn("Create the ticket?", "", "Yes", false, HOUR + i * 1_000);
        }
        let row = &s.kinds["create ticket"];
        assert_eq!((row.count, row.last.len()), (1, 1));
        assert!(s.ripe("create ticket").is_none());
    }

    /// `HERDER_TOWER_REPLAY_STANDING=<learning.json>`: the kinds in the
    /// answers kept there (nothing without it).
    #[test]
    fn replay_the_answers_of_this_mac() {
        let Ok(p) = std::env::var("HERDER_TOWER_REPLAY_STANDING") else { return };
        let learned: crate::scoring::Learned = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let s = Standing::from_learned(&learned);
        let mut rows: Vec<_> = s.kinds.iter().collect();
        rows.sort_by_key(|(_, r)| std::cmp::Reverse(r.count));
        for (k, r) in rows {
            println!("REPLAY {} {k} [{}]{}", r.count, phrase(k), if s.ripe(k).is_some() { " RIPE" } else { "" });
            for l in &r.last {
                println!("REPLAY    {:8} {} {} -> {}", l.meaning, if l.theirs { "THEIRS" } else { "" }, l.question, l.answer);
            }
        }
    }
}
