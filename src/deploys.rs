//! Dev deploys: the tower says yes itself to a session that asks to start
//! one, or to put the deploy label on its PR into dev (the user, 17 Dec:
//! "let the tower start dev deploys and add the deploy label without
//! asking"). Production, spending, secrets and deletions stay the user's,
//! and so does every merge.
//!
//! - **What it takes** (`ask_of`, `command_of`): a question, a turn that
//!   ends waiting for that yes, a card a brain raises, or a Bash prompt that
//!   asks for a dev deploy or the deploy label and nothing more. A deploy has
//!   to name dev; a label goes only on PRs the tower knows go into dev.
//! - **What it answers**: its own words (`reply`), never a pick of the
//!   brain's: dev only, no merge, and stop if a migration would go out.
//! - **What stays the user's** (`Read::Held`): a database migration among
//!   what would go out (named, on a PR it names, or on one merged into dev
//!   and not deployed yet), and a "wait" of the user's that still stands
//!   (`Holds`: an answer like "not yet" on such a card, or `tower deploys
//!   wait`). Anything it can't read for sure goes the old way: the escalate
//!   list makes it the user's.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::prs::Pr;
use crate::prscore::is_dev;
use crate::questions::{self, QuestionSet, RuleYes};

/// A day: what a nightly deploy has taken out by then.
const DAY_MS: u64 = 24 * 3600 * 1000;

/// What a question asks for, when it is a dev deploy or the deploy label and nothing more.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ask {
    /// Start a deploy (dev is named).
    pub deploy: bool,
    /// Put the deploy label on a PR.
    pub label: bool,
    /// It also says the merge is waiting: that stays the user's (the PR's merge card).
    pub merge: bool,
    /// The PRs it names.
    pub prs: Vec<u64>,
    /// It says a database migration goes out with it.
    pub migration: bool,
}

/// A PR the question is about, as the tower's records have it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Known {
    pub number: u64,
    /// The branch it goes into.
    pub base: String,
    /// It carries a database migration (`prscore`).
    pub migration: bool,
    /// It is merged already: the label does nothing any more, a deploy does.
    pub merged: bool,
}

/// What the tower knows of a dev deploy a session asks for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    /// The PRs the question names that the tower follows; with none named, the session's own open ones.
    pub prs: Vec<Known>,
    /// PRs merged into dev and not deployed yet that carry a migration.
    pub migrations: Vec<u64>,
    /// The user's word to wait, while it stands.
    pub hold: Option<Hold>,
    /// The workflow file a `gh workflow run` names, as dev has it.
    pub workflow: String,
    /// The repos it would deploy.
    pub repos: Vec<String>,
}

impl Place {
    /// What the tower's records say of the deploy that `session`, in `space`,
    /// asks for: `named`, the PRs it names; `here`, the repository its folder
    /// is in (`owner/name`); `all`, the PRs the tower follows; `tracks`, the
    /// release tracks (`state.releases`). A PR merged into dev with a
    /// migration waits to go out until its track says it was deployed; where
    /// the track finds no deploy of dev at all (no deployment, no deploy
    /// workflow run on dev), for a day (the nightly has taken it by then).
    pub fn of(named: &[u64], session: &str, space: Option<&str>, here: Option<&str>, all: &[Pr], tracks: &Value, now: u64) -> Place {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let in_space = |p: &Pr| p.space.as_deref().zip(space).is_some_and(|(a, b)| same(a, b));
        let migration = |p: &Pr| p.score.as_ref().is_some_and(|s| s.flags.iter().any(|f| f == "migration"));
        // Where its track has it: deployed already, or the repo's deployments aren't known.
        let out = |p: &Pr| {
            let repo = tracks.as_object().into_iter().flat_map(|t| t.values()).filter_map(|t| t["repos"].as_array()).flatten().filter(|r| r["repo"].as_str().is_some_and(|r| same(r, &p.repo)));
            let mut known = false;
            for r in repo {
                known |= !r["deployed"].is_null();
                if r["changes"].as_array().into_iter().flatten().any(|c| c["number"] == p.number && matches!(c["stage"].as_str(), Some("deployed" | "released"))) {
                    return true;
                }
            }
            !known && p.merged_ms.or(p.closed_ms).is_none_or(|m| now.saturating_sub(m) > DAY_MS)
        };
        let mut about: Vec<&Pr> = vec![];
        for n in named {
            let with: Vec<&Pr> = all.iter().filter(|p| p.number == *n).collect();
            let of_here = with.iter().find(|p| here.is_some_and(|h| same(h, &p.repo)));
            if let Some(p) = of_here.or_else(|| with.iter().find(|p| p.session == session)).or_else(|| with.iter().find(|p| in_space(p))) {
                about.push(p);
            }
        }
        if named.is_empty() {
            about = all.iter().filter(|p| p.session == session && p.open()).collect();
        }
        let mut repos: Vec<String> = about.iter().map(|p| p.repo.clone()).collect();
        repos.extend(here.map(String::from));
        if repos.is_empty() {
            repos = all.iter().filter(|p| p.session == session || in_space(p)).map(|p| p.repo.clone()).collect();
        }
        repos.sort_by_key(|r| r.to_lowercase());
        repos.dedup_by(|a, b| same(a, b));
        let migrations = all.iter().filter(|p| p.state == "merged" && is_dev(&p.base) && migration(p) && repos.iter().any(|r| same(r, &p.repo)) && !out(p)).map(|p| p.number).collect();
        let prs = about.iter().map(|p| Known { number: p.number, base: p.base.clone(), migration: migration(p) && !(p.state == "merged" && out(p)), merged: p.state == "merged" }).collect();
        Place { prs, migrations, repos, ..Default::default() }
    }
}

/// The tower's reading of a question set that asks for a dev deploy.
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    /// It says yes itself.
    Yes(RuleYes),
    /// It would, but this makes it the user's (why).
    Held(String),
}

/// Why the tower said yes to a dev deploy itself.
pub const DEPLOY_YES: &str = "it only starts a dev deploy: the tower says yes to that itself (production stays yours)";
/// Why it said yes to the deploy label.
pub const LABEL_YES: &str = "it only adds the deploy label to a PR into dev: the tower says yes to that itself (the merge stays yours)";

/// What the session is told: what it may do, and where it stops.
pub fn reply(ask: &Ask) -> String {
    let stop = "If it would take a database migration out, stop and ask the user first.";
    if ask.label && !ask.deploy {
        let on = match ask.prs.as_slice() {
            [] => "your PR".to_string(),
            ns => crate::prs::numbers(ns),
        };
        return format!("Yes: add the deploy label to {on} yourself. Don't merge; the user merges. {stop}");
    }
    let label = if ask.label { ", with the deploy label where it needs one" } else { "" };
    format!("Yes: start the dev deploy now{label}. Dev only: nothing to production, no merge. {stop}")
}

/// `owner/name` of a GitHub remote (`git@github.com:acme/shop.git`, `https://github.com/acme/shop`).
pub fn repo_of(url: &str) -> Option<String> {
    let path = url.trim().trim_end_matches('/').trim_end_matches(".git").split("github.com").nth(1)?.trim_start_matches([':', '/']);
    let mut parts = path.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty() => Some(format!("{o}/{n}")),
        _ => None,
    }
}

// ---- what a question asks, from its words ----

/// Lower case, plain quotes, no markdown and no links.
fn plain(text: &str) -> String {
    let t = text.to_lowercase().replace(['’', '‘'], "'").replace(['*', '`', '_'], "");
    t.lines().map(|l| l.split_whitespace().filter(|w| !w.contains("://")).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n")
}

/// A clause's words ("don't" is `don`, `t`).
fn words(clause: &str) -> Vec<String> {
    clause.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// `text` without what says no migration goes out ("no migration", "without any migrations").
fn without_no_migration(text: &str) -> String {
    let mut t = format!(" {} ", text.split(' ').collect::<Vec<_>>().join(" "));
    for no in ["no database migrations", "no database migration", "no new migrations", "no migrations", "no migration", "without any migrations", "without any migration", "without migrations", "without a migration", "without a database migration", "not a migration"] {
        t = t.replace(&format!(" {no}"), " ");
    }
    t
}

/// `#12 (the film list)` → `#12`: what a PR is called isn't what is asked.
fn without_pr_names(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '#' && c.get(i + 1).is_some_and(char::is_ascii_digit) {
            out.push('#');
            i += 1;
            while c.get(i).is_some_and(char::is_ascii_digit) {
                out.push(c[i]);
                i += 1;
            }
            let open = if c.get(i) == Some(&' ') { i + 1 } else { i };
            if c.get(open) == Some(&'(')
                && let Some(close) = c[open..].iter().position(|x| *x == ')')
            {
                i = open + close + 1;
            }
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// Cut at `.`, `!`, `?`, `;`, `:` before a space (or the end), and at line ends; `true`: it ended on a `?`.
fn clauses(text: &str) -> Vec<(String, bool)> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut cur) = (vec![], String::new());
    for (i, &ch) in c.iter().enumerate() {
        let ends = c.get(i + 1).is_none_or(|n| n.is_whitespace());
        if ch == '\n' || (".!?;:".contains(ch) && ends) {
            let t = cur.trim().trim_start_matches(['-', '•', ' ']).to_string();
            if t.chars().any(char::is_alphanumeric) {
                out.push((t, ch == '?'));
            } else if ch == '?'
                && let Some(last) = out.last_mut()
            {
                last.1 = true;
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let t = cur.trim().trim_start_matches(['-', '•', ' ']).to_string();
    if t.chars().any(char::is_alphanumeric) {
        out.push((t, false));
    }
    out
}

/// PR numbers (`#12`, `PR 12`, `…/pull/12`).
pub fn numbers_in(text: &str) -> Vec<u64> {
    let lower = text.to_lowercase();
    let mut out: Vec<u64> = vec![];
    for mark in ["#", "/pull/", "pr ", "prs "] {
        // "PR 1 (#12)": its own list's first is #12.
        if mark.starts_with('p') && !out.is_empty() {
            break;
        }
        for (i, _) in lower.match_indices(mark) {
            // "pr 12", not "sharp 12".
            if mark.starts_with('p') && lower[..i].chars().next_back().is_some_and(char::is_alphanumeric) {
                continue;
            }
            if let Ok(n) = lower[i + mark.len()..].chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u64>()
                && !out.contains(&n)
            {
                out.push(n);
            }
        }
    }
    out
}

/// Words that make it more than a dev deploy wherever they stand: production
/// and releases; something that went wrong (the user hears of it).
const NEVER: &[&str] = &[
    "prod", "production", "main", "master", "trunk", "release", "releases", "releasing", "promote", "promotes", "promoting", "customers", "staging", "hotfix", "failed", "fails", "failing", "failure",
    "broke", "broken", "breaks", "crashed", "crashes", "rollback", "rolled", "revert", "reverts", "again", "retry", "cancelled", "canceled", "stuck",
    // Something to decide or do beside it.
    "decide", "decision", "choose", "pick", "separate", "yourself",
];

/// Actions beside the deploy that make an ask more than one, and what costs money.
const OTHERS: &[&str] = &[
    "switch", "switches", "switching", "turn", "turns", "turning", "enable", "enabling", "disable", "disabling", "changing", "give", "giving", "grant", "granting", "moving", "create", "creating", "delete",
    "deleting", "remove", "removing", "writing", "send", "sending", "email", "buy", "upgrade", "install", "invite", "publish", "pushing", "migrate", "backfill", "approve", "closing", "setting", "updating",
    "spend", "spending", "train", "generate", "translate", "rehearse", "bring", "opening", "building", "fixing", "insert", "seed", "making", "replace", "rename", "cancel", "pause", "raise", "permission",
    "permissions", "cost", "costs", "dollar", "dollars", "euro", "euros", "cent", "cents", "budget", "paid", "pay", "credits",
];

/// Words that are an action only where a verb stands ("and update the
/// page", not "the update"): after "and", "then", "to" or a comma, or first.
const OTHERS_AS_VERB: &[&str] = &[
    "change", "move", "drop", "write", "push", "restart", "close", "set", "update", "import", "export", "upload", "open", "build", "fix", "edit", "make", "stop", "skip", "reset", "leave", "keep", "put", "use", "post",
    "reply", "tell", "ask", "comment", "record", "finish", "start",
];

/// Another action in the clause, beside the deploy or the label.
fn does_more(clause: &str) -> bool {
    let spaced = clause.replace(',', " , ");
    let ws: Vec<String> = spaced.split(|c: char| !(c.is_alphanumeric() || c == ',')).filter(|w| !w.is_empty()).map(String::from).collect();
    ws.iter().enumerate().any(|(i, w)| {
        let verb = || match i.checked_sub(1).map(|p| ws[p].as_str()) {
            None => true,
            // (After "or" it is the other way to do it: the tower takes the deploy.)
            Some(p) => matches!(p, "and" | "then" | "to" | "," | "also" | "please" | "plus"),
        };
        // "then run the checks" looks; "then run routing 17" starts something of its own.
        let runs = matches!(w.as_str(), "run" | "rerun")
            && verb()
            && ws[i + 1..].iter().find(|n| !matches!(n.as_str(), "the" | "a" | "an" | "its" | "both" | "dev" | "new" | "that" | "this")).is_some_and(|n| !is_act(n) && !matches!(n.as_str(), "check" | "checks" | "test" | "tests" | "smoke" | "now"));
        // Starting the deploy is what it asks.
        let start = w == "start" && ws[i + 1..].iter().take(4).any(|n| is_act(n));
        OTHERS.contains(&w.as_str()) || runs || (OTHERS_AS_VERB.contains(&w.as_str()) && !start && verb())
    })
}

/// What may follow "then" in an ask: looking at what was deployed.
const AFTER: &[&str] = &["check", "checks", "verify", "test", "tests", "confirm", "run", "look", "see", "tell", "report", "wait", "merge", "the", "it", "i", "a"];

/// What `text` asks for, when it is a dev deploy or the deploy label and
/// nothing more (`Ask`). None: anything else, or anything more: another
/// action, a second question, production or a release, money, secrets, a
/// deletion, a deploy that went wrong, or a deploy that doesn't name dev.
/// Each clause that hands the user something has to ask for it (or say the
/// merge is theirs); the rest only reports.
pub fn ask_of(text: &str) -> Option<Ask> {
    let t = without_no_migration(&plain(text));
    // An amount, a cap, an allowance: spending is the user's, also when it only goes live with the deploy.
    if t.contains(['$', '€', '£']) || words(&t).iter().any(|w| matches!(w.as_str(), "dollar" | "dollars" | "euro" | "euros" | "cents" | "cap" | "caps" | "allowance" | "allowances")) {
        return None;
    }
    let mut ask = Ask { prs: numbers_in(&t), ..Default::default() };
    ask.migration = words(&t).iter().any(|w| matches!(w.as_str(), "migration" | "migrations" | "migrate" | "migrates" | "schema"));
    let t = without_pr_names(&t);
    let mut dev = false;
    for (clause, question) in clauses(&t) {
        let ws = words(&clause);
        if ws.iter().any(|w| NEVER.contains(&w.as_str())) {
            return None;
        }
        dev |= ws.iter().any(|w| is_dev(w));
        if advises_waiting(&ws) {
            return None;
        }
        let acts = acts_in(&ws);
        if question || hands(&clause, &ws, acts) {
            match acts {
                Some((deploy, label)) => {
                    let merge = merges(&ws);
                    // A merge that has to come first ("merge it and deploy dev?") is more than a deploy.
                    if !asks_plainly(&clause, &ws) || (merge && !label) || (question && !orders(&ws)) || names_more(&clause) || joins_more(&ws) {
                        return None;
                    }
                    ask.deploy |= deploy;
                    ask.label |= label;
                    ask.merge |= merge;
                }
                // Beside it: the PR's merge, which is the user's already.
                None if merges(&ws) && !does_more(&clause) && !names_more(&clause) => ask.merge = true,
                // "Waiting on you:": the next clause says for what.
                None if ws.len() <= 5 && !question && questions::asks_the_user(&clause) => {}
                None => return None,
            }
        } else if merges(&ws) && ws.iter().any(|w| w == "yours") {
            // "Merging it is yours too."
            ask.merge = true;
        } else if (merges(&ws) && !ws.iter().any(|w| matches!(w.as_str(), "had" | "was"))) || ws.iter().any(|w| w == "yours") {
            // What a merge brings with it, or something else that is theirs: the user reads that themselves.
            return None;
        }
        // Nothing else on the 90/10 list (what a report says of money is no ask; "go live" is on dev here).
        let rest: String = ws.iter().filter(|w| !is_act(w) && !is_merge(w) && *w != "live").cloned().collect::<Vec<_>>().join(" ");
        if questions::reason_of(&rest, None).is_some_and(|why| acts.is_some() || why != "it spends money") {
            return None;
        }
    }
    // A deploy names dev, so nothing guesses which one is meant; a label's PR says where it goes.
    if ask.deploy && (!dev || (ask.merge && !ask.label)) {
        return None;
    }
    (ask.deploy || ask.label).then_some(ask)
}

fn is_act(w: &str) -> bool {
    matches!(w, "deploy" | "deploys" | "deploying" | "deployment" | "redeploy" | "deployed" | "undeployed" | "label" | "labels" | "labelled" | "labeled" | "labelling" | "labeling")
}

fn is_merge(w: &str) -> bool {
    matches!(w, "merge" | "merges" | "merging" | "merged")
}

/// The clause says a merge is still to come (not that one was made, nor "the four new merges").
fn merges(ws: &[String]) -> bool {
    ws.iter().any(|w| matches!(w.as_str(), "merge" | "merging"))
}

/// What the clause would do: (start a deploy, add the label). None: neither.
fn acts_in(ws: &[String]) -> Option<(bool, bool)> {
    let deploy = |w: &String| matches!(w.as_str(), "deploy" | "deploys" | "deploying" | "deployment" | "redeploy");
    let label = |w: &String| matches!(w.as_str(), "label" | "labelled" | "labeled");
    // "the deploy label", "label it deploy", "a PR labelled deploy".
    let labels = ws.iter().any(label) && ws.iter().any(deploy);
    let deploys = ws.iter().enumerate().any(|(i, w)| deploy(w) && !ws.get(i + 1).is_some_and(label) && !(i > 0 && label(&ws[i - 1])));
    // "Start a dev deploy, or add the label?": a deploy is what it starts; the label is one way to.
    (deploys || labels).then_some((deploys && !(labels && !starts(ws)), labels))
}

/// It speaks of starting a deploy itself, not only of the label for one.
fn starts(ws: &[String]) -> bool {
    ws.iter().any(|w| matches!(w.as_str(), "start" | "starts" | "starting" | "trigger" | "run" | "now"))
}

/// "I'd wait for the nightly", "I recommend waiting": who asks would rather not.
fn advises_waiting(ws: &[String]) -> bool {
    let ws = words(&not_waiting(&ws.join(" ")));
    let flat = format!(" {} ", ws.join(" "));
    (ws.iter().any(|w| matches!(w.as_str(), "recommend" | "recommended" | "suggest" | "advise" | "prefer" | "rather" | "better")) || [" i d ", " i'd ", " i would "].iter().any(|p| flat.contains(p)))
        && ws.iter().any(|w| matches!(w.as_str(), "wait" | "waiting" | "hold" | "nightly" | "later"))
}

/// What an option that should only deploy dev (or add the label) has beside that.
fn says_more(text: &str) -> bool {
    let t = without_no_migration(&plain(text));
    clauses(&t).iter().any(|(c, _)| {
        let ws = words(c);
        let rest: String = ws.iter().filter(|w| !is_act(w) && *w != "live").cloned().collect::<Vec<_>>().join(" ");
        does_more(c) || joins_more(&ws) || merges(&ws) || ws.iter().any(|w| NEVER.contains(&w.as_str())) || questions::reason_of(&rest, None).is_some()
    })
}

/// A question that asks to do it ("deploy dev now?", "may I start …?"), not one about deploys.
fn orders(ws: &[String]) -> bool {
    ws.iter().enumerate().any(|(i, w)| match w.as_str() {
        "start" | "run" | "trigger" | "add" | "label" if i == 0 || w != "label" => true,
        "redeploy" | "want" | "let" => true,
        // "deploy dev", "deploy it to dev": not "the deploy label", "a dev deploy".
        "deploy" => ws.get(i + 1).is_none_or(|n| n != "label") && (i == 0 || !matches!(ws[i - 1].as_str(), "a" | "the" | "dev" | "manual" | "nightly" | "next" | "one" | "that" | "this" | "to")),
        _ => false,
    })
}

/// It names something beside the deploy, the label and the merge: one more
/// thing in a list ("the new key, the dev deploy and a test file"), or
/// something else that "needs" doing.
fn names_more(clause: &str) -> bool {
    let spaced = clause.replace(',', " , ");
    let ws: Vec<&str> = spaced.split(|c: char| !(c.is_alphanumeric() || c == ',')).filter(|w| !w.is_empty()).collect();
    const FINE: &[&str] = &[
        "merge", "merging", "deploy", "deploys", "deployment", "dev", "label", "nightly", "session", "check", "checks", "test", "tests", "fix", "fixes", "change", "changes", "page", "smoke", "app", "run", "next", "session's", "manual", "live",
    ];
    let listed = ws.windows(3).any(|p| p[0] == "and" && matches!(p[1], "a" | "an" | "the" | "your") && !FINE.contains(&p[2]) && !p[2].chars().all(|c| c.is_ascii_digit()));
    let yes_to_a_list = ws.windows(3).any(|p| p[0] == "yes" && p[1] == "to" && matches!(p[2], "the" | "a" | "an"))
        && ws.iter().skip_while(|w| **w != "yes").any(|w| *w == ",");
    let needs = ws.iter().enumerate().any(|(i, w)| {
        matches!(*w, "need" | "needs")
            && !(i > 0 && ws[..i].contains(&"nothing"))
            && !ws[i + 1..].iter().take(6).any(|n| is_act(n) || is_merge(n) || matches!(*n, "yes" | "go" | "ok" | "okay" | "approval"))
    });
    listed || yes_to_a_list || needs
}

/// Something joined to the deploy or the label with "and", "then" or
/// "plus" that isn't known to be harmless: after it, only a look at what was
/// deployed (or the label, the merge, another PR's number); before it,
/// nothing. An action the lists above don't know is the user's as well.
/// (What follows "so" is what it is for.)
fn joins_more(ws: &[String]) -> bool {
    let joins = |w: &String| matches!(w.as_str(), "and" | "then" | "plus" | "also");
    let Some(act) = ws.iter().position(|w| is_act(w)) else { return false };
    // "Let the account write there and deploy dev?" (not "may I go ahead and start it").
    let asking = |w: &String| matches!(w.as_str(), "may" | "shall" | "should" | "can" | "could" | "would" | "do" | "i" | "we" | "you" | "want" | "me" | "to" | "go" | "ahead" | "please" | "ok" | "so");
    let first = ws[..act].iter().enumerate().any(|(i, w)| {
        joins(w) && matches!(ws[i + 1].as_str(), "deploy" | "redeploy" | "start" | "trigger" | "run" | "add" | "label") && !ws[..i].iter().all(asking)
    });
    let end = ws[act..].iter().position(|w| matches!(w.as_str(), "so" | "because" | "since")).map_or(ws.len(), |e| act + e);
    let after = (act..end).filter(|i| joins(&ws[*i])).any(|i| {
        let mut rest = ws[i + 1..end].iter().skip_while(|w| joins(w) || matches!(w.as_str(), "i" | "ll" | "will" | "it" | "can" | "the" | "a" | "its" | "your" | "let" | "session" | "me"));
        // ("…and let the account write there": whoever it lets, it lets them do something.)
        let lets = ws[i + 1..end].iter().take(3).any(|w| w == "let");
        let fine = rest.next().is_none_or(|w| {
            is_act(w) || is_merge(w) || is_dev(w) || AFTER.contains(&w.as_str()) || w.chars().all(|c| c.is_ascii_digit()) || matches!(w.as_str(), "watch" | "checking" | "smoke" | "no" | "pr" | "prs" | "add" | "adding" | "start" | "carries" | "ships")
        });
        lets || !fine
    });
    first || after
}

/// A clause with no `?` that hands the user something.
fn hands(clause: &str, ws: &[String], acts: Option<(bool, bool)>) -> bool {
    if questions::asks_the_user(clause) {
        return true;
    }
    let Some(first) = ws.first() else { return false };
    let asks = ["need", "needs", "waiting", "waits", "yes", "approval", "ok", "okay", "go ahead"].iter().any(|p| format!(" {} ", ws.join(" ")).contains(&format!(" {p} ")));
    let does = matches!(first.as_str(), "deploy" | "redeploy" | "start" | "add" | "label" | "run" | "trigger" | "approve" | "let");
    // "Merge #12 into dev: …": the merge is what it asks.
    (first == "merge" && merges(ws)) || (acts.is_some() && (asks || does))
}

/// The clause asks for it as it stands: not turned around ("without
/// deploying"), not something the session says it will do by itself ("then
/// I'll deploy dev"), and no other action beside it.
fn asks_plainly(clause: &str, ws: &[String]) -> bool {
    if does_more(clause) {
        return false;
    }
    // "Wait with the deploy?", but not "wait for the nightly, or deploy dev now?".
    if matches!(ws.first().map(String::as_str), Some("wait" | "hold" | "delay" | "postpone")) && !ws.iter().any(|w| w == "or") {
        return false;
    }
    let before = |i: usize, n: usize| &ws[i.saturating_sub(n)..i];
    for (i, w) in ws.iter().enumerate() {
        let act = is_act(w) && w != "deployed";
        if act && before(i, 4).iter().any(|b| matches!(b.as_str(), "not" | "don" | "dont" | "without" | "never" | "nothing" | "instead" | "isn" | "ll" | "will" | "after" | "before" | "during" | "once" | "when")) {
            return false;
        }
        if act && ws.get(i + 1).is_some_and(|n| n == "nothing") {
            return false;
        }
        if w == "then" && ws.get(i + 1).is_none_or(|n| !AFTER.contains(&n.as_str()) && !(n == "your" && merges(&ws[i..])) && !n.chars().all(|c| c.is_ascii_digit())) {
            return false;
        }
    }
    true
}

// ---- a command ----

/// What a shell command does, when it only starts a dev deploy or adds the
/// deploy label: `gh workflow run <file> --ref dev` (no inputs, no other
/// repository) and `gh pr edit <n> --add-label deploy`, with nothing beside
/// them but a look at the run. None: anything else.
pub fn command_of(command: &str) -> Option<Ask> {
    let mut ask = Ask::default();
    for seg in questions::shell_segments(&questions::without_data(command))? {
        let ws: Vec<&str> = seg.iter().map(String::as_str).skip_while(|w| *w == "rtk").collect();
        let Some(first) = ws.first() else { continue };
        match (*first, ws.get(1).copied(), ws.get(2).copied()) {
            ("gh", Some("workflow"), Some("run")) => {
                workflow_run(&ws[3..])?;
                ask.deploy = true;
            }
            ("gh", Some("pr"), Some("edit")) => {
                ask.prs.push(labels_pr(&ws[3..])?);
                ask.label = true;
            }
            // Only looks.
            ("gh", Some("run"), Some("list" | "view" | "watch")) | ("gh", Some("pr"), Some("view")) | ("sleep" | "echo", _, _) => {}
            _ => return None,
        }
    }
    (ask.deploy || ask.label).then_some(ask)
}

/// `gh workflow run`'s words: one workflow, on a dev branch named outright. Its name.
fn workflow_run(args: &[&str]) -> Option<String> {
    let (mut name, mut on_dev) = (None, false);
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--ref" | "-r" => {
                i += 1;
                on_dev = is_dev(args.get(i)?);
            }
            a if a.starts_with("--ref=") => on_dev = is_dev(a.trim_start_matches("--ref=")),
            // An input may name another stage; another repository isn't the one the tower looked at.
            a if a.starts_with('-') => return None,
            a if name.is_none() => name = Some(a.to_string()),
            _ => return None,
        }
        i += 1;
    }
    // "deploy-prod.yml" on dev is production all the same.
    name.filter(|n| on_dev && !words(&n.to_lowercase()).iter().any(|w| is_prod(w) || w == "live"))
}

/// `gh pr edit <n> --add-label deploy`, and nothing else it edits: the PR's number.
fn labels_pr(args: &[&str]) -> Option<u64> {
    let (mut number, mut labels) = (None, false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "--add-label" {
            i += 1;
            labels = args.get(i)?.eq_ignore_ascii_case("deploy");
            if !labels {
                return None;
            }
        } else if let Some(l) = a.strip_prefix("--add-label=") {
            labels = l.eq_ignore_ascii_case("deploy");
            if !labels {
                return None;
            }
        } else if a.starts_with('-') || number.is_some() {
            return None;
        } else {
            number = Some(a.trim_start_matches('#').parse::<u64>().ok()?);
        }
        i += 1;
    }
    number.filter(|_| labels)
}

/// The workflow a `gh workflow run` in `command` starts.
pub fn workflow_in(command: &str) -> Option<String> {
    questions::shell_segments(&questions::without_data(command))?.iter().find_map(|seg| {
        let ws: Vec<&str> = seg.iter().map(String::as_str).skip_while(|w| *w == "rtk").collect();
        (ws.len() > 3 && ws[..3] == ["gh", "workflow", "run"]).then(|| workflow_run(&ws[3..])).flatten()
    })
}

/// The workflow file (`text`) deploys, and not only to production: one that
/// names production and never dev is the user's, whatever branch it runs on,
/// and so is one whose input is production when none is given.
pub(crate) fn workflow_deploys(text: &str) -> bool {
    let t = text.to_lowercase();
    let ws = words(&t);
    let defaults = t.lines().any(|l| {
        let value = l.trim().strip_prefix("default:").or_else(|| l.split_once("||").map(|(_, v)| v));
        value.is_some_and(|v| words(v).iter().any(|w| is_prod(w)))
    });
    t.contains("deploy") && !defaults && (ws.iter().any(|w| is_dev(w)) || !ws.iter().any(|w| is_prod(w)))
}

fn is_prod(w: &str) -> bool {
    matches!(w, "prod" | "production" | "main" | "master" | "release")
}

// ---- a question set ----

/// What `set` asks for (`Ask`), when it is a dev deploy or the deploy label
/// and nothing more, from its words alone: before the tower's records are
/// read for it. A turn's end counts whole: each sentence of it that hands
/// the user something has to be that ask, so nothing else it asks is lost
/// behind the yes.
pub fn asked(set: &QuestionSet) -> Option<Ask> {
    match set.kind.as_str() {
        "claude-permission" => command_of(&questions::whole_command(set)?),
        "claude-ask" => {
            let [tab] = set.tabs.as_slice() else { return None };
            // Its own recommendation is to wait: not for the tower to overrule.
            let waits = tab.options.iter().any(|o| o.label.to_lowercase().contains("(recommended)") && said(&o.label, true) == Some(Said::Wait));
            (!tab.multi && !waits).then(|| ask_of(&tab.question)).flatten()
        }
        "text" => {
            let [tab] = set.tabs.as_slice() else { return None };
            let mut ask = ask_of(&tab.question)?;
            let message = if set.message.trim().is_empty() { &set.detail } else { &set.message };
            for (clause, question) in clauses(&plain(message)) {
                // (A question's number and report words are read as `ask_of` reads the question itself.)
                let ws = words(&clause);
                let acts = acts_in(&ws);
                if !(question || questions::asks_the_user(&clause)) || tab.question.to_lowercase().contains(&clause) {
                    continue;
                }
                let only_merge = acts.is_none() && merges(&ws) && !does_more(&clause);
                let heading = acts.is_none() && ws.len() <= 5 && !question;
                let same = acts.is_some() && ask_of(&format!("{clause}{}", if question { "?" } else { "" })).is_some_and(|a| !a.migration);
                if only_merge {
                    ask.merge = true;
                } else if !heading && !same {
                    return None;
                }
            }
            ask.migration |= words(&without_no_migration(&plain(message))).iter().any(|w| matches!(w.as_str(), "migration" | "migrations"));
            Some(ask)
        }
        _ => None,
    }
}

/// How the tower opens the detail of a raised card it would have said yes to.
pub const HELD: &str = "The tower would say yes to this itself, but ";

/// The tower's reading of `set`, with what its records say (`at`): its own
/// yes, or what makes it the user's after all. None: it asks for something else.
pub fn read(set: &QuestionSet, at: &Place) -> Option<Read> {
    let mut ask = asked(set)?;
    if ask.label {
        // A label on a PR into main would deploy production: its PR is known to go into dev, or it's the user's.
        let named = |n: &u64| at.prs.iter().any(|p| p.number == *n && is_dev(&p.base));
        let known = if ask.prs.is_empty() { !at.prs.is_empty() && at.prs.iter().all(|p| is_dev(&p.base)) } else { ask.prs.iter().all(named) };
        if !known && !ask.deploy {
            return None;
        }
        // Merged without its label: what gets it onto dev now is a deploy.
        let about = |p: &&Known| ask.prs.is_empty() || ask.prs.contains(&p.number);
        if !known || (set.kind != "claude-permission" && at.prs.iter().filter(about).all(|p| p.merged)) {
            (ask.deploy, ask.label) = (true, false);
        }
    }
    if set.kind == "claude-permission" && ask.deploy && !workflow_deploys(&at.workflow) {
        return None;
    }
    if ask.prs.iter().any(|n| at.prs.iter().any(|p| p.number == *n && !is_dev(&p.base))) {
        return None;
    }
    let mut with: Vec<u64> = at.prs.iter().filter(|p| p.migration).map(|p| p.number).collect();
    // (A label takes only its own PR out; a deploy takes everything waiting on dev.)
    with.extend(at.migrations.iter().filter(|_| ask.deploy));
    with.sort();
    with.dedup();
    if !with.is_empty() || ask.migration {
        let which = if with.is_empty() { String::new() } else { format!(" ({})", crate::prs::numbers(&with)) };
        return Some(Read::Held(format!("a database migration would go out with it{which}")));
    }
    if let Some(h) = &at.hold {
        return Some(Read::Held(h.why()));
    }
    let why = if ask.deploy { DEPLOY_YES } else { LABEL_YES };
    let say = reply(&ask);
    let yes = match set.kind.as_str() {
        "claude-permission" => {
            let i = set.tabs.first()?.options.iter().position(questions::plain_yes)?;
            RuleYes { label: set.tabs[0].options[i].label.clone(), choice: json!(i), why: why.into() }
        }
        "claude-ask" => {
            let tab = set.tabs.first()?;
            // Its own words when the dialog takes them; else its option that does it and says nothing more.
            if tab.allows_other {
                RuleYes { label: say.clone(), choice: json!({ "other": say }), why: why.into() }
            } else {
                let i = tab.options.iter().position(|o| {
                    let text = format!("{} {}", o.label, o.description);
                    questions::plain_yes(o) || (said(&text, true) == Some(Said::Go) && ask_of(&format!("{text}, on dev?")).is_some_and(|a| !a.merge && !a.migration))
                })?;
                RuleYes { label: tab.options[i].label.clone(), choice: json!(i), why: why.into() }
            }
        }
        _ => RuleYes { label: if ask.deploy { "Yes, deploy dev".into() } else { "Yes, add the deploy label".into() }, choice: json!({ "other": say }), why: why.into() },
    };
    Some(Read::Yes(yes))
}

/// A card a brain raises (`tower raise`), as a question set the tower can
/// read: its line, its choices, and what it is about (`detail`), whose words
/// may make it more than a dev deploy. None too when the brain's own pick is
/// to wait, or does more than deploy.
pub fn raised(session: &str, space: Option<&str>, text: &str, detail: &str, options: &[crate::decisions::Opt]) -> Option<QuestionSet> {
    let ask = ask_of(text)?;
    if let Some(pick) = options.iter().find(|o| o.pick).or(options.first())
        && (said(&pick.label, true) != Some(Said::Go) || says_more(&pick.label) || says_more(&pick.text))
    {
        return None;
    }
    // (What the tower wrote there itself isn't the brain's.)
    let detail = if detail.starts_with(HELD) { detail.split_once("\n\n").map(|(_, d)| d).unwrap_or("") } else { detail };
    // The detail explains; it may name what the line left out.
    let d = without_no_migration(&plain(detail));
    let ws = words(&d);
    if ws.iter().any(|w| NEVER.contains(&w.as_str())) || clauses(&d).iter().any(|(c, q)| *q && ask_of(&format!("{c} (dev)?")).is_none()) {
        return None;
    }
    let migration = ask.migration || ws.iter().any(|w| matches!(w.as_str(), "migration" | "migrations"));
    let question = if migration && !ask.migration { format!("{text} (with a migration)") } else { text.to_string() };
    Some(QuestionSet {
        session: session.into(),
        space: space.map(String::from),
        kind: "text".into(),
        title: text.into(),
        tabs: vec![questions::Tab { question, allows_other: true, ..Default::default() }],
        ..Default::default()
    })
}

// ---- the user's word to wait ----

/// What the user said about dev deploys.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Said {
    Wait,
    Go,
}

/// What `words` say about dev deploys. `asked`: they answer a card that asks
/// for one ("not yet" is enough). Otherwise they have to speak of deploying
/// dev, in the sentence that says wait or go: a long instruction that names a
/// dev deploy in one place and "later" in another holds nothing. The last one counts.
pub fn said(text: &str, asked: bool) -> Option<Said> {
    let t = without_no_migration(&plain(text));
    if !asked {
        return clauses(&t).into_iter().filter(|(_, question)| !question).filter_map(|(c, _)| said_of_itself(&words(&not_waiting(&c)))).next_back();
    }
    // A question back ("what does the label do?") answers nothing. "Don't wait" is no wait.
    let said: String = clauses(&t).into_iter().filter(|(_, question)| !question).map(|(c, _)| c + ". ").collect();
    // Words about production say nothing of dev.
    let prod_only = |ws: &[String]| ws.iter().any(|w| is_prod(w)) && !ws.iter().any(|w| is_dev(w));
    if prod_only(&words(&said)) {
        return None;
    }
    // Part by part: the first that decides it is the answer ("yes, deploy
    // dev now and watch it until it's live, but don't deploy prod yet" is a
    // go; "ok, wait for the nightly" isn't).
    let said = not_waiting(&said);
    let short = words(&said).len() <= 8;
    let mut yes = false;
    for part in said.split([',', '.', ':', ';']) {
        let ws = words(part);
        if prod_only(&ws) && orders_it(&ws) {
            return None;
        }
        if ws.is_empty() || prod_only(&ws) {
            continue;
        }
        if orders_it(&ws) {
            return Some(Said::Go);
        }
        if puts_off(&ws, short) {
            return Some(Said::Wait);
        }
        yes |= matches!(ws[0].as_str(), "yes" | "yep" | "ok" | "okay" | "go" | "do" | "sure" | "ja");
    }
    yes.then_some(Said::Go)
}

/// Not now: "wait for the nightly", "not yet", "no", "leave it". `short`:
/// the whole answer is a few words, so a "hold" or "until" in it is about
/// the deploy; in a longer one it says so, or opens with it.
fn puts_off(ws: &[String], short: bool) -> bool {
    let flat = format!(" {} ", ws.join(" "));
    let first = ws.iter().map(String::as_str).find(|w| !matches!(*w, "ok" | "okay" | "yes" | "but" | "and" | "then" | "please" | "so" | "just" | "let" | "s")).unwrap_or("");
    let later = [" not yet ", " not now ", " later ", " nightly ", " tonight ", " next labelled ", " next labeled "].iter().any(|p| flat.contains(p));
    let holds = ws.iter().any(|w| matches!(w.as_str(), "wait" | "hold" | "until"));
    later || refuses(ws) || matches!(first, "wait" | "hold" | "no" | "nope" | "skip" | "leave" | "don" | "dont" | "not") || (holds && (short || ws.iter().any(|w| deploying(w))))
}

/// `text` without its "don't wait for the nightly" (to the end of that part).
fn not_waiting(text: &str) -> String {
    let mut t = text.to_string();
    for p in ["don't wait", "dont wait", "do not wait", "no need to wait", "instead of waiting", "rather than waiting", "rather than wait"] {
        while let Some(i) = t.find(p) {
            let end = t[i..].find([',', '.', ';', ':', '\n']).map_or(t.len(), |e| i + e);
            t.replace_range(i..end, " ");
        }
    }
    t
}

/// "Deploy it", "please start the deploy", "and label it": the part begins with the order.
fn orders_it(ws: &[String]) -> bool {
    let start = ws.iter().find(|w| !matches!(w.as_str(), "ok" | "okay" | "yes" | "yep" | "please" | "now" | "then" | "so" | "and" | "just" | "you" | "can" | "also" | "ja" | "go" | "ahead" | "bro" | "lets" | "let" | "s" | "us"));
    match start.map(String::as_str) {
        Some("deploy" | "redeploy" | "label") => true,
        // ("Run the full test suite" is no order to deploy.)
        Some("start" | "add" | "run" | "trigger") => ws.iter().any(|w| w == "it" || deploying(w)),
        _ => false,
    }
}

fn deploying(w: &str) -> bool {
    matches!(w, "deploy" | "deploys" | "deploying" | "redeploy" | "label")
}

/// "Don't deploy", "no dev deploys", "stop deploying".
fn refuses(ws: &[String]) -> bool {
    ws.iter().enumerate().any(|(i, x)| {
        let from = i.saturating_sub(5);
        let near = &ws[from..i];
        let Some(no) = near.iter().rposition(|b| matches!(b.as_str(), "don" | "dont" | "not" | "no" | "never" | "stop" | "without")) else { return false };
        // "Stop after the dev deploy", "don't merge before the deploy": the deploy itself goes ahead. Nor is "don't deploy prod" about dev.
        let goes = near[no..].iter().any(|b| matches!(b.as_str(), "after" | "before" | "when" | "once"));
        let prod = near[no..].iter().chain(ws.get(i + 1)).any(|w| is_prod(w)) || (ws.get(i + 1).is_some_and(|w| w == "to") && ws.get(i + 2).is_some_and(|w| is_prod(w)));
        // "…, so other sessions don't deploy an older branch": why, not what.
        let so = (from + no).checked_sub(1).is_some_and(|end| ws[end.saturating_sub(3)..end].iter().any(|b| b == "so"));
        deploying(x) && !goes && !prod && !so
    })
}

/// One sentence nobody asked for: an order to deploy dev, or not to.
fn said_of_itself(ws: &[String]) -> Option<Said> {
    let has = |list: &[&str]| ws.iter().any(|w| list.contains(&w.as_str()));
    let dev = ws.iter().any(|w| is_dev(w));
    if !ws.iter().any(|w| deploying(w)) || !(dev || has(&["label"])) || (has(&["prod", "production", "release", "main"]) && !dev) {
        return None;
    }
    let flat = format!(" {} ", ws.join(" "));
    // "Wait for the dev deploy" waits for one to finish: no hold.
    if refuses(ws) || [" wait with ", " hold off ", " hold the ", " hold dev ", " hold all "].iter().any(|p| flat.contains(p)) {
        return Some(Said::Wait);
    }
    // An order or a permission, not a remark ("the dev deploy is through").
    if !orders_it(ws) {
        return None;
    }
    // "Once the checks pass": the session's to follow, it neither holds nor ends a hold.
    if has(&["once", "after", "when", "if", "until"]) {
        return None;
    }
    // "Deploy dev later": not now.
    Some(if has(&["later", "tonight", "nightly"]) { Said::Wait } else { Said::Go })
}

/// The user's word to wait with dev deploys, while it stands.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hold {
    pub at_ms: u64,
    /// Their words.
    pub words: String,
    /// The space they said it in (empty: everywhere).
    pub space: String,
    /// The repos of the deploy they said it about: another space's deploy of one waits too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// It is over by itself then ("wait for the nightly"); None: it stands until they say go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    /// Nobody's words: the file that keeps them couldn't be read (`Holds::load`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl Hold {
    pub fn new(space: Option<&str>, words: &str, repos: &[String], now: u64) -> Hold {
        let tonight = self::words(&words.to_lowercase()).iter().any(|w| matches!(w.as_str(), "nightly" | "tonight" | "today"));
        Hold { at_ms: now, words: crate::agenda::clip(words.trim(), 200), space: space.unwrap_or("").trim().to_string(), repos: repos.to_vec(), until_ms: tonight.then_some(now + DAY_MS), unread: false }
    }

    fn stands(&self, now: u64) -> bool {
        self.until_ms.is_none_or(|u| now < u)
    }

    fn covers(&self, space: Option<&str>, repos: &[String]) -> bool {
        self.space.is_empty() || space.is_some_and(|s| s.eq_ignore_ascii_case(&self.space)) || self.repos.iter().any(|r| repos.iter().any(|x| x.eq_ignore_ascii_case(r)))
    }

    /// As a card says why it is the user's.
    pub fn why(&self) -> String {
        match self.words.trim() {
            _ if self.unread => "the file with your word on dev deploys can't be read, so they wait until you say go (tower deploys go)".into(),
            "" => "you said to wait with dev deploys".into(),
            w => format!("you said to wait with dev deploys (\"{}\")", crate::agenda::clip(w, 80)),
        }
    }
}

/// The holds that stand (`deploys.json` in the state dir).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Holds {
    pub holds: Vec<Hold>,
    /// The file couldn't be read when this was loaded: what it has is looked for again before it is written over.
    #[serde(skip)]
    lost: bool,
}

pub fn path() -> PathBuf {
    crate::config::state_dir().join("deploys.json")
}

impl Holds {
    /// No file: they never said to wait. One that is there and can't be read
    /// (damaged, or a read that failed) may hold any wait: everything waits,
    /// until it reads again or they say go everywhere.
    pub fn load(path: &Path) -> Holds {
        // Said once, not at every look (every PR asks).
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let read = Holds::read(path);
        let failed = read.is_err();
        let was = SAID.swap(failed, std::sync::atomic::Ordering::Relaxed);
        read.unwrap_or_else(|e| {
            if !was {
                eprintln!("[deploys] {} can't be read ({e}): every dev deploy, and every merge into dev, waits", path.display());
            }
            Holds { holds: vec![Hold { unread: true, ..Default::default() }], lost: true }
        })
    }

    fn read(path: &Path) -> Result<Holds, String> {
        match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Holds::default()),
            Err(e) => Err(e.to_string()),
            Ok(t) => serde_json::from_str(&t).map_err(|e| e.to_string()),
        }
    }

    /// When it couldn't be read as this was loaded and can be within half a
    /// second, what the file has stays, with what was said since beside it.
    /// ("Go", said everywhere, ended that too: then it is written over.)
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if self.lost && self.holds.iter().any(|h| h.unread) {
            for wait_ms in [0, 100, 200, 200] {
                std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                let Ok(mut there) = Holds::read(path) else { continue };
                for h in self.holds.iter().filter(|h| !h.unread) {
                    there.wait(h.clone(), h.at_ms);
                }
                return there.save(path);
            }
        }
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        Ok(std::fs::rename(&tmp, path)?)
    }

    /// The hold that makes a dev deploy in `space`, of `repos`, the user's now.
    pub fn over(&self, space: Option<&str>, repos: &[String], now: u64) -> Option<&Hold> {
        self.holds.iter().rev().find(|h| h.stands(now) && h.covers(space, repos))
    }

    /// The user said to wait: it stands from now on, in place of an earlier
    /// one there that is over by then (with the repos that one was about).
    /// One that lasts longer stays beside it: "not today" doesn't end "wait
    /// until I say go".
    pub fn wait(&mut self, mut hold: Hold, now: u64) {
        let longer = |h: &Hold| hold.until_ms.is_some_and(|u| h.until_ms.is_none_or(|was| was > u));
        let there = |h: &Hold| h.space.eq_ignore_ascii_case(&hold.space);
        let (kept, over): (Vec<Hold>, Vec<Hold>) = std::mem::take(&mut self.holds).into_iter().filter(|h| h.stands(now)).partition(|h| !there(h) || longer(h));
        for r in over.into_iter().flat_map(|h| h.repos) {
            if !hold.repos.iter().any(|x| x.eq_ignore_ascii_case(&r)) {
                hold.repos.push(r);
            }
        }
        self.holds = kept;
        self.holds.push(hold);
    }

    /// The user said go in `space`: what held it (or its repos) is over.
    /// Said outside a space (None): every hold is. One they set everywhere
    /// isn't lifted by a yes in one space. How many.
    pub fn go(&mut self, space: Option<&str>, repos: &[String], now: u64) -> usize {
        let before = self.holds.len();
        self.holds.retain(|h| h.stands(now) && space.is_some() && (h.space.is_empty() || !h.covers(space, repos)));
        before - self.holds.len()
    }

    pub fn view(&self, now: u64) -> Value {
        json!({ "dev_deploys": "the tower starts them and adds the deploy label itself", "on_hold": self.holds.iter().filter(|h| h.stands(now)).collect::<Vec<_>>() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::questions::{Opt, Tab};

    fn dev(number: u64) -> Known {
        Known { number, base: "dev".into(), migration: false, merged: false }
    }

    fn yes(set: &QuestionSet, at: &Place) -> Option<String> {
        match read(set, at)? {
            Read::Yes(y) => Some(y.choice["other"].as_str().map(String::from).unwrap_or_else(|| y.choice.to_string())),
            Read::Held(_) => None,
        }
    }

    /// A file that can't be read counts as a wait everywhere: a yes in one
    /// space doesn't end it, "go" everywhere does, and a word said meanwhile is kept beside it.
    #[test]
    fn a_wait_that_cant_be_read_stands_everywhere() {
        let dir = std::env::temp_dir().join(format!("tower-holds-unread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deploys.json");
        assert_eq!(Holds::load(&path), Holds::default(), "no file: nothing was said");
        for damaged in [&b""[..], b"{ \"holds\": [ {", b"null", &[0xff, 0xfe]] {
            std::fs::write(&path, damaged).unwrap();
            let mut h = Holds::load(&path);
            let why = h.over(Some("shop"), &["o/app".into()], 5).expect("it waits").why();
            assert!(why.contains("can't be read") && why.contains("tower deploys go") && !why.contains("you said to wait"), "{why}");
            assert!(h.over(None, &[], u64::MAX).is_some());
            assert_eq!(h.go(Some("shop"), &["o/app".into()], 5), 0);
            h.wait(Hold::new(Some("shop"), "not before the demo", &[], 5), 5);
            h.save(&path).unwrap();
            let mut h = Holds::load(&path);
            assert_eq!((h.holds.len(), h.over(Some("web"), &[], 6).map(|h| h.unread)), (2, Some(true)), "kept as it was: {h:?}");
            assert_eq!((h.go(None, &[], 6), h.over(Some("shop"), &[], 6)), (2, None));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The file couldn't be read for a moment, and the user said something just then.
    #[test]
    fn a_moment_that_cant_be_read_loses_no_word() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tower-holds-moment-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deploys.json");
        let may = |mode: u32| std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        let mut h = Holds::default();
        h.wait(Hold::new(Some("shop"), "not before the demo", &[], 1), 1);
        h.save(&path).unwrap();
        may(0o000);
        let mut h = Holds::load(&path);
        assert!(h.over(Some("docs"), &[], 2).is_some(), "everything waits meanwhile");
        h.wait(Hold::new(Some("web"), "until I say go", &[], 2), 2);
        // Still not readable as it is written, and a moment later it is.
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(60));
                may(0o600);
            });
            h.save(&path).unwrap();
        });
        let h = Holds::load(&path);
        let words = |space: &str| h.over(Some(space), &[], 3).map(|h| h.words.clone());
        assert_eq!((words("shop"), words("web"), words("docs")), (Some("not before the demo".into()), Some("until I say go".into()), None));
        // "Go", everywhere, ends what couldn't be read too.
        may(0o000);
        let mut h = Holds::load(&path);
        assert_eq!(h.go(None, &[], 4), 1);
        may(0o600);
        h.save(&path).unwrap();
        assert!(Holds::load(&path).over(Some("shop"), &[], 5).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A later wait takes the place of what it outlasts, and stands beside what outlasts it.
    #[test]
    fn a_later_wait_never_shortens_an_earlier_one() {
        let (hour, repos) = (60 * 60_000, |r: &[&str]| r.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        let mut h = Holds::default();
        h.wait(Hold::new(Some("shop"), "not today", &repos(&["o/app"]), 0), 0);
        h.wait(Hold::new(Some("Shop"), "wait until I say go", &repos(&["o/api"]), hour), hour);
        assert_eq!(h.holds.len(), 1, "it outlasts the first");
        assert!(h.over(None, &repos(&["o/app"]), hour).is_some() && h.over(None, &repos(&["o/api"]), hour).is_some(), "what the first was about waits too: {h:?}");
        h.wait(Hold::new(Some("shop"), "not today", &[], 2 * hour), 2 * hour);
        assert_eq!(h.over(Some("shop"), &[], 3 * hour).unwrap().words, "not today", "the latest words are said");
        assert_eq!(h.over(Some("shop"), &[], 9 * DAY_MS).unwrap().words, "wait until I say go");
        assert_eq!(h.go(Some("shop"), &[], 9 * DAY_MS), 2, "go ends both");
        assert!(h.over(Some("shop"), &[], 9 * DAY_MS).is_none());
    }

    /// The ways sessions and brains ask for it (invented, as everything here).
    #[test]
    fn a_dev_deploy_or_the_deploy_label_is_read_as_one() {
        for t in [
            "Start the dev deploy now?",
            "May I go ahead and start the dev deploy?",
            "Start the dev deploy now and watch it until it's up?",
            "Deploy dev now so the oven timer (#12) shows up there?",
            "#12 landed this morning and leaves with the nightly; deploy dev now, or wait?",
            "PR #12 sits on dev undeployed: run the dev deploy now, or let the nightly take it?",
            "Start a dev deploy now, so #12 (the cake page) and #14 show up on dev and #14's dev check can begin?",
            "Start the dev deploy with #12, #14 and #15, then check each cake on dev?",
            "May the kitchen session start the dev deploy of #12?",
            "I'm leaving it alone, since a dev deploy needs your go-ahead or the nightly.",
            "Waiting on you: your yes to deploy dev.",
            "Start a dev deploy now? Only #12 and #14 are in it, and no migration.",
            "Deploy the oven service to dev now, so the bakers can try it this afternoon?",
            "#12 is on dev, not deployed: wait for the evening's dev deploy, or deploy dev now?",
            "Deploy dev now (only the oven timer is in it), or leave it to the nightly?",
            "Do you want a dev deploy for this week's cakes?",
            "Shall I start that dev deploy now, rather than waiting for the night run?",
            "Deploy dev so the timer shows up and the session can try its smoke test there?",
        ] {
            let a = ask_of(t).unwrap_or_else(|| panic!("not read as a dev deploy: {t}"));
            assert!(a.deploy && !a.migration, "{t}: {a:?}");
        }
        for t in [
            "PR #12 into dev needs your deploy label first; merging it is also yours.",
            "PR #12 (the oven timer, into dev) needs the deploy label from you, next to its merge; the browser tests are off until the test budget is back.",
            "The timer PR needs your merge and the deploy label.",
            "Add the deploy label to #12 so the bakers see it on dev?",
            "The PR needs your deploy label to get onto dev, and the merge is yours too.",
            "PR #12 needs the deploy label from you for dev, then your merge.",
        ] {
            let a = ask_of(t).unwrap_or_else(|| panic!("not read as the label: {t}"));
            assert!(a.label && !a.deploy, "{t}: {a:?}");
        }
    }

    #[test]
    fn anything_more_stays_the_users() {
        for t in [
            // Production and releases.
            "Deploy prod from main now?",
            "Deploy dev, and release it after that?",
            "Neither dev nor prod has the timer, and each deploy wants your yes.",
            "Deploy the backend now?",
            "The dev deploy, the release and the production deploy each need your yes.",
            // Another action, or a second question.
            "Start the dev deploy of #12 now, then move dev's orders to the new printer?",
            "Start the dev deploy now and let the deploy account write to the bucket?",
            "Deploy dev and delete the old test rows?",
            "Start a dev deploy now, so #12 (the $5 cake) shows up on dev?",
            "Dev keeps last week's spending caps without #12. Deploy dev now?",
            "Deploy dev, then run the import?",
            "Deploy dev now and hand the keys to the new baker?",
            "Let the new baker order flour and deploy dev?",
            "Deploy dev now? I'd wait for the nightly.",
            "Deploy dev and update the help page?",
            "Deploy dev now? And which colour should the button have?",
            "Merge #12 and deploy dev?",
            // Money and secrets.
            "Start the dev deploy, then order a test cake there (about $2)?",
            "Deploy dev now with logging on (a few cents a month)?",
            "Deploy dev with the new API token?",
            "The trial needs your yes to a fresh key, the dev deploy and a sample menu.",
            "#12 landed without its deploy label, and someone has to put its ticket on the board.",
            "#12 waits for your merge and the deploy label. First pick one of its two opening times.",
            "#14 sits on top of #12, so merging it takes #12 along. #14 also needs your deploy label.",
            "Deploy dev now? The check in the app is still yours.",
            "Merge PR #12 into dev: it repairs the timer. Deploying it takes its own yes.",
            // It is no ask for one.
            "Have a quick look at dev when the deployment is through?",
            "Should the handbook explain dev deploys and the deploy label?",
            "Open the timer PR into dev, without deploying?",
            "Is the ticket to be deployed, or finished?",
            "After your merge I'll deploy dev and try the cake page.",
            "Once dev has deployed your merge, I'll order one test cake.",
            "The timer PR is yours to merge into dev.",
            "Wait with the dev deploy?",
            "After tonight's deploy, look at the dev page with me?",
            // One that went wrong is news.
            "The dev deploy failed: start it again?",
            "Last night's dev deploy was cancelled half way. Re-run that dev deploy?",
        ] {
            assert_eq!(ask_of(t), None, "{t}");
        }
        // One with a migration is read, and held for the user.
        assert!(ask_of("Start a dev deploy now (3 merged PRs, with two migrations)?").unwrap().migration);
        assert!(!ask_of("Start a dev deploy now? No migration.").unwrap().migration);
    }

    #[test]
    fn only_a_plain_dev_command_is_taken() {
        let label = command_of("gh pr edit 12 --add-label deploy").unwrap();
        assert!(label.label && label.prs == [12]);
        assert!(command_of("gh workflow run ship.yml --ref dev && gh run list --workflow ship.yml").unwrap().deploy);
        assert!(command_of("rtk gh workflow run ship.yml -r dev").unwrap().deploy);
        assert_eq!(workflow_in("gh workflow run ship.yml --ref dev").as_deref(), Some("ship.yml"));
        for c in [
            "gh workflow run ship.yml",
            "gh workflow run ship.yml --ref main",
            "gh workflow run ship.yml --ref dev -f stage=prod",
            "gh workflow run ship.yml --ref dev -R acme/other",
            "gh workflow run ship.yml --ref dev && gh workflow run ship.yml --ref main",
            "gh pr edit 12 --add-label hotfix",
            "gh pr edit 12 --add-label deploy --base main",
            "gh pr edit --add-label deploy",
            "gh pr edit 12 --add-label deploy && gh pr merge 12",
            "cd ../other && gh workflow run ship.yml --ref dev",
            "npm run deploy",
        ] {
            assert_eq!(command_of(c), None, "{c}");
        }
    }

    #[test]
    fn the_answer_is_the_towers_own_words_and_the_records_can_hold_it() {
        let set = questions::wait_set("t9", "api", "The timer works.\n\nPR #12 needs your deploy label to get onto dev, and the merge is yours too.", "PR #12 needs your deploy label to get onto dev, and the merge is yours too.", "");
        let at = Place { prs: vec![dev(12)], ..Default::default() };
        let say = yes(&set, &at).unwrap();
        assert!(say.starts_with("Yes: add the deploy label to #12 yourself. Don't merge") && say.contains("migration"), "{say}");
        // A PR the tower doesn't know, or one into main (its label would deploy production): the user's.
        assert_eq!(read(&set, &Place::default()), None);
        assert_eq!(read(&set, &Place { prs: vec![Known { base: "main".into(), ..dev(12) }], ..Default::default() }), None);
        // It carries a migration: held, and said so.
        assert_eq!(read(&set, &Place { prs: vec![Known { migration: true, ..dev(12) }], ..Default::default() }), Some(Read::Held("a database migration would go out with it (#12)".into())));

        let ask = questions::text_set("t9", "api", "Both timers are on dev.\n\nStart the dev deploy now, or leave it to the nightly?", "");
        assert!(yes(&ask, &Place::default()).unwrap().starts_with("Yes: start the dev deploy now. Dev only: nothing to production, no merge."));
        // Another PR merged into dev carries one: a deploy takes it out too.
        assert_eq!(read(&ask, &Place { migrations: vec![15], ..Default::default() }), Some(Read::Held("a database migration would go out with it (#15)".into())));
        // Merged without its label: a deploy is what gets it onto dev.
        let late = questions::text_set("t9", "api", "#12 landed without it.\n\nAdd the deploy label to #12?", "");
        assert!(yes(&late, &Place { prs: vec![Known { merged: true, ..dev(12) }], ..Default::default() }).unwrap().starts_with("Yes: start the dev deploy now. Dev only"));
        // The user said to wait.
        let hold = Hold::new(Some("Shop"), "not until the three PRs are in", &[], 1);
        assert_eq!(read(&ask, &Place { hold: Some(hold), ..Default::default() }), Some(Read::Held("you said to wait with dev deploys (\"not until the three PRs are in\")".into())));
    }

    #[test]
    fn the_records_say_where_a_pr_goes_and_which_migrations_wait_to_go_out() {
        let pr = |repo: &str, n: u64, base: &str, state: &str, session: &str, flag: bool, merged_ms: Option<u64>| Pr {
            repo: repo.into(),
            number: n,
            base: base.into(),
            state: state.into(),
            session: session.into(),
            space: Some("Shop".into()),
            merged_ms,
            score: Some(crate::prscore::Score { flags: if flag { vec!["migration".into()] } else { vec![] }, ..Default::default() }),
            ..Default::default()
        };
        let now = 10 * DAY_MS;
        let all = vec![
            pr("acme/api", 12, "dev", "open", "t9", false, None),
            pr("acme/web", 12, "main", "open", "t4", false, None),
            pr("acme/api", 14, "dev", "merged", "t4", true, Some(now - 1000)),
            pr("acme/api", 11, "dev", "merged", "t4", true, Some(now - 2 * DAY_MS)),
            pr("acme/docs", 3, "dev", "merged", "t4", true, Some(now - 1000)),
        ];
        let at = Place::of(&[12], "t9", Some("Shop"), Some("acme/api"), &all, &Value::Null, now);
        assert_eq!((at.prs.clone(), at.repos.clone()), (vec![dev(12)], vec!["acme/api".to_string()]));
        assert_eq!(at.migrations, [14], "the older one went out with a nightly, the docs' isn't this repo's");
        // #12 of the repo the session works in, not another's.
        assert_eq!(Place::of(&[12], "t4", Some("Shop"), Some("acme/web"), &all, &Value::Null, now).prs[0].base, "main");
        // No PR named: the session's own open ones. A number nobody here knows: none.
        assert_eq!(Place::of(&[], "t9", Some("Shop"), None, &all, &Value::Null, now).prs, [dev(12)]);
        assert!(Place::of(&[99], "t9", Some("Shop"), None, &all, &Value::Null, now).prs.is_empty());
        // Where GitHub says what was deployed, that counts, whatever the day.
        let track = |stage: &str| json!({ "Shop": { "repos": [{ "repo": "acme/api", "deployed": { "sha": "x" }, "changes": [{ "number": 14, "stage": stage }, { "number": 11, "stage": "merged" }] }] } });
        assert_eq!(Place::of(&[], "t9", Some("Shop"), Some("acme/api"), &all, &track("deployed"), now).migrations, [11]);
        assert_eq!(Place::of(&[], "t9", Some("Shop"), Some("acme/api"), &all, &track("merged"), now).migrations, [14, 11]);
    }

    #[test]
    fn a_remotes_repository() {
        for u in ["git@github.com:acme/shop.git", "https://github.com/acme/shop", "ssh://git@github.com/acme/shop.git"] {
            assert_eq!(repo_of(u).as_deref(), Some("acme/shop"), "{u}");
        }
        assert_eq!(repo_of("https://example.com/acme/shop"), None);
    }

    /// Nothing a turn asks is lost behind the yes.
    #[test]
    fn a_turn_that_asks_something_else_too_stays_the_users() {
        let two = "Two things need you.\n\nShould the old export stay?\n\nAnd may I start the dev deploy now?";
        assert_eq!(asked(&questions::text_set("t9", "api", two, "")), None);
        let wait = "Before that, please check the new page by hand.\n\nA dev deploy needs your yes.";
        assert_eq!(asked(&questions::wait_set("t9", "api", wait, "A dev deploy needs your yes.", "")), None);
        let one = "The tests pass, and the page is ready. I looked at it on both sizes.\n\nMay I start the dev deploy now?";
        assert!(asked(&questions::text_set("t9", "api", one, "")).is_some());
        // Two questions in one set.
        let mut set = questions::text_set("t9", "api", one, "");
        set.tabs.push(Tab { question: "Which colour?".into(), ..Default::default() });
        assert_eq!(asked(&set), None);
    }

    #[test]
    fn a_dialog_gets_the_words_or_the_option_that_only_deploys_dev() {
        let o = |l: &str| Opt { label: l.into(), ..Default::default() };
        let mut set = QuestionSet {
            kind: "claude-ask".into(),
            tabs: vec![Tab { question: "Deploy dev now, or leave it to the nightly?".into(), options: vec![o("Leave it to the nightly"), o("Deploy dev now")], allows_other: true, ..Default::default() }],
            ..Default::default()
        };
        assert!(yes(&set, &Place::default()).unwrap().starts_with("Yes: start the dev deploy"));
        set.tabs[0].allows_other = false;
        assert_eq!(yes(&set, &Place::default()).as_deref(), Some("1"));
        set.tabs[0].options = vec![o("Leave it to the nightly"), o("Deploy dev and merge the rest")];
        assert_eq!(read(&set, &Place::default()), None);

        let prompt = |c: &str| QuestionSet {
            kind: "claude-permission".into(),
            command: c.into(),
            tabs: vec![Tab { question: "Do you want to proceed?".into(), options: vec![o("Yes"), o("Yes, and don't ask again for gh"), o("No")], ..Default::default() }],
            ..Default::default()
        };
        let run = prompt("gh workflow run ship.yml --ref dev");
        assert_eq!(yes(&run, &Place { workflow: "name: Deploy\non: workflow_dispatch".into(), ..Default::default() }).as_deref(), Some("0"));
        assert_eq!(read(&run, &Place { workflow: "name: Nightly report".into(), ..Default::default() }), None, "a workflow that deploys nothing");
        assert_eq!(read(&run, &Place::default()), None, "one it couldn't read");
        // Run with no inputs, it would go to production: the user's.
        let with = |stage: &str| format!("name: Deploy\non:\n  workflow_dispatch:\n    inputs:\n      stage:\n        default: {stage}\n        options: [dev, production]\n");
        assert_eq!(yes(&run, &Place { workflow: with("dev"), ..Default::default() }).as_deref(), Some("0"));
        assert_eq!(read(&run, &Place { workflow: with("production"), ..Default::default() }), None);
        assert_eq!(read(&run, &Place { workflow: "name: Deploy dev\nenv:\n  STAGE: ${{ inputs.stage || 'prod' }}".into(), ..Default::default() }), None);
        assert_eq!(yes(&prompt("gh pr edit 12 --add-label deploy"), &Place { prs: vec![dev(12)], ..Default::default() }).as_deref(), Some("0"));
        assert_eq!(read(&prompt("gh pr edit 12 --add-label deploy"), &Place::default()), None);
    }

    #[test]
    fn a_raised_card_reads_like_a_question_and_its_detail_can_make_it_more() {
        let place = || Place { prs: vec![dev(12)], ..Default::default() };
        let one = |text: &str, detail: &str| raised("t9", Some("Shop"), text, detail, &[]).and_then(|s| yes(&s, &Place { prs: vec![dev(12)], ..Default::default() }));
        assert!(one("PR #12 into dev needs your deploy label", "").is_some());
        assert!(one("Deploy dev now so #12 is live there?", "The tests pass. It ships #12 only.").is_some());
        assert!(one("Deploy dev now so #12 is live there?", "Production gets it with the release after this one.").is_none());
        assert!(one("Deploy dev now so #12 is live there?", "It adds a migration with two columns.").is_none());
        assert!(one("Deploy prod now?", "").is_none());
        // The brain's own choices: its pick is to wait, or does more.
        let opt = |label: &str, pick: bool, text: &str| crate::decisions::Opt { label: label.into(), pick, text: text.into(), ..Default::default() };
        let with = |options: &[crate::decisions::Opt]| raised("t9", Some("Shop"), "Deploy dev now, or with the nightly?", "", options).and_then(|s| yes(&s, &place()));
        assert!(with(&[opt("Deploy dev now", true, ""), opt("Leave it to the nightly", false, "")]).is_some());
        assert!(with(&[opt("Deploy dev now", false, ""), opt("Leave it to the nightly", true, "")]).is_none());
        assert!(with(&[opt("Leave it to the nightly", false, ""), opt("Deploy dev now", false, "")]).is_none(), "its pick comes first");
        assert!(with(&[opt("Deploy dev now", true, "Deploy dev, then delete the old test rows."), opt("Wait", false, "")]).is_none());
        assert!(with(&[opt("Deploy dev now", true, "Deploy dev with the workflow."), opt("Wait", false, "")]).is_some());
        // The tower's own words on top of a card it held back aren't the brain's.
        assert!(one("Deploy dev now so #12 is live there?", &format!("{HELD}a database migration would go out with it (#14).\n\nThe tests pass.")).is_some());
        // A dialog that recommends waiting isn't overruled.
        let ask = |second: &str| QuestionSet {
            kind: "claude-ask".into(),
            tabs: vec![questions::Tab { question: "Deploy dev now?".into(), options: ["Deploy dev now", second].iter().map(|l| questions::Opt { label: (*l).into(), ..Default::default() }).collect(), allows_other: true, ..Default::default() }],
            ..Default::default()
        };
        assert!(yes(&ask("Leave it to the nightly"), &place()).is_some());
        assert!(yes(&ask("Leave it to the nightly (Recommended)"), &place()).is_none());
    }

    #[test]
    fn the_users_word_to_wait_stands_until_they_say_go() {
        for (t, want) in [
            ("Leave it to the nightly", Some(Said::Wait)),
            ("not yet", Some(Said::Wait)),
            ("don't add the deploy label", Some(Said::Wait)),
            ("No, leave it", Some(Said::Wait)),
            ("Deploy dev now", Some(Said::Go)),
            ("label it, thanks", Some(Said::Go)),
            ("yes", Some(Said::Go)),
            ("what does it change?", None),
            ("which PRs would this deploy?", None),
            ("what does the label do?", None),
            ("the deploy label", None),
            ("It's in, deploy dev now", Some(Said::Go)),
            ("lets deploy it", Some(Said::Go)),
            ("Deploy dev now, don't wait for the nightly", Some(Said::Go)),
            ("Don't wait for the nightly, hold it until Monday", Some(Said::Wait)),
            ("Go ahead and start the dev deploy so the cake page shows, then stay on it until it's up", Some(Said::Go)),
            ("Yes, deploy dev now. Write when it's up, and don't deploy prod with it.", Some(Said::Go)),
            ("Deploy dev now: start it, wait until it ends, then order a test cake", Some(Said::Go)),
            ("Run every oven test first", None),
            ("Take the merge, then deploy dev and order a cake there", Some(Said::Go)),
            ("Ok, wait for tonight's run", Some(Said::Wait)),
            ("Yes, but hold it until the import is done", Some(Said::Wait)),
            ("Do not deploy today: the nightly can take it", Some(Said::Wait)),
            ("Merge it without the deploy label", Some(Said::Wait)),
            ("Yes, deploy prod today", None),
            ("Yes, deploy prod today. Try the same cake as on dev.", None),
            ("Deploy it, then see it live", Some(Said::Go)),
            ("The next labelled merge can take it along", Some(Said::Wait)),
        ] {
            assert_eq!(said(t, true), want, "{t}");
        }
        for (t, want) in [
            ("Deploy the timer to dev now. Stop after that dev deploy and ask me ahead of a prod deploy.", Some(Said::Go)),
            ("Start the dev deploy with both cakes now instead of waiting for tonight.", Some(Said::Go)),
            ("Deploy dev now. Put a note in the chat, so the kitchen sessions don't deploy over it.", Some(Said::Go)),
            ("Yes, deploy dev now, but don't deploy prod yet.", Some(Said::Go)),
            ("Leave dev as it is and don't bake or deploy anything this week.", Some(Said::Wait)),
            ("Merge it into dev, don't add the deploy label", Some(Said::Wait)),
            ("It's merged, so don't deploy dev yet", Some(Said::Wait)),
            ("don't deploy dev until I've merged the last three", Some(Said::Wait)),
            ("deploy dev now", Some(Said::Go)),
            ("you can deploy dev again", Some(Said::Go)),
            ("ok, deploy dev now", Some(Said::Go)),
            ("Fix the date first. Then please hold off with dev deploys.", Some(Said::Wait)),
            ("Deploy dev tonight", Some(Said::Wait)),
            ("the dev deploy is through", None),
            ("wait for the dev deploy, then look at the page", None),
            ("Build the filter and put it on dev with the deploy label. I'll look at it later, not now.", None),
            ("should we deploy dev later?", None),
            ("Deploy dev once the checks pass", None),
            ("don't deploy prod yet", None),
            ("make the button blue", None),
        ] {
            assert_eq!(said(t, false), want, "{t}");
        }
        let (repo, other) = (vec!["acme/shop".to_string()], vec!["acme/docs".to_string()]);
        let mut h = Holds::default();
        h.wait(Hold::new(Some("Shop"), "not until the last three are in", &repo, 1_000), 1_000);
        assert!(h.over(Some("shop"), &[], 10 * DAY_MS).is_some(), "it stands until a go");
        assert!(h.over(Some("Docs"), &repo, 2_000).is_some(), "another space's deploy of the same repo");
        assert!(h.over(Some("Docs"), &other, 2_000).is_none());
        assert_eq!(h.go(Some("Shop"), &repo, 3_000), 1);
        assert!(h.over(Some("Shop"), &repo, 3_000).is_none());
        // "Leave it to the nightly" is over once the night is.
        h.wait(Hold::new(Some("Shop"), "wait for the nightly", &repo, 1_000), 1_000);
        assert!(h.over(Some("Shop"), &repo, DAY_MS).is_some());
        assert!(h.over(Some("Shop"), &repo, DAY_MS + 1_001).is_none());
        // Said outside a space: everywhere, until a go said anywhere outside one.
        h.wait(Hold::new(None, "no dev deploys please", &[], 5_000), 5_000);
        assert!(h.over(Some("Docs"), &other, 6_000).is_some());
        assert_eq!(h.go(Some("Docs"), &other, 6_500), 0, "a yes in one space doesn't lift it");
        assert_eq!(h.go(None, &[], 7_000), 2);
    }

    /// `HERDER_TOWER_REPLAY_DEPLOYS=<a JSON list of texts>`: which of them
    /// the tower would read as a dev deploy (nothing without it).
    #[test]
    fn replay_the_cards_of_this_mac() {
        let Ok(p) = std::env::var("HERDER_TOWER_REPLAY_DEPLOYS") else { return };
        let texts: Vec<String> = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        for (i, t) in texts.iter().enumerate() {
            println!("REPLAY {i} {}", ask_of(t).map(|a| format!("deploy={} label={} merge={} migration={}", a.deploy, a.label, a.merge, a.migration)).unwrap_or_else(|| "-".into()));
        }
    }
}
