//! Pull requests the tower's sessions open, as chips in the chat.
//!
//! - **Found** at a session's turn end: a `github.com/<owner>/<repo>/pull/<n>`
//!   link in what it said, or in what its turn printed (`gh pr create`
//!   prints the link, and so does a call to GitHub's API that opens one:
//!   `gh api …/pulls -f head=…`, `curl -X POST …/pulls`). Tied to the
//!   session that opened it and its space: the one whose transcript opened
//!   it, else the one working on its branch in its repo, else the one that
//!   pushed its branch there (`opener`), never one that only mentions it (a
//!   session telling another about a PR, an orchestrator reporting on
//!   others' PRs). A PR mentioned that no session here opened is no chip
//!   (unless the session that mentions it can't be read: a remote one).
//!   Only a PR that is open when first looked at becomes a chip.
//! - **Swept** every minute too (`daemon::owners::Sweep`): a PR a session in
//!   a space opened that no turn's end showed (opened mid-turn, its link
//!   never printed, or opened from a branch it pushed some other way: a web
//!   page) is found as its session's; its turn's end is on it.
//! - **Tracked** by hand (`tower pr track <pr> --session <address>`,
//!   `Prs::track`): as that session's, waiting for the user's merge.
//! - **Polled** with `gh pr view --json …` while open (every 30 s while
//!   checks run or while it waits for the user's merge, 90 s otherwise, 15
//!   min once it's days old), again at once when the queue is looked at
//!   (`look_now`), and once more after it closes. Kept in `prs.json` beside `state.json` (the orb watches
//!   that folder), across restarts.
//! - **In the chat**: one history entry (`kind` `pr`, `id` the PR's key) when
//!   it's found; the chip shows the PR as it is now, so it changes in place
//!   (checks finish, merged, closed). "Waiting for you" when the session
//!   that made it finished its turn on it, or asked the user to merge.
//! - **Merged** by the user only: from the Mac panel, or a paired phone with
//!   a confirm token (`/v1/prs/…/confirm`, then `…/merge`). Never by the
//!   brain: no `tower` command and no socket request merges. `merge` uses the
//!   repo's default method, pinned to the head commit that was confirmed,
//!   never `--admin`. Failing checks or conflicts disable it (`gate`);
//!   failing checks the user knows to be unrelated can be overridden by a
//!   second, explicit confirmation.
//! - **Afterwards** the daemon checks with GitHub that it is merged, updates
//!   the chip, queues the session "The user merged PR #N …" and tells the
//!   brain (`Prs::merged`, through the daemon's wiring).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A PR's checks, rolled up: the latest run of each check.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checks {
    /// `pending`, `passing`, `failing`, or `none` (no checks ran: there are
    /// none, or every one was skipped or neutral, which says nothing of it).
    pub state: String,
    /// The checks that failed, by name.
    pub failing: Vec<String>,
    /// The checks still running, by name.
    pub pending: Vec<String>,
    /// Finished without failing, the `skipped` ones too.
    pub passed: usize,
    pub total: usize,
    /// Those of `passed` that were skipped or neutral.
    #[serde(skip_serializing_if = "none_skipped")]
    pub skipped: usize,
    /// Checks of workflows the repo has switched off (`gh workflow disable`):
    /// not counted, whatever their last run says (by name).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
}

/// The checks a PR's head commit has had, by name, so that one gone from
/// GitHub's list is missed: those left may all have passed without it. It
/// waits for it to come back (a workflow run again makes its later jobs'
/// checks as it reaches them); a quarter of an hour with nothing running and
/// without it, and the merge is the user's (`Prs::checks_waited`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Had {
    pub sha: String,
    pub names: Vec<String>,
    /// Those not there now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// Since when one is gone and no other is running (unix ms; 0: not so).
    #[serde(skip_serializing_if = "is_zero")]
    pub since_ms: u64,
    /// It was waited for long enough.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub late: bool,
}

/// How long a check that is gone is waited for.
pub const GONE_MS: u64 = 15 * 60_000;

impl Had {
    /// As of a look at GitHub: `there`, the checks of `sha` it lists now.
    fn after(was: Option<Had>, sha: &str, there: Vec<String>, checks: &Checks, now: u64) -> Had {
        let was = was.filter(|h| h.sha == sha).unwrap_or_default();
        // A workflow switched off since is no check of the PR any more.
        let off = |n: &str| checks.off.iter().any(|w| n == w || n.strip_prefix(w.as_str()).is_some_and(|r| r.starts_with(" / ")));
        let gone: Vec<String> = was.names.iter().filter(|n| !there.contains(n) && !off(n)).cloned().collect();
        let since_ms = match () {
            _ if gone.is_empty() || !checks.pending.is_empty() => 0,
            _ if was.since_ms > 0 => was.since_ms,
            _ => now,
        };
        let names = there.into_iter().chain(gone.iter().cloned()).collect();
        Had { sha: sha.to_string(), names, gone, since_ms, late: was.late && since_ms > 0 }
    }

    fn due(&self, now: u64) -> bool {
        !self.late && self.since_ms > 0 && now.saturating_sub(self.since_ms) >= GONE_MS
    }
}

/// The names of the checks in a rollup, each once, but those of the workflows in `off`.
fn check_names(v: &Value, off: &[String]) -> Vec<String> {
    let mut names: Vec<String> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| !c["workflowName"].as_str().is_some_and(|w| off.iter().any(|o| o.eq_ignore_ascii_case(w))))
        .map(check_name)
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// How a check of a rollup is named: a status by its context, a run by its workflow and its own name.
fn check_name(c: &Value) -> String {
    if c["__typename"] == "StatusContext" || c.get("context").is_some() {
        return c["context"].as_str().unwrap_or("").to_string();
    }
    match (c["workflowName"].as_str().filter(|w| !w.is_empty()), c["name"].as_str().unwrap_or("")) {
        (Some(w), n) if w != n => format!("{w} / {n}"),
        (_, n) => n.to_string(),
    }
}

/// The `gh` the tower asks about a repo's workflows (the real tower's: set by `Prs::at`).
static GH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// What each repo's switched-off workflows are, and when that was read.
static DISABLED: Mutex<BTreeMap<String, (u64, Vec<String>)>> = Mutex::new(BTreeMap::new());

/// How long what a repo's workflows are is believed.
const WORKFLOWS_MS: u64 = 5 * 60_000;

/// The workflows `repo` has switched off (`gh api repos/<repo>/actions/workflows`:
/// state `disabled_manually`, `disabled_inactivity`), by name, read again every
/// few minutes. Their runs are no check of its PRs. None known: none. (Tests
/// never ask GitHub: they say what they need with `set_disabled_workflows`.)
pub fn disabled_workflows(repo: &str) -> Vec<String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return vec![];
    }
    let now = crate::history::now_ms();
    if let Some((at, names)) = DISABLED.lock().unwrap_or_else(|e| e.into_inner()).get(repo)
        && (cfg!(test) || now.saturating_sub(*at) < WORKFLOWS_MS)
    {
        return names.clone();
    }
    let Some(gh) = GH.get().filter(|_| !cfg!(test)) else { return vec![] };
    let names: Vec<String> = std::process::Command::new(gh)
        .args(["api", &format!("repos/{repo}/actions/workflows?per_page=100")])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .map(|v| {
            v["workflows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|w| w["state"].as_str().is_some_and(|s| s.starts_with("disabled")))
                .filter_map(|w| w["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    DISABLED.lock().unwrap_or_else(|e| e.into_inner()).insert(repo.to_string(), (now, names.clone()));
    names
}

#[cfg(test)]
pub fn set_disabled_workflows(repo: &str, names: &[&str]) {
    DISABLED.lock().unwrap_or_else(|e| e.into_inner()).insert(repo.to_string(), (0, names.iter().map(|n| n.to_string()).collect()));
}

/// A PR into dev that no plan predicted and nothing makes the user's, its
/// session asked nothing yet, with none of its own checks reported: what
/// auto-merge waits for. (One that is theirs anyway isn't asked about.)
fn unvalidated(pr: &Pr) -> bool {
    pr.open()
        && !pr.asked_validation
        && crate::prscore::is_dev(&pr.base)
        && pr.score.as_ref().is_some_and(|s| s.planned.is_none())
        && !crate::into_dev::stands(pr).iter().any(|(_, s)| matches!(s, crate::into_dev::Stand::Users(_)))
        && no_checks(pr)
}

/// None of its checks is known: neither planned nor reported.
fn no_checks(pr: &Pr) -> bool {
    pr.validation.as_ref().is_none_or(|v| v.checks.is_empty())
}

/// How long its merge card waits for its session's answer once it was asked
/// how it validated it. Of the 58 answers from 25 Nov to 21 Dec, half came
/// within 46 seconds and 51 within this.
pub const VALIDATION_WAIT_MS: u64 = 10 * 60_000;

/// The same, from when it was asked, while the question still waits for its
/// session to be free: 19 Dec, one asked at 19:16 was at work until 19:32,
/// so ten minutes from the asking were over before it read a word.
pub const VALIDATION_QUEUED_MS: u64 = 30 * 60_000;

/// What the question to a PR's session stands for in the send queue, so it
/// is dropped when it is no longer one as it goes in (`Prs::fresh_ask`).
pub const ASK_KEY: &str = "validate-ask:";

fn none_skipped(n: &usize) -> bool {
    *n == 0
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One pull request, as the chip shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pr {
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    /// The branch it merges into (`dev`, `main`) and from.
    pub base: String,
    pub head: String,
    /// The head commit when last looked at: a merge is pinned to it.
    pub head_sha: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    pub draft: bool,
    /// `mergeable`, `conflicting` or `unknown` (GitHub is still working it out).
    pub mergeable: String,
    /// GitHub's merge state, lowercase (`clean`, `behind`: its branch is
    /// behind the base and the repo wants it up to date, `dirty`:
    /// conflicts, `blocked`, `unstable`, `has_hooks`, `draft`, `unknown`);
    /// empty when it wasn't asked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub merge_state: String,
    pub checks: Checks,
    /// The session that made it (address), its name and space.
    pub session: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// The session finished its turn on it, or asked the user to merge it,
    /// or its reviewer agreed at its head (`agreed_at_head`).
    pub waiting: bool,
    pub found_ms: u64,
    pub checked_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    /// When GitHub says it merged (unix ms), and the commit it merged as
    /// (what a release carries, `crate::releases`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_ms: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub merge_commit: String,
    /// Who merged it: `mac`, `phone:<device>`, `tower` (low risk, into dev:
    /// `crate::prscore::auto_path`), or `github` (seen merged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<String>,
    /// Looked at once more after it closed: no more polling.
    pub settled: bool,
    /// The last time `gh` couldn't say (kept until it can).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its review (`crate::reviews`), as the chip and the merge card show
    /// it; none when its space has review off, or it got no reviewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<crate::reviews::Brief>,
    /// Whether it needs a human code review, and why (`crate::prscore`):
    /// its plan's prediction, read again on its own files at its head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<crate::prscore::Score>,
    /// The tower's own merge of it (`[prs] auto_merge`): merged, or why it couldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<crate::prscore::Auto>,
    /// Its session was told once to report how it validated it (a low-risk PR
    /// into dev that no plan predicted: `prscore::unvalidated_note`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asked_validation: bool,
    /// When it was told that (unix ms), while the tower still waits for its
    /// answer: its merge card waits as long (`VALIDATION_WAIT_MS` at most),
    /// or the user merges by hand what the tower would have a minute later.
    /// 0: nothing is waited for.
    #[serde(skip_serializing_if = "is_zero")]
    pub validation_wait_ms: u64,
    /// When the question reached it (unix ms): it waits in the queue while
    /// the session works. 0: not yet.
    #[serde(skip_serializing_if = "is_zero")]
    pub validation_told_ms: u64,
    /// Its reviewer's rulings on what a word or a path flagged (`crate::into_dev`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rulings: Vec<crate::into_dev::Ruling>,
    /// The PRs that go into dev with it, and what it waits for in them (`crate::into_dev::group`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<crate::into_dev::Behind>,
    /// What the tower's last merges broke on the dev it merges into, while
    /// that isn't repaired (`crate::dev_health`); empty: it works, or this is the repair.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dev_broken: String,
    /// That dev stays held and the user let the card about it go: since when, and why
    /// (`dev_health::Dev::left`). It is theirs then, once nothing else is left.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dev_held: String,
    /// Why it isn't the tower's to merge at all, though it may read like a
    /// repair: it reverts what stays in dev (`dev_health::Dev::stays`); empty: it doesn't.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub undoes: String,
    /// The user said to wait with its merge (`tower hold`, `tower pr hold`): theirs until they say go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<crate::into_dev::Held>,
    /// The checks its head commit has had, and which of them is gone now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub had: Option<Had>,
    /// Merged into dev: the checks it still owes there, as they go (`crate::into_dev::step`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<crate::into_dev::Follow>,
    /// Merged into dev: what its session was asked for prod's sake, and its look on dev (`crate::prod_ask`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub for_prod: Option<crate::prod_ask::ForProd>,
    /// A release PR: everything that goes out with it, and whose it is (`crate::to_prod`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goes_out: Option<crate::to_prod::GoesOut>,
    /// How its plan said it is validated (its checks and edge cases), and
    /// where each check stands (`tower validate`); none when no plan predicted it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<crate::prscore::Validation>,
    /// Who outside depends on what it changes, and whether that breaks
    /// (`crate::impact`), as of its head commit `impact.sha`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<crate::impact::Impact>,
    /// Its description on GitHub (`""`: it has none); None until the tower looked (`crate::describe`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Its description in one or two plain sentences, for the merge card (`crate::describe`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub described: Option<crate::describe::Described>,
    /// It had no description and its session was asked to write one (once).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asked_body: bool,
    /// It conflicts with its base (or fell behind it) and its session was asked to fix that (`crate::fixes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<crate::fixes::Fix>,
    /// Its YouTrack ticket (`crate::youtrack`): made once, never twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<crate::youtrack::Ticket>,
}

impl Pr {
    /// What a merge card's step on it was taken against: its commit, its
    /// state, draft or not, whether it merges cleanly, its checks (and
    /// which fail) and its review. Any change and a step taken before it
    /// (Confirm, Merge anyway, a failure) no longer holds.
    pub fn merge_print(&self) -> String {
        let review = self.review.as_ref().map(|r| r.status.as_str()).unwrap_or("");
        format!("{}|{}|{}|{}|{}|{}|{review}", self.head_sha, self.state, self.draft, self.mergeable, self.checks.state, self.checks.failing.join(","))
    }

    /// `owner/name#123`: its id everywhere (the chat entry's `id` too).
    pub fn key(&self) -> String {
        key(&self.repo, self.number)
    }

    pub fn open(&self) -> bool {
        self.state == "open"
    }

    /// Open, no draft, and its reviewer agreed at its head commit: it waits
    /// for the user's merge as if its session had finished its turn on it.
    /// That turn's end may never be seen: a session kept at work by a Stop
    /// hook, or a turn whose text doesn't link it (11 Dec: one registered by
    /// `tower validate` mid-turn stayed out of the queue, reviewed, green and
    /// mergeable, for hours).
    pub fn agreed_at_head(&self) -> bool {
        self.open() && !self.draft && self.review.as_ref().is_some_and(|r| r.agreed_at(&self.head_sha))
    }

    /// Ready for the user's merge: not a draft, and no review of it still
    /// running (its reviewer reading it, or its session fixing what the
    /// review found). Until then it waits for nobody: it is in no merge
    /// decision, and comes in when it is ready.
    /// Nor one with conflicts (or behind its base) that its session is
    /// fixing (`crate::fixes::with_user`): it comes when it merges cleanly,
    /// or when the fix came back to the user.
    pub fn ready_for_user(&self) -> bool {
        !self.draft && !self.under_review() && crate::fixes::with_user(self)
    }

    /// Its review isn't over: its reviewer reads it, or its session fixes
    /// what the review found, or commits came after the agreement.
    pub fn under_review(&self) -> bool {
        self.review.as_ref().is_some_and(|r| matches!(r.status.as_str(), "reviewing" | "changes") || r.outdated(&self.head_sha))
    }


    /// As the chat, the panel and the phone show it: the PR and whether
    /// (and why not) it can be merged now.
    pub fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["key"] = json!(self.key());
        v["merge"] = gate(self).view();
        v
    }

    /// A short line for speech and the brain: "PR #12 into main (owner/app)".
    pub fn short(&self) -> String {
        format!("PR #{} into {} ({})", self.number, if self.base.is_empty() { "?" } else { &self.base }, self.repo)
    }

    /// Its checks in a few words: "checks passing", "1 check failing: lint".
    pub fn checks_line(&self) -> String {
        let c = &self.checks;
        let line: String = match c.state.as_str() {
            "failing" => format!("{} check{} failing: {}", c.failing.len(), if c.failing.len() == 1 { "" } else { "s" }, c.failing.join(", ")),
            "pending" => format!("checks running ({} of {} done)", c.total - c.pending.len(), c.total),
            "passing" => "checks passing".into(),
            _ if c.skipped > 0 => format!("no check ran ({} skipped)", c.skipped),
            _ => "no checks".into(),
        };
        // A workflow switched off in the repo: said, so its absence reads as meant.
        if c.off.is_empty() { line } else { format!("{line} ({} switched off, not counted)", c.off.join(", ")) }
    }
}

pub fn key(repo: &str, number: u64) -> String {
    format!("{repo}#{number}")
}

// ---- finding them ----

/// Every `github.com/<owner>/<repo>/pull/<n>` in `text`, in order, once each.
pub fn links(text: &str) -> Vec<(String, u64)> {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let mut out: Vec<(String, u64)> = vec![];
    let mut rest = text;
    while let Some(i) = rest.find("github.com/") {
        rest = &rest[i + "github.com/".len()..];
        let parts: Vec<&str> = rest.splitn(4, '/').collect();
        if parts.len() < 4 || parts[2] != "pull" {
            continue;
        }
        let (owner, name) = (parts[0], parts[1]);
        let digits: String = parts[3].chars().take_while(char::is_ascii_digit).collect();
        if owner.is_empty() || name.is_empty() || !owner.chars().all(ok) || !name.chars().all(ok) || digits.is_empty() {
            continue;
        }
        let Ok(n) = digits.parse::<u64>() else { continue };
        let pr = (format!("{owner}/{}", name.trim_end_matches(".git")), n);
        if !out.contains(&pr) {
            out.push(pr);
        }
    }
    out
}

/// The open PRs a message names only by number ("My PR #1398 is still
/// waiting for your merge", "PR 1400"), among those the tower knows (`all`):
/// one of that session's own, else one of its space's. A number two of them
/// share there, or none has, names nothing.
pub fn named_in(all: &[Pr], text: &str, session: &str, space: Option<&str>) -> Vec<(String, u64)> {
    let same_space = |p: &Pr| matches!((p.space.as_deref(), space), (Some(a), Some(b)) if a.trim().eq_ignore_ascii_case(b.trim()));
    let mut out = vec![];
    for n in crate::decisions::pr_numbers(text) {
        let open: Vec<&Pr> = all.iter().filter(|p| p.number == n && p.open()).collect();
        let mine: Vec<&&Pr> = open.iter().filter(|p| p.session == session).collect();
        let near: Vec<&&Pr> = open.iter().filter(|p| same_space(p)).collect();
        let pick = match (mine.as_slice(), near.as_slice()) {
            ([one], _) | ([], [one]) => Some(*one),
            _ => None,
        };
        if let Some(p) = pick {
            let pr = (p.repo.clone(), p.number);
            if !out.contains(&pr) {
                out.push(pr);
            }
        }
    }
    out
}

/// What a Claude Code turn said, and what its PR-opening calls printed, from
/// its transcript: after the last prompt, every message's text and the PRs
/// each command that opens one printed (`opened_by`: where its link is).
/// Other commands' output isn't: `gh pr list` names PRs it didn't make.
pub fn turn_text(jsonl: &str) -> String {
    let mut out = String::new();
    let mut creates: Vec<(String, Option<String>)> = vec![];
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let c = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => {
                // A prompt starts a turn; a tool's result is part of it.
                let prompt = c.is_string() || c.as_array().is_some_and(|a| a.iter().any(|b| b["type"] == "text"));
                if prompt {
                    out.clear();
                    creates.clear();
                }
                for b in c.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                    let Some((_, repo)) = creates.iter().find(|(id, _)| b["tool_use_id"].as_str() == Some(id)) else { continue };
                    for (r, n) in opened_by(&result_text(&b["content"]), repo.as_deref()) {
                        out.push_str(&format!("https://github.com/{r}/pull/{n}\n"));
                    }
                }
            }
            Some("assistant") => {
                for b in c.as_array().into_iter().flatten() {
                    match b["type"].as_str() {
                        Some("text") => {
                            out.push_str(b["text"].as_str().unwrap_or(""));
                            out.push('\n');
                        }
                        Some("tool_use") if creates_pr(&b["input"]) => creates.push((b["id"].as_str().unwrap_or("").to_string(), rest_repo(&b["input"]))),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A tool result's text.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// A tool call that opens a PR: `gh pr create`, GitHub's own tool for it,
/// or GitHub's API (`rest_opens_pr`: `gh api`, `curl`), as a session does
/// when `gh pr create` times out.
fn creates_pr(input: &Value) -> bool {
    let cmd = input["command"].as_str().unwrap_or("");
    cmd.contains("gh pr create")
        || cmd.contains("hub pull-request")
        || (cmd.contains("pulls") || cmd.contains("createPullRequest")) && simple_commands(cmd).iter().any(|w| rest_opens_pr(w))
        || input.get("head").is_some() && input.get("base").is_some() && input.get("title").is_some()
}

/// The repo an API call that opens a PR names (`repos/<owner>/<name>/pulls`),
/// for an answer that gives only the new PR's number (`--jq .number`).
fn rest_repo(input: &Value) -> Option<String> {
    let cmd = input["command"].as_str()?;
    if !cmd.contains("pulls") {
        return None;
    }
    simple_commands(cmd).iter().filter(|w| rest_opens_pr(w)).find_map(|w| {
        w.iter().find_map(|a| pulls_endpoint(a)).filter(|(o, n)| ![o, n].iter().any(|x| x.contains(['{', '$']))).map(|(o, n)| format!("{o}/{n}"))
    })
}

/// The PRs a call that opens one printed: the one GitHub's JSON answer is
/// (`html_url`: its body may link others), else every link in it, else (a
/// number alone, as `--jq .number` prints it) that number in `repo`.
pub fn opened_by(text: &str, repo: Option<&str>) -> Vec<(String, u64)> {
    if let Ok(v) = serde_json::from_str::<Value>(text.trim())
        && let Some(u) = v["html_url"].as_str()
    {
        return links(u);
    }
    let found = links(text);
    if !found.is_empty() {
        return found;
    }
    let first = text.split_whitespace().next().unwrap_or("");
    match (repo, first.parse::<u64>()) {
        (Some(r), Ok(n)) if !first.starts_with(['+', '-']) => vec![(r.to_string(), n)],
        _ => vec![],
    }
}

/// A shell command line's simple commands, each as its words (quotes taken
/// off), read leniently for what it runs: split at `;`, `&&`, `||`, `|`,
/// `&`, line ends, parentheses, backticks and `$(`; redirections and the
/// bodies of heredocs left out (a PR's body names commands nobody runs).
pub fn simple_commands(cmd: &str) -> Vec<Vec<String>> {
    fn end(out: &mut [Vec<String>], word: &mut String, in_word: &mut bool) {
        if std::mem::take(in_word) {
            out.last_mut().expect("one at least").push(std::mem::take(word));
        }
    }
    fn next(out: &mut Vec<Vec<String>>) {
        if out.last().is_some_and(|w| !w.is_empty()) {
            out.push(vec![]);
        }
    }
    let c: Vec<char> = cmd.chars().collect();
    let mut out: Vec<Vec<String>> = vec![vec![]];
    let (mut word, mut in_word) = (String::new(), false);
    // The heredocs this line starts: their bodies follow its end.
    let mut docs: Vec<String> = vec![];
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\'' => {
                let close = c[i + 1..].iter().position(|x| *x == '\'').map_or(c.len(), |p| p + i + 1);
                word.extend(&c[i + 1..close]);
                in_word = true;
                i = close + 1;
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    word.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            '\\' => {
                // A line that goes on, or a character as it is.
                if let Some(x) = c.get(i + 1).filter(|x| **x != '\n') {
                    word.push(*x);
                    in_word = true;
                }
                i += 2;
            }
            '$' if c.get(i + 1) == Some(&'{') => {
                let close = c[i..].iter().position(|x| *x == '}').map_or(c.len() - 1, |p| p + i);
                word.extend(&c[i..=close]);
                in_word = true;
                i = close + 1;
            }
            '$' if c.get(i + 1) == Some(&'(') => {
                end(&mut out, &mut word, &mut in_word);
                next(&mut out);
                i += 2;
            }
            '<' if c.get(i + 1) == Some(&'<') && c.get(i + 2) != Some(&'<') => {
                end(&mut out, &mut word, &mut in_word);
                i += 2;
                if c.get(i) == Some(&'-') {
                    i += 1;
                }
                while c.get(i) == Some(&' ') {
                    i += 1;
                }
                let mut marker = String::new();
                while let Some(&x) = c.get(i).filter(|x| !x.is_whitespace() && !";&|)".contains(**x)) {
                    if x != '\'' && x != '"' {
                        marker.push(x);
                    }
                    i += 1;
                }
                if !marker.is_empty() {
                    docs.push(marker);
                }
            }
            '>' | '<' => {
                // A redirection (`2>&1`, `> out.log`, `< in`): it and its target go.
                if word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                end(&mut out, &mut word, &mut in_word);
                i += 1;
                while c.get(i).is_some_and(|x| "<>&|".contains(*x)) {
                    i += 1;
                }
                while c.get(i) == Some(&' ') {
                    i += 1;
                }
                let mut quote: Option<char> = None;
                while let Some(&x) = c.get(i) {
                    match quote {
                        Some(q) if x == q => quote = None,
                        Some(_) => {}
                        None if x == '\'' || x == '"' => quote = Some(x),
                        None if x.is_whitespace() || ";&|()".contains(x) => break,
                        None => {}
                    }
                    i += 1;
                }
            }
            '\n' => {
                end(&mut out, &mut word, &mut in_word);
                next(&mut out);
                i += 1;
                // The bodies of the heredocs this line started, each up to its marker's line.
                for marker in std::mem::take(&mut docs) {
                    while i < c.len() {
                        let stop = c[i..].iter().position(|x| *x == '\n').map_or(c.len(), |p| p + i);
                        let line: String = c[i..stop].iter().collect();
                        i = stop + 1;
                        if line.trim() == marker {
                            break;
                        }
                    }
                }
            }
            ';' | '&' | '|' | '(' | ')' | '`' => {
                end(&mut out, &mut word, &mut in_word);
                next(&mut out);
                i += 1;
            }
            x if x.is_whitespace() => {
                end(&mut out, &mut word, &mut in_word);
                i += 1;
            }
            x => {
                word.push(x);
                in_word = true;
                i += 1;
            }
        }
    }
    end(&mut out, &mut word, &mut in_word);
    out.retain(|w| !w.is_empty());
    out
}

/// A simple command's words from its program on: past settings (`GH_TOKEN=…`),
/// a group's brace, `!`, and the words that only run what follows.
fn program(words: &[String]) -> &[String] {
    let setting = |w: &str| w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'));
    let skip = words.iter().take_while(|w| matches!(w.as_str(), "{" | "}" | "!" | "then" | "do" | "else" | "time" | "command" | "exec" | "nohup" | "env") || setting(w)).count();
    &words[skip..]
}

/// A call to GitHub's API that opens a PR: `gh api repos/<o>/<r>/pulls` sent
/// as a POST (fields given, or `-X POST`), `curl` POSTing to
/// `api.github.com/repos/<o>/<r>/pulls`, or GraphQL's `createPullRequest`.
/// Not a look at them (`pulls?head=…`, `-X GET`), nor at one (`pulls/12`).
fn rest_opens_pr(words: &[String]) -> bool {
    let Some((prog, args)) = program(words).split_first() else { return false };
    let graphql = |e: &str| e.trim_end_matches('/').ends_with("graphql") && args.iter().any(|a| a.contains("createPullRequest"));
    match prog.rsplit('/').next().unwrap_or(prog) {
        "gh" if args.first().is_some_and(|a| a == "api") => {
            let (mut method, mut fields, mut endpoint): (Option<String>, bool, Option<&str>) = (None, false, None);
            let mut it = args[1..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "-X" | "--method" => method = it.next().cloned(),
                    "-f" | "-F" | "--field" | "--raw-field" | "--input" => {
                        fields = true;
                        it.next();
                    }
                    "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache" | "-p" | "--preview" => {
                        it.next();
                    }
                    x if x.starts_with("--method=") => method = Some(x["--method=".len()..].to_string()),
                    x if x.starts_with("-X") => method = Some(x[2..].to_string()),
                    x if ["--field=", "--raw-field=", "--input="].iter().any(|p| x.starts_with(p)) || (x.starts_with("-f") || x.starts_with("-F")) && x.len() > 2 => fields = true,
                    x if x.starts_with('-') => {}
                    x => {
                        endpoint.get_or_insert(x);
                    }
                }
            }
            // gh sends a call with fields as a POST unless told otherwise.
            let post = method.map_or(fields, |m| m.eq_ignore_ascii_case("POST"));
            post && endpoint.is_some_and(|e| pulls_endpoint(e).is_some() || graphql(e))
        }
        "curl" => {
            let (mut method, mut data, mut url): (Option<String>, bool, Option<&str>) = (None, false, None);
            let mut it = args.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "-X" | "--request" => method = it.next().cloned(),
                    "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" | "--json" | "-F" | "--form" => {
                        data = true;
                        it.next();
                    }
                    "-H" | "--header" | "-o" | "--output" | "-u" | "--user" | "-w" | "--write-out" | "-A" | "--user-agent" | "-m" | "--max-time" | "--retry" | "--connect-timeout" | "-K" | "--config" => {
                        it.next();
                    }
                    x if x.starts_with("--request=") => method = Some(x["--request=".len()..].to_string()),
                    x if x.starts_with("-X") && x.len() > 2 => method = Some(x[2..].to_string()),
                    x if x.starts_with("-d") && x.len() > 2 || x.starts_with("--data") && x.contains('=') || x.starts_with("--json=") => data = true,
                    // `-sSX POST`: its method follows.
                    x if x.starts_with('-') && !x.starts_with("--") && x.ends_with('X') => method = it.next().cloned(),
                    x if x.starts_with('-') => {}
                    x if x.contains("api.github.com/") => {
                        url.get_or_insert(x);
                    }
                    _ => {}
                }
            }
            // curl sends data as a POST unless told otherwise.
            let post = method.map_or(data, |m| m.eq_ignore_ascii_case("POST"));
            post && url.is_some_and(|u| pulls_endpoint(u).is_some() || graphql(u))
        }
        _ => false,
    }
}

/// `repos/<owner>/<name>/pulls` (under `https://api.github.com/` too, with or
/// without a query): GitHub's endpoint that opens a PR when POSTed to. Its
/// owner and name, as written (`{owner}`: gh's own for the folder's repo).
fn pulls_endpoint(e: &str) -> Option<(String, String)> {
    let e = e.split(['?', '#']).next().unwrap_or("");
    let e = e.split_once("api.github.com/").map_or(e, |(_, rest)| rest);
    match e.trim_matches('/').split('/').collect::<Vec<_>>()[..] {
        ["repos", owner, name, "pulls"] if !owner.is_empty() && !name.is_empty() => Some((owner.to_string(), name.to_string())),
        _ => None,
    }
}

/// The branches a `git push` names (`git push -u origin feat/x`, `origin
/// HEAD:feat/x`, `+feat/x`): none for one that names no branch (`git push`,
/// `origin HEAD`: its branch is the folder's), deletes or pushes tags.
pub fn pushed_branches(words: &[String]) -> Vec<String> {
    let w = program(words);
    if w.first().is_none_or(|p| p.rsplit('/').next() != Some("git")) {
        return vec![];
    }
    // git's own options before its command: `-C <dir>`, `-c k=v`.
    let mut i = 1;
    while let Some(a) = w.get(i) {
        match a.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" => i += 2,
            x if x.starts_with('-') => i += 1,
            _ => break,
        }
    }
    if w.get(i).is_none_or(|c| c != "push") {
        return vec![];
    }
    let mut named: Vec<&str> = vec![];
    let mut it = w[i + 1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-d" | "--delete" | "--tags" | "--all" | "--mirror" | "--prune" => return vec![],
            "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec" => {
                it.next();
            }
            x if x.starts_with('-') => {}
            x => named.push(x),
        }
    }
    // The first is the remote; each after it a refspec, its branch the one it pushes to.
    named
        .iter()
        .skip(1)
        .filter_map(|r| {
            let r = r.trim_start_matches('+');
            let to = match r.split_once(':') {
                Some(("", _)) => return None,
                Some((_, to)) => to,
                None => r,
            };
            let to = to.trim_start_matches("refs/heads/");
            (!to.is_empty() && to != "HEAD" && !to.starts_with("refs/") && !to.contains(['$', '*'])).then(|| to.to_string())
        })
        .collect()
}

/// What a transcript line says happened when (unix ms; 0: it doesn't say).
fn line_ms(v: &Value) -> u64 {
    v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0)
}

/// The PRs a transcript opened (any way `creates_pr` knows, and the link or
/// number its output printed), and the branches it pushed: read a line at
/// a time (the daemon feeds it what a transcript grew by).
#[derive(Debug, Clone, Default)]
pub struct Creates {
    /// The calls that open a PR whose output isn't read yet, and the repo each names.
    ids: Vec<(String, Option<String>)>,
    pub made: Vec<(String, u64)>,
    /// When each of `made` was opened (unix ms), by its key.
    pub made_ms: BTreeMap<String, u64>,
    /// The branches its `git push`es named (`pushed_branches`), each with when it was last pushed (unix ms).
    pub pushed: BTreeMap<String, u64>,
}

impl Creates {
    pub fn line(&mut self, line: &str) {
        // Most lines can't be either: no JSON parsed for them.
        let call = line.contains("\"tool_use\"") && (["gh pr create", "hub pull-request", "\"head\"", "pulls", "createPullRequest"].iter().any(|w| line.contains(w)) || line.contains("git") && line.contains("push"));
        let result = line.contains("tool_use_id") && self.ids.iter().any(|(id, _)| !id.is_empty() && line.contains(id.as_str()));
        if !call && !result {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        // The conversation's own lines: a request's copy of it (`api-request-blob`) says no time.
        if !matches!(v["type"].as_str(), Some("assistant" | "user")) {
            return;
        }
        for b in v["message"]["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("tool_use") => {
                    if creates_pr(&b["input"]) {
                        self.ids.push((b["id"].as_str().unwrap_or("").to_string(), rest_repo(&b["input"])));
                    }
                    if let Some(cmd) = b["input"]["command"].as_str().filter(|c| c.contains("push")) {
                        for branch in simple_commands(cmd).iter().flat_map(|w| pushed_branches(w)) {
                            let at = self.pushed.entry(branch).or_default();
                            *at = (*at).max(line_ms(&v));
                        }
                    }
                }
                Some("tool_result") => {
                    let Some(at) = self.ids.iter().position(|(id, _)| b["tool_use_id"].as_str() == Some(id)) else { continue };
                    let (_, repo) = self.ids.remove(at);
                    for pr in opened_by(&result_text(&b["content"]), repo.as_deref()) {
                        let at = self.made_ms.entry(key(&pr.0, pr.1)).or_default();
                        *at = (*at).max(line_ms(&v));
                        if !self.made.contains(&pr) {
                            self.made.push(pr);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Creates {
    /// With what a helper agent of the same session opened and pushed.
    pub fn add(&mut self, other: Creates) {
        for pr in other.made {
            if !self.made.contains(&pr) {
                self.made.push(pr);
            }
        }
        for (mine, theirs) in [(&mut self.made_ms, other.made_ms), (&mut self.pushed, other.pushed)] {
            for (k, at) in theirs {
                let was = mine.entry(k).or_default();
                *was = (*was).max(at);
            }
        }
    }
}

/// What PRs a whole transcript opened.
pub fn created_in(jsonl: &str) -> Vec<(String, u64)> {
    let mut c = Creates::default();
    jsonl.lines().for_each(|l| c.line(l));
    c.made
}

/// A session, as far as who opened a PR goes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Claimant {
    pub address: String,
    pub name: String,
    pub space: Option<String>,
    /// The repo it works in (its folder, the main checkout's for a worktree) and its branch now.
    pub repo: Option<String>,
    pub branch: Option<String>,
    /// The PRs its transcript opened, or its helper agents'; None: it can't be read (a remote session, Codex).
    pub created: Option<Vec<(String, u64)>>,
    /// When each of `created` was opened (unix ms), by its key.
    pub created_ms: BTreeMap<String, u64>,
    /// The branches its transcript pushed (`git push … <branch>`), each with when it last did (unix ms).
    pub pushed: BTreeMap<String, u64>,
    /// It is in a turn now (a PR it opens is its turn's to end on).
    pub working: bool,
}

/// Who opened `pr`: of the session that mentions it (when one does) and the
/// others here, the one whose transcript opened it (`gh pr create`, GitHub's
/// API), else the one working on its branch in its repo, else the one that
/// pushed its branch there (however the PR was then opened: a web page).
/// Nobody shown to: the one that mentions it only if it can't be read
/// (nothing says it didn't); else nobody, it only mentions it.
pub fn opener<'a>(pr: &Pr, mentions: Option<&'a Claimant>, others: &'a [Claimant]) -> Option<&'a Claimant> {
    let me = (pr.repo.clone(), pr.number);
    let all = || mentions.into_iter().chain(others.iter());
    if let Some(c) = all().find(|c| c.created.as_ref().is_some_and(|m| m.contains(&me))) {
        return Some(c);
    }
    let name = crate::prscore::folder_name(&pr.repo).to_lowercase();
    let its_branch = !pr.head.is_empty() && pr.head != pr.base;
    let in_repo = |c: &Claimant| c.repo.as_deref().and_then(|r| Path::new(r).file_name()).is_some_and(|f| f.to_string_lossy().to_lowercase() == name);
    if let Some(c) = all().find(|c| its_branch && c.branch.as_deref() == Some(pr.head.as_str()) && in_repo(c)) {
        return Some(c);
    }
    if let Some(c) = all().find(|c| its_branch && !is_base_branch(&pr.head) && c.pushed.contains_key(&pr.head) && in_repo(c)) {
        return Some(c);
    }
    mentions.filter(|c| c.created.is_none())
}

/// `owner/name` of a GitHub remote's URL (`git@github.com:o/r.git`,
/// `https://github.com/o/r`, `ssh://git@github.com/o/r.git`).
pub fn github_repo(url: &str) -> Option<String> {
    let u = url.trim();
    let rest = u.split_once("github.com").map(|(_, r)| r.trim_start_matches([':', '/']))?;
    let mut parts = rest.trim_end_matches('/').trim_end_matches(".git").splitn(3, '/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}

/// The GitHub repo (`owner/name`) of the checkout at `dir`: its `origin`.
pub fn repo_at(dir: &Path) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(["remote", "get-url", "origin"]).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| github_repo(&String::from_utf8_lossy(&o.stdout))).flatten()
}

/// Branch names that are a base, never a PR's own: pushing one opens nothing.
pub fn is_base_branch(b: &str) -> bool {
    matches!(b, "main" | "master" | "dev" | "develop" | "development" | "staging" | "stage" | "prod" | "production" | "release" | "gh-pages")
}

// ---- what GitHub says ----

/// The fields asked of `gh pr view`.
pub const FIELDS: &str = "number,title,url,state,isDraft,mergeable,mergeStateStatus,statusCheckRollup,baseRefName,headRefName,headRefOid,mergedAt,closedAt,mergeCommit,body";

/// The PR as `gh pr view --json FIELDS` gives it, onto `pr` (keeping who
/// made it and what the tower knows).
pub fn apply_gh(pr: &mut Pr, v: &Value) {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    if let Some(n) = v["number"].as_u64() {
        pr.number = n;
    }
    for (field, k) in [(&mut pr.title, "title"), (&mut pr.url, "url"), (&mut pr.base, "baseRefName"), (&mut pr.head, "headRefName"), (&mut pr.head_sha, "headRefOid")] {
        let x = s(k);
        if !x.is_empty() {
            *field = x;
        }
    }
    if pr.repo.is_empty()
        && let Some((repo, _)) = links(&pr.url).into_iter().next()
    {
        pr.repo = repo;
    }
    pr.state = s("state").to_lowercase();
    pr.draft = v["isDraft"].as_bool().unwrap_or(false);
    pr.mergeable = match s("mergeable").as_str() {
        "MERGEABLE" => "mergeable",
        "CONFLICTING" => "conflicting",
        _ => "unknown",
    }
    .into();
    pr.merge_state = s("mergeStateStatus").to_lowercase();
    if let Some(at) = v["mergedAt"].as_str().and_then(crate::releases::ms_of_iso) {
        pr.merged_ms = Some(at);
    }
    if let Some(c) = v["mergeCommit"]["oid"].as_str().filter(|c| !c.is_empty()) {
        pr.merge_commit = c.to_string();
    }
    // A workflow the repo switched off: its runs (an old failure among them) are no check of the PR.
    let off = disabled_workflows(&pr.repo);
    pr.checks = rollup_without(&v["statusCheckRollup"], &off);
    let names = check_names(&v["statusCheckRollup"], &off);
    pr.had = pr.open().then(|| Had::after(pr.had.take(), &pr.head_sha, names, &pr.checks, crate::history::now_ms()));
    if let Some(b) = v.get("body").and_then(Value::as_str) {
        pr.body = Some(b.trim().to_string());
    }
}

/// The checks, the latest run of each (a check re-run after failing counts as its last run).
pub fn rollup(v: &Value) -> Checks {
    rollup_without(v, &[])
}

/// `rollup`, leaving out the runs of the workflows in `off` (switched off in
/// the repo: `disabled_workflows`), which `Checks::off` names.
pub fn rollup_without(v: &Value, off: &[String]) -> Checks {
    // name → (when, outcome): outcome 0 passed, 1 pending, 2 failed, 3 skipped or neutral (no result).
    let mut latest: BTreeMap<String, (String, u8)> = BTreeMap::new();
    let mut none: BTreeMap<String, (String, u8)> = BTreeMap::new();
    let mut skipped: Vec<String> = vec![];
    for c in v.as_array().into_iter().flatten() {
        if let Some(w) = c["workflowName"].as_str().filter(|w| off.iter().any(|o| o.eq_ignore_ascii_case(w))) {
            if !skipped.iter().any(|s| s == w) {
                skipped.push(w.to_string());
            }
            continue;
        }
        let (name, when, outcome) = if c["__typename"] == "StatusContext" || c.get("context").is_some() {
            let outcome = match c["state"].as_str().unwrap_or("") {
                "SUCCESS" => 0,
                "PENDING" | "EXPECTED" => 1,
                _ => 2,
            };
            (check_name(c), c["startedAt"].as_str().or(c["createdAt"].as_str()).unwrap_or("").to_string(), outcome)
        } else {
            let outcome = if c["status"].as_str().unwrap_or("") != "COMPLETED" {
                1
            } else {
                match c["conclusion"].as_str().unwrap_or("") {
                    "SUCCESS" => 0,
                    "NEUTRAL" | "SKIPPED" => 3,
                    _ => 2,
                }
            };
            (check_name(c), c["startedAt"].as_str().unwrap_or("").to_string(), outcome)
        };
        if name.is_empty() {
            continue;
        }
        let runs = if outcome == 3 { &mut none } else { &mut latest };
        if runs.get(&name).is_none_or(|(w, _)| *w <= when) {
            runs.insert(name, (when, outcome));
        }
    }
    // A run skipped after it says nothing of one that failed or still runs; one that passed is no result with it.
    for (name, run) in none {
        if latest.get(&name).is_none_or(|(w, o)| *o == 0 && *w < run.0) {
            latest.insert(name, run);
        }
    }
    let mut c = Checks { total: latest.len(), off: skipped, ..Default::default() };
    for (name, (_, o)) in latest {
        match o {
            0 => c.passed += 1,
            3 => (c.passed, c.skipped) = (c.passed + 1, c.skipped + 1),
            1 => c.pending.push(name),
            _ => c.failing.push(name),
        }
    }
    c.state = if !c.failing.is_empty() {
        "failing"
    } else if !c.pending.is_empty() {
        "pending"
    } else if c.passed > c.skipped {
        "passing"
    } else {
        "none"
    }
    .into();
    c
}

// ---- merging ----

/// Whether the user can merge it now, and what to tell them first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Gate {
    /// Why it can't be merged at all (merged, closed, a draft, conflicts).
    pub blocked: Option<String>,
    /// It can, but only with a second, explicit confirmation: checks fail
    /// (the user says they are unrelated).
    pub needs_override: Option<String>,
    /// Said in the confirmation: into main or prod, checks still running, …
    pub warnings: Vec<String>,
    /// More of that, for whoever asks for it: a release's changes, each by name.
    pub details: Vec<String>,
}

impl Gate {
    pub fn view(&self) -> Value {
        let mut v = json!({
            "can": self.blocked.is_none(),
            "blocked": self.blocked,
            "needs_override": self.needs_override,
            "warnings": self.warnings,
        });
        if !self.details.is_empty() {
            v["details"] = json!(self.details);
        }
        v
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// PR numbers as a list in words: "#839", "#839 and #842", "#1, #2 and #3".
pub fn numbers(ns: &[u64]) -> String {
    let each: Vec<String> = ns.iter().map(|n| format!("#{n}")).collect();
    match each.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a merge card's one button merges, named so it can't be misread:
/// "#839 and #842" (the PRs themselves), "all 4" (every PR of the card,
/// three or more), "5 of 7" (too many to name; the title names them).
pub fn merge_what(ready: &[u64], total: usize) -> String {
    match ready.len() {
        n if n == total && n >= 3 => format!("all {n}"),
        n if n <= 4 => numbers(ready),
        n => format!("{n} of {total}"),
    }
}

/// Why a PR stays out of its card's merge, in a few words ("it's a
/// draft", "its checks fail"): what blocks it (`Gate::blocked`, its first
/// clause), else checks that fail. None: it goes in with the others.
pub fn held_back(blocked: Option<&str>, needs_override: bool) -> Option<String> {
    match blocked.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => {
            let first = b.split([':', ';']).next().unwrap_or(b).trim().trim_end_matches('.');
            // "It's a draft" reads on after a colon as "it's a draft"; a name keeps its capital.
            Some(if first.starts_with("It") { format!("i{}", &first[1..]) } else { first.to_string() })
        }
        None if needs_override => Some("its checks fail".into()),
        None => None,
    }
}

/// Branches whose merge ships to production.
pub fn is_prod(base: &str) -> bool {
    PROD_BRANCHES.contains(&base.to_lowercase().as_str())
}

/// Why finished checks say nothing: "its one check was skipped", "all 3 were skipped".
pub fn skipped_words(n: usize) -> String {
    if n == 1 { "its one check was skipped".into() } else { format!("all {n} were skipped") }
}

/// Whether a `tower impact` verdict says nothing breaks.
pub(crate) fn verdict_is_clean(v: &str) -> bool {
    matches!(v.trim().to_lowercase().as_str(), "clean" | "none" | "ok")
}

pub fn gate(pr: &Pr) -> Gate {
    let mut g = Gate {
        blocked: match () {
        _ if pr.state == "merged" => Some("It's merged already.".into()),
        _ if pr.state == "closed" => Some("It's closed.".into()),
        _ if pr.state != "open" => Some("GitHub hasn't said where it stands yet.".into()),
        _ if pr.draft => Some("It's a draft: mark it ready for review first.".into()),
        _ if pr.mergeable == "conflicting" => Some(format!("It has conflicts with {}: they need resolving first.", pr.base)),
        _ => None,
        },
        ..Default::default()
    };
    if pr.checks.state == "failing" {
        g.needs_override = Some(format!("{}. Merge anyway only if you know the failure is unrelated.", capital(&pr.checks_line())));
    }
    if is_prod(&pr.base) {
        g.warnings.push(format!("It merges into {}: that ships to production.", pr.base));
    }
    // What else goes out with a release, others' work first.
    if let Some(c) = crate::to_prod::card(pr) {
        g.warnings.extend(c.mind.into_iter().chain(c.ready));
        g.details = c.each;
    }
    match pr.checks.state.as_str() {
        "pending" => g.warnings.push(format!("{} check{} still running.", pr.checks.pending.len(), if pr.checks.pending.len() == 1 { " is" } else { "s are" })),
        "none" if pr.checks.skipped > 0 => g.warnings.push(format!("No check ran on it: {}.", skipped_words(pr.checks.skipped))),
        "none" => g.warnings.push("No checks ran on it.".into()),
        _ => {}
    }
    if pr.mergeable == "unknown" && pr.open() {
        g.warnings.push("GitHub hasn't worked out yet whether it merges cleanly.".into());
    }
    // A review that isn't agreed: said plainly; the merge stays the user's.
    if let Some(w) = pr.review.as_ref().and_then(|b| crate::reviews::merge_warning_at(b, &pr.head_sha)) {
        g.warnings.push(w);
    }
    // Its score says a person must read it: said before the merge too.
    if let Some(s) = pr.score.as_ref().filter(|s| s.needs_review) {
        g.warnings.push(format!("{}.", s.line.trim_end_matches('.')));
        // What its reviewer cleared of that, and why.
        for (said, why) in crate::into_dev::cleared(pr) {
            g.warnings.push(format!("{}: {}.", capital(&said), why.trim_end_matches('.')));
        }
    }
    if let Some(b) = pr.behind.as_ref().filter(|b| pr.open() && !b.done.is_empty()) {
        g.warnings.push(format!("{} {} in already, made for this one: dev has only half of the change until it is in too.", b.done.join(" and "), if b.done.len() == 1 { "is" } else { "are" }));
    }
    // (Said here too for a client that doesn't read these of the PR.)
    if let Some(h) = pr.held.as_ref().filter(|_| pr.open()) {
        g.warnings.push(format!("{}.", capital(h.line().trim_end_matches('.'))));
    }
    if let Some(h) = pr.had.as_ref().filter(|h| pr.open() && h.sha == pr.head_sha && !h.gone.is_empty()) {
        g.warnings.push(format!("A check it had is gone: {}.", h.gone.join(", ")));
    }
    if pr.open() && !pr.undoes.is_empty() {
        g.warnings.push(format!("{}.", capital(pr.undoes.trim_end_matches('.'))));
    }
    if pr.open() && !pr.dev_held.is_empty() {
        g.warnings.push(format!("{}.", capital(&pr.dev_held)));
    } else if pr.open() && !pr.dev_broken.is_empty() {
        g.warnings.push(format!("{} is broken since the tower's last merges: {}.", capital(&pr.base), pr.dev_broken));
    }
    // What it breaks for others, and who uses it.
    if let Some(i) = pr.impact.as_ref().filter(|i| i.breaks()) {
        g.warnings.push(format!("{}.", i.line().trim_end_matches('.')));
    }
    // Its plan's checks that haven't passed: which, and how they stand.
    if let Some(v) = pr.validation.as_ref().filter(|v| !v.missing().is_empty()) {
        g.warnings.push(format!("Planned checks not all passed: {}.", v.missing_line()));
    }
    g
}

/// Where `gh` is: `HERDER_TOWER_GH` (tests use a fake), else Homebrew's or
/// the system's (an app started from the Dock has a short PATH), else `gh`.
pub fn gh_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("HERDER_TOWER_GH") {
        return PathBuf::from(p);
    }
    // Tests bring their own: none asks GitHub, or merges there.
    if cfg!(test) {
        return PathBuf::from("/nonexistent/gh");
    }
    for p in ["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"] {
        if Path::new(p).exists() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("gh")
}

/// How often GitHub answered, by the `gh` asked: whether it is silent for
/// one PR or for everything.
static ANSWERS: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// It answered (the release track says so too, which asks every 90 s).
pub(crate) fn answered(bin: &Path) {
    *ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).entry(bin.to_path_buf()).or_default() += 1;
}

pub fn answers(bin: &Path) -> u64 {
    ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).get(bin).copied().unwrap_or(0)
}

fn gh(bin: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(bin).args(args).stdin(Stdio::null()).output().with_context(|| format!("running {}", bin.display()))?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("{}", if e.is_empty() { format!("gh {} failed", args.first().unwrap_or(&"")) } else { e });
    }
    answered(bin);
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `gh pr view` of one PR.
pub fn fetch(bin: &Path, repo: &str, number: u64) -> Result<Value> {
    let out = gh(bin, &["pr", "view", &number.to_string(), "--repo", repo, "--json", FIELDS])?;
    serde_json::from_str(&out).context("reading gh's answer")
}

/// The open PRs of `repo` from its own branches (not forks'), as
/// (number, head branch): `gh pr list`.
pub fn open_heads(bin: &Path, repo: &str) -> Result<Vec<(u64, String)>> {
    let out = gh(bin, &["pr", "list", "--repo", repo, "--state", "open", "--limit", "200", "--json", "number,headRefName,isCrossRepository"])?;
    let v: Value = serde_json::from_str(&out).context("reading gh's answer")?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["isCrossRepository"] != true)
        .filter_map(|p| Some((p["number"].as_u64()?, p["headRefName"].as_str()?.to_string())))
        .collect())
}

/// Brings a PR's branch up to date with its base on GitHub (a merge of the
/// base into it, `gh pr update-branch`): for one that fell behind.
pub fn update_branch(bin: &Path, repo: &str, number: u64) -> Result<()> {
    gh(bin, &["pr", "update-branch", &number.to_string(), "--repo", repo]).map(|_| ())
}

/// The files a PR changes, as GitHub has them now.
#[derive(Debug, Clone, Default)]
pub struct Files {
    pub files: Vec<String>,
    /// Its head commit.
    pub sha: String,
    /// How many it changes, where GitHub doesn't list them all (0: it does).
    pub of: usize,
    /// GitHub gives no diff of a change this large (`Impact::too_large`).
    pub no_diff: bool,
}

/// `gh pr view` names the first hundred files only, GitHub's paged list three thousand.
const FIRST_FILES: usize = 100;

/// The files a PR changes and its head commit (`gh pr view --json
/// files,headRefOid`): what its score reads. All of them: those after the
/// first hundred from GitHub's paged list, unless a push came between the
/// two (Err: read again at the next look).
pub fn read_files(bin: &Path, repo: &str, number: u64) -> Result<Files> {
    let view = |fields: &str| -> Result<Value> { serde_json::from_str(&gh(bin, &["pr", "view", &number.to_string(), "--repo", repo, "--json", fields])?).context("reading gh's answer") };
    let head = |v: &Value| v["headRefOid"].as_str().unwrap_or("").to_string();
    let v = view("files,headRefOid,changedFiles")?;
    let (mut files, sha) = (crate::prscore::files_of(&v), head(&v));
    let all = v["changedFiles"].as_u64().map(|n| n as usize);
    if all.map_or(files.len() >= FIRST_FILES, |n| files.len() < n) {
        let out = gh(bin, &["api", "--paginate", &format!("repos/{repo}/pulls/{number}/files?per_page=100"), "--jq", ".[].filename"])?;
        files = out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        let now = head(&view("headRefOid")?);
        if now != sha {
            bail!("a new commit ({now}) came while its files were read");
        }
    }
    let of = all.filter(|n| files.len() < *n).unwrap_or(0);
    Ok(Files { files, sha, of, no_diff: false })
}

/// `read_files`, as tests score a PR by them.
#[cfg(test)]
pub fn fetch_files(bin: &Path, repo: &str, number: u64) -> Result<(Vec<String>, String)> {
    read_files(bin, repo, number).map(|f| (f.files, f.sha))
}

/// The repo's default merge method for this user: `--merge`, `--squash` or `--rebase`.
pub fn merge_method(bin: &Path, repo: &str) -> String {
    let v: Value = gh(bin, &["repo", "view", repo, "--json", "viewerDefaultMergeMethod"]).ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
    method_flag(&v)
}

fn method_flag(v: &Value) -> String {
    match v["viewerDefaultMergeMethod"].as_str().unwrap_or("") {
        "SQUASH" => "--squash",
        "REBASE" => "--rebase",
        _ => "--merge",
    }
    .into()
}

/// The repo's default merge method (as `merge_method`), and its default branch.
fn repo_facts(bin: &Path, repo: &str) -> Result<(String, String)> {
    let v: Value = serde_json::from_str(&gh(bin, &["repo", "view", repo, "--json", "viewerDefaultMergeMethod,defaultBranchRef"])?).context("reading gh's answer")?;
    let main = v["defaultBranchRef"]["name"].as_str().filter(|n| !n.is_empty()).context("it named none")?;
    Ok((method_flag(&v), main.to_string()))
}

/// The names a branch that ships to production has (`is_prod`).
const PROD_BRANCHES: [&str; 6] = ["main", "master", "prod", "production", "release", "live"];

/// Whether the repo has a branch of one of those names. Each is asked for by
/// name: a list of its branches comes a page at a time.
fn has_prod_branch(bin: &Path, repo: &str) -> Result<bool> {
    let (owner, name) = repo.split_once('/').context("not an owner/name")?;
    let refs: String = PROD_BRANCHES.iter().map(|b| format!(" {b}: ref(qualifiedName: \"refs/heads/{b}\") {{ name }}")).collect();
    let query = format!("query=query($owner: String!, $name: String!) {{ repository(owner: $owner, name: $name) {{{refs} }} }}");
    let out = gh(bin, &["api", "graphql", "-f", &query, "-f", &format!("owner={owner}"), "-f", &format!("name={name}")])?;
    let v: Value = serde_json::from_str(&out).context("reading gh's answer")?;
    let found = v["data"]["repository"].as_object().context("it said nothing of the repo")?;
    Ok(found.values().any(|r| r["name"].is_string()))
}

/// What merging changes on the way: why it didn't go ahead.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// It can't be merged (`Gate::blocked`).
    Blocked(String),
    /// Checks fail and the user didn't say to merge anyway.
    NeedsOverride(String),
    /// New commits since the user confirmed: look again.
    Changed(String),
    /// gh couldn't merge it (branch protection, a required review, …).
    Failed(String),
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::Blocked(_) => "blocked",
            Refusal::NeedsOverride(_) => "needs_override",
            Refusal::Changed(_) => "changed",
            Refusal::Failed(_) => "merge_failed",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Refusal::Blocked(m) | Refusal::NeedsOverride(m) | Refusal::Changed(m) | Refusal::Failed(m) => m,
        }
    }
}

/// Merges `key` as the user confirmed it (`sha`: the head commit they saw;
/// `override_failing`: they said the failing checks are unrelated). Looks
/// at the PR again first; the gate holds then as it did. The repo's own
/// default method, never `--admin`, pinned to `sha`. Returns the PR as
/// GitHub has it afterwards.
pub fn merge(bin: &Path, repo: &str, number: u64, sha: &str, override_failing: bool) -> Result<Pr, Refusal> {
    merge_when(bin, repo, number, sha, override_failing, None)
}

/// The tower's own merge of `number`, which nobody confirms: only into
/// `base` (GitHub pins a merge to the head, never to the base), at `sha`,
/// with every check finished and passed as GitHub has it right before the
/// merge, and none gone that it had (`had`). `Refusal::Changed` else: it is
/// looked at again. `still`: whether it is the tower's to merge yet, asked
/// last (Err: what came up while GitHub was asked: a break reported, a hold,
/// the setting off).
pub fn merge_own(bin: &Path, repo: &str, number: u64, sha: &str, base: &str, had: Option<&Had>, still: &dyn Fn() -> Result<(), String>) -> Result<Pr, Refusal> {
    merge_when(bin, repo, number, sha, false, Some((base, had, still)))
}

/// The branch the tower merges into itself, the checks the PR had at its last look, and whether it still may (`merge_own`).
type Own<'a> = (&'a str, Option<&'a Had>, &'a dyn Fn() -> Result<(), String>);

/// How the tower merges into `base` of `repo` itself (`--merge`, …). Err:
/// `base` is the branch it ships from, or (`Refusal::Changed`) GitHub
/// couldn't say whether it is.
pub fn own_method(bin: &Path, repo: &str, base: &str) -> Result<String, Refusal> {
    let (method, main) = repo_facts(bin, repo).map_err(|e| Refusal::Changed(format!("GitHub couldn't say what the repo's main branch is: {e:#}")))?;
    if main == base && !has_prod_branch(bin, repo).map_err(|e| Refusal::Changed(format!("GitHub couldn't say which branches the repo has: {e:#}")))? {
        return Err(Refusal::Blocked(format!("{base} is the only branch it ships from (no main or prod branch), so a merge there may be a release")));
    }
    Ok(method)
}

fn merge_when(bin: &Path, repo: &str, number: u64, sha: &str, override_failing: bool, own: Option<Own<'_>>) -> Result<Pr, Refusal> {
    // Asked first for the tower's own, so nothing stands between its look and its merge.
    let method = own.map(|(base, ..)| own_method(bin, repo, base)).transpose()?;
    let mut pr = Pr { repo: repo.into(), number, had: own.and_then(|(_, had, _)| had.cloned()), ..Default::default() };
    let v = fetch(bin, repo, number).map_err(|e| Refusal::Failed(format!("Couldn't look at it: {e:#}")))?;
    apply_gh(&mut pr, &v);
    let g = gate(&pr);
    if let Some(b) = g.blocked {
        return Err(Refusal::Blocked(b));
    }
    if !sha.is_empty() && pr.head_sha != sha {
        return Err(Refusal::Changed("It has new commits since you confirmed: look at it again.".into()));
    }
    if let Some((base, ..)) = own {
        if sha.is_empty() || base.is_empty() || pr.base != base {
            return Err(Refusal::Changed(format!("it merges into {} now, not {base}", if pr.base.is_empty() { "?" } else { &pr.base })));
        }
        if pr.checks.state != "passing" {
            return Err(Refusal::Changed(format!("its checks don't all pass now: {}", pr.checks_line())));
        }
        if let Some(h) = pr.had.as_ref().filter(|h| !h.gone.is_empty()) {
            return Err(Refusal::Changed(format!("a check it had is gone ({})", h.gone.join(", "))));
        }
    }
    if let Some(o) = g.needs_override
        && !override_failing
    {
        return Err(Refusal::NeedsOverride(o));
    }
    let method = method.unwrap_or_else(|| merge_method(bin, repo));
    let n = number.to_string();
    if let Some((.., still)) = own {
        still().map_err(Refusal::Changed)?;
    }
    gh(bin, &["pr", "merge", &n, "--repo", repo, &method, "--match-head-commit", &pr.head_sha]).map_err(|e| Refusal::Failed(format!("{e:#}")))?;
    if let Ok(v) = fetch(bin, repo, number) {
        apply_gh(&mut pr, &v);
    }
    Ok(pr)
}

// ---- the store ----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    prs: Vec<Pr>,
}

/// What changed, for whoever listens (the phones' `pr` event, the chat).
pub type OnChange = Box<dyn Fn(&str, &Pr) + Send + Sync>;

/// A PR merged (by mac, phone:<device>, or github for one its session
/// waited on): the daemon tells the session and the brain.
pub type OnMerged = Box<dyn Fn(&Pr, &str) + Send + Sync>;

/// A PR found just now, before it is shown: its review score (the daemon's:
/// its plan's prediction, and its own files), the validation its plan
/// gives it (none: no plan predicted it), and who depends on what it changes.
pub type OnScore = Box<dyn Fn(&Pr) -> crate::prscore::Scored + Send + Sync>;

/// Its session finished its turn on a PR without reporting these planned
/// checks (now marked not run): the daemon tells the session. False when it
/// wasn't told (it is gone, or there is nothing to ask for).
pub type OnUnreported = Box<dyn Fn(&Pr, &[crate::prscore::Check]) -> bool + Send + Sync>;
/// Who opened a PR (`opener` over the sessions here), given the one that
/// mentions it (empty: none). `only_it`: whether that one's own `gh pr create`
/// opened it, nobody else looked at (Some(it) if so).
pub type OnOwner = Box<dyn Fn(&Pr, &str, bool) -> Option<Claimant> + Send + Sync>;

/// How long a phone's merge token is good.
const TOKEN_MS: u64 = 2 * MIN;
/// A phone's confirmation: the PR's key, the device, the head commit, until when.
type Token = (String, String, String, u64);

/// PRs found while their session's turn went on, by session (`Prs::opened_mid_turn`).
type MidTurn = BTreeMap<String, Vec<(String, u64)>>;

/// The PRs the tower knows, kept in `prs.json`; the daemon's is the only one writing.
#[derive(Clone)]
pub struct Prs {
    path: PathBuf,
    gh: PathBuf,
    inner: Arc<Mutex<BTreeMap<String, Pr>>>,
    version: Arc<AtomicU64>,
    on_change: Arc<OnceLock<OnChange>>,
    on_merged: Arc<OnceLock<OnMerged>>,
    on_score: Arc<OnceLock<OnScore>>,
    on_unreported: Arc<OnceLock<OnUnreported>>,
    asks_when: Arc<OnceLock<Box<dyn Fn() -> bool + Send + Sync>>>,
    on_owner: Arc<OnceLock<OnOwner>>,
    /// Phone confirmations: token → (key, device, head sha, until).
    tokens: Arc<Mutex<BTreeMap<String, Token>>>,
    /// PRs found while their session was in a turn (`opened_mid_turn`), by
    /// session: that turn's end is on them, as if it had named them.
    mid_turn: Arc<Mutex<MidTurn>>,
    /// Chat entries are written to the history (the daemon's; tests keep none).
    chat: bool,
}

pub fn path_in(ui_dir: &Path) -> PathBuf {
    ui_dir.join("prs.json")
}

/// What `prs.json` holds, for readers (the orb).
pub fn load_from(ui_dir: &Path) -> BTreeMap<String, Pr> {
    let f: File = std::fs::read_to_string(path_in(ui_dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    f.prs.into_iter().map(|p| (p.key(), p)).collect()
}

/// The daemon's store, once it runs (the asks' turn ends report to it).
static DAEMON: OnceLock<Prs> = OnceLock::new();

pub fn daemon() -> Option<&'static Prs> {
    DAEMON.get()
}

const MIN: u64 = 60_000;

/// When a PR is due to be looked at again (None: never).
pub fn next_check(pr: &Pr) -> Option<u64> {
    if pr.settled {
        return None;
    }
    if !pr.open() {
        // Closed: once more, a minute on (GitHub's final word), then never.
        return Some(pr.closed_ms.unwrap_or(pr.checked_ms) + MIN);
    }
    let age = pr.checked_ms.saturating_sub(pr.found_ms);
    // One that waits for the user's merge is often merged on GitHub: looked at every 30 s, however old.
    let every = if pr.waiting {
        MIN / 2
    } else if age > 3 * 24 * 60 * MIN {
        15 * MIN
    } else if pr.checks.state == "pending" || pr.mergeable == "unknown" {
        MIN / 2
    } else {
        3 * MIN / 2
    };
    Some(pr.checked_ms + every)
}

impl Prs {
    pub fn at(path: PathBuf, gh: PathBuf) -> Prs {
        // The first one's (the daemon's): what workflows a repo switched off is asked with it.
        let _ = GH.set(gh.clone());
        let f: File = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Prs {
            path,
            gh,
            // One its reviewer agreed to waits for the user's merge (a store from before that rule, too).
            inner: Arc::new(Mutex::new(f.prs.into_iter().map(|p| (p.key(), waits_once_agreed(p))).collect())),
            version: Arc::default(),
            on_change: Arc::default(),
            on_merged: Arc::default(),
            on_score: Arc::default(),
            on_unreported: Arc::default(),
            asks_when: Arc::default(),
            on_owner: Arc::default(),
            tokens: Arc::default(),
            mid_turn: Arc::default(),
            chat: false,
        }
    }

    /// The daemon's: `prs.json` in the UI folder, the real `gh`, chat entries on.
    pub fn open_daemon() -> Prs {
        let mut p = Prs::at(path_in(&crate::config::ui_dir()), gh_bin());
        p.chat = true;
        let _ = DAEMON.set(p.clone());
        p
    }

    pub fn on_change(&self, f: OnChange) {
        let _ = self.on_change.set(f);
    }

    pub fn on_merged(&self, f: OnMerged) {
        let _ = self.on_merged.set(f);
    }

    /// How a PR found from now on is scored, before it is shown.
    pub fn on_score(&self, f: OnScore) {
        let _ = self.on_score.set(f);
    }

    /// How the session that opened a PR is found (else it is the one that names it).
    pub fn on_owner(&self, f: OnOwner) {
        let _ = self.on_owner.set(f);
    }

    /// Whether the tower merges on what a session says of its own checks now (`ask_validation`).
    pub fn asks_when(&self, f: Box<dyn Fn() -> bool + Send + Sync>) {
        let _ = self.asks_when.set(f);
    }

    /// Who is told when a session finished its turn on a PR with planned checks unreported.
    pub fn on_unreported(&self, f: OnUnreported) {
        let _ = self.on_unreported.set(f);
    }

    /// Who depends on what it changes, read again (at a new head commit).
    #[cfg(test)]
    pub fn set_impact(&self, k: &str, impact: Option<crate::impact::Impact>) {
        self.change(k, |pr| set(&mut pr.impact, impact));
    }

    /// A break found by compiling, type-checking or running the dependents'
    /// tests, or that its reviewer found none (`tower impact`; who may say
    /// so: `daemon::may_report`). The PR as it is now.
    pub fn report_impact(&self, k: &str, verdict: &str, text: &str, by: &str) -> Result<Pr> {
        self.try_change(k, |pr| impact_onto(pr, verdict, text, &[], by).map(|_| true))
    }

    /// Nothing that uses it breaks once the PRs `with` are in, its reviewer
    /// says (`tower impact <pr> adapted --by <pr>`): the tower merges those first.
    pub fn report_adapted(&self, k: &str, text: &str, with: &[String], by: &str) -> Result<Pr> {
        self.try_change(k, |pr| impact_onto(pr, "adapted", text, with, by).map(|_| true))
    }

    /// The PRs it goes in with, and whether its dev works (what is broken
    /// there, and that hold when the user let it go), as of this look.
    pub fn set_behind(&self, k: &str, behind: Option<crate::into_dev::Behind>, (dev_broken, dev_held): (&str, &str), undoes: &str) {
        self.change(k, |pr| {
            let was = set(&mut pr.behind, behind);
            set(&mut pr.dev_broken, dev_broken.to_string()) | set(&mut pr.dev_held, dev_held.to_string()) | set(&mut pr.undoes, undoes.to_string()) | was
        });
    }

    /// What goes out with it, a release PR, as GitHub and the record say now.
    pub fn set_goes_out(&self, k: &str, out: crate::to_prod::GoesOut) {
        self.change(k, |pr| set(&mut pr.goes_out, Some(out)));
    }

    /// Its session reported its checks that long ago.
    #[cfg(test)]
    pub fn reported_ago(&self, k: &str, ms: u64) {
        self.change(k, |pr| {
            pr.validation.iter_mut().flat_map(|v| v.checks.iter_mut()).for_each(|c| c.at_ms = c.at_ms.map(|t| t - ms));
            true
        })
        .unwrap();
    }

    /// Its session reports one of its planned checks (`tower validate`):
    /// passed, failed or not run, with its evidence. The PR as it is now.
    pub fn report_check(&self, k: &str, check: &str, status: &str, proof: &str, by: &str) -> Result<Pr> {
        self.try_change(k, |pr| {
            if crate::prod_ask::is_look(pr, check) {
                return crate::prod_ask::report(pr, status, proof, by, crate::history::now_ms()).map(|_| true);
            }
            if !pr.open() && status.to_lowercase().replace('-', "_").starts_with("after") {
                bail!("{k} is {}: run it on dev now, and report it passed, failed or not-run", pr.state);
            }
            // No plan predicted it: the session's own checks (what it ran, with its evidence).
            if pr.score.as_ref().is_none_or(|s| s.planned.is_none()) {
                pr.validation.get_or_insert_with(Default::default).report_own(check, status, proof, by, crate::history::now_ms())?;
            } else {
                let Some(v) = pr.validation.as_mut() else { bail!("{k} has no planned checks") };
                // A check of another of its plan's PRs: it may have taken the wrong prediction, and can say which it is.
                v.report(check, status, proof, by, crate::history::now_ms()).map_err(|e| {
                    let planned = pr.score.as_ref().and_then(|s| s.planned.clone()).unwrap_or_default();
                    let (plan, n) = planned.split_once('#').unwrap_or((planned.as_str(), "?"));
                    anyhow::anyhow!("{e:#}. {k} is plan {plan}'s PR {n}; if it is another PR of that plan, say which: tower validate {k} --predicted {plan}:<n>")
                })?;
            }
            Ok(true)
        })
    }

    /// The plan's prediction it is (`planned`, `p6#3`) and the checks it
    /// plans (`tower plan remap`), or neither. Results reported on it before
    /// for the same checks stay. The PR as it is now.
    pub fn set_planned(&self, k: &str, planned: Option<String>, validation: Option<crate::prscore::Validation>) -> Option<Pr> {
        self.change(k, |pr| {
            planned_onto(pr, planned, validation);
            true
        })
    }

    /// The plan that predicted open PR `k` (`planned`, `p6#3`) now plans
    /// these checks for it: a revision added, changed or dropped some since
    /// the PR took its prediction. Results reported for the same checks
    /// stay, and the new ones can be reported (`tower validate`). The PR
    /// when that changed anything; none when it is closed, unknown, took
    /// another prediction (or none), or had them all already.
    pub fn follow_plan(&self, k: &str, planned: &str, validation: crate::prscore::Validation) -> Option<Pr> {
        let mut followed = false;
        let pr = self.change(k, |pr| {
            if !pr.open() || pr.score.as_ref().and_then(|s| s.planned.as_deref()) != Some(planned) {
                return false;
            }
            let was = pr.clone();
            planned_onto(pr, Some(planned.to_string()), Some(validation));
            followed = pr.validation != was.validation || pr.score != was.score;
            if followed {
                let ids = |p: &Pr| p.validation.as_ref().map(|v| v.checks.iter().map(|c| c.id.clone()).collect::<Vec<_>>().join(",")).unwrap_or_default();
                eprintln!("[prs] {k}: its plan ({planned}) plans checks {} now (it had {})", ids(pr), ids(&was));
            }
            followed
        })?;
        followed.then_some(pr)
    }

    /// The user merged `key` (from the Mac panel or a phone): GitHub is
    /// asked, and when it says merged, the chip moves and the session and the
    /// brain are told (`on_merged`), once.
    pub fn report_merged(&self, k: &str, by: &str) -> Option<Pr> {
        let pr = self.merged(k, by)?;
        if let Some(f) = self.on_merged.get() {
            f(&pr, by);
        }
        Some(pr)
    }

    pub fn gh(&self) -> &Path {
        &self.gh
    }

    /// Its review as it stands now (`crate::reviews`): the chip, the merge
    /// card and the phones follow. Nothing when it is the same.
    pub fn set_review(&self, k: &str, review: Option<crate::reviews::Brief>) {
        self.change(k, |pr| set(&mut pr.review, review));
    }

    /// Its review score as it stands now (read again at a new head commit).
    #[cfg(test)]
    pub fn set_score(&self, k: &str, score: Option<crate::prscore::Score>) {
        self.change(k, |pr| set(&mut pr.score, score));
    }

    /// Its description's summary, made (`crate::describe::summarize`).
    pub fn set_described(&self, k: &str, described: crate::describe::Described) {
        self.change(k, |pr| set(&mut pr.described, Some(described)));
    }

    /// Its fix as it goes (`crate::fixes`); None: done with.
    pub fn set_fix(&self, k: &str, fix: Option<crate::fixes::Fix>) {
        self.change(k, |pr| set(&mut pr.fix, fix));
    }

    /// It had no description, and its session was asked to write one.
    pub fn set_asked_body(&self, k: &str) {
        self.change(k, |pr| set(&mut pr.asked_body, true));
    }

    /// Its YouTrack ticket (`crate::youtrack`); None: forgotten (`tower youtrack remove`).
    pub fn set_ticket(&self, k: &str, ticket: Option<crate::youtrack::Ticket>) {
        self.change(k, |pr| set(&mut pr.ticket, ticket));
    }

    /// The tower's own merge of it, as it went.
    pub fn set_auto(&self, k: &str, auto: Option<crate::prscore::Auto>) {
        self.change(k, |pr| set(&mut pr.auto, auto));
    }

    /// Bumped at every change (the event stream's chat diff looks).
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    pub fn list(&self) -> Vec<Pr> {
        self.lock().values().cloned().collect()
    }

    pub fn map(&self) -> BTreeMap<String, Pr> {
        self.lock().clone()
    }

    pub fn get(&self, key: &str) -> Option<Pr> {
        self.lock().get(key).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Pr>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, all: &BTreeMap<String, Pr>) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let f = File { prs: all.values().cloned().collect() };
        // Written beside the watched folder, then moved in: the orb wakes once.
        // Its own name each time: stores in one process (the tests') never move each other's in.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let tmp = self.path.parent().and_then(Path::parent).unwrap_or(Path::new(".")).join(format!(".prs.json.{}.{n}", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&f).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    /// Stores `pr` as a look at GitHub has it, tells listeners (`op`: open,
    /// update, closed). What the tower itself keeps of it stays as it is in
    /// the store (`keep_own`): a look that began before that moved doesn't
    /// take it back.
    pub(crate) fn put(&self, mut pr: Pr, op: &str) {
        let pr = {
            let mut all = self.lock();
            if let Some(old) = all.get(&pr.key()) {
                keep_own(&mut pr, old);
            }
            self.keep(&mut all, pr)
        };
        self.tell(op, &pr);
    }

    /// `k` as `f` changes it, in one go under the store's lock: what is
    /// reported meanwhile (a break, a check, a hold) is never written over
    /// with a copy read before it. `f` says whether it changed anything, and
    /// asks nobody (the lock is held). Listeners hear of it after. The PR as
    /// it is now; None: the store doesn't have it.
    pub(crate) fn change(&self, k: &str, f: impl FnOnce(&mut Pr) -> bool) -> Option<Pr> {
        self.try_change(k, |pr| Ok(f(pr))).ok()
    }

    /// Each PR as `f` changes it, their file written once. (No listener hears of it.)
    pub(crate) fn change_each(&self, mut f: impl FnMut(&mut Pr) -> bool) -> usize {
        let mut all = self.lock();
        let n = all.values_mut().filter_map(|pr| f(pr).then_some(())).count();
        if n > 0 {
            self.save(&mut all);
        }
        n
    }

    /// `change`, with one that may refuse: nothing is changed then.
    fn try_change(&self, k: &str, f: impl FnOnce(&mut Pr) -> Result<bool>) -> Result<Pr> {
        let pr = {
            let mut all = self.lock();
            let was = all.get(k).with_context(|| format!("the tower doesn't know {k}"))?;
            let mut pr = was.clone();
            if !f(&mut pr)? {
                return Ok(was.clone());
            }
            self.keep(&mut all, pr)
        };
        self.tell("update", &pr);
        Ok(pr)
    }

    /// `pr` into the store (locked: `all`) and its file.
    fn keep(&self, all: &mut BTreeMap<String, Pr>, pr: Pr) -> Pr {
        if !pr.waiting && pr.agreed_at_head() {
            eprintln!("[prs] {}: its reviewer agreed at its head: it waits for the user's merge", pr.key());
        }
        let pr = waits_once_agreed(pr);
        all.insert(pr.key(), pr.clone());
        self.save(all);
        pr
    }

    fn tell(&self, op: &str, pr: &Pr) {
        self.version.fetch_add(1, Ordering::SeqCst);
        if let Some(f) = self.on_change.get() {
            f(op, pr);
        }
    }

    /// A session's turn ended mentioning these PRs: each one not known and
    /// open (GitHub asked now) becomes a chip, its chat entry written; each
    /// known and open one is marked waiting. Returns the open ones (for the
    /// line said to the user). `waiting`: the session finished its turn on
    /// them (or asked to merge).
    pub fn found(&self, found: &[(String, u64)], session: &str, name: &str, space: Option<&str>, waiting: bool) -> Vec<Pr> {
        self.found_as(found, session, name, space, waiting, false)
    }

    /// `found`, for PRs a session's turn mentions (what it said, what it
    /// printed): each one's session is the one that opened it (`on_owner`),
    /// not the one that mentions it; a known one a session here was shown to
    /// open is moved to it. One nobody here opened is no chip.
    pub fn mentioned(&self, found: &[(String, u64)], session: &str, name: &str, space: Option<&str>, waiting: bool) -> Vec<Pr> {
        self.found_as(found, session, name, space, waiting, true)
    }

    /// Open PRs whose session is not the one that opened them (`opener`
    /// over `sessions` shows another, by its `gh pr create` or its branch):
    /// moved to it. Their keys. A closed one is left as it was (its
    /// conversation may since go on in another terminal and space: what it
    /// was then stays).
    pub fn reown(&self, sessions: &[Claimant]) -> Vec<String> {
        let mut moved = vec![];
        for pr in self.list().into_iter().filter(Pr::open) {
            if let Some(o) = opener(&pr, None, sessions).filter(|o| o.address != pr.session) {
                moved.push(pr.key());
                self.own(pr, o);
            }
        }
        moved
    }

    /// The conversation of the session at `from` goes on at `to` (`name`, in
    /// `space`): its open PRs are `to`'s. A closed one stays as it was
    /// (what it was then stays, as in `reown`). Their keys.
    pub fn carry_over(&self, from: &str, to: &str, name: &str, space: Option<&str>) -> Vec<String> {
        let mut moved = vec![];
        for pr in self.list().into_iter().filter(|p| p.open() && p.session == from) {
            moved.push(pr.key());
            let o = Claimant { address: to.into(), name: if name.is_empty() { pr.name.clone() } else { name.into() }, space: space.map(String::from), ..Default::default() };
            self.own(pr, &o);
        }
        moved
    }

    fn own(&self, pr: Pr, o: &Claimant) {
        eprintln!("[prs] {}: opened by {} ({}), not {} ({})", pr.key(), o.address, o.name, pr.session, pr.name);
        self.change(&pr.key(), |pr| {
            (pr.session, pr.name) = (o.address.clone(), o.name.clone());
            if o.space.is_some() {
                pr.space = o.space.clone();
            }
            true
        });
    }

    /// It waits for the user, whether or not its session's turn ended on it:
    /// nobody else is left to bring it on.
    pub fn wait_for_user(&self, k: &str) {
        self.change(k, |pr| pr.open() && set(&mut pr.waiting, true));
    }

    fn found_as(&self, found: &[(String, u64)], session: &str, name: &str, space: Option<&str>, waiting: bool, mention: bool) -> Vec<Pr> {
        let now = crate::history::now_ms();
        let owner = self.on_owner.get().filter(|_| mention);
        let mut open = vec![];
        for (repo, n) in found {
            let k = key(repo, *n);
            if let Some(mut pr) = self.get(&k) {
                // Another's (as far as the tower knew): moved to this one if its own `gh pr create` opened it.
                if pr.open()
                    && pr.session != session
                    && let Some(o) = owner.and_then(|f| f(&pr, session, true))
                {
                    self.own(pr.clone(), &o);
                    pr = self.get(&k).unwrap_or(pr);
                }
                if pr.open() {
                    // Its session finished its turn on it: what it didn't report is not run (another's
                    // mention of it isn't that).
                    let mut unreported = vec![];
                    if waiting {
                        let done = self.change(&k, |pr| {
                            if !pr.open() {
                                return false;
                            }
                            if pr.session == session {
                                unreported = pr.validation.as_mut().map(|v| v.finished(now)).unwrap_or_default();
                            }
                            set(&mut pr.waiting, true) || !unreported.is_empty()
                        });
                        pr = done.unwrap_or(pr);
                    }
                    let ask = waiting && pr.session == session && unvalidated(&pr);
                    self.told_unreported(&pr, &unreported);
                    if ask {
                        self.ask_validation(&k);
                        pr = self.get(&k).unwrap_or(pr);
                    }
                    open.push(pr);
                }
                continue;
            }
            let mut pr = Pr {
                repo: repo.clone(),
                number: *n,
                session: session.into(),
                name: name.into(),
                space: space.map(String::from),
                waiting,
                found_ms: now,
                checked_ms: now,
                ..Default::default()
            };
            match fetch(&self.gh, repo, *n) {
                Ok(v) => apply_gh(&mut pr, &v),
                Err(e) => {
                    eprintln!("[prs] {k}: gh can't say ({e:#}); not shown");
                    continue;
                }
            }
            // A merged or closed PR it only mentions: no chip.
            if !pr.open() {
                continue;
            }
            // Its session is the one that opened it; one that only mentions it: no chip.
            if let Some(f) = owner {
                let Some(o) = f(&pr, session, false) else {
                    eprintln!("[prs] {k}: {session} ({name}) mentions it, but no session here opened it: not shown");
                    continue;
                };
                if o.address != session {
                    eprintln!("[prs] {k}: mentioned by {session} ({name}), opened by {} ({})", o.address, o.name);
                }
                (pr.session, pr.name, pr.space) = (o.address.clone(), o.name.clone(), o.space.clone().or(pr.space));
            }
            // Its review score, from the start (its plan's prediction, its own files).
            if let Some(f) = self.on_score.get() {
                let found = f(&pr);
                (pr.score, pr.validation, pr.impact) = (found.score, found.validation, found.impact);
            }
            // Found as its session finished its turn on it: none of its checks was reported.
            let unreported = if waiting { pr.validation.as_mut().map(|v| v.finished(now)).unwrap_or_default() } else { vec![] };
            let ask = waiting && unvalidated(&pr);
            eprintln!(
                "[prs] {k} by {} ({}): {} into {}, {}{}",
                pr.session,
                pr.name,
                pr.title,
                pr.base,
                pr.checks_line(),
                pr.score.as_ref().map(|s| format!("; {}", s.line)).unwrap_or_default()
            );
            if self.chat {
                crate::history::append(crate::history::Entry {
                    kind: "pr".into(),
                    id: Some(k.clone()),
                    session: Some(pr.session.clone()),
                    name: Some(pr.name.clone()).filter(|n: &String| !n.is_empty()),
                    space: pr.space.clone(),
                    text: pr.title.clone(),
                    ..Default::default()
                });
            }
            // It waits for the user only once its "open" has run, where its
            // review begins: a merge card made in between (another PR's
            // change syncing the cards while Herdr is asked for the
            // reviewer's terminal) asked a merge no review had seen, said it,
            // and stopped it seconds later.
            let waits = std::mem::replace(&mut pr.waiting, false);
            self.put(pr.clone(), "open");
            if waits && let Some(mut now) = self.get(&k).filter(|p| !p.waiting) {
                now.waiting = true;
                self.put(now.clone(), "update");
                pr = now;
            }
            self.told_unreported(&pr, &unreported);
            if ask {
                self.ask_validation(&k);
                pr = self.get(&k).unwrap_or(pr);
            }
            open.push(pr);
        }
        open
    }

    /// A PR a session opened where the tower couldn't see it (`tower pr
    /// track`): `session`'s, in `space`, waiting for the user's merge as if
    /// its turn had ended on it (so its merge card follows its review),
    /// with nothing said to the session (its checks aren't taken as
    /// unreported: it may still be at work on them). One the tower doesn't
    /// know is asked of GitHub now; one it knows as another's (or in another
    /// space) is moved. One merged already is kept for its space's release
    /// track only: no chip, no review, no merge card, never looked at again,
    /// nobody told it merged. The PR, and what was done: `tracked`,
    /// `recorded` (merged), `moved` or `already`.
    pub fn track(&self, repo: &str, n: u64, session: &str, name: &str, space: Option<&str>) -> Result<(Pr, &'static str)> {
        let k = key(repo, n);
        let how = match self.get(&k) {
            Some(pr) if !pr.open() && pr.state != "merged" => bail!("{k} is {}: only an open or merged PR is tracked", if pr.state.is_empty() { "closed" } else { &pr.state }),
            Some(pr) if pr.session == session && (space.is_none() || pr.space.as_deref() == space) => "already",
            Some(pr) => {
                let o = Claimant { address: session.into(), name: if name.is_empty() { pr.name.clone() } else { name.into() }, space: space.map(String::from).or(pr.space.clone()), ..Default::default() };
                self.own(pr, &o);
                "moved"
            }
            None if !self.found(&[(repo.to_string(), n)], session, name, space, false).is_empty() => "tracked",
            None => {
                let v = fetch(&self.gh, repo, n).with_context(|| format!("GitHub can't say what {k} is"))?;
                let state = v["state"].as_str().unwrap_or("").to_lowercase();
                if state != "merged" {
                    bail!("{k} is {}: only an open or merged PR is tracked", if state.is_empty() { "not a PR GitHub knows" } else { &state });
                }
                let now = crate::history::now_ms();
                let mut pr = Pr { repo: repo.into(), number: n, session: session.into(), name: name.into(), space: space.map(String::from), found_ms: now, checked_ms: now, ..Default::default() };
                apply_gh(&mut pr, &v);
                (pr.closed_ms, pr.merged_by, pr.settled) = (pr.merged_ms.or(Some(now)), Some("github".into()), true);
                self.put(pr, "update");
                "recorded"
            }
        };
        self.wait_for_user(&k);
        let pr = self.get(&k).context("it went from the store")?;
        eprintln!("[prs] {k}: {how} by hand, as {} ({})'s in {}", pr.session, pr.name, pr.space.as_deref().unwrap_or("no space"));
        Ok((pr, how))
    }

    /// PRs found while `session` was in a turn: its turn's end is on them
    /// (`take_mid_turn` hands them to it), as if it had named them.
    pub fn opened_mid_turn(&self, session: &str, found: &[(String, u64)]) {
        let mut m = self.mid_turn.lock().unwrap_or_else(|e| e.into_inner());
        let mine = m.entry(session.to_string()).or_default();
        for pr in found {
            if !mine.contains(pr) {
                mine.push(pr.clone());
            }
        }
    }

    /// The PRs found while `session`'s turn went on (`opened_mid_turn`), once: its turn ended.
    pub fn take_mid_turn(&self, session: &str) -> Vec<(String, u64)> {
        self.mid_turn.lock().unwrap_or_else(|e| e.into_inner()).remove(session).unwrap_or_default()
    }

    /// A low-risk PR into dev that no plan predicted waits for its merge with
    /// none of its session's own checks reported: the session is told once
    /// (empty `missing`: `on_unreported` sends `prscore::unvalidated_note`
    /// then), and its answer is waited for. At its turn's end on the PR, or
    /// at the auto-merge's next look when no turn end was seen (monitors
    /// left running, a Stop hook): 19 Dec, two agreed at 03:15 waited for
    /// the user until 09:45 because nobody had asked. True when it was told.
    pub fn ask_validation(&self, k: &str) -> bool {
        let Some(pr) = self.get(k).filter(unvalidated) else { return false };
        // The tower is starting: nobody can be asked yet, which is no answer. The next look asks.
        let Some(ask) = self.on_unreported.get() else { return false };
        // Nor while its answer would merge nothing (auto-merge off): it is asked once it would.
        if self.asks_when.get().is_some_and(|f| !f()) {
            return false;
        }
        eprintln!("[prs] {k}: no validation reported by its session: asking it once");
        let told = ask(&pr, &[]);
        // (Its session may have reported meanwhile.)
        self.change(k, |pr| {
            // (A free one may have read it already: `fresh_ask` said when.)
            pr.asked_validation = true;
            // Nobody to answer (its session is gone): nothing to wait for.
            pr.validation_wait_ms = if told && no_checks(pr) { crate::history::now_ms() } else { 0 };
            true
        });
        told
    }

    /// Its session answered, or didn't in time: its answer isn't waited for
    /// any more, and what is the user's by now gets its merge card.
    pub fn validation_waited(&self, k: &str, now: u64) {
        self.change(k, |pr| {
            let late = match pr.validation_told_ms {
                0 => now.saturating_sub(pr.validation_wait_ms) >= VALIDATION_QUEUED_MS,
                told => now.saturating_sub(told) >= VALIDATION_WAIT_MS,
            };
            if pr.validation_wait_ms == 0 || !late && no_checks(pr) {
                return false;
            }
            if no_checks(pr) {
                eprintln!("[prs] {k}: its session didn't say how it validated it in time: its review and its CI decide");
            }
            set(&mut pr.validation_wait_ms, 0)
        });
    }

    /// A check its head commit had is gone for good (`Had`), as GitHub says
    /// once more: what is left isn't merged on, the PR is the user's.
    pub fn checks_waited(&self, k: &str, now: u64) {
        let due = |p: &Pr| p.open() && p.had.as_ref().is_some_and(|h| h.due(now));
        if !self.get(k).is_some_and(|p| due(&p)) {
            return;
        }
        self.poll(k);
        self.change(k, |pr| {
            let still = pr.error.is_none() && due(pr);
            let Some(h) = pr.had.as_mut().filter(|_| still) else { return false };
            eprintln!("[prs] {k}: {} didn't come back: the user's to merge", h.gone.join(", "));
            set(&mut h.late, true)
        });
    }

    /// The sessions of these PRs are asked what prod still needs of them by
    /// the note `note` (`crate::prod_ask`), going in at `now`. 0: it doesn't go
    /// in after all, and they weren't asked.
    pub fn asked_for_prod(&self, keys: &[String], note: &str, now: u64) {
        for k in keys {
            self.change(k, |pr| {
                let f = pr.for_prod.get_or_insert_with(Default::default);
                let was = f.clone();
                (f.asked_ms, f.note) = (now, if now == 0 { String::new() } else { note.into() });
                *f != was
            });
        }
    }

    /// The question how `key`'s PR was validated (`ASK_KEY`) as it goes in to
    /// its session: its answer is waited for from now, or nothing is asked,
    /// when the PR closed or was reported on while it waited in the queue
    /// (19 Dec: two sessions were asked 9 and 16 minutes after the user had merged).
    pub fn fresh_ask(&self, key: &str) -> Result<(), String> {
        let k = key.strip_prefix(ASK_KEY).unwrap_or(key);
        self.try_change(k, |pr| {
            if !pr.open() {
                bail!("{k} is {} already", pr.state);
            }
            if !no_checks(pr) {
                bail!("its session reported on {k} meanwhile");
            }
            Ok(set(&mut pr.validation_told_ms, crate::history::now_ms()))
        })
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
    }

    /// Its reviewer ruled on one of its flags (`tower review flag`): kept
    /// beside its score, which is read again at every look. The PR as it is now.
    pub fn rule(&self, k: &str, text: &str, by: &str) -> Result<Pr> {
        self.try_change(k, |pr| {
            let r = crate::into_dev::read_ruling(pr, text, by, crate::history::now_ms())?;
            eprintln!("[prs] {k}: {} is {} ({by}): {}", r.kind, if r.real { "real" } else { "cleared" }, r.reason);
            // The latest one of a kind at a commit; those of earlier commits stay, as the record.
            pr.rulings.retain(|x| !(x.kind == r.kind && x.sha == r.sha));
            pr.rulings.push(r);
            Ok(true)
        })
    }

    /// What the reviewer of a release says of it that no diff shows (`tower
    /// review release`, `crate::own_release`). It decides nothing. The PR as it is now.
    pub fn say_of_release(&self, k: &str, text: &str, by: &str) -> Result<Pr> {
        self.try_change(k, |pr| {
            let r = crate::own_release::read_sheet(pr, text, by, crate::history::now_ms())?;
            eprintln!("[prs] {k}: its reviewer ({by}) says {}", r.reason);
            pr.rulings.retain(|x| !(x.kind == r.kind && x.sha == r.sha));
            pr.rulings.push(r);
            Ok(true)
        })
    }

    /// Its reviewer says a check put off until dev could have run before the
    /// merge (`tower review holds`): not run, and holding the merge again.
    pub fn holds_after_all(&self, k: &str, check: &str, why: &str, by: &str) -> Result<Pr> {
        self.try_change(k, |pr| {
            let Some(c) = pr.validation.iter_mut().flat_map(|v| v.checks.iter_mut()).find(|c| c.on_dev() && c.id.eq_ignore_ascii_case(check.trim())) else {
                bail!("{k} has no check {check:?} left for dev (tower validate {k} shows its checks)");
            };
            (c.status, c.when, c.overruled) = (crate::prscore::NOT_RUN.into(), String::new(), why.trim().into());
            (c.proof, c.by, c.at_ms) = (format!("{} ({})", crate::prscore::OVERRULED, why.trim()), by.into(), Some(crate::history::now_ms()));
            Ok(true)
        })
    }

    /// The user's hold on its merge, or that it is over (None).
    pub fn set_held(&self, k: &str, held: Option<crate::into_dev::Held>) -> Option<Pr> {
        self.change(k, |pr| set(&mut pr.held, held))
    }

    /// Where its checks on dev stand after its merge.
    pub fn set_follow(&self, k: &str, follow: crate::into_dev::Follow) {
        self.change(k, |pr| set(&mut pr.follow, Some(follow)));
    }

    fn told_unreported(&self, pr: &Pr, unreported: &[crate::prscore::Check]) {
        if unreported.is_empty() {
            return;
        }
        eprintln!("[prs] {}: {} planned check(s) not reported when its session finished: not run", pr.key(), unreported.len());
        if let Some(f) = self.on_unreported.get() {
            f(pr, unreported);
        }
    }

    /// The queue is being looked at (a window opened, a phone asked): the
    /// PRs that wait for a merge are looked at again now, in the background,
    /// so one merged on GitHub leaves the queue at once. At most every 15 s.
    pub fn look_now(&self) {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = crate::history::now_ms();
        if now.saturating_sub(LAST.load(Ordering::Relaxed)) < 15_000 {
            return;
        }
        LAST.store(now, Ordering::Relaxed);
        let keys: Vec<String> = self.lock().values().filter(|p| p.open() && p.waiting && !p.settled).map(Pr::key).collect();
        if keys.is_empty() {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            for k in keys {
                me.poll(&k);
            }
        });
    }

    /// A PR as it is, straight into the store (tests).
    #[cfg(test)]
    pub fn insert_for_test(&self, pr: Pr) {
        self.put(pr, "open");
    }

    /// The PRs due a look now.
    pub fn due(&self, now: u64) -> Vec<String> {
        self.lock().values().filter(|p| next_check(p).is_some_and(|t| t <= now)).map(Pr::key).collect()
    }

    /// Looks at one PR again. Returns it when it closed just now (merged
    /// elsewhere, or closed), for the daemon to tell the session (`waiting`
    /// as it was before it closed).
    pub fn poll(&self, k: &str) -> Option<Pr> {
        let mut pr = self.get(k)?;
        let before = pr.clone();
        let now = crate::history::now_ms();
        pr.checked_ms = now;
        match fetch(&self.gh, &pr.repo, pr.number) {
            Ok(v) => {
                apply_gh(&mut pr, &v);
                pr.error = None;
            }
            Err(e) => pr.error = Some(format!("{e:#}")),
        }
        let closed_now = before.open() && !pr.open() && pr.error.is_none();
        if closed_now {
            pr.closed_ms = Some(now);
            pr.waiting = false;
            if pr.state == "merged" && pr.merged_by.is_none() {
                pr.merged_by = Some("github".into());
            }
        } else if !before.open() {
            // The look once more after it closed.
            pr.settled = true;
        }
        let changed = strip(&pr) != strip(&before);
        let op = if closed_now { "closed" } else { "update" };
        if changed || closed_now {
            self.put(pr.clone(), op);
        } else {
            // Only when it was looked at changed: saved, nobody told.
            let mut all = self.lock();
            if let Some(old) = all.get(&pr.key()) {
                keep_own(&mut pr, old);
            }
            all.insert(pr.key(), pr.clone());
            self.save(&all);
        }
        // Merged on GitHub while its session waited on it: told as a merge.
        if closed_now
            && pr.state == "merged"
            && before.waiting
            && let Some(f) = self.on_merged.get()
        {
            f(&Pr { waiting: true, ..pr.clone() }, "github");
        }
        // As it was just now: whether its session was waiting on it.
        closed_now.then_some(Pr { waiting: before.waiting, ..pr })
    }

    /// Merged by the user (`by`: mac, phone:<device>): GitHub is asked; when
    /// it says merged, the chip moves and the PR is returned (once: a
    /// second report of the same merge returns None).
    pub fn merged(&self, k: &str, by: &str) -> Option<Pr> {
        let mut pr = self.get(k)?;
        if !pr.open() {
            return None;
        }
        let v = fetch(&self.gh, &pr.repo, pr.number).ok()?;
        apply_gh(&mut pr, &v);
        if pr.state != "merged" {
            return None;
        }
        let now = crate::history::now_ms();
        pr.checked_ms = now;
        pr.closed_ms = Some(now);
        pr.waiting = false;
        pr.merged_by = Some(by.into());
        self.put(pr.clone(), "closed");
        Some(pr)
    }

    /// A phone's confirmation: the PR as GitHub has it now, the gate, and a
    /// token for `device` to merge it with, good for two minutes and for
    /// this head commit only.
    pub fn confirm(&self, k: &str, device: &str) -> Result<(String, Pr, Gate, String)> {
        let mut pr = self.get(k).context("no such PR")?;
        let v = fetch(&self.gh, &pr.repo, pr.number)?;
        apply_gh(&mut pr, &v);
        pr.checked_ms = crate::history::now_ms();
        self.put(pr.clone(), "update");
        let g = gate(&pr);
        let method = merge_method(&self.gh, &pr.repo).trim_start_matches("--").to_string();
        // (Last: how old it is says how long its button can have been there, `token_age`.)
        let token = token();
        let until = crate::history::now_ms() + TOKEN_MS;
        let mut t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let now = crate::history::now_ms();
        t.retain(|_, (_, _, _, u)| *u > now);
        t.insert(token.clone(), (k.into(), device.into(), pr.head_sha.clone(), until));
        Ok((token, pr, g, method))
    }

    /// How long ago a phone got this token: the button it confirms with can't have been there for longer.
    pub fn token_age(&self, token: &str) -> Option<u64> {
        let t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        t.get(token).map(|(.., until)| (crate::history::now_ms() + TOKEN_MS).saturating_sub(*until))
    }

    /// Takes a phone's token (once): the head commit it was given for.
    pub fn take_token(&self, token: &str, k: &str, device: &str) -> Option<String> {
        let mut t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let (key, dev, sha, until) = t.remove(token)?;
        (key == k && dev == device && until > crate::history::now_ms()).then_some(sha)
    }
}

/// A report on what `pr` breaks (`Prs::report_impact`) onto it, and onto its score.
fn impact_onto(pr: &mut Pr, verdict: &str, text: &str, with: &[String], by: &str) -> Result<()> {
    let head = pr.head_sha.clone();
    let impact = pr.impact.get_or_insert_with(Default::default);
    // What the search said before it: the words of its breaking reason in a score from before that was marked.
    let said = impact.score().reasons.into_iter().next();
    impact.report(verdict, text, by, &head, crate::history::now_ms())?;
    if let Some(r) = impact.reports.last_mut() {
        r.with = with.to_vec();
    }
    // A clean check at its head clears what the search by name found, in its score too.
    if verdict_is_clean(verdict) && impact.cleared().is_some() {
        pr.score = pr.score.as_ref().map(|s| crate::prscore::without_impact(s, said.as_deref()));
    }
    // A break makes it a breaking change in its score too.
    if impact.breaks() {
        let more = impact.score();
        pr.score = Some(crate::prscore::union(&pr.score.clone().unwrap_or_default(), &more));
    }
    Ok(())
}

/// `new` in `slot`: whether that is a change.
fn set<T: PartialEq>(slot: &mut T, new: T) -> bool {
    let changed = *slot != new;
    *slot = new;
    changed
}

/// The plan's prediction `planned` and the checks it plans onto `pr` (or
/// neither): what was reported before for the same check stays, the same
/// id saying the same thing, or the same thing renumbered (a check put in
/// ahead of it). A check reworded, or another under its old id, is
/// reported anew: a result never vouches for what it didn't run.
fn planned_onto(pr: &mut Pr, planned: Option<String>, validation: Option<crate::prscore::Validation>) {
    let had = pr.validation.take();
    let same = |o: &crate::prscore::Check, c: &crate::prscore::Check| o.what.trim() == c.what.trim();
    pr.validation = validation.map(|mut v| {
        for c in v.checks.iter_mut() {
            let reported = had.iter().flat_map(|h| h.checks.iter()).filter(|o| o.status != crate::prscore::PLANNED);
            let found = reported.clone().find(|o| o.id == c.id && same(o, c)).or_else(|| reported.clone().find(|o| same(o, c)));
            if let Some(o) = found {
                (c.status, c.proof, c.by, c.at_ms) = (o.status.clone(), o.proof.clone(), o.by.clone(), o.at_ms);
                if o.on_dev() || o.overruled() {
                    (c.when, c.overruled) = (o.when.clone(), o.overruled.clone());
                }
            }
        }
        v
    });
    let mut score = pr.score.clone().unwrap_or_default();
    score.planned = planned;
    pr.score = Some(score);
}

/// `pr`, waiting for the user's merge once its reviewer agreed at its head
/// (`Pr::agreed_at_head`): its merge card follows the agreement, whether or
/// not its session's turn's end on it was seen.
fn waits_once_agreed(mut pr: Pr) -> Pr {
    pr.waiting |= pr.agreed_at_head();
    pr
}

/// The tower's own fields of `old` onto `pr` (a look at GitHub knows none of them).
fn keep_own(pr: &mut Pr, old: &Pr) {
    pr.review = old.review.clone();
    pr.score = old.score.clone();
    pr.auto = old.auto.clone();
    pr.validation = old.validation.clone();
    pr.impact = old.impact.clone();
    pr.described = old.described.clone();
    pr.asked_body = old.asked_body;
    (pr.asked_validation, pr.validation_wait_ms, pr.validation_told_ms) = (old.asked_validation, old.validation_wait_ms, old.validation_told_ms);
    pr.rulings = old.rulings.clone();
    (pr.behind, pr.dev_broken, pr.dev_held, pr.undoes) = (old.behind.clone(), old.dev_broken.clone(), old.dev_held.clone(), old.undoes.clone());
    pr.held = old.held.clone();
    pr.follow = old.follow.clone();
    pr.for_prod = old.for_prod.clone();
    pr.goes_out = old.goes_out.clone();
    pr.fix = old.fix.clone();
    pr.ticket = old.ticket.clone();
    // Whose it is, and that it waits for the user: a turn's end during a look isn't lost with it.
    (pr.session, pr.name, pr.space) = (old.session.clone(), old.name.clone(), old.space.clone());
    pr.waiting |= pr.open() && old.waiting;
}

/// A PR without when and whether it is looked at: what the chip shows.
fn strip(p: &Pr) -> Pr {
    Pr { checked_ms: 0, settled: false, ..p.clone() }
}

fn token() -> String {
    let mut b = [0u8; 16];
    if getrandom(&mut b).is_err() {
        let n = crate::history::now_ms() ^ (std::process::id() as u64) << 32;
        b[..8].copy_from_slice(&n.to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn getrandom(buf: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(buf)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 14 Nov: a card of four PRs, two of them drafts, said "Merge both".
    /// Its button names what it merges, and each left out says why.
    #[test]
    fn a_merge_names_its_prs_and_why_one_is_left_out() {
        assert_eq!(numbers(&[839]), "#839");
        assert_eq!(numbers(&[839, 842]), "#839 and #842");
        assert_eq!(numbers(&[1, 2, 3]), "#1, #2 and #3");
        assert_eq!(merge_what(&[839, 842], 4), "#839 and #842");
        assert_eq!(merge_what(&[839, 842], 2), "#839 and #842", "both: named, never \"both\"");
        assert_eq!(merge_what(&[1, 2, 3, 4], 4), "all 4");
        assert_eq!(merge_what(&[1, 2, 3], 4), "#1, #2 and #3");
        assert_eq!(merge_what(&[1, 2, 3, 4, 5], 7), "5 of 7");
        assert_eq!(held_back(Some("It's a draft: mark it ready for review first."), false).as_deref(), Some("it's a draft"));
        assert_eq!(held_back(Some("It has conflicts with dev: they need resolving first."), true).as_deref(), Some("it has conflicts with dev"));
        assert_eq!(held_back(Some("GitHub hasn't said where it stands yet."), false).as_deref(), Some("GitHub hasn't said where it stands yet"));
        assert_eq!(held_back(None, true).as_deref(), Some("its checks fail"));
        assert_eq!(held_back(None, false), None);
    }

    /// 13 Nov: "My PR #1398 is still waiting for your merge" became a card
    /// of its own beside #1398's merge card. A number names the PR the tower
    /// knows: the session's own, else its space's; never a guess between two.
    #[test]
    fn a_pr_named_only_by_its_number_is_the_one_the_tower_knows() {
        let pr = |repo: &str, n: u64, session: &str, space: &str, state: &str| Pr {
            repo: repo.into(),
            number: n,
            session: session.into(),
            space: Some(space.into()),
            state: state.into(),
            ..Default::default()
        };
        let all = vec![
            pr("eyzhub/eyz-mediaroom-serverless", 1398, "t139", "ticket-phishing-audit", "open"),
            pr("eyzhub/eyzflow", 836, "t138", "ticket-phishing-audit", "open"),
            pr("eyzhub/eyzflow", 1398, "t7h", "b2c", "open"),
            pr("eyzhub/eyz-mediaroom-serverless", 1392, "t12v", "search-llm", "merged"),
            pr("acme/web", 12, "t1", "shop", "open"),
            pr("acme/api", 12, "t2", "shop", "open"),
        ];
        let mr = |n: u64| ("eyzhub/eyz-mediaroom-serverless".to_string(), n);
        assert_eq!(named_in(&all, "My PR #1398 is still waiting for your merge.", "t139", Some("ticket-phishing-audit")), [mr(1398)], "its own");
        assert_eq!(named_in(&all, "#836 is approved and waiting for you to merge.", "t139", Some("Ticket-Phishing-Audit")), [("eyzhub/eyzflow".to_string(), 836)], "its space's");
        assert!(named_in(&all, "Merge PR 1392 into dev", "t12v", Some("search-llm")).is_empty(), "merged: no card waits for it");
        assert!(named_in(&all, "Please merge #12.", "t9", Some("shop")).is_empty(), "two in the space: no guess");
        assert_eq!(named_in(&all, "Please merge #12.", "t2", Some("shop")), [("acme/api".to_string(), 12)], "but its own is its own");
        assert!(named_in(&all, "Please merge #999.", "t139", Some("ticket-phishing-audit")).is_empty());
    }

    #[test]
    fn finds_pr_links_in_what_a_session_says_and_prints() {
        let said = "Opened [PR #1250](https://github.com/eyzhub/eyz-mediaroom-serverless/pull/1250) into main. \
                    Also see https://github.com/eyzhub/eyzflow-chat-sdk/pull/88/files and again \
                    https://github.com/eyzhub/eyz-mediaroom-serverless/pull/1250. Not a PR: https://github.com/eyzhub/x/issues/3, \
                    github.com/a/b/pull/ and https://github.com/eyzhub/eyz-mediaroom-serverless/actions/runs/42645505320.";
        assert_eq!(links(said), vec![("eyzhub/eyz-mediaroom-serverless".to_string(), 1250), ("eyzhub/eyzflow-chat-sdk".to_string(), 88)]);
    }

    #[test]
    fn a_turns_text_is_what_it_said_and_printed_since_its_prompt() {
        let lines = [
            json!({"type":"user","message":{"content":"earlier prompt"}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"old https://github.com/o/r/pull/1"}]}}),
            json!({"type":"user","message":{"content":[{"type":"text","text":"open the PR"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Bash","input":{"command":"gh pr list --state open"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"https://github.com/o/r/pull/3\nhttps://github.com/o/r/pull/4"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"u2","name":"Bash","input":{"command":"git push && gh pr create --base dev --fill"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u2","content":[{"type":"text","text":"https://github.com/o/r/pull/7\n"}]}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"PR is open."}]}}),
        ];
        let jsonl: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let t = turn_text(&jsonl);
        // The PR it created, not the ones `gh pr list` showed, nor the earlier turn's.
        assert_eq!(links(&t), vec![("o/r".to_string(), 7)], "{t}");
        assert!(t.contains("PR is open."));
    }

    fn gh_json(state: &str, mergeable: &str, checks: Value) -> Value {
        json!({
            "number": 12, "title": "release: tickets", "url": "https://github.com/o/app/pull/12", "state": state, "isDraft": false,
            "mergeable": mergeable, "baseRefName": "main", "headRefName": "dev", "headRefOid": "abc123", "statusCheckRollup": checks,
        })
    }

    /// eyzflow's Verify workflow is switched off (by the user's word, `gh
    /// workflow disable`), but PRs #990-#993 still carry its runs that failed
    /// in the billing outage. A switched-off workflow's runs are no check of a
    /// PR: not failing, not missing, nothing that holds its merge. In a repo
    /// where Verify runs, its failure still counts.
    #[test]
    fn a_switched_off_workflows_runs_are_no_check_of_a_pr() {
        let run = |workflow: &str, name: &str, conclusion: &str| json!({"__typename":"CheckRun","name":name,"workflowName":workflow,"status":"COMPLETED","conclusion":conclusion,"startedAt":"2026-11-19T18:33:00Z"});
        let rollup993 = json!([
            run("Verify", "verify", "FAILURE"),
            {"__typename":"StatusContext","context":"Vercel – eyzflow","state":"SUCCESS","startedAt":"2026-11-19T18:34:00Z"},
            {"__typename":"StatusContext","context":"Vercel Preview Comments","state":"SUCCESS","startedAt":"2026-11-19T18:34:00Z"},
            run("Vercel Security Review", "review", "SUCCESS"),
        ]);
        let gh = |repo: &str| {
            let mut v = gh_json("OPEN", "MERGEABLE", rollup993.clone());
            v["url"] = json!(format!("https://github.com/{repo}/pull/993"));
            v["baseRefName"] = json!("dev");
            v
        };
        set_disabled_workflows("eyzhub/eyzflow", &["Verify"]);
        let mut pr = Pr { repo: "eyzhub/eyzflow".into(), number: 993, ..Default::default() };
        apply_gh(&mut pr, &gh("eyzhub/eyzflow"));
        assert_eq!((pr.checks.state.as_str(), pr.checks.passed, pr.checks.total, pr.checks.failing.len()), ("passing", 3, 3, 0), "{:?}", pr.checks);
        assert_eq!(pr.checks.off, ["Verify"], "named, so the card can say it isn't counted");
        let g = gate(&pr);
        assert!(g.blocked.is_none() && g.needs_override.is_none(), "{g:?}");
        assert_eq!(pr.checks_line(), "checks passing (Verify switched off, not counted)");
        // Auto-merge: no check that holds it (it waits on the rest as for any PR).
        assert!(!matches!(crate::prscore::auto_path(&pr, true), crate::prscore::Path::Yours(w) if w.contains("checks fail") || w.contains("no checks")));
        // Where Verify still runs, its failure counts.
        let mut other = Pr { repo: "eyzhub/eyz-mediaroom-serverless".into(), number: 1601, ..Default::default() };
        apply_gh(&mut other, &gh("eyzhub/eyz-mediaroom-serverless"));
        assert_eq!((other.checks.state.as_str(), other.checks.failing.as_slice(), other.checks.off.is_empty()), ("failing", &["Verify / verify".to_string()][..], true));
        assert!(gate(&other).needs_override.is_some());
        // Only Verify ran, and it is switched off: no checks at all, not a failing one.
        set_disabled_workflows("eyzhub/only-verify", &["verify"]);
        let mut only = Pr { repo: "eyzhub/only-verify".into(), number: 1, ..Default::default() };
        apply_gh(&mut only, &{ let mut v = gh("eyzhub/only-verify"); v["statusCheckRollup"] = json!([run("Verify", "verify", "FAILURE")]); v });
        assert_eq!((only.checks.state.as_str(), only.checks.off.as_slice()), ("none", &["Verify".to_string()][..]));
    }

    #[test]
    fn checks_roll_up_to_each_checks_latest_run() {
        let run = |name: &str, status: &str, conclusion: &str, at: &str| {
            json!({"__typename":"CheckRun","name":name,"workflowName":"CI","status":status,"conclusion":conclusion,"startedAt":at})
        };
        // A failed run, then the same check re-run and passing: passing.
        let c = rollup(&json!([run("test", "COMPLETED", "FAILURE", "2026-11-09T10:00:00Z"), run("test", "COMPLETED", "SUCCESS", "2026-11-09T11:00:00Z")]));
        assert_eq!((c.state.as_str(), c.passed, c.total), ("passing", 1, 1));
        let c = rollup(&json!([
            run("test", "COMPLETED", "SUCCESS", "a"),
            run("lint", "COMPLETED", "FAILURE", "a"),
            run("deploy", "IN_PROGRESS", "", "a"),
            run("docs", "COMPLETED", "SKIPPED", "a"),
            {"__typename":"StatusContext","context":"vercel","state":"PENDING"},
        ]));
        assert_eq!(c.state, "failing");
        assert_eq!(c.failing, vec!["CI / lint"]);
        assert_eq!(c.pending, vec!["CI / deploy", "vercel"]);
        assert_eq!((c.passed, c.total), (2, 5));
        assert_eq!(rollup(&json!([])).state, "none");
        let c = rollup(&json!([run("deploy", "QUEUED", "", "a"), run("test", "COMPLETED", "SUCCESS", "a")]));
        assert_eq!(c.state, "pending");
    }

    #[test]
    fn the_merge_button_says_why_not_and_what_to_mind() {
        let mut pr = Pr::default();
        apply_gh(&mut pr, &gh_json("OPEN", "MERGEABLE", json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}])));
        let g = gate(&pr);
        assert_eq!((g.blocked.as_deref(), g.needs_override.as_deref()), (None, None));
        // A release says what goes out with it, once that is read.
        assert_eq!(g.warnings, vec!["It merges into main: that ships to production.", "The tower is still reading what goes out with its latest commit."]);
        // Failing checks: only with a second, explicit confirmation.
        apply_gh(&mut pr, &gh_json("OPEN", "MERGEABLE", json!([{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE"}])));
        let g = gate(&pr);
        assert!(g.blocked.is_none());
        assert_eq!(g.needs_override.as_deref(), Some("1 check failing: lint. Merge anyway only if you know the failure is unrelated."));
        // Conflicts, a draft, merged: not at all.
        apply_gh(&mut pr, &gh_json("OPEN", "CONFLICTING", json!([])));
        assert_eq!(gate(&pr).blocked.as_deref(), Some("It has conflicts with main: they need resolving first."));
        let mut draft = pr.clone();
        draft.mergeable = "mergeable".into();
        draft.draft = true;
        assert!(gate(&draft).blocked.unwrap().contains("draft"));
        apply_gh(&mut pr, &gh_json("MERGED", "UNKNOWN", json!([])));
        assert_eq!(gate(&pr).blocked.as_deref(), Some("It's merged already."));
        // Into dev, checks running: allowed, said.
        apply_gh(&mut pr, &gh_json("OPEN", "UNKNOWN", json!([{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}])));
        pr.base = "dev".into();
        let g = gate(&pr);
        assert!(g.blocked.is_none() && g.needs_override.is_none());
        assert_eq!(g.warnings, vec!["1 check is still running.", "GitHub hasn't worked out yet whether it merges cleanly."]);
        assert_eq!(pr.view()["merge"]["can"], true);
        assert_eq!(pr.view()["key"], "o/app#12");
    }

    #[test]
    fn polled_gently_while_open_and_once_after_it_closes() {
        let mut pr = Pr { state: "open".into(), found_ms: 0, checked_ms: 10 * MIN, ..Default::default() };
        pr.checks.state = "pending".into();
        assert_eq!(next_check(&pr), Some(10 * MIN + MIN / 2), "checks running: every 30 s");
        pr.checks.state = "passing".into();
        pr.mergeable = "mergeable".into();
        assert_eq!(next_check(&pr), Some(10 * MIN + 3 * MIN / 2), "settled: every 90 s");
        pr.checked_ms = 5 * 24 * 60 * MIN;
        assert_eq!(next_check(&pr), Some(5 * 24 * 60 * MIN + 15 * MIN), "days old: every 15 min");
        // Waiting for the user's merge: every 30 s however old (it is often merged on GitHub).
        pr.waiting = true;
        assert_eq!(next_check(&pr), Some(5 * 24 * 60 * MIN + MIN / 2), "waiting: every 30 s");
        pr.waiting = false;
        pr.state = "merged".into();
        pr.closed_ms = Some(100 * MIN);
        assert_eq!(next_check(&pr), Some(101 * MIN), "once more after it closed");
        pr.settled = true;
        assert_eq!(next_check(&pr), None);
    }

    /// A fake `gh` in a folder of its own: `pr view N` answers `pr-N.json`,
    /// `repo view` says SQUASH, `pr merge N` marks `pr-N.json` merged; every
    /// call is logged to `calls.log`. Never the real gh: nothing is merged.
    pub(crate) fn fake_gh(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tower-prs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("gh");
        std::fs::write(
            &script,
            r#"#!/bin/bash
D="$(cd "$(dirname "$0")" && pwd)"
echo "$*" >> "$D/calls.log"
case "$1 $2" in
  "pr view") f="$D/pr-$3.json"; [ -f "$f" ] && cat "$f" || { echo "no pull requests found" >&2; exit 1; } ;;
  "repo view") cat "$D/repo.json" 2>/dev/null || echo '{"viewerDefaultMergeMethod":"SQUASH","defaultBranchRef":{"name":"main"}}' ;;
  "api --paginate") cat "$D/files.txt" 2>/dev/null || exit 1 ;;
  "api graphql") case "$*" in *history*) f=dev-commits.json ;; *) f=branches.json ;; esac; cat "$D/$f" 2>/dev/null || exit 1 ;;
  "api repos/"*/actions/workflows/*/runs*) cat "$D/dev-passed.json" 2>/dev/null || echo '{"workflow_runs":[]}' ;;
  "api repos/"*/actions/runs*) cat "$D/dev-runs.json" 2>/dev/null || exit 1 ;;
  "pr revert") [ -f "$D/revert-$3" ] || { echo "it can't be reverted cleanly" >&2; exit 1; }; echo "https://github.com/o/app/pull/$(cat "$D/revert-$3")" ;;
  "pr diff") [ -f "$D/diff-$3.fails" ] && { cat "$D/diff-$3.fails" >&2; exit 1; }; f="$D/diff-$3.patch"; [ -f "$f" ] && cat "$f"; true ;;
  "pr close") [ -f "$D/close.fails" ] && { echo "HTTP 502" >&2; exit 1; }; sed -i '' 's/"state":"OPEN"/"state":"CLOSED"/' "$D/pr-$3.json" ;;
  "pr merge") sed -i '' 's/"state":"OPEN"/"state":"MERGED"/' "$D/pr-$3.json" ;;
  "pr list") f="$D/list.json"; [ -f "$f" ] && cat "$f" || echo '[]' ;;
  *) echo "fake gh: $*" >&2; exit 1 ;;
esac
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    pub(crate) fn serve(gh: &Path, n: u64, state: &str, checks: Value, sha: &str) {
        let mut v = gh_json(state, "MERGEABLE", checks);
        v["number"] = json!(n);
        v["url"] = json!(format!("https://github.com/o/app/pull/{n}"));
        v["headRefOid"] = json!(sha);
        std::fs::write(gh.with_file_name(format!("pr-{n}.json")), serde_json::to_string(&v).unwrap()).unwrap();
    }

    pub(crate) fn calls(gh: &Path) -> String {
        std::fs::read_to_string(gh.with_file_name("calls.log")).unwrap_or_default()
    }

    fn passing() -> Value {
        json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}])
    }

    #[test]
    fn a_pr_a_session_opened_is_a_chip_kept_across_restarts() {
        let gh = fake_gh("found");
        serve(&gh, 12, "OPEN", json!([{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}]), "abc");
        serve(&gh, 9, "MERGED", passing(), "old");
        let path = gh.with_file_name("prs.json");
        let prs = Prs::at(path.clone(), gh.clone());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        prs.on_change(Box::new(move |op, pr| s2.lock().unwrap().push(format!("{op} {} {}", pr.key(), pr.checks.state))));
        let found = vec![("o/app".to_string(), 12), ("o/app".to_string(), 9), ("o/app".to_string(), 404)];
        let open = prs.found(&found, "t58", "mediaroom", Some("b2c-tickets"), false);
        // Only the open one: a merged PR it mentions, or one gh can't find, is no chip.
        assert_eq!(open.iter().map(Pr::key).collect::<Vec<_>>(), ["o/app#12"]);
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.session.as_str(), pr.space.as_deref(), pr.base.as_str(), pr.waiting), ("t58", Some("b2c-tickets"), "main", false));
        assert_eq!(*seen.lock().unwrap(), ["open o/app#12 pending"]);
        // Its turn ended on it: waiting for the user.
        prs.found(&found[..1], "t58", "mediaroom", Some("b2c-tickets"), true);
        assert!(prs.get("o/app#12").unwrap().waiting);
        // Another start: the same.
        let again = Prs::at(path, gh.clone());
        assert_eq!(again.get("o/app#12").unwrap(), prs.get("o/app#12").unwrap());
        assert!(!calls(&gh).contains("pr merge"), "nothing merged");
    }

    /// What the tower was told of a PR while GitHub was asked about it stays:
    /// the look's copy, read before, takes none of it back.
    #[test]
    fn a_look_at_github_takes_back_nothing_said_meanwhile() {
        let gh = fake_gh("meanwhile");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".into(), 12)], "t58", "shop", Some("Shop"), false);
        let k = "o/app#12";
        let looked = prs.get(k).unwrap();
        prs.found(&[("o/app".into(), 12)], "t58", "shop", Some("Shop"), true);
        prs.report_impact(k, "breaks", "the dashboard's cart no longer builds", "t9").unwrap();
        prs.set_held(k, Some(crate::into_dev::Held { words: "wait".into(), ..Default::default() }));
        prs.put(Pr { title: "As GitHub has it".into(), ..looked }, "update");
        let pr = prs.get(k).unwrap();
        assert_eq!((pr.title.as_str(), pr.waiting, pr.held.is_some(), pr.impact.unwrap().breaks()), ("As GitHub has it", true, true, true));
        // A refused change leaves it as it was, and tells nobody.
        let v = prs.version();
        assert!(prs.report_impact(k, "maybe", "x", "t9").is_err() && prs.report_impact("o/app#99", "clean", "x", "t9").is_err());
        assert_eq!((prs.version(), prs.get(k).unwrap().title.as_str()), (v, "As GitHub has it"));
    }

    /// CI where nothing ran is no result: every check skipped or neutral, as
    /// with none at all. One that passed among them is one.
    #[test]
    fn checks_that_were_all_skipped_are_no_result() {
        let run = |name: &str, conclusion: &str| json!({ "__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": conclusion });
        let c = rollup(&json!([run("test", "SKIPPED"), run("lint", "NEUTRAL")]));
        assert_eq!((c.state.as_str(), c.passed, c.skipped, c.total), ("none", 2, 2, 2));
        let pr = |checks: Checks| Pr { number: 12, state: "open".into(), base: "dev".into(), mergeable: "mergeable".into(), checks, ..Default::default() };
        assert_eq!(pr(c.clone()).checks_line(), "no check ran (2 skipped)");
        assert_eq!(gate(&pr(c)).warnings, ["No check ran on it: all 2 were skipped."]);
        let c = rollup(&json!([run("test", "SUCCESS"), run("deploy", "SKIPPED")]));
        assert_eq!((c.state.as_str(), c.skipped), ("passing", 1));
        assert_eq!(rollup(&json!([run("test", "SKIPPED"), { "__typename": "CheckRun", "name": "e2e", "status": "IN_PROGRESS" }])).state, "pending");
        assert_eq!(rollup(&json!([run("test", "SKIPPED"), run("e2e", "FAILURE")])).state, "failing");
        // A skipped run after one that passed: its latest run says nothing.
        let at = |c: &str, t: &str| json!({ "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": c, "startedAt": t });
        assert_eq!(rollup(&json!([at("SUCCESS", "2026-12-22T01:00:00Z"), at("SKIPPED", "2026-12-22T02:00:00Z")])).state, "none");
        // One kept by an older tower stays as it was until GitHub is asked again.
        let old: Checks = serde_json::from_value(json!({ "state": "passing", "passed": 3, "total": 3 })).unwrap();
        assert_eq!((old.state.as_str(), old.skipped), ("passing", 0));
    }

    /// 18 Dec: a session's turn ended on a PR it had just opened. Its
    /// reviewer began in the PR's "open", which asks Herdr for terminals (a
    /// few seconds); meanwhile another PR's change synced the merge cards,
    /// saw this one waiting with no review yet and made its merge card, said
    /// it, and stopped it when the review was published. Now a new PR waits
    /// for the user only once its "open" has run: whatever looks in between
    /// sees it not waiting, and after it its review is there with it.
    #[test]
    fn a_new_pr_waits_for_the_users_merge_only_once_its_review_has_begun() {
        let gh = fake_gh("waits-after-review");
        serve(&gh, 31, "OPEN", passing(), "c0ffee");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let (s2, me) = (seen.clone(), prs.clone());
        prs.on_change(Box::new(move |op, pr| {
            // What a merge card sync running now would read.
            let now = me.get(&pr.key()).unwrap();
            s2.lock().unwrap().push(format!("{op} waiting={} review={}", now.waiting, now.review.as_ref().map_or("none", |r| r.status.as_str())));
            if op == "open" {
                // Its reviewer begins here, as the daemon's listener does.
                me.set_review(&pr.key(), Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() }));
            }
        }));
        let open = prs.found(&[("o/app".to_string(), 31)], "t7", "shop", Some("checkout"), true);
        assert_eq!(open.len(), 1);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0], "open waiting=false review=none", "nothing waits on the user before its review: {seen:?}");
        assert!(!seen.iter().any(|l| l.contains("waiting=true review=none")), "never waiting without its review: {seen:?}");
        let pr = prs.get("o/app#31").unwrap();
        assert!(pr.waiting, "its turn ended on it: it waits for the user");
        assert_eq!(pr.review.as_ref().map(|r| r.status.as_str()), Some("reviewing"), "its review kept");
        assert!(!pr.ready_for_user(), "under review: no merge card");
        assert!(open[0].waiting, "the PR handed back is the waiting one");
    }

    #[test]
    fn a_plans_checks_added_after_its_pr_opened_reach_the_pr_and_can_be_reported() {
        use crate::prscore::{Check, Validation, PASSED, PLANNED};
        let gh = fake_gh("plan-checks");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let check = |id: &str, what: &str| Check { id: id.into(), what: what.into(), how: "npm test".into(), evidence: "test output".into(), status: PLANNED.into(), ..Default::default() };
        let planned = |ids: &[&str]| Validation { checks: ids.iter().map(|id| check(id, &format!("{id} holds"))).collect(), edge_cases: vec![] };
        // Found as the plan's PR 3, which planned c1 and c2 then.
        let first = planned(&["c1", "c2"]);
        prs.on_score(Box::new(move |_| crate::prscore::Scored { score: Some(crate::prscore::Score { planned: Some("p7#3".into()), ..Default::default() }), validation: Some(first.clone()), impact: None }));
        prs.found(&[("o/app".into(), 12)], "t58", "mediaroom", Some("shop"), false);
        prs.report_check("o/app#12", "c1", "passed", "npm test: ok", "t58").unwrap();
        let updates = Arc::new(Mutex::new(0));
        let u = updates.clone();
        prs.on_change(Box::new(move |op, _| *u.lock().unwrap() += usize::from(op == "update")));
        // The plan is revised: c3 is new. Before, the PR knew only c1 and c2, so c3 couldn't be reported.
        assert!(prs.report_check("o/app#12", "c3", "passed", "screenshot", "t58").unwrap_err().to_string().contains("its checks are c1, c2"));
        let pr = prs.follow_plan("o/app#12", "p7#3", planned(&["c1", "c2", "c3"])).expect("the PR takes the plan's new check");
        let v = pr.validation.unwrap();
        assert_eq!(v.checks.iter().map(|c| (c.id.as_str(), c.status.as_str())).collect::<Vec<_>>(), [("c1", PASSED), ("c2", PLANNED), ("c3", PLANNED)]);
        assert_eq!((v.checks[0].proof.as_str(), v.checks[0].by.as_str()), ("npm test: ok", "t58"), "what was reported stays");
        assert_eq!(*updates.lock().unwrap(), 1);
        // Now c3 can be reported.
        let pr = prs.report_check("o/app#12", "c3", "passed", "screenshot c3.png", "t58").unwrap();
        assert_eq!(pr.validation.unwrap().checks[2].status, PASSED);
        // The same checks again (a re-predict that changed nothing for it, a restart): nothing stored, nobody told.
        assert!(prs.follow_plan("o/app#12", "p7#3", planned(&["c1", "c2", "c3"])).is_none());
        assert_eq!(*updates.lock().unwrap(), 2, "only the report");
        // Another prediction's checks never land on it; nor on a PR the tower doesn't know.
        assert!(prs.follow_plan("o/app#12", "p8#1", planned(&["c1"])).is_none());
        assert!(prs.follow_plan("o/app#99", "p7#3", planned(&["c1"])).is_none());
        assert_eq!(prs.get("o/app#12").unwrap().validation.unwrap().checks.len(), 3);
        // A check put in ahead of c1 (the planner gave no ids: they follow the order): the result
        // stays with the check it was reported for, now c2, never with the new c1.
        let ahead = Validation { checks: vec![check("c1", "the new one holds"), check("c2", "c1 holds"), check("c3", "c2 holds"), check("c4", "c3 holds")], edge_cases: vec![] };
        let v = prs.follow_plan("o/app#12", "p7#3", ahead).unwrap().validation.unwrap();
        assert_eq!(v.checks.iter().map(|c| (c.id.as_str(), c.status.as_str())).collect::<Vec<_>>(), [("c1", PLANNED), ("c2", PASSED), ("c3", PLANNED), ("c4", PASSED)]);
        // Reworded: what it shows changed, so its old result doesn't count for it.
        let reworded = Validation { checks: vec![check("c1", "the new one holds"), check("c2", "c1 holds on dev"), check("c3", "c2 holds"), check("c4", "c3 holds")], edge_cases: vec![] };
        let v = prs.follow_plan("o/app#12", "p7#3", reworded).unwrap().validation.unwrap();
        assert_eq!((v.checks[1].status.as_str(), v.checks[3].status.as_str()), (PLANNED, PASSED));
        // Closed: its checks stay as they were.
        serve(&gh, 12, "MERGED", passing(), "abc");
        prs.poll("o/app#12");
        assert!(prs.follow_plan("o/app#12", "p7#3", planned(&["c1"])).is_none());
        assert_eq!(prs.get("o/app#12").unwrap().validation.unwrap().checks.len(), 4);
    }

    #[test]
    fn polling_follows_it_in_place_and_tells_once_when_it_closes() {
        let gh = fake_gh("poll");
        serve(&gh, 12, "OPEN", json!([{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}]), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        prs.on_change(Box::new(move |op, pr| s2.lock().unwrap().push(format!("{op} {} {}", pr.state, pr.checks.state))));
        prs.found(&[("o/app".into(), 12)], "t58", "mediaroom", None, true);
        // Nothing changed: nobody told.
        assert_eq!(prs.poll("o/app#12"), None);
        // The checks pass; then it's merged on GitHub.
        serve(&gh, 12, "OPEN", passing(), "abc");
        assert_eq!(prs.poll("o/app#12"), None);
        serve(&gh, 12, "MERGED", passing(), "abc");
        let closed = prs.poll("o/app#12").expect("closed just now");
        assert_eq!((closed.merged_by.as_deref(), closed.waiting), (Some("github"), true), "its session was waiting");
        assert!(!prs.get("o/app#12").unwrap().waiting, "not any more");
        // Once more after it closed, then never.
        assert_eq!(prs.poll("o/app#12"), None);
        let pr = prs.get("o/app#12").unwrap();
        assert!(pr.settled && next_check(&pr).is_none());
        // Found as its turn ended on it: open (its review begins there), then waiting for the user.
        assert_eq!(*seen.lock().unwrap(), ["open open pending", "update open pending", "update open passing", "closed merged passing"]);
    }

    #[test]
    fn a_prs_review_is_kept_through_its_polls_and_said_before_a_merge() {
        let gh = fake_gh("review");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".into(), 12)], "t58", "mediaroom", Some("shop"), true);
        // A look at GitHub that began before the review moved doesn't take it back.
        let stale = prs.get("o/app#12").unwrap();
        let brief = crate::reviews::Brief { status: "changes".into(), rounds: 2, critical: 2, line: "Review: 2 critical, round 2".into(), ..Default::default() };
        prs.set_review("o/app#12", Some(brief.clone()));
        prs.put(Pr { title: "renamed".into(), ..stale }, "update");
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.title.as_str(), pr.review.as_ref()), ("renamed", Some(&brief)));
        serve(&gh, 12, "OPEN", json!([]), "abc");
        prs.poll("o/app#12");
        assert_eq!(prs.get("o/app#12").unwrap().review, Some(brief.clone()));
        // The merge stays the user's: said plainly, not blocked.
        let g = gate(&prs.get("o/app#12").unwrap());
        assert!(g.blocked.is_none() && g.warnings.contains(&"The review isn't agreed: 2 critical issues open, round 2.".to_string()), "{g:?}");
        assert_eq!(prs.get("o/app#12").unwrap().view()["review"]["line"], "Review: 2 critical, round 2");
    }

    #[test]
    fn merging_asks_github_again_and_never_forces() {
        let gh = fake_gh("merge");
        serve(&gh, 12, "OPEN", json!([{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE"}]), "abc");
        // Failing checks: not without the second confirmation.
        assert!(matches!(merge(&gh, "o/app", 12, "abc", false), Err(Refusal::NeedsOverride(_))));
        // New commits since it was confirmed: look again.
        assert!(matches!(merge(&gh, "o/app", 12, "old", true), Err(Refusal::Changed(_))));
        assert!(!calls(&gh).contains("pr merge"));
        // Confirmed twice (the failure is unrelated): the repo's method, pinned to the commit.
        let pr = merge(&gh, "o/app", 12, "abc", true).unwrap();
        assert_eq!(pr.state, "merged");
        let log = calls(&gh);
        assert!(log.contains("pr merge 12 --repo o/app --squash --match-head-commit abc"), "{log}");
        assert!(!log.contains("--admin") && !log.contains("--auto"), "{log}");
        // Merged already: blocked.
        assert!(matches!(merge(&gh, "o/app", 12, "abc", true), Err(Refusal::Blocked(_))));
    }

    #[test]
    fn a_merge_is_reported_once_and_a_phones_token_works_once() {
        let gh = fake_gh("merged");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".into(), 12)], "t58", "mediaroom", None, true);
        let (token, pr, g, method) = prs.confirm("o/app#12", "d_phone").unwrap();
        assert_eq!((pr.head_sha.as_str(), g.blocked.is_none(), method.as_str()), ("abc", true, "squash"));
        assert_eq!(prs.take_token(&token, "o/app#12", "d_other"), None, "another device can't use it");
        let (token, ..) = prs.confirm("o/app#12", "d_phone").unwrap();
        assert!(prs.token_age(&token).is_some_and(|ms| ms < 60_000) && prs.token_age("another").is_none());
        assert_eq!(prs.take_token(&token, "o/app#12", "d_phone").as_deref(), Some("abc"));
        assert_eq!(prs.take_token(&token, "o/app#12", "d_phone"), None, "once");
        // Not merged yet: nothing to report.
        assert_eq!(prs.merged("o/app#12", "mac"), None);
        merge(&gh, "o/app", 12, "abc", false).unwrap();
        let m = prs.merged("o/app#12", "mac").unwrap();
        assert_eq!((m.state.as_str(), m.merged_by.as_deref()), ("merged", Some("mac")));
        assert_eq!(prs.merged("o/app#12", "phone:d_phone"), None, "told once");
    }

    /// The sessions of the sandbox space on 16 Nov: eyzflow (t7h) opened
    /// #879, #880 and #884 with `gh pr create`; the orchestrator (t18f), in
    /// its own worktree, only told it about them (and once checked #884's
    /// branch out to merge dev in).
    fn sandbox() -> Vec<Claimant> {
        let made = |ns: &[u64]| Some(ns.iter().map(|n| ("eyzhub/eyzflow".to_string(), *n)).collect::<Vec<_>>());
        vec![
            Claimant { address: "t18f".into(), name: "orchestrator".into(), space: Some("sandbox".into()), repo: Some("/w/eyz/eyzflow".into()), branch: Some("feat/live-editor-switch".into()), created: made(&[]), ..Default::default() },
            Claimant { address: "t7h".into(), name: "eyzflow".into(), space: Some("sandbox".into()), repo: Some("/w/eyz/eyzflow".into()), branch: Some("test/theme-settings".into()), created: made(&[879, 880, 884]), ..Default::default() },
        ]
    }

    fn eyzflow(n: u64, head: &str) -> Pr {
        Pr { repo: "eyzhub/eyzflow".into(), number: n, head: head.into(), base: "dev".into(), state: "open".into(), ..Default::default() }
    }

    #[test]
    fn a_pr_is_its_openers_never_one_that_mentions_it() {
        let all = sandbox();
        let (t18f, rest) = (Some(&all[0]), &all[1..]);
        // The orchestrator names #879 first: it is still eyzflow's, whose gh pr create opened it.
        assert_eq!(opener(&eyzflow(879, "test/content-block-body"), t18f, rest).map(|c| c.address.as_str()), Some("t7h"));
        // Its gh pr create beats the orchestrator having #884's branch checked out.
        assert_eq!(opener(&eyzflow(884, "feat/live-editor-switch"), t18f, rest).map(|c| c.address.as_str()), Some("t7h"));
        // None here opened it, but one works on its branch in its repo: that one.
        assert_eq!(opener(&eyzflow(899, "test/theme-settings"), t18f, rest).map(|c| c.address.as_str()), Some("t7h"));
        // The same branch name in another repo is not it.
        assert_eq!(opener(&Pr { repo: "eyzhub/other".into(), ..eyzflow(899, "test/theme-settings") }, t18f, rest), None);
        // Nobody opened it and it only mentions it: nobody's.
        assert_eq!(opener(&eyzflow(900, "someone/else"), t18f, rest), None);
        // One that can't be read (a remote session) names it: nothing says it didn't open it.
        let remote = Claimant { address: "vps/t2".into(), created: None, ..Default::default() };
        assert_eq!(opener(&eyzflow(900, "someone/else"), Some(&remote), &all).map(|c| c.address.as_str()), Some("vps/t2"));
        // Looked at without anyone mentioning it (the daemon's start): only what shows who opened it.
        assert_eq!(opener(&eyzflow(900, "someone/else"), None, &[remote]), None);
    }

    #[test]
    fn what_a_transcript_opened_is_its_gh_pr_create_output_only() {
        let lines = [
            json!({"type":"user","message":{"content":"open the PRs"}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"git push -u origin test/content-block-body && gh pr create --base dev --fill"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"https://github.com/eyzhub/eyzflow/pull/879\n"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"Bash","input":{"command":"gh pr list --repo eyzhub/eyzflow"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":"https://github.com/eyzhub/eyzflow/pull/870 https://github.com/eyzhub/eyzflow/pull/871"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"t7h: #884 https://github.com/eyzhub/eyzflow/pull/884 passes"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c","name":"mcp__github__create_pull_request","input":{"owner":"eyzhub","repo":"eyzflow","head":"test/content-page-layout","base":"dev","title":"Layout"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c","content":[{"type":"text","text":"{\"html_url\":\"https://github.com/eyzhub/eyzflow/pull/880\"}"}]}]}}),
        ];
        let jsonl: String = lines.iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(created_in(&jsonl), [("eyzhub/eyzflow".to_string(), 879), ("eyzhub/eyzflow".to_string(), 880)]);
    }

    /// A session whose `gh pr create` timed out opened its two PRs through
    /// GitHub's REST API (`gh api …/pulls -f base= -f head=`), printing only
    /// `<number> <link>`: the tower never saw either. Every way of opening
    /// one through the API is read as opening it (and what it printed as
    /// the PR it opened: GitHub's JSON answer is that PR, whatever its body
    /// links), never a look at PRs (`?head=`, `-X GET`, `pulls/12`) nor a
    /// PR body (a heredoc) that names such a command. Its pushes name the
    /// branches it pushed.
    #[test]
    fn a_pr_opened_through_githubs_api_is_the_transcripts_own_and_its_pushes_name_their_branches() {
        let call = |id: &str, cmd: &str, at: &str| json!({"type":"assistant","timestamp":at,"message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":cmd}}]}});
        let out = |id: &str, text: &str, at: &str| json!({"type":"user","timestamp":at,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}});
        let answer = json!({"number": 43, "html_url": "https://github.com/acme/shop/pull/43", "body": "Follows https://github.com/acme/shop/pull/7", "head": {"repo": {"html_url": "https://github.com/acme/shop"}}}).to_string();
        let lines = [
            json!({"type":"user","message":{"content":"open the two PRs"}}),
            call("p", "S=/tmp/s; cd $S/titles-wt && git push -q -u origin feat/titles 2>&1 | tail -3; cd ../note-wt && git push origin HEAD:feat/note; git push origin HEAD; git push origin --delete old/branch; git -C /tmp/wt push -u origin +feat/forced", "2026-12-11T10:55:22.000Z"),
            out("p", "remote: Create a pull request for 'feat/titles' on GitHub by visiting:
remote:   https://github.com/acme/shop/pull/new/feat/titles", "2026-12-11T10:55:30.000Z"),
            call("a", r#"gh api repos/acme/shop/pulls -f base=dev -f head=feat/titles -f "title=Scenarios (titles)" -F body=@/tmp/s/body.md --jq '"\(.number) \(.html_url)"' 2>&1 | tail -1"#, "2026-12-11T10:56:13.000Z"),
            out("a", "41 https://github.com/acme/shop/pull/41", "2026-12-11T10:56:15.000Z"),
            call("b", "gh api repos/acme/shop/pulls -f base=dev -f head=feat/note -f title=Note --jq .number", "2026-12-11T10:57:36.000Z"),
            out("b", "42\n", "2026-12-11T10:57:38.000Z"),
            call("c", r#"curl -sS -X POST -H "Authorization: token $T" https://api.github.com/repos/acme/shop/pulls -d @/tmp/s/pr.json"#, "2026-12-11T10:58:00.000Z"),
            out("c", &answer, "2026-12-11T10:58:01.000Z"),
            call("d", r#"gh api graphql -f query='mutation { createPullRequest(input: {repositoryId: "R", baseRefName: "dev", headRefName: "feat/x", title: "X"}) { pullRequest { url } } }'"#, "2026-12-11T10:59:00.000Z"),
            out("d", "{\"data\":{\"createPullRequest\":{\"pullRequest\":{\"url\":\"https://github.com/acme/shop/pull/44\"}}}}", "2026-12-11T10:59:01.000Z"),
            // Looks, not opens.
            call("e", "gh api \"repos/acme/shop/pulls?head=acme:feat/titles&state=all\" --jq '.[] | .html_url'", "2026-12-11T11:00:00.000Z"),
            out("e", "https://github.com/acme/shop/pull/30", "2026-12-11T11:00:01.000Z"),
            call("f", "gh api -X GET repos/acme/shop/pulls -f head=acme:feat/note --jq '.[].html_url'; gh api repos/acme/shop/pulls/41 --jq .html_url; curl -s https://api.github.com/repos/acme/shop/pulls", "2026-12-11T11:01:00.000Z"),
            out("f", "https://github.com/acme/shop/pull/31\nhttps://github.com/acme/shop/pull/41", "2026-12-11T11:01:01.000Z"),
            call("g", "gh api repos/acme/shop/pulls/41/comments -f body='Critical: x' -f path=a.ts -F line=3", "2026-12-11T11:02:00.000Z"),
            out("g", "{\"html_url\":\"https://github.com/acme/shop/pull/41#discussion_r1\"}", "2026-12-11T11:02:01.000Z"),
            // A PR body that names the command, written to a file: nothing is opened.
            call("h", "cat > /tmp/s/body.md <<'EOF'\ngh api repos/acme/shop/pulls -f head=feat/y opens it (as #2 was)\nEOF\necho https://github.com/acme/shop/pull/50", "2026-12-11T11:03:00.000Z"),
            out("h", "https://github.com/acme/shop/pull/50", "2026-12-11T11:03:01.000Z"),
            // A request's copy of the conversation (no time): not the transcript's own line.
            json!({"type":"api-request-blob","message":{"content":[{"type":"tool_use","id":"p2","name":"Bash","input":{"command":"git push -u origin feat/titles"}}]}}),
        ];
        let jsonl: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let shop = |n: u64| ("acme/shop".to_string(), n);
        let mut c = Creates::default();
        jsonl.lines().for_each(|l| c.line(l));
        assert_eq!(c.made, [shop(41), shop(42), shop(43), shop(44)], "every API call that opens one, and only those");
        assert_eq!(c.made_ms.get("acme/shop#41").copied(), crate::releases::ms_of_iso("2026-12-11T10:56:15.000Z"), "when its answer came");
        assert_eq!(c.pushed.keys().map(String::as_str).collect::<Vec<_>>(), ["feat/forced", "feat/note", "feat/titles"], "HEAD alone and a delete name no branch");
        assert_eq!(c.pushed.get("feat/titles").copied(), crate::releases::ms_of_iso("2026-12-11T10:55:22.000Z"));
        // The turn's end reads the same: the PRs it opened, not those it looked at or a body linked.
        let said = links(&turn_text(&jsonl));
        assert_eq!(said, [shop(41), shop(42), shop(43), shop(44)]);
    }

    #[test]
    fn a_shell_lines_commands_are_read_past_quotes_redirections_and_heredocs() {
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            simple_commands("cd \"$S/wt\" && gh api repos/o/r/pulls -f 'title=a (b); c' 2>&1 | tail -1"),
            [w(&["cd", "$S/wt"]), w(&["gh", "api", "repos/o/r/pulls", "-f", "title=a (b); c"]), w(&["tail", "-1"])]
        );
        assert_eq!(simple_commands("{ cat <<'EOF'\ngh api repos/o/r/pulls -f head=x\nEOF\n} > body.md; git push -u origin feat/a"), [w(&["{", "cat"]), w(&["}"]), w(&["git", "push", "-u", "origin", "feat/a"])]);
        assert_eq!(simple_commands("echo $(git rev-parse HEAD) ${S}/x"), [w(&["echo"]), w(&["git", "rev-parse", "HEAD"]), w(&["${S}/x"])]);
        for (url, repo) in [("git@github.com:acme/shop.git", Some("acme/shop")), ("https://github.com/acme/shop", Some("acme/shop")), ("ssh://git@github.com/acme/shop.git\n", Some("acme/shop")), ("https://gitlab.com/acme/shop.git", None)] {
            assert_eq!(github_repo(url).as_deref(), repo, "{url}");
        }
    }

    /// A PR opened from a pushed branch some other way (a web page, a tool
    /// the tower doesn't know) is the session's that pushed its branch in its
    /// repo, when no transcript opened it and nobody works on its branch;
    /// never for a base branch, nor a push in another repo.
    #[test]
    fn a_pr_from_a_branch_a_session_pushed_is_that_sessions() {
        let pushed = |b: &[&str]| b.iter().map(|b| (b.to_string(), 1)).collect::<BTreeMap<_, _>>();
        let all = vec![
            Claimant { address: "t3".into(), repo: Some("/w/shop".into()), branch: Some("feat/other".into()), created: Some(vec![]), pushed: pushed(&["feat/note", "dev"]), ..Default::default() },
            Claimant { address: "t4".into(), repo: Some("/w/billing".into()), branch: Some("main".into()), created: Some(vec![]), pushed: pushed(&["feat/note"]), ..Default::default() },
        ];
        let pr = |head: &str, repo: &str| Pr { repo: repo.into(), number: 42, head: head.into(), base: "dev".into(), state: "open".into(), ..Default::default() };
        assert_eq!(opener(&pr("feat/note", "acme/shop"), None, &all).map(|c| c.address.as_str()), Some("t3"));
        assert_eq!(opener(&pr("feat/note", "acme/billing"), None, &all).map(|c| c.address.as_str()), Some("t4"), "its own repo's");
        assert_eq!(opener(&pr("dev", "acme/shop"), None, &all), None, "a base branch is nobody's own");
        assert_eq!(opener(&pr("feat/note", "acme/web"), None, &all), None, "pushed in another repo");
        // One working on its branch comes first.
        let mut on = all.clone();
        on.push(Claimant { address: "t5".into(), repo: Some("/w/shop".into()), branch: Some("feat/note".into()), created: Some(vec![]), ..Default::default() });
        assert_eq!(opener(&pr("feat/note", "acme/shop"), None, &on).map(|c| c.address.as_str()), Some("t5"));
    }

    /// `tower pr track`: a PR the tower didn't see opened becomes the given
    /// session's, in its space, waiting for the user's merge (its card
    /// follows its review), with nothing said to the session; again: already;
    /// for another session or space: moved; a merged one: refused.
    #[test]
    fn a_pr_tracked_by_hand_is_its_sessions_and_waits_for_the_users_merge() {
        let gh = fake_gh("track");
        serve(&gh, 41, "OPEN", passing(), "aaa");
        serve(&gh, 43, "MERGED", passing(), "ccc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let ops = Arc::new(Mutex::new(vec![]));
        let o2 = ops.clone();
        prs.on_change(Box::new(move |op, pr| o2.lock().unwrap().push(format!("{op} {} {}", pr.key(), pr.session))));
        let told = Arc::new(Mutex::new(0));
        let t2 = told.clone();
        prs.on_unreported(Box::new(move |_, _| {
            *t2.lock().unwrap() += 1;
            true
        }));
        let (pr, how) = prs.track("o/app", 41, "t3", "api", Some("ctx")).unwrap();
        assert_eq!((how, pr.session.as_str(), pr.name.as_str(), pr.space.as_deref(), pr.waiting), ("tracked", "t3", "api", Some("ctx"), true));
        assert_eq!(ops.lock().unwrap()[0], "open o/app#41 t3", "stored as found: its review begins");
        assert_eq!(*told.lock().unwrap(), 0, "its session, maybe still at work, isn't told its checks are unreported");
        assert_eq!(prs.track("o/app", 41, "t3", "api", Some("ctx")).unwrap().1, "already");
        let (pr, how) = prs.track("o/app", 41, "t9", "web", Some("other")).unwrap();
        assert_eq!((how, pr.session.as_str(), pr.space.as_deref(), pr.waiting), ("moved", "t9", Some("other"), true));
        // Merged already (its session merged it before the tower saw it): on its space's release track only.
        let (pr, how) = prs.track("o/app", 43, "t3", "api", Some("ctx")).unwrap();
        assert_eq!((how, pr.state.as_str(), pr.space.as_deref(), pr.waiting, pr.settled), ("recorded", "merged", Some("ctx"), false, true));
        assert_eq!(ops.lock().unwrap().last().unwrap(), "update o/app#43 t3", "not stored as found: no review begins");
        assert_eq!(next_check(&pr), None, "never looked at again");
        serve(&gh, 44, "CLOSED", passing(), "ddd");
        let e = prs.track("o/app", 44, "t3", "api", Some("ctx")).unwrap_err().to_string();
        assert!(e.contains("closed") && prs.get("o/app#44").is_none(), "{e}");
        // Found while its session's turn went on: that turn's end is on it, once.
        prs.opened_mid_turn("t3", &[("o/app".into(), 41)]);
        assert_eq!(prs.take_mid_turn("t3"), [("o/app".to_string(), 41)]);
        assert!(prs.take_mid_turn("t3").is_empty());
    }

    fn serve_eyzflow(gh: &Path, n: u64, head: &str) {
        let mut v = gh_json("OPEN", "MERGEABLE", passing());
        v["number"] = json!(n);
        v["url"] = json!(format!("https://github.com/eyzhub/eyzflow/pull/{n}"));
        v["headRefName"] = json!(head);
        v["baseRefName"] = json!("dev");
        std::fs::write(gh.with_file_name(format!("pr-{n}.json")), serde_json::to_string(&v).unwrap()).unwrap();
    }

    #[test]
    fn a_session_messaging_another_with_a_pr_link_doesnt_take_it() {
        let gh = fake_gh("owner");
        for (n, head) in [(879, "test/content-block-body"), (880, "test/content-page-layout"), (900, "someone/else")] {
            serve_eyzflow(&gh, n, head);
        }
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let all = sandbox();
        prs.on_owner(Box::new(move |pr, mentions, only_it| {
            let first = all.iter().find(|c| c.address == mentions);
            if only_it {
                return first.filter(|c| c.created.as_ref().is_some_and(|m| m.contains(&(pr.repo.clone(), pr.number)))).cloned();
            }
            let rest: Vec<Claimant> = all.iter().filter(|c| c.address != mentions).cloned().collect();
            opener(pr, first, &rest).cloned()
        }));
        let link = |n: u64| ("eyzhub/eyzflow".to_string(), n);
        // The orchestrator's turn ends on "t7h: #879 and #880 seen", with their links: they are eyzflow's chips.
        let open = prs.mentioned(&[link(879), link(880)], "t18f", "orchestrator", Some("sandbox"), true);
        assert_eq!(open.iter().map(|p| (p.number, p.session.as_str(), p.name.as_str())).collect::<Vec<_>>(), [(879, "t7h", "eyzflow"), (880, "t7h", "eyzflow")]);
        assert_eq!(prs.get("eyzhub/eyzflow#879").unwrap().session, "t7h");
        // Mentioned again by it, known now: still eyzflow's.
        prs.mentioned(&[link(879)], "t18f", "orchestrator", Some("sandbox"), true);
        assert_eq!(prs.get("eyzhub/eyzflow#879").unwrap().session, "t7h");
        // A PR nobody here opened, only mentioned: no chip.
        assert!(prs.mentioned(&[link(900)], "t18f", "orchestrator", Some("sandbox"), true).is_empty());
        assert!(prs.get("eyzhub/eyzflow#900").is_none());

        // What the tower had wrong before: #880 the orchestrator's. Its opener mentioning it takes it back.
        let wrong = || {
            prs.change("eyzhub/eyzflow#880", |pr| {
                (pr.session, pr.name) = ("t18f".into(), "orchestrator".into());
                true
            })
        };
        wrong().unwrap();
        prs.mentioned(&[link(880)], "t7h", "eyzflow", Some("sandbox"), true);
        assert_eq!(prs.get("eyzhub/eyzflow#880").unwrap().session, "t7h");
        // And at the daemon's start, every known one is checked.
        wrong().unwrap();
        assert_eq!(prs.reown(&sandbox()), ["eyzhub/eyzflow#880"]);
        assert_eq!(prs.get("eyzhub/eyzflow#880").unwrap().name, "eyzflow");
        assert!(prs.reown(&sandbox()).is_empty(), "once");
        // A closed one stays as it was.
        let mut closed = prs.get("eyzhub/eyzflow#879").unwrap();
        (closed.session, closed.state) = ("t18f".into(), "merged".into());
        prs.change("eyzhub/eyzflow#880", |pr| {
            *pr = closed;
            true
        });
        assert!(prs.reown(&sandbox()).is_empty());
        // Its session moves: t7h's conversation goes on in t20, a tab of another space. Its open
        // PRs are t20's there; the merged one stays as it was.
        assert_eq!(prs.carry_over("t7h", "t20", "eyzflow", Some("support")), ["eyzhub/eyzflow#880"]);
        let moved = prs.get("eyzhub/eyzflow#880").unwrap();
        assert_eq!((moved.session.as_str(), moved.name.as_str(), moved.space.as_deref()), ("t20", "eyzflow", Some("support")));
        assert_eq!(prs.get("eyzhub/eyzflow#879").unwrap().session, "t18f");
        assert!(prs.carry_over("t7h", "t20", "eyzflow", Some("support")).is_empty(), "once");
    }

    /// The look `merge_own` takes right before the merge: another base, a
    /// check not finished or not there, or another head, and nothing is
    /// merged. The user's own merge (`merge`) asks none of that.
    #[test]
    fn the_towers_own_merge_is_for_one_base_with_every_check_passed() {
        let gh = fake_gh("merge-own");
        let running = json!([{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}]);
        for (n, base, checks, sha, says) in [
            (1, "main", passing(), "h1", "it merges into main now, not dev"),
            (2, "develop", passing(), "h1", "it merges into develop now, not dev"),
            (3, "dev", running.clone(), "h1", "its checks don't all pass now: checks running (0 of 1 done)"),
            (4, "dev", json!([]), "h1", "its checks don't all pass now: no checks"),
            (5, "dev", passing(), "h2", "It has new commits"),
        ] {
            serve(&gh, n, "OPEN", checks, sha);
            let f = gh.with_file_name(format!("pr-{n}.json"));
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["baseRefName"] = json!(base);
            std::fs::write(&f, v.to_string()).unwrap();
            let e = merge_own(&gh, "o/app", n, "h1", "dev", None, &|| Ok(())).unwrap_err();
            assert!(matches!(&e, Refusal::Changed(m) if m.contains(says)), "{n}: {e:?}");
        }
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        // The user confirmed PR 3 with its checks running: theirs to say.
        assert_eq!(merge(&gh, "o/app", 3, "h1", false).unwrap().state, "merged");
        // As it was looked at: merged, with nothing asked of GitHub between the look and the merge.
        let f = gh.with_file_name("pr-6.json");
        std::fs::copy(gh.with_file_name("pr-5.json"), &f).unwrap();
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"h2\"", "\"h1\"")).unwrap();
        assert_eq!(merge_own(&gh, "o/app", 6, "h1", "dev", None, &|| Ok(())).unwrap().state, "merged");
        let log = calls(&gh);
        let mine: Vec<&str> = log.lines().filter(|l| l.contains(" 6 ")).collect();
        assert!(mine[0].starts_with("pr view 6") && mine[1].starts_with("pr merge 6") && mine[1].ends_with("--match-head-commit h1"), "{mine:?}");
        let at = log.lines().position(|l| l.starts_with("pr view 6")).unwrap();
        assert!(log.lines().nth(at + 1).unwrap().starts_with("pr merge 6"), "{log}");
        // What came up in the tower while GitHub was asked stops it at the last moment.
        std::fs::copy(gh.with_file_name("pr-5.json"), gh.with_file_name("pr-7.json")).unwrap();
        let e = merge_own(&gh, "o/app", 7, "h2", "dev", None, &|| Err("Breaking change: the dashboard".into())).unwrap_err();
        assert!(matches!(&e, Refusal::Changed(m) if m == "Breaking change: the dashboard"), "{e:?}");
        assert!(!calls(&gh).contains("pr merge 7"));
    }

    /// A run that was skipped says nothing: the failed one before it still counts.
    #[test]
    fn r67_a_skipped_run_doesnt_hide_a_failed_one() {
        let at = |n: &str, c: &str, t: &str| json!({ "__typename": "CheckRun", "workflowName": "CI", "name": n, "status": "COMPLETED", "conclusion": c, "startedAt": t });
        let (failed, skipped, lint) = (at("test", "FAILURE", "2026-12-22T01:00:00Z"), at("test", "SKIPPED", "2026-12-22T01:00:05Z"), at("lint", "SUCCESS", "2026-12-22T01:00:00Z"));
        for list in [json!([failed, skipped, lint]), json!([skipped, failed, lint])] {
            let c = rollup(&list);
            assert_eq!(c.state, "failing", "{c:?}");
        }
        // Run again and passed: the failed one is over, whatever was skipped in between.
        let passed = at("test", "SUCCESS", "2026-12-22T01:00:09Z");
        for list in [json!([failed, skipped, passed]), json!([passed, skipped, failed])] {
            assert_eq!(rollup(&list).state, "passing", "{list}");
        }
        // Skipped last of all, after a pass: no result, in whatever order they are listed. Still running: that counts.
        let late = at("test", "SKIPPED", "2026-12-22T01:00:20Z");
        let going = json!({ "__typename": "CheckRun", "workflowName": "CI", "name": "test", "status": "IN_PROGRESS", "startedAt": "2026-12-22T01:00:15Z" });
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let state = |runs: [&Value; 3]| rollup(&Value::Array(order.iter().map(|i| runs[*i].clone()).collect())).state;
            assert_eq!(state([&failed, &passed, &late]), "none", "{order:?}");
            assert_eq!(state([&passed, &going, &late]), "pending", "{order:?}");
            assert_eq!(state([&failed, &skipped, &late]), "failing", "{order:?}");
        }
    }

    /// Between the last look and the merge a check goes from GitHub's list
    /// (its workflow is run again): those left have passed, and it isn't merged on them.
    #[test]
    fn a_check_gone_since_the_last_look_stops_the_towers_own_merge() {
        let gh = fake_gh("merge-own-had");
        let had = |sha: &str| Had { sha: sha.into(), names: vec!["e2e".into(), "test".into()], ..Default::default() };
        for n in [1, 2] {
            serve(&gh, n, "OPEN", passing(), "h1");
            let f = gh.with_file_name(format!("pr-{n}.json"));
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["baseRefName"] = json!("dev");
            std::fs::write(&f, v.to_string()).unwrap();
        }
        let e = merge_own(&gh, "o/app", 1, "h1", "dev", Some(&had("h1")), &|| Ok(())).unwrap_err();
        assert!(matches!(&e, Refusal::Changed(m) if m == "a check it had is gone (e2e)"), "{e:?}");
        assert!(!calls(&gh).contains("pr merge"));
        // What an earlier commit had is no matter of this one.
        assert_eq!(merge_own(&gh, "o/app", 2, "h1", "dev", Some(&had("h0")), &|| Ok(())).unwrap().state, "merged");
    }
}
