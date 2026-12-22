//! Looks at the devs the tower merged into and does what is to be done when
//! one is broken (`crate::dev_health`): the PR's session told, the PR that
//! reverts it opened, its space's tower or the user asked. Kept in
//! `dev-health.json`, so a restart goes on where it was.

use super::automerge::Aftercare;
use crate::dev_health::{self as health, Act, Dev, Seen};
use crate::prs::{Pr, Prs};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

/// Who a PR that reverts one is tracked as: (address, name).
pub type Owner = dyn Fn(&Pr) -> Option<(String, String)> + Send + Sync;

#[derive(Clone)]
pub struct DevWatch {
    prs: Prs,
    path: PathBuf,
    devs: Arc<Mutex<Vec<Dev>>>,
    after: Aftercare,
    /// The session of a PR, else its space's tower.
    owner: Arc<Owner>,
}

fn gh(bin: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(bin).args(args).stdin(Stdio::null()).output().with_context(|| format!("running {}", bin.display()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("gh failed"));
    }
    crate::prs::answered(bin);
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What GitHub shows of `base` of `repo` now.
fn look(bin: &Path, repo: &str, base: &str) -> Result<Seen> {
    let (owner, name) = repo.split_once('/').context("no owner/repo")?;
    let runs = gh(bin, &["api", &format!("repos/{repo}/actions/runs?branch={base}&per_page=60&exclude_pull_requests=true")])?;
    let commits = gh(bin, &["api", "graphql", "-f", &format!("query={}", health::QUERY), "-f", &format!("o={owner}"), "-f", &format!("n={name}"), "-f", &format!("b=refs/heads/{base}")])?;
    let (commits, runs): (Value, Value) = (serde_json::from_str(&commits)?, serde_json::from_str(&runs)?);
    health::read(&commits, &runs, base).with_context(|| format!("GitHub shows no commits of {base}"))
}

/// The PR that reverts `pr`: one open already (`revert-<n>-…`, its session
/// may have made it), else a new one (`gh pr revert`). Its number.
fn revert(bin: &Path, pr: &Pr, why: &str) -> Result<u64> {
    let mine = format!("revert-{}-", pr.number);
    if let Some((n, _)) = crate::prs::open_heads(bin, &pr.repo)?.into_iter().find(|(_, h)| h.starts_with(&mine)) {
        return Ok(n);
    }
    let body = format!("Reverts {}.\n\n{why}", pr.key());
    let title = format!("Revert \"{}\" (#{})", pr.title.trim(), pr.number);
    let out = gh(bin, &["pr", "revert", &pr.number.to_string(), "--repo", &pr.repo, "--title", &title, "--body", &body])?;
    out.split_whitespace().rev().find_map(crate::reviews::pr_of).map(|(_, n)| n).with_context(|| format!("gh didn't say which PR it opened: {}", out.trim()))
}

impl DevWatch {
    pub fn open(prs: Prs, path: PathBuf, after: Aftercare, owner: impl Fn(&Pr) -> Option<(String, String)> + Send + Sync + 'static) -> DevWatch {
        let devs = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        DevWatch { prs, path, devs: Arc::new(Mutex::new(devs)), after, owner: Arc::new(owner) }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Dev>> {
        self.devs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, devs: &[Dev]) {
        let tmp = self.path.with_extension("json.new");
        let kept = serde_json::to_vec_pretty(devs).map_err(anyhow::Error::from).and_then(|b| Ok(std::fs::write(&tmp, b).and_then(|_| std::fs::rename(&tmp, &self.path))?));
        if let Err(e) = kept {
            eprintln!("[dev] {} wasn't written: {e:#}", self.path.display());
        }
    }

    /// The devs the tower merged into, each with when it last did.
    fn merged_into(&self) -> Vec<(String, String, u64)> {
        let mut out: Vec<(String, String, u64)> = vec![];
        for p in self.prs.list().into_iter().filter(|p| p.merged_by.as_deref() == Some("tower") && crate::prscore::is_dev(&p.base)) {
            let at = p.merged_ms.or(p.closed_ms).unwrap_or(0);
            match out.iter_mut().find(|(r, b, _)| *r == p.repo && *b == p.base) {
                Some(x) => x.2 = x.2.max(at),
                None => out.push((p.repo.clone(), p.base.clone(), at)),
            }
        }
        out
    }

    /// Every dev whose look is due.
    pub fn tick(&self, now: u64) {
        let mut all = self.merged_into();
        for d in self.lock().iter().filter(|d| d.broken.is_some()) {
            if !all.iter().any(|(r, b, _)| *r == d.repo && *b == d.base) {
                all.push((d.repo.clone(), d.base.clone(), 0));
            }
        }
        for (repo, base, at) in all {
            let due = self.lock().iter().find(|d| d.repo == repo && d.base == base).is_none_or(|d| d.due(at, now)) && (now.saturating_sub(at) < health::WATCH_MS || self.broken(&repo, &base));
            if due {
                self.look(&repo, &base, now);
            }
        }
    }

    fn broken(&self, repo: &str, base: &str) -> bool {
        self.lock().iter().any(|d| d.repo == repo && d.base == base && d.broken.is_some())
    }

    /// Before the tower merges into `base` of `repo`: how it is right now,
    /// when a merge of the tower's there may still be running its checks.
    pub fn before_merge(&self, repo: &str, base: &str, now: u64) {
        if self.merged_into().iter().any(|(r, b, at)| r == repo && b == base && now.saturating_sub(*at) < health::WATCH_MS) {
            self.look(repo, base, now);
        }
    }

    fn look(&self, repo: &str, base: &str, now: u64) {
        let seen = match look(self.prs.gh(), repo, base) {
            Ok(s) => s,
            // Nothing learned: a dev taken for broken stays so, one for working too.
            Err(e) => {
                eprintln!("[dev] {base} of {repo} couldn't be looked at: {e:#}");
                return;
            }
        };
        self.users_word(repo, base);
        let prs = self.prs.list();
        let tower = crate::config::tower_bin().display().to_string();
        let mut d = {
            let mut all = self.lock();
            match all.iter().position(|d| d.repo == repo && d.base == base) {
                Some(i) => all[i].clone(),
                None => {
                    all.push(Dev { repo: repo.into(), base: base.into(), ..Default::default() });
                    all[all.len() - 1].clone()
                }
            }
        };
        let was = d.broken.clone();
        let mut acts: std::collections::VecDeque<Act> = health::step(&mut d, &seen, &prs, &tower, now).into();
        if let (Some(b), None) = (&d.broken, &was) {
            eprintln!("[dev] {base} of {repo} is broken: {} ({})", b.line(), b.url);
        }
        if was.is_some() && d.broken.is_none() {
            eprintln!("[dev] {base} of {repo} works again");
        }
        // Kept before anything is said, so a daemon that stops in between says nothing twice.
        self.keep(&d);
        while let Some(act) = acts.pop_front() {
            self.act(&mut d, act, &mut acts, &tower);
            self.keep(&d);
        }
    }

    /// The user answered on its card that what fails there doesn't matter.
    fn users_word(&self, repo: &str, base: &str) {
        let card = self.lock().iter().find(|d| d.repo == repo && d.base == base).and_then(|d| d.broken.as_ref()).map(|b| b.card.clone()).filter(|c| !c.is_empty());
        let Some(said) = card.and_then(|c| (self.after.answer)(&c)).filter(|a| a.starts_with(super::automerge::MERGE_ON)) else { return };
        let mut all = self.lock();
        if let Some(d) = all.iter_mut().find(|d| d.repo == repo && d.base == base) {
            eprintln!("[dev] {base} of {repo}: the user says \"{said}\"");
            d.leave("the user said so on its card");
        }
        self.save(&all);
    }

    fn keep(&self, d: &Dev) {
        let mut all = self.lock();
        if let Some(x) = all.iter_mut().find(|x| x.repo == d.repo && x.base == d.base) {
            *x = d.clone();
        }
        self.save(&all);
    }

    fn act(&self, d: &mut Dev, act: Act, more: &mut std::collections::VecDeque<Act>, tower: &str) {
        let (repo, base) = (d.repo.clone(), d.base.clone());
        match act {
            Act::Tell(k, text) => {
                let told = self.prs.get(&k).is_some_and(|p| (self.after.tell)(&p, &text));
                // Its session is gone: nobody there to repair it.
                if let Some(b) = d.broken.as_mut().filter(|b| !told && b.state == "asked") {
                    if b.sure {
                        (b.state, b.state_ms) = ("reverting".into(), 0);
                        more.push_back(Act::Revert(k));
                    } else {
                        more.push_back(health::hand(b, &repo, &base, "Its session has ended", tower));
                    }
                }
            }
            Act::Revert(k) => {
                let Some(b) = d.broken.as_mut() else { return };
                let opened = self.prs.get(&k).with_context(|| format!("{k} went from the store")).and_then(|pr| {
                    let why = format!("{} on {base} since that merge ({}).", b.line(), b.url);
                    let n = revert(self.prs.gh(), &pr, &why)?;
                    let (session, name) = (self.owner)(&pr).unwrap_or_else(|| (pr.session.clone(), pr.name.clone()));
                    let (r, _) = self.prs.track(&pr.repo, n, &session, &name, pr.space.as_deref())?;
                    Ok((pr, r))
                });
                match opened {
                    Ok((pr, r)) => {
                        b.revert = r.key();
                        eprintln!("[dev] {base} of {repo}: {} reverts {k}", r.key());
                        (self.after.tell)(&pr, &format!("[tower] The tower opened {} ({}): it reverts your PR #{}, since {} on {base} and no repair was there. It goes in once its reviewer agrees and its CI passes. Bring your change back in a new PR when it works.", r.key(), r.url, pr.number, b.line()));
                    }
                    Err(e) => more.push_back(health::hand(b, &repo, &base, &format!("The PR that reverts it couldn't be opened ({e:#})"), tower)),
                }
            }
            Act::Hand(k, text) => {
                if let Some(p) = self.prs.get(&k) {
                    (self.after.hand)(&p, &text);
                }
            }
            Act::Raise(k, title, detail) => {
                let card = self.prs.get(&k).and_then(|p| (self.after.raise_dev)(&p, &title, &detail));
                // Not in the queue: tried again at the next look.
                if let (Some(b), Some(id)) = (d.broken.as_mut(), card) {
                    b.card = id;
                }
            }
            Act::Settle(id) => (self.after.settle)(&id),
        }
    }

    /// Why `pr` isn't merged into its dev now; empty: it may be.
    pub fn holds(&self, pr: &Pr) -> String {
        let all = self.lock();
        let Some(d) = all.iter().find(|d| d.repo == pr.repo && d.base == pr.base) else { return String::new() };
        let session = d.broken.as_ref().and_then(|b| self.prs.get(&b.pr)).map(|p| p.session).unwrap_or_default();
        d.holds(pr, &session)
    }

    /// `tower dev [status]`, and `tower dev ok <repo> "<why>"`: what fails
    /// on it holds nothing, until it passes again.
    pub fn request(&self, action: &str, repo: &str, why: &str, now: u64) -> Result<Value> {
        let repo = repo.trim().trim_start_matches("https://github.com/").trim_end_matches('/');
        let named = |d: &Dev| repo.is_empty() || d.repo.eq_ignore_ascii_case(repo) || d.repo.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(repo));
        match action {
            "status" | "" => {}
            "ok" => {
                let mut all = self.lock();
                let why = why.trim();
                if repo.is_empty() || why.is_empty() {
                    bail!("tower dev ok <owner/repo> \"<why what fails there needs no repair>\"");
                }
                let broken: Vec<usize> = (0..all.len()).filter(|i| named(&all[*i]) && all[*i].broken.is_some()).collect();
                let [i] = broken[..] else {
                    bail!("{}", if broken.is_empty() { format!("no dev of {repo} is broken by a merge of the tower's") } else { format!("{repo} is more than one repo here: name it whole, owner/repo") });
                };
                let d = &mut all[i];
                let b = d.leave(why);
                d.looked_ms = now;
                eprintln!("[dev] {} of {}: {} holds nothing: {why}", d.base, d.repo, b.line());
                self.save(&all);
                drop(all);
                if !b.card.is_empty() {
                    (self.after.settle)(&b.card);
                }
            }
            a => bail!("tower dev status or ok, not {a:?}"),
        }
        let all = self.lock();
        Ok(json!(all.iter().filter(|d| named(d)).map(|d| json!({
            "repo": d.repo, "base": d.base, "works": d.broken.is_none(), "looked_ms": d.looked_ms,
            "broken": d.broken, "line": d.broken.as_ref().map(|b| b.line()),
            "holds_nothing": d.fine.iter().map(|(c, w)| json!({ "check": c, "why": w })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What GitHub shows of real devs, and what the watch makes of it: only
    /// looked at, nobody is told anything.
    /// `HERDER_TOWER_REPLAY=<a copy of prs.json> HERDER_TOWER_LIVE_DEVS="owner/repo …" cargo test devs_as_github_shows_them -- --ignored --nocapture`.
    #[test]
    #[ignore = "asks GitHub, about repos given at run time"]
    fn devs_as_github_shows_them() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("give {k}"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(var("HERDER_TOWER_REPLAY")).unwrap()).unwrap();
        let prs: Vec<Pr> = v["prs"].as_array().unwrap().iter().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect();
        for repo in var("HERDER_TOWER_LIVE_DEVS").split_whitespace() {
            let s = look(Path::new("gh"), repo, "dev").unwrap();
            let ours: Vec<&Pr> = prs.iter().filter(|p| p.repo == repo && p.base == "dev" && p.merged_by.as_deref() == Some("tower")).collect();
            let there = ours.iter().filter(|p| s.commits.contains(&p.merge_commit)).count();
            println!("\n{repo}: {} commits of dev, {} verdicts ({} of runs); {there} of the tower's {} merges among them", s.commits.len(), s.verdicts.len(), s.verdicts.iter().filter(|v| v.run).count(), ours.len());
            let mut checks: Vec<&str> = s.verdicts.iter().map(|v| v.check.as_str()).collect();
            checks.sort();
            checks.dedup();
            for c in checks {
                let ok = s.verdicts.iter().filter(|v| v.check == c && v.ok).count();
                println!("  {c}: {ok} passed, {} failed", s.verdicts.iter().filter(|v| v.check == c && !v.ok).count());
            }
            for f in s.failing() {
                println!("  fails now: {f:?}");
            }
            // As it stands, and as it would with every merge the tower's.
            let all: Vec<Pr> = prs.iter().cloned().map(|p| Pr { merged_by: Some("tower".into()), ..p }).collect();
            for (who, prs) in [("the tower's merges", &prs), ("were all merges the tower's", &all)] {
                let mut d = Dev { repo: repo.into(), base: "dev".into(), ..Default::default() };
                let acts = health::step(&mut d, &s, prs, "tower", 1);
                println!("  {who}: {}", d.broken.map(|b| format!("broken: {} (sure: {}) {acts:?}", b.line(), b.sure)).unwrap_or_else(|| "works".into()));
            }
        }
    }
}
