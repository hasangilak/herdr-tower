//! Looks at the devs the tower merged into and does what is to be done when
//! one is broken (`crate::dev_health`): the PR's session told, the PR that
//! reverts it opened, its space's tower or the user asked. A PR that would
//! take out what stays is closed. Kept in `dev-health.json`, so a restart
//! goes on where it was.

use super::automerge::Aftercare;
use crate::dev_health::{self as health, Act, Broken, Dev, Hold, Out, Seen};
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
    /// Whether the tower merges into dev as far as it may (`Reach::On`).
    on: Arc<dyn Fn() -> bool + Send + Sync>,
}

fn gh(bin: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(bin).args(args).stdin(Stdio::null()).output().with_context(|| format!("running {}", bin.display()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("gh failed"));
    }
    crate::prs::answered(bin);
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What GitHub shows of `base` of `repo` now. (The runs first: `health::read`.)
pub fn look(bin: &Path, repo: &str, base: &str) -> Result<Seen> {
    let (owner, name) = repo.split_once('/').context("no owner/repo")?;
    let runs = |path: &str| -> Result<Value> { Ok(serde_json::from_str(&gh(bin, &["api", &format!("repos/{repo}/actions/{path}branch={base}&exclude_pull_requests=true")])?)?) };
    let recent = runs("runs?per_page=60&")?;
    let commits: Value = serde_json::from_str(&gh(bin, &["api", "graphql", "-f", &format!("query={}", health::QUERY), "-f", &format!("o={owner}"), "-f", &format!("n={name}"), "-f", &format!("b=refs/heads/{base}"), "-f", &format!("w=refs/heads/{base}:.github/workflows")])?)?;
    let mut seen = health::read(&commits, &recent, base).with_context(|| format!("GitHub shows no commits of {base}"))?;
    // A workflow that only fails among the recent runs: whether it ever passed, and when last.
    for id in seen.failing(&[]).iter().filter(|f| !f.passed).map(|f| f.workflow).filter(|id| *id > 0).collect::<std::collections::BTreeSet<_>>() {
        seen.add_runs(&runs(&format!("workflows/{id}/runs?status=success&per_page=1&"))?, base);
    }
    Ok(seen)
}

/// The PR that reverts `pr`: one open already (`revert-<n>-…`, its session
/// may have made it) and not `out`, else a new one (`gh pr revert`). Its
/// number, and whether it is new.
fn revert(bin: &Path, pr: &Pr, why: &str, out: &[String]) -> Result<(u64, bool)> {
    let mine = format!("revert-{}-", pr.number);
    if let Some((n, _)) = crate::prs::open_heads(bin, &pr.repo)?.into_iter().find(|(n, h)| h.starts_with(&mine) && !out.contains(&crate::prs::key(&pr.repo, *n))) {
        return Ok((n, false));
    }
    let body = format!("Reverts {}.\n\n{why}", pr.key());
    let title = format!("Revert \"{}\" (#{})", pr.title.trim(), pr.number);
    let out = gh(bin, &["pr", "revert", &pr.number.to_string(), "--repo", &pr.repo, "--title", &title, "--body", &body])?;
    let n = out.split_whitespace().rev().find_map(crate::reviews::pr_of).map(|(_, n)| n).with_context(|| format!("gh didn't say which PR it opened: {}", out.trim()))?;
    Ok((n, true))
}

/// The session of the PR that was blamed hears that nothing is to be repaired.
fn fine(b: &Broken, repo: &str, base: &str, why: &str) -> Act {
    let n = b.pr.rsplit_once('#').map(|(_, n)| n).unwrap_or("");
    Act::Tell(b.pr.clone(), format!("[tower] {} on {base} of {repo}, and {why}. Nothing more to do for it: your PR #{n} stays, and a PR that reverts it isn't merged.", b.line()))
}

impl DevWatch {
    pub fn open(prs: Prs, path: PathBuf, after: Aftercare, owner: impl Fn(&Pr) -> Option<(String, String)> + Send + Sync + 'static) -> DevWatch {
        let devs = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        DevWatch { prs, path, devs: Arc::new(Mutex::new(devs)), after, owner: Arc::new(owner), on: Arc::new(|| true) }
    }

    /// Only with the setting on, and the user's answer to the card about it
    /// given (`Reach::On`), a dev that works is watched and a revert opened
    /// by the tower; one that is broken by then is followed until it works.
    pub fn with_on(mut self, on: impl Fn() -> bool + Send + Sync + 'static) -> DevWatch {
        self.on = Arc::new(on);
        self
    }

    /// The same, as another start of the daemon has it.
    #[cfg(test)]
    pub fn again(&self) -> DevWatch {
        let owner = self.owner.clone();
        DevWatch::open(self.prs.clone(), self.path.clone(), self.after.clone(), move |pr| owner(pr))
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
        let merged = if (self.on)() { self.merged_into() } else { vec![] };
        let due: Vec<(String, String)> = {
            let devs = self.lock();
            let known = |r: &str, b: &str| devs.iter().find(|d| d.repo == r && d.base == b);
            // One still broken is looked at however long ago the last merge was, or with none left in the store.
            let broken = devs.iter().filter(|d| !d.broken.is_empty() && !merged.iter().any(|(r, b, _)| *r == d.repo && *b == d.base)).map(|d| (d.repo.clone(), d.base.clone(), 0));
            merged.iter().cloned().chain(broken).filter(|(r, b, at)| known(r, b).map(|d| d.due(*at, now)).unwrap_or(now.saturating_sub(*at) < health::WATCH_MS)).map(|(r, b, _)| (r, b)).collect()
        };
        for (repo, base) in due {
            self.look(&repo, &base, now);
        }
    }

    /// Before the tower merges `pr` into its dev: how that is right now, when
    /// a merge of the tower's there may still be running its checks. Err: it
    /// takes back what broke that dev, and whether it is broken still isn't known.
    pub fn before_merge(&self, pr: &Pr, now: u64) -> Result<(), String> {
        let (repo, base) = (pr.repo.as_str(), pr.base.as_str());
        let known = self.lock().iter().any(|d| d.repo == repo && d.base == base && !(d.broken.is_empty() && d.kept.is_empty()));
        let recent = || (self.on)() && self.merged_into().iter().any(|(r, b, at)| r == repo && b == base && now.saturating_sub(*at) < health::WATCH_MS);
        if !(known || recent()) || self.look(repo, base, now) {
            return Ok(());
        }
        match self.lock().iter().find(|d| d.repo == repo && d.base == base).and_then(|d| d.broken.iter().find(|b| b.undone_by(pr))) {
            Some(b) => Err(format!("it reverts {}, and GitHub can't say right now whether {base} is still broken", b.pr)),
            None => Ok(()),
        }
    }

    /// Looks at it, and does what is to be done; false: GitHub didn't answer.
    fn look(&self, repo: &str, base: &str, now: u64) -> bool {
        let seen = look(self.prs.gh(), repo, base);
        let tower = crate::config::tower_bin().display().to_string();
        // (What the user answered counts whether GitHub says anything or not.)
        let mut acts: std::collections::VecDeque<Act> = self.users_answer(repo, base, now).into();
        let prs = self.prs.list();
        // Nothing learned: a dev taken for broken stays so, one for working too.
        if let Err(e) = &seen {
            eprintln!("[dev] {base} of {repo} couldn't be looked at: {e:#}");
        }
        let answered = seen.is_ok();
        if let Ok(seen) = seen {
            // Judged and kept in one step, before anything is said: a daemon that stops in between says nothing twice.
            let mut all = self.lock();
            let i = all.iter().position(|d| d.repo == repo && d.base == base).unwrap_or_else(|| {
                all.push(Dev { repo: repo.into(), base: base.into(), ..Default::default() });
                all.len() - 1
            });
            let was: Vec<String> = all[i].broken.iter().map(|b| b.pr.clone()).collect();
            acts.extend(health::step(&mut all[i], &seen, &prs, &tower, now));
            for b in all[i].broken.iter().filter(|b| !was.contains(&b.pr)) {
                eprintln!("[dev] {base} of {repo} is broken: {} ({})", b.line(), b.url);
            }
            for k in was.iter().filter(|k| !all[i].broken.iter().any(|b| b.pr == **k)) {
                eprintln!("[dev] {base} of {repo}: nothing fails since {k} any more");
            }
            self.save(&all);
            drop(all);
            // (Only of what is still broken at this look.)
            acts.extend(self.let_go(repo, base, &tower, now));
        }
        self.close_reverts(repo, base, now);
        while let Some(act) = acts.pop_front() {
            acts.extend(self.act(repo, base, act, &tower, now));
        }
        answered
    }

    /// The open PRs that would take out of it what stays (`Dev::kept`) are
    /// closed, each with a sentence that says why; the tower merges none of
    /// them, closed or not (`Dev::out`). One that turns up later was somebody's
    /// wish: it isn't closed, and the user decides it (`Dev::stays`).
    fn close_reverts(&self, repo: &str, base: &str, now: u64) {
        let open: Vec<Pr> = self.prs.list().into_iter().filter(|p| p.open() && p.repo == repo && p.base == base).collect();
        let mut close = vec![];
        {
            let mut all = self.lock();
            let Some(d) = all.iter_mut().find(|d| d.repo == repo && d.base == base) else { return };
            let was = (d.kept.len(), d.out.len());
            d.kept.retain(|k| now < k.until_ms);
            for p in open {
                let k = p.key();
                match d.out.iter().find(|o| o.pr == k) {
                    Some(o) if o.closed => {}
                    // GitHub didn't close it at an earlier look.
                    Some(o) => close.push((p, o.clone())),
                    None => {
                        let Some(x) = d.kept.iter().find(|x| x.undone_by(&p) && (p.found_ms <= x.at_ms + health::ON_ITS_WAY_MS || x.revert == k)) else { continue };
                        let o = Out { pr: k, of: x.pr.clone(), why: x.why.clone(), closed: false };
                        d.out.push(o.clone());
                        close.push((p, o));
                    }
                }
            }
            if was != (d.kept.len(), d.out.len()) {
                self.save(&all);
            }
        }
        for (p, o) in close {
            let k = p.key();
            let n = o.of.rsplit_once('#').map(|(_, n)| n).unwrap_or("");
            let said = format!("Closed by the tower: #{n} stays in {base}, since {}.", o.why);
            if let Err(e) = gh(self.prs.gh(), &["pr", "close", &p.number.to_string(), "--repo", &p.repo, "--comment", &said]) {
                eprintln!("[dev] {k} couldn't be closed, and isn't merged: {e:#}");
                continue;
            }
            eprintln!("[dev] {k} closed, it reverts {}: {}", o.of, o.why);
            {
                let mut all = self.lock();
                all.iter_mut().filter(|d| d.repo == repo && d.base == base).flat_map(|d| &mut d.out).filter(|x| x.pr == k).for_each(|x| x.closed = true);
                self.save(&all);
            }
            self.prs.poll(&k);
            let text = format!("[tower] The tower closed {k} ({}): it reverts {}, which stays in {base}, since {}. Nothing more to do for it. When it is wanted all the same, that is the user's to say.", p.url, o.of, o.why);
            if !(self.after.tell)(&p, &text) {
                (self.after.hand)(&p, text.trim_start_matches("[tower] "));
            }
        }
    }

    /// What is broken on it now, changed in one step under the lock and kept;
    /// None: `pr` broke nothing on it (the user or a tower said meanwhile that it is fine).
    fn change<T>(&self, repo: &str, base: &str, pr: &str, f: impl FnOnce(&mut Broken) -> T) -> Option<T> {
        let mut all = self.lock();
        let r = all.iter_mut().find(|d| d.repo == repo && d.base == base).and_then(|d| d.broken.iter_mut().find(|b| b.pr == pr)).map(f);
        if r.is_some() {
            self.save(&all);
        }
        r
    }

    /// Does `act`, and says what comes of it. GitHub, a session or the user
    /// may take their time over it, so what it changes goes onto the dev as
    /// it is by then (`change`).
    fn act(&self, repo: &str, base: &str, act: Act, tower: &str, now: u64) -> Option<Act> {
        let hand = |k: &str, why: String| self.change(repo, base, k, |b| health::hand(b, repo, base, &why, tower));
        match act {
            Act::Tell(k, text) => {
                if self.prs.get(&k).is_some_and(|p| (self.after.tell)(&p, &text)) {
                    return None;
                }
                // Its session is gone: nobody there to repair it.
                let sure = self.change(repo, base, &k, |b| (b.state == "asked").then(|| {
                    if b.sure {
                        b.to("reverting");
                    }
                    b.sure
                }))??;
                if sure { Some(Act::Revert(k)) } else { hand(&k, "Its session has ended".into()) }
            }
            Act::Revert(k) => {
                let b = self.change(repo, base, &k, |b| b.clone())?;
                let (said, out) = {
                    let all = self.lock();
                    let d = all.iter().find(|d| d.repo == repo && d.base == base)?;
                    (d.kept.iter().find(|x| x.pr == k).cloned(), d.out.iter().map(|o| o.pr.clone()).collect::<Vec<_>>())
                };
                if let Some(x) = said {
                    // Broken by it once more, by another check maybe: not reverted over their word.
                    return hand(&k, format!("It isn't reverted: {}", x.why));
                }
                // Reverted already (its session did, or somebody on GitHub), and not deployed yet: that is the one.
                if let Some(r) = self.prs.list().into_iter().find(|p| p.state == "merged" && p.base == base && b.undone_by(p)) {
                    self.change(repo, base, &k, |b| b.revert = r.key());
                    return None;
                }
                if !b.wanted && !(self.on)() {
                    return hand(&k, "The tower's merging into dev is off, so it opens no revert".into());
                }
                let opened = self.prs.get(&k).with_context(|| format!("{k} went from the store")).and_then(|pr| {
                    let (n, new) = revert(self.prs.gh(), &pr, &format!("{} on {base} since that merge ({}).", b.line(), b.url), &out)?;
                    let (session, name) = (self.owner)(&pr).unwrap_or_else(|| (pr.session.clone(), pr.name.clone()));
                    let (r, _) = self.prs.track(&pr.repo, n, &session, &name, pr.space.as_deref())?;
                    if new {
                        // Nobody worked on it who could say how it was checked: what it is, said for them.
                        self.prs.report_check(&r.key(), &format!("It takes back {k} and nothing else"), "passed", "opened by the tower with gh pr revert, no commit added", "tower")?;
                    }
                    Ok((pr, r))
                });
                match opened {
                    Ok((pr, r)) => {
                        if self.change(repo, base, &k, |b| b.revert = r.key()).is_none() {
                            // Settled while GitHub opened it (`tower dev ok`): it goes like one that was open.
                            {
                                let mut all = self.lock();
                                all.iter_mut().filter(|d| d.repo == repo && d.base == base).flat_map(|d| &mut d.kept).filter(|x| x.pr == k).for_each(|x| x.revert = r.key());
                                self.save(&all);
                            }
                            self.close_reverts(repo, base, now);
                            return None;
                        }
                        eprintln!("[dev] {base} of {repo}: {} reverts {k}", r.key());
                        (self.after.tell)(&pr, &format!("[tower] The tower opened {} ({}): it reverts your PR #{}, since {} on {base} and it isn't repaired. It goes in once its reviewer agrees and its CI passes. Bring your change back in a new PR when it works.", r.key(), r.url, pr.number, b.line()));
                        None
                    }
                    Err(e) => hand(&k, format!("The PR that reverts it couldn't be opened ({e:#})")),
                }
            }
            Act::Hand(k, text) => {
                if let Some(p) = self.prs.get(&k) {
                    (self.after.hand)(&p, &text);
                }
                None
            }
            Act::Raise(k, title, detail) => {
                // Not in the queue: tried again at the next look.
                let id = self.prs.get(&k).and_then(|p| (self.after.raise_dev)(&p, &title, &detail))?;
                self.change(repo, base, &k, |b| b.card = id.clone()).is_none().then(|| Act::Settle(id))
            }
            Act::Settle(id) => {
                (self.after.settle)(&id);
                None
            }
        }
    }

    /// The cards about it the user has or had, and nobody has done the answer of: (PR, card).
    fn cards(&self, repo: &str, base: &str) -> Vec<(String, String)> {
        self.lock().iter().filter(|d| d.repo == repo && d.base == base).flat_map(|d| &d.broken).filter(|b| !b.card.is_empty() && !b.answered).map(|b| (b.pr.clone(), b.card.clone())).collect()
    }

    /// What the user answered on its cards, done here once: no session or
    /// tower has to be there to run it.
    fn users_answer(&self, repo: &str, base: &str, now: u64) -> Vec<Act> {
        let said = self.cards(repo, base).into_iter().filter_map(|(k, card)| Some((k, (self.after.answer)(&card)?)));
        said.collect::<Vec<_>>().into_iter().flat_map(|(k, said)| self.answered(repo, base, &k, &said, now)).collect()
    }

    /// The cards that closed without an answer since the last look: that
    /// dev stays held, and its space's tower hears once that the repair is its work.
    fn let_go(&self, repo: &str, base: &str, tower: &str, now: u64) -> Vec<Act> {
        let mut acts = vec![];
        for (k, _) in self.cards(repo, base).into_iter().filter(|(_, card)| (self.after.let_go)(card)) {
            let session = self.prs.get(&k).map(|p| p.name).unwrap_or_default();
            acts.extend(self.change(repo, base, &k, |b| (b.let_go_ms == 0).then(|| health::let_go(b, repo, base, &session, tower, now))).flatten());
        }
        acts
    }

    /// The user's answer about what `pr` broke.
    fn answered(&self, repo: &str, base: &str, pr: &str, said: &str, now: u64) -> Vec<Act> {
        let n = pr.rsplit_once('#').map(|(_, n)| n).unwrap_or("");
        let is = |label: String| said.trim() == label;
        let (to_revert, to_keep, to_go_on) = (is(super::automerge::revert_it(n)), is(super::automerge::keep_it(n)), is(super::automerge::merge_on(n)));
        eprintln!("[dev] {base} of {repo}, broken since {pr}: the user says \"{said}\"");
        let on_card = format!("the user answered \u{201c}{said}\u{201d}");
        if to_go_on {
            let mut all = self.lock();
            let b = all.iter_mut().find(|d| d.repo == repo && d.base == base).and_then(|d| d.leave(pr, &on_card, now));
            self.save(&all);
            return b.map(|b| fine(&b, repo, base, &on_card)).into_iter().collect();
        }
        let out: Vec<String> = self.lock().iter().flat_map(|d| &d.out).map(|o| o.pr.clone()).collect();
        let closed = |k: &str| out.iter().any(|o| o == k) || self.prs.get(k).is_none_or(|p| p.state == "closed");
        let Some(b) = self.change(repo, base, pr, |b| {
            (b.answered, b.let_go_ms) = (true, 0);
            b.wanted = to_revert;
            if !b.revert.is_empty() && closed(&b.revert) {
                b.revert.clear();
            }
            if to_revert && b.revert.is_empty() {
                // Opened at this look (`health::step`).
                b.to("reverting");
            }
            b.clone()
        }) else {
            return vec![];
        };
        // The newest word counts, also over an earlier one that it stays.
        let word = |f: &dyn Fn(&mut Dev)| {
            let mut all = self.lock();
            all.iter_mut().find(|d| d.repo == repo && d.base == base).map(f);
            self.save(&all);
        };
        if to_revert {
            // (One it closed stays out: `revert` opens another.)
            word(&|d| d.kept.retain(|k| k.pr != b.pr));
            return vec![];
        }
        if to_keep {
            // What reverts it goes (`close_reverts`).
            word(&|d| d.keep(&b, &on_card, true, now));
        }
        self.change(repo, base, pr, |b| b.to("handed"));
        vec![Act::Hand(b.pr.clone(), format!("{base} of {repo} is broken ({}: {}), and the user answered its card: \"{said}\". Do that: a PR into {base} that repairs it, with \"#{n}\" in its title, goes in ahead of everything else.", b.line(), b.url))]
    }

    /// Why `pr` isn't merged into its dev now; empty: it may be.
    pub fn holds(&self, pr: &Pr) -> String {
        let all = self.lock();
        let Some(d) = all.iter().find(|d| d.repo == pr.repo && d.base == pr.base) else { return String::new() };
        d.holds(pr, &|k| self.prs.get(k).map(|p| p.session).unwrap_or_default())
    }

    /// Why `pr`, which the tower would merge, is the user's instead: its dev
    /// is held, and they let the card about that go (`Dev::left`). Empty: it isn't.
    pub fn left(&self, pr: &Pr, now: u64) -> String {
        let all = self.lock();
        let Some(d) = all.iter().find(|d| d.repo == pr.repo && d.base == pr.base) else { return String::new() };
        d.left(pr, &|k| self.prs.get(k).map(|p| p.session).unwrap_or_default()).map(|h| h.line(&d.base, now)).unwrap_or_default()
    }

    /// Since when `base` of `repo` is held, and why; None: it isn't.
    pub fn held(&self, repo: &str, base: &str) -> Option<Hold> {
        self.lock().iter().find(|d| d.repo.eq_ignore_ascii_case(repo) && d.base == base).and_then(Dev::hold)
    }

    /// Why `pr` isn't the tower's to merge at all: it takes out what stays
    /// (`Dev::stays`), also by an answer of the user's nobody has done yet.
    pub fn stays(&self, pr: &Pr) -> Option<String> {
        let (why, undone) = {
            let all = self.lock();
            let d = all.iter().find(|d| d.repo == pr.repo && d.base == pr.base)?;
            (d.stays(pr), d.broken.iter().filter(|b| b.undone_by(pr)).map(|b| b.pr.clone()).collect::<Vec<_>>())
        };
        why.or_else(|| {
            let said = self.cards(&pr.repo, &pr.base).into_iter().filter(|(k, _)| undone.contains(k)).find_map(|(k, card)| Some((k, (self.after.answer)(&card)?)));
            said.filter(|(k, said)| said.trim() != super::automerge::revert_it(k.rsplit_once('#').map(|(_, n)| n).unwrap_or(""))).map(|(k, said)| format!("it reverts {k}, and the user answered \u{201c}{said}\u{201d}"))
        })
    }

    /// `tower dev [status]`, and `tower dev ok <repo>[#<pr>] "<why>"`: what fails
    /// on it holds nothing, until it passes again.
    pub fn request(&self, action: &str, repo: &str, why: &str, now: u64) -> Result<Value> {
        let repo = repo.trim().trim_start_matches("https://github.com/").trim_end_matches('/').replace("/pull/", "#");
        let (repo, pr) = repo.split_once('#').unwrap_or((&repo, ""));
        let named = |d: &Dev| repo.is_empty() || d.repo.eq_ignore_ascii_case(repo) || d.repo.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(repo));
        match action {
            "status" | "" => {}
            "ok" => {
                let mut all = self.lock();
                let why = why.trim();
                if repo.is_empty() || why.is_empty() {
                    bail!("tower dev ok <owner/repo>#<the PR it fails since> \"<why what fails there needs no repair>\"");
                }
                let broken: Vec<usize> = (0..all.len()).filter(|i| named(&all[*i]) && !all[*i].broken.is_empty()).collect();
                let [i] = broken[..] else {
                    bail!("{}", if broken.is_empty() { format!("no dev of {repo} is broken by a merge of the tower's") } else { format!("{repo} is more than one repo here: name it whole, owner/repo") });
                };
                let d = &mut all[i];
                // Of one break only: another PR's may be real, and its revert is closed for good.
                let of: Vec<String> = d.broken.iter().map(|b| b.pr.clone()).filter(|k| pr.is_empty() || k.rsplit('#').next() == Some(pr)).collect();
                let [of] = &of[..] else {
                    bail!("{}: say which one needs no repair, tower dev ok {repo}#<the PR> \"<why>\"", if of.is_empty() { format!("nothing fails there since #{pr} ({})", health::lines(&d.broken)) } else { health::lines(&d.broken) });
                };
                let why = format!("what fails there needs no repair ({})", why.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.'));
                let Some(b) = d.leave(of, &why, now) else { bail!("nothing fails there since {of} any more") };
                d.looked_ms = now;
                eprintln!("[dev] {} of {}: {} holds nothing: {why}", d.base, d.repo, b.line());
                let (r, base) = (d.repo.clone(), d.base.clone());
                self.save(&all);
                drop(all);
                self.close_reverts(&r, &base, now);
                if let Act::Tell(k, text) = fine(&b, &r, &base, &why) {
                    self.prs.get(&k).map(|p| (self.after.tell)(&p, &text));
                }
                if !b.card.is_empty() {
                    (self.after.settle)(&b.card);
                }
            }
            a => bail!("tower dev status or ok, not {a:?}"),
        }
        let all = self.lock();
        Ok(json!(all.iter().filter(|d| named(d)).map(|d| json!({
            "repo": d.repo, "base": d.base, "works": d.broken.is_empty(), "looked_ms": d.looked_ms,
            "broken": d.broken.first(), "breaks": d.broken, "line": (!d.broken.is_empty()).then(|| health::lines(&d.broken)),
            "held": d.hold().map(|h| h.line(&format!("{} of {}", d.base, d.repo), now)),
            "closed": d.out,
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
            println!("\n{repo}: {} commits of dev, {} verdicts ({} of runs); {there} of the tower's {} merges among them", s.commits.len(), s.verdicts.len(), s.verdicts.iter().filter(|v| v.workflow > 0).count(), ours.len());
            let mut checks: Vec<&str> = s.verdicts.iter().map(|v| v.check.as_str()).collect();
            checks.sort();
            checks.dedup();
            for c in checks {
                let ok = s.verdicts.iter().filter(|v| v.check == c && v.ok).count();
                println!("  {c}: {ok} passed, {} failed", s.verdicts.iter().filter(|v| v.check == c && !v.ok).count());
            }
            for f in s.failing(&[]) {
                println!("  fails now: {f:?}");
            }
            let from_elsewhere: std::collections::BTreeSet<&str> = s.verdicts.iter().map(|v| v.file.as_str()).filter(|f| !f.is_empty() && !s.files.iter().flatten().any(|x| x == f)).collect();
            println!("  {} workflow files; runs of files dev hasn't now: {from_elsewhere:?}", s.files.as_ref().map_or("no list of".into(), |f| f.len().to_string()));
            // As it stands, and as it would with every merge the tower's.
            let all: Vec<Pr> = prs.iter().cloned().map(|p| Pr { merged_by: Some("tower".into()), ..p }).collect();
            for (who, prs) in [("the tower's merges", &prs), ("were all merges the tower's", &all)] {
                let mut d = Dev { repo: repo.into(), base: "dev".into(), ..Default::default() };
                let acts = health::step(&mut d, &s, prs, "tower", 1);
                println!("  {who}: {}", if d.broken.is_empty() { "works".into() } else { format!("broken: {} (sure: {:?}) {acts:?}", health::lines(&d.broken), d.broken.iter().map(|b| b.sure).collect::<Vec<_>>()) });
            }
        }
    }
}
