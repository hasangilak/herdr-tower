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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A PR's checks, rolled up: the latest run of each check.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checks {
    /// `pending`, `passing`, `failing`, or `none` (no checks ran).
    pub state: String,
    /// The checks that failed, by name.
    pub failing: Vec<String>,
    /// The checks still running, by name.
    pub pending: Vec<String>,
    pub passed: usize,
    pub total: usize,
    /// Checks of workflows the repo has switched off (`gh workflow disable`):
    /// not counted, whatever their last run says (by name).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    /// Which run of each in `failing` that is (when it began, and GitHub's
    /// job): run again on the same commit it is another. The tower's own (`Pr::view`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub which: Vec<String>,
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
    outside_a_step("a repo's workflows");
    let now = crate::history::now_ms();
    if let Some((at, names)) = DISABLED.lock().unwrap_or_else(|e| e.into_inner()).get(repo)
        && (cfg!(test) || now.saturating_sub(*at) < WORKFLOWS_MS)
    {
        return names.clone();
    }
    let Some(gh) = GH.get().filter(|_| !cfg!(test)) else { return vec![] };
    let names: Vec<String> = gh_within(gh, &["api", &format!("repos/{repo}/actions/workflows?per_page=100")], ASK_LIMIT)
        .ok()
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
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

/// A low-risk PR into dev that no plan predicted, its session asked nothing
/// yet, with none of its own checks reported: what auto-merge waits for.
fn unvalidated(pr: &Pr) -> bool {
    pr.open()
        && !pr.asked_validation
        && crate::prscore::is_dev(&pr.base)
        && pr.score.as_ref().is_some_and(|s| !s.needs_review && s.planned.is_none())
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
/// Why a PR waits for the user when it can't be told whether they had its merge on hold (`Prs::holds_unknown`).
pub const HOLDS_LOST: &str = "whether you had its merge on hold isn't known any more, so it waits for your press";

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
    /// Addresses its repairs were asked at where another session is by now:
    /// that one knows nothing of it, and is never asked (`own_session`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub strangers: Vec<String>,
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
    /// The look at GitHub it is from (`Look`): an answer from an earlier one says nothing new.
    #[serde(skip)]
    pub look: u64,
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
    /// The tower's own merge of it (`[prs] auto_merge_low_risk`): merged, or why it couldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<crate::prscore::Auto>,
    /// The user stopped a "Merge all" that still had it to merge, and when
    /// (unix ms): the tower doesn't merge it by itself, whatever is pushed
    /// or agreed meanwhile, until they press for it again (`Prs::stop_merging`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_ms: Option<u64>,
    /// `stopped_ms`, and not by the user: this PR ("#12") came back to them, and that ended
    /// the "Merge all" that had this one after it (`Prs::stop_behind`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stopped_behind: String,
    /// The user put its merge card on hold, and when (`Prs::hold_merging`): theirs to merge until they
    /// press for it, also when the card is back from hold, by itself or because they let it go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<u64>,
    /// `held_ms`, and not known to be so: the cards on hold couldn't be read (`Decisions::holds_lost`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held_unknown: bool,
    /// What made it `held_ms`, when that isn't a hold.
    #[serde(skip_serializing_if = "HeldAs::hold")]
    pub held_as: HeldAs,
    /// What made it `stopped_ms`, when that isn't "Stop merging".
    #[serde(skip_serializing_if = "StoppedAs::said")]
    pub stopped_as: StoppedAs,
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
    /// What its failed checks came to, and which commits its session was asked to repair (`crate::failed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<crate::failed::Failed>,
    /// Its YouTrack ticket (`crate::youtrack`): made once, never twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<crate::youtrack::Ticket>,
}

/// What holds the tower's own merge of a PR until the user presses (`Pr::stopped_ms`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoppedAs {
    /// They stopped a "Merge all" that had it (or it was behind one that came back: `stopped_behind`).
    #[default]
    Said,
    /// It was closed without a merge, and opened again on GitHub.
    Reopened,
    /// Whether they stopped it isn't known: the file that said it was put aside (`Prs::go_on_without`).
    /// (Or a later tower wrote a word for it that this one doesn't know: its file reads all the same.)
    #[serde(other)]
    Unknown,
}

impl StoppedAs {
    fn said(&self) -> bool {
        *self == StoppedAs::Said
    }
}

/// What the user did that its merge waits for their press (`Pr::held_ms`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeldAs {
    /// They dismissed its merge card.
    Dismissed,
    /// They put it on hold. (Or a later tower wrote a word for it that this one doesn't know.)
    #[default]
    #[serde(other)]
    Hold,
}

impl HeldAs {
    fn hold(&self) -> bool {
        *self == HeldAs::Hold
    }
}

impl Pr {
    /// Why the tower doesn't merge it by itself, when it is stopped (`stopped_ms`).
    pub fn stopped_line(&self) -> String {
        match self.stopped_behind.as_str() {
            "" => match self.stopped_as {
                StoppedAs::Said => "you stopped its merge",
                StoppedAs::Unknown => "whether you had stopped it isn't known any more, so it waits for your press",
                StoppedAs::Reopened => "it was closed and opened again, so it waits for your press",
            }
            .into(),
            n => format!("it was to go in after {n}, which came back to you"),
        }
    }

    /// Why it isn't merged by itself, when its merge card was put on hold (`held_ms`).
    pub fn held_line(&self) -> Option<String> {
        let why = match self.held_as {
            _ if self.held_unknown => HOLDS_LOST,
            HeldAs::Hold => "you put its merge on hold, so it waits for your press",
            HeldAs::Dismissed => "you dismissed its merge card, so it waits for your press",
        };
        self.held_ms.map(|_| why.into())
    }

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
        for (of, own) in [("checks", "which"), ("failed", "of")] {
            if let Some(o) = v.get_mut(of).and_then(Value::as_object_mut) {
                o.remove(own);
            }
        }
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
            "failing" => crate::failed::words(self).unwrap_or_else(|| format!("{} check{} failing: {}", c.failing.len(), if c.failing.len() == 1 { "" } else { "s" }, c.failing.join(", "))),
            "pending" => format!("checks running ({} of {} done)", c.total - c.pending.len(), c.total),
            "passing" => "checks passing".into(),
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
        if crate::questions::own_command(&v) {
            continue;
        }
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
    is_prod(b) || matches!(b.to_lowercase().as_str(), "dev" | "develop" | "development" | "staging" | "stage" | "gh-pages")
}

// ---- what GitHub says ----

/// The fields asked of `gh pr view`.
pub const FIELDS: &str = "number,title,url,state,isDraft,mergeable,mergeStateStatus,statusCheckRollup,baseRefName,headRefName,headRefOid,mergedAt,closedAt,mergeCommit,body,createdAt";

/// The PR as `gh pr view --json FIELDS` gives it, onto `pr` (keeping who
/// made it and what the tower knows). For a copy: it asks GitHub which
/// workflows the repo switched off. In a step (`Prs::change`): `Look::onto`.
pub fn apply_gh(pr: &mut Pr, v: &Value) {
    let off = disabled_workflows(&pr.repo);
    apply_gh_without(pr, v, &off);
}

/// `apply_gh`, by what was asked before: `off`, the workflows switched off.
fn apply_gh_without(pr: &mut Pr, v: &Value, off: &[String]) {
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
    pr.checks = rollup_without(&v["statusCheckRollup"], off);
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
    // name → (when, outcome, which run): outcome 0 passed, 1 pending, 2 failed.
    let mut latest: BTreeMap<String, (String, u8, String)> = BTreeMap::new();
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
            (c["context"].as_str().unwrap_or("").to_string(), c["startedAt"].as_str().or(c["createdAt"].as_str()).unwrap_or("").to_string(), outcome)
        } else {
            let outcome = if c["status"].as_str().unwrap_or("") != "COMPLETED" {
                1
            } else {
                match c["conclusion"].as_str().unwrap_or("") {
                    "SUCCESS" | "NEUTRAL" | "SKIPPED" => 0,
                    _ => 2,
                }
            };
            let name = match (c["workflowName"].as_str().filter(|w| !w.is_empty()), c["name"].as_str().unwrap_or("")) {
                (Some(w), n) if w != n => format!("{w} / {n}"),
                (_, n) => n.to_string(),
            };
            (name, c["startedAt"].as_str().unwrap_or("").to_string(), outcome)
        };
        if name.is_empty() {
            continue;
        }
        let url = c["detailsUrl"].as_str().or(c["targetUrl"].as_str()).unwrap_or("");
        let which = format!("{when} {}", url.rsplit('/').next().unwrap_or(""));
        match latest.get_mut(&name) {
            Some((w, ..)) if *w > when => {}
            // (Two that began at the same moment: the same name for them however GitHub sorts them.)
            Some(l) if l.0 == when => (l.1, l.2) = (outcome, which.max(l.2.clone())),
            _ => {
                latest.insert(name, (when, outcome, which));
            }
        }
    }
    let mut c = Checks { total: latest.len(), off: skipped, ..Default::default() };
    for (name, (_, o, which)) in latest {
        match o {
            0 => c.passed += 1,
            1 => c.pending.push(name),
            _ => {
                c.failing.push(name);
                c.which.push(which);
            }
        }
    }
    c.state = if !c.failing.is_empty() {
        "failing"
    } else if !c.pending.is_empty() {
        "pending"
    } else if c.total > 0 {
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
}

impl Gate {
    pub fn view(&self) -> Value {
        json!({
            "can": self.blocked.is_none(),
            "blocked": self.blocked,
            "needs_override": self.needs_override,
            "warnings": self.warnings,
        })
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
    matches!(base.to_lowercase().as_str(), "main" | "master" | "prod" | "production" | "release" | "live")
}

/// Whether a `tower impact` verdict says nothing breaks.
fn verdict_is_clean(v: &str) -> bool {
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
        g.needs_override = Some(format!("{}. {}", capital(&pr.checks_line()), crate::failed::anyway(pr)));
    }
    if is_prod(&pr.base) {
        g.warnings.push(format!("It merges into {}: that ships to production.", pr.base));
    }
    match pr.checks.state.as_str() {
        "pending" => g.warnings.push(format!("{} check{} still running.", pr.checks.pending.len(), if pr.checks.pending.len() == 1 { " is" } else { "s are" })),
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
    }
    // What it breaks for others, and who uses it.
    if let Some(i) = pr.impact.as_ref().filter(|i| i.breaks()) {
        g.warnings.push(format!("{}.", i.line().trim_end_matches('.')));
    }
    // Its plan's checks that haven't passed: which, and how they stand.
    if let Some(v) = pr.validation.as_ref().filter(|v| !v.checks.is_empty() && !v.all_passed()) {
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

/// How long GitHub may take to answer, and to merge.
pub const ASK_LIMIT: Duration = Duration::from_secs(60);
const MERGE_LIMIT: Duration = Duration::from_secs(180);

fn gh(bin: &Path, args: &[&str]) -> Result<String> {
    gh_within(bin, args, ASK_LIMIT)
}

/// What `gh` says to `args`, or that it took longer than `limit` (then it is
/// stopped). The only way the tower runs it: one that hangs holds up one
/// look, not every one after it.
pub fn gh_within(bin: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    let what = format!("gh {}", args.iter().take(2).copied().collect::<Vec<_>>().join(" "));
    let out = crate::hc::output_within(cmd, &what, limit).with_context(|| format!("running {}", bin.display()))?;
    if out.code != 0 {
        let e = out.stderr.trim();
        bail!("{}", if e.is_empty() { format!("{what} failed") } else { e.to_string() });
    }
    Ok(out.stdout)
}

thread_local! {
    /// This thread is in a step (`Prs::change`): everybody else waits for it.
    static IN_STEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A step under the store's lock, until it is dropped.
struct Step;

impl Step {
    fn begin() -> Step {
        IN_STEP.set(true);
        Step
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        IN_STEP.set(false);
    }
}

/// `what` is asked here: of GitHub, a program, a model. Never in a step, where
/// all who read or change a PR would wait for the answer. (In a debug build,
/// the tests', it fails there.)
pub fn outside_a_step(what: &str) {
    debug_assert!(!IN_STEP.get(), "{what} asked while every PR is locked: ask first, then change");
}

/// A look at a PR on GitHub: what it said, and which look it was. Asked
/// before the step it goes into, so by then the PR may have moved on.
struct Look {
    /// Counted as they begin.
    n: u64,
    said: Result<Value>,
    /// The workflows its repo switched off.
    off: Vec<String>,
}

impl Look {
    fn at(bin: &Path, pr: &Pr) -> Look {
        static LOOKS: AtomicU64 = AtomicU64::new(1);
        let n = LOOKS.fetch_add(1, Ordering::SeqCst);
        let said = fetch(bin, &pr.repo, pr.number);
        let off = if said.is_ok() { disabled_workflows(&pr.repo) } else { vec![] };
        Look { n, said, off }
    }

    /// Whether `pr` says more by now: a look that began after this one is in
    /// it already. One that merged stays merged, whatever GitHub's answer
    /// (it can be behind itself).
    fn outdated(&self, pr: &Pr) -> bool {
        let merged = self.said.as_ref().is_ok_and(|v| v["state"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("merged")));
        !merged && (self.n < pr.look || pr.state == "merged")
    }

    /// What it said, onto `pr`.
    fn onto(&self, pr: &mut Pr) {
        match &self.said {
            Ok(v) => {
                apply_gh_without(pr, v, &self.off);
                (pr.error, pr.look) = (None, self.n);
            }
            Err(e) => pr.error = Some(format!("{e:#}")),
        }
    }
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

/// What merging a PR changes in its base as that is now: what its score
/// and the search for who depends on it read (`crate::impact`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Merging {
    pub files: Vec<crate::impact::FileDiff>,
    /// Its head commit, and its base's newest one: what was compared.
    pub head: String,
    pub base: String,
}

impl Merging {
    /// Its files, each once, by the path it has now.
    pub fn names(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }

    /// Every path in it: a file that moved is there by its old one too.
    pub fn paths(&self) -> Vec<String> {
        self.files.iter().flat_map(|f| std::iter::once(&f.path).chain(&f.was)).cloned().collect()
    }
}

const MERGING: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){\
state mergeable changedFiles headRefOid baseRef{target{oid}} potentialMergeCommit{oid changedFilesIfAvailable parents(first:3){nodes{oid}}} \
mergeCommit{oid changedFilesIfAvailable parents(first:3){nodes{oid}}}}}}";

/// GitHub names this many files of two compared commits at most, and doesn't say when there are more.
const COMPARED_MAX: usize = 300;

/// GitHub's own list of the files a change has, to its last page. `count`:
/// how many it says there are; None: of two compared commits. Err: the
/// list isn't whole, or not of the same change.
fn listed(bin: &Path, path: &str, count: Option<u64>) -> Result<Vec<crate::impact::FileDiff>> {
    let compared = count.is_none();
    // (Two compared: the files are all on the first page, the next ones only have more commits.)
    let out = if compared { gh(bin, &["api", &format!("{path}?per_page=1")])? } else { gh(bin, &["api", &format!("{path}?per_page=100"), "--paginate"])? };
    let mut all = vec![];
    for page in serde_json::Deserializer::from_str(&out).into_iter::<Value>() {
        let page = page.context("reading GitHub's list of its files")?;
        for f in page.as_array().or(page["files"].as_array()).context("GitHub doesn't name its files")? {
            all.push(crate::impact::FileDiff {
                path: f["filename"].as_str().context("GitHub names a file without its path")?.to_string(),
                was: f["previous_filename"].as_str().map(String::from),
                gone: f["status"] == "removed",
                unread: true,
                ..Default::default()
            });
        }
    }
    match count {
        _ if all.is_empty() => bail!("GitHub names no file of it"),
        Some(n) if n != all.len() as u64 => bail!("GitHub names {} of its {n} files", all.len()),
        None if all.len() >= COMPARED_MAX => bail!("it changes more files than GitHub names"),
        _ => Ok(all),
    }
}

/// What a change's diff says (`text`) and GitHub's list of its files: those
/// of the diff, and those only the list has. A file in either one counts.
fn read_both(text: &str, list: Vec<crate::impact::FileDiff>) -> Result<(Vec<crate::impact::FileDiff>, Vec<crate::impact::FileDiff>)> {
    let mut files = crate::impact::parse_diff(text);
    let mut besides = vec![];
    for l in list {
        match files.iter_mut().find(|f| unquoted(&f.path) == l.path) {
            Some(f) if l.was.is_none() || f.was.as_deref().map(unquoted) == l.was => {}
            Some(f) if f.was.is_none() => f.was = l.was,
            _ => besides.push(l),
        }
    }
    if files.is_empty() && besides.is_empty() {
        bail!("GitHub shows no change in it");
    }
    Ok((files, besides))
}

/// A path as it is. (A diff writes one with other letters than ASCII in quotes, their bytes as numbers.)
fn unquoted(path: &str) -> String {
    let (bytes, mut out, mut at) = (path.as_bytes(), vec![], 0);
    while let Some(&b) = bytes.get(at) {
        at += 1;
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let number = bytes.get(at..at + 3).and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
        at += if number.is_some() { 3 } else { 1 };
        out.extend(number.or_else(|| {
            Some(match bytes.get(at - 1)? {
                b't' => b'\t',
                b'n' => b'\n',
                c => *c,
            })
        }));
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What merging a PR would change in its base's newest commit.
///
/// Not `gh pr diff`: that compares with where the PR once left its base. For
/// one stacked on another, GitHub goes on giving the lower one's changes as
/// its own after that was merged. So, for an open PR:
/// - GitHub's own test merge of the two, when it is of this head into this
///   base (it isn't made again at once when the base moves);
/// - else the head compared with the base's newest commit, without what the
///   base has already: a file that is the same in both, and, when the two
///   merge without a conflict, a line taken away that the base no longer
///   has. That is never less than what the merge changes.
///
/// A merged one: what its merge commit changed; closed, or merged another
/// way: its diff, as GitHub keeps it. Err: GitHub couldn't say (or
/// the diff is too large for it), and then nobody knows what it changes.
///
/// Its files are those of the diff and those GitHub's own list of the same
/// commits names (`listed`); without that list, whole, it isn't read.
pub fn fetch_merging(bin: &Path, repo: &str, number: u64) -> Result<Merging> {
    let (owner, name) = repo.split_once('/').with_context(|| format!("{repo} is no owner/repo"))?;
    let out = gh(
        bin,
        &["api", "graphql", "-f", &format!("query={MERGING}"), "-f", &format!("owner={owner}"), "-f", &format!("name={name}"), "-F", &format!("number={number}")],
    )?;
    let v: Value = serde_json::from_str(&out).context("reading gh's answer")?;
    let pr = &v["data"]["repository"]["pullRequest"];
    let word = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(String::from);
    let head = word(&pr["headRefOid"]).context("GitHub gives no head commit for it")?;
    let diff = |of: &str, count: Option<u64>| {
        let text = gh(bin, &["api", &format!("repos/{repo}/{of}"), "-H", "Accept: application/vnd.github.diff"])?;
        read_both(&text, listed(bin, &format!("repos/{repo}/{of}"), count)?)
    };
    let whole = |(mut files, besides): (Vec<crate::impact::FileDiff>, Vec<_>)| {
        files.extend(besides);
        files
    };
    let made_of = |c: &Value, m: &str| c["changedFilesIfAvailable"].as_u64().context("GitHub doesn't say how many files it changes").and_then(|n| diff(&format!("commits/{m}"), Some(n))).map(whole);
    let parents = |c: &Value| c["parents"]["nodes"].as_array().into_iter().flatten().filter_map(|p| word(&p["oid"])).collect::<Vec<_>>();
    if pr["state"].as_str().is_some_and(|s| s != "OPEN") {
        let made = &pr["mergeCommit"];
        if let Some(m) = word(&made["oid"]).filter(|_| parents(made).get(1) == Some(&head)) {
            return Ok(Merging { files: made_of(made, &m)?, head, base: String::new() });
        }
        let count = pr["changedFiles"].as_u64().context("GitHub doesn't say how many files it changes")?;
        let text = gh(bin, &["pr", "diff", &number.to_string(), "--repo", repo])?;
        let files = whole(read_both(&text, listed(bin, &format!("repos/{repo}/pulls/{number}/files"), Some(count))?)?);
        return Ok(Merging { files, head, base: String::new() });
    }
    let base = word(&pr["baseRef"]["target"]["oid"]).context("its base branch is gone")?;
    let made = &pr["potentialMergeCommit"];
    if let Some(m) = word(&made["oid"]).filter(|_| parents(made) == [base.clone(), head.clone()]) {
        return Ok(Merging { files: made_of(made, &m)?, head, base });
    }
    let (mut files, besides) = diff(&format!("compare/{base}...{head}"), None)?;
    // (One that can't be read, or is too long to be whole: every file stays.)
    if let (Some(ours), Some(theirs)) = (tree(bin, repo, &base), tree(bin, repo, &head)) {
        // (A path in neither, of a file the diff doesn't delete, was read wrong: it stays.)
        files.retain(|f| std::iter::once(&f.path).chain(&f.was).any(|p| ours.get(p) != theirs.get(p) || p.contains('\\') || (!f.gone && !theirs.contains_key(&f.path))));
        if pr["mergeable"] == "MERGEABLE" {
            for f in files.iter_mut().filter(|f| !f.removed.is_empty()) {
                // Only one that others changed too since it left the base.
                let Some((_, id)) = ours.get(f.was.as_ref().unwrap_or(&f.path)).filter(|(_, id)| f.old.is_empty() || !id.starts_with(&f.old)) else { continue };
                if let Ok(text) = gh(bin, &["api", &format!("repos/{repo}/git/blobs/{id}"), "-H", "Accept: application/vnd.github.raw+json"]) {
                    let has: std::collections::HashSet<&str> = text.lines().collect();
                    f.removed.retain(|l| has.contains(l.as_str()));
                }
            }
        }
    }
    // (What only the list has isn't sorted out: nobody has read what is in it.)
    Ok(Merging { files: whole((files, besides)), head, base })
}

const LANDED: &str = "query($owner:String!,$name:String!,$branch:String!){repository(owner:$owner,name:$name){\
defaultBranchRef{name} \
from:pullRequests(headRefName:$branch,last:20){nodes{number state baseRefName mergedAt isCrossRepository}} \
into:pullRequests(baseRefName:$branch,states:MERGED){totalCount}}}";

/// A branch this many PRs went into is one that lives on, whatever its name.
const LIVES_ON: u64 = 10;

/// Where `branch` landed with its PR `own`, which the caller saw go in: from
/// then on nothing takes along what goes into that branch, a push to it
/// neither. For a PR that is in the branch already, with when that was
/// (`merged_ms`): whether it came too late. None: it goes on, being the
/// repo's default, one many PRs went into, or one with another PR of its own
/// open. Only for a stack: that a branch was merged once says nothing of a
/// PR on its own (those that live on have all sorts of names).
pub fn landed(bin: &Path, repo: &str, branch: &str, own: u64, merged_ms: Option<u64>) -> Result<Option<String>> {
    let (owner, name) = repo.split_once('/').with_context(|| format!("{repo} is no owner/repo"))?;
    let given = [format!("query={LANDED}"), format!("owner={owner}"), format!("name={name}"), format!("branch={branch}")];
    let args: Vec<&str> = ["api", "graphql"].into_iter().chain(given.iter().flat_map(|g| ["-f", g.as_str()])).collect();
    let v: Value = serde_json::from_str(&gh(bin, &args)?).context("reading gh's answer")?;
    landed_in(&v["data"]["repository"], branch, own, merged_ms)
}

fn landed_in(repo: &Value, branch: &str, own: u64, merged_ms: Option<u64>) -> Result<Option<String>> {
    let Some(all) = repo["from"]["nodes"].as_array() else { bail!("GitHub doesn't say what became of {branch}") };
    let fork = |p: &Value| p["isCrossRepository"] == true;
    let mine = |p: &Value| p["number"] == own;
    if repo["defaultBranchRef"]["name"] == branch
        || repo["into"]["totalCount"].as_u64().unwrap_or(0) >= LIVES_ON
        // (Right after its merge GitHub's list may still have `own` as open.)
        || all.iter().any(|p| !fork(p) && !mine(p) && p["state"] == "OPEN")
        // A fork's branch, which only has the same name.
        || all.iter().any(|p| fork(p) && mine(p))
    {
        return Ok(None);
    }
    let at = |p: &Value| p["mergedAt"].as_str().and_then(crate::releases::ms_of_iso);
    let last = all.iter().filter(|p| !fork(p) && (mine(p) || p["state"] == "MERGED")).max_by_key(|p| at(p));
    if let Some(ms) = merged_ms {
        let Some(last) = last.and_then(at) else { bail!("GitHub doesn't say when {branch} landed") };
        if last >= ms {
            return Ok(None);
        }
    }
    Ok(Some(last.and_then(|p| p["baseRefName"].as_str()).unwrap_or("its base").to_string()))
}

/// What `head` changes since it left `base` (two commits), as GitHub compares them.
pub fn fetch_changes(bin: &Path, repo: &str, base: &str, head: &str) -> Result<Vec<crate::impact::FileDiff>> {
    let text = gh(bin, &["api", &format!("repos/{repo}/compare/{base}...{head}"), "-H", "Accept: application/vnd.github.diff"])?;
    Ok(crate::impact::parse_diff(&text))
}

/// Every file of a commit, with its mode and its content's id.
fn tree(bin: &Path, repo: &str, commit: &str) -> Option<std::collections::HashMap<String, (String, String)>> {
    let v: Value = serde_json::from_str(&gh(bin, &["api", &format!("repos/{repo}/git/trees/{commit}?recursive=1")]).ok()?).ok()?;
    if v["truncated"] != false {
        return None;
    }
    let files = v["tree"].as_array()?.iter().filter(|e| e["type"] != "tree");
    files.map(|e| Some((e["path"].as_str()?.to_string(), (e["mode"].as_str()?.to_string(), e["sha"].as_str()?.to_string())))).collect()
}

/// The newest commit of a branch.
pub fn fetch_tip(bin: &Path, repo: &str, branch: &str) -> Result<String> {
    let tip = gh(bin, &["api", &format!("repos/{repo}/git/ref/heads/{branch}"), "--jq", ".object.sha"])?.trim().to_string();
    if tip.is_empty() { bail!("GitHub gives no commit for {branch}") } else { Ok(tip) }
}

/// The commit before `sha` on the branch it was made on: its first parent.
pub fn parent(bin: &Path, repo: &str, sha: &str) -> Result<String> {
    let of = gh(bin, &["api", &format!("repos/{repo}/commits/{sha}"), "--jq", ".parents[0].sha"])?.trim().to_string();
    if of.is_empty() { bail!("GitHub gives no commit before {sha}") } else { Ok(of) }
}

/// The repo's default merge method for this user: `--merge`, `--squash` or `--rebase`.
pub fn merge_method(bin: &Path, repo: &str) -> String {
    let v: Value = gh(bin, &["repo", "view", repo, "--json", "viewerDefaultMergeMethod"]).ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
    match v["viewerDefaultMergeMethod"].as_str().unwrap_or("") {
        "SQUASH" => "--squash",
        "REBASE" => "--rebase",
        _ => "--merge",
    }
    .into()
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
/// default method, never `--admin`, pinned to `sha`, and only into `base`,
/// as they saw it (empty: they weren't shown it). Returns the PR as GitHub
/// has it afterwards.
pub fn merge(bin: &Path, repo: &str, number: u64, sha: &str, base: &str, override_failing: bool) -> Result<Pr, Refusal> {
    merge_when(bin, repo, number, sha, base, override_failing, None, None)
}

/// `merge`, for one of several the user confirmed at once ("Merge all"),
/// whose turn may come long after that: `still` is asked last, when nothing
/// stands between it and the merge. A stop pressed while GitHub answered
/// still counts (Err: why; `Refusal::Changed`).
pub fn merge_unless_stopped(bin: &Path, repo: &str, number: u64, sha: &str, base: &str, still: Still) -> Result<Pr, Refusal> {
    merge_when(bin, repo, number, sha, base, false, None, Some(still))
}

/// The tower's own merge of `number`, which nobody confirms: only into
/// `base` (GitHub pins a merge to the head, never to the base), at `sha`,
/// with every check finished and passed as GitHub has it right before the
/// merge. `still` is asked last, when nothing stands between it and the
/// merge: what the tower was told while GitHub answered (a break) stops it
/// (Err: why). `Refusal::Changed` else: it is looked at again.
pub fn merge_own(bin: &Path, repo: &str, number: u64, sha: &str, base: &str, still: Still) -> Result<Pr, Refusal> {
    merge_when(bin, repo, number, sha, base, false, Some(still), None)
}

/// `Prs::stopped`, of the PR as it is.
fn stopped_by(pr: Option<&Pr>) -> Result<(), String> {
    match pr {
        Some(pr) if pr.held_ms.is_some() => Err(pr.held_line().unwrap_or_default()),
        Some(pr) if pr.stopped_ms.is_none() => Ok(()),
        Some(pr) if pr.stopped_behind.is_empty() && pr.stopped_as.said() => Err("you stopped the merging".into()),
        Some(pr) => Err(pr.stopped_line()),
        None => Err("it went from the store".into()),
    }
}

/// Whether the tower still wants to merge it, by all it knows now.
pub type Still<'a> = &'a dyn Fn() -> Result<(), String>;

#[allow(clippy::too_many_arguments)]
fn merge_when(bin: &Path, repo: &str, number: u64, sha: &str, base: &str, override_failing: bool, own: Option<Still>, still: Option<Still>) -> Result<Pr, Refusal> {
    // Asked first for the tower's own, so nothing stands between its look and its merge.
    let method = own.map(|_| merge_method(bin, repo));
    let mut pr = Pr { repo: repo.into(), number, ..Default::default() };
    let v = fetch(bin, repo, number).map_err(|e| Refusal::Failed(format!("Couldn't look at it: {e:#}")))?;
    apply_gh(&mut pr, &v);
    let g = gate(&pr);
    if let Some(b) = g.blocked {
        return Err(Refusal::Blocked(b));
    }
    if !sha.is_empty() && pr.head_sha != sha {
        return Err(Refusal::Changed("It has new commits since you confirmed: look at it again.".into()));
    }
    if own.is_none() && !base.is_empty() && pr.base != base {
        return Err(Refusal::Changed(format!("It merges into {} now, not into {base} as you saw it: look at it again.", pr.base)));
    }
    if own.is_some() {
        if sha.is_empty() || base.is_empty() || pr.base != base {
            return Err(Refusal::Changed(format!("it merges into {} now, not {base}", if pr.base.is_empty() { "?" } else { &pr.base })));
        }
        if pr.checks.state != "passing" {
            return Err(Refusal::Changed(format!("its checks don't all pass now: {}", pr.checks_line())));
        }
    }
    if let Some(o) = g.needs_override
        && !override_failing
    {
        return Err(Refusal::NeedsOverride(o));
    }
    let method = method.unwrap_or_else(|| merge_method(bin, repo));
    let n = number.to_string();
    if let Some(still) = own.or(still) {
        still().map_err(Refusal::Changed)?;
    }
    let made = gh_within(bin, &["pr", "merge", &n, "--repo", repo, &method, "--match-head-commit", &pr.head_sha], MERGE_LIMIT);
    if let Ok(v) = fetch(bin, repo, number) {
        apply_gh(&mut pr, &v);
    }
    match made {
        // (Merged all the same: GitHub did it, and its answer never came.)
        Err(e) if pr.state != "merged" => Err(Refusal::Failed(format!("{e:#}"))),
        _ => Ok(pr),
    }
}

// ---- the store ----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    prs: Vec<Pr>,
    /// When the user went on without the file before this one (`Prs::go_on_without`; 0: they never did).
    #[serde(skip_serializing_if = "is_zero")]
    anew_ms: u64,
    /// When it last wasn't known which merges are on hold (`Prs::holds_unknown`; 0: always known). A PR from before then
    /// that is found later may be one of them: they can hold one that isn't known here.
    #[serde(skip_serializing_if = "is_zero")]
    holds_lost_ms: u64,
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
type Token = (String, String, crate::merges::As, u64);

/// PRs found while their session's turn went on, by session (`Prs::opened_mid_turn`).
type MidTurn = BTreeMap<String, Vec<(String, u64)>>;

/// A PR found while none was taken in (`Prs::shut`), with what `found_as` was told of it.
#[derive(Debug, Clone, PartialEq)]
struct Missed {
    pr: (String, u64),
    session: String,
    name: String,
    space: Option<String>,
    waiting: bool,
    mention: bool,
}

/// A PR found while GitHub couldn't say what it is: asked about again (`Prs::take_missed`).
#[derive(Debug, Clone, PartialEq)]
struct Unanswered {
    found: Missed,
    /// How often it was asked, since when, and when it is next (unix ms).
    tries: u32,
    since_ms: u64,
    next_ms: u64,
}

/// How long GitHub is asked about a PR it couldn't say anything about.
const ASKED_FOR_MS: u64 = 24 * 60 * MIN;

/// GitHub's word that there is no such PR: that is an answer.
fn no_such_pr(e: &anyhow::Error) -> bool {
    let e = format!("{e:#}");
    ["Could not resolve to a", "no pull requests found"].iter().any(|s| e.contains(s))
}

/// Why no new PR is taken in now, when it isn't for this store (None: they are).
pub type HoldNew = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// The PRs the tower knows, kept in `prs.json`; the daemon's is the only one writing.
///
/// It is read once, at the start, and is what the store holds from then on.
/// A file that is there and can't be read then keeps the store shut
/// (`unread`): it knows no PR, takes none in and writes nothing, so what the
/// user said of one (a stop, a merge that failed) is never begun anew. It is
/// tried again (`read_again`) until it reads.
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
    on_owner: Arc<OnceLock<OnOwner>>,
    /// Phone confirmations: token → (key, device, head sha, until).
    tokens: Arc<Mutex<BTreeMap<String, Token>>>,
    /// PRs found while their session was in a turn (`opened_mid_turn`), by
    /// session: that turn's end is on them, as if it had named them.
    mid_turn: Arc<Mutex<MidTurn>>,
    /// Chat entries are written to the history (the daemon's; tests keep none).
    chat: bool,
    /// `[prs] repair_failed_checks`, as `fixes::tick` last read it.
    repairs: Arc<AtomicBool>,
    /// Why what `path` holds isn't known; None: it is.
    unread: Arc<Mutex<Option<crate::kept::Unread>>>,
    /// Why no new PR may come in for another's sake (`hold_new`).
    hold_new: Arc<OnceLock<HoldNew>>,
    /// The PRs found meanwhile: looked at once they may (`take_missed`).
    missed: Arc<Mutex<Vec<Missed>>>,
    /// Those GitHub said nothing about as they were found: asked again (`take_missed`).
    unanswered: Arc<Mutex<Vec<Unanswered>>>,
    /// The last write failed: it is written again (`save_again`).
    unsaved: Arc<AtomicBool>,
    /// Those whose merge is out: GitHub is asked for it now (`sets_out`).
    out: Arc<Mutex<Vec<String>>>,
    /// `File::anew_ms`.
    anew_ms: Arc<AtomicU64>,
    /// `File::holds_lost_ms`.
    holds_lost_ms: Arc<AtomicU64>,
    /// When the user last let go of a PR's hold (`let_go`). Only for a look that began before (`hold_for`).
    let_gos: Arc<Mutex<BTreeMap<String, u64>>>,
}

/// A merge that is out (`Prs::sets_out`), kept until it is known what came of it.
pub struct Out {
    key: String,
    all: Arc<Mutex<Vec<String>>>,
}

impl Drop for Out {
    fn drop(&mut self) {
        let mut all = self.all.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = all.iter().position(|k| *k == self.key) {
            all.remove(i);
        }
    }
}

pub fn path_in(ui_dir: &Path) -> PathBuf {
    ui_dir.join("prs.json")
}

/// What `prs.json` holds, for readers (the orb). While it can't be read: what it last held for this program.
pub fn load_from(ui_dir: &Path) -> BTreeMap<String, Pr> {
    static LAST: Mutex<BTreeMap<PathBuf, BTreeMap<String, Pr>>> = Mutex::new(BTreeMap::new());
    let (path, mut last) = (path_in(ui_dir), LAST.lock().unwrap_or_else(|e| e.into_inner()));
    if let Ok(f) = crate::kept::read::<File>(&path) {
        last.insert(path.clone(), f.prs.into_iter().map(|p| (p.key(), p)).collect());
    }
    last.get(&path).cloned().unwrap_or_default()
}

/// The daemon's store, once it runs (the asks' turn ends report to it).
static DAEMON: OnceLock<Prs> = OnceLock::new();

pub fn daemon() -> Option<&'static Prs> {
    DAEMON.get()
}

const MIN: u64 = 60_000;

/// How long after a PR was closed without a merge GitHub is asked whether it is open again.
const REOPENED_WITHIN_MS: u64 = 24 * 60 * MIN;

/// When a PR is due to be looked at again (None: never).
pub fn next_check(pr: &Pr) -> Option<u64> {
    if pr.settled {
        return None;
    }
    if !pr.open() {
        // Closed: once more, a minute on (GitHub's final word). Merged, then never; else it may be
        // opened again: every quarter of an hour for a day (`Prs::poll`).
        let closed = pr.closed_ms.unwrap_or(pr.checked_ms);
        return Some(if pr.state == "merged" || pr.checked_ms <= closed { closed + MIN } else { pr.checked_ms + 15 * MIN });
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
        let (f, unread) = match crate::kept::read_patiently::<File>(&path) {
            Ok(f) => (f, None),
            Err(e) => {
                eprintln!("[prs] {} can't be read ({e}): no PR is known, taken in or merged until it can", path.display());
                (File::default(), Some(e))
            }
        };
        Prs {
            path,
            gh,
            anew_ms: Arc::new(AtomicU64::new(f.anew_ms)),
            holds_lost_ms: Arc::new(AtomicU64::new(f.holds_lost_ms)),
            inner: Arc::new(Mutex::new(of_file(f))),
            version: Arc::default(),
            on_change: Arc::default(),
            on_merged: Arc::default(),
            on_score: Arc::default(),
            on_unreported: Arc::default(),
            on_owner: Arc::default(),
            tokens: Arc::default(),
            mid_turn: Arc::default(),
            chat: false,
            repairs: Arc::default(),
            unread: Arc::new(Mutex::new(unread)),
            hold_new: Arc::default(),
            missed: Arc::default(),
            unanswered: Arc::default(),
            let_gos: Arc::default(),
            unsaved: Arc::default(),
            out: Arc::default(),
        }
    }

    /// Why what its file holds isn't known (None: it is).
    pub fn unread(&self) -> Option<crate::kept::Unread> {
        self.unread.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file again, when it couldn't be: true when it reads now,
    /// and the store holds what it holds.
    pub fn read_again(&self) -> bool {
        if self.unread().is_none() {
            return false;
        }
        let mut all = self.lock();
        match crate::kept::read::<File>(&self.path) {
            Ok(f) => {
                self.anew_ms.fetch_max(f.anew_ms, Ordering::SeqCst);
                self.holds_lost_ms.fetch_max(f.holds_lost_ms, Ordering::SeqCst);
                *all = of_file(f);
            }
            Err(e) => {
                *self.unread.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                return false;
            }
        }
        self.follow_repairs(&mut all);
        eprintln!("[prs] {} reads again: {} PR(s) known", self.path.display(), all.len());
        *self.unread.lock().unwrap_or_else(|e| e.into_inner()) = None;
        drop(all);
        self.version.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// The user goes on without the file (it can't be read): it is put aside
    /// whole, under a name of its own beside the UI folder, and the store
    /// begins with none. Where it is now; None: it reads again, and holds.
    pub fn go_on_without(&self) -> std::io::Result<Option<PathBuf>> {
        if self.unread().is_none() || self.read_again() {
            return Ok(None);
        }
        let folder = self.path.parent().and_then(Path::parent).unwrap_or(Path::new("."));
        let to = crate::kept::aside(&self.path, folder)?;
        // (Before any is taken in: what the user stopped was in that file. With no room to write that down, nothing is
        // changed: a new start would take each PR for one that nobody stopped.)
        let was = self.anew_ms.swap(crate::history::now_ms(), Ordering::SeqCst);
        if let Err(e) = self.write(&BTreeMap::new()) {
            self.anew_ms.store(was, Ordering::SeqCst);
            std::fs::rename(&to, &self.path)?;
            return Err(e);
        }
        self.read_again();
        Ok(Some(to))
    }

    /// When no new PR may come in though this file reads (the reviews' can't be, say): why.
    pub fn hold_new(&self, f: HoldNew) {
        let _ = self.hold_new.set(f);
    }

    /// Why no new PR is taken in now (None: they are).
    pub fn shut(&self) -> Option<String> {
        self.unread().map(|e| format!("the tower's file of its PRs can't be read ({e})")).or_else(|| self.hold_new.get().and_then(|f| f()))
    }

    /// The PRs found while none was taken in, looked at now. The open ones.
    pub fn take_missed(&self) -> Vec<Pr> {
        self.take_missed_at(crate::history::now_ms())
    }

    /// (And those GitHub couldn't say anything about when they were found, each after a longer while.)
    fn take_missed_at(&self, now: u64) -> Vec<Pr> {
        if self.shut().is_some() {
            return vec![];
        }
        let due: Vec<Unanswered> = {
            let mut all = self.unanswered.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|u| now.saturating_sub(u.since_ms) < ASKED_FOR_MS);
            all.iter().filter(|u| u.next_ms <= now).cloned().collect()
        };
        let mut came = vec![];
        for u in due {
            let m = &u.found;
            came.extend(self.found_as(std::slice::from_ref(&m.pr), &m.session, &m.name, m.space.as_deref(), m.waiting, m.mention));
            // (Still nothing: it has its next time by now.)
            self.unanswered.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| x.found.pr != m.pr || x.found.session != m.session || x.tries != u.tries);
        }
        let missed = std::mem::take(&mut *self.missed.lock().unwrap_or_else(|e| e.into_inner()));
        came.extend(missed.into_iter().flat_map(|m| self.found_as(&[m.pr], &m.session, &m.name, m.space.as_deref(), m.waiting, m.mention)));
        came
    }

    /// GitHub couldn't say what this one is: asked again in a minute, then after twice as long each
    /// time, an hour at most, for a day. (Nobody may name it again, and the sweep looks once.)
    fn ask_later(&self, found: Missed) {
        let now = crate::history::now_ms();
        let mut all = self.unanswered.lock().unwrap_or_else(|e| e.into_inner());
        match all.iter_mut().find(|u| u.found.pr == found.pr && u.found.session == found.session) {
            Some(u) => {
                (u.found.waiting, u.found.mention) = (u.found.waiting || found.waiting, u.found.mention && found.mention);
                u.next_ms = now + (MIN << u.tries.min(6)).min(60 * MIN);
                u.tries += 1;
            }
            None => all.push(Unanswered { found, tries: 1, since_ms: now, next_ms: now + MIN }),
        }
    }

    /// The PR `k`, for what somebody asked to do with it. Err: it isn't
    /// known, or none is (its file can't be read): said so.
    pub fn known(&self, k: &str) -> Result<Pr> {
        match self.unread() {
            Some(e) => bail!("the tower's file of its PRs can't be read ({e}): nothing is done with {k} until it can"),
            None => self.get(k).with_context(|| format!("the tower doesn't know {k}")),
        }
    }

    /// "Stop merging": none of `keys` still open is merged by the tower
    /// itself until the user presses for it again (`press_again`). It
    /// stands over a restart. Their keys, as marked.
    pub fn stop_merging(&self, keys: &[String]) -> Vec<String> {
        self.stop_for(keys, "", StoppedAs::Said)
    }

    /// The same for what a "Merge all" had after `number` ("#12"), which came
    /// back to the user: the order was theirs, so nothing goes in past it by itself.
    pub fn stop_behind(&self, keys: &[String], number: &str) -> Vec<String> {
        self.stop_for(keys, number, StoppedAs::Said)
    }

    /// (The user's own stop is the newer word than a chain's end; never the other way round.
    /// Said once more it counts from then: a press put in place just now is older than it.)
    fn stop_for(&self, keys: &[String], behind: &str, how: StoppedAs) -> Vec<String> {
        let now = crate::history::now_ms();
        let stop = |pr: &mut Pr| {
            if !pr.open() || !behind.is_empty() && pr.stopped_ms.is_some() {
                return Change::None;
            }
            let as_before = pr.stopped_ms.is_some() && pr.stopped_behind.is_empty() && pr.stopped_as == how;
            (pr.stopped_ms, pr.stopped_behind, pr.stopped_as) = (Some(now), behind.to_string(), how);
            if as_before { Change::Quiet } else { Change::Told("update") }
        };
        keys.iter().filter(|k| self.change(k, stop).is_some()).cloned().collect()
    }

    /// The user put the merge card of these PRs on hold at `since_ms`: none of them is merged by the tower
    /// itself, whatever is pushed, agreed or turns green, until they press for it (`let_go`): "Back to waiting"
    /// has them wait for the user. It stands over a restart. Their keys, as marked. (Said again of the same
    /// hold it changes nothing.)
    pub fn hold_merging(&self, keys: &[String], since_ms: u64) -> Vec<String> {
        self.hold_for(keys, since_ms, false, HeldAs::Hold)
    }

    /// One of the two: on hold, or their card dismissed (`wiped`).
    pub fn hold_as(&self, keys: &[String], since_ms: u64, wiped: bool) -> Vec<String> {
        if wiped { self.dismissed_merging(keys, since_ms) } else { self.hold_merging(keys, since_ms) }
    }

    /// The same when they dismissed the merge card of these PRs: none of them goes in behind their back.
    pub fn dismissed_merging(&self, keys: &[String], at_ms: u64) -> Vec<String> {
        self.hold_for(keys, at_ms, false, HeldAs::Dismissed)
    }

    /// The same for every open PR when the cards on hold couldn't be read: what isn't known counts as held. One from
    /// before then that is found later as well (`found_as`).
    pub fn holds_unknown(&self, now: u64) -> Vec<String> {
        {
            let all = self.lock();
            self.holds_lost_ms.fetch_max(now, Ordering::SeqCst);
            self.save(&all);
        }
        let new: Vec<String> = self.list().iter().filter(|p| p.held_ms.is_none()).map(Pr::key).collect();
        self.hold_for(&new, now, true, HeldAs::Hold)
    }

    fn hold_for(&self, keys: &[String], since_ms: u64, unknown: bool, how: HeldAs) -> Vec<String> {
        let mark = |pr: &mut Pr| {
            let known = pr.held_ms.is_some() && pr.held_unknown == unknown;
            // (An older hold than their last word on it: read by a look just before that.)
            let over = self.let_gos.lock().unwrap_or_else(|e| e.into_inner()).get(&pr.key()).is_some_and(|at| *at >= since_ms);
            if !pr.open() || over || known && pr.held_ms >= Some(since_ms) {
                return Change::None;
            }
            let as_before = known && pr.held_as == how;
            (pr.held_ms, pr.held_unknown, pr.held_as) = (Some(since_ms), unknown, how);
            if as_before { Change::Quiet } else { Change::Told("update") }
        };
        keys.iter().filter(|k| self.change(k, mark).is_some()).cloned().collect()
    }

    /// The hold on the merge of `k` is over: the user pressed for it at `at_ms`. A stop of theirs stands.
    /// (A hold since then is the newer word: it stands as well.)
    pub fn let_go(&self, k: &str, at_ms: u64) {
        self.let_gos.lock().unwrap_or_else(|e| e.into_inner()).entry(k.to_string()).and_modify(|at| *at = at_ms.max(*at)).or_insert(at_ms);
        self.change(k, |pr| {
            if pr.held_ms.is_none_or(|at| at > at_ms) {
                return Change::None;
            }
            (pr.held_ms, pr.held_unknown, pr.held_as) = (None, false, HeldAs::Hold);
            Change::Told("update")
        });
    }

    /// The user pressed for `k` again, at `pressed_ms`: what they stopped before that is over.
    /// (A stop since then is the newer word: it stands.)
    pub fn press_again(&self, k: &str, pressed_ms: u64) {
        self.change(k, |pr| {
            if pr.stopped_ms.is_none_or(|at| at > pressed_ms) {
                return Change::None;
            }
            (pr.stopped_ms, pr.stopped_behind, pr.stopped_as) = (None, String::new(), StoppedAs::Said);
            Change::Told("update")
        });
    }

    /// Whether the user stopped its merge, or holds it. Not known any more: as if they had.
    pub fn stopped(&self, k: &str) -> Result<(), String> {
        stopped_by(self.get(k).as_ref())
    }

    /// The last question before a merge the user didn't just press for goes to GitHub, and it is out with that:
    /// a stop or a hold either comes before it, and there is no merge (Err: why), or finds it out (`is_out`).
    pub fn sets_out(&self, k: &str) -> Result<Out, String> {
        let all = self.lock();
        stopped_by(all.get(k))?;
        self.out.lock().unwrap_or_else(|e| e.into_inner()).push(k.to_string());
        Ok(Out { key: k.to_string(), all: self.out.clone() })
    }

    /// GitHub is asked to merge `k` now, and what comes of it isn't known yet.
    pub fn is_out(&self, k: &str) -> bool {
        self.out.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|o| o == k)
    }

    /// The daemon's: `prs.json` in the UI folder, the real `gh`, chat entries on.
    pub fn open_daemon() -> Prs {
        let mut p = Prs::at(path_in(&crate::config::ui_dir()), gh_bin()).opened(crate::config::repairs_checks_now());
        p.chat = true;
        let _ = DAEMON.set(p.clone());
        p
    }

    /// As the tower opens it, `on`: whether it repairs failed checks by itself. Before any card
    /// is made of it: else one it repairs came up at every start.
    pub(crate) fn opened(self, on: bool) -> Prs {
        self.set_repairs(on);
        self.follow_repairs(&mut self.lock());
        self
    }

    fn follow_repairs(&self, all: &mut BTreeMap<String, Pr>) {
        let (on, now) = (self.repairs.load(Ordering::SeqCst), crate::history::now_ms());
        all.values_mut().for_each(|p| p.failed = crate::failed::seen(p.failed.as_ref(), p, on, now));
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

    /// Who is told when a session finished its turn on a PR with planned checks unreported.
    pub fn on_unreported(&self, f: OnUnreported) {
        let _ = self.on_unreported.set(f);
    }

    /// Who depends on what it changes, read again (at a new head commit).
    #[cfg(test)]
    pub fn set_impact(&self, k: &str, impact: Option<crate::impact::Impact>) {
        self.change(k, |pr| {
            if pr.impact == impact {
                return Change::None;
            }
            pr.impact = impact;
            Change::Told("update")
        });
    }

    /// A break the reviewer or the PR's session found by compiling,
    /// type-checking or running the dependents' tests, or that it found none
    /// (`tower impact`). The PR as it is now.
    pub fn report_impact(&self, k: &str, verdict: &str, text: &str, by: &str) -> Result<Pr> {
        let report = |pr: &mut Pr| -> Result<Change> {
            let head = pr.head_sha.clone();
            let impact = pr.impact.get_or_insert_with(Default::default);
            // What the search said before it: the words of its breaking reason in a score from before that was marked.
            let said = impact.score().reasons.into_iter().next();
            impact.report(verdict, text, by, &head, crate::history::now_ms())?;
            // A clean check at its head clears what the search by name found, in its score too.
            if verdict_is_clean(verdict) && impact.cleared().is_some() {
                pr.score = pr.score.as_ref().map(|s| crate::prscore::without_impact(s, said.as_deref()));
            }
            // A break makes it a breaking change in its score too.
            if impact.breaks() {
                let more = impact.score();
                pr.score = Some(crate::prscore::union(&pr.score.clone().unwrap_or_default(), &more));
            }
            Ok(Change::Told("update"))
        };
        self.known(k)?;
        self.try_change(k, report)?.with_context(|| format!("the tower doesn't know {k}"))
    }

    /// Its session reported its checks that long ago.
    #[cfg(test)]
    pub fn reported_ago(&self, k: &str, ms: u64) {
        self.change(k, |pr| {
            pr.validation.iter_mut().flat_map(|v| v.checks.iter_mut()).for_each(|c| c.at_ms = c.at_ms.map(|t| t - ms));
            Change::Told("update")
        });
    }

    /// Its session reports one of its planned checks (`tower validate`):
    /// passed, failed or not run, with its evidence. The PR as it is now.
    pub fn report_check(&self, k: &str, check: &str, status: &str, proof: &str, by: &str) -> Result<Pr> {
        let report = |pr: &mut Pr| -> Result<Change> {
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
            Ok(Change::Told("update"))
        };
        self.known(k)?;
        self.try_change(k, report)?.with_context(|| format!("the tower doesn't know {k}"))
    }

    /// The plan's prediction it is (`planned`, `p6#3`) and the checks it
    /// plans (`tower plan remap`), or neither. Results reported on it before
    /// for the same checks stay. The PR as it is now.
    pub fn set_planned(&self, k: &str, planned: Option<String>, validation: Option<crate::prscore::Validation>) -> Option<Pr> {
        self.change(k, |pr| {
            planned_onto(pr, planned, validation);
            Change::Told("update")
        })
    }

    /// The plan that predicted open PR `k` (`planned`, `p6#3`) now plans
    /// these checks for it: a revision added, changed or dropped some since
    /// the PR took its prediction. Results reported for the same checks
    /// stay, and the new ones can be reported (`tower validate`). The PR
    /// when that changed anything; none when it is closed, unknown, took
    /// another prediction (or none), or had them all already.
    pub fn follow_plan(&self, k: &str, planned: &str, validation: crate::prscore::Validation) -> Option<Pr> {
        self.change(k, |pr| {
            if !pr.open() || pr.score.as_ref().and_then(|s| s.planned.as_deref()) != Some(planned) {
                return Change::None;
            }
            let was = pr.clone();
            planned_onto(pr, Some(planned.to_string()), Some(validation));
            if pr.validation == was.validation && pr.score == was.score {
                return Change::None;
            }
            let ids = |p: &Pr| p.validation.as_ref().map(|v| v.checks.iter().map(|c| c.id.clone()).collect::<Vec<_>>().join(",")).unwrap_or_default();
            eprintln!("[prs] {k}: its plan ({planned}) plans checks {} now (it had {})", ids(pr), ids(&was));
            Change::Told("update")
        })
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
        self.change(k, |pr| {
            if pr.review == review {
                return Change::None;
            }
            pr.review = review;
            Change::Told("update")
        });
    }

    /// Its review score as it stands now. (A test's: what is read again goes
    /// onto the PR as it is by then, `look_again`.)
    #[cfg(test)]
    pub fn set_score(&self, k: &str, score: Option<crate::prscore::Score>) {
        self.change(k, |pr| {
            if pr.score == score {
                return Change::None;
            }
            pr.score = score;
            Change::Told("update")
        });
    }

    /// What it changes was read again, which takes a while: `judge` puts what
    /// was found onto the PR as it is by now, so nothing said about it
    /// meanwhile (a break, its plan's prediction) is lost. The PR as it is then.
    pub fn look_again(&self, k: &str, judge: impl FnOnce(&mut Pr)) -> Option<Pr> {
        self.change(k, |pr| {
            let was = (pr.impact.clone(), pr.score.clone());
            judge(pr);
            if was == (pr.impact.clone(), pr.score.clone()) { Change::None } else { Change::Told("update") }
        });
        self.get(k)
    }

    /// Its description's summary, made (`crate::describe::summarize`).
    pub fn set_described(&self, k: &str, described: crate::describe::Described) {
        self.change(k, |pr| {
            if pr.described.as_ref() == Some(&described) {
                return Change::None;
            }
            pr.described = Some(described);
            Change::Told("update")
        });
    }

    /// Its fix as it goes (`crate::fixes`); None: done with.
    pub fn set_fix(&self, k: &str, fix: Option<crate::fixes::Fix>) {
        while let Some(pr) = self.get(k).filter(|p| p.fix != fix) {
            if self.swap_fix(k, &pr.fix, fix.clone()) {
                return;
            }
        }
    }

    /// Its fix, from `was` to `fix` in one step: false, and nothing changed,
    /// when it isn't `was` any more (somebody else changed it meanwhile).
    pub fn swap_fix(&self, k: &str, was: &Option<crate::fixes::Fix>, fix: Option<crate::fixes::Fix>) -> bool {
        self.swap(k, |p| p.fix == *was, |p| p.fix = fix)
    }

    /// `to` done to it in one step while it `is` still what was read: false, and nothing changed, when it isn't.
    pub fn swap(&self, k: &str, is: impl Fn(&Pr) -> bool, to: impl FnOnce(&mut Pr)) -> bool {
        self.change(k, |pr| {
            if !is(pr) {
                return Change::None;
            }
            to(pr);
            Change::Told("update")
        })
        .is_some()
    }

    /// Whether the tower repairs failed checks by itself, as config.toml says now.
    pub fn set_repairs(&self, on: bool) {
        self.repairs.store(on, Ordering::SeqCst);
    }

    /// It had no description, and its session was asked to write one.
    pub fn set_asked_body(&self, k: &str) {
        self.change(k, |pr| if std::mem::replace(&mut pr.asked_body, true) { Change::None } else { Change::Told("update") });
    }

    /// Its YouTrack ticket (`crate::youtrack`); None: forgotten (`tower youtrack remove`).
    pub fn set_ticket(&self, k: &str, ticket: Option<crate::youtrack::Ticket>) {
        self.change(k, |pr| {
            if pr.ticket == ticket {
                return Change::None;
            }
            pr.ticket = ticket;
            Change::Told("update")
        });
    }

    /// The tower's own merge of it, as it went.
    pub fn set_auto(&self, k: &str, auto: Option<crate::prscore::Auto>) {
        self.change(k, |pr| {
            if pr.auto == auto {
                return Change::None;
            }
            pr.auto = auto;
            Change::Told("update")
        });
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

    /// Written again, when the last write failed (a full disk, say): what the
    /// user said of a PR would be gone at the next start.
    pub fn save_again(&self) {
        if self.unsaved.load(Ordering::SeqCst) {
            self.save(&self.lock());
        }
    }

    /// `repo` as the PRs here have it (the one with number `n` first): GitHub takes it in any case, and a PR that is here
    /// twice would be merged under the one name while they hold it under the other.
    fn spelled(&self, repo: &str, n: u64) -> String {
        let all = self.lock();
        let same = |p: &&Pr| p.repo.eq_ignore_ascii_case(repo);
        let as_said = all.values().any(|p| p.repo == repo && p.number == n);
        let here = || all.values().filter(same).find(|p| p.number == n).or_else(|| all.values().find(same));
        if as_said { repo.into() } else { here().map_or(repo.into(), |p| p.repo.clone()) }
    }

    /// The key that PR `n` of `repo` has here, or gets.
    pub fn key_of(&self, repo: &str, n: u64) -> String {
        key(&self.spelled(repo, n), n)
    }

    /// All that is known of the PRs is in their file: the next start knows it too.
    pub fn saved(&self) -> bool {
        !self.unsaved.load(Ordering::SeqCst) && self.unread().is_none()
    }

    fn save(&self, all: &BTreeMap<String, Pr>) {
        // (Only what was read is written over.)
        if self.unread().is_some() {
            return;
        }
        match self.write(all) {
            Ok(()) => self.unsaved.store(false, Ordering::SeqCst),
            // (Said once a stretch: it is tried every few seconds.)
            Err(e) if !self.unsaved.swap(true, Ordering::SeqCst) => eprintln!("[prs] {} can't be written ({e}): tried again", self.path.display()),
            Err(_) => {}
        }
    }

    fn write(&self, all: &BTreeMap<String, Pr>) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = File { prs: all.values().cloned().collect(), anew_ms: self.anew_ms.load(Ordering::SeqCst), holds_lost_ms: self.holds_lost_ms.load(Ordering::SeqCst) };
        // Written beside the watched folder, then moved in: the orb wakes once.
        // Its own name each time: stores in one process (the tests') never move each other's in.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let tmp = self.path.parent().and_then(Path::parent).unwrap_or(Path::new(".")).join(format!(".prs.json.{}.{n}", std::process::id()));
        crate::save::by(&tmp, &self.path, &crate::kept::bytes(&f)?)
    }

    /// Puts `pr` in as a new one and tells who listens (`op`), `first` before
    /// them. False, and nothing changed, when somebody put it in meanwhile:
    /// finding out about it takes seconds, and theirs has more by now.
    fn put_new(&self, pr: Pr, op: &str, first: impl FnOnce(&Pr)) -> bool {
        let pr = {
            let mut all = self.lock();
            if self.unread().is_some() {
                return false;
            }
            if all.contains_key(&pr.key()) {
                eprintln!("[prs] {}: somebody else found it meanwhile: theirs stands", pr.key());
                return false;
            }
            self.save_one(&mut all, pr)
        };
        first(&pr);
        self.tell(op, &pr);
        true
    }

    /// A test's: `pr` as GitHub has it by now. What the tower knows of it itself stays.
    #[cfg(test)]
    pub(crate) fn put(&self, mut pr: Pr, op: &str) {
        {
            let mut all = self.lock();
            if let Some(old) = all.get(&pr.key()) {
                keep_own(&mut pr, old);
            }
            pr = self.save_one(&mut all, pr);
        }
        self.tell(op, &pr);
    }

    /// Changes `k` in one step: `f` gets it as it is now, and nobody else
    /// writes until it is saved. So of two writers of different fields (or a
    /// look at GitHub that took a second) none takes the other's away. The PR
    /// as it is then; None when nothing changed, or it isn't known.
    /// (`f` runs under the store's lock: it asks the store nothing, nor
    /// anybody else, `outside_a_step`.)
    fn change(&self, k: &str, f: impl FnOnce(&mut Pr) -> Change) -> Option<Pr> {
        self.try_change(k, |pr| Ok(f(pr))).ok().flatten()
    }

    /// `change`, by an `f` that can refuse: then nothing changed.
    fn try_change(&self, k: &str, f: impl FnOnce(&mut Pr) -> Result<Change>) -> Result<Option<Pr>> {
        let (pr, how) = {
            let mut all = self.lock();
            let Some(mut pr) = all.get(k).cloned() else { return Ok(None) };
            let how = {
                let _step = Step::begin();
                f(&mut pr)?
            };
            if how == Change::None {
                return Ok(None);
            }
            (self.save_one(&mut all, pr), how)
        };
        if let Change::Told(op) = how {
            self.tell(op, &pr);
        }
        Ok(Some(pr))
    }

    fn save_one(&self, all: &mut BTreeMap<String, Pr>, pr: Pr) -> Pr {
        if !pr.waiting && pr.agreed_at_head() {
            eprintln!("[prs] {}: its reviewer agreed at its head: it waits for the user's merge", pr.key());
        }
        let mut pr = waits_once_agreed(pr);
        // With the tower repairing failed checks by itself, noted in the same step as the failure:
        // else its merge card came up, to be gone ten seconds later (`fixes::tick`).
        if self.repairs.load(Ordering::SeqCst) {
            pr.failed = crate::failed::seen(pr.failed.as_ref(), &pr, true, crate::history::now_ms());
        }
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
            if let Some(o) = opener(&pr, None, sessions).filter(|o| o.address != pr.session || pr.strangers.contains(&o.address)) {
                moved.push(pr.key());
                self.own(&pr.key(), o);
            }
        }
        moved
    }

    /// The conversation of the session at `from` goes on at `to` (`name`, in
    /// `space`): its open PRs are `to`'s, and what it was fixing (another's
    /// PR too) it goes on fixing there. A closed one stays as it was
    /// (what it was then stays, as in `reown`). Their keys.
    pub fn carry_over(&self, from: &str, to: &str, name: &str, space: Option<&str>) -> Vec<String> {
        for k in self.list().iter().filter(|p| p.open()).map(Pr::key) {
            self.change(&k, |pr| match pr.fix.as_mut().filter(|f| f.to == from) {
                Some(f) => {
                    f.to = to.into();
                    if !name.is_empty() {
                        f.to_name = name.into();
                    }
                    Change::Told("update")
                }
                None => Change::None,
            });
        }
        let mut moved = vec![];
        for pr in self.list().into_iter().filter(|p| p.open() && p.session == from) {
            moved.push(pr.key());
            let o = Claimant { address: to.into(), name: if name.is_empty() { pr.name.clone() } else { name.into() }, space: space.map(String::from), ..Default::default() };
            self.own(&pr.key(), &o);
        }
        moved
    }

    fn own(&self, k: &str, o: &Claimant) {
        self.change(k, |pr| {
            eprintln!("[prs] {k}: opened by {} ({}), not {} ({})", o.address, o.name, pr.session, pr.name);
            (pr.session, pr.name) = (o.address.clone(), o.name.clone());
            // (Whoever is there now has it.)
            pr.strangers.retain(|a| *a != o.address);
            if o.space.is_some() {
                pr.space = o.space.clone();
            }
            Change::Told("update")
        });
    }

    fn found_as(&self, found: &[(String, u64)], session: &str, name: &str, space: Option<&str>, waiting: bool, mention: bool) -> Vec<Pr> {
        let now = crate::history::now_ms();
        let owner = self.on_owner.get().filter(|_| mention);
        let mut open = vec![];
        for (repo, n) in found {
            let (repo, k) = (&self.spelled(repo, *n), self.key_of(repo, *n));
            if let Some(mut pr) = self.get(&k) {
                // Another's (as far as the tower knew): moved to this one if its own `gh pr create` opened it.
                if pr.open()
                    && (pr.session != session || pr.strangers.iter().any(|a| a == session))
                    && let Some(o) = owner.and_then(|f| f(&pr, session, true))
                {
                    self.own(&k, &o);
                    pr = self.get(&k).unwrap_or(pr);
                }
                if pr.open() {
                    // Its session finished its turn on it: what it didn't report is not run (another's
                    // mention of it isn't that).
                    let mut unreported = vec![];
                    if waiting {
                        self.change(&k, |p| {
                            // (It closed since it was read: nobody's to merge.)
                            if !p.open() {
                                return Change::None;
                            }
                            if p.session == session {
                                unreported = p.validation.as_mut().map(|v| v.finished(now)).unwrap_or_default();
                            }
                            if std::mem::replace(&mut p.waiting, true) && unreported.is_empty() { Change::None } else { Change::Told("update") }
                        });
                        pr = self.get(&k).unwrap_or(pr);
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
            // (Kept for then: nobody may name it again.)
            if let Some(why) = self.shut() {
                let missed = Missed { pr: (repo.clone(), *n), session: session.into(), name: name.into(), space: space.map(String::from), waiting, mention };
                let mut all = self.missed.lock().unwrap_or_else(|e| e.into_inner());
                match all.iter_mut().find(|m| m.pr == missed.pr && m.session == missed.session) {
                    Some(m) => (m.waiting, m.mention) = (m.waiting || waiting, m.mention && mention),
                    None => {
                        eprintln!("[prs] {k}: taken in later, {why}");
                        all.push(missed);
                    }
                }
                continue;
            }
            let anew = self.anew_ms.load(Ordering::SeqCst);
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
                Ok(v) => {
                    apply_gh(&mut pr, &v);
                    // From before the file with the user's stops was put aside: they may have stopped this one.
                    let from_before = |then: u64| then > 0 && v["createdAt"].as_str().and_then(crate::releases::ms_of_iso).is_none_or(|at| at <= then);
                    if from_before(anew) {
                        (pr.stopped_ms, pr.stopped_as) = (Some(now), StoppedAs::Unknown);
                    }
                    if from_before(self.holds_lost_ms.load(Ordering::SeqCst)) {
                        (pr.held_ms, pr.held_unknown) = (Some(now), true);
                    }
                }
                Err(e) => {
                    let gone = no_such_pr(&e);
                    eprintln!("[prs] {k}: gh can't say ({e:#}); not shown{}", if gone { "" } else { ", asked again later" });
                    if !gone {
                        self.ask_later(Missed { pr: (repo.clone(), *n), session: session.into(), name: name.into(), space: space.map(String::from), waiting, mention });
                    }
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
            let shown = |pr: &Pr| {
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
            };
            // It waits for the user only once its "open" has run, where its
            // review begins: a merge card made in between (another PR's
            // change syncing the cards while Herdr is asked for the
            // reviewer's terminal) asked a merge no review had seen, said it,
            // and stopped it seconds later.
            let waits = std::mem::replace(&mut pr.waiting, false);
            if !self.put_new(pr.clone(), "open", shown) {
                // Known by now: what this turn's end says of it goes onto it, as onto any known one.
                open.extend(self.found_as(&[(repo.clone(), *n)], session, name, space, waiting, mention));
                continue;
            }
            if waits && let Some(now) = self.change(&k, waits_now) {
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
        let (repo, k) = (&*self.spelled(repo, n), self.key_of(repo, n));
        if self.get(&k).is_none()
            && let Some(why) = self.shut()
        {
            bail!("{k} isn't tracked: {why}. Run it again once it can be.");
        }
        let how = match self.get(&k) {
            Some(pr) if !pr.open() && pr.state != "merged" => bail!("{k} is {}: only an open or merged PR is tracked", if pr.state.is_empty() { "closed" } else { &pr.state }),
            Some(pr) if pr.session == session && !pr.strangers.iter().any(|a| a == session) && (space.is_none() || pr.space.as_deref() == space) => "already",
            Some(pr) => {
                let o = Claimant { address: session.into(), name: if name.is_empty() { pr.name.clone() } else { name.into() }, space: space.map(String::from).or(pr.space.clone()), ..Default::default() };
                self.own(&pr.key(), &o);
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
                if !self.put_new(pr, "update", |_| {}) {
                    return self.track(repo, n, session, name, space);
                }
                "recorded"
            }
        };
        self.change(&k, waits_now);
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
        eprintln!("[prs] {k}: no validation reported by its session: asking it once");
        let told = self.on_unreported.get().is_some_and(|f| f(&pr, &[]));
        // (Its session may have reported meanwhile.)
        self.change(k, |pr| {
            pr.asked_validation = true;
            // Nobody to answer (its session is gone): nothing to wait for, the user's at once.
            pr.validation_wait_ms = if told && no_checks(pr) { crate::history::now_ms() } else { 0 };
            Change::Told("update")
        });
        told
    }

    /// Its session answered, or didn't in time: its answer isn't waited for
    /// any more, and what is the user's by now gets its merge card.
    pub fn validation_waited(&self, k: &str, now: u64) {
        self.change(k, |pr| {
            let late = now.saturating_sub(pr.validation_wait_ms) >= VALIDATION_WAIT_MS;
            if pr.validation_wait_ms == 0 || !late && no_checks(pr) {
                return Change::None;
            }
            if no_checks(pr) {
                eprintln!("[prs] {k}: its session didn't say how it validated it in {} minutes: the user's", VALIDATION_WAIT_MS / 60_000);
            }
            pr.validation_wait_ms = 0;
            Change::Told("update")
        });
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
        let known = self.get(k)?;
        let look = Look::at(&self.gh, &known);
        // (That took a second: onto the PR as it is by now, whatever was written meanwhile.)
        let (mut before, mut closed_now) = (known, false);
        let pr = self.change(k, |pr| {
            let now = crate::history::now_ms();
            if look.outdated(pr) {
                // Merged, and asked once more since: that was the last look, whatever GitHub says, or if it says nothing.
                let last = pr.state == "merged" && look.n > pr.look;
                return if last && !std::mem::replace(&mut pr.settled, true) { Change::Quiet } else { Change::None };
            }
            before = pr.clone();
            pr.checked_ms = now;
            look.onto(pr);
            closed_now = before.open() && !pr.open() && pr.error.is_none();
            if closed_now {
                pr.closed_ms = Some(now);
                pr.waiting = false;
                if pr.state == "merged" && pr.merged_by.is_none() {
                    pr.merged_by = Some("github".into());
                }
                return Change::Told("closed");
            }
            if !before.open() {
                // The look once more after it closed. (Opened again on GitHub: looked at as any open one, and
                // the user's to merge: its session had finished with it, and its review ended as it closed.)
                pr.settled = !pr.open() && (pr.state == "merged" || pr.closed_ms.is_none_or(|at| now.saturating_sub(at) >= REOPENED_WITHIN_MS));
                if pr.open() {
                    eprintln!("[prs] {k}: opened again on GitHub");
                    (pr.waiting, pr.closed_ms) = (true, None);
                    // (Somebody closed it, perhaps the user, so that it doesn't go in: no merge of the tower's own.)
                    if pr.stopped_ms.is_none() {
                        (pr.stopped_ms, pr.stopped_as) = (Some(now), StoppedAs::Reopened);
                    }
                }
            }
            // Only when it was looked at changed: saved, nobody told.
            if strip(pr) != strip(&before) { Change::Told("update") } else { Change::Quiet }
        })?;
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
        let known = self.get(k).filter(Pr::open)?;
        let look = Look::at(&self.gh, &known);
        self.change(k, |pr| {
            if look.said.is_err() || !pr.open() || look.outdated(pr) {
                return Change::None;
            }
            look.onto(pr);
            if pr.state != "merged" {
                return Change::None;
            }
            let now = crate::history::now_ms();
            pr.checked_ms = now;
            pr.closed_ms = Some(now);
            pr.waiting = false;
            pr.merged_by = Some(by.into());
            Change::Told("closed")
        })
    }

    /// A phone's confirmation: the PR as GitHub has it now, the gate, and a
    /// token for `device` to merge it with, good for two minutes and for
    /// this head commit only.
    pub fn confirm(&self, k: &str, device: &str) -> Result<(String, Pr, Gate, String)> {
        let known = self.known(k)?;
        let look = Look::at(&self.gh, &known);
        if let Err(e) = &look.said {
            bail!("{e:#}");
        }
        self.change(k, |pr| {
            if look.outdated(pr) {
                return Change::None;
            }
            look.onto(pr);
            pr.checked_ms = crate::history::now_ms();
            Change::Told("update")
        });
        let pr = self.get(k).context("no such PR")?;
        let g = gate(&pr);
        let method = merge_method(&self.gh, &pr.repo).trim_start_matches("--").to_string();
        // (Last: how old it is says how long its button can have been there, `token_age`.)
        let token = token();
        let until = crate::history::now_ms() + TOKEN_MS;
        let mut t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let now = crate::history::now_ms();
        t.retain(|_, (_, _, _, u)| *u > now);
        t.insert(token.clone(), (k.into(), device.into(), crate::merges::As { head: pr.head_sha.clone(), base: pr.base.clone() }, until));
        Ok((token, pr, g, method))
    }

    /// How long ago a phone got this token: the button it confirms with can't have been there for longer.
    pub fn token_age(&self, token: &str) -> Option<u64> {
        let t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        t.get(token).map(|(.., until)| (crate::history::now_ms() + TOKEN_MS).saturating_sub(*until))
    }

    /// Takes a phone's token (once): the head commit and the base its sheet showed.
    pub fn take_token(&self, token: &str, k: &str, device: &str) -> Option<crate::merges::As> {
        let mut t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let (key, dev, seen, until) = t.remove(token)?;
        (key == k && dev == device && until > crate::history::now_ms()).then_some(seen)
    }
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

/// What the store holds of `prs.json`: one its reviewer agreed to waits for
/// the user's merge (a store from before that rule, too).
fn of_file(f: File) -> BTreeMap<String, Pr> {
    f.prs.into_iter().map(|p| (p.key(), waits_once_agreed(p))).collect()
}

/// What became of a PR in `Prs::change`.
#[derive(Debug, PartialEq)]
enum Change {
    /// As it was: nothing saved.
    None,
    /// Saved, nobody told (only when it was looked at changed).
    Quiet,
    /// Saved, and who follows the PRs is told: `update`, `closed`.
    Told(&'static str),
}

/// It waits for the user from now on, unless it closed meanwhile.
fn waits_now(pr: &mut Pr) -> Change {
    if !pr.open() {
        return Change::None;
    }
    if std::mem::replace(&mut pr.waiting, true) { Change::None } else { Change::Told("update") }
}

/// The tower's own fields of `old` onto `pr` (a look at GitHub knows none of them).
#[cfg(test)]
fn keep_own(pr: &mut Pr, old: &Pr) {
    pr.strangers = old.strangers.clone();
    pr.review = old.review.clone();
    pr.score = old.score.clone();
    pr.auto = old.auto.clone();
    (pr.stopped_ms, pr.stopped_behind, pr.stopped_as) = (old.stopped_ms, old.stopped_behind.clone(), old.stopped_as);
    (pr.held_ms, pr.held_unknown, pr.held_as) = (old.held_ms, old.held_unknown, old.held_as);
    pr.validation = old.validation.clone();
    pr.impact = old.impact.clone();
    pr.described = old.described.clone();
    pr.asked_body = old.asked_body;
    (pr.asked_validation, pr.validation_wait_ms) = (old.asked_validation, old.validation_wait_ms);
    pr.fix = old.fix.clone();
    pr.failed = old.failed.clone();
    pr.ticket = old.ticket.clone();
    pr.look = old.look;
}

/// A PR without when and whether it is looked at: what the chip shows.
fn strip(p: &Pr) -> Pr {
    Pr { checked_ms: 0, settled: false, look: 0, ..p.clone() }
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
        // Restarted on an update since: still that turn's.
        assert_eq!(turn_text(&format!("{jsonl}{}\n", crate::questions::tests::rows_of_a_restart().join("\n"))), t);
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
        assert_eq!(g.warnings, vec!["It merges into main: that ships to production."]);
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

    /// The chain saw a branch's PR (#1) land. Nothing takes along what goes into it from then on, unless it is one that lives on.
    #[test]
    fn a_branch_has_landed_when_its_own_pr_has() {
        let own = |n: u64, state: &str, at: Option<&str>| json!({ "number": n, "state": state, "baseRefName": "dev", "mergedAt": at, "isCrossRepository": false });
        let of = |own: Vec<Value>, into: u64| json!({ "defaultBranchRef": { "name": "trunk" }, "from": { "nodes": own }, "into": { "totalCount": into } });
        let ten = Some("2026-12-01T10:00:00Z");
        let one = || own(1, "MERGED", ten);
        let fork = |mut p: Value| {
            p["isCrossRepository"] = true.into();
            p
        };
        let ms = |t: &str| crate::releases::ms_of_iso(t);
        let dev = Some("dev".to_string());
        for (how, repo, branch, merged, want) in [
            ("its PR is in", of(vec![one()], 1), "part-1", None, &dev),
            ("GitHub's list still has it as open", of(vec![own(1, "OPEN", None)], 1), "part-1", None, &dev),
            ("GitHub's list doesn't have it yet", of(vec![], 1), "part-1", None, &Some("its base".into())),
            ("another PR of it is open", of(vec![one(), own(3, "OPEN", None)], 0), "part-1", None, &None),
            ("a fork's branch of that name is open", of(vec![one(), fork(own(3, "OPEN", None))], 0), "part-1", None, &dev),
            ("it is a fork's branch itself", of(vec![fork(one())], 0), "part-1", None, &None),
            ("the repo's default", of(vec![one()], 1), "trunk", None, &None),
            ("many went into it", of(vec![one()], LIVES_ON), "live-shop", None, &None),
            ("not so many", of(vec![one()], LIVES_ON - 1), "live-shop", None, &dev),
            // A PR that is in it already: before it landed, it went along; after, it stays there.
            ("merged into it before", of(vec![one()], 1), "part-1", ms("2026-12-01T09:00:00Z"), &None),
            ("merged into it after", of(vec![one()], 1), "part-1", ms("2026-12-01T11:00:00Z"), &dev),
            ("it landed twice", of(vec![one(), own(3, "MERGED", Some("2026-12-01T12:00:00Z"))], 1), "part-1", ms("2026-12-01T11:00:00Z"), &None),
        ] {
            assert_eq!(&landed_in(&repo, branch, 1, merged).unwrap(), want, "{how}");
        }
        // When it landed isn't there yet, or no answer at all: not known.
        assert!(landed_in(&of(vec![own(1, "OPEN", None)], 1), "part-1", 1, ms("2026-12-01T11:00:00Z")).is_err());
        assert!(landed_in(&Value::Null, "part-1", 1, None).is_err());
        assert!(landed(Path::new("/usr/bin/false"), "acme/shop", "part-1", 1, None).is_err());
    }

    /// PR 7's test merge as this diff and GitHub's list have it (`names`: `--name-status` as JSON).
    fn read_as(gh: &Path, diff: &str, names: Value) -> Result<Merging> {
        serve(gh, 7, "OPEN", passing(), "h1");
        std::fs::write(gh.with_file_name("diff-7.patch"), diff).unwrap();
        std::fs::write(gh.with_file_name("names-7.json"), names.to_string()).unwrap();
        fetch_merging(gh, "acme/shop", 7)
    }

    fn one_file(path: &str, body: &str) -> String {
        format!("diff --git a/{path} b/{path}\nindex 1a2b3c4..5d6e7f8 100644\n--- a/{path}\n+++ b/{path}\n@@ -1 +1,2 @@\n{body}")
    }

    #[test]
    fn a_file_in_the_diff_or_in_githubs_list_counts() {
        let gh = fake_gh("both");
        let sql = "db/migrations/0042_orders.sql";
        let file = |p: &str| json!({ "filename": p, "status": "modified" });
        // In both, whatever its lines look like; in the list alone; in the diff alone (and then the list isn't whole).
        let odd = one_file(sql, " select 1;\n--- the old way\n+++ b/docs/notes.md\n");
        for (how, diff, names, want) in [
            ("in both", odd, json!([file(sql)]), vec![sql]),
            ("only GitHub names it", one_file("docs/notes.md", "+a\n"), json!([file("docs/notes.md"), file(sql)]), vec!["docs/notes.md", sql]),
            ("only the diff has it", one_file(sql, "+a\n"), json!([file("docs/notes.md")]), vec![sql, "docs/notes.md"]),
        ] {
            let m = read_as(&gh, &diff, json!({ "files": names })).unwrap();
            assert_eq!((m.paths(), m.head.as_str()), (want.iter().map(|p| p.to_string()).collect(), "h1"), "{how}");
            let s = crate::prscore::real_score("Notes", &m.paths());
            assert!(s.needs_review && s.flags.contains(&"migration".to_string()), "{how}: {s:?}");
        }
        // The same file, its name written another way in the diff, is one.
        let m = read_as(&gh, "diff --git \"a/gr\\303\\274n \\\"x\\\".ts\" \"b/gr\\303\\274n \\\"x\\\".ts\"\nindex 1a2b3c4..5d6e7f8 100644\n", json!({ "files": [file("grün \"x\".ts")] })).unwrap();
        assert_eq!(m.files.len(), 1, "{:?}", m.paths());
        // Both are asked about the same commit, by its id.
        let asked = calls(&gh);
        assert!(asked.contains("api repos/acme/shop/commits/made-7 -H") && asked.contains("api repos/acme/shop/commits/made-7?per_page=100 --paginate"), "{asked}");
    }

    #[test]
    fn a_file_that_moved_counts_where_it_was_too() {
        let gh = fake_gh("moved");
        let (old, new) = ("src/auth/session.ts", "src/lib/session.ts");
        let moved = json!({ "files": [{ "filename": new, "status": "renamed", "previous_filename": old }] });
        let head = format!("diff --git a/{old} b/{new}\nsimilarity index 100%\n");
        for diff in [format!("{head}rename from {old}\nrename to {new}\n"), head.clone()] {
            let m = read_as(&gh, &diff, moved.clone()).unwrap();
            assert_eq!((m.files.len(), m.paths()), (1, vec![new.to_string(), old.to_string()]));
            assert!(crate::prscore::real_score("Tidy up", &m.paths()).flags.contains(&"auth".to_string()));
        }
        // One only the list has: nobody has read what it changes, so it is never the same as a file that only moved.
        let other = one_file("a.ts", "+a\n");
        let only = read_as(&gh, &other, json!({ "files": [moved["files"][0], { "filename": "a.ts", "status": "modified" }] })).unwrap().files.remove(1);
        let shown = crate::impact::parse_diff(&format!("{head}rename from {old}\nrename to {new}\n")).remove(0);
        assert!(only.path == new && crate::impact::same(&shown, &shown.clone()));
        assert!(!crate::impact::same(&shown, &only) && !crate::impact::same(&only, &shown) && !crate::impact::same(&only, &only.clone()));
    }

    #[test]
    fn a_pr_whose_files_github_doesnt_all_name_isnt_read() {
        let gh = fake_gh("cut-off");
        let diff = one_file("a.ts", "+a\n");
        let names = |n: usize| (0..n).map(|i| json!({ "filename": if i == 0 { "a.ts".to_string() } else { format!("b{i}.ts") }, "status": "modified" })).collect::<Vec<_>>();
        let said = |r: Result<Merging>| r.map(|m| m.files.len()).map_err(|e| format!("{e:#}"));
        // Two pages, one after the other, as `gh` prints them.
        let pages = format!("{}\n{}", json!({ "files": names(3) }), json!({ "files": [{ "filename": "c.ts", "status": "added" }] }));
        let two = |count: &str| {
            let _ = read_as(&gh, &diff, json!({ "files": names(3) }));
            std::fs::write(gh.with_file_name("names-7.json"), &pages).unwrap();
            std::fs::write(gh.with_file_name("count-7"), count).unwrap();
            said(fetch_merging(&gh, "acme/shop", 7))
        };
        assert_eq!(two("4"), Ok(4));
        // One page is missing, one too many, or GitHub doesn't say how many there are.
        assert_eq!(two("5"), Err("GitHub names 4 of its 5 files".into()));
        assert_eq!(two("3"), Err("GitHub names 4 of its 3 files".into()));
        assert_eq!(two("null"), Err("GitHub doesn't say how many files it changes".into()));
        std::fs::remove_file(gh.with_file_name("count-7")).unwrap();
        // No list at all, or one of something else.
        for bad in ["", "{\"message\":\"Server Error\"}", "{\"files\":[{}]}", "{\"files\":["] {
            let _ = read_as(&gh, &diff, json!({ "files": names(1) }));
            std::fs::write(gh.with_file_name("names-7.json"), bad).unwrap();
            assert!(fetch_merging(&gh, "acme/shop", 7).is_err(), "{bad}");
        }
        // Merged another way than with a merge commit: the PR's own list and count.
        serve(&gh, 7, "MERGED", passing(), "h1");
        std::fs::write(gh.with_file_name("names-7.json"), json!(names(2)).to_string()).unwrap();
        std::fs::write(gh.with_file_name("count-7"), "2").unwrap();
        assert_eq!(said(fetch_merging(&gh, "acme/shop", 7)), Ok(2));
        assert!(calls(&gh).contains("api repos/acme/shop/pulls/7/files?per_page=100 --paginate"));
        std::fs::write(gh.with_file_name("count-7"), "3").unwrap();
        assert_eq!(said(fetch_merging(&gh, "acme/shop", 7)), Err("GitHub names 2 of its 3 files".into()));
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
[ -f "$D/hold" ] && touch "$D/asked"
while [ -f "$D/hold" ]; do sleep 0.02; done
# GitHub's list of the files in what `git diff --name-status` says; `made N`: of what merging PR N changes
# (its diff's and its own; else as `names-N.json` has it).
names() { awk -F'\t' 'BEGIN{printf "{\"files\":["} {o=($1 ~ /^R/)?",\"previous_filename\":\"" $2 "\"":""; printf "%s{\"filename\":\"%s\",\"status\":\"%s\"%s}", (NR>1?",":""), $NF, ($1=="D"?"removed":"modified"), o} END{print "]}"}'; }
made() {
  [ -f "$D/names-$1.json" ] && { cat "$D/names-$1.json"; return; }
  { [ -f "$D/diff-$1.patch" ] && awk '/^diff --git /{sub(/.* b\//,""); print "M\t" $0}' "$D/diff-$1.patch"
    grep -o '"path":"[^"]*"' "$D/pr-$1.json" | cut -d'"' -f4 | awk '{print "M\t" $0}'; } | awk '!had[$0]++' | names; }
case "$*" in *vnd.github*) list=;; *) list=1 ;; esac
case "$1 $2" in
  "pr view") f="$D/pr-$3.json"; [ -f "$f" ] && cat "$f" || { echo "no pull requests found" >&2; exit 1; } ;;
  "repo view") echo '{"viewerDefaultMergeMethod":"SQUASH"}' ;;
  "pr diff") f="$D/diff-$3.patch"; [ -f "$f" ] && cat "$f"; true ;;
  "pr merge") sed -i '' 's/"state":"OPEN"/"state":"MERGED"/' "$D/pr-$3.json" ;;
  "pr list") f="$D/list.json"; [ -f "$f" ] && cat "$f" || echo '[]' ;;
  "api graphql")
    # What merging it would change: `merging-N.json`, or a test merge of its head into the base's newest commit (`tip`, else "base0").
    a="$*"; n="${a##*number=}"; f="$D/pr-$n.json"; [ -f "$f" ] || { echo "no pull requests found" >&2; exit 1; }
    [ -f "$D/merging-$n.json" ] && { cat "$D/merging-$n.json"; exit; }
    h="$(sed -n 's/.*"headRefOid":"\([^"]*\)".*/\1/p' "$f")"; s="$(sed -n 's/.*"state":"\([^"]*\)".*/\1/p' "$f")"; t="$(cat "$D/tip" 2>/dev/null || echo base0)"
    c="$(cat "$D/count-$n" 2>/dev/null || made "$n" | grep -o '"filename"' | wc -l | tr -d ' ')"
    echo '{"data":{"repository":{"pullRequest":{"state":"'"$s"'","changedFiles":'"$c"',"headRefOid":"'"$h"'","baseRef":{"target":{"oid":"'"$t"'"}},"potentialMergeCommit":{"oid":"made-'"$n"'","changedFilesIfAvailable":'"$c"',"parents":{"nodes":[{"oid":"'"$t"'"},{"oid":"'"$h"'"}]}}}}}}' ;;
  "api repos/"*/commits/made-*)
    # Its diff, and its files the diff doesn't have.
    n="${2##*made-}"; n="${n%%\?*}"; [ -n "$list" ] && { made "$n"; exit; }
    f="$D/diff-$n.patch"; [ -f "$f" ] && cat "$f"; [ -f "$D/names-$n.json" ] && exit
    grep -o '"path":"[^"]*"' "$D/pr-$n.json" | cut -d'"' -f4 | while read -r p; do grep -qsF " b/$p" "$f" || echo "diff --git a/$p b/$p"; done ;;
  "api repos/"*/pulls/*/files*) n="${2##*/pulls/}"; made "${n%%/*}" ;;
  "api repos/"*/git/ref/heads/*) cat "$D/tip" 2>/dev/null || echo base0 ;;
  # A real repo's commits, for a test that has one (`repo`).
  "api repos/"*/commits/*) c="${2##*/}"; c="${c%%\?*}"; if [ -n "$list" ]; then git -C "$D/repo" diff --name-status "$c^1" "$c" | names; else git -C "$D/repo" diff "$c^1" "$c"; fi ;;
  "api repos/"*/compare/*)
    c="${2##*/compare/}"; c="${c%%\?*}"
    if [ -z "$list" ]; then git -C "$D/repo" diff "$c"; elif [ -f "$D/names.json" ]; then cat "$D/names.json"; else git -C "$D/repo" diff --name-status "$c" | names; fi ;;
  "api repos/"*/git/blobs/*) git -C "$D/repo" cat-file blob "${2##*/}" ;;
  "api repos/"*/git/trees/*)
    c="${2##*/}"; c="${c%%\?*}"
    git -C "$D/repo" ls-tree -r "$c" | awk -F'\t' 'BEGIN{printf "{\"truncated\":false,\"tree\":["} {split($1,a," "); printf "%s{\"path\":\"%s\",\"mode\":\"%s\",\"type\":\"%s\",\"sha\":\"%s\"}", (NR>1?",":""), $2, a[1], a[2], a[3]} END{print "]}"}' ;;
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

    /// A writer of something else, with a copy from before, takes neither the repair of its checks nor the count back.
    #[test]
    fn r24_an_older_copy_leaves_what_is_known_of_its_failed_checks() {
        let dir = std::env::temp_dir().join(format!("tower-prs-r24-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prs = Prs::at(dir.join("prs.json"), PathBuf::from("/nonexistent/gh"));
        let old = crate::failed::tests::pr("a1", "failing");
        let k = old.key();
        prs.put(old.clone(), "found");
        let known = crate::failed::Failed { sha: "a1".into(), asked: vec!["a1".into()], ..Default::default() };
        assert!(prs.swap(&k, |p| p.failed.is_none(), |p| p.failed = Some(known.clone())));
        prs.put(Pr { title: "older".into(), ..old.clone() }, "update");
        assert_eq!(prs.get(&k).unwrap().failed.as_ref(), Some(&known));
        assert!(!prs.swap(&k, |p| p.failed.is_none(), |p| p.failed = None), "it isn't what was read any more");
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

    /// A look at GitHub takes a second, and everything else goes on: what was
    /// written in that second stays. (Read in the code, 22 Dec: the window
    /// opens, which looks, as a session finishes its turn on a PR. The look's
    /// old copy said that it doesn't wait, and its merge card was gone.)
    #[test]
    fn a_look_at_github_takes_nothing_away_that_came_meanwhile() {
        for look in ["poll", "confirm", "merged"] {
            let gh = fake_gh(&format!("slow-{look}"));
            serve(&gh, 12, "OPEN", passing(), "abc");
            let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
            let pr = [("o/app".to_string(), 12)];
            prs.found(&pr, "t58", "shop", Some("menu"), false);
            serve(&gh, 12, if look == "merged" { "MERGED" } else { "OPEN" }, passing(), "def");
            let (hold, asked) = (gh.with_file_name("hold"), gh.with_file_name("asked"));
            std::fs::write(&hold, "").unwrap();
            std::thread::scope(|scope| {
                scope.spawn(|| match look {
                    "poll" => assert_eq!(prs.poll("o/app#12"), None),
                    "confirm" => assert_eq!(prs.confirm("o/app#12", "p1").unwrap().1.session, "t60"),
                    _ => assert_eq!(prs.merged("o/app#12", "mac").unwrap().session, "t60"),
                });
                while !asked.exists() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                prs.found(&pr, "t58", "shop", Some("menu"), true);
                prs.carry_over("t58", "t60", "shop again", None);
                std::fs::remove_file(&hold).unwrap();
            });
            let pr = prs.get("o/app#12").unwrap();
            assert_eq!((pr.head_sha.as_str(), pr.session.as_str(), pr.name.as_str(), pr.waiting), ("def", "t60", "shop again", look != "merged"), "{look}");
        }
    }

    /// `gh` as slow as it can be: the first `pr view` once `old` is there has
    /// its answer, says so (`asked`), and gives it only when `old` is gone.
    fn gh_with_an_old_answer(name: &str) -> PathBuf {
        let gh = fake_gh(name);
        let view = "  \"pr view\") f=\"$D/pr-$3.json\"; ";
        let old = "A=\"$(cat \"$f\" 2>/dev/null)\"; if [ -f \"$D/old\" ] && mkdir \"$D/first\" 2>/dev/null; then touch \"$D/asked\"; while [ -f \"$D/old\" ]; do sleep 0.02; done; echo \"$A\"; exit 0; fi; ";
        let script = std::fs::read_to_string(&gh).unwrap();
        assert!(script.contains(view));
        std::fs::write(&gh, script.replace(view, &format!("{view}{old}"))).unwrap();
        gh
    }

    /// `asks` begins to ask GitHub, `meanwhile` happens, then `asks` gets the answer from before it.
    fn answered_late(gh: &Path, asks: impl FnOnce() + Send, meanwhile: impl FnOnce()) {
        let (old, asked) = (gh.with_file_name("old"), gh.with_file_name("asked"));
        let _ = (std::fs::remove_file(&asked), std::fs::remove_dir(gh.with_file_name("first")));
        std::fs::write(&old, "").unwrap();
        std::thread::scope(|scope| {
            let asking = scope.spawn(asks);
            let t = std::time::Instant::now();
            while !asked.exists() {
                assert!(t.elapsed().as_secs() < 20 && !asking.is_finished(), "GitHub was never asked");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            meanwhile();
            std::fs::remove_file(&old).unwrap();
        });
    }

    /// A look at GitHub that began before the merge and ends after it says
    /// "open". The PR stays merged, and is looked at once more, as any that
    /// closed; its merge card doesn't come back.
    #[test]
    fn an_answer_from_before_the_merge_doesnt_open_it_again() {
        let gh = gh_with_an_old_answer("old-answer");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let new = |n: u64| {
            serve(&gh, n, "OPEN", passing(), "abc");
            prs.found(&[("o/app".to_string(), n)], "t58", "shop", Some("menu"), true);
            prs.set_review(&key("o/app", n), Some(crate::reviews::Brief { status: "agreed".into(), sha: "abc".into(), ..Default::default() }));
            key("o/app", n)
        };
        let merged = |k: &str, n: u64| {
            serve(&gh, n, "MERGED", passing(), "abc");
            assert_eq!(prs.merged(k, "mac").unwrap().state, "merged");
        };
        let after = |k: &str| {
            let pr = prs.get(k).unwrap();
            (pr.state.clone(), pr.waiting, pr.settled, next_check(&pr).is_some())
        };
        // The look the tower takes by itself, and a phone's before it confirms.
        let k = new(12);
        answered_late(&gh, || assert!(prs.poll("o/app#12").is_none()), || merged(&k, 12));
        assert_eq!(after(&k), ("merged".into(), false, false, true), "state, waiting, settled, looked at once more");
        let k = new(13);
        answered_late(&gh, || assert_eq!(prs.confirm("o/app#13", "phone").unwrap().1.state, "merged"), || merged(&k, 13));
        assert_eq!(after(&k), ("merged".into(), false, false, true));
        // GitHub itself is behind, asked after the merge: it stays merged, and that was its last look.
        serve(&gh, 13, "OPEN", passing(), "abc");
        prs.poll(&k);
        assert_eq!(after(&k), ("merged".into(), false, true, false));
        // A new head is known, and an older look ends: its answer is from before the push.
        let k = new(14);
        answered_late(&gh, || drop(prs.poll("o/app#14")), || {
            serve(&gh, 14, "OPEN", passing(), "def");
            prs.poll(&k);
        });
        assert_eq!(prs.get(&k).unwrap().head_sha, "def");
        // Closed, not merged, and opened again on GitHub: open here too, and looked at as any other.
        serve(&gh, 14, "CLOSED", passing(), "def");
        assert_eq!(prs.poll(&k).unwrap().state, "closed");
        serve(&gh, 14, "OPEN", passing(), "def");
        prs.poll(&k);
        let pr = prs.get(&k).unwrap();
        assert_eq!((pr.state.as_str(), next_check(&pr).is_some()), ("open", true));
    }

    /// Two hear of a new PR at once: its session, as its turn ends, and
    /// another that only mentions it. The first one in stands, and what the
    /// other knows is added to it.
    #[test]
    fn a_new_pr_found_twice_at_once_still_waits_for_the_user() {
        let gh = fake_gh("found-twice");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let opened = Arc::new(Mutex::new(vec![]));
        let o = opened.clone();
        prs.on_change(Box::new(move |op, pr| o.lock().unwrap().push(format!("{op} {}", pr.session))));
        let (p2, once) = (prs.clone(), std::sync::atomic::AtomicBool::new(false));
        prs.on_owner(Box::new(move |_, _, _| {
            if !once.swap(true, Ordering::SeqCst) {
                p2.found(&[("o/app".to_string(), 12)], "t58", "shop", Some("menu"), true);
                p2.report_impact("o/app#12", "breaks", "the till reads the field this takes away", "t58").unwrap();
            }
            Some(Claimant { address: "t58".into(), name: "shop".into(), space: Some("menu".into()), ..Default::default() })
        }));
        assert_eq!(prs.mentioned(&[("o/app".to_string(), 12)], "t9", "other", Some("menu"), false).len(), 1, "it is open, and told as such");
        let pr = prs.get("o/app#12").unwrap();
        assert!(pr.waiting, "its session ended its turn on it: the user's to merge");
        assert!(pr.impact.is_some_and(|i| i.breaks()), "and what was reported on it stays");
        assert_eq!(opened.lock().unwrap().iter().filter(|o| o.starts_with("open")).count(), 1, "one new PR: {:?}", opened.lock());
    }

    /// While a PR is changed, everybody who reads or changes one waits: so
    /// nobody is asked anything there. Every look at GitHub in these tests
    /// goes through the same check.
    #[test]
    #[cfg(debug_assertions)]
    fn nothing_is_asked_while_the_prs_are_locked() {
        let gh = fake_gh("in-a-step");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".to_string(), 12)], "t58", "shop", Some("menu"), false);
        let asks: [&dyn Fn(); 3] = [
            &|| drop(fetch(&gh, "o/app", 12)),
            &|| drop(disabled_workflows("o/app")),
            &|| drop(crate::ticket::run_with_input(Command::new("/bin/cat"), "", ASK_LIMIT)),
        ];
        for (n, ask) in asks.into_iter().enumerate() {
            ask();
            let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                prs.change("o/app#12", |_| {
                    ask();
                    Change::None
                })
            }));
            assert!(asked.is_err(), "{n}: asked in a step");
            // The step is over, however it ended.
            ask();
            assert!(prs.poll("o/app#12").is_none() && prs.get("o/app#12").unwrap().error.is_none());
        }
    }

    /// `gh` can hang (no network, a proxy that says nothing): it is stopped, and says so.
    #[test]
    fn a_gh_that_hangs_is_stopped() {
        let gh = fake_gh("hangs");
        serve(&gh, 12, "OPEN", passing(), "abc");
        assert!(gh_within(&gh, &["pr", "view", "12"], Duration::from_secs(20)).unwrap().contains("\"OPEN\""));
        std::fs::write(gh.with_file_name("hold"), "").unwrap();
        let t = std::time::Instant::now();
        let e = format!("{:#}", gh_within(&gh, &["pr", "view", "12"], Duration::from_millis(300)).unwrap_err());
        std::fs::remove_file(gh.with_file_name("hold")).unwrap();
        assert!(e.contains("gh pr view took longer"), "{e}");
        assert!(t.elapsed().as_secs() < 10, "{:?}", t.elapsed());
    }

    /// GitHub merged it, but its answer never came (stopped, or the network
    /// went): it is merged. When it isn't, it failed, with what `gh` said.
    #[test]
    fn a_merge_whose_answer_never_came_is_a_merge() {
        let gh = fake_gh("merge-no-answer");
        let script = std::fs::read_to_string(&gh).unwrap();
        let made = "\"$D/pr-$3.json\" ;;\n  \"pr list\")";
        assert!(script.contains(made));
        std::fs::write(&gh, script.replace(made, "\"$D/pr-$3.json\"; echo 'connection reset' >&2; exit 1 ;;\n  \"pr list\")")).unwrap();
        serve(&gh, 12, "OPEN", passing(), "abc");
        assert_eq!(merge(&gh, "o/app", 12, "abc", "", false).unwrap().state, "merged");
        std::fs::write(&gh, script.replace("  \"pr merge\") sed", "  \"pr merge\") echo 'connection reset' >&2; exit 1; sed")).unwrap();
        serve(&gh, 13, "OPEN", passing(), "abc");
        assert_eq!(merge(&gh, "o/app", 13, "abc", "", false).unwrap_err(), Refusal::Failed("connection reset".into()));
    }

    /// It closes between the look at it and the mark that it waits.
    #[test]
    fn one_that_closed_meanwhile_doesnt_wait_for_the_user() {
        let gh = fake_gh("closed-meanwhile");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".to_string(), 12)], "t58", "shop", Some("menu"), false);
        let (p2, g2) = (prs.clone(), gh.clone());
        prs.on_owner(Box::new(move |_, _, _| {
            serve(&g2, 12, "MERGED", passing(), "abc");
            p2.poll("o/app#12");
            None
        }));
        prs.mentioned(&[("o/app".to_string(), 12)], "t9", "other", Some("menu"), true);
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.state.as_str(), pr.waiting), ("merged", false));
    }

    /// Merged, and GitHub has no answer for it any more (its repo is gone,
    /// say): the look after the merge is the last one all the same.
    #[test]
    fn a_merged_pr_without_an_answer_isnt_asked_about_for_ever() {
        let gh = fake_gh("merged-no-answer");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.found(&[("o/app".to_string(), 12)], "t58", "shop", Some("menu"), true);
        serve(&gh, 12, "MERGED", passing(), "abc");
        prs.merged("o/app#12", "mac").unwrap();
        std::fs::remove_file(gh.with_file_name("pr-12.json")).unwrap();
        let later = crate::history::now_ms() + 2 * MIN;
        for n in 0..5 {
            assert_eq!(prs.due(later).len(), usize::from(n == 0), "look {n}");
            if n == 0 {
                prs.poll("o/app#12");
            }
        }
    }

    /// A new PR is merged while its "open" is told (its review begins there,
    /// Herdr is asked for a terminal): it doesn't wait for the user.
    #[test]
    fn a_new_pr_that_closed_while_it_was_told_doesnt_wait() {
        let gh = fake_gh("closed-while-told");
        serve(&gh, 12, "OPEN", passing(), "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let (p2, g2) = (prs.clone(), gh.clone());
        prs.on_change(Box::new(move |op, _| {
            if op == "open" {
                serve(&g2, 12, "MERGED", passing(), "abc");
                p2.poll("o/app#12");
            }
        }));
        prs.found(&[("o/app".to_string(), 12)], "t58", "shop", Some("menu"), true);
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.state.as_str(), pr.waiting), ("merged", false));
    }

    #[test]
    fn merging_asks_github_again_and_never_forces() {
        let gh = fake_gh("merge");
        serve(&gh, 12, "OPEN", json!([{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE"}]), "abc");
        // Failing checks: not without the second confirmation.
        assert!(matches!(merge(&gh, "o/app", 12, "abc", "", false), Err(Refusal::NeedsOverride(_))));
        // New commits since it was confirmed: look again.
        assert!(matches!(merge(&gh, "o/app", 12, "old", "", true), Err(Refusal::Changed(_))));
        // The same commit, but it goes somewhere else by now.
        let e = merge(&gh, "o/app", 12, "abc", "dev", true).unwrap_err();
        assert_eq!(e, Refusal::Changed("It merges into main now, not into dev as you saw it: look at it again.".into()));
        assert!(!calls(&gh).contains("pr merge"));
        // Confirmed twice (the failure is unrelated): the repo's method, pinned to the commit.
        let pr = merge(&gh, "o/app", 12, "abc", "main", true).unwrap();
        assert_eq!(pr.state, "merged");
        let log = calls(&gh);
        assert!(log.contains("pr merge 12 --repo o/app --squash --match-head-commit abc"), "{log}");
        assert!(!log.contains("--admin") && !log.contains("--auto"), "{log}");
        // Merged already: blocked.
        assert!(matches!(merge(&gh, "o/app", 12, "abc", "", true), Err(Refusal::Blocked(_))));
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
        assert_eq!(prs.take_token(&token, "o/app#12", "d_phone").map(|s| s.head).as_deref(), Some("abc"));
        assert_eq!(prs.take_token(&token, "o/app#12", "d_phone"), None, "once");
        // Not merged yet: nothing to report.
        assert_eq!(prs.merged("o/app#12", "mac"), None);
        merge(&gh, "o/app", 12, "abc", "", false).unwrap();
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
        let mut wrong = prs.get("eyzhub/eyzflow#880").unwrap();
        (wrong.session, wrong.name) = ("t18f".into(), "orchestrator".into());
        prs.put(wrong.clone(), "update");
        prs.mentioned(&[link(880)], "t7h", "eyzflow", Some("sandbox"), true);
        assert_eq!(prs.get("eyzhub/eyzflow#880").unwrap().session, "t7h");
        // And at the daemon's start, every known one is checked.
        prs.put(wrong, "update");
        assert_eq!(prs.reown(&sandbox()), ["eyzhub/eyzflow#880"]);
        assert_eq!(prs.get("eyzhub/eyzflow#880").unwrap().name, "eyzflow");
        assert!(prs.reown(&sandbox()).is_empty(), "once");
        // A closed one stays as it was.
        let mut closed = prs.get("eyzhub/eyzflow#879").unwrap();
        (closed.session, closed.state) = ("t18f".into(), "merged".into());
        prs.put(closed, "update");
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
            let e = merge_own(&gh, "o/app", n, "h1", "dev", &|| Ok(())).unwrap_err();
            assert!(matches!(&e, Refusal::Changed(m) if m.contains(says)), "{n}: {e:?}");
        }
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        // The user confirmed PR 3 with its checks running: theirs to say.
        assert_eq!(merge(&gh, "o/app", 3, "h1", "", false).unwrap().state, "merged");
        // As it was looked at: merged, with nothing asked of GitHub between the look and the merge.
        let f = gh.with_file_name("pr-6.json");
        std::fs::copy(gh.with_file_name("pr-5.json"), &f).unwrap();
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"h2\"", "\"h1\"")).unwrap();
        assert_eq!(merge_own(&gh, "o/app", 6, "h1", "dev", &|| Ok(())).unwrap().state, "merged");
        let log = calls(&gh);
        let mine: Vec<&str> = log.lines().filter(|l| l.contains(" 6 ")).collect();
        assert!(mine[0].starts_with("pr view 6") && mine[1].starts_with("pr merge 6") && mine[1].ends_with("--match-head-commit h1"), "{mine:?}");
        let at = log.lines().position(|l| l.starts_with("pr view 6")).unwrap();
        assert!(log.lines().nth(at + 1).unwrap().starts_with("pr merge 6"), "{log}");
    }

    /// A store whose file is there and can't be read, with a PR the user stopped in it.
    fn unread_store(name: &str, how: &str) -> (Prs, PathBuf, Vec<u8>, Vec<u8>) {
        use crate::kept::tests::spoil;
        let gh = fake_gh(name);
        let ui = gh.with_file_name("ui");
        std::fs::create_dir_all(&ui).unwrap();
        for n in [1, 2] {
            serve(&gh, n, "OPEN", passing(), &format!("sha{n}"));
        }
        let first = Prs::at(path_in(&ui), gh.clone());
        first.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), true);
        assert_eq!(first.stop_merging(&["o/app#1".into(), "o/app#7".into()]), ["o/app#1"]);
        let good = std::fs::read(path_in(&ui)).unwrap();
        let bad = spoil(&path_in(&ui), how);
        (Prs::at(path_in(&ui), gh), ui, good, bad)
    }

    /// `prs.json` can't be read as the tower starts: no PR is known, so none is
    /// taken in, moved or merged, and the file stays as it is. Once it reads,
    /// what the user said stands, and a PR found meanwhile comes in.
    /// That the merges on hold were lost once is known again as soon as the file reads.
    #[test]
    fn a_file_that_reads_again_says_when_the_holds_were_lost() {
        let (prs, ui, good, _) = unread_store("unread-lost", crate::kept::tests::WAYS[0]);
        let mut v: Value = serde_json::from_slice(good.as_ref()).unwrap();
        v["holds_lost_ms"] = 7.into();
        crate::kept::tests::mend(&path_in(&ui), v.to_string().as_ref());
        assert!(prs.read_again());
        assert_eq!(prs.holds_lost_ms.load(Ordering::SeqCst), 7);
    }

    #[test]
    fn a_store_that_cant_be_read_is_never_begun_anew() {
        use crate::kept::tests::{WAYS, held, mend};
        for (n, how) in WAYS.into_iter().enumerate() {
            let (prs, ui, good, bad) = unread_store(&format!("unread-{n}"), how);
            let told: Arc<Mutex<Vec<String>>> = Arc::default();
            let t2 = told.clone();
            prs.on_change(Box::new(move |op, pr| t2.lock().unwrap().push(format!("{op} {}", pr.key()))));
            assert!(prs.unread().is_some() && prs.shut().unwrap().contains("can't be read"), "{how}");
            for _ in 0..2 {
                assert!(prs.found(&[("o/app".into(), 2)], "t2", "menu", Some("Shop"), true).is_empty(), "{how}");
            }
            for e in [
                prs.track("o/app", 2, "t2", "menu", Some("Shop")).map(|_| ()),
                prs.confirm("o/app#1", "mac").map(|_| ()),
                prs.report_check("o/app#1", "c1", "passed", "12 passed", "t1").map(|_| ()),
                prs.known("o/app#1").map(|_| ()),
            ] {
                let e = e.unwrap_err().to_string();
                assert!(e.contains("can't be read"), "{how}: {e}");
            }
            assert!(prs.take_missed().is_empty() && !prs.read_again() && told.lock().unwrap().is_empty(), "{how}");
            prs.save_again();
            assert_eq!(held(&path_in(&ui)), bad, "{how}: as it was");
            assert!(!calls(prs.gh()).contains("pr view 2"), "{how}: nothing is looked up for a store that takes none");
            // It reads again.
            mend(&path_in(&ui), &good);
            assert!(prs.read_again() && !prs.read_again() && prs.shut().is_none(), "{how}");
            assert!(prs.get("o/app#1").unwrap().stopped_ms.is_some(), "{how}: the stop stands");
            assert_eq!(prs.take_missed().iter().map(Pr::key).collect::<Vec<_>>(), ["o/app#2"], "{how}: once, though it was named twice");
            assert!(prs.take_missed().is_empty());
            let new = prs.get("o/app#2").unwrap();
            assert_eq!((new.session.as_str(), new.space.as_deref(), new.waiting), ("t2", Some("Shop"), true));
            assert_eq!(load_from(&ui).len(), 2, "{how}: and it is written as ever");
        }
    }

    /// Nothing in the store writes over a file that wasn't read, whoever asks; and who only reads it
    /// (the window) has what it last held.
    #[test]
    fn what_wasnt_read_is_written_over_by_nobody() {
        use crate::kept::tests::held;
        let (prs, ui, _, bad) = unread_store("written-over", "cut off");
        let new = Pr { repo: "o/app".into(), number: 2, state: "open".into(), ..Default::default() };
        assert!(!prs.put_new(new, "new", |_| panic!("nobody hears of it")) && prs.list().is_empty());
        prs.save(&BTreeMap::new());
        assert_eq!(held(&path_in(&ui)), bad);
        let (prs, ui) = {
            let gh = fake_gh("last-held");
            let ui = gh.with_file_name("ui");
            std::fs::create_dir_all(&ui).unwrap();
            serve(&gh, 1, "OPEN", passing(), "sha1");
            (Prs::at(path_in(&ui), gh), ui)
        };
        prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), true);
        assert_eq!(load_from(&ui).len(), 1);
        std::fs::write(path_in(&ui), "{").unwrap();
        assert_eq!(load_from(&ui).keys().collect::<Vec<_>>(), ["o/app#1"]);
    }

    /// A hold is on what is open, told once however often it is said, and lifted by a newer word only.
    #[test]
    fn a_hold_is_on_what_is_open_until_a_newer_word() {
        let gh = fake_gh("held-once");
        let file = gh.with_file_name("prs.json");
        let pr = |n: u64, state: &str| Pr { repo: "o/app".into(), number: n, state: state.into(), waiting: true, ..Default::default() };
        std::fs::write(&file, json!({ "prs": [pr(1, "open"), pr(2, "closed")] }).to_string()).unwrap();
        let prs = Prs::at(file.clone(), gh);
        let told: Arc<Mutex<usize>> = Arc::default();
        let t = told.clone();
        prs.on_change(Box::new(move |_, _| *t.lock().unwrap() += 1));
        let keys = ["o/app#1", "o/app#2"].map(String::from);
        let now = |k: &str| (prs.get(k).unwrap().held_ms, prs.get(k).unwrap().held_unknown, *told.lock().unwrap());
        assert_eq!((prs.holds_unknown(3), now(&keys[0])), (keys[..1].to_vec(), (Some(3), true, 1)));
        assert_eq!((prs.hold_merging(&keys, 5), now(&keys[0])), (keys[..1].to_vec(), (Some(5), false, 2)), "known by now");
        assert!(prs.hold_merging(&keys, 5).is_empty() && prs.hold_merging(&keys, 4).is_empty() && prs.holds_unknown(9).is_empty());
        assert_eq!((prs.hold_merging(&keys, 7), now(&keys[0])), (keys[..1].to_vec(), (Some(7), false, 2)), "held once more: newer, and nobody is told");
        prs.let_go(&keys[0], 6);
        assert_eq!(now(&keys[0]), (Some(7), false, 2));
        prs.let_go(&keys[0], 7);
        assert_eq!((now(&keys[0]), now(&keys[1])), ((None, false, 3), (None, false, 3)));
        // (A look that read the hold just before they let go of it: that is over.)
        assert!(prs.hold_merging(&keys, 5).is_empty() && prs.hold_merging(&keys, 7).is_empty() && prs.dismissed_merging(&keys, 6).is_empty());
        assert_eq!((prs.hold_merging(&keys, 8), now(&keys[0])), (keys[..1].to_vec(), (Some(8), false, 4)), "a new one isn't");
        // (A press from before that, which comes through only now, changes nothing of it.)
        prs.let_go(&keys[0], 10);
        prs.let_go(&keys[0], 6);
        assert!(prs.hold_merging(&keys, 8).is_empty() && now(&keys[0]).0.is_none());
    }

    /// The last question before a merge, and the merge: nobody's word comes in between. A stop or a hold before it stops
    /// it, one after it finds it out, for as long as nobody knows what came of it, also when it is asked for twice.
    #[test]
    fn a_merge_is_out_until_it_is_known_what_came_of_it() {
        let gh = fake_gh("sets-out");
        let file = gh.with_file_name("prs.json");
        let pr = |n: u64| Pr { repo: "o/app".into(), number: n, state: "open".into(), ..Default::default() };
        std::fs::write(&file, json!({ "prs": [pr(1), pr(2), pr(3)] }).to_string()).unwrap();
        let prs = Prs::at(file, gh);
        let k = |n: u64| format!("o/app#{n}");
        prs.stop_merging(&[k(2)]);
        prs.hold_merging(&[k(3)], 5);
        assert_eq!([2, 3, 4].map(|n| prs.sets_out(&k(n)).err()), [Some("you stopped the merging".into()), prs.get(&k(3)).unwrap().held_line(), Some("it went from the store".into())]);
        let (one, two) = (prs.sets_out(&k(1)).unwrap(), prs.clone().sets_out(&k(1)).unwrap());
        prs.hold_merging(&[k(1)], 5);
        assert!(prs.is_out(&k(1)) && ![2, 3, 4].iter().any(|n| prs.is_out(&k(*n))) && prs.sets_out(&k(1)).is_err());
        drop(one);
        assert!(prs.is_out(&k(1)), "the other one is");
        drop(two);
        assert!(!prs.is_out(&k(1)));
    }

    /// A stop is told once and only of what can still be merged, and counts from the last time it was said;
    /// and a PR the store doesn't know (any more) isn't merged either.
    #[test]
    fn a_stop_is_told_once_and_only_of_what_is_open() {
        let gh = fake_gh("stop-once");
        serve(&gh, 1, "OPEN", passing(), "sha1");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh);
        prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), true);
        prs.put(Pr { repo: "o/app".into(), number: 2, state: "merged".into(), ..Default::default() }, "new");
        let told: Arc<Mutex<Vec<String>>> = Arc::default();
        let t2 = told.clone();
        prs.on_change(Box::new(move |_, pr| t2.lock().unwrap().push(pr.key())));
        let keys = ["o/app#1".to_string(), "o/app#2".into(), "o/app#3".into()];
        assert_eq!(prs.stop_merging(&keys), keys[..1]);
        let at = prs.get("o/app#1").unwrap().stopped_ms.unwrap();
        std::thread::sleep(Duration::from_millis(3));
        assert_eq!(prs.stop_merging(&keys), keys[..1]);
        let (first, at) = (at, prs.get("o/app#1").unwrap().stopped_ms.unwrap());
        assert!(at > first);
        assert_eq!((prs.get("o/app#2").unwrap().stopped_ms, told.lock().unwrap().len()), (None, 1));
        assert_eq!(keys.each_ref().map(|k| prs.stopped(k).err()), [Some("you stopped the merging".into()), None, Some("it went from the store".into())]);
        // (A press from before the stop lifts nothing.)
        keys.iter().for_each(|k| prs.press_again(k, at - 1));
        assert_eq!((prs.get("o/app#1").unwrap().stopped_ms, told.lock().unwrap().len()), (Some(at), 1));
        keys.iter().for_each(|k| prs.press_again(k, at));
        assert_eq!((prs.stopped(&keys[0]), told.lock().unwrap().len()), (Ok(()), 2));
    }

    /// Going on without it is the user's: put aside whole beside the folder. One that reads by then stands.
    #[test]
    fn going_on_without_the_prs_puts_the_file_aside_whole() {
        use crate::kept::tests::mend;
        let (prs, ui, good, bad) = unread_store("without", "cut off");
        let to = prs.go_on_without().unwrap().unwrap();
        assert!(to.parent() == ui.parent() && std::fs::read(&to).unwrap() == bad, "{}", to.display());
        assert_eq!((prs.unread(), prs.list().len()), (None, 0));
        assert_eq!(prs.go_on_without().unwrap(), None);
        let (prs, ui, _, _) = unread_store("without-late", "cut off");
        mend(&path_in(&ui), &good);
        assert_eq!(prs.go_on_without().unwrap(), None);
        assert!(prs.get("o/app#1").unwrap().stopped_ms.is_some() && std::fs::read(path_in(&ui)).unwrap() == good);
        // No room to write that they went on without it: nothing is changed, and a new start knows as little.
        let (prs, ui, _, bad) = unread_store("without-room", "cut off");
        assert!(crate::save::tests::with_room(0, || prs.go_on_without()).is_err() && prs.unread().is_some());
        assert_eq!((std::fs::read(path_in(&ui)).unwrap(), std::fs::read_dir(ui.parent().unwrap()).unwrap().filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().contains(".bad-")).count()), (bad, 0));
        assert!(prs.go_on_without().unwrap().is_some() && prs.unread().is_none());
        // It can't be put aside: nothing is begun.
        let (prs, ui, _, bad) = unread_store("without-stuck", "cut off");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ui, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(prs.go_on_without().is_err() && prs.unread().is_some());
        std::fs::set_permissions(&ui, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(std::fs::read(path_in(&ui)).unwrap(), bad);
    }

    /// While something else holds new ones back (`hold_new`), one found is taken in after it, a known one goes on.
    #[test]
    fn a_pr_found_while_none_is_taken_in_comes_in_later() {
        let gh = fake_gh("hold-new");
        for n in [1, 2] {
            serve(&gh, n, "OPEN", passing(), &format!("sha{n}"));
        }
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let held = Arc::new(AtomicBool::new(false));
        let h2 = held.clone();
        prs.hold_new(Box::new(move || h2.load(Ordering::SeqCst).then(|| "the reviews can't be read".to_string())));
        prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), false);
        held.store(true, Ordering::SeqCst);
        prs.found(&[("o/app".into(), 1), ("o/app".into(), 2)], "t1", "cart", Some("Shop"), true);
        assert!(prs.get("o/app#1").unwrap().waiting && prs.get("o/app#2").is_none());
        assert!(prs.track("o/app", 2, "t1", "cart", None).unwrap_err().to_string().contains("o/app#2 isn't tracked: the reviews can't be read"));
        assert!(prs.take_missed().is_empty());
        held.store(false, Ordering::SeqCst);
        assert_eq!(prs.take_missed().iter().map(Pr::key).collect::<Vec<_>>(), ["o/app#2"]);
    }

    /// A write that failed (a full disk) is made again: the stop would be gone at the next start.
    #[test]
    fn a_failed_write_is_made_again() {
        use std::os::unix::fs::PermissionsExt;
        let gh = fake_gh("unsaved");
        let ui = gh.with_file_name("ui");
        std::fs::create_dir_all(&ui).unwrap();
        serve(&gh, 1, "OPEN", passing(), "sha1");
        let prs = Prs::at(path_in(&ui), gh.clone());
        prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), true);
        let before = std::fs::read(path_in(&ui)).unwrap();
        std::fs::set_permissions(&ui, std::fs::Permissions::from_mode(0o500)).unwrap();
        prs.stop_merging(&["o/app#1".into()]);
        prs.save_again();
        assert_eq!(std::fs::read(path_in(&ui)).unwrap(), before);
        std::fs::set_permissions(&ui, std::fs::Permissions::from_mode(0o700)).unwrap();
        // (On a full disk no try leaves a piece of it: it is tried every few seconds.)
        let all = || std::fs::read_dir(ui.parent().unwrap()).unwrap().count() + std::fs::read_dir(&ui).unwrap().count();
        let files = all();
        crate::save::tests::with_room(40, || (0..3).for_each(|_| prs.save_again()));
        assert_eq!((all(), std::fs::read(path_in(&ui)).unwrap()), (files, before));
        prs.save_again();
        assert!(Prs::at(path_in(&ui), gh).get("o/app#1").unwrap().stopped_ms.is_some());
        // Nothing more is written once it is kept.
        std::fs::remove_file(path_in(&ui)).unwrap();
        prs.save_again();
        assert!(!path_in(&ui).exists());
    }

    /// GitHub says nothing at the moment a PR is found: it is asked again, less and less often, and the PR comes in
    /// as it would have then, once. One GitHub says doesn't exist isn't asked about again, nor any for longer than a day.
    #[test]
    fn a_pr_github_said_nothing_about_as_it_was_found_comes_in_later() {
        let gh = fake_gh("unanswered");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let script = std::fs::read_to_string(&gh).unwrap();
        let down = |on: bool| {
            let says = if on { "#!/bin/bash\necho \"$*\" >> \"$(dirname \"$0\")/calls.log\"\necho 'error connecting to api.github.com' >&2\nexit 1\n".to_string() } else { script.clone() };
            std::fs::write(&gh, says).unwrap();
        };
        let asked = || std::fs::read_to_string(gh.with_file_name("calls.log")).unwrap_or_default().matches("pr view").count();
        serve(&gh, 1, "OPEN", passing(), "sha1");
        down(true);
        for waiting in [false, true] {
            assert!(prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), waiting).is_empty());
        }
        let (now, before) = (crate::history::now_ms(), asked());
        assert!(prs.take_missed_at(now).is_empty() && asked() == before, "not at once");
        assert!(prs.take_missed_at(now + 3 * MIN).is_empty() && asked() == before + 1, "still nothing");
        assert!(prs.take_missed_at(now + 3 * MIN).is_empty() && asked() == before + 1, "and later again");
        down(false);
        assert_eq!(prs.take_missed_at(now + 10 * MIN).iter().map(Pr::key).collect::<Vec<_>>(), ["o/app#1"]);
        let pr = prs.get("o/app#1").unwrap();
        assert_eq!((pr.session.as_str(), pr.space.as_deref(), pr.waiting), ("t1", Some("Shop"), true), "its turn had ended on it");
        let before = asked();
        assert!(prs.take_missed_at(now + 90 * MIN).is_empty() && asked() == before, "once");
        // No such PR: an answer.
        assert!(prs.found(&[("o/app".into(), 9)], "t1", "cart", Some("Shop"), true).is_empty());
        let before = asked();
        assert!(prs.take_missed_at(now + 90 * MIN).is_empty() && asked() == before);
        // Nothing for a day: no longer.
        serve(&gh, 2, "OPEN", passing(), "sha2");
        down(true);
        prs.found(&[("o/app".into(), 2)], "t1", "cart", Some("Shop"), true);
        down(false);
        assert!(prs.take_missed_at(now + 25 * 60 * MIN).is_empty() && prs.take_missed_at(now + 3 * MIN).is_empty() && prs.get("o/app#2").is_none());
    }

    /// A stop of a kind this tower doesn't know (a later one wrote it) is a stop, and no reason not to read the file.
    #[test]
    fn a_stop_of_a_kind_a_later_tower_wrote_is_a_stop() {
        let read = |how: &str| serde_json::from_value::<Pr>(json!({ "repo": "o/app", "number": 1, "stopped_ms": 7, "stopped_as": how })).unwrap();
        for (how, is) in [("reopened", StoppedAs::Reopened), ("unknown", StoppedAs::Unknown), ("moonlit", StoppedAs::Unknown)] {
            assert_eq!((read(how).stopped_ms, read(how).stopped_as), (Some(7), is), "{how}");
        }
        assert_eq!(serde_json::to_value(StoppedAs::Unknown).unwrap(), "unknown");
        assert!(serde_json::to_value(Pr { stopped_ms: Some(7), ..Default::default() }).unwrap().get("stopped_as").is_none());
    }

    /// Closed on GitHub without a merge, then opened again there: it is looked at, and waits for the user, as before.
    /// It is asked about for a day; a merged one never again.
    #[test]
    fn a_pr_opened_again_on_github_is_looked_at_again() {
        for (looks, state) in [(1, "CLOSED"), (3, "CLOSED"), (2, "MERGED")] {
            let gh = fake_gh(&format!("again-{looks}-{state}"));
            let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
            serve(&gh, 1, "OPEN", passing(), "sha1");
            prs.found(&[("o/app".into(), 1)], "t1", "cart", Some("Shop"), true);
            let k = "o/app#1";
            serve(&gh, 1, state, passing(), "sha1");
            for _ in 0..looks {
                std::thread::sleep(Duration::from_millis(3));
                prs.poll(k);
            }
            let closed = prs.get(k).unwrap();
            assert!(!closed.open() && !closed.waiting, "{closed:?}");
            let due = next_check(&closed).map(|at| at.saturating_sub(closed.checked_ms) / MIN);
            assert_eq!(due, [None, Some(1), None, Some(15)][if state == "MERGED" { 0 } else { looks }], "{looks} {state}");
            if state == "MERGED" {
                continue;
            }
            serve(&gh, 1, "OPEN", passing(), "sha1");
            prs.poll(k);
            let pr = prs.get(k).unwrap();
            assert_eq!((pr.open(), pr.waiting, pr.settled, pr.closed_ms, next_check(&pr).is_some()), (true, true, false, None, true), "{looks}");
            // Closed for good: a day later it is let be.
            serve(&gh, 1, state, passing(), "sha1");
            prs.poll(k);
            prs.change(k, |p| {
                p.closed_ms = Some(1);
                Change::Quiet
            });
            prs.poll(k);
            assert!(prs.get(k).unwrap().settled && next_check(&prs.get(k).unwrap()).is_none());
        }
    }
}
