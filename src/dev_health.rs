//! Whether dev still works after the merges the tower made.
//!
//! More PRs go into dev without the user since December 2026, so the tower
//! looks at dev after each one it merges: the runs of the repo's workflows
//! on dev (a deploy, a check on a push) and what its host says of dev's
//! commits (a Vercel build). One that passed before and fails since a merge
//! of the tower's is that merge's break (`Seen::breaks`): the PR's session
//! is told to fix it in a new PR, or the tower opens the PR that reverts it
//! when that session is gone or opens none in a fair time (`step`). Both go
//! through the same rules as any PR. Until the failed check passes again on
//! dev, the tower merges nothing else into it (`Dev::holds`). A repair that
//! doesn't help goes to its space's tower, and after two hours the user has
//! a card.
//!
//! A check that failed before the merge too is not its doing and holds
//! nothing, and neither does one still running, one that was cancelled (a
//! newer push took its place), or a deploy GitHub shows nothing of. The
//! checks of a PR whose head is dev (a release) aren't dev's. A check that
//! passed at a commit once isn't broken by that commit, whatever it says
//! there later (a nightly run, a deploy started again: `Dev::passed`).
//!
//! Two merges may break a check each: every PR has a break of its own
//! (`Dev::broken`), whose session is told and whose repair goes in.
//!
//! What was merged stays when it needn't go: once dev works again, or the
//! user or a tower says that it is fine, the PRs that revert it are closed,
//! and the tower merges none (`Dev::kept`, `Dev::stays`). A revert is opened
//! and merged only while a look right then finds dev still broken.

use crate::prs::Pr;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long its session has to open a PR that repairs dev.
pub const FIX_MS: u64 = 45 * 60_000;
/// How long dev may be broken before the user has a card.
pub const USER_MS: u64 = 2 * 60 * 60_000;
/// How long after the tower's last merge into a dev it is looked at: a
/// deploy started by hand may come days later.
pub const WATCH_MS: u64 = 7 * 24 * 60 * 60_000;

/// How a check on one of dev's commits ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    /// Its workflow, or what its host calls it.
    pub check: String,
    pub sha: String,
    pub ok: bool,
    pub url: String,
    /// When it ran: the latest counts at one commit.
    pub at_ms: u64,
    /// The workflow it is a run of (its id); 0: its host's word on the commit.
    pub workflow: u64,
    /// That workflow's file in the repo; empty: it has none there.
    pub file: String,
}

/// What GitHub shows of a dev branch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    /// Its commits, newest first, each the first parent of the one before:
    /// what it was at each merge, not the commits of the PRs merged.
    pub commits: Vec<String>,
    /// Those of commits further back too, for the workflows' runs.
    pub verdicts: Vec<Verdict>,
    /// The workflow files it has now; None: GitHub didn't say.
    pub files: Option<Vec<String>>,
}

/// A check that fails on dev now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Failing {
    pub check: String,
    pub url: String,
    /// The commits it may be from: newer than the last one it passed at, up
    /// to the first it failed at. Newest first.
    pub from: Vec<String>,
    /// It passed before: what broke it is one of `from`.
    pub passed: bool,
    /// The workflow it is a run of (`Verdict::workflow`), and its file.
    pub workflow: u64,
    pub file: String,
    /// It fails by now at that last one too: maybe no commit's doing at all.
    pub shaky: bool,
}

/// `gh api graphql` for dev's commits and what its host says of each, and
/// for its workflow files (`w`: `refs/heads/<dev>:.github/workflows`).
pub const QUERY: &str = "query($o:String!,$n:String!,$b:String!,$w:String!){repository(owner:$o,name:$n){workflows:object(expression:$w){... on Tree{entries{name}}} ref(qualifiedName:$b){target{... on Commit{history(first:100){nodes{oid parents(first:1){nodes{oid}} statusCheckRollup{contexts(first:40){nodes{__typename ... on CheckRun{name status conclusion completedAt detailsUrl checkSuite{workflowRun{event}}} ... on StatusContext{context state createdAt targetUrl}}}}}}}}}}}";

/// What GitHub said (`actions/runs?branch=<dev>`, and after it `QUERY`: so a
/// run at a commit not among those is at an older one) as `Seen`; None: it
/// named no such branch.
pub fn read(commits: &Value, runs: &Value, dev: &str) -> Option<Seen> {
    let nodes = commits["data"]["repository"]["ref"]["target"]["history"]["nodes"].as_array().filter(|n| !n.is_empty())?;
    let mut seen = Seen::default();
    let mut next = Some(s(&nodes[0]["oid"]));
    while let Some(c) = next.filter(|c| !c.is_empty() && !seen.commits.contains(c)).and_then(|c| nodes.iter().find(|n| n["oid"] == c.as_str())) {
        let sha = s(&c["oid"]);
        for x in c["statusCheckRollup"]["contexts"]["nodes"].as_array().into_iter().flatten() {
            // A workflow's own runs are read from the runs below: one started by hand isn't here.
            let v = if x["__typename"] == "StatusContext" {
                let ok = match x["state"].as_str() {
                    Some("SUCCESS") => true,
                    Some("FAILURE" | "ERROR") => false,
                    _ => continue,
                };
                Verdict { check: s(&x["context"]), sha: sha.clone(), ok, url: s(&x["targetUrl"]), at_ms: ms(&x["createdAt"]), ..Default::default() }
            } else if x["checkSuite"]["workflowRun"].is_null() {
                let Some(ok) = verdict(s(&x["status"]).as_str(), s(&x["conclusion"]).as_str()) else { continue };
                Verdict { check: s(&x["name"]), sha: sha.clone(), ok, url: s(&x["detailsUrl"]), at_ms: ms(&x["completedAt"]), ..Default::default() }
            } else {
                continue;
            };
            seen.verdicts.push(v);
        }
        next = Some(s(&c["parents"]["nodes"][0]["oid"]));
        seen.commits.push(sha);
    }
    // (`null`: that folder isn't there. An answer with errors in it says nothing.)
    seen.files = commits["data"]["repository"].get("workflows").filter(|_| commits["errors"].is_null()).map(|w| w["entries"].as_array().into_iter().flatten().map(|e| s(&e["name"])).collect());
    seen.add_runs(runs, dev);
    Some(seen)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn ms(v: &Value) -> u64 {
    v.as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0)
}

/// Whether a run on dev says how dev stands, by what started it: not a PR
/// whose head is dev, not GitHub's own housekeeping (`dynamic`), and of
/// those started by hand only a deploy that isn't production's.
fn devs_own(event: &str, name: &str, path: &str) -> bool {
    match event {
        e if e.starts_with("pull_request") => false,
        "" | "dynamic" => false,
        "workflow_dispatch" | "repository_dispatch" => {
            let s = format!("{name} {}", path.rsplit('/').next().unwrap_or("")).to_lowercase();
            s.contains("deploy") && !s.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "prod" | "production"))
        }
        _ => true,
    }
}

/// Passed or failed; None: neither (it runs, was cancelled, skipped or says nothing).
fn verdict(status: &str, conclusion: &str) -> Option<bool> {
    if !status.eq_ignore_ascii_case("completed") {
        return None;
    }
    match conclusion.to_lowercase().as_str() {
        "success" => Some(true),
        "failure" | "timed_out" | "startup_failure" | "action_required" => Some(false),
        _ => None,
    }
}

impl Seen {
    /// More runs of workflows on `dev`, as GitHub lists them.
    pub fn add_runs(&mut self, runs: &Value, dev: &str) {
        for r in runs["workflow_runs"].as_array().into_iter().flatten().filter(|r| r["head_branch"] == dev) {
            let (name, path) = (s(&r["name"]), s(&r["path"]));
            if !devs_own(r["event"].as_str().unwrap_or(""), &name, &path) {
                continue;
            }
            if let Some(ok) = verdict(s(&r["status"]).as_str(), s(&r["conclusion"]).as_str()) {
                let file = path.split('@').next().and_then(|p| p.strip_prefix(".github/workflows/")).unwrap_or("").to_string();
                self.verdicts.push(Verdict { check: name, sha: s(&r["head_sha"]), ok, url: s(&r["html_url"]), at_ms: ms(&r["updated_at"]), workflow: r["workflow_id"].as_u64().unwrap_or(0), file });
            }
        }
        self.verdicts.retain(|v| !v.check.is_empty() && !v.sha.is_empty());
        // A workflow renamed since is the same check, by its name now.
        let names = self.names();
        for v in &mut self.verdicts {
            if let Some((_, n)) = names.iter().find(|(id, _)| *id == v.workflow) {
                v.check = n.clone();
            }
        }
    }

    /// What each workflow (its id) is called in its newest run.
    fn names(&self) -> Vec<(u64, String)> {
        let ids: std::collections::BTreeSet<u64> = self.verdicts.iter().map(|v| v.workflow).filter(|id| *id > 0).collect();
        let newest = |id: u64| self.verdicts.iter().filter(|v| v.workflow == id).min_by_key(|v| (self.at(&v.sha), std::cmp::Reverse(v.at_ms)));
        ids.into_iter().filter_map(|id| Some((id, newest(id)?.check.clone()))).collect()
    }

    /// Whether dev hasn't that workflow file any more: `had`, those it had at
    /// earlier looks, name it, and GitHub's list of now doesn't. (One that
    /// never was there runs from another branch's file.)
    fn gone(&self, file: &str, had: &[String]) -> bool {
        had.iter().any(|f| f == file) && self.files.as_ref().is_some_and(|all| !all.iter().any(|f| f == file))
    }

    /// Where `sha` is on dev: 0 its newest commit; one not among those seen is older than all of them.
    fn at(&self, sha: &str) -> usize {
        self.commits.iter().position(|c| c == sha).unwrap_or(self.commits.len())
    }

    /// The verdicts of `check`, newest first: by commit, and at one commit the latest run.
    fn of(&self, check: &str) -> Vec<(usize, &Verdict)> {
        let mut all: Vec<(usize, &Verdict)> = self.verdicts.iter().filter(|v| v.check == check).map(|v| (self.at(&v.sha), v)).collect();
        all.sort_by_key(|(i, v)| (*i, std::cmp::Reverse(v.at_ms)));
        all.dedup_by_key(|(i, _)| *i);
        all
    }

    /// Whether `check` passes at the newest commit it has a verdict for.
    fn passes(&self, check: &str) -> Option<bool> {
        self.of(check).first().map(|(_, v)| v.ok)
    }

    /// What fails on it now. `passed`: what passed at which commit at earlier
    /// looks; GitHub shows only the last try of a run that was started again.
    pub fn failing(&self, passed: &[(String, String)]) -> Vec<Failing> {
        let mut checks: Vec<&str> = self.verdicts.iter().map(|v| v.check.as_str()).collect();
        checks.sort();
        checks.dedup();
        checks
            .into_iter()
            .filter_map(|c| {
                let all = self.of(c);
                let once = |v: &Verdict| v.ok || passed.iter().any(|(k, sha)| k == c && *sha == v.sha) || self.verdicts.iter().any(|o| o.check == c && o.sha == v.sha && o.ok);
                let failed = all.iter().take_while(|(_, v)| !once(v)).last()?;
                let passed = all.iter().find(|(_, v)| once(v));
                Some(Failing {
                    check: c.into(),
                    url: all[0].1.url.clone(),
                    from: self.commits[failed.0..passed.map_or(self.commits.len(), |(i, _)| *i)].to_vec(),
                    passed: passed.is_some(),
                    workflow: all[0].1.workflow,
                    file: all[0].1.file.clone(),
                    shaky: passed.is_some_and(|(_, v)| !v.ok),
                })
            })
            .collect()
    }

    /// Whether dev, where `check` last ran, had commit `sha` in it.
    fn ran_with(&self, check: &str, sha: &str) -> bool {
        self.commits.iter().any(|c| c == sha) && self.of(check).first().is_some_and(|(ran, _)| *ran <= self.at(sha))
    }
}

/// The workflow file a broken check is from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Flow {
    pub check: String,
    pub file: String,
}

/// What one of the tower's merges broke on a dev.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Broken {
    /// The checks that fail since then, and the workflow of each.
    pub checks: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<Flow>,
    /// Those of them whose workflow isn't in dev any more: they hold nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// The first one's run.
    pub url: String,
    /// The PR it is taken to be from (its key), and the others merged between
    /// the last time it passed and the first it failed.
    pub pr: String,
    pub others: Vec<String>,
    /// It passed right before that PR's merge, and nothing else came with it.
    pub sure: bool,
    pub since_ms: u64,
    /// `asked` (its session fixes it), `reverting` (the PR that reverts it
    /// is on its way), `handed` (its space's tower has it).
    pub state: String,
    /// The PR that reverts it, once there is one.
    pub revert: String,
    /// The user answered that it is to be reverted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wanted: bool,
    /// The last PR that went in to repair it, how long ago (counted as
    /// `waited_ms` is), and that no check has said yet whether it helped.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub repair: String,
    pub repair_ms: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub untold: bool,
    /// How long it has been so while the tower looked (a Mac asleep doesn't
    /// count), and how long in this state.
    pub waited_ms: u64,
    pub state_ms: u64,
    /// The user's decision about it, once raised; and that what they answered was done.
    pub card: String,
    pub answered: bool,
    /// When that card closed without an answer: dev stays held, and the repair is its space's tower's.
    #[serde(skip_serializing_if = "is_zero")]
    pub let_go_ms: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A dev the tower merges nothing but a repair into: since when, and why.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hold {
    pub since_ms: u64,
    pub why: String,
}

impl Hold {
    fn of<'a>(broken: impl Iterator<Item = &'a Broken>) -> Option<Hold> {
        let all: Vec<&Broken> = broken.collect();
        let since_ms = all.iter().map(|b| b.since_ms).min()?;
        Some(Hold { since_ms, why: all.iter().map(|b| b.because()).collect::<Vec<_>>().join(", and ") })
    }

    /// "dev has been held since 14:05, because #12 broke it (Deploy fails)"; `dev`: how it is called there.
    pub fn line(&self, dev: &str, now: u64) -> String {
        format!("{dev} has been held since {}, because {}", crate::releases::when(self.since_ms, now), self.why)
    }
}

/// A dev branch the tower merged into.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dev {
    pub repo: String,
    pub base: String,
    pub looked_ms: u64,
    /// What fails there since merges of the tower's, one for each PR it is put on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub broken: Vec<Broken>,
    /// Failing checks the user, or a tower, said hold nothing (`tower dev
    /// ok`), with why: until they pass again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fine: Vec<(String, String)>,
    /// Which check passed at which of its commits, as looks found it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<(String, String)>,
    /// What its workflows (their ids) are called, and the workflow files it has or had.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<(u64, String)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The PRs that stay in it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Kept>,
    /// The PRs that reverted one that stays: the tower merges none of them,
    /// whatever comes later.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub out: Vec<Out>,
}

/// A merged PR that stays in dev: the tower merges none that reverts it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// Its key, and the one the tower had opened to revert it, if any.
    pub pr: String,
    pub revert: String,
    pub why: String,
    /// The user or a tower said so; false: dev works again with it in.
    pub said: bool,
    pub at_ms: u64,
    pub until_ms: u64,
}

/// A PR that is out: it would revert one that stays (`Kept`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Out {
    pub pr: String,
    /// The one that stays, and why.
    pub of: String,
    pub why: String,
    /// The tower closed it. Opened again by somebody, it is left to the user.
    pub closed: bool,
}

/// So long after it is settled that a PR stays, one that reverts it and
/// turns up was on its way already: it is closed like one that was open.
pub const ON_ITS_WAY_MS: u64 = 10 * 60_000;

impl Kept {
    /// Whether `pr` would take it out.
    pub fn undone_by(&self, pr: &Pr) -> bool {
        reverts(&self.pr, pr) || pr.key() == self.revert
    }
}

/// Whether `pr` takes merged PR `k` back: `gh pr revert`'s branch, or a title that says so.
pub fn reverts(k: &str, pr: &Pr) -> bool {
    let Some((repo, n)) = k.rsplit_once('#') else { return false };
    let title = pr.title.to_lowercase();
    pr.repo == repo && pr.key() != k && (pr.head.starts_with(&format!("revert-{n}-")) || title.starts_with("revert") && title.matches("revert").count() == 1 && names(&pr.title, n))
}

/// Whether it takes any PR back.
fn is_revert(pr: &Pr) -> bool {
    pr.head.starts_with("revert-") || pr.title.to_lowercase().starts_with("revert")
}

/// The number in a PR's key.
fn number(k: &str) -> &str {
    k.rsplit_once('#').map(|(_, n)| n).unwrap_or("")
}

/// Whether a title names PR `n`: "#12", not "#120".
fn names(title: &str, n: &str) -> bool {
    title.split(|c: char| !(c.is_alphanumeric() || c == '#')).any(|w| w == format!("#{n}"))
}

/// What is to be done about a dev.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// The session of this PR is told.
    Tell(String, String),
    /// The PR that reverts this one is opened.
    Revert(String),
    /// The space's tower of this PR has it now.
    Hand(String, String),
    /// The user has a card: (PR, title, detail).
    Raise(String, String, String),
    /// That card isn't needed any more.
    Settle(String),
}

/// A PR into that dev which repairs what `b` broke: the one that reverts
/// the PR, one opened since that names it, or the one it was made for and
/// that goes in with it (`into_dev::group`: dev has only half of the change).
/// (One its session opened since counts too: `Broken::mended_by`.)
pub fn repairs(b: &Broken, pr: &Pr) -> bool {
    if pr.open() && crate::into_dev::adapters(pr).contains(&b.pr) {
        return true;
    }
    let Some((repo, n)) = b.pr.rsplit_once('#') else { return false };
    pr.repo == repo && pr.key() != b.pr && (pr.key() == b.revert || pr.head.starts_with(&format!("revert-{n}-")) || pr.found_ms >= b.since_ms && names(&pr.title, n))
}

impl Dev {
    /// Whether it is time to look at it: `merged_ms`, the tower's last merge
    /// into it. Every minute for the first half hour and while it is broken,
    /// then less often.
    pub fn due(&self, merged_ms: u64, now: u64) -> bool {
        let every = match now.saturating_sub(merged_ms) {
            _ if !self.broken.is_empty() => 60_000,
            0..1_800_000 => 60_000,
            1_800_000..10_800_000 => 5 * 60_000,
            WATCH_MS.. => return false,
            _ => 15 * 60_000,
        };
        now.saturating_sub(self.looked_ms) >= every
    }

    /// What fails on it since `pr` holds nothing any more, until it passes
    /// again, and `pr` stays: what it was.
    pub fn leave(&mut self, pr: &str, why: &str, now: u64) -> Option<Broken> {
        let b = self.broken.iter().position(|b| b.pr == pr).map(|i| self.broken.remove(i))?;
        self.fine.extend(b.checks.iter().map(|c| (c.clone(), why.to_string())));
        self.keep(&b, why, true, now);
        Some(b)
    }

    /// A workflow renamed since is the same check, by its name now.
    fn renamed(&mut self, seen: &Seen) {
        for (id, now) in seen.names() {
            let Some((_, was)) = self.names.iter_mut().find(|(i, _)| *i == id) else {
                self.names.push((id, now));
                continue;
            };
            if *was == now {
                continue;
            }
            let old = std::mem::replace(was, now.clone());
            let said = self.fine.iter_mut().chain(&mut self.passed).map(|(c, _)| c);
            let broken = self.broken.iter_mut().flat_map(|b| b.checks.iter_mut().chain(b.flows.iter_mut().map(|f| &mut f.check)));
            said.chain(broken).filter(|c| **c == old).for_each(|c| *c = now.clone());
        }
    }

    /// The PR `b` was blamed on stays in it: what reverts it isn't merged.
    pub fn keep(&mut self, b: &Broken, why: &str, said: bool, now: u64) {
        self.kept.retain(|k| k.pr != b.pr);
        self.kept.push(Kept { pr: b.pr.clone(), revert: b.revert.clone(), why: why.into(), said, at_ms: now, until_ms: now + WATCH_MS });
    }

    /// Why `pr` isn't the tower's to merge at all: it would take out what
    /// stays. A revert goes in only while dev is broken by what it takes back.
    pub fn stays(&self, pr: &Pr) -> Option<String> {
        let k = pr.key();
        let out = self.out.iter().find(|o| o.pr == k).map(|o| (&o.of, &o.why));
        out.or_else(|| self.kept.iter().find(|x| x.undone_by(pr)).map(|x| (&x.pr, &x.why))).map(|(of, why)| format!("it reverts {of}, which stays: {why}"))
    }

    /// Why `pr` isn't merged into it now; empty: it may be. `session`: a PR's, by its key.
    pub fn holds(&self, pr: &Pr, session: &dyn Fn(&str) -> String) -> String {
        // A repair is in, and may have helped: the revert would take out what works.
        if let Some(b) = self.broken.iter().find(|b| b.untold && !b.wanted && b.undone_by(pr)) {
            return format!("{}, {} is in, and no check has said yet whether it helped", b.line(), b.repair);
        }
        // What repairs one of them goes in, though another is broken too.
        if self.broken.iter().any(|b| b.mended_by(pr, &session(&b.pr))) { String::new() } else { lines(&self.broken) }
    }
}

impl Dev {
    /// While something is broken on it: since when nothing but a repair goes in, and why.
    pub fn hold(&self) -> Option<Hold> {
        Hold::of(self.broken.iter())
    }

    /// The part of it the user let go without an answer, when it holds `pr`:
    /// nobody decides any more when that ends, so `pr` is theirs, with why.
    pub fn left(&self, pr: &Pr, session: &dyn Fn(&str) -> String) -> Option<Hold> {
        if self.holds(pr, session).is_empty() || self.broken.iter().any(|b| b.undone_by(pr)) {
            return None;
        }
        Hold::of(self.broken.iter().filter(|b| b.let_go_ms > 0))
    }
}

/// "Deploy fails since #12 and CI fails since #13"; empty: nothing is broken.
pub fn lines(broken: &[Broken]) -> String {
    broken.iter().map(Broken::line).collect::<Vec<_>>().join(" and ")
}

impl Broken {
    /// "Deploy fails since #12".
    pub fn line(&self) -> String {
        format!("{} since #{}", self.fails(), number(&self.pr))
    }

    fn fails(&self) -> String {
        format!("{} fail{}", self.checks.join(" and "), if self.checks.len() == 1 { "s" } else { "" })
    }

    /// "#12 broke it (Deploy fails)", and no more than is known when it may have been another.
    fn because(&self) -> String {
        match self.sure {
            true => format!("#{} broke it ({})", number(&self.pr), self.fails()),
            false => format!("it has been broken since #{} went in ({})", number(&self.pr), self.fails()),
        }
    }

    /// Whether `pr` takes out the PR it is put on.
    pub fn undone_by(&self, pr: &Pr) -> bool {
        reverts(&self.pr, pr) || pr.key() == self.revert
    }

    /// Whether `pr` repairs it: one that says so (`repairs`), or one that
    /// `session`, whose PR it is put on, opened since.
    fn mended_by(&self, pr: &Pr, session: &str) -> bool {
        repairs(self, pr) || !session.is_empty() && pr.session == session && pr.found_ms >= self.since_ms
    }

    pub fn to(&mut self, state: &str) {
        (self.state, self.state_ms) = (state.into(), 0);
    }
}

/// The PR a failing check is put on: the one whose own commit it first
/// failed at, else the newest of the tower's in that stretch.
fn blamed<'a>(f: &Failing, from: &[&'a Pr]) -> &'a Pr {
    from.iter().find(|p| f.from.first() == Some(&p.merge_commit)).unwrap_or(&from[0])
}

/// What a look at dev `d` changes, and what is to be done: `prs`, every PR
/// the tower knows; `tower`, its command.
pub fn step(d: &mut Dev, seen: &Seen, prs: &[Pr], tower: &str, now: u64) -> Vec<Act> {
    let passed = now.saturating_sub(d.looked_ms).min(2 * 60_000);
    d.looked_ms = now;
    d.renamed(seen);
    d.fine.retain(|(c, _)| seen.passes(c) != Some(true));
    d.passed.extend(seen.verdicts.iter().filter(|v| v.ok).map(|v| (v.check.clone(), v.sha.clone())));
    d.passed.retain(|(_, sha)| seen.commits.contains(sha));
    d.passed.sort();
    d.passed.dedup();
    let (repo, base) = (d.repo.clone(), d.base.clone());
    let ours = |sha: &str| prs.iter().find(|p| p.repo == repo && p.merged_by.as_deref() == Some("tower") && p.merge_commit == sha);
    let named = |c: &str| prs.iter().find(|p| p.repo == repo && p.merge_commit == c).map(|p| p.key()).unwrap_or_else(|| format!("commit {}", c.chars().take(7).collect::<String>()));
    let mut broken = std::mem::take(&mut d.broken);
    let mut acts = vec![];
    // One that passed with its PR in is over, though it fails again by now (the Mac slept in
    // between): what fails since that pass is judged below like anything new.
    let mut again: Vec<(String, String)> = vec![];
    for b in &mut broken {
        let Some(at) = prs.iter().find(|p| p.key() == b.pr).and_then(|p| seen.commits.iter().position(|c| *c == p.merge_commit)) else { continue };
        let (over, left) = std::mem::take(&mut b.checks).into_iter().partition(|c| seen.passes(c) == Some(false) && d.passed.iter().any(|(k, sha)| k == c && seen.at(sha) <= at));
        b.checks = left;
        again.extend(Vec::into_iter(over).map(|c| (b.pr.clone(), c)));
    }
    // What fails since a merge of the tower's: each check is put on its own.
    let mut fresh: Vec<&Pr> = vec![];
    for f in seen.failing(&d.passed) {
        // One that never passed there says nothing of a merge, and one that is gone nothing of dev;
        // one that is known already has its PR.
        if !f.passed || seen.gone(&f.file, &d.files) || d.fine.iter().any(|(c, _)| *c == f.check) || broken.iter().any(|b| b.checks.contains(&f.check)) {
            continue;
        }
        let from: Vec<&Pr> = f.from.iter().filter_map(|c| ours(c)).collect();
        if from.is_empty() {
            continue;
        }
        let pr = blamed(&f, &from);
        let i = broken.iter().position(|b| b.pr == pr.key()).unwrap_or_else(|| {
            fresh.push(pr);
            // (That dev worked with it in is over.)
            d.kept.retain(|k| k.pr != pr.key() || k.said);
            // (A revert is never reverted by itself: that brings back what it took out.)
            broken.push(Broken { url: f.url.clone(), pr: pr.key(), sure: !is_revert(pr), since_ms: now, state: "asked".into(), ..Default::default() });
            broken.len() - 1
        });
        let b = &mut broken[i];
        b.checks.push(f.check.clone());
        b.flows.push(Flow { check: f.check.clone(), file: f.file.clone() });
        if fresh.iter().any(|p| p.key() == b.pr) {
            // What else came in between, the tower's or not.
            for n in f.from.iter().filter(|c| **c != pr.merge_commit).map(|c| named(c)) {
                if !b.others.contains(&n) {
                    b.others.push(n);
                }
            }
            b.sure &= b.others.is_empty() && !f.shaky;
        } else {
            let run = if f.url.is_empty() { String::new() } else { format!(" ({})", f.url) };
            acts.push(Act::Tell(b.pr.clone(), format!("[tower] {} fails on {base} of {repo} too since your PR #{}{run}: the tower merges into it again once that passes as well.", f.check, pr.number)));
        }
    }
    for pr in &fresh {
        if let Some(b) = broken.iter().find(|b| b.pr == pr.key()) {
            acts.push(Act::Tell(b.pr.clone(), told(b, pr, tower)));
        }
    }
    let mut over = vec![];
    for b in broken.iter_mut().filter(|b| !fresh.iter().any(|p| p.key() == b.pr)) {
        (b.waited_ms, b.state_ms, b.repair_ms) = (b.waited_ms + passed, b.state_ms + passed, b.repair_ms + passed);
        // Its workflow isn't there any more: it never passes again, and nothing it says is of dev.
        let gone: Vec<String> = b.checks.iter().filter(|c| seen.passes(c) != Some(true) && b.flows.iter().any(|f| f.check == **c && seen.gone(&f.file, &d.files))).cloned().collect();
        b.checks.retain(|c| seen.passes(c) != Some(true) && !gone.contains(c));
        b.gone.extend(gone);
        if b.checks.is_empty() { over.push(b.pr.clone()) } else { go_on(b, &repo, &base, seen, prs, tower, &mut acts) }
    }
    for k in over {
        let Some(b) = broken.iter().position(|b| b.pr == k).map(|i| broken.remove(i)) else { continue };
        let n = number(&k);
        let gone = (!b.gone.is_empty()).then(|| format!("{} is gone from {base}, workflow and all", b.gone.join(" and ")));
        let again: Vec<&str> = again.iter().filter(|(p, _)| *p == k).map(|(_, c)| c.as_str()).collect();
        let again = (!again.is_empty()).then(|| format!("{} passed on {base} with #{n} in it", again.join(" and ")));
        // (Unless a revert is what repaired it: then it isn't in any more.)
        if !prs.iter().any(|p| p.state == "merged" && p.base == base && b.undone_by(p)) {
            let why = match gone.as_ref().or(again.as_ref()) {
                Some(g) => g.clone(),
                None if broken.is_empty() => format!("{base} works again with #{n} in it"),
                None => format!("what failed since #{n} works again with it in"),
            };
            // (What the user or a tower said of it before stands.)
            if !d.kept.iter().any(|x| x.pr == k && x.said && now < x.until_ms) {
                d.keep(&b, &why, false, now);
            }
        }
        if !b.card.is_empty() {
            acts.push(Act::Settle(b.card.clone()));
        }
        if b.state != "asked" || b.waited_ms > 0 {
            let what = match &gone {
                Some(g) => format!("{g}, so nothing fails there since {k} any more"),
                None if again.is_some() => format!("{} ({repo}), so what fails there now isn't put on it", again.as_deref().unwrap_or("")),
                None if broken.is_empty() => format!("{base} of {repo} works again since the break after {k}"),
                None => format!("What failed on {base} of {repo} since {k} works again"),
            };
            let then = if broken.is_empty() { "the tower merges into it again".to_string() } else { format!("the tower merges into it again once the rest is repaired ({})", lines(&broken)) };
            acts.push(Act::Tell(k, format!("[tower] {what}: {then}. Nothing more to do for it.")));
        }
    }
    d.broken = broken;
    for f in seen.files.iter().flatten().filter(|f| f.ends_with(".yml") || f.ends_with(".yaml")) {
        if !d.files.contains(f) {
            d.files.push(f.clone());
        }
    }
    acts
}

/// What comes next for a break that is known and goes on.
fn go_on(b: &mut Broken, repo: &str, base: &str, seen: &Seen, prs: &[Pr], tower: &str, acts: &mut Vec<Act>) {
    let find = |k: &str| prs.iter().find(|p| p.key() == k);
    let session = find(&b.pr).map(|p| p.session.clone()).unwrap_or_default();
    let all: Vec<&Pr> = prs.iter().filter(|p| p.repo == repo && p.base == base && b.mended_by(p, &session)).collect();
    let open = all.iter().any(|p| p.open());
    // A repair that is in, and it fails there too.
    let failed = all.iter().find(|p| p.state == "merged" && b.checks.iter().any(|c| seen.ran_with(c, &p.merge_commit)));
    // The last one that went in: its deploy takes its time, and the wait counts from its merge.
    // (One that reverts it too: its session may have made it, and dev works once that is deployed.)
    let last = all.iter().filter(|p| p.state == "merged").max_by_key(|p| p.merged_ms.or(p.closed_ms)).map(|p| (p.key(), b.checks.iter().any(|c| seen.ran_with(c, &p.merge_commit))));
    if let Some((k, _)) = last.as_ref().filter(|(k, _)| *k != b.repair) {
        (b.repair, b.repair_ms) = (k.clone(), 0);
    }
    b.untold = last.is_some_and(|(_, ran)| !ran);
    let why = match b.state.as_str() {
        "handed" => None,
        // Decided (by the user on their card, or before the daemon stopped) and not opened yet;
        // one that is open already is taken up.
        "reverting" if b.revert.is_empty() => {
            acts.push(Act::Revert(b.pr.clone()));
            None
        }
        _ if open => None,
        _ if failed.is_some() => failed.map(|p| format!("{} is in, and it still fails", p.key())),
        "asked" if b.untold && b.repair_ms < FIX_MS => None,
        // (Not reverted under its own repair: that may be what the deploy waits for.)
        "asked" if b.untold => Some(format!("{} is in, and {} minutes later no check has said whether it helped", b.repair, FIX_MS / 60_000)),
        "asked" if b.state_ms >= FIX_MS && b.sure => {
            b.to("reverting");
            acts.push(Act::Revert(b.pr.clone()));
            None
        }
        "asked" if b.state_ms >= FIX_MS => Some(format!("no PR that repairs it in {} minutes, and it may not be that PR's doing", FIX_MS / 60_000)),
        "reverting" if find(&b.revert).is_some_and(|p| p.state == "closed") => Some(format!("{}, which reverted it, was closed", b.revert)),
        _ => None,
    };
    if let Some(why) = why {
        acts.push(hand(b, repo, base, &why, tower));
    }
    if b.card.is_empty() && b.waited_ms >= USER_MS {
        let how = match (b.state.as_str(), b.revert.as_str()) {
            _ if b.untold => format!("{} is in, and no check has said yet whether it helped.", b.repair),
            ("reverting", r) if !r.is_empty() => format!("{r} reverts it and isn't in yet."),
            ("asked", _) => "Its session is on a fix that isn't in yet.".into(),
            _ => "Its space's tower is on it.".into(),
        };
        let also = if b.others.is_empty() { String::new() } else { format!(" Merged in the same stretch: {}.", b.others.join(", ")) };
        acts.push(Act::Raise(
            b.pr.clone(),
            format!("{base} of {repo} has been broken for two hours, since PR #{}", number(&b.pr)),
            format!("{} on {base}. {how}{also} The tower merges nothing else into it until it works again. {}", b.line(), b.url),
        ));
    }
}

/// Its space's tower has it from here.
pub fn hand(b: &mut Broken, repo: &str, base: &str, why: &str, tower: &str) -> Act {
    b.to("handed");
    let n = number(&b.pr).to_string();
    let others = if b.others.is_empty() { String::new() } else { format!(" Merged in the same stretch, so it may be one of these: {}.", b.others.join(", ")) };
    Act::Hand(
        b.pr.clone(),
        format!(
            "{base} of {repo} is broken: {} ({}), a PR the tower merged. {why}.{others} Hand it to a session of the space: find out what broke it and repair it in a PR into {base} with \"#{n}\" in its title, which goes in ahead of everything else. When it isn't a PR's doing (a service that is down, a check that fails now and then), run that check again; when it needs no repair, say why: {tower} dev ok {repo}#{n} \"<why>\". Until then the tower merges nothing else into it.",
            b.line(),
            b.url
        ),
    )
}

/// The user's card about it closed without an answer. That decides nothing:
/// dev stays held, and its repair is work for the space, told to its tower once.
pub fn let_go(b: &mut Broken, repo: &str, base: &str, session: &str, tower: &str, now: u64) -> Act {
    b.let_go_ms = now;
    let n = number(&b.pr).to_string();
    let whose = if session.is_empty() { format!("the session of PR #{n}") } else { format!("the session of PR #{n} ({session})") };
    let on_its_way = match (b.untold, b.revert.as_str()) {
        (true, _) => format!(" {} is in, and no check has said yet whether it helped: look at that first.", b.repair),
        (_, r) if !r.is_empty() => format!(" {r} reverts it and isn't in yet: see to its review, unless the repair is quicker."),
        _ => String::new(),
    };
    Act::Hand(
        b.pr.clone(),
        format!(
            "{base} of {repo} is still broken ({}: {}), and the user's card about it closed without an answer. That decides nothing: {base} stays held, and the tower merges only the repair into it. The repair is work, not a decision: don't raise it again. Have {whose} repair it now, or another session of the space when that one has ended: a PR into {base} with \"#{n}\" in its title, which goes in ahead of everything else.{on_its_way} When it isn't a PR's doing, have that check run again; when it needs no repair, say why: {tower} dev ok {repo}#{n} \"<why>\".",
            b.line(),
            b.url
        ),
    )
}

/// What the session of the PR that broke it is told.
fn told(b: &Broken, pr: &Pr, tower: &str) -> String {
    let others = if b.others.is_empty() { String::new() } else { format!(" (It may also be one merged in the same stretch: {}.)", b.others.join(", ")) };
    let then = if b.sure { format!("With no such PR in {} minutes the tower opens the one that reverts yours.", FIX_MS / 60_000) } else { format!("With no such PR in {} minutes your space's tower takes it.", FIX_MS / 60_000) };
    format!(
        "[tower] The tower merged your PR #{} ({}) into {}, and {} there: {}{others} Look at why now. Fix it in a new PR into {}, or revert it when that is quicker (gh pr revert {} --repo {}); either goes in once its reviewer agrees and its CI passes, ahead of everything else. Until that check passes on {} again the tower merges nothing else into it. {then} When your PR isn't the cause, run that check again if that may settle it, and else tell the tower what shows it: {tower} queue tower \"<what you found>\".",
        pr.number,
        pr.repo,
        pr.base,
        b.line(),
        if b.url.is_empty() { "no link to its run.".to_string() } else { format!("{}.", b.url) },
        pr.base,
        pr.number,
        pr.repo,
        pr.base,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn why_a_dev_is_held_says_no_more_than_is_known() {
        let b = |pr: &str, sure: bool, at: u64| Broken { pr: pr.into(), checks: vec!["Deploy".into()], sure, since_ms: at, ..Default::default() };
        let mut d = Dev { repo: "o/app".into(), base: "dev".into(), ..Default::default() };
        assert!(d.hold().is_none());
        d.broken = vec![b("o/app#12", true, 2_000), b("o/app#13", false, 1_000)];
        let h = d.hold().unwrap();
        assert_eq!((h.since_ms, h.why.as_str()), (1_000, "#12 broke it (Deploy fails), and it has been broken since #13 went in (Deploy fails)"));
        assert_eq!(h.line("dev", 1_000), format!("dev has been held since {}, because {}", crate::releases::when(1_000, 1_000), h.why));
        // Only what the user let go makes a PR theirs, and never what reverts or repairs one of them.
        let pr = |n: u64, title: &str| Pr { repo: "o/app".into(), number: n, base: "dev".into(), title: title.into(), state: "open".into(), found_ms: 5_000, ..Default::default() };
        let left = |d: &Dev, p: &Pr| d.left(p, &|_| String::new()).map(|h| h.why);
        assert_eq!(left(&d, &pr(20, "Totals")), None);
        d.broken[0].let_go_ms = 3_000;
        assert_eq!(left(&d, &pr(20, "Totals")).as_deref(), Some("#12 broke it (Deploy fails)"));
        assert_eq!((left(&d, &pr(21, "Repair #12")), left(&d, &pr(22, "Repair #13"))), (None, None));
        (d.broken[0].untold, d.broken[0].repair) = (true, "o/app#21".into());
        assert_eq!(left(&d, &Pr { head: "revert-12-x".into(), ..pr(23, "Revert") }), None, "it waits for a check, not for the user");
    }

    /// Dev's commits, newest first, each with what its host said of it.
    fn commits(list: &[(&str, Value)]) -> Value {
        let nodes: Vec<Value> = list
            .iter()
            .enumerate()
            .map(|(i, (oid, contexts))| {
                let parent = list.get(i + 1).map(|(p, _)| vec![json!({ "oid": p })]).unwrap_or_default();
                json!({ "oid": oid, "parents": { "nodes": parent }, "statusCheckRollup": { "contexts": { "nodes": contexts } } })
            })
            .collect();
        json!({ "data": { "repository": { "ref": { "target": { "history": { "nodes": nodes } } } } } })
    }

    fn run(name: &str, event: &str, sha: &str, conclusion: &str, minute: u64) -> Value {
        json!({ "name": name, "path": format!(".github/workflows/{}.yml", name.to_lowercase().replace(' ', "-")), "event": event, "head_branch": "dev", "head_sha": sha,
                "status": if conclusion.is_empty() { "in_progress" } else { "completed" }, "conclusion": conclusion, "html_url": format!("https://github.com/o/app/actions/runs/{minute}"),
                "updated_at": format!("2026-12-22T10:{minute:02}:00Z") })
    }

    fn seen(commits: &[&str], runs: &[Value]) -> Seen {
        let list: Vec<(&str, Value)> = commits.iter().map(|c| (*c, json!([]))).collect();
        read(&self::commits(&list), &json!({ "workflow_runs": runs }), "dev").unwrap()
    }

    fn merged(n: u64, commit: &str) -> Pr {
        Pr { repo: "o/app".into(), number: n, title: format!("Change {n}"), base: "dev".into(), state: "merged".into(), merge_commit: commit.into(), merged_by: Some("tower".into()), session: format!("t{n}"), space: Some("shop".into()), found_ms: 1, ..Default::default() }
    }

    fn dev() -> Dev {
        Dev { repo: "o/app".into(), base: "dev".into(), ..Default::default() }
    }

    const MIN: u64 = 60_000;

    /// The session of #12, whatever PR is asked for.
    fn t12(_: &str) -> String {
        "t12".into()
    }

    /// Looks a minute apart from `from`, `n` of them, all seeing `s`.
    fn looks(d: &mut Dev, s: &Seen, prs: &[Pr], from: u64, n: u64) -> Vec<Act> {
        (0..n).flat_map(|i| step(d, s, prs, "tower", from + i * MIN)).collect()
    }

    #[test]
    fn what_ran_on_dev_is_read_and_what_isnt_devs_is_left_out() {
        let vercel = |state: &str| json!([{ "__typename": "StatusContext", "context": "Vercel", "state": state, "createdAt": "2026-12-22T10:00:00Z", "targetUrl": "https://vercel.com/x" }]);
        // `b2` is a commit of a merged PR's own branch: dev never stood there.
        let mut c = commits(&[("c3", vercel("FAILURE")), ("c2", vercel("PENDING")), ("c1", vercel("SUCCESS"))]);
        c["data"]["repository"]["ref"]["target"]["history"]["nodes"].as_array_mut().unwrap().insert(1, json!({ "oid": "b2", "parents": { "nodes": [{ "oid": "c1" }] }, "statusCheckRollup": { "contexts": { "nodes": vercel("FAILURE") } } }));
        let runs = json!({ "workflow_runs": [
            run("CI", "pull_request", "c3", "failure", 1),
            run("Dependency updates", "dynamic", "c3", "failure", 2),
            run("Nightly", "workflow_dispatch", "c3", "failure", 3),
            run("Deploy production", "workflow_dispatch", "c3", "failure", 4),
            run("Deploy", "push", "c3", "cancelled", 5),
            run("Deploy", "push", "c2", "", 6),
            run("Deploy functions", "workflow_dispatch", "c2", "failure", 7),
            run("Deploy", "push", "older", "success", 8),
        ] });
        let s = read(&c, &runs, "dev").unwrap();
        assert_eq!(s.commits, ["c3", "c2", "c1"]);
        let said: Vec<(&str, &str, bool)> = s.verdicts.iter().map(|v| (v.check.as_str(), v.sha.as_str(), v.ok)).collect();
        assert_eq!(said, [("Vercel", "c3", false), ("Vercel", "c1", true), ("Deploy functions", "c2", false), ("Deploy", "older", true)]);
        // Failed at c3, and at c2 it hadn't ended: either may be it.
        let f = s.failing(&[]);
        assert_eq!(f.iter().find(|f| f.check == "Vercel").unwrap(), &Failing { check: "Vercel".into(), url: "https://vercel.com/x".into(), from: vec!["c3".into(), "c2".into()], passed: true, ..Default::default() });
        assert!(read(&json!({ "data": { "repository": { "ref": null } } }), &runs, "dev").is_none());
    }

    /// A run repeated at the same commit counts as its last one.
    #[test]
    fn a_check_run_again_counts_as_its_last_run() {
        let s = seen(&["c2", "c1"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c2", "success", 9), run("Deploy", "push", "c1", "success", 1)]);
        assert!(s.failing(&[]).is_empty());
    }

    #[test]
    fn a_check_that_passed_before_the_towers_merge_and_fails_since_is_told_to_its_session_once() {
        let (mut d, prs) = (dev(), [merged(12, "c2"), merged(11, "c1")]);
        let fails = seen(&["c2", "c1", "c0"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let acts = looks(&mut d, &fails, &prs, 1_000 * MIN, 10);
        let [Act::Tell(to, text)] = &acts[..] else { panic!("{acts:?}") };
        assert_eq!(to, "o/app#12");
        assert!(text.contains("Deploy fails since #12") && text.contains("actions/runs/5") && text.contains("gh pr revert 12 --repo o/app") && text.contains("in 45 minutes the tower opens the one that reverts yours"), "{text}");
        let b = d.broken[0].clone();
        assert_eq!((b.pr.as_str(), b.others.len(), b.sure, b.state.as_str()), ("o/app#12", 0, true, "asked"));
        // It holds what goes into that dev, but not its repair.
        let other = Pr { session: "t5".into(), found_ms: 2_000 * MIN, ..merged(20, "") };
        assert_eq!(d.holds(&other, &t12), "Deploy fails since #12");
        assert_eq!(d.holds(&Pr { session: "t12".into(), ..other.clone() }, &t12), "", "its session's, opened since");
        assert_ne!(d.holds(&Pr { session: "t12".into(), found_ms: 5, ..other.clone() }, &t12), "", "its session's, from before the break");
        assert_eq!(d.holds(&Pr { title: "Repair the deploy after #12".into(), ..other.clone() }, &t12), "");
        assert_ne!(d.holds(&Pr { title: "Follow-up to #120".into(), ..other.clone() }, &t12), "");
        assert_eq!(d.holds(&Pr { head: "revert-12-feat-12".into(), ..other }, &t12), "");
        // It passes at a later commit: over, and said.
        let works = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "success", 20), run("Deploy", "push", "c2", "failure", 5)]);
        let acts = step(&mut d, &works, &prs, "tower", 1_020 * MIN);
        assert!(matches!(&acts[..], [Act::Tell(_, t)] if t.contains("works again")), "{acts:?}");
        assert!(d.broken.is_empty());
    }

    #[test]
    fn what_failed_before_the_merge_or_came_with_someone_elses_isnt_the_towers_break() {
        // It fails since c1, before the tower's merge c2.
        let s = seen(&["c2", "c1", "c0"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "failure", 3), run("Deploy", "push", "c0", "success", 1)]);
        let mut d = dev();
        assert!(step(&mut d, &s, &[merged(12, "c2")], "tower", MIN).is_empty() && d.broken.is_empty());
        // The user's own merge.
        let mac = Pr { merged_by: Some("mac".into()), ..merged(11, "c1") };
        assert!(step(&mut d, &s, &[mac, merged(12, "c2")], "tower", 2 * MIN).is_empty() && d.broken.is_empty());
        // Still running, or nothing seen of it: nothing.
        for runs in [vec![run("Deploy", "push", "c2", "", 5)], vec![]] {
            assert!(step(&mut d, &seen(&["c2", "c1"], &runs), &[merged(12, "c2")], "tower", 3 * MIN).is_empty() && d.broken.is_empty());
        }
    }

    /// Two merges in one stretch (the first one's deploy was cancelled by the
    /// second's): the one it failed at is asked, and told of the other.
    #[test]
    fn several_merges_in_one_stretch_are_named() {
        let s = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "failure", 9), run("Deploy", "push", "c2", "cancelled", 5), run("Deploy", "push", "c1", "success", 1)]);
        let mut d = dev();
        let acts = step(&mut d, &s, &[merged(12, "c2"), merged(13, "c3")], "tower", MIN);
        assert!(matches!(&acts[..], [Act::Tell(k, t)] if k == "o/app#13" && t.contains("o/app#12")), "{acts:?}");
    }

    /// The first commit it failed at is the user's own merge, and the
    /// tower's before it had its deploy cancelled: either may be it, so
    /// nothing is reverted on that. Its space's tower looks.
    #[test]
    fn a_stretch_that_isnt_one_merge_of_the_towers_is_never_reverted() {
        let mac = Pr { merged_by: Some("mac".into()), ..merged(13, "c3") };
        for (commits, prs) in [(vec!["c3", "c2", "c1"], vec![merged(12, "c2"), mac]), (vec!["cafe1234", "c2", "c1"], vec![merged(12, "c2")])] {
            let s = seen(&commits, &[run("Deploy", "push", commits[0], "failure", 9), run("Deploy", "push", "c2", "cancelled", 5), run("Deploy", "push", "c1", "success", 1)]);
            let mut d = dev();
            let acts = looks(&mut d, &s, &prs, 1_000 * MIN, 60);
            let other = if prs.len() == 2 { "o/app#13" } else { "commit cafe123" };
            assert!(matches!(&acts[..], [Act::Tell(k, a), Act::Hand(_, b)] if k == "o/app#12" && a.contains(other) && b.contains(other)), "{acts:?}");
        }
    }

    /// A deploy started by hand, last at a commit further back than is seen:
    /// it passed before, but any merge since may have broken it.
    #[test]
    fn a_pass_further_back_than_is_seen_counts() {
        let s = seen(&["c3", "c2"], &[run("Deploy functions", "workflow_dispatch", "c3", "failure", 9), run("Deploy functions", "workflow_dispatch", "older", "success", 1)]);
        let mut d = dev();
        let acts = step(&mut d, &s, &[merged(12, "c2")], "tower", MIN);
        assert!(matches!(&acts[..], [Act::Tell(k, t)] if k == "o/app#12" && t.contains("commit c3")), "{acts:?}");
        assert!(!d.broken[0].sure);
    }

    /// Red for as long as GitHub shows: not the merge's at the edge of what is seen.
    #[test]
    fn a_check_red_for_longer_than_is_seen_blames_nobody() {
        let s = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "failure", 9), run("Deploy", "push", "c2", "failure", 5)]);
        let mut d = dev();
        assert!(step(&mut d, &s, &[merged(12, "c2")], "tower", MIN).is_empty() && d.broken.is_empty());
    }

    /// The PR broken alone is half of a change: the other half goes in, and is waited for.
    #[test]
    fn the_other_half_of_a_change_repairs_the_first() {
        let prs = [merged(12, "c2")];
        let fails = seen(&["c2", "c1"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let mut d = dev();
        let half = Pr {
            state: "open".into(),
            head_sha: "h1".into(),
            merged_by: None,
            score: Some(crate::prscore::Score { flags: vec!["breaking".into()], reasons: vec!["a breaking change".into()], ..Default::default() }),
            impact: Some(crate::impact::Impact { reports: vec![crate::impact::Report { verdict: "adapted".into(), with: vec!["o/app#12".into()], by: "t9".into(), sha: "h1".into(), ..Default::default() }], ..Default::default() }),
            ..merged(20, "")
        };
        let with = [prs[0].clone(), half.clone()];
        assert_eq!(looks(&mut d, &fails, &with, 1_000 * MIN, 60).len(), 1, "told, and not reverted while the other half is on its way");
        assert_eq!(d.holds(&half, &t12), "");
    }

    #[test]
    fn with_no_repair_in_a_fair_time_it_is_reverted_and_after_two_hours_the_user_hears() {
        let prs = [merged(12, "c2")];
        let fails = seen(&["c2", "c1"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let mut d = dev();
        assert_eq!(looks(&mut d, &fails, &prs, 1_000 * MIN, 45).len(), 1, "told, and 44 minutes to go");
        assert_eq!(step(&mut d, &fails, &prs, "tower", 1_045 * MIN), [Act::Revert("o/app#12".into())]);
        // Not opened (the daemon stopped right then): again at the next look.
        assert_eq!(step(&mut d.clone(), &fails, &prs, "tower", 1_046 * MIN), [Act::Revert("o/app#12".into())]);
        d.broken[0].revert = "o/app#30".into();
        // The revert is open: waited for, and the user has a card after two hours.
        let revert = |state: &str| Pr { state: state.into(), head: "revert-12-feat-12".into(), merge_commit: if state == "merged" { "c3".into() } else { String::new() }, ..merged(30, "") };
        let with = [prs[0].clone(), revert("open")];
        let acts = looks(&mut d, &fails, &with, 1_046 * MIN, 75);
        let [Act::Raise(k, title, detail)] = &acts[..] else { panic!("{acts:?}") };
        assert_eq!((k.as_str(), title.as_str()), ("o/app#12", "dev of o/app has been broken for two hours, since PR #12"));
        assert!(detail.contains("o/app#30 reverts it and isn't in yet") && detail.contains("nothing else"), "{detail}");
        d.broken[0].card = "d7".into();
        // In, and it fails there too: not that PR alone. Its space's tower has it, once.
        let still = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "failure", 30), run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let with = [prs[0].clone(), revert("merged")];
        let acts = looks(&mut d, &still, &with, 1_130 * MIN, 30);
        assert!(matches!(&acts[..], [Act::Hand(_, t)] if t.contains("o/app#30 is in, and it still fails") && t.contains("tower dev ok o/app")), "{acts:?}");
        // Repaired: its card goes.
        let works = seen(&["c4", "c3"], &[run("Deploy", "push", "c4", "success", 40)]);
        assert_eq!(step(&mut d, &works, &with, "tower", 1_200 * MIN)[0], Act::Settle("d7".into()));
    }

    /// A Mac asleep over night: nobody could repair it, so that time doesn't count.
    #[test]
    fn time_nobody_looked_at_it_doesnt_count() {
        let prs = [merged(12, "c2")];
        let fails = seen(&["c2", "c1"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let mut d = dev();
        step(&mut d, &fails, &prs, "tower", 1_000 * MIN);
        assert!(step(&mut d, &fails, &prs, "tower", 1_600 * MIN).is_empty());
        assert_eq!(d.broken[0].waited_ms, 2 * MIN);
    }

    /// A workflow that runs now and then and never passed, beside a deploy
    /// that did on every push: no merge's doing.
    #[test]
    fn a_check_that_never_passed_blames_nobody() {
        let s = seen(&["c3", "c2", "c1"], &[run("Lint", "push", "c2", "failure", 5), run("Deploy", "push", "c2", "success", 5), run("Deploy", "push", "c1", "success", 1)]);
        let mut d = dev();
        assert!(step(&mut d, &s, &[merged(12, "c2")], "tower", MIN).is_empty() && d.broken.is_empty());
    }

    #[test]
    fn a_dev_is_looked_at_often_after_a_merge_and_less_and_less_later() {
        let at = |since: u64, looked: u64| Dev { looked_ms: 10_000 * MIN - looked * MIN, ..dev() }.due((10_000 - since) * MIN, 10_000 * MIN);
        assert_eq!([at(5, 1), at(60, 1), at(60, 5), at(600, 5), at(600, 15)], [true, false, true, false, true]);
        assert!(!Dev::default().due(0, WATCH_MS), "a week after the last merge");
        assert!(Dev { broken: vec![Broken::default()], ..dev() }.due(0, WATCH_MS), "but while it is broken");
    }

    /// It passed at the merge's own commit, and fails there later (a nightly
    /// run, a deploy started again, a token that ran out): not that merge's
    /// doing. A newer merge it fails at too may be the cause or not: told,
    /// and never reverted on that.
    #[test]
    fn a_check_that_passed_at_the_merge_doesnt_blame_it_later() {
        let prs = [merged(12, "c2"), merged(11, "c1"), merged(13, "c3")];
        for (event, name) in [("schedule", "Nightly e2e"), ("workflow_dispatch", "Deploy"), ("push", "Deploy")] {
            let s = seen(&["c2", "c1", "c0"], &[run(name, event, "c2", "failure", 50), run(name, event, "c2", "success", 20), run(name, event, "c1", "success", 1)]);
            let mut d = dev();
            assert!(looks(&mut d, &s, &prs, 1_000 * MIN, 50).is_empty() && d.broken.is_empty(), "{event}");
            // Not among what GitHub shows any more: remembered.
            let s = seen(&["c2", "c1", "c0"], &[run(name, event, "c2", "failure", 50), run(name, event, "c1", "success", 1)]);
            assert!(looks(&mut d, &s, &prs, 1_050 * MIN, 50).is_empty() && d.broken.is_empty(), "{event}");
            let s = seen(&["c3", "c2", "c1"], &[run(name, event, "c3", "failure", 55), run(name, event, "c2", "failure", 50), run(name, event, "c1", "success", 1)]);
            let acts = looks(&mut d, &s, &prs, 1_100 * MIN, 60);
            assert!(matches!(&acts[..], [Act::Tell(a, _), Act::Hand(b, _)] if a == "o/app#13" && b == "o/app#13"), "{event}: {acts:?}");
        }
        // Commits that aren't seen any more are forgotten.
        let mut d = dev();
        step(&mut d, &seen(&["c2", "c1"], &[run("Deploy", "push", "c1", "success", 1)]), &prs, "tower", MIN);
        assert_eq!(d.passed, [("Deploy".to_string(), "c1".to_string())]);
        step(&mut d, &seen(&["c4", "c3"], &[run("Deploy", "push", "c4", "success", 9)]), &prs, "tower", 2 * MIN);
        assert_eq!(d.passed, [("Deploy".to_string(), "c4".to_string())]);
    }

    /// #12 broke CI and #13 the deploy.
    fn two_breaks() -> ([Pr; 2], Seen) {
        let s = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "failure", 9), run("Deploy", "push", "c2", "success", 5), run("CI", "push", "c3", "failure", 9), run("CI", "push", "c2", "failure", 5), run("CI", "push", "c1", "success", 1)]);
        ([merged(12, "c2"), merged(13, "c3")], s)
    }

    /// Two checks broken by two merges: each PR's session is told of its
    /// own, each one's repair goes in while the other is still broken, and
    /// each goes its own way until it is repaired.
    #[test]
    fn two_breaks_of_two_merges_are_each_told_to_their_own_session() {
        let (prs, s) = two_breaks();
        let mut d = dev();
        let acts = looks(&mut d, &s, &prs, 1_000 * MIN, 45);
        let told = |k: &str| acts.iter().filter_map(|a| matches!(a, Act::Tell(x, _) if x == k).then(|| format!("{a:?}"))).collect::<Vec<_>>();
        let (a, b) = (told("o/app#12"), told("o/app#13"));
        assert!(acts.len() == 2 && a.len() == 1 && b.len() == 1, "{acts:?}");
        assert!(a[0].contains("CI fails since #12") && !a[0].contains("Deploy"), "{a:?}");
        assert!(b[0].contains("Deploy fails since #13") && !b[0].contains("CI fails"), "{b:?}");
        let other = Pr { state: "open".into(), session: "t5".into(), found_ms: 2_000 * MIN, ..merged(20, "") };
        let own = |k: &str| format!("t{}", number(k));
        assert_eq!(d.holds(&other, &own), "CI fails since #12 and Deploy fails since #13");
        for mends in [Pr { session: "t13".into(), ..other.clone() }, Pr { title: "Repair the deploy after #13".into(), ..other.clone() }, Pr { head: "revert-13-feat-13".into(), ..other.clone() }, Pr { session: "t12".into(), ..other.clone() }] {
            assert_eq!(d.holds(&mends, &own), "", "{mends:?}");
        }
        // Nobody repairs either: each is reverted, being the only commit since its check passed.
        assert_eq!(step(&mut d, &s, &prs, "tower", 1_045 * MIN), [Act::Revert("o/app#12".into()), Act::Revert("o/app#13".into())]);
        // The deploy passes again: that one is over and its PR stays, the other goes on.
        let s = seen(&["c4", "c3", "c2"], &[run("Deploy", "push", "c4", "success", 20), run("CI", "push", "c4", "failure", 20), run("CI", "push", "c2", "failure", 5)]);
        let acts = step(&mut d, &s, &prs, "tower", 1_046 * MIN);
        assert!(acts.iter().any(|a| matches!(a, Act::Tell(k, t) if k == "o/app#13" && t.contains("works again") && t.contains("CI fails since #12"))), "{acts:?}");
        assert_eq!(lines(&d.broken), "CI fails since #12");
        assert_eq!(d.kept.iter().map(|k| k.pr.as_str()).collect::<Vec<_>>(), ["o/app#13"]);
    }

    /// A second check that fails since the same PR: its session hears of it too, once.
    #[test]
    fn another_check_of_the_same_pr_is_told_to_its_session() {
        let prs = [merged(12, "c2")];
        let (deploy, ci) = ([run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)], [run("CI", "push", "c2", "failure", 8), run("CI", "push", "c1", "success", 1)]);
        let mut d = dev();
        looks(&mut d, &seen(&["c2", "c1"], &deploy), &prs, 1_000 * MIN, 3);
        let acts = looks(&mut d, &seen(&["c2", "c1"], &[deploy, ci].concat()), &prs, 1_003 * MIN, 3);
        assert!(matches!(&acts[..], [Act::Tell(k, t)] if k == "o/app#12" && t.contains("CI fails on dev of o/app too")), "{acts:?}");
        assert_eq!(lines(&d.broken), "Deploy and CI fail since #12");
    }

    /// What `seen` shows, with ids for the workflows and the files dev has now.
    fn with_files(commits: &[&str], runs: &[(Value, u64)], files: Value) -> Seen {
        let list: Vec<(&str, Value)> = commits.iter().map(|c| (*c, json!([]))).collect();
        let runs: Vec<Value> = runs.iter().cloned().map(|(mut r, id)| { r["workflow_id"] = json!(id); r }).collect();
        let mut c = self::commits(&list);
        if files != json!("not said") {
            c["data"]["repository"]["workflows"] = files;
        }
        read(&c, &json!({ "workflow_runs": runs }), "dev").unwrap()
    }

    /// The broken check's workflow was taken out of dev: it never passes
    /// again, so it holds nothing, once GitHub's list of the files says so.
    /// With no such list, or an answer with errors in it, it stays broken.
    #[test]
    fn a_broken_check_whose_workflow_is_gone_clears_by_itself() {
        let prs = [merged(12, "c2")];
        let fails = [(run("Deploy", "push", "c2", "failure", 5), 7), (run("Deploy", "push", "c1", "success", 1), 7)];
        let files = |names: &[&str]| json!({ "entries": names.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>() });
        let mut broken = dev();
        step(&mut broken, &with_files(&["c2", "c1"], &fails, files(&["deploy.yml"])), &prs, "tower", 1_000 * MIN);
        assert_eq!(lines(&broken.broken), "Deploy fails since #12");
        for (what, list, over) in [("another file there", files(&["ci.yml"]), true), ("no such folder any more", Value::Null, true), ("still there", files(&["ci.yml", "deploy.yml"]), false), ("not said", json!("not said"), false), ("never listed there: it runs from another branch's file", files(&["ci.yml"]), false)] {
            let mut d = broken.clone();
            if what.starts_with("never") {
                d.files.clear();
            }
            let acts = step(&mut d, &with_files(&["c3", "c2", "c1"], &fails, list.clone()), &prs, "tower", 1_001 * MIN);
            assert_eq!(d.broken.is_empty(), over, "{what}: {acts:?}");
            if over {
                assert!(matches!(&acts[..], [Act::Tell(k, t)] if k == "o/app#12" && t.contains("Deploy is gone from dev, workflow and all")), "{what}: {acts:?}");
                assert!(d.stays(&Pr { head: "revert-12-feat-12".into(), ..merged(30, "") }).unwrap().contains("Deploy is gone from dev"));
                // And what it said last starts nothing again.
                assert!(looks(&mut d, &with_files(&["c3", "c2", "c1"], &fails, list), &prs, 1_002 * MIN, 5).is_empty() && d.broken.is_empty(), "{what}");
            }
        }
        let mut c = commits(&[("c3", json!([]))]);
        (c["data"]["repository"]["workflows"], c["errors"]) = (Value::Null, json!([{ "message": "something went wrong" }]));
        assert_eq!(read(&c, &json!({}), "dev").unwrap().files, None);
        // What a host says of a commit (a build of theirs) has no file: never gone.
        assert!(!with_files(&["c3"], &[], Value::Null).gone("", &["ci.yml".into()]));
    }

    /// Renamed, it is the same check: still broken under its new name, and repaired by it.
    #[test]
    fn a_broken_check_that_was_renamed_is_the_same_one() {
        let prs = [merged(12, "c2")];
        let before = [(run("Deploy", "push", "c2", "failure", 5), 7), (run("Deploy", "push", "c1", "success", 1), 7)];
        let mut d = dev();
        step(&mut d, &with_files(&["c2", "c1"], &before, json!("not said")), &prs, "tower", 1_000 * MIN);
        for (end, left) in [("failure", "Deploy dev fails since #12"), ("success", "")] {
            let runs = [vec![(run("Deploy dev", "push", "c3", end, 9), 7)], before.to_vec()].concat();
            step(&mut d, &with_files(&["c3", "c2", "c1"], &runs, json!("not said")), &prs, "tower", 1_001 * MIN);
            assert_eq!(lines(&d.broken), left);
        }
        // Renamed after somebody said that it is fine: it still is, and what it passed at stays known.
        let mut d = dev();
        step(&mut d, &with_files(&["c2", "c1"], &before, json!("not said")), &prs, "tower", 1_000 * MIN);
        d.leave("o/app#12", "the user said so", 1_000 * MIN);
        let runs = [vec![(run("Deploy dev", "push", "c3", "failure", 9), 7)], before.to_vec()].concat();
        let acts = step(&mut d, &with_files(&["c3", "c2", "c1"], &runs, json!("not said")), &[merged(12, "c2"), merged(13, "c3")], "tower", 1_001 * MIN);
        assert!(acts.is_empty() && d.broken.is_empty(), "{acts:?}");
        assert!(d.fine[0].0 == "Deploy dev" && d.passed.iter().all(|(c, _)| c == "Deploy dev"), "{:?} {:?}", d.fine, d.passed);
    }

    /// Dev worked again with it in, and then another check fails since the
    /// same PR: what reverts it may go in once more, unless somebody said it stays.
    #[test]
    fn a_pr_that_breaks_dev_once_more_can_be_reverted_again() {
        let prs = [merged(12, "c2")];
        let deploy = |end: &str| [run("Deploy", "push", "c2", end, 5), run("Deploy", "push", "c1", "success", 1)];
        let back = Pr { state: "open".into(), head: "revert-12-feat-12".into(), ..merged(30, "") };
        for said in [false, true] {
            let mut d = dev();
            step(&mut d, &seen(&["c2", "c1"], &deploy("failure")), &prs, "tower", 1_000 * MIN);
            assert_eq!(d.stays(&back), None);
            if said {
                d.leave("o/app#12", "the user said so", 1_001 * MIN);
            }
            step(&mut d, &seen(&["c2", "c1"], &deploy("success")), &prs, "tower", 1_001 * MIN);
            assert!(d.stays(&back).is_some());
            let ci = [deploy("success").to_vec(), vec![run("CI", "push", "c2", "failure", 8), run("CI", "push", "c1", "success", 1)]].concat();
            step(&mut d, &seen(&["c2", "c1"], &ci), &prs, "tower", 1_002 * MIN);
            assert_eq!((lines(&d.broken).as_str(), d.stays(&back).is_some(), d.holds(&back, &t12).as_str()), ("CI fails since #12", said, ""));
        }
    }

    /// The tower's revert breaks another check: reverting that would bring back what it took out.
    #[test]
    fn a_revert_is_never_reverted_by_the_tower() {
        let back = Pr { head: "revert-12-feat-12".into(), title: "Revert \"Change 12\" (#12)".into(), ..merged(30, "c3") };
        let s = seen(&["c3", "c2"], &[run("CI", "push", "c3", "failure", 9), run("CI", "push", "c2", "success", 5)]);
        let acts = looks(&mut dev(), &s, &[merged(12, "c2"), back], 1_000 * MIN, 60);
        assert!(matches!(&acts[..], [Act::Tell(a, _), Act::Hand(b, _)] if a == "o/app#30" && b == "o/app#30"), "{acts:?}");
    }

    #[test]
    fn what_takes_a_pr_back_is_known_by_its_branch_or_its_title() {
        let pr = |head: &str, title: &str| Pr { head: head.into(), title: title.into(), ..merged(30, "") };
        for (head, title, yes) in [
            ("revert-12-feat-12", "Back to the old cart", true),
            ("undo-cart", "Revert \"Show the total\" (#12)", true),
            ("revert-120-feat", "Revert \"x\" (#120)", false),
            // The one that brings it back again.
            ("revert-30-revert-12-feat-12", "Revert \"Revert \"Show the total\" (#12)\"", false),
            ("fix-cart", "Repair the cart after #12", false),
        ] {
            assert_eq!(reverts("o/app#12", &pr(head, title)), yes, "{head}, {title}");
        }
        assert!(!reverts("o/api#12", &pr("revert-12-feat-12", "")), "another repo's");
    }

    fn own_revert(commit: &str, merged_min: u64) -> Pr {
        Pr { head: "revert-12-feat-12".into(), title: "Revert \"Change 12\" (#12)".into(), session: "t12".into(), found_ms: (merged_min - 20) * MIN, merged_ms: Some(merged_min * MIN), closed_ms: Some(merged_min * MIN), ..merged(30, commit) }
    }

    /// Told to repair it or to revert it, its session reverted it: in at
    /// minute 40, and dev's deploy of that takes ten minutes.
    #[test]
    fn a_sessions_own_revert_that_is_in_and_deploys_is_waited_for() {
        let mut bad = vec![];
        for sure in [true, false] {
            let before: &[&str] = if sure { &["c2", "c1"] } else { &["c2", "cafe1234", "c1"] };
            let runs = [run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)];
            let mut d = dev();
            looks(&mut d, &seen(before, &runs), &[merged(12, "c2")], 1_000 * MIN, 41);
            assert_eq!((d.broken[0].sure, d.broken[0].state.as_str()), (sure, "asked"));
            let after: Vec<&str> = std::iter::once("c3").chain(before.iter().copied()).collect();
            let prs = [merged(12, "c2"), own_revert("c3", 1_041)];
            let acts = looks(&mut d, &seen(&after, &runs), &prs, 1_041 * MIN, 10);
            bad.extend((!acts.is_empty()).then_some(sure));
            // And once it is deployed: over.
            let done = [run("Deploy", "push", "c3", "success", 50), runs[0].clone(), runs[1].clone()];
            step(&mut d, &seen(&after, &done), &prs, "tower", 1_052 * MIN);
            assert!(d.broken.is_empty());
        }
        assert!(bad.is_empty(), "something was done under a revert that is in: sure {bad:?}");
    }

    /// Between two looks (the Mac slept) it passed with #12 in it, and
    /// failed again after that: at a later commit, or at the same one by night.
    #[test]
    fn it_passed_with_it_in_while_the_mac_slept_and_fails_again() {
        let mut bad = vec![];
        let first = [run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)];
        let mac = |n: u64, c: &str| Pr { merged_by: Some("mac".into()), session: String::new(), ..merged(n, c) };
        let prs = [merged(12, "c2"), mac(13, "c3"), mac(14, "c4")];
        let later = [run("Deploy", "push", "c4", "failure", 40), run("Deploy", "push", "c3", "success", 30), first[0].clone(), first[1].clone()];
        let night = [run("Deploy", "push", "c2", "success", 20), run("Deploy", "schedule", "c2", "failure", 50), first[1].clone()];
        for (what, now) in [("a later merge, the user's own", seen(&["c4", "c3", "c2", "c1"], &later)), ("the same commit, by night", seen(&["c2", "c1"], &night))] {
            let mut fresh = dev();
            step(&mut fresh, &now, &prs, "tower", 1_500 * MIN);
            let mut d = dev();
            looks(&mut d, &seen(&["c2", "c1"], &first), &prs, 1_000 * MIN, 3);
            let acts = looks(&mut d, &now, &prs, 1_500 * MIN, 60);
            let reverts = acts.iter().filter(|a| matches!(a, Act::Revert(k) if k == "o/app#12")).count();
            assert!(fresh.broken.is_empty(), "{what}");
            bad.extend((reverts > 0 || !d.broken.is_empty()).then_some(what));
            assert!(matches!(&acts[..], [Act::Tell(k, t)] if k == "o/app#12" && t.contains("Deploy passed on dev with #12 in it") && !t.contains("works again")), "{what}: {acts:?}");
        }
        assert!(bad.is_empty(), "#12 is reverted for what isn't its doing: {bad:?}");
    }
}
