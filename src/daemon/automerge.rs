//! The tower's own merges (`crate::prscore::auto_path`), behind `[prs]
//! auto_merge_low_risk` (off unless the user turns it on: `tower automerge
//! on`, Settings).
//!
//! Every look (the PR thread's, every ten seconds):
//!
//! - A PR whose score was read at another commit (a push since) is read
//!   again (`prs::fetch_merging`: what merging it would change in its base as
//!   that is now): what it shows now is added to its score, so the card says
//!   it and nothing is merged on an old reading.
//! - One whose base has moved since is read again too: when the PR it was
//!   stacked on went in, what it shows is less, and the reasons that were
//!   the other's go with it.
//! - A PR that is `Ready` (low risk, into dev, its validation passed: its
//!   plan's checks, or the checks its session reported when no plan
//!   predicted it; CI passes, its reviewer agreed without finding anything, clean) is read
//!   once more right before the merge (one no plan predicted: once its
//!   session has reported nothing more for `REPORTING_MS`): its files, and then the PR as GitHub
//!   has it at that moment (`last_look`). Still `Ready`, into the branch it was reviewed for and with
//!   every check finished and passed, and nothing said against it while
//!   GitHub was asked (a break reported, `prs::merge_own`'s `still`), it
//!   is merged pinned to that head commit, with the repo's own method, never
//!   `--admin` (`prs::merge_own`). Anything else and the next look sees it as it is.
//!   Then GitHub is asked, and the session and the
//!   brain are told as after any merge (`Prs::report_merged`, `by` `tower`).
//! - A low-risk PR waiting for its merge whose session never said how it
//!   validated it has its session asked, once, and its merge card waits for
//!   the answer (`Prs::ask_validation`, ten minutes at most): then it is the user's.
//! - A merge GitHub refuses (branch protection, a required review, a check
//!   that turned) is kept as `auto: failed` with why: that PR is the user's
//!   from then on (a merge decision, when its session waits on it), until a
//!   new commit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::prs::{Pr, Prs, Refusal};
use crate::prscore::{self, Auto, Path};

/// Why the tower merged one, as its card and its session are told.
pub const MERGED_WHY: &str = "low risk, into dev; its checks passed and its reviewer found nothing";

#[derive(Clone)]
pub struct AutoMerger {
    prs: Prs,
    /// The setting as it is now (`[prs] auto_merge_low_risk`).
    on: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Where a PR's dependents are looked for (`crate::impact::roots`).
    roots: Arc<dyn Fn() -> Vec<std::path::PathBuf> + Send + Sync>,
    /// The user's cards: whether they have a merge on hold (`Decisions::holds_merge`).
    cards: Option<super::decisions::Decisions>,
    /// The newest commit of each base, by repo and branch, and when GitHub was asked.
    tips: Arc<Mutex<HashMap<(String, String), (u64, Option<String>)>>>,
    /// The PRs GitHub can't describe, by key.
    unsaid: Arc<Mutex<HashMap<String, Unsaid>>>,
    /// The last PR GitHub was asked to describe, when, and whether it did.
    asked: Arc<Mutex<Option<(String, u64, bool)>>>,
}

/// How long GitHub has failed to say what merging one PR changes.
struct Unsaid {
    waited: super::Waited,
    /// The same, with no other PR to tell whose trouble it is too.
    open: super::Waited,
    asked_ms: u64,
}

/// How often GitHub is asked whether a base has moved, and again for a PR it couldn't describe.
const TIP_MS: u64 = 60_000;

/// A PR GitHub can't describe for this long is the user's.
const UNSAID_MS: u64 = 30 * 60_000;

/// The same when it can't be told whose trouble it is: GitHub answers
/// something, and describes no other PR either.
const UNTOLD_MS: u64 = 2 * 60 * 60_000;

/// GitHub answered something within this: it isn't silent for everything.
const ANSWERING_MS: u64 = 5 * 60_000;

/// How many PRs one look reads again because their base moved or the
/// search's rules are newer: each takes some seconds, and every other PR's
/// checks wait meanwhile.
const AGAIN: usize = 3;

impl AutoMerger {
    pub fn new(prs: Prs, on: impl Fn() -> bool + Send + Sync + 'static) -> AutoMerger {
        AutoMerger { prs, on: Arc::new(on), roots: Arc::new(Vec::new), cards: None, tips: Arc::default(), unsaid: Arc::default(), asked: Arc::default() }
    }

    /// Where its dependents are looked for (the daemon's: `[prs] impact_roots`).
    pub fn with_roots(mut self, roots: impl Fn() -> Vec<std::path::PathBuf> + Send + Sync + 'static) -> AutoMerger {
        self.roots = Arc::new(roots);
        self
    }

    /// What the user has on hold is asked there.
    pub fn with_cards(mut self, cards: super::decisions::Decisions) -> AutoMerger {
        self.cards = Some(cards);
        self
    }

    pub fn on(&self) -> bool {
        (self.on)()
    }

    /// One look at every open PR: stale scores read again, ready ones
    /// merged. Returns the keys it merged.
    pub fn tick(&self) -> Vec<String> {
        let on = self.on();
        let mut merged = vec![];
        let mut again = 0;
        for pr in self.prs.list().into_iter().filter(Pr::open) {
            let k = pr.key();
            // Read at an older commit; or by older rules than the search's now, or against an older
            // base (what merging it changes may be less now: one it was stacked on went in).
            let pushed = pr.score.as_ref().is_some_and(|s| s.sha != pr.head_sha) || pr.impact.as_ref().is_some_and(|i| i.sha != pr.head_sha);
            if !pr.head_sha.is_empty() && !self.waits_for_github(&k) {
                if pushed {
                    self.rescore(&pr, false);
                } else if again < AGAIN && (pr.impact.as_ref().is_some_and(|i| i.unread || i.rules < crate::impact::RULES) || self.base_moved(&pr)) {
                    again += 1;
                    self.rescore(&pr, false);
                }
            }
            if self.prs.get(&k).is_some_and(|p| p.waiting && matches!(auto_path(&p, on), Path::Waits(_))) {
                self.prs.ask_validation(&k);
            }
            self.prs.validation_waited(&k, crate::history::now_ms());
            let Some(pr) = self.prs.get(&k) else { continue };
            if auto_path(&pr, on) != Path::Ready || reporting(&pr, crate::history::now_ms()) {
                continue;
            }
            // The user's "Merge all N" has it: that chain merges it, not this.
            if super::merges::get().is_some_and(|m| m.holds(&k)) {
                continue;
            }
            match self.merge(&pr) {
                Ok(()) => merged.push(k),
                Err(why) => eprintln!("[automerge] {k}: not merged: {why}"),
            }
        }
        merged
    }

    /// Whether its base has another newest commit than when it was read.
    fn base_moved(&self, pr: &Pr) -> bool {
        let Some(i) = pr.impact.as_ref().filter(|i| !i.base.is_empty()) else { return false };
        let k = (pr.repo.clone(), pr.base.clone());
        let now = crate::history::now_ms();
        let known = self.tips.lock().unwrap().get(&k).filter(|(at, _)| now.saturating_sub(*at) < TIP_MS).cloned();
        let tip = known.map(|(_, t)| t).unwrap_or_else(|| {
            let t = crate::prs::fetch_tip(self.prs.gh(), &pr.repo, &pr.base).ok();
            self.tips.lock().unwrap().insert(k, (now, t.clone()));
            t
        });
        tip.is_some_and(|t| t != i.base)
    }

    /// Its score with what merging it changes now (GitHub asked).
    /// None when GitHub couldn't say. `anew`: see `read`.
    fn rescore(&self, pr: &Pr, anew: bool) -> Option<(prscore::Score, String)> {
        let (k, now) = (pr.key(), crate::history::now_ms());
        let Some(m) = merging(&self.prs, pr) else {
            if self.unsaid_too_long(pr, now) {
                // (On the PR as it is by now: what was reported on it meanwhile stays.)
                self.prs.look_again(&k, |pr| pr.impact.iter_mut().for_each(|i| i.unread = true));
            }
            return None;
        };
        self.unsaid.lock().unwrap().remove(&k);
        *self.asked.lock().unwrap() = Some((k, now, true));
        self.tips.lock().unwrap().insert((pr.repo.clone(), pr.base.clone()), (now, Some(m.base.clone())));
        read(&self.prs, pr, &m, &*self.roots, anew)
    }

    /// GitHub couldn't describe `pr` once more: whether that is so for long
    /// enough to be the user's. Half an hour of it, and only the time GitHub
    /// describes another PR counts: with it down, or the Mac offline, there is
    /// nothing to decide, and every open PR would come up at once. When it
    /// answers, but no other PR shows whose trouble it is: two hours.
    fn unsaid_too_long(&self, pr: &Pr, now: u64) -> bool {
        let k = pr.key();
        let own = self.describes_another(&k, now);
        let answers = own || self.prs.list().iter().any(|p| p.error.is_none() && now.saturating_sub(p.checked_ms) <= ANSWERING_MS);
        let mut all = self.unsaid.lock().unwrap();
        let u = all.entry(k).or_insert_with(|| Unsaid { waited: super::Waited::from(now), open: super::Waited::from(now), asked_ms: now });
        u.asked_ms = now;
        if !own {
            u.waited.skip(now);
        }
        if !answers {
            u.open.skip(now);
            return false;
        }
        (own && u.waited.look(now) >= UNSAID_MS) || u.open.look(now) >= UNTOLD_MS
    }

    /// Whether GitHub describes another PR than `k`, asked once in five minutes: another one when the last failed too.
    fn describes_another(&self, k: &str, now: u64) -> bool {
        let last = self.asked.lock().unwrap().clone();
        if let Some((_, _, ok)) = last.as_ref().filter(|(p, at, _)| p != k && now.saturating_sub(*at) <= ANSWERING_MS) {
            return *ok;
        }
        let failed = |p: &Pr| self.unsaid.lock().unwrap().contains_key(&p.key()) || last.as_ref().is_some_and(|(l, _, ok)| !ok && *l == p.key());
        let all = self.prs.list();
        let Some(other) = all.iter().filter(|p| p.key() != k).min_by_key(|p| (failed(p), !p.open(), p.checked_ms)) else { return false };
        let ok = merging(&self.prs, other).is_some();
        *self.asked.lock().unwrap() = Some((other.key(), now, ok));
        ok
    }

    /// Whether GitHub couldn't describe this PR just now: not asked again at every look.
    fn waits_for_github(&self, k: &str) -> bool {
        self.unsaid.lock().unwrap().get(k).is_some_and(|u| crate::history::now_ms().saturating_sub(u.asked_ms) < TIP_MS)
    }

    /// The PR as GitHub has it now, judged once more right before its merge
    /// at `sha`: since the look that found it ready (`pr`), its base may be
    /// another, or a check running again, failing or gone. Err: why it isn't
    /// merged now.
    fn last_look(&self, pr: &Pr, sha: &str) -> Result<Pr, String> {
        let k = pr.key();
        self.prs.poll(&k);
        // From the store, with what that look told others of it (its review begun again).
        let now = self.prs.get(&k).ok_or("it went from the store")?;
        if let Some(e) = &now.error {
            return Err(format!("GitHub couldn't say how it stands now: {e}"));
        }
        // (For this look only: the store has the new number now.)
        if now.checks.total < pr.checks.total {
            return Err(format!("a check it had is missing: {} of {} there", now.checks.total, pr.checks.total));
        }
        self.still(&k, sha).map(|_| now)
    }

    /// Whether it is still the tower's to merge at `sha`, by all that is known of it now.
    fn still(&self, k: &str, sha: &str) -> Result<(), String> {
        let now = self.prs.get(k).ok_or("it went from the store")?;
        if now.head_sha != sha {
            return Err(format!("a new commit ({}) since it was looked at", now.head_sha));
        }
        match auto_path(&now, self.on()) {
            Path::Ready if self.cards.as_ref().is_some_and(|c| c.holds_lost() || c.holds_merge(&now)) => Err("you put its merge on hold".into()),
            Path::Ready => Ok(()),
            Path::Yours(why) | Path::Waits(why) => Err(why),
            Path::Off => Err("the setting is off".into()),
        }
    }

    /// Merges a ready PR: its files read once more at its head, a last look
    /// at the PR itself, then the merge, pinned to that commit.
    fn merge(&self, pr: &Pr) -> Result<(), String> {
        let k = pr.key();
        let Some((score, sha)) = self.rescore(pr, true) else { return Err("GitHub couldn't say what it changes".into()) };
        if score.needs_review {
            return Err(score.line);
        }
        if sha != pr.head_sha {
            // A push since the last look: the next look sees it whole.
            return Err(format!("a new commit ({sha}) since it was looked at"));
        }
        let pr = self.last_look(pr, &sha)?;
        // Judged against its base as it was a moment ago: as it is now, or not at all. The last
        // question before the merge (GitHub pins a merge to the head, never to the base); what was
        // told meanwhile comes after it. (`out`: to the end, when it is known what came of it.)
        let out = std::cell::RefCell::new(None);
        let last = || {
            let tip = crate::prs::fetch_tip(self.prs.gh(), &pr.repo, &pr.base).map_err(|e| format!("GitHub couldn't say how its base stands now: {e:#}"))?;
            if self.prs.get(&k).and_then(|p| p.impact).is_none_or(|i| i.base != tip) {
                return Err(format!("{} has a new commit ({tip}) since it was looked at", pr.base));
            }
            self.still(&k, &sha)?;
            *out.borrow_mut() = Some(self.prs.sets_out(&k)?);
            Ok(())
        };
        match crate::prs::merge_own(self.prs.gh(), &pr.repo, pr.number, &sha, &pr.base, &last) {
            Ok(_) => {
                eprintln!("[automerge] {k}: merged into {} ({})", pr.base, score.line);
                self.prs.set_auto(&k, Some(Auto { state: "merged".into(), why: MERGED_WHY.into(), sha, at_ms: crate::history::now_ms() }));
                if self.prs.report_merged(&k, "tower").is_none() {
                    eprintln!("[automerge] {k}: merged, but GitHub doesn't say so yet");
                }
                Ok(())
            }
            // Its head, its base or its checks moved under it: looked at again next time.
            Err(Refusal::Changed(m)) => Err(m),
            Err(r) => {
                let why = r.message().trim_end_matches('.').to_string();
                self.prs.set_auto(&k, Some(Auto { state: "failed".into(), why: why.clone(), sha, at_ms: crate::history::now_ms() }));
                Err(why)
            }
        }
    }
}

/// How long after its session's last reported check a PR no plan predicted
/// is left: it reports them one by one, and the next may be the one that failed.
const REPORTING_MS: u64 = 45_000;

/// Its session may still be reporting its own checks.
fn reporting(pr: &Pr, now: u64) -> bool {
    let planned = pr.score.as_ref().is_some_and(|s| s.planned.is_some());
    let last = pr.validation.as_ref().and_then(|v| v.checks.iter().filter_map(|c| c.at_ms).max()).unwrap_or(0);
    !planned && now.saturating_sub(last) < REPORTING_MS
}

fn auto_path(pr: &Pr, on: bool) -> Path {
    prscore::auto_path(pr, on)
}

/// A PR's score with what merging it changes now (GitHub asked), and who
/// depends on that, searched again under `roots`. None when GitHub couldn't
/// say. Any PR: an open one before a merge, or one whose record older rules
/// made, when it is asked for (`tower impact`).
pub(crate) fn read_again(prs: &Prs, pr: &Pr, roots: &[std::path::PathBuf]) -> Option<(prscore::Score, String)> {
    let m = merging(prs, pr)?;
    read(prs, pr, &m, &|| roots.to_vec(), true)
}

fn merging(prs: &Prs, pr: &Pr) -> Option<crate::prs::Merging> {
    crate::prs::fetch_merging(prs.gh(), &pr.repo, pr.number).inspect_err(|e| eprintln!("[automerge] {}: couldn't read what merging it changes: {e:#}", pr.key())).ok()
}

/// Reads what merging it changes, `m`: who depends on that, and its score by both.
/// `anew`: searched again though it changes just what it did (right before a merge,
/// or when asked for): somebody may use it by now who didn't then.
fn read(prs: &Prs, pr: &Pr, m: &crate::prs::Merging, roots: &dyn Fn() -> Vec<std::path::PathBuf>, anew: bool) -> Option<(prscore::Score, String)> {
    // (Only its base went on, and nothing it changes: what the search found then still stands.)
    let same = pr.impact.as_ref().filter(|o| !anew && o.sha == m.head && o.base != m.base && o.rules == crate::impact::RULES && o.read == crate::impact::fingerprint(&m.files));
    let found = match same {
        Some(o) => crate::impact::Impact { base: m.base.clone(), unread: false, ..o.clone() },
        None => crate::impact::of_pr(&pr.repo, m, &roots()),
    };
    // (That took a while: judged on the PR as it is by now.)
    let pr = prs.look_again(&pr.key(), |pr| judge(pr, m, found))?;
    Some((pr.score?, m.head.clone()))
}

/// What merging a PR changes (`m`) and the search for who depends on it
/// (`impact`) say, onto the PR: the reports given on it stay, and its score
/// follows both.
fn judge(pr: &mut Pr, m: &crate::prs::Merging, mut impact: crate::impact::Impact) {
    let (k, sha) = (pr.key(), m.head.as_str());
    let own = prscore::real_score(&pr.title, &m.paths());
    impact.reports = pr.impact.as_ref().map(|o| o.reports.clone()).unwrap_or_default();
    let real = prscore::union(&own, &impact.score());
    // The same commit read against another base (or by rules that knew of none): what it gave
    // then may be the changes of a PR it was stacked on. Its plan's prediction stays, the rest is read anew.
    let old = pr.impact.as_ref().filter(|o| o.sha == sha && o.base != m.base);
    let before = if old.is_some() { pr.score.as_ref().and_then(prscore::unread) } else { pr.score.clone() };
    let mut s = prscore::combine(before.as_ref(), &real, sha);
    // Its breaking reason, once found, stays across a push (the user's now); unless what found it
    // was older rules, or a clean check at this head clears it: then what the search says now.
    let outdated = pr.impact.as_ref().is_some_and(|o| o.rules < crate::impact::RULES);
    if outdated || impact.cleared().is_some() {
        // A score from before the search's reason was marked: that reason is known by what the search
        // said; or, with no plan and nothing breaking by its own title and files, whatever its words
        // (they may be from an earlier push's search): only the search, or a break reported, gave it.
        let only_search = s.planned.is_none() && !own.flags.iter().any(|f| f == "breaking");
        let said = if only_search {
            s.flags.iter().position(|f| f == "breaking").and_then(|i| s.reasons.get(i).cloned())
        } else {
            pr.impact.as_ref().and_then(|o| o.score().reasons.into_iter().next())
        };
        s = prscore::without_impact(&s, said.as_deref());
        if impact.breaks() {
            s = prscore::union(&s, &impact.score());
        }
        s.sha = sha.to_string();
        if outdated {
            eprintln!("[automerge] {k}: read again by the search's newer rules: {}", impact.line());
        }
    }
    if pr.score.as_ref().is_some_and(|old| !old.needs_review) && s.needs_review {
        eprintln!("[automerge] {k}: at {sha} it {}", s.line.to_lowercase());
    }
    (pr.impact, pr.score) = (Some(impact), Some(s));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prs::tests::{calls, fake_gh};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A PR as the fake `gh` serves it: into `base`, checks passing, these files.
    fn serve(gh: &std::path::Path, n: u64, base: &str, files: &[&str], sha: &str) {
        let v = json!({
            "number": n, "title": format!("PR {n}"), "url": format!("https://github.com/o/app/pull/{n}"), "state": "OPEN", "isDraft": false,
            "mergeable": "MERGEABLE", "baseRefName": base, "headRefName": format!("feat-{n}"), "headRefOid": sha,
            "statusCheckRollup": [{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}],
            "files": files.iter().map(|f| json!({"path": f, "additions": 1, "deletions": 0})).collect::<Vec<Value>>(),
        });
        std::fs::write(gh.with_file_name(format!("pr-{n}.json")), serde_json::to_string(&v).unwrap()).unwrap();
    }

    /// The validation a plan gives a PR: two checks and an edge case.
    fn planned_checks() -> prscore::Validation {
        let check = |id: &str, what: &str, how: &str| prscore::Check { id: id.into(), what: what.into(), how: how.into(), evidence: "test output".into(), status: prscore::PLANNED.into(), ..Default::default() };
        prscore::Validation {
            checks: vec![check("c1", "The cart shows the total", "npm test -- Cart.test.tsx"), check("c2", "The total on dev matches the order", "open /cart on dev, screenshot")],
            edge_cases: vec![prscore::EdgeCase { case: "An empty cart".into(), checks: vec!["c1".into()] }],
        }
    }

    /// A store with one PR found as the daemon finds it at its session's
    /// turn end: scored as its plan predicted (`predicted`), with the plan's
    /// checks when `planned` (none reported: they are marked not run), its
    /// reviewer agreed with nothing found.
    fn found(gh: &std::path::Path, n: u64, predicted: &prscore::Evidence, planned: bool) -> Prs {
        let prs = opened(gh, n, predicted, planned);
        prs.found(&[("o/app".into(), n)], "t7", "web", Some("shop"), true);
        prs.set_review(&crate::prs::key("o/app", n), Some(crate::reviews::Brief { status: "agreed".into(), base: base_of(&prs, n), ..Default::default() }));
        prs
    }

    /// The store alone, as its file has it, scoring what is found.
    fn opened(gh: &std::path::Path, n: u64, predicted: &prscore::Evidence, planned: bool) -> Prs {
        let prs = Prs::at(gh.with_file_name(format!("prs-{n}.json")), gh.to_path_buf());
        let pred = prscore::score(predicted);
        let gh2 = gh.to_path_buf();
        prs.on_score(Box::new(move |pr| {
            let Ok(m) = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number) else { return Default::default() };
            let (files, sha) = (m.paths(), m.head);
            let mut s = prscore::combine(Some(&pred), &prscore::real_score(&pr.title, &files), &sha);
            s.planned = planned.then(|| "p1#1".to_string());
            // Nothing outside depends on it (no repos searched here).
            let impact = crate::impact::Impact { sha, ..Default::default() };
            prscore::Scored { score: Some(s), validation: planned.then(planned_checks), impact: Some(impact) }
        }));
        prs
    }

    /// The branch PR `n` merges into: the one its reviewer agreed on it for.
    fn base_of(prs: &Prs, n: u64) -> String {
        prs.get(&crate::prs::key("o/app", n)).unwrap().base
    }

    /// Its session reports every planned check passed, with its evidence.
    fn pass_all(prs: &Prs, k: &str) {
        for c in ["c1", "c2"] {
            prs.report_check(k, c, "passed", "12 tests passed", "t7").unwrap();
        }
    }

    fn ui() -> prscore::Evidence {
        prscore::Evidence { title: "Show the total on the cart".into(), files: vec!["src/Cart.tsx".into()], ..Default::default() }
    }

    fn migration() -> prscore::Evidence {
        prscore::Evidence { title: "Orders table".into(), files: vec!["db/migrations/0042_orders.sql".into()], migration: true, ..Default::default() }
    }

    #[test]
    fn a_low_risk_pr_into_dev_merges_by_itself_only_when_the_setting_is_on() {
        // Off: nothing is merged, whatever the PR.
        let gh = fake_gh("auto-off");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = found(&gh, 12, &ui(), true);
        pass_all(&prs, "o/app#12");
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.score.as_ref().unwrap().needs_review, pr.score.as_ref().unwrap().sha.as_str()), (false, "abc"));
        let on = Arc::new(AtomicBool::new(false));
        let o = on.clone();
        let m = AutoMerger::new(prs.clone(), move || o.load(Ordering::SeqCst));
        assert!(m.tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"), "the setting is off: nothing merged\n{}", calls(&gh));
        assert_eq!(prs.get("o/app#12").unwrap().state, "open");
        // On: merged, pinned to the head it read, with the repo's own method, never --admin.
        on.store(true, Ordering::SeqCst);
        let told = Arc::new(std::sync::Mutex::new(vec![]));
        let t2 = told.clone();
        prs.on_merged(Box::new(move |pr, by| t2.lock().unwrap().push(format!("{} {by}", pr.key()))));
        assert_eq!(m.tick(), ["o/app#12"]);
        let log = calls(&gh);
        assert!(log.contains("pr merge 12 --repo o/app --squash --match-head-commit abc"), "{log}");
        assert!(!log.contains("--admin") && !log.contains("--auto"), "{log}");
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.state.as_str(), pr.merged_by.as_deref(), pr.auto.as_ref().map(|a| a.state.as_str())), ("merged", Some("tower"), Some("merged")));
        assert_eq!(*told.lock().unwrap(), ["o/app#12 tower"], "its session and the brain are told, once");
        assert!(m.tick().is_empty(), "merged once");
    }

    #[test]
    fn an_agreement_on_an_older_commit_never_lets_it_merge_by_itself() {
        let gh = fake_gh("auto-stale-review");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = found(&gh, 12, &ui(), true);
        pass_all(&prs, "o/app#12");
        // Its reviewer agreed at "old"; "abc" was pushed since.
        prs.set_review("o/app#12", Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "old".into(), ..Default::default() }));
        let pr = prs.get("o/app#12").unwrap();
        assert!(matches!(prscore::auto_path(&pr, true), prscore::Path::Waits(w) if w == "its reviewer, for the commits pushed since it agreed"));
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        // Agreed at its head: it merges.
        prs.set_review("o/app#12", Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "abc".into(), ..Default::default() }));
        assert_eq!(m.tick(), ["o/app#12"]);
    }

    #[test]
    fn a_migration_a_pr_into_main_or_an_unplanned_one_unvalidated_never_merges_by_itself() {
        let gh = fake_gh("auto-never");
        // A migration, as the plan predicted it.
        serve(&gh, 21, "dev", &["db/migrations/0042_orders.sql"], "m1");
        let a = found(&gh, 21, &migration(), true);
        // A plain UI PR, but into main.
        serve(&gh, 22, "main", &["src/Cart.tsx"], "m2");
        let b = found(&gh, 22, &ui(), true);
        // Predicted as UI, but its real files have a migration.
        serve(&gh, 23, "dev", &["src/Cart.tsx", "db/migrations/0043_flags.sql"], "m3");
        let c = found(&gh, 23, &ui(), true);
        // Low risk, into dev, no plan predicted it, and its session reported nothing of how it validated it.
        serve(&gh, 24, "dev", &["src/Cart.tsx"], "m4");
        let d = found(&gh, 24, &ui(), false);
        assert!(d.get("o/app#24").unwrap().asked_validation, "(there was nobody to ask here)");
        for (prs, k) in [(&a, "o/app#21"), (&b, "o/app#22"), (&c, "o/app#23"), (&d, "o/app#24")] {
            let m = AutoMerger::new(prs.clone(), || true);
            assert!(m.tick().is_empty(), "{k}");
            let pr = prs.get(k).unwrap();
            assert_eq!(pr.state, "open", "{k}");
            assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(_)), "{k}: {:?}", prscore::auto_path(&pr, true));
        }
        assert!(!calls(&gh).contains("pr merge"), "never merged\n{}", calls(&gh));
        assert!(a.get("o/app#21").unwrap().score.unwrap().line.starts_with("Needs review: a database migration"));
        assert_eq!(c.get("o/app#23").unwrap().score.unwrap().line, "Needs review: a database migration (db/migrations/0043_flags.sql), which the plan didn't predict");
        // And all of them stay the user's merge decision.
        let all: Vec<Pr> = [&a, &b, &c, &d].iter().flat_map(|p| p.list()).collect();
        assert_eq!(prscore::for_the_user(&all, true).iter().filter(|p| p.waiting).count(), 4);
        // The unplanned one's session reports its own checks (`tower validate`): then it merges by itself.
        assert!(d.report_check("o/app#24", "the cart test", "passed", "", "t7").is_err(), "evidence first");
        d.report_check("o/app#24", "the cart test", "passed", "12 tests passed", "t7").unwrap();
        d.report_check("o/app#24", "type check", "passed", "tsc --noEmit: exit 0", "t7").unwrap();
        d.reported_ago("o/app#24", 60_000);
        assert_eq!(d.get("o/app#24").unwrap().validation.unwrap().checks.len(), 2, "only what was reported with evidence");
        let m = AutoMerger::new(d.clone(), || true);
        assert_eq!(m.tick(), ["o/app#24"]);
        assert!(calls(&gh).contains("pr merge 24 --repo o/app --squash --match-head-commit m4"), "{}", calls(&gh));
        assert_eq!(d.get("o/app#24").unwrap().merged_by.as_deref(), Some("tower"));
        // Reported for the migration, the one into main: still never.
        for (prs, k) in [(&a, "o/app#21"), (&b, "o/app#22")] {
            let _ = prs.report_check(k, "c1", "passed", "12 tests passed", "t7");
            assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty(), "{k}");
        }
        assert!(!calls(&gh).contains("pr merge 21") && !calls(&gh).contains("pr merge 22"));
    }

    #[test]
    fn a_push_that_brings_a_migration_is_read_before_the_merge_and_stops_it() {
        let gh = fake_gh("auto-push");
        serve(&gh, 31, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 31, &ui(), true);
        pass_all(&prs, "o/app#31");
        // A new commit with a migration, seen by the poll (head s2), not yet read.
        serve(&gh, 31, "dev", &["src/Cart.tsx", "prisma/migrations/2/migration.sql"], "s2");
        prs.poll("o/app#31");
        assert_eq!(prscore::auto_path(&prs.get("o/app#31").unwrap(), true), Path::Waits("its dependents checked at its head commit".into()));
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        let pr = prs.get("o/app#31").unwrap();
        assert!(pr.score.as_ref().unwrap().needs_review && pr.score.as_ref().unwrap().sha == "s2", "{:?}", pr.score);
        assert!(!calls(&gh).contains("pr merge"));
        // A merge GitHub refuses is kept, and the PR is the user's at that commit.
        let gh = fake_gh("auto-refused");
        serve(&gh, 32, "dev", &["src/Cart.tsx"], "r1");
        let prs = found(&gh, 32, &ui(), true);
        pass_all(&prs, "o/app#32");
        // The fake gh refuses: its merge needs a review (as a protected branch would say).
        let script = std::fs::read_to_string(&gh).unwrap().replace(r#""pr merge") sed"#, r#""pr merge") echo "a review is required" >&2; exit 1; sed"#);
        std::fs::write(&gh, script).unwrap();
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        let pr = prs.get("o/app#32").unwrap();
        assert_eq!(pr.auto.as_ref().map(|a| (a.state.as_str(), a.sha.as_str())), Some(("failed", "r1")));
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("a review is required")), "{:?}", prscore::auto_path(&pr, true));
        assert!(m.tick().is_empty(), "not tried again at the same commit");
        assert_eq!(calls(&gh).matches("pr merge").count(), 1);
    }

    /// A low-risk PR into dev that no plan predicted, its session's turn on
    /// it ended with no checks reported: its session is asked once how it
    /// validated it (an empty `missing`: `prscore::unvalidated_note`); not
    /// again at its next turn's end, and never for one that needs review.
    #[test]
    fn an_unplanned_prs_session_is_asked_once_to_report_how_it_validated_it() {
        let gh = fake_gh("auto-ask");
        serve(&gh, 51, "dev", &["src/Cart.tsx"], "w1");
        serve(&gh, 52, "dev", &["db/migrations/0044_x.sql"], "w2");
        let asked = |n: u64| {
            let prs = Prs::at(gh.with_file_name(format!("prs-ask-{n}.json")), gh.clone());
            let gh2 = gh.clone();
            prs.on_score(Box::new(move |pr| {
                let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
                let (files, sha) = (m.paths(), m.head);
                let s = prscore::combine(None, &prscore::real_score(&pr.title, &files), &sha);
                prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
            }));
            let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let t2 = told.clone();
            prs.on_unreported(Box::new(move |pr, missing| {
                t2.lock().unwrap().push(format!("{} [{}]", pr.key(), missing.len()));
                true
            }));
            prs.found(&[("o/app".into(), n)], "t7", "web", Some("shop"), true);
            prs.found(&[("o/app".into(), n)], "t7", "web", Some("shop"), true);
            (prs, told)
        };
        let (prs, told) = asked(51);
        assert_eq!(*told.lock().unwrap(), ["o/app#51 [0]"], "once, at its first turn's end on it");
        assert!(prs.get("o/app#51").unwrap().asked_validation);
        let note = prscore::unvalidated_note(&prs.get("o/app#51").unwrap(), "tower");
        assert!(note.contains("tower validate o/app#51 \"<what it checks>\" passed --evidence"), "{note}");
        let (_, told) = asked(52);
        assert!(told.lock().unwrap().is_empty(), "a migration needs review: nothing to ask for");
    }

    /// 19 Dec: PRs found while their session's turn went on, reviewed and
    /// green by 03:15, whose session (monitors left running) was never asked
    /// how it validated them: twelve merge cards in five days, two of them
    /// waiting for the user from the night to the morning.
    #[test]
    fn a_reviewed_pr_whose_session_was_never_asked_is_asked_and_its_card_waits_for_the_answer() {
        let gh = fake_gh("auto-ask-late");
        let store = |n: u64, reachable: bool| {
            serve(&gh, n, "dev", &["src/Cart.tsx"], "h1");
            let prs = Prs::at(gh.with_file_name(format!("prs-late-{n}.json")), gh.clone());
            let gh2 = gh.clone();
            prs.on_score(Box::new(move |pr| {
                let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
                let (files, sha) = (m.paths(), m.head);
                let s = prscore::combine(None, &prscore::real_score(&pr.title, &files), &sha);
                prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
            }));
            let told = Arc::new(std::sync::Mutex::new(0));
            let t2 = told.clone();
            prs.on_unreported(Box::new(move |_, missing| {
                assert!(missing.is_empty());
                *t2.lock().unwrap() += 1;
                reachable
            }));
            // Every card it ever had, as the daemon syncs them.
            let book = Arc::new(std::sync::Mutex::new((crate::decisions::Book::default(), 0)));
            let (b2, all) = (book.clone(), prs.clone());
            prs.on_change(Box::new(move |_, _| {
                let mut b = b2.lock().unwrap();
                b.1 += b.0.sync_merges(&prscore::for_the_user(&all.list(), true), 1).fresh.len();
            }));
            // Found mid-turn, then its reviewer agrees; no turn end is ever seen.
            prs.found(&[("o/app".into(), n)], "t7", "api", Some("shop"), false);
            let agreed = crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), reviewer: "t9".into(), sha: "h1".into(), ..Default::default() };
            prs.set_review(&format!("o/app#{n}"), Some(agreed));
            (prs, told, book)
        };
        // Asked once at the next look; no card while its answer is waited for.
        let (prs, told, book) = store(81, true);
        let k = "o/app#81";
        assert!(prs.get(k).unwrap().waiting && *told.lock().unwrap() == 0);
        let m = AutoMerger::new(prs.clone(), || true);
        for _ in 0..3 {
            assert!(m.tick().is_empty());
        }
        assert_eq!((*told.lock().unwrap(), book.lock().unwrap().1), (1, 0));
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("its session to report how it validated it (tower validate)".into()));
        // It answers, check by check: merged once it has said all of it, and the user never had a card.
        prs.report_check(k, "Cart tests", "passed", "12 passed", "t7").unwrap();
        assert!(m.tick().is_empty(), "it may still be reporting");
        prs.reported_ago(k, 60_000);
        assert_eq!(m.tick(), [k]);
        assert_eq!(book.lock().unwrap().1, 0);

        // One of its checks failed: the user's, with that said.
        let (prs, _, book) = store(82, true);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        prs.report_check("o/app#82", "Cart tests", "passed", "12 passed", "t7").unwrap();
        prs.report_check("o/app#82", "Totals on a phone", "failed", "cut off at 320 px", "t7").unwrap();
        prs.reported_ago("o/app#82", 60_000);
        assert!(m.tick().is_empty());
        assert_eq!(book.lock().unwrap().1, 1);

        // No answer in ten minutes: its card comes, once, and it isn't asked again.
        let (prs, told, book) = store(83, true);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        prs.validation_waited("o/app#83", crate::history::now_ms() + crate::prs::VALIDATION_WAIT_MS - 1_000);
        assert_eq!(book.lock().unwrap().1, 0);
        prs.validation_waited("o/app#83", crate::history::now_ms() + crate::prs::VALIDATION_WAIT_MS);
        assert!(m.tick().is_empty());
        assert_eq!((*told.lock().unwrap(), book.lock().unwrap().1), (1, 1));
        assert!(matches!(prscore::auto_path(&prs.get("o/app#83").unwrap(), true), Path::Yours(w) if w.contains("hasn't reported")));

        // Its session is gone: nobody to wait for, its card at the next look.
        let (prs, told, book) = store(84, false);
        AutoMerger::new(prs, || true).tick();
        assert_eq!((*told.lock().unwrap(), book.lock().unwrap().1), (1, 1));

        // Auto-merge off: nobody is asked, the card is there as ever.
        let (prs, told, _) = store(85, true);
        AutoMerger::new(prs.clone(), || false).tick();
        assert_eq!(*told.lock().unwrap(), 0);
        assert_eq!(prscore::for_the_user(&prs.list(), false).iter().filter(|p| p.waiting).count(), 1);
    }

    #[test]
    fn a_review_agreed_at_its_head_brings_up_its_merge_card_though_its_sessions_turn_never_ended() {
        // 11 Dec: its session named it mid-turn (`tower validate`), and a Stop hook kept that turn
        // from ending. Reviewed, green and mergeable, it had no merge card for hours.
        let gh = fake_gh("auto-agreed-card");
        serve(&gh, 71, "dev", &["src/Cart.tsx"], "h1");
        let prs = Prs::at(gh.with_file_name("prs-71.json"), gh.clone());
        let gh2 = gh.clone();
        prs.on_score(Box::new(move |pr| {
            // No plan predicted it, and nothing outside depends on it: low risk.
            let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
            let (files, sha) = (m.paths(), m.head);
            let s = prscore::combine(None, &prscore::real_score(&pr.title, &files), &sha);
            prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
        }));
        // The daemon's merge cards: synced at each change of the store, auto-merge on.
        let book = Arc::new(std::sync::Mutex::new(crate::decisions::Book::default()));
        let (b2, all) = (book.clone(), prs.clone());
        prs.on_change(Box::new(move |_, _| {
            b2.lock().unwrap().sync_merges(&prscore::for_the_user(&all.list(), true), 1);
        }));
        let cards = || -> Vec<String> { book.lock().unwrap().open.iter().filter(|d| d.kind == crate::decisions::Kind::Merge).flat_map(|d| d.prs.iter().map(|p| p.key.clone())).collect() };
        let brief = |status: &str, sha: &str| Some(crate::reviews::Brief { status: status.into(), reviewer: "t9".into(), sha: sha.into(), ..Default::default() });
        // Named mid-turn: the tower's, its checks reported, one of them only after the merge.
        prs.found(&[("o/app".into(), 71)], "t7", "api", Some("shop"), false);
        let k = "o/app#71";
        for c in ["Specs", "Types and lint"] {
            prs.report_check(k, c, "passed", "6522 passed", "t7").unwrap();
        }
        prs.report_check(k, "Live on dev after the user's merge", "not_run", "waits for the merge and a dev deploy", "t7").unwrap();
        prs.set_review(k, brief("reviewing", ""));
        assert!(!prs.get(k).unwrap().waiting);
        assert!(cards().is_empty(), "under review: nobody's yet");
        // Its reviewer agrees at its head; its session's turn still hasn't ended.
        prs.set_review(k, brief("agreed", "h1"));
        let pr = prs.get(k).unwrap();
        assert!(pr.waiting, "it waits for the user's merge");
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("didn't all pass")), "{:?}", prscore::auto_path(&pr, true));
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty(), "a check not run: never the tower's merge");
        assert_eq!(cards(), [k], "its merge card, at once");
        // Its session's turn ends on it after all: the same card.
        prs.found(&[("o/app".into(), 71)], "t7", "api", Some("shop"), true);
        assert_eq!(cards(), [k]);
        // A push past the agreement: out of the queue until its reviewer agrees again.
        serve(&gh, 71, "dev", &["src/Cart.tsx"], "h2");
        prs.poll(k);
        assert!(cards().is_empty(), "the agreement is on an older commit");
        prs.set_review(k, brief("agreed", "h2"));
        // (Read again at its new head by the tower's next look, as for any push.)
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("its dependents checked at its head commit".into()));
        assert!(m.tick().is_empty());
        assert_eq!(cards(), [k]);

        // An agreement on an older commit than the one the tower knows: not yet.
        serve(&gh, 72, "dev", &["src/Cart.tsx"], "n2");
        prs.found(&[("o/app".into(), 72)], "t7", "api", Some("shop"), false);
        prs.set_review("o/app#72", brief("agreed", "n1"));
        assert!(!prs.get("o/app#72").unwrap().waiting);
        assert_eq!(cards(), [k]);
        // A draft waits for nobody.
        let mut draft = prs.get("o/app#72").unwrap();
        (draft.draft, draft.review) = (true, brief("agreed", "n2"));
        assert!(!draft.agreed_at_head());

        // A store from before this rule: agreed at its head, never waiting. Read again, it waits,
        // and the first sync (as the daemon's start makes) brings its card; auto-merge off too.
        let mut stuck = prs.get("o/app#72").unwrap();
        (stuck.review, stuck.waiting) = (brief("agreed", "n2"), false);
        let path = gh.with_file_name("prs-before.json");
        std::fs::write(&path, json!({ "prs": [stuck] }).to_string()).unwrap();
        let again = Prs::at(path, gh.clone());
        assert!(again.get("o/app#72").unwrap().waiting);
        let mut b = crate::decisions::Book::default();
        let fresh = b.sync_merges(&prscore::for_the_user(&again.list(), false), 1).fresh;
        assert_eq!(fresh.len(), 1);
        assert_eq!(b.find(&fresh[0]).unwrap().prs[0].key, "o/app#72");
    }

    #[test]
    fn a_pr_whose_planned_checks_did_not_all_pass_never_merges_by_itself_and_its_card_says_which() {
        let gh = fake_gh("auto-checks");
        serve(&gh, 41, "dev", &["src/Cart.tsx"], "v1");
        // Found before its session finished: its checks are waited for, and it is nobody's decision meanwhile.
        let prs = Prs::at(gh.with_file_name("prs-41.json"), gh.clone());
        let gh2 = gh.clone();
        prs.on_score(Box::new(move |pr| {
            let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
            let (files, sha) = (m.paths(), m.head);
            let mut s = prscore::combine(Some(&prscore::score(&ui())), &prscore::real_score(&pr.title, &files), &sha);
            s.planned = Some("p1#2".into());
            prscore::Scored { score: Some(s), validation: Some(planned_checks()), impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
        }));
        let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let t2 = told.clone();
        prs.on_unreported(Box::new(move |pr, missing| {
            t2.lock().unwrap().push(format!("{} {}", pr.key(), missing.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(",")));
            true
        }));
        prs.found(&[("o/app".into(), 41)], "t7", "web", Some("shop"), false);
        let k = "o/app#41";
        prs.set_review(k, Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), ..Default::default() }));
        let m = AutoMerger::new(prs.clone(), || true);
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("its planned checks (c1, c2)".into()));
        assert!(m.tick().is_empty());
        // Its session reports one; then finishes its turn on the PR without the other: not run, and it is told once.
        prs.report_check(k, "c1", "passed", "Cart.test.tsx: 6 passed", "t7").unwrap();
        prs.found(&[("o/app".into(), 41)], "t7", "web", Some("shop"), true);
        assert_eq!(*told.lock().unwrap(), ["o/app#41 c2"]);
        let pr = prs.get(k).unwrap();
        let v = pr.validation.clone().unwrap();
        assert_eq!((v.checks[0].status.as_str(), v.checks[1].status.as_str()), ("passed", "not_run"));
        assert!(m.tick().is_empty(), "a missing check: never merged by the tower");
        assert!(!calls(&gh).contains("pr merge"));
        // Where it shows: the auto path, the card's line, the merge warnings, the decision's option.
        assert_eq!(prscore::auto_path(&pr, true), Path::Yours("planned checks missing: c2 The total on dev matches the order (not run)".into()));
        assert_eq!(v.line(), "Checks missing: c2 The total on dev matches the order (not run) (1 of 2 passed)");
        assert_eq!(prscore::auto_line(&pr, true).as_deref(), Some("Yours to merge: planned checks missing: c2 The total on dev matches the order (not run)."));
        assert!(crate::prs::gate(&pr).warnings.contains(&"Planned checks not all passed: c2 The total on dev matches the order (not run).".to_string()), "{:?}", crate::prs::gate(&pr).warnings);
        let user = prscore::for_the_user(&prs.list(), true);
        assert!(user[0].waiting, "the user's merge decision");
        let mut b = crate::decisions::Book::default();
        let id = b.sync_merges(&user, 1).fresh[0].clone();
        let d = b.find(&id).unwrap();
        assert!(d.pick().is_none(), "never the tower's pick");
        assert!(d.options[0].why.ends_with("Checks missing: c2 The total on dev matches the order (not run) (1 of 2 passed)"), "{}", d.options[0].why);
        assert_eq!(d.view(false)["prs"][0]["validation"]["checks"][1]["status"], "not_run");
        // It failed: still the user's, and said so.
        prs.report_check(k, "c2", "failed", "the total is off by the shipping cost", "t7").unwrap();
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("(failed)")));
        assert!(m.tick().is_empty());
        // A report needs its evidence and a check the plan has.
        assert!(prs.report_check(k, "c2", "passed", "  ", "t7").is_err());
        let wrong = prs.report_check(k, "c9", "passed", "x", "t7").unwrap_err().to_string();
        assert!(wrong.contains("its checks are c1, c2"), "{wrong}");
        // A check of another of its plan's PRs: it is told which it is, and how to say it is another.
        assert!(wrong.contains(&format!("{k} is plan p1's PR 2; if it is another PR of that plan, say which: tower validate {k} --predicted p1:<n>")), "{wrong}");
        assert!(prs.report_check(k, "c2", "maybe", "x", "t7").is_err());
        // Fixed and passed, with its evidence: now it merges by itself.
        prs.report_check(k, "c2", "passed", "/tmp/cart-dev.png", "t7").unwrap();
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Ready);
        assert_eq!(m.tick(), [k]);
        assert!(calls(&gh).contains("pr merge 41 --repo o/app --squash --match-head-commit v1"));
        // A planned PR whose plan lists no checks is the user's too.
        let no_checks = crate::prs::Pr { validation: Some(prscore::Validation::default()), ..prs.get(k).unwrap() };
        assert_eq!(prscore::auto_path(&crate::prs::Pr { state: "open".into(), ..no_checks }, true), Path::Yours("its plan lists no checks for it".into()));
    }

    #[test]
    fn a_session_reports_its_checks_by_the_prs_key_link_or_number() {
        let gh = fake_gh("validate");
        serve(&gh, 51, "dev", &["src/Cart.tsx"], "w1");
        let prs = found(&gh, 51, &ui(), true);
        let validate = super::super::validate;
        // By its key; then its link; then #51 (the caller's own).
        let v = validate(&prs, "o/app#51", "c1", "passed", "Cart.test.tsx: 6 passed", Some("t7")).unwrap();
        assert_eq!((v["pr"].as_str(), v["validation"]["checks"][0]["status"].as_str(), v["validation"]["checks"][0]["by"].as_str()), (Some("o/app#51"), Some("passed"), Some("t7")));
        validate(&prs, "https://github.com/o/app/pull/51", "c2", "not-run", "dev is down", Some("t7")).unwrap();
        assert_eq!(prs.get("o/app#51").unwrap().validation.unwrap().checks[1].status, "not_run");
        let v = validate(&prs, "#51", "c2", "passed", "/tmp/dev.png", Some("t7")).unwrap();
        assert_eq!(v["line"], "Both planned checks passed");
        // Shown without a check named; refused without its evidence or for a PR nobody knows.
        assert_eq!(validate(&prs, "#51", "", "", "", Some("t7")).unwrap()["validation"]["checks"].as_array().unwrap().len(), 2);
        assert!(validate(&prs, "#51", "c1", "passed", "", Some("t7")).unwrap_err().to_string().contains("evidence"));
        assert!(validate(&prs, "#99", "c1", "passed", "x", Some("t7")).unwrap_err().to_string().contains("no open PR #99"));
        assert!(validate(&prs, "o/app#77", "c1", "passed", "x", None).unwrap_err().to_string().contains("run this from the session that opened it"));
        assert!(!calls(&gh).contains("pr merge"));
    }

    /// A store with one PR scored as the daemon scores it: its plan's
    /// prediction (low risk), its own files, and who depends on what its
    /// diff changes in the repos under `root`; its checks passed, its reviewer agreed.
    fn found_with_diff(gh: &std::path::Path, n: u64, diff: &str, root: &std::path::Path) -> Prs {
        std::fs::write(gh.with_file_name(format!("diff-{n}.patch")), diff).unwrap();
        let prs = Prs::at(gh.with_file_name(format!("prs-{n}.json")), gh.to_path_buf());
        let (gh2, roots) = (gh.to_path_buf(), vec![root.to_path_buf()]);
        prs.on_score(Box::new(move |pr| {
            let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
            let impact = crate::impact::of_pr(&pr.repo, &m, &roots);
            let (files, sha) = (m.paths(), m.head);
            let real = prscore::union(&prscore::real_score(&pr.title, &files), &impact.score());
            let mut s = prscore::combine(Some(&prscore::score(&ui())), &real, &sha);
            s.planned = Some("p1#1".into());
            prscore::Scored { score: Some(s), validation: Some(planned_checks()), impact: Some(impact) }
        }));
        prs.found(&[("o/shop-api".into(), n)], "t7", "api", Some("shop"), true);
        let k = crate::prs::key("o/shop-api", n);
        pass_all(&prs, &k);
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), ..Default::default() }));
        prs
    }

    fn serve_api(gh: &std::path::Path, n: u64, files: &[&str], sha: &str) {
        serve(gh, n, "dev", files, sha);
        let f = gh.with_file_name(format!("pr-{n}.json"));
        let text = std::fs::read_to_string(&f).unwrap().replace("o/app/pull", "o/shop-api/pull");
        std::fs::write(f, text).unwrap();
    }

    #[test]
    fn a_pr_that_breaks_another_repos_code_is_flagged_and_never_merged_by_the_tower() {
        let root = crate::impact::tests::scratch("auto-breaking");
        let gh = fake_gh("auto-breaking");
        serve_api(&gh, 61, &["src/money.ts", "src/api/messages.ts"], "b1");
        let prs = found_with_diff(&gh, 61, crate::impact::tests::BREAKING, &root);
        let k = "o/shop-api#61";
        let pr = prs.get(k).unwrap();
        // Its score: a breaking change, naming what breaks and who uses it.
        let s = pr.score.clone().unwrap();
        assert!(s.needs_review && s.flags.contains(&"breaking".to_string()), "{s:?}");
        assert!(s.line.contains("renames formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:4 in renderTotal"), "{}", s.line);
        let i = pr.impact.clone().unwrap();
        assert!(i.dependents.iter().any(|d| d.said() == "shop-web src/cart/Total.tsx:4 in renderTotal"), "{:?}", i.dependents);
        assert!(i.dependents.iter().any(|d| d.said() == "shop-web src/inbox/api.ts:3 in loadMessages"), "{:?}", i.dependents);
        // The warning on the card, and before a merge; never the tower's merge, never its pick.
        assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w.starts_with("Breaking change: renames formatTotal to formatAmount")), "{:?}", crate::prs::gate(&pr).warnings);
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("a breaking change")));
        let m = AutoMerger::new(prs.clone(), || true).with_roots({
            let root = root.clone();
            move || vec![root.clone()]
        });
        assert!(m.tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"));
        let mut b = crate::decisions::Book::default();
        let id = b.sync_merges(&prscore::for_the_user(&prs.list(), true), 1).fresh[0].clone();
        let d = b.find(&id).unwrap();
        assert!(d.pick().is_none());
        assert_eq!(d.view(false)["prs"][0]["impact"]["dependents"][0]["repo"], "shop-api");
    }

    /// A break is reported (`tower impact`) while the tower searches who
    /// depends on the PR, right before it merges it itself: the report
    /// stays, and stops the merge. (`roots` is asked for before the search.)
    #[test]
    fn a_break_reported_during_the_search_stops_the_towers_merge() {
        let gh = fake_gh("auto-break-meanwhile");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = found(&gh, 12, &ui(), true);
        pass_all(&prs, "o/app#12");
        assert_eq!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Ready);
        let store = prs.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_roots(move || {
            store.report_impact("o/app#12", "breaks", "the till reads the total this takes away", "t9").unwrap();
            vec![]
        });
        assert!(m.tick().is_empty());
        stopped_by_the_break(&prs, &gh);
    }

    /// It stands, open and the user's to decide, with what was reported on it.
    fn stopped_by_the_break(prs: &Prs, gh: &std::path::Path) {
        let pr = prs.get("o/app#12").unwrap();
        let said: Vec<_> = pr.impact.iter().flat_map(|i| i.reports.iter().map(|r| r.verdict.as_str())).collect();
        assert!(said.contains(&"breaks"), "the report is kept: {said:?}");
        assert!(!calls(gh).contains("pr merge"), "{}", calls(gh));
        assert_eq!((pr.state.as_str(), pr.auto.as_ref()), ("open", None), "stopped, not failed");
        assert!(matches!(auto_path(&pr, true), Path::Yours(_)), "{:?}", auto_path(&pr, true));
    }

    /// The last moment there is: GitHub is asked once more at the merge
    /// itself, and the break comes while it answers.
    #[test]
    fn a_break_reported_right_before_the_merge_stops_it_too() {
        let gh = fake_gh("auto-break-last");
        // The look after the merge method was asked is the merge's own: held while `last` is there.
        let script = std::fs::read_to_string(&gh).unwrap();
        let (view, repo) = ("  \"pr view\") ", "  \"repo view\") ");
        assert!(script.contains(view) && script.contains(repo));
        let script = script
            .replace(view, &format!("{view}[ -f \"$D/next\" ] && touch \"$D/asked\" && while [ -f \"$D/last\" ]; do sleep 0.02; done; "))
            .replace(repo, &format!("{repo}touch \"$D/next\"; "));
        std::fs::write(&gh, script).unwrap();
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = found(&gh, 12, &ui(), true);
        pass_all(&prs, "o/app#12");
        let (last, asked) = (gh.with_file_name("last"), gh.with_file_name("asked"));
        std::fs::write(&last, "").unwrap();
        let m = AutoMerger::new(prs.clone(), || true);
        std::thread::scope(|scope| {
            let merging = scope.spawn(|| m.tick());
            let t = std::time::Instant::now();
            while !asked.exists() {
                assert!(t.elapsed().as_secs() < 20 && !merging.is_finished(), "it never came to the merge: {}", calls(&gh));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            prs.report_impact("o/app#12", "breaks", "the till reads the total this takes away", "t9").unwrap();
            std::fs::remove_file(&last).unwrap();
            assert!(merging.join().unwrap().is_empty());
        });
        stopped_by_the_break(&prs, &gh);
    }

    /// PR 74 takes `formatTotal` away, which nobody calls when it is found. `then` is done once the
    /// tower has looked at it and at its base, before its checks are through; the look after that is what is returned.
    fn merged_after(name: &str, then: impl Fn(&std::path::Path, &std::path::Path)) -> (Vec<String>, Prs, String) {
        let gh = fake_gh(name);
        let root = gh.with_file_name("work");
        crate::impact::tests::repo(&root, "shop-api", &[("src/money.ts", "export function formatTotal(cents: number): string {\n  return (cents / 100).toFixed(2);\n}\n")]);
        crate::impact::tests::repo(&root, "shop-web", &[("src/cart/Total.tsx", "export const none = 1;\n")]);
        serve_api(&gh, 74, &["src/money.ts"], "s1");
        let diff = "diff --git a/src/money.ts b/src/money.ts\n--- a/src/money.ts\n+++ b/src/money.ts\n@@ -1,3 +1,3 @@\n-export function formatTotal(cents: number): string {\n+export function formatAmount(cents: number): string {\n   return (cents / 100).toFixed(2);\n }\n";
        let prs = found_with_diff(&gh, 74, diff, &root);
        let k = "o/shop-api#74";
        let checks = |state: &str, end: &str| github_says_of(&gh, 74, |v| v["statusCheckRollup"] = json!([{"__typename":"CheckRun","name":"test","status":state,"conclusion":end}]));
        checks("IN_PROGRESS", "");
        prs.poll(k);
        let roots = root.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_roots(move || vec![roots.clone()]);
        assert!(m.tick().is_empty());
        assert!(matches!(auto_path(&prs.get(k).unwrap(), true), Path::Waits(_)), "only its checks are missing: {:?}", auto_path(&prs.get(k).unwrap(), true));
        then(&gh, &root);
        checks("COMPLETED", "SUCCESS");
        prs.poll(k);
        let merged = m.tick();
        let calls = calls(&gh);
        (merged, prs, calls)
    }

    fn github_says_of(gh: &std::path::Path, n: u64, change: impl Fn(&mut Value)) {
        let f = gh.with_file_name(format!("pr-{n}.json"));
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        change(&mut v);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    fn a_caller_comes(root: &std::path::Path) {
        crate::impact::tests::repo(root, "shop-web", &[("src/cart/Total.tsx", "import { formatTotal } from 'shop-api/money';\n\nexport function renderTotal(cents: number) {\n  return <span>{formatTotal(cents)}</span>;\n}\n")]);
    }

    /// Nothing happens in between: it merges.
    #[test]
    fn rg_nobody_calls_it_and_it_merges() {
        assert_eq!(merged_after("rg-none", |_, _| ()).0, ["o/shop-api#74"]);
        assert_eq!(merged_after("rg-none-base", |gh, _| std::fs::write(gh.with_file_name("tip"), "base1").unwrap()).0, ["o/shop-api#74"]);
    }

    /// Another repo calls it by now: the search right before the merge finds that.
    #[test]
    fn rg_a_caller_that_came_since_the_last_search_stops_the_merge() {
        let (merged, prs, calls) = merged_after("rg-caller", |_, root| a_caller_comes(root));
        assert!(merged.is_empty() && !calls.contains("pr merge"), "{calls}");
        assert!(prs.get("o/shop-api#74").unwrap().impact.unwrap().breaks());
    }

    /// The same, and its base went on less than a minute ago (the tower merged another PR into it).
    #[test]
    fn rg_a_caller_that_came_stops_the_merge_when_its_base_moved_too() {
        let (merged, prs, calls) = merged_after("rg-caller-base", |gh, root| {
            a_caller_comes(root);
            std::fs::write(gh.with_file_name("tip"), "base1").unwrap();
        });
        assert!(merged.is_empty() && !calls.contains("pr merge"), "merged on a search from before the caller came: {:?}", prs.get("o/shop-api#74").unwrap().impact);
    }

    /// `happens` while GitHub answers the n-th question of the look that merges PR 12, for every n, with
    /// its base moved just before or not. `then` gets each: that question, whether the merge was asked for by then, and what was merged.
    fn at_every_question(name: &str, happens: impl Fn(&Prs, &std::path::Path), then: impl Fn(&str, bool, &[String], &Prs, &std::path::Path)) {
        for moved in [false, true] {
            let mut asked = 0;
            for n in 1.. {
                let (gh, prs) = low_risk(&format!("{name}-{moved}-{n}"));
                let m = AutoMerger::new(prs.clone(), || true);
                if moved {
                    m.tips.lock().unwrap().insert(("o/app".into(), "dev".into()), (crate::history::now_ms(), Some("base-1".into())));
                    prs.look_again("o/app#12", |p| p.impact.iter_mut().for_each(|i| i.base = "base-1".into()));
                }
                let before = calls(&gh).lines().count();
                // The n-th question from here on waits until it has happened. (`silent`: it and all after it get no answer.)
                let wait = format!("n=$(wc -l < \"$D/calls.log\" | tr -d ' '); [ $n = {} ] && {{ touch \"$D/there\"; while [ ! -f \"$D/done\" ]; do sleep 0.01; done; }}\n[ $n -ge {} ] && [ -f \"$D/silent\" ] && exit 1\ncase \"$1 $2\" in", before + n, before + n);
                // (And it holds a merge to the commit it is pinned to, as GitHub does.)
                let pin = "\"pr merge\") grep -q \"\\\"headRefOid\\\":\\\"${@: -1}\\\"\" \"$D/pr-$3.json\" || { echo 'Head branch was modified. Review and try the merge again.' >&2; exit 1; }; ";
                std::fs::write(&gh, std::fs::read_to_string(&gh).unwrap().replace("case \"$1 $2\" in", &wait).replace("\"pr merge\") ", pin)).unwrap();
                let there = gh.with_file_name("there");
                let merged = std::thread::scope(|scope| {
                    let t = scope.spawn(|| m.tick());
                    while !there.exists() && !t.is_finished() {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    if there.exists() {
                        happens(&prs, &gh);
                        std::fs::write(gh.with_file_name("done"), "").unwrap();
                    }
                    t.join().unwrap()
                });
                if !there.exists() {
                    assert_eq!(merged, ["o/app#12"], "nothing happened: it merges");
                    break;
                }
                asked = n;
                let all = calls(&gh);
                let questions: Vec<&str> = all.lines().skip(before).take(n).collect();
                let too_late = questions.iter().any(|l| l.starts_with("pr merge"));
                then(&format!("base moved before: {moved}, question {n}: {}", questions.last().unwrap()), too_late, &merged, &prs, &gh);
            }
            assert!(asked >= 7, "it asked {asked} times");
        }
    }

    /// A break, whenever it is reported: never lost, and the merge stopped. (Called clean right after: a break stands all the same.)
    #[test]
    fn rg_a_break_reported_at_any_moment_is_kept_and_stops_the_merge() {
        let report = |prs: &Prs| {
            prs.report_impact("o/app#12", "breaks", "the till reads the total this takes away", "t9").unwrap();
            prs.report_impact("o/app#12", "clean", "compiled it", "t7").unwrap();
        };
        at_every_question("rg-break", |prs, _| report(prs), |at, too_late, merged, prs, _| {
            assert!(prs.get("o/app#12").unwrap().impact.unwrap().breaks(), "lost, {at}");
            assert_eq!(merged.is_empty(), !too_late, "{at}");
        });
    }

    /// Its base goes on, whenever: what is merged was read against the base as it is then.
    #[test]
    fn rg_a_base_that_moves_at_any_moment_is_never_merged_into_unread() {
        at_every_question("rg-base", |_, gh| std::fs::write(gh.with_file_name("tip"), "base1").unwrap(), |at, too_late, merged, prs, _| {
            let read = prs.get("o/app#12").unwrap().impact.unwrap().base;
            assert!(too_late || merged.is_empty() || read == "base1", "merged as read against {read}, {at}");
        });
    }

    /// A push, whenever: not merged (at the merge itself GitHub refuses, by the commit it is pinned to).
    #[test]
    fn rg_a_push_at_any_moment_stops_the_merge() {
        at_every_question("rg-push", |_, gh| github_says(gh, |v| v["headRefOid"] = json!("h2")), |at, too_late, merged, prs, _| {
            assert!(merged.is_empty() || too_late && !at.contains(": pr merge"), "{at}");
            // Nor is it given up: looked at again with its new commit.
            prs.poll("o/app#12");
            assert!(!matches!(auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w.contains("couldn't merge")), "{at}");
        });
    }

    /// GitHub says nothing any more, from whichever question on: not merged.
    #[test]
    fn rg_github_silent_from_any_moment_on_stops_the_merge() {
        at_every_question("rg-silent", |_, gh| std::fs::write(gh.with_file_name("silent"), "").unwrap(), |at, too_late, merged, _, gh| {
            let open = std::fs::read_to_string(gh.with_file_name("pr-12.json")).unwrap().contains("\"OPEN\"");
            assert!(too_late || merged.is_empty() && open, "{at}");
        });
    }

    /// The plan's prediction is given to it (`tower plan remap`) while it is read again.
    #[test]
    fn a_prediction_given_during_the_search_stays() {
        let gh = fake_gh("auto-remap-meanwhile");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = found(&gh, 12, &ui(), false);
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "def");
        prs.poll("o/app#12");
        let store = prs.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_roots(move || {
            store.set_planned("o/app#12", Some("p7#3".into()), Some(planned_checks()));
            vec![]
        });
        m.tick();
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.score.as_ref().unwrap().planned.as_deref(), pr.validation.unwrap().checks.len()), (Some("p7#3"), 2));
        assert_eq!(pr.score.unwrap().sha, "def", "and it was read at its head");
    }

    #[test]
    fn a_purely_internal_change_breaks_nothing_and_still_merges_by_itself() {
        let root = crate::impact::tests::scratch("auto-internal");
        let gh = fake_gh("auto-internal");
        serve_api(&gh, 62, &["src/util.ts"], "i1");
        let prs = found_with_diff(&gh, 62, crate::impact::tests::INTERNAL, &root);
        let k = "o/shop-api#62";
        let pr = prs.get(k).unwrap();
        assert!(!pr.score.as_ref().unwrap().needs_review, "{:?}", pr.score);
        assert_eq!(pr.impact.as_ref().unwrap().line(), "Nothing outside depends on what it changes (no name others can use changes; searched 3 repos)");
        assert_eq!(prscore::auto_path(&pr, true), Path::Ready);
        // A push that renames something others use is read before the merge, and stops it.
        std::fs::write(gh.with_file_name("diff-62.patch"), crate::impact::tests::BREAKING).unwrap();
        serve_api(&gh, 62, &["src/util.ts", "src/money.ts"], "i2");
        prs.poll(k);
        let m = AutoMerger::new(prs.clone(), || true).with_roots({
            let root = root.clone();
            move || vec![root.clone()]
        });
        assert!(m.tick().is_empty(), "the push breaks shop-web: not merged");
        let pr = prs.get(k).unwrap();
        assert!(pr.impact.as_ref().unwrap().breaks() && pr.impact.as_ref().unwrap().sha == "i2");
        assert!(!calls(&gh).contains("pr merge"));
        // Back to the internal change: merged by the tower.
        std::fs::write(gh.with_file_name("diff-62.patch"), crate::impact::tests::INTERNAL).unwrap();
        serve_api(&gh, 62, &["src/util.ts"], "i3");
        prs.poll(k);
        // (Its score keeps what it once found: the user's now, as a once-breaking PR should be.)
        assert!(m.tick().is_empty());
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(_)));
    }

    /// A PR's record as the search's older rules left it, for one whose
    /// removed Go locals (`x := …`) they took for API fields: what it found,
    /// two clean checks recorded before the tower kept their commit, and its
    /// score with the search's reason unmarked. Returns what its files alone give.
    fn as_old_rules_left_it(prs: &Prs, k: &str, files: &[&str; 2], drifted: bool) -> prscore::Score {
        let field = |name: &str| crate::impact::Thing { kind: "field".into(), name: name.into(), change: "removed".into(), file: files[0].into(), ..Default::default() };
        let dep = |repo: &str, file: &str, line: u32| crate::impact::Dependent { repo: repo.into(), file: file.into(), line, uses: "maxRetries".into(), ..Default::default() };
        let clean = |by: &str| crate::impact::Report { verdict: "clean".into(), text: "go build, vet and test pass; the hits only share the name".into(), by: by.into(), at_ms: 1, sha: String::new() };
        let old = crate::impact::Impact {
            repo: "shop-api".into(),
            things: vec![field("throttleBackoff"), field("maxRetries")],
            dependents: vec![dep("media-api", "src/settings/retry.ts", 3), dep("media-api", "src/answers/picker.ts", 2), dep("file-fetcher", "internal/fetch/web/web.go", 4)],
            searched: vec!["clip-analyzer".into(), "file-fetcher".into(), "media-api".into()],
            reports: vec![clean("t1"), clean("t2")],
            sha: "g1".into(),
            rules: 0,
            ..Default::default()
        };
        // Its score as it was made then: the search's reason, unmarked.
        let mut said = old.score();
        said.from_impact = false;
        // Its words from an earlier push's search, which found more.
        if drifted {
            said.reasons[0] = said.reasons[0].replace(" and 2 more", " and 6 more");
            assert!(said.reasons[0].ends_with(" and 6 more)"), "{said:?}");
        }
        // (Its title gives a reason too, on GitHub as here.)
        let title = "Release the model pacing";
        let f = prs.gh().with_file_name(format!("pr-{}.json", prs.get(k).unwrap().number));
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replacen(&format!("\"title\":\"PR {}\"", prs.get(k).unwrap().number), &format!("\"title\":\"{title}\""), 1)).unwrap();
        prs.poll(k);
        let real = prscore::real_score(title, &files.map(String::from));
        let s = prscore::combine(None, &prscore::union(&real, &said), "g1");
        assert!(s.flags.contains(&"breaking".to_string()) && s.flags.len() > 1 && !s.from_impact, "{s:?}");
        prs.set_impact(k, Some(old));
        prs.set_score(k, Some(s));
        real
    }

    #[test]
    fn a_pr_found_breaking_by_older_rules_is_read_again_and_its_breaking_reason_goes() {
        // The shape of one the old rules got wrong: a Go module's PR whose removed locals (`x := …`)
        // were taken for API fields, used by a TypeScript config key and another module's struct field
        // of the same name; two clean checks recorded before the tower kept their commit; its score
        // needs review for that, its workflow and its release.
        let root = crate::impact::tests::go_scratch("auto-go-locals");
        let gh = fake_gh("auto-go-locals");
        let files = ["internal/bedrock/client.go", ".github/workflows/release.yml"];
        serve_api(&gh, 64, &files, "g1");
        let prs = found_with_diff(&gh, 64, crate::impact::tests::GO_LOCALS, &root);
        let k = "o/shop-api#64";
        let real = as_old_rules_left_it(&prs, k, &files, false);
        let pr = prs.get(k).unwrap();
        assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w.starts_with("Breaking change: removes the field maxRetries")), "{:?}", crate::prs::gate(&pr).warnings);
        // One look: read again by the newer rules, at the same head.
        let m = AutoMerger::new(prs.clone(), || true).with_roots({
            let root = root.clone();
            move || vec![root.clone()]
        });
        assert!(m.tick().is_empty(), "still needs review for its workflow: never the tower's merge");
        let pr = prs.get(k).unwrap();
        let i = pr.impact.clone().unwrap();
        assert!(i.things.is_empty() && i.dependents.is_empty() && !i.breaks() && i.rules == crate::impact::RULES && i.sha == "g1", "{i:?}");
        assert_eq!(i.reports.len(), 2, "its reports stay");
        let s = pr.score.clone().unwrap();
        assert!(s.needs_review && !s.flags.contains(&"breaking".to_string()) && !s.line.contains("a breaking change") && s.sha == "g1", "{s:?}");
        assert_eq!(s.flags, real.flags, "its other reasons as they were");
        let warnings = crate::prs::gate(&pr).warnings;
        assert!(!warnings.iter().any(|w| w.to_lowercase().contains("a breaking change") || w.starts_with("Breaking change")), "{warnings:?}");
        // Read once: the next look leaves it.
        let read = calls(&gh).matches("api graphql").count();
        m.tick();
        assert_eq!(calls(&gh).matches("api graphql").count(), read);
    }

    #[test]
    fn a_merged_pr_found_breaking_by_older_rules_is_read_again_when_asked() {
        let root = crate::impact::tests::go_scratch("asked-go-locals");
        let gh = fake_gh("asked-go-locals");
        let files = ["internal/bedrock/client.go", ".github/workflows/release.yml"];
        serve_api(&gh, 66, &files, "m1");
        let prs = found_with_diff(&gh, 66, crate::impact::tests::GO_LOCALS, &root);
        let k = "o/shop-api#66";
        let real = as_old_rules_left_it(&prs, k, &files, true);
        // Merged meanwhile: no look reads it again.
        let f = gh.with_file_name("pr-66.json");
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"OPEN\"", "\"MERGED\"")).unwrap();
        assert!(prs.merged(k, "mac").is_some_and(|p| p.state == "merged"));
        let roots = {
            let root = root.clone();
            move || vec![root.clone()]
        };
        // Asked by its key (`tower impact`): read again first, so it says what the rules now find.
        let v = super::super::impact_request(&prs, k, "", "", Some("t7"), &roots).unwrap();
        assert_eq!((v["breaks"].as_bool(), v["impact"]["dependents"].as_array().map(Vec::len), v["impact"]["rules"].as_u64()), (Some(false), Some(0), Some(crate::impact::RULES as u64)), "{v}");
        assert_eq!(v["line"], "Nothing outside depends on what it changes (no name others can use changes; searched 3 repos; checked: go build, vet and test pass; the hits only share the name)");
        let pr = prs.get(k).unwrap();
        let s = pr.score.clone().unwrap();
        assert!(pr.state == "merged" && s.flags == real.flags && !s.line.contains("a breaking change"), "{s:?}");
        // Asked again: by the rules it has now, not read again.
        let read = calls(&gh).matches("api graphql").count();
        super::super::impact_request(&prs, k, "", "", Some("t7"), &roots).unwrap();
        assert_eq!(calls(&gh).matches("api graphql").count(), read);
    }

    #[test]
    fn a_clean_check_at_its_head_clears_what_the_search_found_and_its_breaking_reason() {
        let root = crate::impact::tests::scratch("impact-cleared");
        let gh = fake_gh("impact-cleared");
        serve_api(&gh, 65, &["src/money.ts", "src/api/messages.ts"], "c1");
        let prs = found_with_diff(&gh, 65, crate::impact::tests::BREAKING, &root);
        let report = super::super::impact_report;
        let k = "o/shop-api#65";
        let s = prs.get(k).unwrap().score.unwrap();
        assert!(s.from_impact && s.line.contains("a breaking change"), "{s:?}");
        // The reviewer type-checked and tested the dependents at its head: nothing breaks.
        let v = report(&prs, k, "clean", "tsc --noEmit and npm test in shop-web pass against it", Some("t9")).unwrap();
        assert_eq!((v["breaks"].as_bool(), v["uncleared"].is_null()), (Some(false), true), "{v}");
        assert!(v["line"].as_str().unwrap().starts_with("Nothing outside breaks (checked at its head c1 by t9: tsc --noEmit"), "{v}");
        let pr = prs.get(k).unwrap();
        let s = pr.score.clone().unwrap();
        assert!(!s.flags.contains(&"breaking".to_string()) && !s.line.contains("a breaking change"), "{s:?}");
        assert!(!crate::prs::gate(&pr).warnings.iter().any(|w| w.to_lowercase().contains("a breaking change") || w.starts_with("Breaking change")), "{:?}", crate::prs::gate(&pr).warnings);
        // Low risk into dev, its checks passed and its reviewer agreed: the tower's own merge may take it now.
        assert_eq!(prscore::auto_path(&pr, true), Path::Ready);
        // A push: read again at its new head, where the check at c1 doesn't count; the answer says why.
        serve_api(&gh, 65, &["src/money.ts", "src/api/messages.ts"], "c2");
        prs.poll(k);
        let m = AutoMerger::new(prs.clone(), || true).with_roots({
            let root = root.clone();
            move || vec![root.clone()]
        });
        assert!(m.tick().is_empty());
        let v = report(&prs, k, "", "", Some("t7")).unwrap();
        assert_eq!(v["breaks"], true);
        assert_eq!(v["uncleared"], "the clean check by t9 was made at c1, not at c2, the commit whose diff the search read: check again at it");
        assert!(prs.get(k).unwrap().score.unwrap().line.contains("a breaking change"));
        // Checked again at c2: cleared there.
        let v = report(&prs, k, "clean", "tsc --noEmit and npm test in shop-web pass at c2", Some("t9")).unwrap();
        assert_eq!(v["breaks"], false, "{v}");
        assert!(!prs.get(k).unwrap().score.unwrap().line.contains("a breaking change"));
    }

    #[test]
    fn the_reviewer_reports_a_break_it_found_by_running_the_dependents_tests() {
        let root = crate::impact::tests::scratch("impact-report");
        let gh = fake_gh("impact-report");
        serve_api(&gh, 63, &["src/util.ts"], "r1");
        let prs = found_with_diff(&gh, 63, crate::impact::tests::INTERNAL, &root);
        let report = super::super::impact_report;
        let k = "o/shop-api#63";
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Ready);
        // Shown; a clean run noted; then a break the search couldn't see: a breaking change, never merged by the tower.
        let v = report(&prs, "#63", "", "", Some("t7")).unwrap();
        assert_eq!((v["breaks"].as_bool(), v["impact"]["searched"].as_array().map(Vec::len)), (Some(false), Some(3)));
        report(&prs, k, "clean", "tsc --noEmit in shop-web: no errors", Some("t9")).unwrap();
        assert!(prs.get(k).unwrap().impact.unwrap().line().ends_with("checked: tsc --noEmit in shop-web: no errors)"));
        let v = report(&prs, k, "breaks", "the mobile app's sync reads clean() (shop-mobile src/sync.kt syncAll): its tests fail", Some("t9")).unwrap();
        assert_eq!(v["breaks"], true);
        let pr = prs.get(k).unwrap();
        let s = pr.score.clone().unwrap();
        assert!(s.needs_review && s.line == "Needs review: a breaking change (the mobile app's sync reads clean() (shop-mobile src/sync.kt syncAll): its tests fail)", "{s:?}");
        assert_eq!(s.planned.as_deref(), Some("p1#1"), "still its plan's");
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.starts_with("Needs review: a breaking change (the mobile app's sync reads clean()")));
        assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w.starts_with("Breaking change: the mobile app's sync")));
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"));
        assert!(report(&prs, k, "breaks", " ", Some("t9")).is_err());
    }

    /// Reviewed, its checks reported, CI green: the tower's to merge at its next look.
    fn low_risk(tag: &str) -> (std::path::PathBuf, Prs) {
        let gh = fake_gh(tag);
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "h1");
        let prs = found(&gh, 12, &ui(), true);
        pass_all(&prs, "o/app#12");
        assert_eq!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Ready);
        (gh, prs)
    }

    /// What GitHub says of PR 12 from now on, with `change` made to it.
    fn github_says(gh: &std::path::Path, change: impl Fn(&mut Value)) {
        let f = gh.with_file_name("pr-12.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        change(&mut v);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// Its base changed on GitHub since the last look (`gh pr edit --base
    /// main`): no new commit, so the pinned head doesn't stop it. It is the
    /// user's then, with why, and never `auto: failed`.
    #[test]
    fn a_pr_moved_onto_main_since_the_last_look_is_not_merged() {
        let (gh, prs) = low_risk("auto-base-moved");
        github_says(&gh, |v| v["baseRefName"] = json!("main"));
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!((pr.base.as_str(), pr.auto.is_none()), ("main", true));
        assert_eq!(prscore::auto_path(&pr, true), Path::Yours("it merges into main: that ships to production".into()));
    }

    /// Reviewed for another branch than it merges into now, or for one not
    /// known: the user's, with why. Its reviewer's word is for that branch.
    #[test]
    fn an_agreement_counts_for_the_branch_it_was_reviewed_for_only() {
        let (gh, prs) = low_risk("auto-other-base");
        let m = AutoMerger::new(prs.clone(), || true);
        for (base, why) in [("main", "it was reviewed for merging into main, and merges into dev now"), ("develop", "it was reviewed for merging into develop, and merges into dev now"), ("", "whether it was reviewed for dev isn't known")] {
            prs.set_review("o/app#12", Some(crate::reviews::Brief { status: "agreed".into(), base: base.into(), sha: "h1".into(), ..Default::default() }));
            assert_eq!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(why.into()));
            assert!(m.tick().is_empty());
        }
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
    }

    /// GitHub doesn't answer at the last look: what it said before isn't taken for now.
    #[test]
    fn github_silent_at_the_last_look_stops_the_merge() {
        let (gh, prs) = low_risk("auto-silent");
        let m = AutoMerger::new(prs.clone(), || true);
        std::fs::remove_file(gh.with_file_name("pr-12.json")).unwrap();
        let e = m.last_look(&prs.get("o/app#12").unwrap(), "h1").unwrap_err();
        assert!(e.starts_with("GitHub couldn't say how it stands now"), "{e}");
        assert!(m.tick().is_empty() && !calls(&gh).contains("pr merge"));
    }

    /// CI at the same commit runs again, failed, or says nothing since the
    /// last look: not merged, and not given up either. Green again, it merges.
    #[test]
    fn checks_that_run_again_fail_or_are_gone_at_the_merge_stop_it_until_they_pass() {
        let run = |name: &str, status: &str, end: &str| json!({"__typename":"CheckRun","name":name,"status":status,"conclusion":end});
        let green = json!([run("test", "COMPLETED", "SUCCESS"), run("build", "COMPLETED", "SUCCESS")]);
        for (tag, checks) in [
            ("running", json!([run("test", "IN_PROGRESS", ""), run("build", "COMPLETED", "SUCCESS")])),
            ("failed", json!([run("test", "COMPLETED", "FAILURE"), run("build", "COMPLETED", "SUCCESS")])),
            ("none", json!([])),
        ] {
            let (gh, prs) = low_risk(&format!("auto-ci-{tag}"));
            github_says(&gh, |v| v["statusCheckRollup"] = green.clone());
            prs.poll("o/app#12");
            assert_eq!(prs.get("o/app#12").unwrap().checks.total, 2);
            github_says(&gh, |v| v["statusCheckRollup"] = checks.clone());
            let m = AutoMerger::new(prs.clone(), || true);
            for _ in 0..3 {
                assert!(m.tick().is_empty(), "{tag}");
            }
            assert!(!calls(&gh).contains("pr merge"), "{tag}: {}", calls(&gh));
            assert!(prs.get("o/app#12").unwrap().auto.is_none(), "{tag}: looked at again, not given up");
            github_says(&gh, |v| v["statusCheckRollup"] = green.clone());
            prs.poll("o/app#12");
            assert_eq!(m.tick(), ["o/app#12"], "{tag}: green again");
        }
    }

    /// Fewer checks than a moment before, those left all passed (a workflow
    /// run again makes its later jobs' checks as it reaches them): left for
    /// that look. Still so at the next one, what is there is what counts.
    #[test]
    fn a_check_gone_since_the_look_before_leaves_it_for_one_look() {
        let run = |name: &str| json!({"__typename":"CheckRun","name":name,"status":"COMPLETED","conclusion":"SUCCESS"});
        let (gh, prs) = low_risk("auto-ci-one-gone");
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("test"), run("build")]));
        prs.poll("o/app#12");
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("build")]));
        let e = AutoMerger::new(prs.clone(), || true).last_look(&prs.get("o/app#12").unwrap(), "h1").unwrap_err();
        assert_eq!(e, "a check it had is missing: 1 of 2 there");
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), ["o/app#12"]);
    }

    /// A real repo behind the fake GitHub: `main`, PR 18 (`lower`: a sign-in file and a changed
    /// export) and PR 19 stacked on it (`upper`: one file of its own, and one more line in a file
    /// of the lower one), and a dashboard that calls what they export.
    struct Stacked {
        gh: std::path::PathBuf,
        root: std::path::PathBuf,
    }

    impl Stacked {
        fn new(name: &str) -> Stacked {
            let gh = fake_gh(name);
            let root = gh.with_file_name("work");
            let s = Stacked { gh, root };
            let repo = s.repo();
            std::fs::create_dir_all(&repo).unwrap();
            s.git(&["init", "-q", "-b", "main"]);
            s.put(&[("package.json", "{\"name\": \"shop-api\"}\n"), ("src/total.ts", "export function total(cart: Cart) {\n  return 1;\n}\n\n\n\nexport const last = 1;\n"), ("src/price.ts", "export function price(item: Item) {\n  return 1;\n}\n")]);
            s.git(&["checkout", "-qb", "lower"]);
            s.put(&[("src/auth/session.ts", "const a = 1;\n"), ("src/total.ts", "export function total(cart: Cart, day: Day) {\n  return 2;\n}\n\n\n\nexport const last = 1;\n")]);
            s.git(&["checkout", "-qb", "upper"]);
            s.put(&[("src/banner.ts", "const b = 1;\n"), ("src/total.ts", "export function total(cart: Cart, day: Day) {\n  return 2;\n}\n\n\n\nexport const last = 2;\n")]);
            s.git(&["checkout", "-q", "main"]);
            // The dashboard calls what the lower one changes.
            crate::impact::tests::repo(&s.root, "shop-web", &[("package.json", "{\"dependencies\": {\"shop-api\": \"1\"}}\n"), ("src/cart.ts", "import { total } from 'shop-api';\nshow(total(cart));\n"), ("src/item.ts", "import { price } from 'shop-api';\nshow(price(item));\n")]);
            s
        }

        fn repo(&self) -> std::path::PathBuf {
            // (Where the fake GitHub looks for commits.)
            self.gh.with_file_name("repo")
        }

        fn git(&self, args: &[&str]) -> String {
            let id = ["-c", "user.name=t", "-c", "user.email=t@shop.test", "-c", "commit.gpgsign=false"];
            let o = std::process::Command::new("git").arg("-C").arg(self.repo()).args(id).args(args).output().unwrap();
            assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        }

        fn put(&self, files: &[(&str, &str)]) {
            for (f, text) in files {
                let p = self.repo().join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, text).unwrap();
            }
            self.git(&["add", "-A"]);
            self.git(&["commit", "-qm", "x"]);
        }

        /// GitHub's answer about PR 19 now: its base's newest commit, and its test merge, of `base` (None: it has none).
        fn answers(&self, test_merge_of: Option<&str>, mergeable: &str) {
            let (tip, head) = (self.git(&["rev-parse", "main"]), self.git(&["rev-parse", "upper"]));
            let made = test_merge_of.map(|b| {
                self.git(&["checkout", "-q", "--detach", b]);
                self.git(&["merge", "-q", "--no-ff", "-m", "x", "upper"]);
                let m = self.git(&["rev-parse", "HEAD"]);
                let parents: Vec<Value> = [&self.git(&["rev-parse", "HEAD^1"]), &head].map(|p| json!({ "oid": p })).to_vec();
                self.git(&["checkout", "-q", "main"]);
                let files = self.git(&["diff", "--name-only", &format!("{m}^1"), &m]).lines().count();
                json!({ "oid": m, "changedFilesIfAvailable": files, "parents": { "nodes": parents } })
            });
            let v = json!({ "data": { "repository": { "pullRequest": { "state": "OPEN", "mergeable": mergeable, "headRefOid": head, "baseRef": { "target": { "oid": tip } }, "potentialMergeCommit": made } } } });
            std::fs::write(self.gh.with_file_name("merging-19.json"), v.to_string()).unwrap();
            std::fs::write(self.gh.with_file_name("tip"), tip).unwrap();
        }

        /// PR 19 as the daemon finds it: into main, from these answers.
        fn found(&self, title: &str) -> (Prs, AutoMerger) {
            serve_api(&self.gh, 19, &["src/banner.ts"], &self.git(&["rev-parse", "upper"]));
            let f = self.gh.with_file_name("pr-19.json");
            std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"PR 19\"", &format!("\"{title}\""))).unwrap();
            let prs = Prs::at(self.gh.with_file_name("prs.json"), self.gh.clone());
            let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
            let plans = super::super::plans::Plans::at(self.gh.with_file_name("plans.json"), shared, super::super::sendq::SendQueue::open());
            let (gh, root) = (self.gh.clone(), self.root.clone());
            prs.on_score(Box::new(move |pr| super::super::score_found(&plans, &gh, pr, &[root.clone()])));
            prs.found(&[("o/shop-api".into(), 19)], "t7", "api", Some("shop"), true);
            let root = self.root.clone();
            let m = AutoMerger::new(prs.clone(), || false).with_roots(move || vec![root.clone()]);
            (prs, m)
        }
    }

    /// Without a test merge the two commits are compared, and what both have already is left out: not a file
    /// only GitHub's list has. It names 300 at most: with that many nobody knows the rest.
    #[test]
    fn a_compared_file_only_github_names_stays() {
        let s = Stacked::new("only-listed");
        s.answers(None, "UNKNOWN");
        serve_api(&s.gh, 19, &[], &s.git(&["rev-parse", "upper"]));
        let read = || crate::prs::fetch_merging(&s.gh, "o/shop-api", 19);
        let own = read().unwrap().paths();
        // (In both commits, and the same in both.)
        let file = |p: &str| json!({ "filename": p, "status": "modified" });
        s.put(&[("db/migrations/0042_orders.sql", "select 1;\n")]);
        s.git(&["checkout", "-q", "upper"]);
        s.put(&[("db/migrations/0042_orders.sql", "select 1;\n")]);
        s.git(&["checkout", "-q", "main"]);
        s.answers(None, "UNKNOWN");
        assert_eq!(read().unwrap().paths(), own, "the same in both: left out");
        let list = |names: Vec<Value>| std::fs::write(s.gh.with_file_name("names.json"), json!({ "files": names }).to_string()).unwrap();
        let mut names: Vec<Value> = own.iter().map(|p| file(p)).collect();
        // (One is the same in both commits, too, and not in the diff; the other is in neither.)
        let same = s.git(&["ls-files"]).lines().find(|p| !own.iter().any(|o| o == p) && !p.contains("0042")).unwrap().to_string();
        assert_eq!(s.git(&["rev-parse", &format!("main:{same}")]), s.git(&["rev-parse", &format!("upper:{same}")]));
        let only = [same, "db/migrations/0043_only_listed.sql".to_string()];
        names.extend(only.iter().map(|p| file(p)));
        list(names);
        assert_eq!(read().unwrap().paths(), [own.clone(), only.to_vec()].concat());
        list((0..299).map(|i| file(&format!("f{i}.ts"))).collect());
        assert_eq!(read().unwrap().paths().len(), 299 + own.len());
        list((0..300).map(|i| file(&format!("f{i}.ts"))).collect());
        assert!(read().unwrap_err().to_string().contains("more files than GitHub names"));
    }

    /// A migration is the user's, however its lines read, and also when only GitHub's list has it.
    #[test]
    fn a_migration_is_never_merged_whatever_its_lines_look_like() {
        let sql = "db/migrations/0042_orders.sql";
        let of = |p: &str, body: &str| format!("diff --git a/{p} b/{p}\nindex 1a2b3c4..5d6e7f8 100644\n--- a/{p}\n+++ b/{p}\n@@ -1 +1,2 @@\n{body}");
        for (how, diff, merged) in [
            ("a line like a heading", of(sql, " select 1;\n+++ b/src/Cart.tsx\n"), false),
            ("only in the list", of("src/Cart.tsx", "+a\n"), false),
            ("none", of("src/Cart.tsx", "+a\n"), true),
        ] {
            let gh = fake_gh("odd-migration");
            serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
            std::fs::write(gh.with_file_name("diff-12.patch"), diff).unwrap();
            let files: Vec<Value> = [sql, "src/Cart.tsx"].iter().skip(usize::from(merged)).map(|p| json!({ "filename": p, "status": "modified" })).collect();
            std::fs::write(gh.with_file_name("names-12.json"), json!({ "files": files }).to_string()).unwrap();
            let prs = found(&gh, 12, &ui(), true);
            pass_all(&prs, "o/app#12");
            let m = AutoMerger::new(prs.clone(), || true);
            m.tick();
            assert_eq!(calls(&gh).contains("pr merge"), merged, "{how}");
            assert_eq!(prs.get("o/app#12").unwrap().score.unwrap().flags.contains(&"migration".to_string()), !merged, "{how}");
        }
    }

    const STACKED: &str = "o/shop-api#19";

    fn flags(prs: &Prs) -> Vec<String> {
        prs.get(STACKED).unwrap().score.unwrap().flags
    }

    /// 22 Dec: a phone PR's card warned of the sign-in files and the changed functions of the one it
    /// had been stacked on, which was merged already: 44 files instead of its 9.
    #[test]
    fn a_stacked_pr_loses_the_lower_ones_warnings_when_that_is_merged() {
        // Merged with a merge commit, or squashed; GitHub's test merge made anew, still of the old base, or none.
        // Last, GitHub hasn't said yet whether the two merge at all.
        for (how, test_merge, mergeable) in [("merge", "new", "MERGEABLE"), ("merge", "old", "MERGEABLE"), ("merge", "none", "UNKNOWN"), ("squash", "new", "MERGEABLE"), ("squash", "old", "MERGEABLE"), ("squash", "none", "MERGEABLE"), ("squash", "none", "UNKNOWN")] {
            let s = Stacked::new(&format!("stacked-{how}-{test_merge}-{mergeable}"));
            s.answers(Some("main"), "MERGEABLE");
            let (prs, m) = s.found("A banner");
            // While the lower one is open, merging this one brings all of it.
            assert_eq!(flags(&prs), ["breaking", "auth"], "{how} {test_merge}");
            let i = prs.get(STACKED).unwrap().impact.unwrap();
            assert!(i.line().contains("changes the signature of total, used by shop-web src/cart.ts:"), "{}", i.line());
            // The lower one goes in; nothing is pushed here.
            let old = s.git(&["rev-parse", "main"]);
            if how == "merge" {
                s.git(&["merge", "-q", "--no-ff", "-m", "x", "lower"]);
            } else {
                // (Another message: with the same one, in the same second, it would be the same commit.)
                s.git(&["merge", "-q", "--squash", "lower"]);
                s.git(&["commit", "-qm", "squashed"]);
                assert_ne!(s.git(&["merge-base", "main", "upper"]), s.git(&["rev-parse", "main"]));
            }
            // (After a squash both have the lower one's lines, so a test merge goes through.)
            s.answers(match test_merge { "new" => Some("main"), "old" => Some(old.as_str()), _ => None }, mergeable);
            m.tips.lock().unwrap().clear();
            m.tick();
            let pr = prs.get(STACKED).unwrap();
            let i = pr.impact.clone().unwrap();
            assert_eq!(i.base, s.git(&["rev-parse", "main"]), "{how} {test_merge}");
            if (how, mergeable) != ("squash", "UNKNOWN") {
                assert!(!i.breaks() && flags(&prs).is_empty(), "{how} {test_merge}: {} {:?}", i.line(), pr.score);
            } else {
                // The two may conflict: a file both changed counts whole. Those only the lower one had are out.
                assert!(i.breaks() && flags(&prs) == ["breaking"], "{how} {test_merge}: {} {:?}", i.line(), pr.score);
            }
            // Read once: the next look asks nothing.
            let asked = calls(&s.gh).lines().count();
            m.tick();
            assert_eq!(calls(&s.gh).lines().count(), asked);
        }
    }

    #[test]
    fn a_pr_that_does_change_sign_in_or_break_a_caller_keeps_its_warnings_when_its_base_moves() {
        let s = Stacked::new("stacked-real");
        s.answers(Some("main"), "MERGEABLE");
        let (prs, m) = s.found("A banner");
        assert_eq!(flags(&prs), ["breaking", "auth"]);
        // Another PR goes into main: this one still brings its own changes.
        s.put(&[("src/other.ts", "export const other = 1;\n")]);
        s.answers(Some("main"), "MERGEABLE");
        m.tips.lock().unwrap().clear();
        m.tick();
        let pr = prs.get(STACKED).unwrap();
        assert_eq!(pr.impact.as_ref().unwrap().base, s.git(&["rev-parse", "main"]));
        assert!(pr.impact.as_ref().unwrap().breaks() && flags(&prs) == ["breaking", "auth"], "{:?}", pr.score);
        // A break its reviewer reported stands whatever the base does.
        prs.report_impact(STACKED, "breaks", "the phone app's sync calls total (sync.kt)", "t9").unwrap();
        s.git(&["merge", "-q", "--no-ff", "-m", "x", "lower"]);
        s.answers(Some("main"), "MERGEABLE");
        m.tips.lock().unwrap().clear();
        m.tick();
        let pr = prs.get(STACKED).unwrap();
        assert!(pr.impact.as_ref().unwrap().line().contains("the phone app's sync calls total") && flags(&prs) == ["breaking"], "{:?}", pr.score);
    }

    #[test]
    fn a_stacked_pr_with_a_break_and_credentials_of_its_own_keeps_those_warnings() {
        for (how, test_merge) in [("merge", "new"), ("merge", "none"), ("squash", "new"), ("squash", "old"), ("squash", "none")] {
            let s = Stacked::new(&format!("stacked-own-{how}-{test_merge}"));
            s.git(&["checkout", "-q", "upper"]);
            s.put(&[("deploy.pem", "x\n"), ("src/price.ts", "export function price(item: Item, day: Day) {\n  return 1;\n}\n")]);
            s.git(&["checkout", "-q", "main"]);
            s.answers(Some("main"), "MERGEABLE");
            let (prs, m) = s.found("A banner");
            assert_eq!(flags(&prs), ["breaking", "secrets", "auth"], "{how} {test_merge}");
            let old = s.git(&["rev-parse", "main"]);
            if how == "merge" {
                s.git(&["merge", "-q", "--no-ff", "-m", "x", "lower"]);
            } else {
                s.git(&["merge", "-q", "--squash", "lower"]);
                s.git(&["commit", "-qm", "squashed"]);
            }
            s.answers(match test_merge { "new" => Some("main"), "old" => Some(old.as_str()), _ => None }, "MERGEABLE");
            m.tips.lock().unwrap().clear();
            m.tick();
            let pr = prs.get(STACKED).unwrap();
            let i = pr.impact.clone().unwrap();
            assert_eq!(flags(&prs), ["breaking", "secrets"], "{how} {test_merge}: {:?}", pr.score);
            assert!(i.line().contains("changes the signature of price, used by shop-web src/item.ts:") && !i.line().contains("total"), "{how} {test_merge}: {}", i.line());
            assert!(pr.score.as_ref().unwrap().needs_review && pr.score.unwrap().line.contains("deploy.pem"), "{how} {test_merge}");
        }
    }

    #[test]
    fn a_reason_its_plan_or_its_title_gives_stays_when_its_base_moves() {
        let s = Stacked::new("stacked-plan");
        s.answers(Some("main"), "MERGEABLE");
        let (prs, m) = s.found("Rotate the sign-in tokens");
        // Its plan had it as a migration too.
        let mut score = prs.get(STACKED).unwrap().score.unwrap();
        assert_eq!(score.flags, ["breaking", "auth"]);
        score.flags.insert(0, "migration".into());
        score.reasons.insert(0, "a database migration".into());
        score.planned = Some("p1#1".into());
        prs.set_score(STACKED, Some(score));
        s.git(&["merge", "-q", "--no-ff", "-m", "x", "lower"]);
        s.answers(Some("main"), "MERGEABLE");
        m.tips.lock().unwrap().clear();
        m.tick();
        let pr = prs.get(STACKED).unwrap();
        assert!(!pr.impact.as_ref().unwrap().breaks());
        assert_eq!((flags(&prs), pr.score.as_ref().unwrap().planned.as_deref()), (vec!["migration".to_string(), "auth".into()], Some("p1#1")), "{:?}", pr.score);
    }

    #[test]
    fn a_base_that_moves_between_the_reading_and_the_merge_leaves_it_for_the_next_look() {
        let gh = fake_gh("moves");
        serve(&gh, 73, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 73, &ui(), true);
        let k = "o/app#73";
        pass_all(&prs, k);
        let m = AutoMerger::new(prs.clone(), || true);
        // GitHub describes it against base0; by the time of the merge its base is at base1.
        let old = json!({ "data": { "repository": { "pullRequest": { "state": "OPEN", "mergeable": "MERGEABLE", "headRefOid": "s1", "baseRef": { "target": { "oid": "base0" } }, "potentialMergeCommit": { "oid": "made-73", "changedFilesIfAvailable": 1, "parents": { "nodes": [{ "oid": "base0" }, { "oid": "s1" }] } } } } } });
        std::fs::write(gh.with_file_name("merging-73.json"), old.to_string()).unwrap();
        std::fs::write(gh.with_file_name("tip"), "base1").unwrap();
        assert!(m.tick().is_empty() && !calls(&gh).contains("pr merge"));
        // No failure to tell the user of: the next look reads it against base1, and merges it.
        assert!(prs.get(k).unwrap().auto.is_none());
        std::fs::remove_file(gh.with_file_name("merging-73.json")).unwrap();
        assert_eq!(m.tick(), [k]);
        assert_eq!(prs.get(k).unwrap().impact.unwrap().base, "base1");
    }

    /// GitHub takes its time to say that it can't describe the PR, and a break
    /// is reported meanwhile: the PR becomes the user's, and the report stays.
    #[test]
    fn a_break_reported_while_github_has_no_answer_stays() {
        let gh = fake_gh("silent-break");
        let (script, says) = (std::fs::read_to_string(&gh).unwrap(), "&& { cat \"$D/merging-$n.json\"");
        assert!(script.contains(says));
        std::fs::write(&gh, script.replace(says, "&& { touch \"$D/asked\"; while [ -f \"$D/hold\" ]; do sleep 0.02; done; cat \"$D/merging-$n.json\"")).unwrap();
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "s1");
        serve(&gh, 13, "dev", &["src/Page.tsx"], "p1");
        let prs = found(&gh, 12, &ui(), true);
        let k = "o/app#12";
        pass_all(&prs, k);
        prs.found(&[("o/app".into(), 13)], "t8", "web", Some("shop"), true);
        prs.set_impact(k, Some(crate::impact::Impact { sha: "s1".into(), base: "base0".into(), rules: crate::impact::RULES, ..Default::default() }));
        let m = AutoMerger::new(prs.clone(), || true);
        std::fs::write(gh.with_file_name("tip"), "base1").unwrap();
        let (hold, asked) = (gh.with_file_name("hold"), gh.with_file_name("asked"));
        std::fs::write(&hold, "").unwrap();
        std::fs::write(gh.with_file_name("merging-12.json"), "{\"data\":{\"repository\":null}}").unwrap();
        let long = super::super::Waited { ms: UNSAID_MS, last_ms: crate::history::now_ms() };
        m.unsaid.lock().unwrap().insert(k.into(), Unsaid { waited: long, open: super::super::Waited { ms: 0, last_ms: crate::history::now_ms() }, asked_ms: 0 });
        std::thread::scope(|scope| {
            let looks = scope.spawn(|| m.tick());
            let t = std::time::Instant::now();
            while !asked.exists() {
                assert!(t.elapsed().as_secs() < 20 && !looks.is_finished(), "GitHub was never asked: {}", calls(&gh));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            prs.report_impact(k, "breaks", "the till reads the total this takes away", "t9").unwrap();
            std::fs::remove_file(&hold).unwrap();
            assert!(looks.join().unwrap().is_empty());
        });
        assert!(prs.get(k).unwrap().impact.unwrap().unread, "GitHub can't say, for long enough");
        stopped_by_the_break(&prs, &gh);
    }

    #[test]
    fn a_pr_github_cant_describe_is_never_merged_and_after_a_while_the_users() {
        let gh = fake_gh("silent");
        serve(&gh, 71, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 71, &ui(), true);
        let k = "o/app#71";
        pass_all(&prs, k);
        prs.set_impact(k, Some(crate::impact::Impact { sha: "s1".into(), base: "base0".into(), ..Default::default() }));
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Ready);
        let m = AutoMerger::new(prs.clone(), || true);
        // Its base moved, and GitHub has no answer to what merging it changes.
        std::fs::write(gh.with_file_name("tip"), "base1").unwrap();
        std::fs::write(gh.with_file_name("merging-71.json"), "{\"data\":{\"repository\":null}}").unwrap();
        assert!(m.tick().is_empty() && !calls(&gh).contains("pr merge"));
        let path = || prscore::auto_path(&prs.get(k).unwrap(), true);
        let waited = |own: u64, open: u64| {
            let w = |ms: u64| super::super::Waited { ms, last_ms: crate::history::now_ms() };
            m.unsaid.lock().unwrap().insert(k.into(), Unsaid { waited: w(own), open: w(open), asked_ms: 0 });
            *m.asked.lock().unwrap() = None;
            assert!(m.tick().is_empty());
        };
        // One bad minute makes no card, and neither does an hour when GitHub describes no other PR.
        assert_eq!(path(), Path::Ready);
        waited(UNSAID_MS * 2, UNSAID_MS * 2);
        assert_eq!(path(), Path::Ready);
        // It describes another one: the trouble is this PR's own, and half an hour of it makes it the user's.
        serve(&gh, 72, "dev", &["src/Page.tsx"], "p1");
        prs.found(&[("o/app".into(), 72)], "t8", "web", Some("shop"), true);
        let users = Path::Yours("GitHub can't say what merging it changes now".into());
        waited(UNSAID_MS - 60_000, 0);
        assert_eq!(path(), Path::Ready);
        waited(UNSAID_MS, 0);
        assert_eq!(path(), users);
        prs.set_impact(k, Some(crate::impact::Impact { unread: false, ..prs.get(k).unwrap().impact.unwrap() }));
        // It can't describe that one either: after two hours, as long as it answers something at all.
        std::fs::write(gh.with_file_name("merging-72.json"), "{\"data\":{\"repository\":null}}").unwrap();
        waited(UNSAID_MS, UNTOLD_MS - 60_000);
        assert_eq!(path(), Path::Ready);
        let files: Vec<_> = [71, 72].map(|n| (gh.with_file_name(format!("pr-{n}.json")), gh.with_file_name(format!("away-{n}.json")))).into();
        for (at, away) in &files {
            std::fs::rename(at, away).unwrap();
        }
        for n in [71, 72] {
            prs.poll(&format!("o/app#{n}"));
        }
        waited(UNSAID_MS, UNTOLD_MS);
        assert!(!prs.get(k).unwrap().impact.unwrap().unread, "silent for everything: nothing to decide");
        for (at, away) in &files {
            std::fs::rename(away, at).unwrap();
        }
        for n in [71, 72] {
            prs.poll(&format!("o/app#{n}"));
        }
        waited(UNSAID_MS, UNTOLD_MS);
        assert_eq!(path(), users);
        // It answers again: the tower's, and merged against the base as it is (also when that is
        // the one it was read against, as here once its base is back).
        std::fs::remove_file(gh.with_file_name("merging-71.json")).unwrap();
        std::fs::write(gh.with_file_name("tip"), "base0").unwrap();
        m.tips.lock().unwrap().clear();
        m.unsaid.lock().unwrap().clear();
        assert!(m.tick().contains(&k.to_string()));
        assert_eq!(prs.get(k).unwrap().impact.unwrap().base, "base0");
    }

    /// Stopped while a "Merge all" had it: the tower doesn't merge it by
    /// itself, whatever is pushed and agreed meanwhile, over a restart too,
    /// until the user presses again.
    #[test]
    fn a_pr_the_user_stopped_isnt_merged_by_itself_until_they_press_again() {
        let gh = fake_gh("auto-stopped");
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let k = "o/app#61".to_string();
        let prs = found(&gh, 61, &ui(), true);
        pass_all(&prs, &k);
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        prs.stop_merging(&[k.clone()]);
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours("you stopped its merge".into()));
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        // Still the user's on a card, and after a new commit and a restart.
        assert_eq!(prscore::for_the_user(&prs.list(), true).iter().filter(|p| p.waiting).count(), 1);
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s2");
        prs.poll(&k);
        let again = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
        let pr = again.get(&k).unwrap();
        assert!(pr.head_sha == "s2" && pr.stopped_ms.is_some());
        assert_eq!(prscore::auto_path(&pr, true), Path::Yours("you stopped its merge".into()));
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        // Pressed for again (it is what the new "Merge all" does): the tower's again.
        prs.press_again(&k, crate::history::now_ms());
        assert!(prs.get(&k).unwrap().stopped_ms.is_none() && prscore::auto_path(&prs.get(&k).unwrap(), true) != Path::Yours("you stopped its merge".into()));
    }

    /// The file with the user's stops can't be read, and they go on without it: the PRs that are found again are
    /// theirs to merge, over a restart too, stopped before or not. One opened since is as any.
    #[test]
    fn a_pr_found_again_without_its_file_isnt_merged_by_itself() {
        let gh = fake_gh("auto-anew");
        let (k, later) = ("o/app#61".to_string(), "o/app#62".to_string());
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        serve(&gh, 62, "dev", &["src/Cart.tsx"], "s2");
        let served = gh.with_file_name("pr-62.json");
        std::fs::write(&served, std::fs::read_to_string(&served).unwrap().replacen('{', "{\"createdAt\":\"2099-01-01T00:00:00Z\",", 1)).unwrap();
        let prs = found(&gh, 61, &ui(), true);
        assert_eq!(prs.stop_merging(&[k.clone()]), [k.clone()]);
        let file = gh.with_file_name("prs-61.json");
        crate::kept::tests::spoil(&file, "cut off");
        // (As the daemon starts: it can't be read, and the user goes on without it. Then it starts once more.)
        assert!(Prs::at(file.clone(), gh.clone()).go_on_without().unwrap().is_some());
        for start in [1, 2] {
            let prs = found(&gh, 61, &ui(), true);
            pass_all(&prs, &k);
            let theirs = Path::Yours("whether you had stopped it isn't known any more, so it waits for your press".into());
            assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), theirs, "start {start}");
            assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), Vec::<String>::new(), "start {start}");
        }
        let prs = found(&gh, 61, &ui(), true);
        prs.found(&[("o/app".into(), 62)], "t7", "web", Some("shop"), true);
        prs.set_review(&later, Some(crate::reviews::Brief { status: "agreed".into(), base: base_of(&prs, 62), ..Default::default() }));
        pass_all(&prs, &later);
        let m = AutoMerger::new(prs.clone(), || true);
        assert_eq!(m.tick(), [later]);
        prs.press_again(&k, crate::history::now_ms());
        assert_eq!(m.tick(), [k]);
    }

    /// Closed on GitHub without a merge (the user may have done it, so that it doesn't go in) and opened again there:
    /// its merge card is back, and the tower merges it only once they press.
    #[test]
    fn a_pr_closed_and_opened_again_isnt_merged_by_itself() {
        let gh = fake_gh("auto-reopened");
        let k = "o/app#61".to_string();
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 61, &ui(), true);
        let served = gh.with_file_name("pr-61.json");
        let open = std::fs::read_to_string(&served).unwrap();
        for state in ["CLOSED", "OPEN"] {
            std::fs::write(&served, open.replace("\"OPEN\"", &format!("\"{state}\""))).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
            prs.poll(&k);
        }
        pass_all(&prs, &k);
        let m = AutoMerger::new(prs.clone(), || true);
        assert_eq!((m.tick(), prscore::for_the_user(&prs.list(), true).len()), (vec![], 1));
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours("it was closed and opened again, so it waits for your press".into()));
        prs.press_again(&k, crate::history::now_ms());
        assert_eq!(m.tick(), [k]);
    }

    /// The user's cards over `prs`, as in the daemon, in a file beside `gh`; what merges on their press; and the tower's own merges.
    fn with_cards(gh: &std::path::Path, prs: &Prs) -> (super::super::decisions::Decisions, super::super::merges::Merges, AutoMerger) {
        let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        let cards = super::super::decisions::Decisions::at(shared.clone(), gh.with_file_name("decisions.json"));
        let merges = super::super::merges::Merges::new(shared, prs.clone(), super::super::sendq::SendQueue::at(gh.with_file_name("queue.json")), cards.clone());
        merges.follow_holds();
        let (all, d) = (prs.clone(), cards.clone());
        prs.on_change(Box::new(move |_, _| super::super::sync_merges_as(&d, &all, true)));
        super::super::sync_merges_as(&cards, prs, true);
        (cards.clone(), merges, AutoMerger::new(prs.clone(), || true).with_cards(cards))
    }

    const HELD: &str = "you put its merge on hold, so it waits for your press";

    /// "Don't merge #61 yet", said in the chat of a PR the tower is on its way to merge, so with no card: it isn't merged,
    /// whatever is pushed or agreed, over a restart too, and stands under On hold with those words. Their press merges it;
    /// or they say it may go in, and the tower merges it itself, as if nothing had been.
    #[test]
    fn a_pr_with_no_card_is_put_on_hold() {
        for (n, end) in ["pressed", "let in", "asked for too, and let in"].into_iter().enumerate() {
            let gh = fake_gh(&format!("auto-pr-held-{n}"));
            let k = "o/app#61".to_string();
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let prs = found(&gh, 61, &ui(), true);
            pass_all(&prs, &k);
            let (cards, _, m) = with_cards(&gh, &prs);
            let held = |cards: &super::super::decisions::Decisions| cards.list(None, false)["on_hold"].as_array().unwrap().iter().map(|d| d["hold"]["reason"].as_str().unwrap().to_string()).collect::<Vec<_>>();
            let ask = |cards: &super::super::decisions::Decisions, prs: &Prs, words: &str, unhold: bool| super::super::hold_pr(cards, prs, &prs.get(&k).unwrap(), words, unhold, "tower-shop", true).map_err(|e| e.to_string());
            assert_eq!(cards.list(None, true)["count"], 0, "no card of it");
            assert_eq!(ask(&cards, &prs, "yes, go", true).unwrap_err(), "Not let go from hold: the merge of PR #61 isn't on hold.");
            let v = ask(&cards, &prs, "don't merge #61 yet", false).unwrap();
            assert_eq!((v["hold"]["by"].as_str(), v.get("says")), (Some("tower-shop"), None));
            let stays = |prs: &Prs, cards: &super::super::decisions::Decisions, m: &AutoMerger, what: &str| {
                assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(HELD.into())), "{end}: {what}");
                assert_eq!((held(cards), cards.list(None, false)["count"].as_u64()), (vec!["don't merge #61 yet".to_string()], Some(0)), "{end}: {what}");
            };
            stays(&prs, &cards, &m, "ready");
            drop((prs, cards, m));
            let prs = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
            let (cards, merges, m) = with_cards(&gh, &prs);
            stays(&prs, &cards, &m, "started anew");
            assert!(!calls(&gh).contains("pr merge"), "{end}: {}", calls(&gh));
            if end.starts_with("asked") {
                // Its session asks for the merge as well, and that is on hold: their word now is for the PR, wherever it is held.
                let mut set = crate::questions::wait_set("t7", "web", "The cart is done. Still waiting on you: merging #61 into dev.", "Still waiting on you: merging #61 into dev.", "");
                set.space = Some("shop".into());
                crate::daemon::card::sync(&mut set);
                cards.sync_questions(&[set], &|_| crate::decisions::State::Stopped, &|| true);
                let id = cards.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
                assert_eq!(cards.hold_with(&id, "after lunch", false, "mac").unwrap()["hold"]["merges"], json!([k]));
                std::thread::sleep(std::time::Duration::from_millis(3));
                assert_eq!(ask(&cards, &prs, "#61 can go in now", true).unwrap()["line"], "The tower is merging it.");
                assert_eq!((held(&cards), m.tick()), (vec!["after lunch".to_string()], vec![k.clone()]));
            } else if end == "let in" {
                assert_eq!(ask(&cards, &prs, "#61 can go in now", true).unwrap(), json!({ "pr": k, "line": "The tower is merging it." }));
                assert_eq!((held(&cards).len(), cards.list(None, false)["count"].as_u64(), m.tick()), (0, Some(0), vec![k.clone()]));
            } else {
                let pr = prs.get(&k).unwrap();
                let shown = [(k.clone(), crate::merges::As { head: pr.head_sha.clone(), base: pr.base.clone() })].into();
                merges.request("start", "", &cards.merge_card(), &super::super::merges::Press { prs: std::slice::from_ref(&k), shown: &shown, now: vec![k.clone()] }, "mac").unwrap();
                assert_eq!((held(&cards).len(), prs.get(&k).unwrap().held_ms), (0, None));
                let t = std::time::Instant::now();
                while prs.get(&k).unwrap().open() {
                    assert!(t.elapsed().as_secs() < 20, "{end}: {}", calls(&gh));
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            for (unhold, no) in [(false, "Not put on hold"), (true, "Not let go from hold")] {
                let e = ask(&cards, &prs, "don't merge #61 yet", unhold).unwrap_err();
                assert!(e.starts_with(&format!("{no}: ")) && e.ends_with("merged PR #61 already."), "{e}");
            }
        }
    }

    /// They dismissed its merge card, on the phone or in a shell, or as the tower took the PR over: it isn't merged behind
    /// their back, whatever turns green, over a restart too. Once something changed on it, it is theirs again, on a new
    /// card: only their press merges it. (A card that the tower itself takes away says nothing of its PR.)
    #[test]
    fn a_pr_whose_merge_card_was_dismissed_isnt_merged_by_itself() {
        const DISMISSED: &str = "you dismissed its merge card, so it waits for your press";
        for (n, how) in ["dismissed", "as it was taken over", "by the tower itself"].into_iter().enumerate() {
            let gh = fake_gh(&format!("auto-wiped-{n}"));
            let k = "o/app#61".to_string();
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let checks = |how: &str| github_says_of(&gh, 61, |v| v["statusCheckRollup"][0]["conclusion"] = how.into());
            checks("FAILURE");
            let prs = found(&gh, 61, &ui(), true);
            let (cards, _, m) = with_cards(&gh, &prs);
            let asks = super::super::asks::Asks::new(super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test")), Default::default(), "normal");
            let id = cards.merge_card();
            let listed = |cards: &super::super::decisions::Decisions| cards.list(None, false)["decisions"].as_array().unwrap().len();
            let green = |prs: &Prs| {
                checks("SUCCESS");
                prs.poll(&k);
                pass_all(prs, &k);
            };
            match how {
                "by the tower itself" => {
                    cards.dismiss(&id).unwrap();
                    green(&prs);
                    assert_eq!(m.tick(), [k], "that is no word of theirs");
                    continue;
                }
                "dismissed" => {
                    assert_eq!(cards.dismiss_with(&id, &asks).unwrap(), json!({ "id": id, "state": "dismissed" }));
                    assert_eq!((listed(&cards), m.tick()), (0, vec![]), "away");
                    // (The same again changes nothing.)
                    prs.poll(&k);
                    assert_eq!(listed(&cards), 0);
                    green(&prs);
                }
                _ => {
                    green(&prs);
                    assert_eq!(cards.get(&id).unwrap().state, crate::decisions::State::Stopped, "it went by itself");
                    assert_eq!(cards.dismiss_with(&id, &asks).unwrap(), json!({ "id": id, "state": "stopped" }));
                }
            }
            let stays = |prs: &Prs, cards: &super::super::decisions::Decisions, m: &AutoMerger, what: &str| {
                assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(DISMISSED.into())), "{how}: {what}");
                assert_eq!(listed(cards), 1, "{how}: {what}, it is in front of them");
            };
            stays(&prs, &cards, &m, "green");
            drop((prs, cards, m));
            let prs = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
            let (cards, merges, m) = with_cards(&gh, &prs);
            stays(&prs, &cards, &m, "started anew");
            assert!(!calls(&gh).contains("pr merge"), "{how}: {}", calls(&gh));
            let pr = prs.get(&k).unwrap();
            let shown = [(k.clone(), crate::merges::As { head: pr.head_sha.clone(), base: pr.base.clone() })].into();
            merges.request("start", "", &cards.merge_card(), &super::super::merges::Press { prs: std::slice::from_ref(&k), shown: &shown, now: vec![k.clone()] }, "mac").unwrap();
            assert_eq!((prs.get(&k).unwrap().held_ms, prs.get(&k).unwrap().held_as), (None, crate::prs::HeldAs::Hold));
            let t = std::time::Instant::now();
            while !calls(&gh).contains("pr merge") {
                assert!(t.elapsed().as_secs() < 20, "{how}: {}", calls(&gh));
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    /// "Not now" on its merge card is a word to the tower's own merges too. The PR was the user's as its checks failed.
    /// They pass, it gets a commit, its reviewer agrees, the tower starts anew: it stays theirs. So it does once the
    /// card waits for them again, whoever let it go and whatever brought it back: only their press merges it.
    #[test]
    fn a_pr_whose_merge_is_on_hold_isnt_merged_by_itself() {
        let ends = ["none", "back to waiting", "on the phone", "in a shell", "a tower, on their word", "a tower by itself", "updated", "posted"];
        for (n, end) in ends.into_iter().enumerate() {
            let gh = fake_gh(&format!("auto-held-{n}"));
            let k = "o/app#61".to_string();
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let checks = |how: &str| github_says_of(&gh, 61, |v| v["statusCheckRollup"][0]["conclusion"] = how.into());
            checks("FAILURE");
            let prs = found(&gh, 61, &ui(), true);
            let (cards, _, m) = with_cards(&gh, &prs);
            let id = cards.merge_card();
            if end != "none" {
                cards.hold_with(&id, "not before Jo has seen it", false, "mac").unwrap();
            }
            // What made it theirs goes.
            checks("SUCCESS");
            prs.poll(&k);
            pass_all(&prs, &k);
            if end == "none" {
                assert_eq!(m.tick(), [k], "nothing held it");
                continue;
            }
            let stays = |prs: &Prs, m: &AutoMerger, what: &str| {
                assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(HELD.into())), "{end}: {what}");
            };
            stays(&prs, &m, "green");
            // (Its checks changed, which brings the card back, as ever: on hold once more.)
            let hold = |cards: &super::super::decisions::Decisions| assert!(!cards.hold_with(&id, "not before Jo has seen it", false, "mac").unwrap()["hold"].is_null());
            hold(&cards);
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s2");
            prs.poll(&k);
            prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), sha: "s2".into(), base: base_of(&prs, 61), ..Default::default() }));
            pass_all(&prs, &k);
            assert_eq!(prs.get(&k).unwrap().head_sha, "s2");
            stays(&prs, &m, "a push, and agreed");
            hold(&cards);
            let again = || {
                let prs = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
                let (cards, merges, m) = with_cards(&gh, &prs);
                (prs, cards, merges, m)
            };
            drop((prs, cards, m));
            let (prs, cards, _, m) = again();
            assert!(cards.get(&id).unwrap().held());
            stays(&prs, &m, "started anew");
            match end {
                "back to waiting" => drop(cards.hold_with(&id, "", true, "mac").unwrap()),
                "on the phone" => drop(cards.hold_with(&id, "Jo has seen it", true, "phone:p1").unwrap()),
                "in a shell" => drop(cards.hold_with(&id, "Jo has seen it", true, "cli").unwrap()),
                "a tower, on their word" => drop(cards.hold_with(&id, "", true, "tower-shop").unwrap()),
                "a tower by itself" => drop(cards.hold_with(&id, "Jo has seen it", true, "tower-shop").unwrap()),
                "updated" => {
                    checks("NEUTRAL");
                    github_says_of(&gh, 61, |v| v["statusCheckRollup"].as_array_mut().unwrap().push(json!({"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE"})));
                    prs.poll(&k);
                    github_says_of(&gh, 61, |v| drop(v["statusCheckRollup"].as_array_mut().unwrap().pop()));
                    prs.poll(&k);
                }
                _ => cards.posted(Some("shop"), "t7", "web", "PR #61 has all that Jo asked for."),
            }
            let waits = |prs: &Prs, cards: &super::super::decisions::Decisions, what: &str| {
                assert!(!cards.holds_merge(&prs.get(&k).unwrap()) && !cards.get(&cards.merge_card()).unwrap().held(), "{end}: in front of them, {what}");
            };
            waits(&prs, &cards, "at once");
            stays(&prs, &m, "it waits for them");
            drop((prs, cards, m));
            let (prs, cards, merges, m) = again();
            waits(&prs, &cards, "started anew");
            stays(&prs, &m, "it waits for them, started anew");
            assert!(!calls(&gh).contains("pr merge"), "{end}: {}", calls(&gh));
            // Their press.
            let pr = prs.get(&k).unwrap();
            let shown = [(k.clone(), crate::merges::As { head: pr.head_sha.clone(), base: pr.base.clone() })].into();
            merges.request("start", "", &cards.merge_card(), &super::super::merges::Press { prs: std::slice::from_ref(&k), shown: &shown, now: vec![k.clone()] }, "mac").unwrap();
            assert!(prs.get(&k).unwrap().held_ms.is_none());
            let t = std::time::Instant::now();
            while !calls(&gh).contains("pr merge") {
                assert!(t.elapsed().as_secs() < 20, "{end}: {}", calls(&gh));
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    /// The card a PR was on goes as the tower takes it over: its id.
    fn card_that_went(prs: &Prs, cards: &super::super::decisions::Decisions) -> String {
        cards.sync_prs(&prs.list());
        let id = cards.merge_card();
        super::super::sync_merges_as(cards, prs, true);
        assert!(cards.open_merges().is_empty(), "the tower merges it");
        id
    }

    /// The tower takes a PR over, so its card goes, and a moment later the user puts that card on hold: that word counts
    /// whenever it comes. Up to the last question nothing is merged, and the card is back, on hold. With the merge out,
    /// the answer says that it came too late, and it stays on hold when GitHub refuses it.
    #[test]
    fn rg_a_hold_on_a_card_that_went_counts_at_any_moment() {
        const JO: &str = "not before Jo has seen it";
        for refused in [false, true] {
            let last = std::cell::RefCell::new(None);
            let hold = |prs: &Prs, gh: &std::path::Path| {
                let (cards, _, m) = with_cards(gh, prs);
                let id = card_that_went(prs, &cards);
                let v = cards.hold_with(&id, JO, false, "mac").unwrap();
                assert_eq!((v["id"].as_str(), v["hold"]["reason"].as_str()), (Some(id.as_str()), Some(JO)));
                if refused {
                    github_says(gh, |v| v["headRefOid"] = json!("h2"));
                }
                *last.borrow_mut() = Some((cards, m, id, v["says"].as_str().unwrap_or_default().to_string()));
            };
            at_every_question(&format!("rg-gone-{refused}"), hold, |at, too_late, merged, prs, gh| {
                let (cards, m, id, says) = last.borrow_mut().take().unwrap();
                let pr = prs.get("o/app#12").unwrap();
                let card = cards.get(&id).unwrap();
                if !too_late {
                    assert_eq!(says, "Its card was gone already. It is back, on hold: only your press merges PR #12.", "{at}");
                    assert!(merged.is_empty() && !calls(gh).contains("pr merge"), "{at}");
                    // (What GitHub refuses it for is a new commit, and that brings a card back, as ever.)
                    assert!(card.held() || refused && card.back.as_ref().is_some_and(|b| b.why == "PR #12 has new commits"), "{at}: {:?}", card.back);
                } else {
                    assert!(says.starts_with("GitHub is merging PR #12 at this moment: the hold came too late for that."), "{at}: {says}");
                    assert_eq!(merged.is_empty(), refused && at.contains(": pr merge"), "{at}");
                }
                if merged.is_empty() {
                    assert!(pr.open() && pr.held_ms.is_some() && card.closed_ms.is_none(), "{at}");
                    assert_eq!((m.tick(), prscore::auto_path(&prs.get("o/app#12").unwrap(), true)), (vec![], Path::Yours(HELD.into())), "{at}");
                } else {
                    assert_eq!((card.answer.as_str(), card.held()), ("PR #12 was on its way in already when it was put on hold", true), "{at}");
                }
                assert!(!prs.is_out("o/app#12"), "{at}");
            });
        }
    }

    /// The same, once it is merged: there is nothing to hold, and the answer says who merged it.
    #[test]
    fn a_hold_on_a_card_whose_pr_is_merged_says_so() {
        let (gh, prs) = low_risk("auto-gone-merged");
        let (cards, _, m) = with_cards(&gh, &prs);
        let id = card_that_went(&prs, &cards);
        assert_eq!(m.tick(), ["o/app#12"]);
        let e = cards.hold_with(&id, "not before Jo has seen it", false, "mac").unwrap_err();
        assert_eq!(e.to_string(), "Not put on hold: the tower merged PR #12 already.");
        assert!(cards.open_merges().is_empty() && prs.get("o/app#12").unwrap().held_ms.is_none());
        // Nor is there for a session that asks for it, or asked.
        let who = Some(crate::decisions::Who::new("t7", "web"));
        let id = cards.raise(crate::decisions::Raise { text: "Merge #12, please".into(), why: "design".into(), space: Some("shop".into()), who, ..Default::default() }).0.id;
        assert_eq!(cards.hold_with(&id, "", false, "mac").unwrap()["says"], "The tower merged PR #12 already.");
        cards.dismiss(&id).unwrap();
        assert_eq!(cards.hold_with(&id, "", false, "mac").unwrap_err().to_string(), "Not put on hold: the tower merged PR #12 already.");
    }

    /// A tower asks for a merge before anybody knows the PR, and the user puts that on hold. The PR comes, with another
    /// one: both are the user's, and what was asked goes into their card, which isn't on hold. The PR waits all the same.
    #[test]
    fn a_hold_isnt_lost_in_a_card_of_several() {
        for held in [false, true] {
            let gh = fake_gh(&format!("auto-held-several-{held}"));
            for n in [61, 62] {
                serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
            }
            let k = "o/app#61".to_string();
            let prs = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
            let (cards, _, _) = with_cards(&gh, &prs);
            let who = Some(crate::decisions::Who::new("t7", "web"));
            let ask = crate::decisions::Raise { text: "Merge PR #61 into dev?".into(), why: "merge".into(), space: Some("shop".into()), who, by_tower: true, ..Default::default() };
            let id = cards.raise(ask).0.id;
            if held {
                cards.hold_with(&id, "not before Jo has seen it", false, "mac").unwrap();
            }
            drop((prs, cards));
            let prs = found(&gh, 61, &ui(), true);
            prs.found(&[("o/app".into(), 62)], "t7", "web", Some("shop"), true);
            let (cards, _, m) = with_cards(&gh, &prs);
            assert!(cards.get(&id).unwrap().closed_ms.is_some() && !cards.get(&cards.merge_card()).unwrap().held());
            pass_all(&prs, &k);
            assert_eq!(m.tick(), if held { vec![] } else { vec![k] });
        }
    }

    /// The last moment there is: the hold comes while GitHub answers the merge's own look. It is seen in the user's
    /// cards, and on the PR.
    #[test]
    fn a_hold_right_before_the_merge_stops_it_too() {
        for (n, what) in ["the card", "the PR"].into_iter().enumerate() {
            let gh = fake_gh(&format!("auto-held-last-{n}"));
            let script = std::fs::read_to_string(&gh).unwrap();
            let (view, repo) = ("  \"pr view\") ", "  \"repo view\") ");
            assert!(script.contains(view) && script.contains(repo));
            let script = script
                .replace(view, &format!("{view}[ -f \"$D/next\" ] && touch \"$D/asked\" && while [ -f \"$D/last\" ]; do sleep 0.02; done; "))
                .replace(repo, &format!("{repo}touch \"$D/next\"; "));
            std::fs::write(&gh, script).unwrap();
            serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
            let prs = found(&gh, 12, &ui(), true);
            pass_all(&prs, "o/app#12");
            let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
            let cards = super::super::decisions::Decisions::new(shared);
            cards.sync_prs(&prs.list());
            let (last, asked) = (gh.with_file_name("last"), gh.with_file_name("asked"));
            std::fs::write(&last, "").unwrap();
            let m = AutoMerger::new(prs.clone(), || true).with_cards(cards.clone());
            std::thread::scope(|scope| {
                let merging = scope.spawn(|| m.tick());
                let t = std::time::Instant::now();
                while !asked.exists() {
                    assert!(t.elapsed().as_secs() < 20 && !merging.is_finished(), "it never came to the merge: {}", calls(&gh));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                match what {
                    "the card" => drop(cards.hold(&cards.merge_card(), "not now", "mac").unwrap()),
                    _ => assert_eq!(prs.hold_merging(&["o/app#12".into()], crate::history::now_ms()).len(), 1),
                }
                std::fs::remove_file(&last).unwrap();
                assert!(merging.join().unwrap().is_empty(), "{what}");
            });
            let pr = prs.get("o/app#12").unwrap();
            assert!(!calls(&gh).contains("pr merge") && pr.open() && pr.auto.is_none(), "{what}: {}", calls(&gh));
        }
    }

    /// That any PR may be on hold is forgotten only once their own file has it. It can't be written, nor can the cards'
    /// (a full disk), and the tower starts anew: still none is merged by itself. A press counts as ever until then.
    #[test]
    fn lost_holds_stay_lost_until_the_prs_file_has_them() {
        for (cards_too, writes_again) in [(false, false), (true, false), (false, true), (true, true)] {
            let gh = fake_gh(&format!("holds-lost-{cards_too}-{writes_again}"));
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let k = "o/app#61".to_string();
            let prs = found(&gh, 61, &ui(), true);
            pass_all(&prs, &k);
            let file = prs.path().to_path_buf();
            let was = std::fs::read(&file).unwrap();
            std::fs::write(gh.with_file_name("decisions.json"), "{\"open\": [{").unwrap();
            // (No file is moved onto a folder, and none is written over one.)
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            let beside = gh.with_file_name(format!("decisions.json.{}.tmp", std::process::id()));
            if cards_too {
                std::fs::create_dir(&beside).unwrap();
            }
            let (cards, _, m) = with_cards(&gh, &prs);
            let held = |prs: &Prs| prs.get(&k).unwrap().held_unknown;
            assert!(cards.holds_lost() && held(&prs) && !prs.saved() && m.tick().is_empty());
            if !writes_again {
                prs.let_go(&k, crate::history::now_ms());
                super::super::sync_merges_as(&cards, &prs, true);
                assert!(!held(&prs) && cards.holds_lost(), "their press isn't taken back");
            }
            std::fs::remove_dir(&file).unwrap();
            if cards_too {
                std::fs::remove_dir(&beside).unwrap();
            }
            if writes_again {
                prs.save_again();
                super::super::sync_merges_as(&cards, &prs, true);
                assert!(prs.saved() && !cards.holds_lost());
            } else {
                std::fs::write(&file, &was).unwrap();
            }
            let prs = Prs::at(file, gh.clone());
            let (cards, _, m) = with_cards(&gh, &prs);
            assert_eq!((held(&prs), cards.holds_lost(), m.tick()), (true, false, vec![]), "{cards_too} {writes_again}");
            assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        }
    }

    /// The user holds a merge, or dismisses its card, while the PRs' file can't be written, and lets the card go again: the
    /// merge waits for their press all the same, also after a new start. That press ends it, also when it comes first.
    #[test]
    fn a_hold_is_kept_until_the_prs_file_has_it() {
        for (n, (how, writes_again, pressed)) in [("held", false, false), ("dismissed", false, false), ("known late", false, false), ("held", true, false), ("dismissed", true, false), ("held", false, true)].into_iter().enumerate() {
            let what = format!("{how}, writes again {writes_again}, pressed {pressed}");
            let gh = fake_gh(&format!("hold-owed-{n}"));
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let k = "o/app#61".to_string();
            let prs = found(&gh, 61, &ui(), true);
            pass_all(&prs, &k);
            let file = prs.path().to_path_buf();
            let was = std::fs::read(&file).unwrap();
            if how == "known late" {
                // (On hold by a tower that put that on no PR.)
                let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
                let cards = super::super::decisions::Decisions::at(shared, gh.with_file_name("decisions.json"));
                cards.sync_prs(&prs.list());
                cards.hold(&cards.merge_card(), "not now", "mac").unwrap();
            }
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            let (cards, _, _) = with_cards(&gh, &prs);
            if how != "known late" {
                // Every open one is a card here: it is about whether it is merged, not about who is asked.
                cards.sync_prs(&prs.list());
            }
            let id = cards.merge_card();
            match how {
                "held" => drop(cards.hold(&id, "not now", "mac").unwrap()),
                "dismissed" => {
                    let asks = super::super::asks::Asks::new(super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test")), Default::default(), "normal");
                    cards.dismiss_with(&id, &asks).unwrap();
                }
                _ => {}
            }
            if how != "dismissed" {
                cards.unhold(&id, "you let it go from hold").unwrap();
            }
            // (Looked at again meanwhile: it isn't there yet.)
            super::super::sync_merges_as(&cards, &prs, true);
            assert!(!prs.saved() && prs.get(&k).unwrap().held_ms.is_some() && cards.marks_owed().get(&k).is_some_and(|m| m.wiped == (how == "dismissed")), "{what}");
            if pressed {
                let now = crate::history::now_ms();
                cards.pressed(std::slice::from_ref(&k), now);
                prs.let_go(&k, now);
                assert!(cards.marks_owed().is_empty(), "{what}");
            }
            std::fs::remove_dir(&file).unwrap();
            if writes_again {
                prs.save_again();
                super::super::sync_merges_as(&cards, &prs, true);
                assert!(prs.saved() && cards.marks_owed().is_empty(), "{what}");
            } else {
                std::fs::write(&file, &was).unwrap();
            }
            // A new start.
            let prs = Prs::at(file, gh.clone());
            let (cards, _, m) = with_cards(&gh, &prs);
            assert!(cards.marks_owed().is_empty(), "{what}: their file has it");
            assert_eq!((prs.get(&k).unwrap().held_ms.is_some(), m.tick().is_empty()), (!pressed, !pressed), "{what}");
            assert_eq!(calls(&gh).contains("pr merge"), pressed, "{what}: {}", calls(&gh));
        }
    }

    /// Neither the PRs' file nor the cards' can be written: a hold and a dismissal count, and the answer says that they are
    /// in no file yet. With one of the two written there is nothing to say.
    #[test]
    fn a_hold_that_no_file_takes_yet_says_so() {
        for (n, how) in ["held", "held late", "by its number", "dismissed", "dismissed late"].into_iter().enumerate() {
            for (prs_too, cards_too) in [(true, true), (true, false), (false, true), (false, false)] {
                let what = format!("{how}, PRs' file closed {prs_too}, cards' {cards_too}");
                let gh = fake_gh(&format!("hold-nowhere-{n}-{prs_too}-{cards_too}"));
                serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
                let k = "o/app#61".to_string();
                let prs = found(&gh, 61, &ui(), true);
                pass_all(&prs, &k);
                let (cards, _, m) = with_cards(&gh, &prs);
                let id = if how.ends_with("late") {
                    card_that_went(&prs, &cards)
                } else {
                    cards.sync_prs(&prs.list());
                    cards.merge_card()
                };
                if prs_too {
                    std::fs::remove_file(prs.path()).unwrap();
                    std::fs::create_dir(prs.path()).unwrap();
                }
                if cards_too {
                    std::fs::create_dir(gh.with_file_name(format!("decisions.json.{}.tmp", std::process::id()))).unwrap();
                }
                let said = match how {
                    "held" | "held late" => cards.hold_with(&id, "not now", false, "mac").unwrap(),
                    "by its number" => cards.hold_pr(&prs.get(&k).unwrap(), "not now", "mac").unwrap(),
                    _ => {
                        let asks = super::super::asks::Asks::new(super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test")), Default::default(), "normal");
                        cards.dismiss_with(&id, &asks).unwrap()
                    }
                };
                let says = said["says"].as_str().unwrap_or("");
                assert_eq!(says.contains(super::super::decisions::NOWHERE), prs_too && cards_too, "{what}: {says}");
                assert!(how == "held late" || prs_too && cards_too || says.is_empty(), "{what}: {says}");
                assert!(prs.get(&k).unwrap().held_ms.is_some() && m.tick().is_empty(), "{what}");
                assert!(!calls(&gh).contains("pr merge"), "{what}: {}", calls(&gh));
            }
        }
    }

    /// `tower pr hold` and `tower pr unhold` as they are typed (`line`, its parts by "|"), heard by a tower that takes it
    /// from whoever asks. What it says; Err: nothing was done. With it those it wasn't done to, and why.
    fn told(cards: &super::super::decisions::Decisions, prs: &Prs, line: &str, words: &str) -> Result<(Vec<String>, Vec<String>), String> {
        use clap::Parser;
        let line: Vec<String> = format!("tower|pr|{line}|--reason|{words}").split('|').map(String::from).collect();
        let cmd = std::thread::Builder::new().stack_size(8 << 20).spawn(|| crate::Cli::try_parse_from(line).map(|c| c.cmd)).unwrap().join().unwrap().unwrap();
        let crate::Cmd::Pr { action, pr, why, reason, .. } = cmd else { panic!("another command") };
        let hears = |req: &crate::protocol::Request| {
            let crate::protocol::Request::Hold { id, reason, unhold, .. } = req else { panic!("another request") };
            let typed = super::super::NamedFrom { from: Some("t7"), space: Some("shop"), here: &|| None };
            Ok(super::super::hold_named(cards, prs, id, &typed, reason, *unhold, "tower-shop", true, &|_| Ok(())))
        };
        let args: Vec<String> = std::iter::once(pr).chain(why).collect();
        crate::hold_prs(&args, &reason, action == "unhold", &hears).map_err(|e| e.to_string())
    }

    fn held_words(cards: &super::super::decisions::Decisions) -> Vec<(String, String)> {
        let l = cards.list(None, false);
        let mut l: Vec<_> = l["on_hold"].as_array().unwrap().iter().map(|d| (d["prs"][0]["key"].as_str().unwrap().to_string(), d["hold"]["reason"].as_str().unwrap().to_string())).collect();
        l.sort();
        l
    }

    /// Another PR of the same store, found at its session's turn end, agreed and with its checks passed: the tower's to merge.
    fn ready_too(prs: &Prs, repo: &str, n: u64) {
        prs.found(&[(repo.into(), n)], "t8", "web", Some("shop"), true);
        let k = prs.key_of(repo, n);
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), ..Default::default() }));
        for c in ["c1", "c2"] {
            prs.report_check(&k, c, "passed", "12 tests passed", "t8").unwrap();
        }
    }

    /// GitHub takes a repo in any case, and people leave its owner out: it is the same PR, held and let in by each name.
    #[test]
    fn a_pr_is_held_by_any_name_it_has() {
        let k = "o/app#61";
        for (n, name) in [k, "O/App#61", "https://github.com/O/App/pull/61", "app#61", "App #61", "PR #61", "#61", "61", "o/app/61"].into_iter().enumerate() {
            let gh = fake_gh(&format!("held-by-name-{n}"));
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let prs = found(&gh, 61, &ui(), true);
            pass_all(&prs, k);
            let (cards, _, m) = with_cards(&gh, &prs);
            let (says, not) = told(&cards, &prs, &format!("hold|{name}"), "not yet").unwrap();
            assert!(says.len() == 1 && says[0].starts_with("o/app#61 is on hold (\"not yet\"): only the user's press merges it.") && not.is_empty(), "{name}: {says:?} {not:?}");
            assert_eq!((m.tick(), held_words(&cards)), (vec![], vec![(k.to_string(), "not yet".to_string())]), "{name}");
            let (says, not) = told(&cards, &prs, &format!("unhold|{name}"), "it can go in").unwrap();
            assert_eq!((says, not), (vec!["o/app#61 is on hold no longer. The tower is merging it.".to_string()], vec![]), "{name}");
            assert_eq!(m.tick(), [k], "{name}");
        }
    }

    /// Their word comes before the PR is known: its session is still at the turn that opens it. It is kept, and nothing
    /// merges that PR from the moment it is there: before a look has given it a card, after a new start, under another
    /// spelling, and with the cards' file lost since. The answer says that it isn't known yet.
    #[test]
    fn a_hold_on_a_pr_not_known_yet_counts_once_it_is_there() {
        for (n, how) in ["at once", "no look between", "in other letters", "started anew", "the cards lost", "let in before", "let in after"].into_iter().enumerate() {
            let gh = fake_gh(&format!("held-ahead-{n}"));
            for n in [61, 62] {
                serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
            }
            let k = "o/app#62".to_string();
            let mut prs = found(&gh, 61, &ui(), true);
            let (mut cards, mut m) = if how == "no look between" {
                let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
                let cards = super::super::decisions::Decisions::at(shared, gh.with_file_name("decisions.json"));
                (cards.clone(), AutoMerger::new(prs.clone(), || true).with_cards(cards))
            } else {
                let (cards, _, m) = with_cards(&gh, &prs);
                (cards, m)
            };
            let (says, not) = told(&cards, &prs, if how == "in other letters" { "hold|O/APP#62" } else { "hold|o/app#62" }, "not yet").unwrap();
            assert!(says.len() == 1 && says[0].starts_with("o/app#62: the tower doesn't know this PR yet. What they said is kept (\"not yet\"): it is on hold from the moment the tower knows it") && not.is_empty(), "{how}: {says:?} {not:?}");
            assert_eq!((cards.list(None, false)["holds_ahead"][0]["pr"].as_str(), held_words(&cards)), (Some("o/app#62"), vec![]), "{how}");
            if how == "started anew" || how == "the cards lost" {
                drop((prs, cards, m));
                if how == "the cards lost" {
                    std::fs::write(gh.with_file_name("decisions.json"), "{\"open\": [{").unwrap();
                }
                prs = opened(&gh, 61, &ui(), true);
                (cards, _, m) = with_cards(&gh, &prs);
            }
            if how == "let in before" {
                let (says, _) = told(&cards, &prs, "unhold|app#62", "it can go in").unwrap();
                assert_eq!(says, ["o/app#62 is on hold no longer. The tower doesn't know it yet: once it does, it goes its way like any other."]);
            }
            ready_too(&prs, if how == "in other letters" { "O/App" } else { "o/app" }, 62);
            if how == "let in before" {
                assert_eq!(m.tick(), [k], "{how}");
                continue;
            }
            assert_eq!(m.tick(), Vec::<String>::new(), "{how}");
            assert!(!calls(&gh).contains("pr merge"), "{how}: {}", calls(&gh));
            if how == "the cards lost" {
                assert_eq!(prs.get(&k).unwrap().held_line().as_deref(), Some(crate::prs::HOLDS_LOST), "{how}");
                continue;
            }
            super::super::sync_merges_as(&cards, &prs, true);
            assert_eq!((held_words(&cards), cards.list(None, false).get("holds_ahead")), (vec![(k.clone(), "not yet".to_string())], None), "{how}");
            assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(HELD.into())), "{how}");
            if how == "let in after" {
                told(&cards, &prs, "unhold|#62", "it can go in").unwrap();
                assert_eq!(m.tick(), [k], "{how}");
            }
        }
    }

    /// One that is merged or closed when it comes to be known needs no hold: nothing is left of the word.
    #[test]
    fn a_word_kept_for_a_pr_that_was_over_by_then_is_done() {
        let gh = fake_gh("held-ahead-over");
        for n in [61, 62] {
            serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
        }
        let prs = found(&gh, 61, &ui(), true);
        let (cards, _, _) = with_cards(&gh, &prs);
        told(&cards, &prs, "hold|o/app#62", "not yet").unwrap();
        prs.insert_for_test(Pr { repo: "o/app".into(), number: 62, state: "merged".into(), ..Default::default() });
        super::super::sync_merges_as(&cards, &prs, true);
        assert_eq!((cards.list(None, false).get("holds_ahead"), held_words(&cards)), (None, vec![]));
        let all = cards.list(None, true).to_string();
        assert!(!all.contains("o/app#62"), "no card was made of it: {all}");
    }

    /// `tower pr hold A B C`: each is held with the same words, and named with how it stands; one that can't be is named
    /// with why, and the others are held all the same. What looks like a PR is no part of the words.
    #[test]
    fn each_pr_of_one_command_is_held() {
        let gh = fake_gh("held-several");
        for n in [61, 62, 63] {
            serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
        }
        let prs = found(&gh, 61, &ui(), true);
        pass_all(&prs, "o/app#61");
        ready_too(&prs, "o/app", 62);
        let (cards, _, m) = with_cards(&gh, &prs);
        let (says, not) = told(&cards, &prs, "hold|o/app#61|o/app#62|beds#4|o/app#63", "not yet").unwrap();
        let begins = ["o/app#61 is on hold (\"not yet\")", "o/app#62 is on hold (\"not yet\")", "o/app#63: the tower doesn't know this PR yet"];
        assert!(says.len() == 3 && says.iter().zip(begins).all(|(s, b)| s.starts_with(b)), "{says:?}");
        assert_eq!(not, ["beds#4: Not put on hold: which repo it is in isn't clear: name the repo (owner/repo#4), or give its link."]);
        let yet = |k: &str| (k.to_string(), "not yet".to_string());
        assert_eq!((m.tick(), held_words(&cards)), (vec![], vec![yet("o/app#61"), yet("o/app#62")]));
        // The tower doesn't answer for one of them: the others are asked for all the same.
        let hears = |req: &crate::protocol::Request| {
            let crate::protocol::Request::Hold { id, .. } = req else { panic!("another request") };
            if id == "o/app#61" { anyhow::bail!("no answer") }
            Ok(crate::protocol::Response { ok: true, error: None, state: Some(serde_json::json!({ "prs": [{ "pr": id, "ahead": true, "reason": "not yet" }] })) })
        };
        let (says, not) = crate::hold_prs(&["o/app#61".into(), "o/app#62".into()], "not yet", false, &hears).unwrap();
        assert!(says.len() == 1 && says[0].starts_with("o/app#62: ") && not == ["o/app#61: no answer"], "{says:?} {not:?}");
        // Said again with other words, and one among them: it isn't guessed whether that is meant.
        let (says, not) = told(&cards, &prs, "hold|o/app#61|until|it|is|in|o/app#62", "").unwrap();
        assert!(says[0].starts_with("o/app#61 is on hold (\"until it is in\")"), "{says:?}");
        assert!(not.len() == 1 && not[0].starts_with("Not put on hold: o/app#62 stands among their words"), "{not:?}");
        // Let go: never one that only stands among the words.
        let e = told(&cards, &prs, "unhold|o/app#61|done|with|#62", "").unwrap_err();
        assert!(e.starts_with("Nothing was let go: #62 stands among their words"), "{e}");
        assert_eq!((m.tick(), held_words(&cards).len()), (vec![], 2));
        let (says, not) = told(&cards, &prs, "unhold|#61|and|#62", "they can go in").unwrap();
        assert_eq!((says.len(), not.len()), (2, 0), "{says:?} {not:?}");
        let mut merged = m.tick();
        merged.extend(m.tick());
        merged.sort();
        assert_eq!(merged, ["o/app#61", "o/app#62"]);
    }

    /// Two PRs fit the name: both are held, and both are named, until they say which one they mean. Nothing is let go by
    /// a name that fits two on hold. One PR that is here in two spellings is one.
    #[test]
    fn where_two_prs_fit_the_name_both_are_held() {
        let gh = fake_gh("held-two-fit");
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 61, &ui(), true);
        pass_all(&prs, "o/app#61");
        ready_too(&prs, "yard/app", 61);
        let (cards, _, m) = with_cards(&gh, &prs);
        let (says, not) = told(&cards, &prs, "hold|app#61", "not yet").unwrap();
        assert_eq!((says.len(), not.len()), (3, 0), "{says:?} {not:?}");
        assert_eq!(says[2], "\"app#61\" may be o/app#61 or yard/app#61: each of them is on hold until they say which one they mean.");
        assert_eq!((m.tick(), held_words(&cards).len()), (vec![], 2));
        let (says, not) = told(&cards, &prs, "unhold|app#61", "it can go in").unwrap();
        assert_eq!((says, not), (vec![], vec!["Not let go from hold: \"app#61\" may be o/app#61 or yard/app#61, and each of them is on hold. Say which one they mean, by its key.".to_string()]));
        assert_eq!((m.tick(), held_words(&cards).len()), (vec![], 2));
        told(&cards, &prs, "unhold|yard/app#61", "it can go in").unwrap();
        assert_eq!((m.tick(), held_words(&cards)), (vec!["yard/app#61".to_string()], vec![("o/app#61".to_string(), "not yet".to_string())]));
        // (By now it fits one that is on hold. The stand-in for GitHub has one PR 61 for both repos, and it went in just now.)
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let (says, not) = told(&cards, &prs, "unhold|app#61", "it can go in").unwrap();
        assert!(says.len() == 1 && says[0].starts_with("o/app#61 ") && not.is_empty(), "{says:?} {not:?}");
        assert_eq!((m.tick(), held_words(&cards)), (vec!["o/app#61".to_string()], vec![]));

        // Whoever asks may do it to one of the two only: that one is held, and the other is named.
        let gh = fake_gh("held-two-may");
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 61, &ui(), true);
        ready_too(&prs, "yard/app", 61);
        let (cards, _, _) = with_cards(&gh, &prs);
        // Nobody held any of it yet: nothing to let go, and that is said.
        let (says, not) = told(&cards, &prs, "unhold|app#61|yard/app#99", "it can go in").unwrap();
        assert_eq!((says, not), (vec![], vec![
            "app#61: Not let go from hold: \"app#61\" may be o/app#61 or yard/app#61, and none of them is on hold.".to_string(),
            "yard/app#99: Not let go from hold: the tower doesn't know yard/app#99 yet, and nobody put it on hold.".to_string(),
        ]));
        let typed = super::super::NamedFrom { from: None, space: None, here: &|| None };
        let r = super::super::hold_named(&cards, &prs, "app#61", &typed, "not yet", false, "tower-shop", true, &|k| if k == "o/app#61" { Err("Not put on hold: no".into()) } else { Ok(()) });
        assert_eq!((r.ok, r.error.as_deref()), (false, Some("o/app#61: Not put on hold: no")));
        assert_eq!(held_words(&cards), [("yard/app#61".to_string(), "not yet".to_string())]);

        // One PR in two spellings, from a tower that took it in twice: both are it.
        let gh = fake_gh("held-two-spelled");
        serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
        let prs = found(&gh, 61, &ui(), true);
        assert_eq!(super::super::pr_key(&prs, "O/APP#61", None).unwrap(), "o/app#61", "said by a session, it is the one that is here");
        prs.insert_for_test(Pr { repo: "O/App".into(), ..prs.get("o/app#61").unwrap() });
        let (cards, _, _) = with_cards(&gh, &prs);
        told(&cards, &prs, "hold|o/app#61", "not yet").unwrap();
        assert!(["o/app#61", "O/App#61"].iter().all(|k| prs.get(k).unwrap().held_ms.is_some()));
        told(&cards, &prs, "unhold|o/app#61", "it can go in").unwrap();
        assert!(["o/app#61", "O/App#61"].iter().all(|k| prs.get(k).unwrap().held_ms.is_none()));
    }

    /// GitHub takes a repo in any case, and a session's link may have another than the tower: it is the PR that is here
    /// already, never a second one beside the one they hold.
    #[test]
    fn a_pr_in_other_letters_is_no_second_one() {
        let gh = fake_gh("one-spelling");
        for n in [61, 62] {
            serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
        }
        let prs = found(&gh, 61, &ui(), true);
        pass_all(&prs, "o/app#61");
        let (cards, _, m) = with_cards(&gh, &prs);
        told(&cards, &prs, "hold|o/app#61", "not yet").unwrap();
        ready_too(&prs, "O/App", 61);
        prs.track("O/APP", 61, "t9", "api", None).unwrap();
        prs.track("O/APP", 62, "t9", "api", None).unwrap();
        assert_eq!(prs.list().iter().map(Pr::key).collect::<Vec<_>>(), ["o/app#61", "o/app#62"]);
        assert_eq!(m.tick(), Vec::<String>::new());
    }

    /// A full disk: the kept word for a PR that isn't known yet is in no file, and the answer says so, as for any hold.
    #[test]
    fn a_word_kept_for_later_says_when_no_file_has_it() {
        for full in [false, true] {
            let gh = fake_gh(&format!("held-ahead-full-{full}"));
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let prs = found(&gh, 61, &ui(), true);
            let (cards, _, _) = with_cards(&gh, &prs);
            if full {
                std::fs::create_dir(gh.with_file_name(format!("decisions.json.{}.tmp", std::process::id()))).unwrap();
            }
            let (says, _) = told(&cards, &prs, "hold|o/app#62|o/app#63", "not yet").unwrap();
            let nowhere = super::super::decisions::NOWHERE;
            assert_eq!(says.iter().filter(|s| *s == nowhere).count(), usize::from(full), "once for both: {says:?}");
            assert_eq!(cards.list(None, false)["unkept"].as_str(), Some(nowhere).filter(|_| full));
        }
    }

    /// The cards can't be read at the start: every open PR may be on hold, so none is merged by itself, before that is on
    /// them and after. One found later may be one of them when it is from before then: they can hold one that isn't known
    /// here. What was opened since isn't touched by it.
    #[test]
    fn a_book_that_cant_be_read_counts_as_on_hold() {
        let gh = fake_gh("auto-held-unread");
        for (n, created) in [(61, ""), (62, "2026-01-05T09:00:00Z"), (63, "2199-01-05T09:00:00Z")] {
            serve(&gh, n, "dev", &["src/Cart.tsx"], "s1");
            github_says_of(&gh, n, |v| v["createdAt"] = created.into());
        }
        let k = "o/app#61".to_string();
        let prs = found(&gh, 61, &ui(), true);
        pass_all(&prs, &k);
        std::fs::write(gh.with_file_name("decisions.json"), "{\"open\": [{").unwrap();
        let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        let unread = super::super::decisions::Decisions::at(shared, gh.with_file_name("decisions.json"));
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        assert!(AutoMerger::new(prs.clone(), || true).with_cards(unread).tick().is_empty());
        let (cards, _, m) = with_cards(&gh, &prs);
        assert!(!cards.holds_lost());
        assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(crate::prs::HOLDS_LOST.into())));
        assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
        assert!(!cards.get(&cards.merge_card()).unwrap().held(), "in front of the user");
        // (Started anew since: it is known then too.)
        for prs in [&prs, &opened(&gh, 61, &ui(), true)] {
            prs.found(&[("o/app".into(), 62), ("o/app".into(), 63)], "t7", "web", Some("shop"), true);
            let held = |n: u64| prs.get(&crate::prs::key("o/app", n)).unwrap();
            assert_eq!((held(62).held_ms.is_some(), held(62).held_unknown, held(63).held_ms), (true, true, None));
        }
        prs.let_go(&k, crate::history::now_ms());
        assert_eq!(m.tick(), [k]);
    }

    /// A session asks for the merge itself, and the user puts that on hold: no merge card, and a word to the tower's
    /// own merges all the same, whoever wrote it down, and whatever comes of the question. It stands over a restart,
    /// until they press.
    #[test]
    fn a_merge_that_a_session_asks_for_waits_while_that_is_on_hold() {
        const NAMED: &str = "Still waiting on you: merging #61 into dev.";
        for (n, (what, by, request)) in [
            ("open", "", NAMED),
            ("named", "mac", NAMED),
            ("no number", "phone:p1", "It needs your merge."),
            ("a tower, on their word", "tower", NAMED),
            ("a question", "tower-shop", "Shall I merge it now?"),
            ("a command", "mac", "gh pr merge 61 --squash"),
            ("known later", "mac", "It needs your merge."),
            ("replaced", "mac", NAMED),
            ("over", "mac", NAMED),
            ("its card is there", "mac", NAMED),
            ("gone before", "mac", NAMED),
            ("its checks fail first", "mac", NAMED),
        ]
        .into_iter()
        .enumerate()
        {
            let gh = fake_gh(&format!("auto-asked-{n}"));
            let k = "o/app#61".to_string();
            serve(&gh, 61, "dev", &["src/Cart.tsx"], "s1");
            let checks = |status: &str, how: Option<&str>| github_says_of(&gh, 61, |v| v["statusCheckRollup"][0] = serde_json::json!({ "__typename": "CheckRun", "name": "test", "status": status, "conclusion": how }));
            checks("IN_PROGRESS", None);
            let prs = match what {
                "known later" => Prs::at(gh.with_file_name("prs-61.json"), gh.clone()),
                _ => found(&gh, 61, &ui(), true),
            };
            // (Without what its plan asks for passed, it is the user's from the start, and has its card.)
            if !["its card is there", "known later"].contains(&what) {
                pass_all(&prs, &k);
            }
            let (cards, merges, m) = with_cards(&gh, &prs);
            let ask = |cards: &super::super::decisions::Decisions, request: &str| {
                let mut set = crate::questions::wait_set("t7", "web", &format!("The cart is done. {request}"), request, "");
                set.space = Some("shop".into());
                if !request.ends_with("dev.") && !request.ends_with("merge.") {
                    set.reason = "it is the user's to say".into();
                }
                crate::daemon::card::sync(&mut set);
                cards.sync_questions(&[set], &|_| crate::decisions::State::Stopped, &|| true);
            };
            ask(&cards, request);
            let all = cards.list(None, false)["decisions"].as_array().unwrap().clone();
            assert_eq!(all.len(), 1 + usize::from(what == "its card is there"), "{what}");
            let id = all.iter().find(|d| d["kind"] == "question").unwrap()["id"].as_str().unwrap().to_string();
            if what == "gone before" {
                // Its session went on a moment before the user put it on hold: that word counts for the merge.
                cards.sync_questions(&[], &|_| crate::decisions::State::Stopped, &|| true);
                let e = cards.hold_with(&id, "not before Jo has seen it", false, by).unwrap_err();
                assert_eq!(e.to_string(), "It is over already. Its merge waits all the same: only your press merges #61.");
                assert!(cards.gone_since(&id).is_some() && prs.get(&k).unwrap().held_line() == Some(HELD.into()), "asked of a tower or a session");
            } else if !by.is_empty() {
                let v = cards.hold_with(&id, "not before Jo has seen it", false, by).unwrap();
                if what == "known later" {
                    assert!(v["hold"]["merges"].is_null(), "{what}");
                } else {
                    // At once, and it says which.
                    assert_eq!((v["hold"]["merges"].clone(), prs.get(&k).unwrap().held_line()), (serde_json::json!([k]), Some(HELD.into())), "{what}");
                }
            }
            match what {
                "replaced" => ask(&cards, "Which colour for the door?"),
                "over" => cards.sync_questions(&[], &|_| crate::decisions::State::Stopped, &|| true),
                "its checks fail first" => {
                    // It is the user's now, so it gets its card, and that takes the hold over.
                    let card = cards.get(&cards.merge_card()).unwrap();
                    assert_eq!(card.hold.map(|h| (h.reason, h.by)), Some(("not before Jo has seen it".into(), "mac".into())), "{what}");
                    // What is new on it brings that card back, as any. The merge stays theirs.
                    checks("COMPLETED", Some("FAILURE"));
                    prs.poll(&k);
                    let card = cards.get(&cards.merge_card()).unwrap();
                    assert_eq!((card.held(), card.back.map(|b| b.why)), (false, Some("PR #61's checks fail now".into())), "{what}");
                }
                _ => {}
            }
            let (prs, cards, merges, m) = match what {
                "known later" => {
                    drop((prs, cards, merges, m));
                    let prs = found(&gh, 61, &ui(), true);
                    let (cards, merges, m) = with_cards(&gh, &prs);
                    (prs, cards, merges, m)
                }
                _ => (prs, cards, merges, m),
            };
            checks("COMPLETED", Some("SUCCESS"));
            prs.poll(&k);
            pass_all(&prs, &k);
            if by.is_empty() {
                assert_eq!(m.tick(), [k], "nothing held it");
                continue;
            }
            let stays = |prs: &Prs, m: &AutoMerger, when: &str| {
                assert_eq!((m.tick(), prscore::auto_path(&prs.get(&k).unwrap(), true)), (vec![], Path::Yours(HELD.into())), "{what}: {when}");
                assert!(!calls(&gh).contains("pr merge"), "{what}: {}", calls(&gh));
            };
            stays(&prs, &m, "green");
            assert!(!cards.merge_card().is_empty(), "{what}: the user can press for it");
            drop((prs, cards, merges, m));
            let prs = Prs::at(gh.with_file_name("prs-61.json"), gh.clone());
            let (cards, merges, m) = with_cards(&gh, &prs);
            stays(&prs, &m, "started anew");
            let pr = prs.get(&k).unwrap();
            let shown = [(k.clone(), crate::merges::As { head: pr.head_sha.clone(), base: pr.base.clone() })].into();
            merges.request("start", "", &cards.merge_card(), &super::super::merges::Press { prs: std::slice::from_ref(&k), shown: &shown, now: vec![k.clone()] }, "mac").unwrap();
            let t = std::time::Instant::now();
            while !calls(&gh).contains("pr merge") {
                assert!(t.elapsed().as_secs() < 20, "{what}: {}", calls(&gh));
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    /// A session's "merge #12 now?" is put on hold while the tower is merging it: up to the last question nothing is
    /// merged, and with the merge out the answer says so. So it is when that had just gone.
    #[test]
    fn rg_a_hold_on_what_a_session_asks_counts_at_any_moment() {
        for gone in [false, true] {
            let says = std::cell::RefCell::new(String::new());
            let hold = |prs: &Prs, gh: &std::path::Path| {
                let (cards, _, _) = with_cards(gh, prs);
                let who = Some(crate::decisions::Who::new("t7", "web"));
                let id = cards.raise(crate::decisions::Raise { text: "Merge #12 now?".into(), why: "design".into(), space: Some("shop".into()), who, ..Default::default() }).0.id;
                if gone {
                    cards.dismiss(&id).unwrap();
                }
                *says.borrow_mut() = match cards.hold_with(&id, "not before Jo has seen it", false, "mac") {
                    Ok(v) => v["says"].as_str().unwrap_or("on hold").to_string(),
                    Err(e) => e.to_string(),
                };
            };
            at_every_question(&format!("rg-asked-{gone}"), hold, |at, too_late, merged, prs, _| {
                let over = if gone { "It is over already. " } else { "" };
                if too_late {
                    assert!(says.borrow().starts_with(&format!("{over}GitHub is merging PR #12 at this moment")), "{at}: {}", says.borrow());
                } else {
                    let held = if gone { "It is over already. Its merge waits all the same: only your press merges #12." } else { "on hold" };
                    assert_eq!((says.borrow().as_str(), merged.len(), prs.get("o/app#12").unwrap().held_line()), (held, 0, Some(HELD.into())), "{at}");
                }
            });
        }
    }
}
