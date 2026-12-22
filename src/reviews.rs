//! A reviewer for the PRs a space's sessions open (`docs/quiet-tower.md`,
//! "PR review").
//!
//! - **The switch** is the space's (`Mission::review`, on unless the user
//!   turned it off: `tower space review <space> off`, `tower launch
//!   --no-review`, the New space card, the space's head).
//! - **A PR found** (`crate::prs`: a session's turn printed its link) in a
//!   space with review on gets ONE reviewer session: same space, same repo,
//!   same account, named `<space>-review-<repo>-<n>`, in a checkout of its
//!   own detached at the PR's head. Never for a PR a reviewer made, never
//!   twice for one PR.
//! - **The reviewer** looks for critical issues only, comments on the PR
//!   with `gh`, messages the owner itself (`tower queue`: the tower passes
//!   nothing on) and reports to the tower (`tower review report|agree`).
//! - **The owner** gets one short note from the tower per round that found
//!   something critical (who the reviewer is and what to do; never the
//!   comments themselves), and may say it fixed them (`tower review fixed`).
//! - **Rounds**: three reports with critical issues and no agreement put it
//!   to the user, as one decision; the answer goes to both sessions.
//! - **The end**: agreed, the PR merged or closed, the space closed or its
//!   review turned off. The reviewer session ends; the record stays.
//!
//! This file is the part without side effects: the store (`reviews.json` in
//! the state folder), its steps, the names, the reviewer's instructions,
//! the owner's note, the decision, and what the PR's chip and merge card
//! say. The daemon runs it (`daemon::reviews`).

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::prs::Pr;
use crate::worktrees::Deps;

/// Rounds with critical issues and no agreement before the user decides.
pub const ROUNDS: u32 = 3;
/// Reviews that are over and kept in the store (the newest).
pub const KEEP_OVER: usize = 50;
/// A session's name is cut to this, as `tower launch` cuts one.
const NAME_CHARS: usize = 48;
/// The label a reviewer's terminal carries (`reviewer`), and the PR it reviews.
pub const LABEL_ROLE: &str = "tower.role";
pub const LABEL_REVIEW: &str = "tower.review";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The reviewer reads it (first, or again after the owner's fixes).
    #[default]
    Reviewing,
    /// It found critical issues: the owner fixes them.
    Changes,
    /// Both agree: the reviewer approved it.
    Agreed,
    /// Three rounds and no agreement: the user decides.
    Stuck,
    /// Over without agreement: the PR merged or closed, the space closed,
    /// review turned off, the reviewer gone or never opened.
    Ended,
}

impl Status {
    pub fn word(&self) -> &'static str {
        match self {
            Status::Reviewing => "reviewing",
            Status::Changes => "changes",
            Status::Agreed => "agreed",
            Status::Stuck => "stuck",
            Status::Ended => "ended",
        }
    }

    pub fn parse(w: &str) -> Status {
        match w {
            "changes" => Status::Changes,
            "agreed" => Status::Agreed,
            "stuck" => Status::Stuck,
            "ended" => Status::Ended,
            _ => Status::Reviewing,
        }
    }

    /// Nothing more happens to it.
    pub fn over(&self) -> bool {
        matches!(self, Status::Agreed | Status::Ended)
    }
}

/// One thing that happened to a review, for `tower review show`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub at_ms: u64,
    /// `opened`, `started`, `report`, `fixed`, `agreed`, `stuck`, `ended`.
    pub what: String,
    /// The terminal that said so (empty: the tower).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub critical: Option<u32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// One PR's review, as `reviews.json` keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    /// The PR's key, `owner/name#12`.
    pub key: String,
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub base: String,
    pub head: String,
    /// The head commit when the review began (or began again).
    pub head_sha: String,
    /// The head commit the agreement is on: a push past it reopens the review.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agreed_sha: String,
    /// The commit an earlier agreement was on, when this review began again
    /// for commits pushed after it ("": its first).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub again_from: String,
    /// Why nobody reads what was pushed since it agreed; empty: somebody does.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unread: String,
    pub space: String,
    /// The session that opened the PR: its address and name.
    pub owner: String,
    pub owner_name: String,
    /// When the owner's terminal was made: which terminal at that address it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_created_ms: Option<u64>,
    /// The reviewer session ("" until it is open, or when it never opened).
    pub reviewer: String,
    pub reviewer_name: String,
    /// When the reviewer's terminal was made: which terminal at that address it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer_created_ms: Option<u64>,
    /// The Claude account both run on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Where the reviewer works: its own checkout of the PR's head.
    pub folder: String,
    /// The repo that checkout is a worktree of ("": a plain folder).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub checkout_of: String,
    pub status: Status,
    /// Reports that found critical issues.
    pub rounds: u32,
    /// Critical issues in the last report.
    pub critical: u32,
    /// The last word on it: a report's line, the owner's, the agreement's, why it ended.
    pub line: String,
    /// The owner's last word (`tower review fixed`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fixed: String,
    /// The decision raised when it got stuck.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The decision raised when nobody had touched what its reviewer found
    /// for a day (`UNTOUCHED_MS`), until somebody does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untouched: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<u64>,
    /// Its reviewer waits to open, and why: its bug space's room or memory
    /// (`findings::hold_for_space`). "" when it doesn't. Kept under review
    /// meanwhile, never ended for not having opened.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub waits: String,
    /// Its reviewer stopped without a word and another took over: once, then it is the user's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
    pub steps: Vec<Step>,
}

impl Review {
    /// What the PR's chip and merge card know of it.
    pub fn brief(&self) -> Brief {
        let mut b = Brief {
            status: self.status.word().into(),
            rounds: self.rounds,
            critical: self.critical,
            reviewer: self.reviewer.clone(),
            reviewer_name: self.reviewer_name.clone(),
            line: String::new(),
            sha: if self.status == Status::Agreed { self.agreed_on().to_string() } else { String::new() },
            base: self.base.clone(),
            why: if self.status == Status::Ended { self.line.clone() } else { String::new() },
        };
        if self.status == Status::Agreed && !self.unread.is_empty() {
            (b.status, b.sha, b.why) = (Status::Ended.word().into(), String::new(), self.unread.clone());
        }
        b.line = match self.waiting() {
            true => format!("Review waits to open: {}", self.waits),
            false => chip_line(&b),
        };
        b
    }

    /// No reviewer is on it: the next one opens in its place.
    fn nobody(&mut self) {
        (self.reviewer, self.reviewer_name, self.reviewer_created_ms) = (String::new(), String::new(), None);
        (self.folder, self.checkout_of) = (String::new(), String::new());
    }

    /// Its reviewer waits for room to open (`waits`).
    pub fn waiting(&self) -> bool {
        self.status == Status::Reviewing && self.reviewer.is_empty() && !self.waits.is_empty()
    }

    /// As `tower review --json`, the state and the phone carry it.
    pub fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["chip"] = json!(self.brief().line);
        v
    }

    fn step(&mut self, what: &str, by: &str, critical: Option<u32>, text: &str, now: u64) {
        self.updated_ms = now;
        self.steps.push(Step { at_ms: now, what: what.into(), by: by.into(), critical, text: text.into() });
        if self.steps.len() > 40 {
            self.steps.remove(1);
        }
    }

    /// The commit its agreement is on (one agreed before the tower kept
    /// that: the head it began at).
    pub fn agreed_on(&self) -> &str {
        if self.agreed_sha.is_empty() { &self.head_sha } else { &self.agreed_sha }
    }

    /// Agreed, and its PR has commits pushed since (`head`, as GitHub has it now).
    pub fn moved_past(&self, head: &str) -> bool {
        self.status == Status::Agreed && !head.is_empty() && !self.agreed_on().is_empty() && self.agreed_on() != head
    }

    /// Its reviewer found something a day ago, and since then came no
    /// commit, no word of the PR's session and no other report: with the
    /// session stopped, nobody would hear of it. Once for each stand-still.
    pub fn left_alone(&self, now: u64) -> bool {
        self.status == Status::Changes && self.untouched.is_none() && now.saturating_sub(self.updated_ms) >= UNTOUCHED_MS
    }

    /// `PR #12 (o/app)`.
    pub fn short(&self) -> String {
        format!("PR #{} ({})", self.number, self.repo)
    }
}

/// What a reviewer found and nobody touches for this long comes to the user.
pub const UNTOUCHED_MS: u64 = 24 * 60 * 60_000;
/// That step of a review.
const UNTOUCHED: &str = "untouched";

/// Two commits the same: equal, or one the other's short form (7 or more).
pub fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    !a.is_empty() && (a == b || (short.len() >= 7 && long.starts_with(short)))
}

fn short_sha(s: &str) -> String {
    s.chars().take(7).collect()
}

/// A PR's review in a few words, kept with the PR (`prs.json`): its chip,
/// the merge card and the phone read it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Brief {
    /// `reviewing`, `changes`, `agreed`, `stuck`, `ended`.
    pub status: String,
    pub rounds: u32,
    pub critical: u32,
    pub reviewer: String,
    pub reviewer_name: String,
    /// What the chip says (`chip_line`).
    pub line: String,
    /// The head commit an agreement is on ("": not agreed).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha: String,
    /// The branch it was reviewed for ("": not known).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base: String,
    /// Why it ended without agreement ("": it didn't).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Brief {
    /// An agreement that holds for the PR at `head`: none was pushed past
    /// the commit it is on. Any other review: false.
    pub fn agreed_at(&self, head: &str) -> bool {
        self.status == "agreed" && (self.sha.is_empty() || head.is_empty() || self.sha == head)
    }

    /// Agreed on an older commit than `head`: what was pushed since isn't reviewed.
    pub fn outdated(&self, head: &str) -> bool {
        self.status == "agreed" && !self.agreed_at(head)
    }
}

/// What the PR's chip says of its review: "Reviewing…", "Review: 2
/// critical, round 2", "Review: agreed", "Review: stuck after 3 rounds",
/// "Review: ended without agreement".
pub fn chip_line(b: &Brief) -> String {
    match Status::parse(&b.status) {
        Status::Reviewing if b.rounds == 0 => "Reviewing…".into(),
        Status::Reviewing => format!("Reviewing the fixes… (after round {})", b.rounds),
        Status::Changes => format!("Review: {} critical, round {}", b.critical, b.rounds),
        Status::Agreed if b.sha.is_empty() => "Review: agreed".into(),
        // The commit the tower has it agreed on, never one the reviewer's own words name.
        Status::Agreed => format!("Review: agreed at {}", short_sha(&b.sha)),
        Status::Stuck => format!("Review: stuck after {} rounds, yours to decide", b.rounds),
        Status::Ended if b.critical > 0 => format!("Review: ended, {} critical left", b.critical),
        Status::Ended => "Review: ended without agreement".into(),
    }
}

/// Its chip's review line for the PR at `head`, and whether it is good
/// news: "agreed" only when the agreement is on that head. One on an older
/// commit says what isn't reviewed (`merge_warning_at`), never "agreed".
pub fn chip_at(b: &Brief, head: &str) -> (String, bool) {
    if b.outdated(head) {
        return (merge_warning_at(b, head).unwrap_or_default(), false);
    }
    let line = if b.line.is_empty() { chip_line(b) } else { b.line.clone() };
    (line, b.status == "agreed")
}

/// `merge_warning`, for the PR at `head`: an agreement on an older commit
/// doesn't count (its review begins again).
pub fn merge_warning_at(b: &Brief, head: &str) -> Option<String> {
    if b.outdated(head) {
        let short = |s: &str| s.chars().take(7).collect::<String>();
        return Some(format!("The review agreed on {}; the commits pushed since ({} now) aren't reviewed yet.", short(&b.sha), short(head)));
    }
    merge_warning(b)
}

/// What the merge card (and a phone's confirm) says when the review isn't
/// agreed: the user may merge all the same, and knows it plainly.
pub fn merge_warning(b: &Brief) -> Option<String> {
    let s = match Status::parse(&b.status) {
        Status::Agreed => return None,
        Status::Reviewing if b.rounds == 0 => "The review isn't done: its reviewer is still reading it.".to_string(),
        Status::Reviewing => format!("The review isn't agreed: the reviewer checks the fixes (after round {}).", b.rounds),
        Status::Changes => format!("The review isn't agreed: {} critical issue{} open, round {}.", b.critical, if b.critical == 1 { "" } else { "s" }, b.rounds),
        Status::Stuck => format!("The review isn't agreed: the reviewer and the owner disagree after {} rounds.", b.rounds),
        Status::Ended if b.why.is_empty() => "Its review ended without agreement.".to_string(),
        Status::Ended => format!("Its review ended without agreement: {}.", b.why.trim_end_matches('.')),
    };
    Some(s)
}

// ---- who reviews, and where ----

/// The reviewer's name: `<space>-review-<repo>-<n>` in Herdr's name
/// alphabet, cut as session names are (the space's part gives way first),
/// never `tower-…` (that is a brain's), unique among `taken`.
pub fn reviewer_name(space: &str, repo: &str, number: u64, taken: &[String]) -> String {
    let repo = crate::worktrees::slug(repo.rsplit('/').next().unwrap_or(repo));
    let mut tail = format!("review-{repo}-{number}");
    if tail.len() > NAME_CHARS {
        let keep = NAME_CHARS - format!("-{number}").len();
        let cut: String = format!("review-{repo}").chars().take(keep).collect();
        tail = format!("{}-{number}", cut.trim_end_matches('-'));
    }
    let space = crate::worktrees::slug(space);
    let room = NAME_CHARS.saturating_sub(tail.len() + 1);
    let head: String = space.chars().take(room).collect();
    let head = head.trim_end_matches('-');
    let base = [format!("{head}-{tail}"), format!("{tail}-{head}")]
        .into_iter()
        .filter(|n| !head.is_empty() || !n.starts_with('-'))
        .map(|n| n.chars().take(NAME_CHARS).collect::<String>().trim_matches('-').to_string())
        .find(|n| !crate::brain::is_brain_name(n) && !n.is_empty())
        .unwrap_or_else(|| tail.clone());
    crate::launch::unique(&base, taken)
}

/// Where a reviewer's checkout of a PR's head goes, beside the space's own
/// worktrees: `<repo>/../.tower-worktrees/<space>/review-<repo>-<n>` (the
/// space's folder as `worktrees::folder` has it: short for a long name).
pub fn checkout_place(repo_dir: &Path, space: &str, number: u64) -> PathBuf {
    let name = repo_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
    repo_dir.parent().unwrap_or(repo_dir).join(crate::worktrees::DIR).join(crate::worktrees::folder(space)).join(format!("review-{}-{number}", crate::worktrees::slug(&name)))
}

/// What the reviewer may and may not do in its checkout, as Claude Code
/// reads it there (`.claude/settings.local.json`): read and comment, never
/// push, merge, commit or edit.
pub fn reviewer_settings() -> Value {
    json!({
        "permissions": {
            "allow": [
                "Bash(gh pr view:*)", "Bash(gh pr diff:*)", "Bash(gh pr checkout:*)", "Bash(gh pr review:*)", "Bash(gh pr comment:*)",
                "Bash(gh api:*)", "Bash(git diff:*)", "Bash(git log:*)", "Bash(git show:*)", "Bash(git status:*)", "Bash(git fetch:*)",
                "Bash(tower review:*)", "Bash(tower queue:*)", "Bash(tower impact:*)", "Bash(hc read:*)",
                // Whether it breaks what depends on it: searching, type-checking, the dependents' tests.
                "Bash(git grep:*)", "Bash(rg:*)", "Bash(npx tsc:*)", "Bash(npm test:*)", "Bash(npm run test:*)", "Bash(npm run typecheck:*)", "Bash(npm run build:*)",
                "Bash(pnpm test:*)", "Bash(yarn test:*)", "Bash(cargo check:*)", "Bash(cargo test:*)", "Bash(go build:*)", "Bash(go test:*)", "Bash(go vet:*)", "Bash(pytest:*)",
                "Bash(./gradlew test:*)", "Bash(./gradlew compileDebugKotlin:*)"
            ],
            "deny": [
                "Bash(git push:*)", "Bash(git commit:*)", "Bash(git merge:*)", "Bash(git rebase:*)", "Bash(git reset:*)",
                "Bash(gh pr merge:*)", "Bash(gh pr close:*)", "Bash(gh pr edit:*)", "Bash(gh pr ready:*)",
                // Its dependencies are the tower's link: an rm asks the user, and its verdict waits with it.
                "Bash(rm:*)", "Bash(unlink:*)",
                "Edit", "Write", "NotebookEdit"
            ]
        }
    })
}

/// What a reviewer is told of the dependencies in its checkout (`deps`),
/// and what it may do with them: nothing.
fn deps_line(deps: &Deps) -> String {
    let differ = |d: &[String]| if d.is_empty() { String::new() } else { format!(" ({})", d.join("; ")) };
    let said = match deps {
        Deps::None => String::new(),
        Deps::Linked => "The tower linked the repo's installed dependencies (node_modules) into your checkout, and they are the versions its lockfile asks for: run the tests with them as they are. ".into(),
        Deps::Unchecked => "The tower linked the repo's installed dependencies (node_modules) into your checkout; whether they are the versions its lockfile asks for, it can't tell. ".into(),
        Deps::Installed { differ: d } if d.is_empty() => "Your checkout has dependencies of its own (node_modules), installed by the tower from its lockfile: run the tests with them as they are. ".into(),
        Deps::Installed { differ: d } => format!(
            "The repo's installed dependencies aren't the versions the PR's lockfile asks for{}, so the tower installed your checkout's own from it (npm ci, node_modules): run the tests with them as they are. ",
            differ(d)
        ),
        Deps::Failed { differ: d, why } => format!(
            "The repo's installed dependencies aren't the versions the PR's lockfile asks for{}, and the tower couldn't install your checkout's own ({why}): it has none, so the tests can't run here; say so in your report, and judge the PR by reading it. ",
            differ(d)
        ),
    };
    let after = match deps {
        Deps::Linked | Deps::Unchecked | Deps::Installed { .. } => " After a gh pr checkout to a newer head they may not be what its lockfile asks for any more. A failure from a module or a lint rule that isn't found, in files the PR doesn't touch, is the dependencies', not the PR's: not critical.",
        Deps::None | Deps::Failed { .. } => "",
    };
    format!("{said}Never link, copy, install or remove dependencies yourself, and never put rm in a command (rm is refused here): the tower takes them away with the checkout.{after}")
}

/// The reviewer's first task: who it is, where, and the review, critical
/// issues only. `checkout`: how its checkout of the PR got its dependencies
/// (None: it has no checkout, only a folder of its own).
pub fn instructions(r: &Review, goal: &str, done_when: &str, checkout: Option<&Deps>) -> String {
    let (n, repo, key) = (r.number, r.repo.as_str(), r.key.as_str());
    let title = if r.title.trim().is_empty() { String::new() } else { format!(" \"{}\"", r.title.trim()) };
    let branches = match (r.head.as_str(), r.base.as_str()) {
        ("", "") => String::new(),
        (h, b) => format!(", {} into {}", if h.is_empty() { "?" } else { h }, if b.is_empty() { "?" } else { b }),
    };
    let goal = match (goal.trim(), done_when.trim()) {
        ("", _) => String::new(),
        (g, "") => format!(" The space's goal: \"{g}\"."),
        (g, d) => format!(" The space's goal: \"{g}\". It is done when: {}.", d.trim_end_matches('.')),
    };
    let place = if let Some(deps) = checkout {
        format!(
            "You work in a checkout of the PR's head at {}, detached: it is no branch of anyone's. To see the PR as it is now: gh pr checkout {n} --repo {repo} --detach (or gh pr diff {n} --repo {repo}). {}",
            r.folder,
            deps_line(deps)
        )
    } else {
        format!("You work in {}, a folder of your own: read the PR with gh pr diff {n} --repo {repo} and gh pr view {n} --repo {repo}.", r.folder)
    };
    let sha = if r.head_sha.is_empty() { "<the head commit>".to_string() } else { r.head_sha.clone() };
    let again = if r.again_from.is_empty() {
        String::new()
    } else {
        format!(
            "An earlier review agreed on it at {old}; commits were pushed since, so it is reviewed again. Review the PR as it is now, whole, and above all what changed since: check it out as it is now (gh pr checkout {n} --repo {repo} --detach), then git diff {old}..HEAD ({now} as this begins; the PR may move on while you review, and the diff then reaches its new head too; gh pr diff {n} --repo {repo} shows all of it).\n\n",
            old = r.again_from,
            now = if r.head_sha.is_empty() { "HEAD" } else { &r.head_sha },
        )
    };
    let took_over = if r.replaced {
        let found = r.steps.iter().rev().find(|s| s.what == "report").map(|s| format!(" It had reported: \"{}\"{}.", s.text, if r.fixed.is_empty() { String::new() } else { format!("; the owner since: \"{}\"", r.fixed) })).unwrap_or_default();
        format!("You take over: its first reviewer stopped without a word.{found} Whatever you find, end with a report or an agreement (below): the PR waits for it.\n\n")
    } else {
        String::new()
    };
    format!(
        "[tower] You are the reviewer of PR #{n} in {repo}{title}{branches}: {url}. The session that opened it is its owner: {owner} ({addr}), in the space \"{space}\".{goal}\n\n\
{took_over}{again}{place}\n\n\
Review it for CRITICAL issues only:\n\
- wrong behaviour against the ticket or the space's goal;\n\
- a crash;\n\
- security;\n\
- data loss or corruption;\n\
- a build or test failure the PR introduces;\n\
- a breaking change: something outside this PR uses what it removes, renames or changes (a function's callers, an API route, a request or response field, a DB column, an event, a config key, a shared type), in this repo or another (the dashboard that calls this API, the SDK, the mobile app), and no longer works.\n\
Nothing else: no style, naming, nits or suggestions. What isn't critical, leave out.\n\n\
Does it break other people's code? The tower searched every repo under ~/Work for what uses what this PR changes: tower impact {key} lists them (repo, file, the function each is in). For each, check it still works: type-check or compile it, run its tests against this change where you can, and search the other repos for what the tower missed (git grep). A break is a critical issue: post it as the others, naming what breaks and who uses it, and report it: tower impact {key} breaks \"<what breaks, and who uses it: repo, file, function>\". Nothing breaks: tower impact {key} clean \"<what you compiled, type-checked or ran>\".\n\n\
1. Post each critical issue as a review comment on the PR, inline where you can, opening with \"Critical:\": gh api repos/{repo}/pulls/{n}/comments -f body='Critical: …' -f commit_id=<the commit you reviewed: git rev-parse HEAD in your checkout, {sha} as this begins> -f path=<file> -F line=<line> -f side=RIGHT (one that has no line: gh pr comment {n} --repo {repo} --body 'Critical: …').\n\
2. Message the owner yourself, with the list and the links, and name the PR's branch ({branch}): tower queue {addr} \"<the branch, and the critical issues, each with its link>\". The tower doesn't pass your messages on: you two talk directly.\n\
3. Report to the tower: tower review report {key} --critical <n> \"<one line>\".\n\n\
None critical: approve it at once (gh pr review {n} --repo {repo} --approve --body \"<a short note, naming the commit you reviewed as your checkout has it: git rev-parse --short HEAD; never a commit from this message, which the PR may have moved past>\"), tell the owner in a line (tower queue {addr} \"…\"), then tower review agree {key} \"<one line>\".\n\
When the owner says it's fixed: check again (gh pr checkout {n} --repo {repo} --detach first), then agree (approve as above, then tower review agree {key}), or post what is still critical, tell the owner, and report again. After {ROUNDS} rounds without agreement the tower puts it to the user, and their word comes to both of you.\n\
If GitHub refuses the approval (a PR of your own account can't be approved), post it as a comment instead (gh pr review {n} --repo {repo} --comment --body \"Approved: …\") and agree all the same.\n\
Never merge, close or push; never edit, commit or change the owner's code or branch: what needs changing, the owner changes. Don't ask the user anything: what you two can't agree on, the tower puts to them. Once you have agreed, your session ends.",
        url = r.url,
        owner = if r.owner_name.is_empty() { "its session".to_string() } else { r.owner_name.clone() },
        addr = r.owner,
        space = r.space,
        branch = crate::fixes::On::from(r).branch(),
    )
}

/// What the reviewer of a PR into dev that the tower merges itself is told
/// on top (`crate::into_dev`): what it rules on, and the checks left for dev.
pub fn into_dev_lines(pr: &crate::prs::Pr) -> String {
    let key = pr.key();
    let mut s = format!(
        "\n\nThis PR goes into {}, and the tower merges it itself once you agree and its CI passes: nobody looks at it after you.",
        pr.base
    );
    let due = crate::into_dev::rule_lines(pr, "tower");
    if !due.is_empty() {
        s += &format!(" {}", due.replacen("The tower merges this PR into dev itself once you agree, unless it does something that stays the user's. It", "Unless it does something that stays the user's: the tower", 1).trim_end());
    }
    s += &format!("\n{}", crate::into_dev::add_line(pr, "tower"));
    s += &format!(
        "\nJust before you agree, look at tower review show {key}: `to_rule` is what you still have to rule on (agreeing is refused until you have), and `on_dev` the checks its session left for dev, after the merge. One of those that can run before the merge: tower review holds {key} <check> \"<how it can run now>\" (it then holds the merge until it passed)."
    );
    s
}

/// A review's line once its PR was pushed to under review: the head it is
/// reviewed at now (`head`), and the one it was at (`was`).
fn pushed_line(was: &str, head: &str) -> String {
    if was.is_empty() {
        format!("reviewed at {}", short_sha(head))
    } else {
        format!("pushed to during the review: reviewed again at {}, not {}", short_sha(head), short_sha(was))
    }
}

/// What a reviewer's push note stands for in the send queue: one per PR,
/// the newest taking the place of one still waiting.
pub const PUSH_KEY: &str = "review-push:";

/// `PUSH_KEY` for the PR `key`.
pub fn push_key(key: &str) -> String {
    format!("{PUSH_KEY}{key}")
}

/// The tower's note to a reviewer whose PR was pushed to while it
/// reviews: the head it is to review now (its checkout is at `was`).
pub fn pushed_note(r: &Review, was: &str) -> String {
    format!(
        "[tower] PR #{n} ({repo}) was pushed to while you review it: its head is now {now}, not {was} (new commits, or a rebase or force-push; {was} may be on no branch now). Review the PR as it is at {now}: gh pr checkout {n} --repo {repo} --detach first, then git diff {was}..{now} for what came since. An agreement counts only on the PR's head: tower review agree is refused while your checkout is at another commit.",
        n = r.number,
        repo = r.repo,
        now = short_sha(&r.head_sha),
        was = short_sha(was),
    )
}

/// The tower's one note to the owner after a round that found critical
/// issues: who the reviewer is and what to do. Nothing of the comments
/// themselves: the reviewer sent those to the owner directly.
pub fn owner_note(r: &Review) -> String {
    let who = if r.reviewer_name.is_empty() { r.reviewer.clone() } else { format!("{} {}", r.reviewer_name, r.reviewer) };
    format!(
        "[tower] The reviewer ({who}) left {n} critical comment{s} on PR #{num} ({repo}, branch {branch}). On the PR's branch, fix {them}, push, answer each thread, then tell the reviewer (tower queue {addr} \"…\"). If you like, tell the tower too: tower review fixed {key} \"<one line>\".\n\n{place}",
        n = r.critical,
        s = if r.critical == 1 { "" } else { "s" },
        them = if r.critical == 1 { "it" } else { "them" },
        num = r.number,
        repo = r.repo,
        branch = crate::fixes::On::from(r).branch(),
        place = crate::fixes::on_its_branch(&[r.into()], false),
        addr = r.reviewer,
        key = r.key,
    )
}

/// The decision about a finding nobody touched for a day (`Review::left_alone`):
/// its answers go to the PR's session.
pub fn untouched_decision(r: &Review) -> (String, String, Vec<crate::decisions::Opt>) {
    let on = r.line.trim().trim_end_matches('.');
    let on = if on.is_empty() { format!("{} critical issue{}", r.critical, if r.critical == 1 { "" } else { "s" }) } else { crate::agenda::clip(on, 160) };
    let name = |n: &str, a: &str| if n.is_empty() { a.to_string() } else { format!("{n} ({a})") };
    let title = format!("For a day nobody has fixed what the reviewer found in PR #{} ({}): {on}", r.number, r.repo);
    let detail = format!("{}\nIts session, {}, has stopped without a fix or a word. The reviewer is {}. The PR isn't merged meanwhile.", r.url, name(&r.owner_name, &r.owner), name(&r.reviewer_name, &r.reviewer));
    let about = format!("About the review of PR #{} ({})", r.number, r.repo);
    let opt = |label: &str, why: &str, pick: bool, text: String| crate::decisions::Opt { label: label.into(), why: why.into(), pick, text, ..Default::default() };
    let (n, repo, key) = (r.number, &r.repo, &r.key);
    let options = vec![
        opt("Have it fixed", "its session fixes it now, and its reviewer looks again", true, format!("{about}: the user wants it fixed. Fix what the reviewer found, push, and run tower review fixed {key} \"<what you changed>\".")),
        opt("Close the PR", "the change isn't wanted any more", false, format!("{about}: the user doesn't want the change any more. Close it (gh pr close {n} --repo {repo}).")),
        opt("Leave it", "it stays open and unmerged", false, format!("{about}: the user leaves it as it is for now: nothing to do.")),
    ];
    (title, detail, options)
}

/// The decision for a review stuck after `ROUNDS` rounds: its line, what
/// to read, and the three answers (each one's words go to both sessions).
pub fn stuck_decision(r: &Review) -> (String, String, Vec<crate::decisions::Opt>) {
    let on = r.line.trim().trim_end_matches('.');
    let on = if on.is_empty() { format!("{} critical issue{}", r.critical, if r.critical == 1 { "" } else { "s" }) } else { crate::agenda::clip(on, 160) };
    let title = format!("The reviewer and the owner of PR #{} ({}) don't agree on: {on}", r.number, r.repo);
    let mut detail = format!(
        "{}\nRound {}: {} critical. The reviewer is {} ({}); the owner is {} ({}).",
        r.url,
        r.rounds,
        r.critical,
        if r.reviewer_name.is_empty() { "its session" } else { &r.reviewer_name },
        r.reviewer,
        if r.owner_name.is_empty() { "its session" } else { &r.owner_name },
        r.owner
    );
    if !r.fixed.is_empty() {
        detail += &format!(" The owner said: {}", r.fixed);
    }
    let about = format!("About the review of PR #{} ({})", r.number, r.repo);
    let opt = |label: &str, why: &str, text: String| crate::decisions::Opt { label: label.into(), why: why.into(), text, ..Default::default() };
    let options = vec![
        opt(
            "Side with the owner",
            "the change stands as it is",
            format!(
                "{about}: the user sides with the owner, and the change stands as it is. Reviewer: approve it (gh pr review {n} --repo {repo} --approve, or --comment if GitHub refuses) and run tower review agree {key}.",
                n = r.number,
                repo = r.repo,
                key = r.key
            ),
        ),
        opt(
            "Side with the reviewer",
            "the owner fixes what is still critical",
            format!(
                "{about}: the user sides with the reviewer.\n\nReviewer: once it is fixed, check it again, then agree (tower review agree {key}).\n\nOwner: on the PR's branch, fix what the reviewer still calls critical, push, answer the threads and tell the reviewer. {place}",
                place = crate::fixes::on_its_branch(&[r.into()], false),
                key = r.key
            ),
        ),
        opt("I'll look", "you read the PR yourself", format!("{about}: the user will look at it themselves. Owner and reviewer: leave it as it is until they say more.")),
    ];
    (title, detail, options)
}

// ---- the store ----

/// What a report changed, for the daemon to act on.
#[derive(Debug, Clone, PartialEq)]
pub struct Reported {
    pub review: Review,
    /// The owner gets the tower's note (a round with critical issues while no decision about it is open).
    pub note_owner: bool,
    /// It got stuck now: the user is asked, once.
    pub raise: bool,
}

/// Every review the tower keeps: `reviews.json` in the state folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub reviews: Vec<Review>,
}

pub fn path() -> PathBuf {
    crate::config::state_dir().join("reviews.json")
}

/// Where a reviewer without a checkout of its PR gets a folder of its own
/// (`<here>/<its name>`): only the tower makes folders here.
pub fn folders_dir() -> PathBuf {
    crate::config::state_dir().join("reviews")
}

/// A PR as `tower review` is given it: its key (`owner/name#12`), its link,
/// or its number (`#12`, `12`).
pub fn pr_of(text: &str) -> Option<(Option<String>, u64)> {
    let t = text.trim();
    if let Some((repo, n)) = crate::prs::links(t).into_iter().next() {
        return Some((Some(repo), n));
    }
    if let Some((repo, n)) = t.rsplit_once('#')
        && let Ok(n) = n.trim().parse::<u64>()
    {
        let repo = repo.trim();
        return Some(((!repo.is_empty()).then(|| repo.to_string()), n));
    }
    t.parse::<u64>().ok().map(|n| (None, n))
}

impl Book {
    pub fn load_from(path: &Path) -> Book {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Written whole through a temporary file and a rename.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&Review> {
        self.reviews.iter().find(|r| r.key == key)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Review> {
        self.reviews.iter_mut().find(|r| r.key == key)
    }

    /// The reviews not over yet.
    pub fn active(&self) -> impl Iterator<Item = &Review> {
        self.reviews.iter().filter(|r| !r.status.over())
    }

    /// The review `text` names (`pr_of`). A bare number is the review of
    /// that number `by` reviews or owns, else the only open one with it.
    pub fn find(&self, text: &str, by: Option<&str>) -> Result<&Review> {
        let Some((repo, n)) = pr_of(text) else { bail!("give the PR: its key (owner/repo#12), its link, or #12") };
        let fits: Vec<&Review> = self.reviews.iter().filter(|r| r.number == n && repo.as_deref().is_none_or(|x| x.eq_ignore_ascii_case(&r.repo))).collect();
        if fits.is_empty() {
            bail!("no review of {} (tower review lists them)", text.trim());
        }
        // The caller's own (it reviews or owns it), else the only one not over, else the newest.
        if let Some(r) = fits.iter().find(|r| by.is_some_and(|b| r.reviewer == b || r.owner == b)) {
            return Ok(r);
        }
        let open: Vec<&&Review> = fits.iter().filter(|r| !r.status.over()).collect();
        match open.as_slice() {
            [one] => Ok(one),
            [] => Ok(fits.iter().max_by_key(|r| r.updated_ms).copied().unwrap_or(fits[0])),
            many => bail!("several PRs #{n} are under review ({}): give its key", many.iter().map(|r| r.key.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }

    /// `address` is a reviewer's terminal: of a review not over, or of any
    /// review when it is the same terminal (`created_ms`).
    pub fn is_reviewer(&self, address: &str, created_ms: Option<u64>) -> bool {
        !address.is_empty()
            && self.reviews.iter().any(|r| {
                r.reviewer == address && (!r.status.over() || created_ms.is_some_and(|c| r.reviewer_created_ms == Some(c)))
            })
    }

    /// Whether a PR found now gets a reviewer. `review_on`: its space's
    /// switch (a closed space: off); `by_reviewer`: the session that opened
    /// it is a reviewer (by the store, or its terminal's label).
    pub fn wants_reviewer(&self, pr: &Pr, review_on: bool, by_reviewer: bool) -> Result<(), String> {
        if pr.space.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err("its session is in no space".into());
        }
        if !pr.open() {
            return Err(format!("it is {}", if pr.state.is_empty() { "not open" } else { &pr.state }));
        }
        if !review_on {
            return Err("review is off for its space".into());
        }
        if by_reviewer || self.is_reviewer(&pr.session, None) {
            return Err("a reviewer opened it".into());
        }
        if self.get(&pr.key()).is_some() {
            return Err("it has a review already".into());
        }
        Ok(())
    }

    /// The conversation of the PR's session at `from` goes on at `to`
    /// (made at `created_ms`): the reviews not over that `from` owns are
    /// `to`'s, so what the reviewer finds reaches it there. Their keys.
    pub fn carry_over(&mut self, from: &str, to: &str, created_ms: Option<u64>, now: u64) -> Vec<String> {
        let mut moved = vec![];
        for r in self.reviews.iter_mut().filter(|r| !r.status.over() && r.owner == from) {
            (r.owner, r.owner_created_ms) = (to.to_string(), created_ms);
            r.step("owner", "", None, &format!("its session went on in {to} (it was {from})"), now);
            moved.push(r.key.clone());
        }
        moved
    }

    /// A review begins for `pr` (its owner's account and terminal): kept before its reviewer opens.
    pub fn begin(&mut self, pr: &Pr, account: Option<String>, owner_created_ms: Option<u64>, now: u64) -> Review {
        let mut r = Review {
            key: pr.key(),
            repo: pr.repo.clone(),
            number: pr.number,
            url: pr.url.clone(),
            title: pr.title.clone(),
            base: pr.base.clone(),
            head: pr.head.clone(),
            head_sha: pr.head_sha.clone(),
            space: pr.space.clone().unwrap_or_default(),
            owner: pr.session.clone(),
            owner_name: pr.name.clone(),
            owner_created_ms,
            account,
            created_ms: now,
            ..Default::default()
        };
        r.step("opened", "", None, "", now);
        self.reviews.retain(|x| x.key != r.key);
        self.reviews.push(r.clone());
        r
    }

    /// Its reviewer is about to open, as `name` in `folder` (a checkout of `checkout_of`).
    pub fn placed(&mut self, key: &str, name: &str, folder: &str, checkout_of: &str) -> Option<Review> {
        let r = self.get_mut(key)?;
        (r.reviewer_name, r.folder, r.checkout_of) = (name.into(), folder.into(), checkout_of.into());
        Some(r.clone())
    }

    /// Its reviewer opened at `address`.
    /// `key`'s reviewer waits to open (`why`); "" when it no longer does.
    /// The first wait is a step of its own; the reason may change after.
    pub fn waits(&mut self, key: &str, why: &str, now: u64) -> Option<Review> {
        let r = self.get_mut(key)?;
        if r.waits.is_empty() && !why.is_empty() {
            r.step("waits", "tower", None, why, now);
        }
        r.waits = why.into();
        r.updated_ms = now;
        Some(r.clone())
    }

    pub fn started(&mut self, key: &str, address: &str, created_ms: Option<u64>, now: u64) -> Option<Review> {
        let r = self.get_mut(key)?;
        r.waits.clear();
        r.reviewer = address.into();
        r.reviewer_created_ms = created_ms;
        let line = format!("{} ({address}) reviews it", r.reviewer_name);
        r.step("started", "", None, &line, now);
        Some(r.clone())
    }

    /// `tower review report`: a round with `critical` issues (0: none found
    /// this time). `decision_open`: the decision about it waits for the user.
    pub fn report(&mut self, key: &str, critical: u32, text: &str, by: &str, decision_open: bool, now: u64) -> Result<Reported> {
        let Some(r) = self.get_mut(key) else { bail!("no review of {key}") };
        if r.status.over() {
            bail!("the review of {} is over ({}): nothing to report", r.short(), r.status.word());
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        r.critical = critical;
        r.line = text.clone();
        r.step("report", by, Some(critical), &text, now);
        let mut raise = false;
        if critical == 0 {
            // Nothing critical: it agrees next (`agree`); a stuck one is no longer stuck.
            r.status = Status::Reviewing;
        } else {
            r.rounds += 1;
            if r.rounds >= ROUNDS {
                raise = r.status != Status::Stuck && r.decision.is_none();
                r.status = Status::Stuck;
                if raise {
                    r.step("stuck", "", Some(critical), "", now);
                }
            } else {
                r.status = Status::Changes;
            }
        }
        let note_owner = critical > 0 && !raise && !decision_open;
        Ok(Reported { review: r.clone(), note_owner, raise })
    }

    /// `tower review fixed`: the owner's word that it fixed what was critical.
    pub fn fixed(&mut self, key: &str, text: &str, by: &str, now: u64) -> Result<Review> {
        let Some(r) = self.get_mut(key) else { bail!("no review of {key}") };
        if r.status.over() {
            bail!("the review of {} is over ({})", r.short(), r.status.word());
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        r.fixed = text.clone();
        if r.status == Status::Changes {
            r.status = Status::Reviewing;
        }
        r.step("fixed", by, None, &text, now);
        Ok(r.clone())
    }

    /// Both agree, at the head commit `sha` (GitHub's now; "": the one it
    /// began at), whatever the reviewer's checkout: the tests' shorthand.
    #[cfg(test)]
    pub fn agree(&mut self, key: &str, text: &str, by: &str, sha: &str, now: u64) -> Result<Review> {
        self.agree_at(key, text, by, "", sha, now)
    }

    /// `tower review agree`, of the commit the reviewer reviewed
    /// (`reviewed`: its checkout's; "": the review's head) when that is the
    /// PR's head on GitHub (`head`; "": not known). An agreement on any
    /// other commit (one since pushed past, or rebased away) doesn't count:
    /// refused, the review's head brought to GitHub's, and the reviewer told
    /// to review that.
    pub fn agree_at(&mut self, key: &str, text: &str, by: &str, reviewed: &str, head: &str, now: u64) -> Result<Review> {
        let Some(r) = self.get_mut(key) else { bail!("no review of {key}") };
        if r.status.over() {
            bail!("the review of {} is over already ({})", r.short(), r.status.word());
        }
        let (reviewed, head) = (reviewed.trim(), head.trim());
        let reviewed = if reviewed.is_empty() { r.head_sha.clone() } else { reviewed.to_string() };
        if !head.is_empty() && !reviewed.is_empty() && !same_commit(&reviewed, head) {
            let n = r.number;
            let repo = r.repo.clone();
            if !same_commit(&r.head_sha, head) {
                let was = std::mem::replace(&mut r.head_sha, head.to_string());
                r.line = pushed_line(&was, head);
            }
            bail!(
                "not agreed: you reviewed {}, but PR #{n}'s head on GitHub is now {} (commits were pushed, or the branch was rebased or force-pushed). Review the PR as it is now: gh pr checkout {n} --repo {repo} --detach, then look at what changed, and agree again (or report what is critical).",
                short_sha(&reviewed),
                short_sha(head)
            );
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        r.status = Status::Agreed;
        r.agreed_sha = if head.is_empty() { reviewed } else { head.to_string() };
        r.critical = 0;
        // The commit it is agreed on, as the tower has it: the reviewer's own words may name another.
        let at = short_sha(&r.agreed_sha);
        r.line = match (text.is_empty(), at.is_empty()) {
            (true, true) => "agreed".into(),
            (true, false) => format!("agreed at {at}"),
            (false, true) => text.clone(),
            (false, false) => format!("agreed at {at}: {text}"),
        };
        r.ended_ms = Some(now);
        r.step("agreed", by, None, &text, now);
        Ok(r.clone())
    }

    /// The PR merges into `base` on GitHub now, not into the branch its
    /// reviewer was told: what is agreed on isn't what would be merged.
    /// Refused once, the review for that branch from here on.
    pub fn agree_base(&mut self, key: &str, base: &str) -> Result<()> {
        let Some(r) = self.get_mut(key) else { bail!("no review of {key}") };
        if r.status.over() || base.is_empty() || r.base == base {
            return Ok(());
        }
        let was = std::mem::replace(&mut r.base, base.to_string());
        if was.is_empty() {
            return Ok(());
        }
        let (n, repo) = (r.number, &r.repo);
        bail!("not agreed: you reviewed PR #{n} for merging into {was}, and on GitHub it merges into {base} now. Look at what it changes there (gh pr diff {n} --repo {repo}), then agree again (or report what is critical).")
    }

    /// Commits were pushed to a PR still under review (`pr`, at its new
    /// head: a fix, or a rebase or force-push that left the commit it began
    /// at on no branch): the review follows it to that head. None when it
    /// isn't under review, or its head didn't move. The head it was at, and
    /// what it is now.
    pub fn follow(&mut self, pr: &Pr, now: u64) -> Option<(String, Review)> {
        let r = self.get_mut(&pr.key())?;
        if r.status.over() || pr.head_sha.is_empty() || same_commit(&r.head_sha, &pr.head_sha) {
            return None;
        }
        let was = std::mem::replace(&mut r.head_sha, pr.head_sha.clone());
        let line = if was.is_empty() { format!("its head is {}", short_sha(&pr.head_sha)) } else { format!("pushed to during the review: {} is now {}", short_sha(&was), short_sha(&pr.head_sha)) };
        r.step("pushed", "", None, &line, now);
        // What `tower review` and its chip say: the head it is reviewed at now, never the one before.
        r.line = pushed_line(&was, &pr.head_sha);
        Some((was, r.clone()))
    }

    /// Commits were pushed to an agreed PR (`pr`, at its new head): its
    /// review begins again, for a new reviewer, and the old agreement no
    /// longer counts. None when it isn't agreed, or nothing moved. What it
    /// was before (its reviewer and checkout, to take away) and what it is now.
    pub fn reopen(&mut self, pr: &Pr, now: u64) -> Option<(Review, Review)> {
        let r = self.get_mut(&pr.key())?;
        if !r.moved_past(&pr.head_sha) {
            return None;
        }
        let was = r.clone();
        let short = |s: &str| s.chars().take(7).collect::<String>();
        let line = format!("new commits since the agreement on {}: reviewed again at {}", short(was.agreed_on()), short(&pr.head_sha));
        r.again_from = was.agreed_on().to_string();
        r.unread = String::new();
        r.head_sha = pr.head_sha.clone();
        if !pr.base.is_empty() {
            r.base = pr.base.clone();
        }
        r.agreed_sha = String::new();
        r.status = Status::Reviewing;
        (r.rounds, r.critical) = (0, 0);
        r.line = line.clone();
        r.fixed = String::new();
        r.decision = None;
        r.ended_ms = None;
        r.replaced = false;
        r.nobody();
        if !pr.title.is_empty() {
            r.title = pr.title.clone();
        }
        r.step("reopened", "", None, &line, now);
        Some((was, r.clone()))
    }

    /// The reviewer at `reviewer` stopped without a word: another takes its
    /// place, once. What it was, and what it is now; None when it had one
    /// replaced already, or that reviewer isn't on it any more.
    pub fn replace(&mut self, key: &str, reviewer: &str, line: &str, now: u64) -> Option<(Review, Review)> {
        let r = self.get_mut(key)?;
        if r.replaced || r.status != Status::Reviewing || r.reviewer != reviewer {
            return None;
        }
        let was = r.clone();
        r.replaced = true;
        r.nobody();
        r.step("replaced", "tower", None, line, now);
        Some((was, r.clone()))
    }

    /// It is over without agreement (`why`). None when it was over already.
    pub fn end(&mut self, key: &str, why: &str, now: u64) -> Option<Review> {
        let r = self.get_mut(key)?;
        if r.status.over() {
            return None;
        }
        r.status = Status::Ended;
        r.line = why.to_string();
        r.ended_ms = Some(now);
        r.step("ended", "", None, why, now);
        Some(r.clone())
    }

    /// Agreed, then pushed to, and nobody is asked again (`why`): the PR
    /// shows it as ended, and it is kept, for its space may review again.
    pub fn unread(&mut self, key: &str, why: &str) -> Option<Review> {
        let r = self.get_mut(key).filter(|r| r.status == Status::Agreed && r.unread != why)?;
        r.unread = why.to_string();
        Some(r.clone())
    }

    /// The decision raised about it.
    pub fn decided(&mut self, key: &str, id: &str) {
        if let Some(r) = self.get_mut(key) {
            r.decision = Some(id.to_string());
        }
    }

    /// The decision raised because nobody touched what its reviewer found ("": none could be).
    pub fn left(&mut self, key: &str, id: &str, now: u64) {
        if let Some(r) = self.get_mut(key) {
            r.step(UNTOUCHED, "", None, "nobody touched what its reviewer found for a day: the user was asked", now);
            r.untouched = Some(id.to_string());
        }
    }

    /// Somebody did since (a commit, a word, a report), or its review is
    /// over: that decision, not needed any more.
    pub fn touched(&mut self, key: &str) -> Option<String> {
        let r = self.get_mut(key)?;
        if r.status == Status::Changes && r.steps.last().is_some_and(|s| s.what == UNTOUCHED || s.what == "owner") {
            return None;
        }
        r.untouched.take()
    }

    /// The newest `KEEP_OVER` that are over, every one that isn't, and every
    /// one agreed whose PR is still open (`open`, by its key): a push to it
    /// reopens it, so the agreement and the commit it is on are kept.
    pub fn prune(&mut self, open: &dyn Fn(&str) -> bool) {
        let droppable = |r: &Review| r.status.over() && !(r.status == Status::Agreed && open(&r.key));
        let over = self.reviews.iter().filter(|r| droppable(r)).count();
        if over <= KEEP_OVER {
            return;
        }
        let mut ends: Vec<u64> = self.reviews.iter().filter(|r| droppable(r)).map(|r| r.ended_ms.unwrap_or(r.updated_ms)).collect();
        ends.sort_unstable();
        let cut = ends[over - KEEP_OVER];
        let mut dropped = 0;
        self.reviews.retain(|r| {
            let old = droppable(r) && r.ended_ms.unwrap_or(r.updated_ms) < cut && dropped < over - KEEP_OVER;
            dropped += usize::from(old);
            !old
        });
    }

    /// What the state carries: every review not over, and those over in the last day.
    pub fn views(&self, now: u64) -> Vec<Value> {
        let day = 24 * 3_600_000;
        let mut list: Vec<&Review> = self.reviews.iter().filter(|r| !r.status.over() || now.saturating_sub(r.ended_ms.unwrap_or(r.updated_ms)) < day).collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.updated_ms));
        list.iter().map(|r| r.view()).collect()
    }
}

/// A review in a line, for `tower review`.
pub fn row(r: &Review) -> String {
    let who = if r.reviewer.is_empty() { "no reviewer yet".to_string() } else { format!("{} ({})", r.reviewer_name, r.reviewer) };
    let line = if r.line.is_empty() { String::new() } else { format!(": {}", r.line) };
    format!("{:<22} {:<16} {} · by {} · {who}{line}", r.key, r.space, r.brief().line, if r.owner_name.is_empty() { &r.owner } else { &r.owner_name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(n: u64, session: &str, space: Option<&str>) -> Pr {
        Pr {
            repo: "acme/shop".into(),
            number: n,
            url: format!("https://github.com/acme/shop/pull/{n}"),
            title: "Cart totals".into(),
            base: "dev".into(),
            head: "fix-login/shop".into(),
            head_sha: "abc123".into(),
            state: "open".into(),
            session: session.into(),
            name: "shop".into(),
            space: space.map(String::from),
            ..Default::default()
        }
    }

    fn begun(b: &mut Book, n: u64) -> String {
        let r = b.begin(&pr(n, "t3", Some("fix-login")), Some("orca".into()), None, 10);
        b.placed(&r.key, "fix-login-review-shop-12", "/w/.tower-worktrees/fix-login/review-shop-12", "/w/shop");
        b.started(&r.key, "t9", Some(500), 20);
        r.key
    }

    #[test]
    fn a_review_follows_its_prs_head_and_agrees_only_on_it() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let at = |sha: &str| Pr { head_sha: sha.into(), ..pr(12, "t3", Some("fix-login")) };
        // The same head (or its short form), or none known: nothing to follow.
        assert!(b.follow(&at("abc123"), 30).is_none() && b.follow(&at(""), 30).is_none());
        // Rebased and force-pushed under review: the review is at the new head, its old one kept in the step.
        let (was, r) = b.follow(&at("7ebff09ae925f6fe"), 31).unwrap();
        assert_eq!((was.as_str(), r.head_sha.as_str(), r.status), ("abc123", "7ebff09ae925f6fe", Status::Reviewing));
        assert_eq!(r.steps.last().unwrap().text, "pushed to during the review: abc123 is now 7ebff09");
        // What `tower review` shows says the new head, not the one it was reopened at.
        assert_eq!(r.line, "pushed to during the review: reviewed again at 7ebff09, not abc123");
        assert!(row(&r).ends_with(": pushed to during the review: reviewed again at 7ebff09, not abc123"), "{}", row(&r));
        assert!(b.follow(&at("7ebff09"), 32).is_none(), "its short form is the same commit");
        assert!(instructions(&r, "", "", Some(&Deps::Linked)).contains("git rev-parse HEAD in your checkout, 7ebff09ae925f6fe as this begins"), "its comments go on the commit it reviewed, the new head as it begins");
        assert!(pushed_note(&r, &was).contains("its head is now 7ebff09, not abc123"));
        // Its reviewer agrees on what it reviewed, the old head: refused, and the review's head is GitHub's.
        let err = b.agree_at(&k, "fine", "t9", "abc123", "7ebff09ae925f6fe", 33).unwrap_err().to_string();
        assert!(err.starts_with("not agreed: you reviewed abc123, but PR #12's head on GitHub is now 7ebff09"), "{err}");
        assert_eq!(b.get(&k).unwrap().status, Status::Reviewing);
        // GitHub moved on again before the tower heard: refused too, the review's head brought along.
        assert!(b.agree_at(&k, "fine", "t9", "", "0637b7a11", 34).is_err());
        assert_eq!((b.get(&k).unwrap().head_sha.as_str(), b.get(&k).unwrap().line.as_str()), ("0637b7a11", "pushed to during the review: reviewed again at 0637b7a, not 7ebff09"));
        // At the head: agreed on it.
        let r = b.agree_at(&k, "fine", "t9", "0637b7a11", "0637b7a11", 35).unwrap();
        assert_eq!((r.status, r.agreed_sha.as_str()), (Status::Agreed, "0637b7a11"));
        // Agreed or over: pushes reopen it (`reopen`), never follow it.
        assert!(b.follow(&at("fffffff1"), 36).is_none());
        assert!(same_commit("7ebff09ae925", "7ebff09") && same_commit("abc", "abc") && !same_commit("7ebff0", "7ebff09ae925") && !same_commit("", ""));
    }

    #[test]
    fn an_agreement_holds_only_for_the_commit_it_is_on() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let at = |sha: &str| Pr { head_sha: sha.into(), ..pr(12, "t3", Some("fix-login")) };
        // Not agreed: nothing reopens.
        assert!(b.reopen(&at("def456"), 30).is_none());
        b.agree(&k, "approved", "t9", "abc123", 40).unwrap();
        let brief = b.get(&k).unwrap().brief();
        assert_eq!(brief.sha, "abc123");
        assert!(brief.agreed_at("abc123") && !brief.outdated("abc123") && merge_warning_at(&brief, "abc123").is_none());
        // A push past it: outdated for the merge card and auto-merge.
        assert!(brief.outdated("def4567") && !brief.agreed_at("def4567"));
        assert_eq!(merge_warning_at(&brief, "def4567").unwrap(), "The review agreed on abc123; the commits pushed since (def4567 now) aren't reviewed yet.");
        // Its chip: agreed only at the head it agreed on.
        assert_eq!(chip_at(&brief, "abc123").1, true);
        assert_eq!(chip_at(&brief, "def4567"), ("The review agreed on abc123; the commits pushed since (def4567 now) aren't reviewed yet.".to_string(), false));
        assert!(!Pr { review: Some(brief.clone()), ..at("def4567") }.ready_for_user(), "no merge card on the old agreement");
        // Same head, or no head known: nothing moved.
        assert!(b.reopen(&at("abc123"), 50).is_none() && b.reopen(&at(""), 50).is_none());
        let (was, now) = b.reopen(&at("def4567"), 60).unwrap();
        assert_eq!((was.status, was.reviewer.as_str()), (Status::Agreed, "t9"));
        assert_eq!((now.status, now.head_sha.as_str(), now.again_from.as_str(), now.reviewer.as_str(), now.folder.as_str(), now.ended_ms), (Status::Reviewing, "def4567", "abc123", "", "", None));
        assert!(instructions(&now, "", "", Some(&Deps::Linked)).contains("An earlier review agreed on it at abc123; commits were pushed since"));
        assert!(!instructions(&was, "", "", Some(&Deps::Linked)).contains("An earlier review"));
        assert!(b.reopen(&at("def4567"), 70).is_none(), "once");
        // One agreed before the tower kept the commit: the head it began at counts.
        let mut old = Book::default();
        let k = begun(&mut old, 13);
        old.agree(&k, "", "t9", "", 40).unwrap();
        assert_eq!(old.get(&k).unwrap().brief().sha, "abc123");
        assert!(old.reopen(&Pr { head_sha: "abc123".into(), ..pr(13, "t3", Some("fix-login")) }, 50).is_none());
    }

    #[test]
    fn a_review_goes_round_by_round_and_is_stuck_after_three() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let r = b.get(&k).unwrap();
        assert_eq!((r.status, r.reviewer.as_str(), r.owner.as_str(), r.account.as_deref()), (Status::Reviewing, "t9", "t3", Some("orca")));
        assert_eq!(r.brief().line, "Reviewing…");
        // Round 1: two critical issues: the owner gets the tower's note.
        let rep = b.report(&k, 2, "a crash on empty carts; totals lose cents", "t9", false, 30).unwrap();
        assert_eq!((rep.review.status, rep.review.rounds, rep.note_owner, rep.raise), (Status::Changes, 1, true, false));
        assert_eq!(rep.review.brief().line, "Review: 2 critical, round 1");
        // The owner fixed them: the reviewer checks again.
        let f = b.fixed(&k, "fixed both, pushed", "t3", 40).unwrap();
        assert_eq!((f.status, f.fixed.as_str()), (Status::Reviewing, "fixed both, pushed"));
        assert_eq!(f.brief().line, "Reviewing the fixes… (after round 1)");
        let rep = b.report(&k, 1, "totals still lose cents", "t9", false, 50).unwrap();
        assert_eq!((rep.review.rounds, rep.note_owner, rep.raise), (2, true, false));
        // Round 3 without agreement: stuck, the user is asked once, and the owner isn't noted (the user's word comes).
        let rep = b.report(&k, 1, "totals still lose cents", "t9", false, 60).unwrap();
        assert_eq!((rep.review.status, rep.review.rounds, rep.note_owner, rep.raise), (Status::Stuck, 3, false, true));
        assert_eq!(rep.review.brief().line, "Review: stuck after 3 rounds, yours to decide");
        b.decided(&k, "d000000000001");
        // While that decision is open, another round raises nothing and notes nobody.
        let rep = b.report(&k, 1, "still", "t9", true, 70).unwrap();
        assert_eq!((rep.review.status, rep.review.rounds, rep.note_owner, rep.raise), (Status::Stuck, 4, false, false));
        // Once the user answered, a round notes the owner again; still no second decision.
        let rep = b.report(&k, 1, "still", "t9", false, 80).unwrap();
        assert_eq!((rep.note_owner, rep.raise), (true, false));
        // Agreed: over, and nothing more is reported.
        let a = b.agree(&k, "approved", "t9", "", 90).unwrap();
        assert_eq!((a.status, a.critical, a.ended_ms, a.brief().line.as_str()), (Status::Agreed, 0, Some(90), "Review: agreed at abc123"));
        assert!(b.report(&k, 1, "x", "t9", false, 100).is_err());
        assert!(b.agree(&k, "", "t9", "", 100).is_err());
        assert_eq!(b.end(&k, "the PR was merged", 100), None, "agreed stays agreed");
        let whats: Vec<&str> = b.get(&k).unwrap().steps.iter().map(|s| s.what.as_str()).collect();
        assert_eq!(whats, ["opened", "started", "report", "fixed", "report", "report", "stuck", "report", "report", "agreed"]);
    }

    #[test]
    fn none_critical_is_agreed_at_once_and_an_ended_review_says_so() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let rep = b.report(&k, 0, "nothing critical", "t9", false, 30).unwrap();
        assert_eq!((rep.review.status, rep.review.rounds, rep.note_owner, rep.raise), (Status::Reviewing, 0, false, false));
        assert_eq!(b.agree(&k, "", "t9", "", 31).unwrap().line, "agreed at abc123", "the commit it is agreed on, as the tower has it");
        // Another PR: it ends when its PR closes, with what was left.
        let k2 = begun(&mut b, 13);
        b.report(&k2, 2, "two", "t9", false, 40).unwrap();
        let e = b.end(&k2, "the PR was closed", 50).unwrap();
        assert_eq!((e.status, e.line.as_str(), e.brief().line.as_str()), (Status::Ended, "the PR was closed", "Review: ended, 2 critical left"));
        assert_eq!(b.end(&k2, "again", 60), None, "once");
        assert!(b.fixed(&k2, "x", "t3", 60).is_err());
        // The state carries both (over today), the newest first.
        let v = b.views(60);
        assert_eq!((v.len(), v[0]["key"].as_str(), v[0]["chip"].as_str()), (2, Some("acme/shop#13"), Some("Review: ended, 2 critical left")));
        assert_eq!(b.views(60 + 25 * 3_600_000).len(), 0, "a day later: only the record");
        // Kept across restarts.
        let dir = std::env::temp_dir().join(format!("tower-reviews-{}", std::process::id()));
        let path = dir.join("reviews.json");
        b.save_to(&path).unwrap();
        assert_eq!(Book::load_from(&path), b);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reviewer_opens_once_per_pr_only_where_review_is_on_and_never_for_a_reviewers_pr() {
        let mut b = Book::default();
        let p = pr(12, "t3", Some("fix-login"));
        assert_eq!(b.wants_reviewer(&p, true, false), Ok(()));
        assert_eq!(b.wants_reviewer(&p, false, false), Err("review is off for its space".into()));
        assert!(b.wants_reviewer(&pr(12, "t3", None), true, false).is_err(), "no space");
        assert!(b.wants_reviewer(&Pr { state: "merged".into(), ..p.clone() }, true, false).is_err());
        // Its terminal says it's a reviewer.
        assert_eq!(b.wants_reviewer(&p, true, true), Err("a reviewer opened it".into()));
        let k = begun(&mut b, 12);
        // Not twice for one PR, even once it's over.
        assert_eq!(b.wants_reviewer(&p, true, false), Err("it has a review already".into()));
        b.agree(&k, "", "t9", "", 30).unwrap();
        assert_eq!(b.wants_reviewer(&p, true, false), Err("it has a review already".into()));
        // A PR the reviewer (t9) itself made: none, while its review runs.
        let k2 = begun(&mut b, 13);
        assert_eq!(b.wants_reviewer(&pr(40, "t9", Some("fix-login")), true, false), Err("a reviewer opened it".into()));
        b.end(&k2, "the space closed", 40);
        // Over: the address may be another terminal's now; the same terminal still counts.
        assert!(!b.is_reviewer("t9", None) && !b.is_reviewer("t9", Some(7)) && b.is_reviewer("t9", Some(500)));
        assert_eq!(b.wants_reviewer(&pr(40, "t9", Some("fix-login")), true, false), Ok(()));
    }

    #[test]
    fn a_pr_is_named_by_its_key_its_link_or_its_number() {
        assert_eq!(pr_of("acme/shop#12"), Some((Some("acme/shop".into()), 12)));
        assert_eq!(pr_of("https://github.com/acme/shop/pull/12/files"), Some((Some("acme/shop".into()), 12)));
        assert_eq!(pr_of("#12"), Some((None, 12)));
        assert_eq!(pr_of("12"), Some((None, 12)));
        assert_eq!(pr_of("shop"), None);
        let mut b = Book::default();
        begun(&mut b, 12);
        assert_eq!(b.find("#12", None).unwrap().key, "acme/shop#12");
        assert_eq!(b.find("https://github.com/acme/shop/pull/12", Some("t9")).unwrap().key, "acme/shop#12");
        assert!(b.find("other/repo#12", None).is_err());
        assert!(b.find("#99", None).is_err());
        // Two open PRs #12: the caller's own, else its key is needed.
        let mut other = pr(12, "t4", Some("cart"));
        other.repo = "acme/api".into();
        let r = b.begin(&other, None, None, 50);
        b.placed(&r.key, "cart-review-api-12", "/x", "");
        b.started(&r.key, "t10", None, 51);
        assert_eq!(b.find("#12", Some("t10")).unwrap().key, "acme/api#12");
        assert_eq!(b.find("12", Some("t4")).unwrap().key, "acme/api#12");
        assert!(b.find("#12", None).is_err());
    }

    #[test]
    fn the_reviewer_is_named_for_its_space_repo_and_pr_and_never_like_a_tower() {
        assert_eq!(reviewer_name("fix-login", "acme/shop", 12, &[]), "fix-login-review-shop-12");
        assert_eq!(reviewer_name("B2C Support", "eyzhub/eyz-mediaroom-serverless", 1250, &[]), "b2c-support-review-eyz-mediaroom-serverless-1250");
        // Too long: the space gives way, the PR's number stays.
        let n = reviewer_name("support-translation-of-messages", "eyzhub/eyz-mediaroom-serverless", 1250, &[]);
        assert!(n.len() <= NAME_CHARS && n.ends_with("-review-eyz-mediaroom-serverless-1250"), "{n}");
        // A space called tower-…: never a brain's name.
        let n = reviewer_name("tower-pr", "acme/shop", 7, &[]);
        assert_eq!(n, "review-shop-7-tower-pr");
        assert!(!crate::brain::is_brain_name(&n));
        // Taken: numbered.
        assert_eq!(reviewer_name("fix-login", "acme/shop", 12, &["fix-login-review-shop-12".into()]), "fix-login-review-shop-12-2");
        let place = checkout_place(Path::new("/w/eyz/shop"), "Fix Login", 12);
        assert_eq!(place, PathBuf::from("/w/eyz/.tower-worktrees/fix-login/review-shop-12"));
        // Never taken for a space's own worktree of a repo by `tower dispatch`.
        assert_eq!(crate::worktrees::repo_of(&place).map(|(r, _)| r), Some(PathBuf::from("/w/eyz/review-shop-12")));
    }

    #[test]
    fn the_reviewer_looks_for_critical_issues_only_and_knows_its_commands() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let r = b.get(&k).unwrap().clone();
        let t = instructions(&r, "Fix the login redirect", "users land on their dashboard", Some(&Deps::Linked));
        for want in [
            "You are the reviewer of PR #12 in acme/shop \"Cart totals\", fix-login/shop into dev: https://github.com/acme/shop/pull/12",
            "its owner: shop (t3), in the space \"fix-login\"",
            "The space's goal: \"Fix the login redirect\". It is done when: users land on their dashboard.",
            "/w/.tower-worktrees/fix-login/review-shop-12, detached",
            "CRITICAL issues only",
            "wrong behaviour against the ticket",
            "a crash",
            "security",
            "data loss or corruption",
            "a build or test failure the PR introduces",
            "a breaking change: something outside this PR uses what it removes, renames or changes",
            "the dashboard that calls this API, the SDK, the mobile app",
            "tower impact acme/shop#12 lists them",
            "type-check or compile it, run its tests against this change",
            "tower impact acme/shop#12 breaks \"<what breaks, and who uses it: repo, file, function>\"",
            "tower impact acme/shop#12 clean \"<what you compiled, type-checked or ran>\"",
            "no style, naming, nits",
            "opening with \"Critical:\"",
            "gh api repos/acme/shop/pulls/12/comments -f body='Critical: …' -f commit_id=<the commit you reviewed: git rev-parse HEAD in your checkout, abc123 as this begins>",
            "tower queue t3 \"<the branch, and the critical issues, each with its link>\"",
            "name the PR's branch (",
            "The tower doesn't pass your messages on",
            "tower review report acme/shop#12 --critical <n> \"<one line>\"",
            "None critical: approve it at once (gh pr review 12 --repo acme/shop --approve",
            "tower review agree acme/shop#12",
            "gh pr checkout 12 --repo acme/shop --detach",
            "After 3 rounds without agreement",
            "--comment --body \"Approved: …\"",
            "Never merge, close or push; never edit, commit",
        ] {
            assert!(t.contains(want), "missing {want:?} in:\n{t}");
        }
        // No checkout: it reads the PR with gh.
        assert!(instructions(&r, "", "", None).contains("read the PR with gh pr diff 12 --repo acme/shop"));
        // It may comment, never push, merge or edit.
        let s = reviewer_settings();
        let deny: Vec<&str> = s["permissions"]["deny"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        let allow: Vec<&str> = s["permissions"]["allow"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        for a in ["Bash(tower impact:*)", "Bash(git grep:*)", "Bash(npx tsc:*)", "Bash(npm test:*)", "Bash(cargo check:*)"] {
            assert!(allow.contains(&a), "{a}: {allow:?}");
        }
        assert!(deny.contains(&"Bash(git push:*)") && deny.contains(&"Bash(gh pr merge:*)") && deny.contains(&"Edit"));
        // 13 Nov: `rm node_modules && gh pr review --approve` put five reviewers' verdicts in the user's queue.
        assert!(deny.contains(&"Bash(rm:*)"));
        assert!(t.contains("The tower linked the repo's installed dependencies (node_modules) into your checkout") && t.contains("never put rm in a command"));
    }

    /// 7 Dec: a reviewer ran lint with the repo's dependencies, linked though
    /// they were older than the PR's lockfile asked for, and it failed on
    /// lint rules that weren't found, in files the PR never touched. It is
    /// told what it has: linked and the lockfile's versions, linked and
    /// unknown, its own installed (and why), or none (and why); and that a
    /// failure of the dependencies' isn't the PR's.
    #[test]
    fn the_reviewer_is_told_whether_its_dependencies_are_what_the_prs_lockfile_asks_for() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let r = b.get(&k).unwrap().clone();
        let at = |d: Deps| instructions(&r, "", "", Some(&d));
        let linked = at(Deps::Linked);
        assert!(linked.contains("linked the repo's installed dependencies (node_modules) into your checkout, and they are the versions its lockfile asks for: run the tests with them as they are"), "{linked}");
        let unchecked = at(Deps::Unchecked);
        assert!(unchecked.contains("whether they are the versions its lockfile asks for, it can't tell") && !unchecked.contains("run the tests with them as they are"), "{unchecked}");
        let installed = at(Deps::Installed { differ: vec!["next 16.2.4, not 16.4.6".into(), "@next/eslint-plugin-next 16.2.4, not 16.4.6".into()] });
        assert!(installed.contains("aren't the versions the PR's lockfile asks for (next 16.2.4, not 16.4.6; @next/eslint-plugin-next 16.2.4, not 16.4.6), so the tower installed your checkout's own from it (npm ci"), "{installed}");
        assert!(!installed.contains("linked"), "nothing of the repo's is linked: {installed}");
        for t in [&linked, &unchecked, &installed] {
            assert!(t.contains("a lint rule that isn't found, in files the PR doesn't touch, is the dependencies', not the PR's: not critical"), "{t}");
            assert!(t.contains("After a gh pr checkout to a newer head they may not be what its lockfile asks for any more"), "{t}");
        }
        let failed = at(Deps::Failed { differ: vec!["next 16.2.4, not 16.4.6".into()], why: "npm ci exited 1: ERESOLVE".into() });
        assert!(failed.contains("couldn't install your checkout's own (npm ci exited 1: ERESOLVE): it has none, so the tests can't run here; say so in your report"), "{failed}");
        for t in [&linked, &unchecked, &installed, &failed, &at(Deps::None)] {
            assert!(t.contains("Never link, copy, install or remove dependencies yourself, and never put rm in a command"), "{t}");
        }
        assert!(!at(Deps::None).contains("node_modules"), "a repo with none hears nothing of them");
    }

    #[test]
    fn the_owners_note_says_who_and_what_to_do_and_nothing_of_the_comments() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        let rep = b.report(&k, 2, "SQL injection in the search; a crash on empty carts", "t9", false, 30).unwrap();
        let note = owner_note(&rep.review);
        let head = rep.review.head.clone();
        assert!(!head.is_empty() && note.starts_with(&format!("[tower] The reviewer (fix-login-review-shop-12 t9) left 2 critical comments on PR #12 (acme/shop, branch {head}). On the PR's branch, fix them, push, answer each thread, then tell the reviewer (tower queue t9 \"…\"). If you like, tell the tower too: tower review fixed acme/shop#12 \"<one line>\".\n\nLook first which branch you are on")), "{note}");
        assert!(!note.contains("SQL") && !note.contains("crash"), "the content is the reviewer's to send");
        let one = owner_note(&Review { critical: 1, ..rep.review.clone() });
        assert!(one.contains("left 1 critical comment on PR #12 (acme/shop, ") && one.contains(" On the PR's branch, fix it, push"), "{one}");
    }

    #[test]
    fn a_stuck_review_is_one_decision_whose_answers_reach_both() {
        let mut b = Book::default();
        let k = begun(&mut b, 12);
        for at in [30, 40, 50] {
            b.report(&k, 1, "totals still lose cents", "t9", false, at).unwrap();
        }
        b.fixed(&k, "they don't: cents are rounded on purpose", "t3", 55).unwrap();
        let (title, detail, options) = stuck_decision(b.get(&k).unwrap());
        assert_eq!(title, "The reviewer and the owner of PR #12 (acme/shop) don't agree on: totals still lose cents");
        assert!(detail.starts_with("https://github.com/acme/shop/pull/12\nRound 3: 1 critical."), "{detail}");
        assert!(detail.contains("The owner said: they don't"));
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Side with the owner", "Side with the reviewer", "I'll look"]);
        assert!(options.iter().all(|o| !o.pick && o.text.starts_with("About the review of PR #12 (acme/shop): the user")));
        assert!(options[0].text.contains("tower review agree acme/shop#12"));
    }

    #[test]
    fn the_chip_and_the_merge_card_say_where_the_review_stands() {
        let b = |status: &str, rounds: u32, critical: u32| Brief { status: status.into(), rounds, critical, ..Default::default() };
        let cases = [
            (b("reviewing", 0, 0), "Reviewing…", Some("The review isn't done: its reviewer is still reading it.")),
            (b("changes", 2, 2), "Review: 2 critical, round 2", Some("The review isn't agreed: 2 critical issues open, round 2.")),
            (b("changes", 1, 1), "Review: 1 critical, round 1", Some("The review isn't agreed: 1 critical issue open, round 1.")),
            (b("reviewing", 1, 2), "Reviewing the fixes… (after round 1)", Some("The review isn't agreed: the reviewer checks the fixes (after round 1).")),
            (b("stuck", 3, 1), "Review: stuck after 3 rounds, yours to decide", Some("The review isn't agreed: the reviewer and the owner disagree after 3 rounds.")),
            (b("agreed", 2, 0), "Review: agreed", None),
            (b("ended", 1, 0), "Review: ended without agreement", Some("Its review ended without agreement.")),
        ];
        for (brief, line, warning) in cases {
            assert_eq!(chip_line(&brief), line);
            assert_eq!(merge_warning(&brief).as_deref(), warning, "{line}");
        }
    }

    #[test]
    fn the_store_keeps_every_open_review_and_the_newest_over() {
        let mut b = Book::default();
        for n in 0..(KEEP_OVER as u64 + 5) {
            let r = b.begin(&pr(n, "t3", Some("s")), None, None, n);
            b.end(&r.key, "closed", n);
        }
        // One agreed long ago whose PR is still open: kept, for a push to it reopens it.
        let agreed = b.begin(&pr(500, "t3", Some("s")), None, None, 0);
        b.agree(&agreed.key, "", "t9", "abc123", 0).unwrap();
        let open = b.begin(&pr(999, "t3", Some("s")), None, None, 1);
        b.begin(&pr(1000, "t3", Some("s")), None, None, 2);
        b.prune(&|k| k == agreed.key);
        assert_eq!(b.reviews.iter().filter(|r| r.status.over()).count(), KEEP_OVER + 1);
        assert!(b.get(&open.key).is_some() && b.get("acme/shop#0").is_none() && b.get(&format!("acme/shop#{}", KEEP_OVER + 4)).is_some());
        assert_eq!(b.get(&agreed.key).map(|r| r.agreed_sha.as_str()), Some("abc123"));
        // Its PR closed: it goes as the others do.
        b.prune(&|_| false);
        assert!(b.get(&agreed.key).is_none());
        assert_eq!(b.reviews.iter().filter(|r| r.status.over()).count(), KEEP_OVER);
    }
}
