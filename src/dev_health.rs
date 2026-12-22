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
//! checks of a PR whose head is dev (a release) aren't dev's.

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
    /// A workflow's run (else its host's word on the commit): the two are
    /// asked apart, and don't reach back equally far.
    pub run: bool,
}

/// What GitHub shows of a dev branch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    /// Its commits, newest first, each the first parent of the one before:
    /// what it was at each merge, not the commits of the PRs merged.
    pub commits: Vec<String>,
    /// Those of commits further back too, for the workflows' runs.
    pub verdicts: Vec<Verdict>,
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
    /// It didn't, and others like it did run further back: it is new since
    /// the first of `from`. Neither: it may have failed for longer than is seen.
    pub new: bool,
}

/// `gh api graphql` for dev's commits and what its host says of each.
pub const QUERY: &str = "query($o:String!,$n:String!,$b:String!){repository(owner:$o,name:$n){ref(qualifiedName:$b){target{... on Commit{history(first:100){nodes{oid parents(first:1){nodes{oid}} statusCheckRollup{contexts(first:40){nodes{__typename ... on CheckRun{name status conclusion completedAt detailsUrl checkSuite{workflowRun{event}}} ... on StatusContext{context state createdAt targetUrl}}}}}}}}}}}";

/// What GitHub said (`actions/runs?branch=<dev>`, and after it `QUERY`: so a
/// run at a commit not among those is at an older one) as `Seen`; None: it
/// named no such branch.
pub fn read(commits: &Value, runs: &Value, dev: &str) -> Option<Seen> {
    let nodes = commits["data"]["repository"]["ref"]["target"]["history"]["nodes"].as_array().filter(|n| !n.is_empty())?;
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let ms = |v: &Value| v.as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0);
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
                Verdict { check: s(&x["context"]), sha: sha.clone(), ok, url: s(&x["targetUrl"]), at_ms: ms(&x["createdAt"]), run: false }
            } else if x["checkSuite"]["workflowRun"].is_null() {
                let Some(ok) = verdict(s(&x["status"]).as_str(), s(&x["conclusion"]).as_str()) else { continue };
                Verdict { check: s(&x["name"]), sha: sha.clone(), ok, url: s(&x["detailsUrl"]), at_ms: ms(&x["completedAt"]), run: false }
            } else {
                continue;
            };
            seen.verdicts.push(v);
        }
        next = Some(s(&c["parents"]["nodes"][0]["oid"]));
        seen.commits.push(sha);
    }
    for r in runs["workflow_runs"].as_array().into_iter().flatten().filter(|r| r["head_branch"] == dev) {
        let (name, path) = (s(&r["name"]), s(&r["path"]));
        if !devs_own(r["event"].as_str().unwrap_or(""), &name, &path) {
            continue;
        }
        if let Some(ok) = verdict(s(&r["status"]).as_str(), s(&r["conclusion"]).as_str()) {
            seen.verdicts.push(Verdict { check: name, sha: s(&r["head_sha"]), ok, url: s(&r["html_url"]), at_ms: ms(&r["updated_at"]), run: true });
        }
    }
    seen.verdicts.retain(|v| !v.check.is_empty() && !v.sha.is_empty());
    Some(seen)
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

    /// What fails on it now.
    pub fn failing(&self) -> Vec<Failing> {
        let mut checks: Vec<&str> = self.verdicts.iter().map(|v| v.check.as_str()).collect();
        checks.sort();
        checks.dedup();
        checks
            .into_iter()
            .filter_map(|c| {
                let all = self.of(c);
                let failed = all.iter().take_while(|(_, v)| !v.ok).last()?;
                let passed = all.iter().find(|(_, v)| v.ok).map(|(i, _)| *i);
                let new = passed.is_none() && self.verdicts.iter().any(|v| v.run == failed.1.run && self.at(&v.sha) > failed.0);
                Some(Failing { check: c.into(), url: all[0].1.url.clone(), from: self.commits[failed.0..passed.unwrap_or(if new { failed.0 + 1 } else { self.commits.len() })].to_vec(), passed: passed.is_some(), new })
            })
            .collect()
    }

    /// Whether dev, where `check` last ran, had commit `sha` in it.
    fn ran_with(&self, check: &str, sha: &str) -> bool {
        self.commits.iter().any(|c| c == sha) && self.of(check).first().is_some_and(|(ran, _)| *ran <= self.at(sha))
    }
}

/// What the tower's merges broke on a dev.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Broken {
    /// The checks that fail since then.
    pub checks: Vec<String>,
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
    /// How long it has been so while the tower looked (a Mac asleep doesn't
    /// count), and how long in this state.
    pub waited_ms: u64,
    pub state_ms: u64,
    /// The user's decision about it, once raised.
    pub card: String,
}

/// A dev branch the tower merged into.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dev {
    pub repo: String,
    pub base: String,
    pub looked_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken: Option<Broken>,
    /// Failing checks the user, or a tower, said hold nothing (`tower dev
    /// ok`), with why: until they pass again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fine: Vec<(String, String)>,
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
/// (One its session opened since counts too: `Dev::holds`.)
pub fn repairs(b: &Broken, pr: &Pr) -> bool {
    if pr.open() && crate::into_dev::adapters(pr).contains(&b.pr) {
        return true;
    }
    let Some((repo, n)) = b.pr.rsplit_once('#') else { return false };
    let names = pr.title.split(|c: char| !(c.is_alphanumeric() || c == '#')).any(|w| w == format!("#{n}"));
    pr.repo == repo && pr.key() != b.pr && (pr.key() == b.revert || pr.head.starts_with(&format!("revert-{n}-")) || pr.found_ms >= b.since_ms && names)
}

impl Dev {
    /// Whether it is time to look at it: `merged_ms`, the tower's last merge
    /// into it. Every minute for the first half hour and while it is broken,
    /// then less often.
    pub fn due(&self, merged_ms: u64, now: u64) -> bool {
        let every = match now.saturating_sub(merged_ms) {
            _ if self.broken.is_some() => 60_000,
            0..1_800_000 => 60_000,
            1_800_000..10_800_000 => 5 * 60_000,
            WATCH_MS.. => return false,
            _ => 15 * 60_000,
        };
        now.saturating_sub(self.looked_ms) >= every
    }

    /// What fails on it holds nothing any more, until it passes again: what it was.
    pub fn leave(&mut self, why: &str) -> Broken {
        let b = self.broken.take().unwrap_or_default();
        self.fine.extend(b.checks.iter().map(|c| (c.clone(), why.to_string())));
        b
    }

    /// Why `pr` isn't merged into it now; empty: it may be.
    pub fn holds(&self, pr: &Pr, session: &str) -> String {
        match &self.broken {
            Some(b) if !(repairs(b, pr) || !session.is_empty() && pr.session == session && pr.found_ms >= b.since_ms) => b.line(),
            _ => String::new(),
        }
    }
}

impl Broken {
    /// "Deploy fails since #12".
    pub fn line(&self) -> String {
        let n = self.pr.rsplit_once('#').map(|(_, n)| n).unwrap_or("");
        format!("{} fail{} since #{n}", self.checks.join(" and "), if self.checks.len() == 1 { "s" } else { "" })
    }

    fn to(&mut self, state: &str) {
        (self.state, self.state_ms) = (state.into(), 0);
    }
}

/// What a look at dev `d` changes, and what is to be done: `prs`, every PR
/// the tower knows; `tower`, its command.
pub fn step(d: &mut Dev, seen: &Seen, prs: &[Pr], tower: &str, now: u64) -> Vec<Act> {
    let passed = now.saturating_sub(d.looked_ms).min(2 * 60_000);
    d.looked_ms = now;
    d.fine.retain(|(c, _)| seen.passes(c) != Some(true));
    let ours = |sha: &str| prs.iter().find(|p| p.repo == d.repo && p.merged_by.as_deref() == Some("tower") && p.merge_commit == sha);
    // What fails since a merge of the tower's.
    let new: Vec<(Failing, Vec<&Pr>)> = seen
        .failing()
        .into_iter()
        // Red for as long as is seen: from before any merge of the tower's, for all it knows.
        .filter(|f| (f.passed || f.new) && !d.fine.iter().any(|(c, _)| *c == f.check))
        .map(|f| {
            let from = f.from.iter().filter_map(|c| ours(c)).collect::<Vec<_>>();
            (f, from)
        })
        .filter(|(_, from)| !from.is_empty())
        .collect();
    let mut acts = vec![];
    let find = |k: &str| prs.iter().find(|p| p.key() == k);
    match &mut d.broken {
        None => {
            let Some((f, from)) = new.first() else { return acts };
            // The one whose own commit it first failed at, else the newest of them.
            let pr = from.iter().find(|p| f.from.first() == Some(&p.merge_commit)).unwrap_or(&from[0]);
            // What else came in between, the tower's or not.
            let named = |c: &String| prs.iter().find(|p| p.repo == d.repo && p.merge_commit == *c).map(|p| p.key()).unwrap_or_else(|| format!("commit {}", c.chars().take(7).collect::<String>()));
            let mut b = Broken {
                checks: new.iter().map(|(f, _)| f.check.clone()).collect(),
                url: f.url.clone(),
                pr: pr.key(),
                others: f.from.iter().filter(|c| **c != pr.merge_commit).map(named).collect(),
                sure: f.passed && f.from.len() == 1,
                since_ms: now,
                ..Default::default()
            };
            b.to("asked");
            acts.push(Act::Tell(b.pr.clone(), told(&b, pr, tower)));
            d.broken = Some(b);
        }
        Some(b) => {
            (b.waited_ms, b.state_ms) = (b.waited_ms + passed, b.state_ms + passed);
            for (f, _) in &new {
                if !b.checks.contains(&f.check) {
                    b.checks.push(f.check.clone());
                }
            }
            b.checks.retain(|c| seen.passes(c) != Some(true));
            if b.checks.is_empty() {
                let b = d.broken.take().unwrap_or_default();
                if !b.card.is_empty() {
                    acts.push(Act::Settle(b.card.clone()));
                }
                if b.state != "asked" || b.waited_ms > 0 {
                    acts.push(Act::Tell(b.pr.clone(), format!("[tower] {} of {} works again since the break after {}: the tower merges into it again. Nothing more to do for it.", d.base, d.repo, b.pr)));
                }
                return acts;
            }
            let session = find(&b.pr).map(|p| p.session.clone()).unwrap_or_default();
            let all: Vec<&Pr> = prs.iter().filter(|p| p.repo == d.repo && p.base == d.base && (repairs(b, p) || !session.is_empty() && p.session == session && p.found_ms >= b.since_ms)).collect();
            let open = all.iter().any(|p| p.open());
            // A repair that is in, and it fails there too.
            let failed = all.iter().find(|p| p.state == "merged" && b.checks.iter().any(|c| seen.ran_with(c, &p.merge_commit)));
            let why = match b.state.as_str() {
                "handed" => None,
                _ if open => None,
                _ if failed.is_some() => failed.map(|p| format!("{} is in, and it still fails", p.key())),
                "asked" if b.state_ms >= FIX_MS && b.sure => {
                    b.to("reverting");
                    acts.push(Act::Revert(b.pr.clone()));
                    None
                }
                "asked" if b.state_ms >= FIX_MS => Some(format!("no PR that repairs it in {} minutes, and it may not be that PR's doing{}", FIX_MS / 60_000, if b.others.is_empty() { format!(": the check never ran on {} before", d.base) } else { String::new() })),
                // Decided, and the daemon stopped before it was opened (one that is open already is taken up).
                "reverting" if b.revert.is_empty() => {
                    acts.push(Act::Revert(b.pr.clone()));
                    None
                }
                "reverting" if find(&b.revert).is_some_and(|p| p.state == "closed") => Some(format!("{}, which reverted it, was closed", b.revert)),
                _ => None,
            };
            if let Some(why) = why {
                acts.push(hand(b, &d.repo, &d.base, &why, tower));
            }
            if b.card.is_empty() && b.waited_ms >= USER_MS {
                let n = b.pr.rsplit_once('#').map(|(_, n)| n).unwrap_or("").to_string();
                let how = match (b.state.as_str(), b.revert.as_str()) {
                    ("reverting", r) if !r.is_empty() => format!("{r} reverts it and isn't in yet."),
                    ("asked", _) => "Its session is on a fix that isn't in yet.".into(),
                    _ => "Its space's tower is on it.".into(),
                };
                let also = if b.others.is_empty() { String::new() } else { format!(" Merged in the same stretch: {}.", b.others.join(", ")) };
                acts.push(Act::Raise(
                    b.pr.clone(),
                    format!("{} of {} has been broken for two hours, since PR #{n}", d.base, d.repo),
                    format!("{} on {}. {how}{also} The tower merges nothing else into it until it works again. {}", b.line(), d.base, b.url),
                ));
            }
        }
    }
    acts
}

/// Its space's tower has it from here.
pub fn hand(b: &mut Broken, repo: &str, base: &str, why: &str, tower: &str) -> Act {
    b.to("handed");
    let n = b.pr.rsplit_once('#').map(|(_, n)| n).unwrap_or("").to_string();
    let others = if b.others.is_empty() { String::new() } else { format!(" Merged in the same stretch, so it may be one of these: {}.", b.others.join(", ")) };
    Act::Hand(
        b.pr.clone(),
        format!(
            "{base} of {repo} is broken: {} ({}), a PR the tower merged. {why}.{others} Hand it to a session of the space: find out what broke it and repair it in a PR into {base} with \"#{n}\" in its title, which goes in ahead of everything else. When it isn't a PR's doing (a service that is down, a check that fails now and then), run that check again; when it needs no repair, say why: {tower} dev ok {repo} \"<why>\". Until then the tower merges nothing else into it.",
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
        let f = s.failing();
        assert_eq!(f.iter().find(|f| f.check == "Vercel").unwrap(), &Failing { check: "Vercel".into(), url: "https://vercel.com/x".into(), from: vec!["c3".into(), "c2".into()], passed: true, new: false });
        assert!(read(&json!({ "data": { "repository": { "ref": null } } }), &runs, "dev").is_none());
    }

    /// A run repeated at the same commit counts as its last one.
    #[test]
    fn a_check_run_again_counts_as_its_last_run() {
        let s = seen(&["c2", "c1"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c2", "success", 9), run("Deploy", "push", "c1", "success", 1)]);
        assert!(s.failing().is_empty());
    }

    #[test]
    fn a_check_that_passed_before_the_towers_merge_and_fails_since_is_told_to_its_session_once() {
        let (mut d, prs) = (dev(), [merged(12, "c2"), merged(11, "c1")]);
        let fails = seen(&["c2", "c1", "c0"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "success", 1)]);
        let acts = looks(&mut d, &fails, &prs, 1_000 * MIN, 10);
        let [Act::Tell(to, text)] = &acts[..] else { panic!("{acts:?}") };
        assert_eq!(to, "o/app#12");
        assert!(text.contains("Deploy fails since #12") && text.contains("actions/runs/5") && text.contains("gh pr revert 12 --repo o/app") && text.contains("in 45 minutes the tower opens the one that reverts yours"), "{text}");
        let b = d.broken.clone().unwrap();
        assert_eq!((b.pr.as_str(), b.others.len(), b.sure, b.state.as_str()), ("o/app#12", 0, true, "asked"));
        // It holds what goes into that dev, but not its repair.
        let other = Pr { session: "t5".into(), found_ms: 2_000 * MIN, ..merged(20, "") };
        assert_eq!(d.holds(&other, "t12"), "Deploy fails since #12");
        assert_eq!(d.holds(&Pr { session: "t12".into(), ..other.clone() }, "t12"), "", "its session's, opened since");
        assert_ne!(d.holds(&Pr { session: "t12".into(), found_ms: 5, ..other.clone() }, "t12"), "", "its session's, from before the break");
        assert_eq!(d.holds(&Pr { title: "Repair the deploy after #12".into(), ..other.clone() }, "t12"), "");
        assert_ne!(d.holds(&Pr { title: "Follow-up to #120".into(), ..other.clone() }, "t12"), "");
        assert_eq!(d.holds(&Pr { head: "revert-12-feat-12".into(), ..other }, "t12"), "");
        // It passes at a later commit: over, and said.
        let works = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "success", 20), run("Deploy", "push", "c2", "failure", 5)]);
        let acts = step(&mut d, &works, &prs, "tower", 1_020 * MIN);
        assert!(matches!(&acts[..], [Act::Tell(_, t)] if t.contains("works again")), "{acts:?}");
        assert!(d.broken.is_none());
    }

    #[test]
    fn what_failed_before_the_merge_or_came_with_someone_elses_isnt_the_towers_break() {
        // It fails since c1, before the tower's merge c2.
        let s = seen(&["c2", "c1", "c0"], &[run("Deploy", "push", "c2", "failure", 5), run("Deploy", "push", "c1", "failure", 3), run("Deploy", "push", "c0", "success", 1)]);
        let mut d = dev();
        assert!(step(&mut d, &s, &[merged(12, "c2")], "tower", MIN).is_empty() && d.broken.is_none());
        // The user's own merge.
        let mac = Pr { merged_by: Some("mac".into()), ..merged(11, "c1") };
        assert!(step(&mut d, &s, &[mac, merged(12, "c2")], "tower", 2 * MIN).is_empty() && d.broken.is_none());
        // Still running, or nothing seen of it: nothing.
        for runs in [vec![run("Deploy", "push", "c2", "", 5)], vec![]] {
            assert!(step(&mut d, &seen(&["c2", "c1"], &runs), &[merged(12, "c2")], "tower", 3 * MIN).is_empty() && d.broken.is_none());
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
        assert!(!d.broken.unwrap().sure);
    }

    /// Red for as long as GitHub shows: not the merge's at the edge of what is seen.
    #[test]
    fn a_check_red_for_longer_than_is_seen_blames_nobody() {
        let s = seen(&["c3", "c2", "c1"], &[run("Deploy", "push", "c3", "failure", 9), run("Deploy", "push", "c2", "failure", 5)]);
        let mut d = dev();
        assert!(step(&mut d, &s, &[merged(12, "c2")], "tower", MIN).is_empty() && d.broken.is_none());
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
        assert_eq!(d.holds(&half, "t12"), "");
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
        d.broken.as_mut().unwrap().revert = "o/app#30".into();
        // The revert is open: waited for, and the user has a card after two hours.
        let revert = |state: &str| Pr { state: state.into(), head: "revert-12-feat-12".into(), merge_commit: if state == "merged" { "c3".into() } else { String::new() }, ..merged(30, "") };
        let with = [prs[0].clone(), revert("open")];
        let acts = looks(&mut d, &fails, &with, 1_046 * MIN, 75);
        let [Act::Raise(k, title, detail)] = &acts[..] else { panic!("{acts:?}") };
        assert_eq!((k.as_str(), title.as_str()), ("o/app#12", "dev of o/app has been broken for two hours, since PR #12"));
        assert!(detail.contains("o/app#30 reverts it and isn't in yet") && detail.contains("nothing else"), "{detail}");
        d.broken.as_mut().unwrap().card = "d7".into();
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
        assert_eq!(d.broken.unwrap().waited_ms, 2 * MIN);
    }

    /// The check never ran on dev before that merge, as far as GitHub shows:
    /// the PR isn't reverted on that, its space's tower looks.
    #[test]
    fn a_check_with_no_pass_before_is_never_reverted_for() {
        let fails = seen(&["c2", "c1"], &[run("Deploy functions", "workflow_dispatch", "c2", "failure", 5), run("CI", "push", "c1", "success", 1)]);
        let mut d = dev();
        let acts = looks(&mut d, &fails, &[merged(12, "c2")], 1_000 * MIN, 60);
        assert!(matches!(&acts[..], [Act::Tell(_, a), Act::Hand(_, b)] if a.contains("your space's tower takes it") && b.contains("may not be that PR's doing: the check never ran on dev before")), "{acts:?}");
    }

    #[test]
    fn a_dev_is_looked_at_often_after_a_merge_and_less_and_less_later() {
        let at = |since: u64, looked: u64| Dev { looked_ms: 10_000 * MIN - looked * MIN, ..dev() }.due((10_000 - since) * MIN, 10_000 * MIN);
        assert_eq!([at(5, 1), at(60, 1), at(60, 5), at(600, 5), at(600, 15)], [true, false, true, false, true]);
        assert!(!Dev::default().due(0, WATCH_MS), "a week after the last merge");
        assert!(Dev { broken: Some(Broken::default()), ..dev() }.due(0, WATCH_MS), "but while it is broken");
    }
}
