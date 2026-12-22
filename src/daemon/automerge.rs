//! The tower's own merges into dev (`crate::prscore::auto_path`), behind
//! `[prs] auto_merge` (on unless the user turns it off: `tower automerge
//! off`, Settings), and what is followed on dev after them.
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
//! - A PR that is `Ready` (into dev, its reviewer agreed at its head, CI
//!   passes, clean, and nothing on the user's list holds it) is read
//!   once more right before the merge (one no plan predicted: once its
//!   session has reported nothing more for `REPORTING_MS`): its files, and then the PR as GitHub
//!   has it at that moment (`last_look`). Still `Ready`, into the branch it was reviewed for and with
//!   every check finished and passed, and nothing said against it while
//!   GitHub was asked (a break reported, `prs::merge_own`'s `still`), it
//!   is merged pinned to that head commit, with the repo's own method, never
//!   `--admin` (`prs::merge_own`). Anything else and the next look sees it as it is.
//!   Then GitHub is asked, and the session and the
//!   brain are told as after any merge (`Prs::report_merged`, `by` `tower`).
//! - One whose session never said how it validated it has its session
//!   asked, once, and the merge waits for the answer (`Prs::ask_validation`,
//!   ten minutes from when it read it); with none, its review and CI decide.
//! - The user's word to wait with dev deploys holds the merges it covers
//!   (`hold_with_deploys`): in most repos a merge into dev deploys it.
//! - A PR merged into dev, by anyone, that left checks for dev is followed
//!   until each has a result there (`follow`, `crate::into_dev::step`).
//! - A merge GitHub refuses (branch protection, a required review, a check
//!   that turned) is kept as `auto: failed` with why: that PR is the user's
//!   from then on (a merge decision, when its session waits on it), until a
//!   new commit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::into_dev::{self, OnDev, Step};
use crate::prs::{Pr, Prs, Refusal};
use crate::prscore::{self, Auto, Path, Reach};

/// Why the tower merged one, as its card and its session are told: what it
/// is merged on, what its reviewer cleared, and what it owes on dev.
pub fn merged_why(pr: &Pr) -> String {
    let mut s = String::from("its reviewer agreed, its CI passes and nothing of it is yours to decide");
    for (kind, why) in crate::into_dev::cleared(pr) {
        s += &format!("; its reviewer cleared {kind}: {}", crate::agenda::clip(&why, 160));
    }
    if pr.validation.as_ref().is_none_or(|v| v.checks.is_empty()) {
        s += "; no check of it was reported: its session never said how it validated it";
    }
    match crate::into_dev::owed(pr).len() {
        0 => {}
        1 => s += "; 1 check is left to run on dev",
        n => s += &format!("; {n} checks are left to run on dev"),
    }
    s
}

/// What the follow-up of a merged PR reaches outside (`daemon::run` wires it).
#[derive(Clone)]
pub struct Aftercare {
    /// Whether dev has it, as the release track says.
    pub on_dev: Arc<dyn Fn(&Pr) -> OnDev + Send + Sync>,
    /// Its session is told; false: it can't be (it is gone).
    pub tell: Arc<dyn Fn(&Pr, &str) -> bool + Send + Sync>,
    /// Its space's tower is told.
    pub hand: Arc<dyn Fn(&Pr, &str) + Send + Sync>,
    /// The user is asked (title, detail): the decision's id.
    pub raise: Arc<dyn Fn(&Pr, &str, &str) -> Option<String> + Send + Sync>,
    /// That decision isn't needed any more.
    pub settle: Arc<dyn Fn(&str) + Send + Sync>,
}

/// The `why` of the user's decision about a merged PR that stays broken on dev.
pub const BROKEN_WHY: &str = "broken";

/// That decision, for `who` (its session, or its space's tower; None: both
/// have ended, so the main tower, which hands the answer to a session it
/// opens). The PR is named in each option: two such cards, or a question of
/// that session's own, are never taken for one (`Book::same_thing`).
pub fn broken_raise(pr: &Pr, who: Option<crate::decisions::Who>, title: &str, detail: &str, tower: &str) -> crate::decisions::Raise {
    let (n, k) = (pr.number, pr.key());
    let about = format!("About PR #{n} ({}), broken on dev", pr.repo);
    let opt = |label: String, why: &str, pick: bool, text: String| crate::decisions::Opt { label, why: why.into(), pick, text, ..Default::default() };
    let options = vec![
        opt(format!("Revert PR #{n}"), "dev works again; the change comes back in a new PR", true, format!("{about}: the user wants it reverted. Revert it now (gh pr revert {n} --repo {}, into {}); the tower merges that once its reviewer agrees. Bring the change back in a new PR when it works.", pr.repo, pr.base)),
        opt(format!("Keep PR #{n}, fix it"), "dev stays broken until the fix is in", false, format!("{about}: the user wants it kept and fixed. Fix it now in a new PR into {}, then run its check on dev again and report it.", pr.base)),
        opt(format!("Leave PR #{n} as it is"), "that check doesn't matter", false, format!("{about}: the user leaves it as it is. Close its open checks: {tower} validate {k} \"<check>\" not-run --evidence \"the user leaves it\".")),
    ];
    // (With nobody to send it to, an answer is lost: it closes the card and reaches no one.)
    let who = who.or_else(|| Some(crate::decisions::Who { waiting: false, ..crate::decisions::Who::new(&crate::brain::name(), "the main tower") }));
    crate::decisions::Raise { space: pr.space.clone(), who, why: BROKEN_WHY.into(), text: title.into(), detail: detail.into(), options, by_tower: true }
}

/// Said once, on a card, after the update that made auto-merge cover more
/// than low-risk PRs (December 2026), unless the user has set it since
/// (`[prs] auto_merge`). `config`: config.toml; `said`: the file that keeps
/// that it was; `known`: the tower knows PRs (with none, and no settings
/// either, it is a fresh install: nothing to be told of). It is a card in
/// their queue, as the tower's other cards about itself are: not spoken.
pub fn say_wider(decisions: &super::decisions::Decisions, config: &std::path::Path, said: &std::path::Path, known: bool) -> Option<String> {
    if said.exists() {
        return None;
    }
    let known = known || config.exists();
    let text = crate::config::read_text(config);
    let before = match text.and_then(|t| Ok(crate::config::Config::from_text(&t)?.prs.auto_merge_unsaid())) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[automerge] what it covers now isn't said yet, the settings can't be read: {e:#}");
            return None;
        }
    };
    let id = match before.filter(|_| known) {
        None => None,
        Some(was_on) => Some(decisions.offer_auto_merge(Some(crate::decisions::auto_merge_card(was_on)))?),
    };
    // Kept once the card is there: a daemon that stops before says it at its next start.
    let kept = if id.is_some() { "on a card for the user" } else { NOBODY };
    if let Err(e) = crate::save::whole(said, format!("{kept}: what auto-merge covers now\n")) {
        eprintln!("[automerge] {} wasn't written: {e}", said.display());
    }
    id
}

/// How the file that keeps that begins when there was no card to raise.
const NOBODY: &str = "nobody to ask";

/// There was nobody to ask what auto-merge covers now: a fresh install, or
/// one that had set it (`said`: `say_wider`'s file). Not known: false, so a
/// card that couldn't be raised yet holds back what it would have said.
pub fn nobody_to_ask(said: &std::path::Path) -> bool {
    std::fs::read_to_string(said).is_ok_and(|t| t.starts_with(NOBODY))
}

#[derive(Clone)]
pub struct AutoMerger {
    prs: Prs,
    /// How far the setting goes now (`[prs] auto_merge`, `prscore::Reach`).
    on: Arc<dyn Fn() -> Reach + Send + Sync>,
    /// The user's words on waiting with dev deploys in a PR's space (`crate::deploys`).
    deploys_wait: Arc<dyn Fn(&Pr) -> Option<String> + Send + Sync>,
    after: Option<Aftercare>,
    /// Where a PR's dependents are looked for (`crate::impact::roots`).
    roots: Arc<dyn Fn() -> Vec<std::path::PathBuf> + Send + Sync>,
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
    pub fn new<R: Into<Reach>>(prs: Prs, on: impl Fn() -> R + Send + Sync + 'static) -> AutoMerger {
        AutoMerger { prs, on: Arc::new(move || on().into()), roots: Arc::new(Vec::new), tips: Arc::default(), unsaid: Arc::default(), asked: Arc::default(), deploys_wait: Arc::new(|_| None), after: None }
    }

    /// The user's word to wait with dev deploys, for a PR (its words).
    pub fn with_deploy_holds(mut self, f: impl Fn(&Pr) -> Option<String> + Send + Sync + 'static) -> AutoMerger {
        self.deploys_wait = Arc::new(f);
        self
    }

    /// Who runs what a merged PR left for dev, and how it is known to be there.
    pub fn with_aftercare(mut self, a: Aftercare) -> AutoMerger {
        self.after = Some(a);
        self
    }

    /// Where its dependents are looked for (the daemon's: `[prs] impact_roots`).
    pub fn with_roots(mut self, roots: impl Fn() -> Vec<std::path::PathBuf> + Send + Sync + 'static) -> AutoMerger {
        self.roots = Arc::new(roots);
        self
    }

    pub fn on(&self) -> Reach {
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
            self.prs.checks_waited(&k, crate::history::now_ms());
            self.hold_with_deploys(&k);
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
        self.follow(crate::history::now_ms());
        merged
    }

    /// The user said to wait with dev deploys: a merge into dev waits with
    /// them, and goes on when they say go. A hold of its own stays.
    fn hold_with_deploys(&self, k: &str) {
        let Some(pr) = self.prs.get(k).filter(|p| p.open() && prscore::is_dev(&p.base)) else { return };
        let ours = pr.held.as_ref().is_some_and(|h| h.by == into_dev::BY_DEPLOYS);
        match (self.deploys_wait)(&pr) {
            Some(words) if pr.held.is_none() => {
                let words = if words.trim().is_empty() { "wait with dev deploys".to_string() } else { words };
                self.prs.set_held(k, Some(into_dev::Held { words, by: into_dev::BY_DEPLOYS.into(), at_ms: crate::history::now_ms(), card: false }));
            }
            None if ours => drop(self.prs.set_held(k, None)),
            _ => {}
        }
    }

    /// What merged PRs left for dev: each looked at, and the next step taken
    /// (`crate::into_dev::step`). Whoever merged them, and with the setting off too.
    pub fn follow(&self, now: u64) {
        let Some(a) = &self.after else { return };
        let tower = crate::config::tower_bin().display().to_string();
        for pr in self.prs.list().into_iter().filter(|p| p.state == "merged" && prscore::is_dev(&p.base)) {
            // Ones merged before the tower followed them (their checks said nothing of dev) have none.
            if into_dev::owed(&pr).is_empty() && !pr.follow.as_ref().is_some_and(into_dev::Follow::open) {
                continue;
            }
            let k = pr.key();
            let (mut f, step) = into_dev::step(&pr, (a.on_dev)(&pr), &tower, now);
            if pr.follow.as_ref() == Some(&f) && step == Step::Nothing {
                continue;
            }
            eprintln!("[automerge] {k}: its checks on dev: {}{}", f.state, if f.why.is_empty() { String::new() } else { format!(" ({})", f.why) });
            match step {
                Step::Nothing => {}
                Step::Tell(text) => {
                    if !(a.tell)(&pr, &text) {
                        // Its session is gone: its space's tower finds another for it.
                        f = into_dev::Follow { state: "handed".into(), why: "its session has ended".into(), ..f };
                        (a.hand)(&pr, &format!("PR #{} ({})'s session has ended, and this is still to be done: hand it to a session of the space. {}", pr.number, pr.repo, text.trim_start_matches("[tower] ")));
                    }
                }
                Step::Hand(text) => (a.hand)(&pr, &text),
                Step::Raise(title, detail) => match (a.raise)(&pr, &title, &detail) {
                    Some(id) => f.card = id,
                    // Not in the queue: tried again at the next look.
                    None => continue,
                },
            }
            if f.state == "done" && !f.card.is_empty() {
                (a.settle)(&f.card);
            }
            self.prs.set_follow(&k, f);
        }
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
        self.still(&k, sha).map(|_| now)
    }

    /// Whether it is still the tower's to merge at `sha`, by all that is known of it now.
    fn still(&self, k: &str, sha: &str) -> Result<(), String> {
        let now = self.prs.get(k).ok_or("it went from the store")?;
        if now.head_sha != sha {
            return Err(format!("a new commit ({}) since it was looked at", now.head_sha));
        }
        match auto_path(&now, self.on()) {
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
        if sha != pr.head_sha {
            // A push since the last look: the next look sees it whole.
            return Err(format!("a new commit ({sha}) since it was looked at"));
        }
        // What its files and GitHub show now, against what holds a merge.
        let pr = self.last_look(pr, &sha)?;
        // Judged against its base as it was a moment ago: as it is now, or not at all. The last
        // question before the merge (GitHub pins a merge to the head, never to the base); what was
        // told meanwhile comes after it.
        let last = || {
            let tip = crate::prs::fetch_tip(self.prs.gh(), &pr.repo, &pr.base).map_err(|e| format!("GitHub couldn't say how its base stands now: {e:#}"))?;
            if self.prs.get(&k).and_then(|p| p.impact).is_none_or(|i| i.base != tip) {
                return Err(format!("{} has a new commit ({tip}) since it was looked at", pr.base));
            }
            self.still(&k, &sha)
        };
        let why = merged_why(&pr);
        eprintln!("[automerge] {k}: merging into {} ({}; {why})", pr.base, score.line);
        match crate::prs::merge_own(self.prs.gh(), &pr.repo, pr.number, &sha, &pr.base, pr.had.as_ref(), &last) {
            Ok(_) => {
                self.prs.set_auto(&k, Some(Auto { state: "merged".into(), why, sha, at_ms: crate::history::now_ms() }));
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

fn auto_path(pr: &Pr, on: impl Into<Reach>) -> Path {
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
    let same = pr.impact.as_ref().filter(|o| !anew && o.sha == m.head && o.base != m.base && o.rules == crate::impact::RULES && o.too_large == m.too_large && o.read == crate::impact::fingerprint(&m.files));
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
    let mut s = prscore::as_read(prscore::combine(before.as_ref(), &real, sha), m);
    prscore::say_gone(&mut s, &real);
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
pub(super) mod tests {
    use super::*;
    use crate::peers::Caller;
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
        prs.found(&[("o/app".into(), n)], "t7", "web", Some("shop"), true);
        prs.set_review(&crate::prs::key("o/app", n), Some(crate::reviews::Brief { status: "agreed".into(), base: base_of(&prs, n), sha: prs.get(&crate::prs::key("o/app", n)).unwrap().head_sha, ..Default::default() }));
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
    fn a_migration_or_a_pr_into_main_never_merges_by_itself_and_an_unplanned_one_merges_on_what_it_reported() {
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
        // Into dev, no plan predicted it, and its session reported nothing of how it validated it.
        serve(&gh, 24, "dev", &["src/Cart.tsx"], "m4");
        let d = found(&gh, 24, &ui(), false);
        assert!(!d.get("o/app#24").unwrap().asked_validation, "nobody is there to be asked yet, which is no answer");
        for (prs, k) in [(&a, "o/app#21"), (&b, "o/app#22"), (&c, "o/app#23")] {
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
        let all: Vec<Pr> = [&a, &b, &c].iter().flat_map(|p| p.list()).collect();
        assert_eq!(prscore::for_the_user(&all, true).iter().filter(|p| p.waiting).count(), 3);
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
        serve(&gh, 53, "dev", &["src/auth/roles.ts"], "w3");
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
        // One with a migration file is the user's from the start: nothing is asked.
        let (prs, told) = asked(52);
        assert_eq!(told.lock().unwrap().len(), 0);
        assert!(matches!(prscore::auto_path(&prs.get("o/app#52").unwrap(), true), Path::Yours(w) if w.contains("a database migration (db/migrations/0044_x.sql)")));
        // One whose path looks like auth is for its reviewer to rule on first; found real, it is the user's.
        let (prs, told) = asked(53);
        assert_eq!(told.lock().unwrap().len(), 1);
        let pr = prs.rule_as_told("o/app#53", "auth real It lets a viewer edit orders.", "t9").unwrap();
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("confirmed by its reviewer: It lets a viewer")), "{:?}", prscore::auto_path(&pr, true));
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

        // No answer in ten minutes from when it was told: merged on its review and its CI, and it isn't asked again.
        let (prs, told, book) = store(83, true);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        prs.fresh_ask("validate-ask:o/app#83").unwrap();
        prs.validation_waited("o/app#83", crate::history::now_ms() + crate::prs::VALIDATION_WAIT_MS - 1_000);
        assert!(m.tick().is_empty());
        prs.validation_waited("o/app#83", crate::history::now_ms() + crate::prs::VALIDATION_WAIT_MS);
        assert_eq!(m.tick(), ["o/app#83"]);
        assert_eq!((*told.lock().unwrap(), book.lock().unwrap().1), (1, 0));

        // Its session is gone: nobody to wait for, merged at the next look.
        let (prs, told, book) = store(84, false);
        assert_eq!(AutoMerger::new(prs, || true).tick(), ["o/app#84"]);
        assert_eq!((*told.lock().unwrap(), book.lock().unwrap().1), (1, 0));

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
        let brief = |status: &str, sha: &str| Some(crate::reviews::Brief { status: status.into(), reviewer: "t9".into(), sha: sha.into(), base: "dev".into(), ..Default::default() });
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
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("(not run)")));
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
        prs.set_review(k, Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: prs.get(k).unwrap().head_sha, ..Default::default() }));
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
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: prs.get(&k).unwrap().head_sha, ..Default::default() }));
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
        agreed(&prs, k, 0);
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

    /// A store of one PR no plan predicted, its files `files`, asked and
    /// answered as the daemon would: (the store, how often its session was asked).
    pub(crate) fn unplanned(tag: &str, n: u64, base: &str, files: &[&str]) -> (std::path::PathBuf, Prs, Arc<std::sync::Mutex<usize>>) {
        let gh = fake_gh(tag);
        serve(&gh, n, base, files, "h1");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let gh2 = gh.clone();
        prs.on_score(Box::new(move |pr| {
            // (Not read: scored without, to be read again, as the daemon does.)
            let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap_or_default();
            let s = prscore::as_read(prscore::combine(None, &prscore::real_score(&pr.title, &m.paths()), &m.head), &m);
            prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha: m.head, base: m.base, ..Default::default() }) }
        }));
        let asked = Arc::new(std::sync::Mutex::new(0));
        let a2 = asked.clone();
        prs.on_unreported(Box::new(move |_, _| {
            *a2.lock().unwrap() += 1;
            true
        }));
        prs.found(&[("o/app".into(), n)], "t7", "web", Some("shop"), true);
        (gh, prs, asked)
    }

    fn agreed(prs: &Prs, k: &str, rounds: u32) {
        let sha = prs.get(k).unwrap().head_sha;
        prs.set_review(k, Some(crate::reviews::Brief { status: "agreed".into(), reviewer: "t9".into(), rounds, sha, base: prs.get(k).unwrap().base, ..Default::default() }));
    }

    /// The question is in and answered: one check, passed.
    fn answered(prs: &Prs, k: &str) {
        prs.report_check(k, "Cart tests", "passed", "12 passed", "t7").unwrap();
        prs.reported_ago(k, 60_000);
    }

    /// Its reviewer agrees while its session is at work, so the question how
    /// it was validated waits in the queue for longer than ten minutes. Ten
    /// minutes from the asking, its card would come before the session read a
    /// word; and the question would reach it with its PR long merged.
    #[test]
    fn a_question_that_waits_for_a_working_session_starts_its_ten_minutes_when_it_is_read() {
        const MIN: u64 = 60_000;
        let (_, prs, asked) = unplanned("auto-busy-session", 54, "dev", &["src/Cart.tsx"]);
        let k = "o/app#54";
        agreed(&prs, k, 0);
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        assert_eq!(*asked.lock().unwrap(), 1);
        let t0 = prs.get(k).unwrap().validation_wait_ms;
        let mine = |prs: &Prs| prscore::for_the_user(&prs.list(), true).iter().any(|p| p.waiting);
        for minutes in [10, 16, 29] {
            prs.validation_waited(k, t0 + minutes * MIN);
            assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits(_)), "{minutes} minutes in the queue");
            assert!(!mine(&prs), "no card at {minutes} minutes");
        }
        // Its turn ends and it reads it: ten minutes from now.
        prs.fresh_ask("validate-ask:o/app#54").unwrap();
        let told = prs.get(k).unwrap().validation_told_ms;
        assert!(told > 0);
        prs.validation_waited(k, told + 9 * MIN);
        assert!(m.tick().is_empty() && !mine(&prs));
        answered(&prs, k);
        assert_eq!(m.tick(), [k]);
        // Merged meanwhile, or reported on: the question isn't put any more.
        assert!(prs.fresh_ask("validate-ask:o/app#54").unwrap_err().contains("merged already"));
        let (_, prs, _) = unplanned("auto-busy-reported", 55, "dev", &["src/Cart.tsx"]);
        answered(&prs, "o/app#55");
        assert!(prs.fresh_ask("validate-ask:o/app#55").unwrap_err().contains("reported on"));
        // Never read at all: half an hour from the asking, its review and its CI decide.
        let (_, prs, _) = unplanned("auto-busy-never", 56, "dev", &["src/Cart.tsx"]);
        agreed(&prs, "o/app#56", 0);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        let t0 = prs.get("o/app#56").unwrap().validation_wait_ms;
        prs.validation_waited("o/app#56", t0 + crate::prs::VALIDATION_QUEUED_MS);
        assert_eq!(m.tick(), ["o/app#56"]);
    }

    #[test]
    fn a_pr_agreed_on_after_a_round_of_fixes_merges_by_itself() {
        let (_, prs, _) = unplanned("auto-rounds", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        answered(&prs, k);
        let m = AutoMerger::new(prs.clone(), || true);
        prs.set_review(k, Some(crate::reviews::Brief { status: "changes".into(), reviewer: "t9".into(), rounds: 1, ..Default::default() }));
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("its session, to fix what its reviewer found".into()));
        assert!(m.tick().is_empty());
        for status in ["stuck", "ended"] {
            prs.set_review(k, Some(crate::reviews::Brief { status: status.into(), reviewer: "t9".into(), rounds: 3, ..Default::default() }));
            assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(_)), "{status}");
        }
        agreed(&prs, k, 2);
        assert_eq!(m.tick(), [k]);
    }

    /// A word or a file's name is only a guess: its reviewer says which it is.
    #[test]
    fn a_flag_from_a_path_holds_a_merge_until_its_reviewer_clears_it_at_its_head() {
        let (gh, prs, _) = unplanned("auto-flag", 12, "dev", &["scripts/harness/auth/store.ts"]);
        let k = "o/app#12";
        answered(&prs, k);
        agreed(&prs, k, 0);
        let pr = prs.get(k).unwrap();
        assert_eq!(into_dev::to_rule(&pr).len(), 1, "{:?}", pr.score);
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("its reviewer didn't say whether it really does that")));
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        // A ruling needs a flag it has, real or clear, and why.
        for bad in ["money clear It touches no money at all.", "auth maybe It is a test harness only.", "auth clear ok", "breaking clear Nothing uses it anywhere."] {
            assert!(prs.rule_as_told(k, bad, "t9").is_err(), "{bad}");
        }
        // Real: the user's, with its reason.
        prs.rule_as_told(k, "auth real It changes who may open the admin pages.", "t9").unwrap();
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("confirmed by its reviewer: It changes who may open the admin pages")));
        assert!(m.tick().is_empty());
        // Cleared, with why, which stays: on the card, and in the merge's word.
        prs.rule_as_told(k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
        let pr = prs.get(k).unwrap();
        assert_eq!(pr.rulings.len(), 1, "the last word on it");
        assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w == "Its reviewer cleared auth: Only the test harness keeps its token there."), "{:?}", crate::prs::gate(&pr).warnings);
        assert_eq!(prscore::auto_path(&pr, true), Path::Ready);
        // A push: that word was about another commit, and it is asked again.
        serve(&gh, 12, "dev", &["scripts/harness/auth/store.ts", "src/auth/roles.ts"], "h2");
        prs.poll(k);
        agreed(&prs, k, 1);
        assert!(m.tick().is_empty(), "read again at its new head");
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("didn't say")));
        prs.rule_as_told(k, "auth clear Still only the harness, and a comment in roles.ts.", "t9").unwrap();
        assert_eq!(m.tick(), [k]);
        let pr = prs.get(k).unwrap();
        assert_eq!(pr.rulings.iter().map(|r| r.sha.as_str()).collect::<Vec<_>>(), ["h1", "h2"], "both kept");
        assert!(pr.auto.unwrap().why.contains("its reviewer cleared auth: Still only the harness"));
    }

    /// The kinds that stay the user's: found real by its reviewer, or declared by its plan (never cleared by one).
    #[test]
    fn what_stays_the_users_holds_when_real_or_planned() {
        let pr = |kind: &str, from: &str| {
            let reason = format!("{} (x)", prscore::kind_words(kind));
            let score = prscore::Score { needs_review: true, line: format!("Needs review: {reason}"), reasons: vec![reason], flags: vec![kind.into()], from: [(kind.to_string(), from.to_string())].into(), sha: "h1".into(), ..Default::default() };
            Pr {
                repo: "o/app".into(),
                number: 1,
                state: "open".into(),
                base: "dev".into(),
                head_sha: "h1".into(),
                session: "t7".into(),
                waiting: true,
                asked_validation: true,
                mergeable: "mergeable".into(),
                checks: crate::prs::Checks { state: "passing".into(), ..Default::default() },
                score: Some(score),
                impact: Some(crate::impact::Impact { sha: "h1".into(), ..Default::default() }),
                review: Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "h1".into(), ..Default::default() }),
                ..Default::default()
            }
        };
        let ruled = |mut p: Pr, kind: &str, real: bool| {
            p.rulings.push(into_dev::Ruling { kind: kind.into(), real, reason: "as the diff shows".into(), by: "t9".into(), sha: "h1".into(), at_ms: 1, ..Default::default() });
            p
        };
        for kind in ["migration", "secrets", "money", "data", "infrastructure", "deploy", "auth", "security", "escalate"] {
            assert!(matches!(prscore::auto_path(&ruled(pr(kind, into_dev::WORD), kind, true), true), Path::Yours(_)), "{kind}, real");
            assert_eq!(prscore::auto_path(&ruled(pr(kind, into_dev::WORD), kind, false), true), Path::Ready, "{kind}, cleared");
            assert!(matches!(prscore::auto_path(&ruled(pr(kind, into_dev::PLAN), kind, false), true), Path::Yours(_)), "{kind}, as its plan declares: not for its reviewer to clear");
        }
        // New dependencies aren't on that list.
        assert_eq!(prscore::auto_path(&pr("dependencies", into_dev::PATH), true), Path::Ready);
        // A break: only running what uses it says so, and the PR's own session can't clear one.
        let report = |mut p: Pr, verdict: &str, by: &str| {
            p.impact.as_mut().unwrap().reports.push(crate::impact::Report { verdict: verdict.into(), text: "npm test in shop-web".into(), by: by.into(), at_ms: 1, sha: "h1".into() });
            p
        };
        let b = || pr("breaking", into_dev::WORD);
        assert!(matches!(prscore::auto_path(&b(), true), Path::Yours(_)));
        assert!(matches!(prscore::auto_path(&report(b(), "breaks", "t9"), true), Path::Yours(w) if w.contains("npm test in shop-web")));
        assert_eq!(prscore::auto_path(&report(b(), "clean", "t9"), true), Path::Ready);
        assert!(matches!(prscore::auto_path(&report(b(), "clean", "t7"), true), Path::Yours(_)), "by its own session");
        assert_eq!(prscore::auto_path(&report(report(b(), "breaks", "t9"), "clean", "t9"), true), Path::Ready, "found, fixed, and none left at its head");
    }

    #[test]
    fn a_hold_the_user_set_stops_its_merge_until_they_say_go() {
        let (_, prs, _) = unplanned("auto-held", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        answered(&prs, k);
        prs.set_held(k, Some(into_dev::Held { words: "not before the demo".into(), by: "mac".into(), at_ms: 1, card: false }));
        agreed(&prs, k, 0);
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        // Its poll keeps it, and a push past the agreement doesn't lose it.
        prs.poll(k);
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours("you put it on hold: \u{201c}not before the demo\u{201d}".into()));
        prs.set_held(k, None);
        assert_eq!(m.tick(), [k]);

        // Their word to wait with dev deploys holds the merges it covers, and lets them go with it.
        let (_, prs, _) = unplanned("auto-held-deploys", 13, "dev", &["src/Cart.tsx"]);
        let k = "o/app#13";
        answered(&prs, k);
        agreed(&prs, k, 0);
        let wait = Arc::new(AtomicBool::new(true));
        let w2 = wait.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_deploy_holds(move |_| w2.load(Ordering::SeqCst).then(|| "you said to wait with dev deploys (\"until Monday\")".to_string()));
        assert!(m.tick().is_empty());
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("until Monday")));
        wait.store(false, Ordering::SeqCst);
        assert_eq!(m.tick(), [k]);
    }

    /// The daemon's way in: what a session and a space's tower were told, and whether dev has it.
    fn aftercare(on: Arc<std::sync::Mutex<OnDev>>, said: Arc<std::sync::Mutex<Vec<String>>>, reachable: bool) -> Aftercare {
        let (s1, s2, s3, s4) = (said.clone(), said.clone(), said.clone(), said);
        Aftercare {
            on_dev: Arc::new(move |_| *on.lock().unwrap()),
            tell: Arc::new(move |pr, text| {
                if reachable {
                    s1.lock().unwrap().push(format!("{}: {text}", pr.session));
                }
                reachable
            }),
            hand: Arc::new(move |_, text| s2.lock().unwrap().push(format!("tower: {text}"))),
            raise: Arc::new(move |_, title, detail| {
                s3.lock().unwrap().push(format!("user: {title} | {detail}"));
                Some("d1".into())
            }),
            settle: Arc::new(move |id| s4.lock().unwrap().push(format!("settled: {id}"))),
        }
    }

    #[test]
    fn a_check_only_dev_can_run_doesnt_hold_the_merge_and_is_run_there_after_it() {
        const HOUR: u64 = 60 * 60_000;
        let (_, prs, _) = unplanned("auto-dev-check", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        answered(&prs, k);
        agreed(&prs, k, 0);
        // One that any checkout runs can't be put off; not run, it holds the merge, and its session is told how one for dev is said.
        assert!(prs.report_check(k, "The cart's unit tests", "after-merge", "no time now", "t7").is_err());
        let v = super::super::validate(&prs, k, "Totals on dev", "not-run", "waits for the deploy", Some("t7")).unwrap();
        assert!(v["hint"].as_str().unwrap().contains("after-merge --evidence"), "{v}");
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("Totals on dev (not run)")));
        prs.report_check(k, "Totals on dev", "after-merge", "it reads orders only the dev database has", "t7").unwrap();
        prs.reported_ago(k, 60_000);
        assert!(prs.get(k).unwrap().validation.unwrap().line().ends_with("1 check runs on dev after the merge"));
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::NotYet)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on.clone(), said.clone(), true));
        assert_eq!(m.tick(), [k]);
        let state = || prs.get(k).unwrap().follow.unwrap();
        assert_eq!((state().state.as_str(), state().open()), ("deploying", true));
        // Not before dev has it; then once.
        m.follow(state().since_ms + HOUR);
        assert!(said.lock().unwrap().is_empty());
        *on.lock().unwrap() = OnDev::Yes;
        m.follow(crate::history::now_ms());
        m.follow(crate::history::now_ms());
        assert_eq!(said.lock().unwrap().len(), 1);
        assert!(said.lock().unwrap()[0].starts_with("t7: [tower] PR #12 (o/app) is on dev now") && said.lock().unwrap()[0].contains("Totals on dev"), "{:?}", said.lock().unwrap());
        // It fails there: its session fixes or reverts it.
        std::thread::sleep(std::time::Duration::from_millis(3));
        prs.report_check(k, "Totals on dev", "failed", "off by the shipping cost", "t7").unwrap();
        m.follow(crate::history::now_ms());
        m.follow(crate::history::now_ms());
        assert_eq!((said.lock().unwrap().len(), state().state.as_str()), (2, "fixing"));
        assert!(said.lock().unwrap()[1].contains("off by the shipping cost") && said.lock().unwrap()[1].contains("gh pr revert 12"), "{:?}", said.lock().unwrap());
        // Again: its space's tower has it, once.
        std::thread::sleep(std::time::Duration::from_millis(3));
        prs.report_check(k, "Totals on dev", "failed", "still off", "t7").unwrap();
        m.follow(crate::history::now_ms());
        m.follow(crate::history::now_ms() + 9 * HOUR);
        assert_eq!((said.lock().unwrap().len(), state().state.as_str()), (3, "handed"));
        assert!(said.lock().unwrap()[2].starts_with("tower: PR #12 (o/app) is in dev and its check failed on dev again after a fix"));
        // Passed there: over.
        prs.report_check(k, "Totals on dev", "passed", "/tmp/totals-dev.png", "t7").unwrap();
        m.follow(crate::history::now_ms());
        assert_eq!((state().state.as_str(), state().open(), said.lock().unwrap().len()), ("done", false, 3));
    }

    #[test]
    fn a_check_dev_cant_answer_goes_to_its_spaces_tower_once() {
        let owing = |tag: &str, n: u64| {
            let (_, prs, _) = unplanned(tag, n, "dev", &["src/Cart.tsx"]);
            let k = format!("o/app#{n}");
            prs.report_check(&k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
            prs.reported_ago(&k, 60_000);
            agreed(&prs, &k, 0);
            (prs, k)
        };
        // Its deploys can't be seen: asked anyway after a while, and told to make sure. It can't run it: handed on, once.
        let (prs, k) = owing("auto-dev-unseen", 12);
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::Unknown)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on, said.clone(), true));
        assert_eq!(m.tick(), [k.clone()]);
        let t = crate::history::now_ms();
        m.follow(t + into_dev::UNSEEN_MS - 60_000);
        assert!(said.lock().unwrap().is_empty());
        // (The clock goes on from here: a report is made now.)
        let f = prs.get(&k).unwrap().follow.unwrap();
        prs.set_follow(&k, into_dev::Follow { since_ms: f.since_ms - into_dev::UNSEEN_MS, ..f });
        m.follow(t);
        assert!(said.lock().unwrap()[0].contains("can't see this repo's deploys"), "{:?}", said.lock().unwrap());
        std::thread::sleep(std::time::Duration::from_millis(3));
        prs.report_check(&k, "Totals on dev", "not-run", "the test budget is spent", "t7").unwrap();
        m.follow(crate::history::now_ms());
        m.follow(crate::history::now_ms());
        assert_eq!(said.lock().unwrap().len(), 2);
        assert!(said.lock().unwrap()[1].starts_with("tower: PR #12") && said.lock().unwrap()[1].contains("the test budget is spent"));
        // Its tower settles it without a run, with why: over.
        std::thread::sleep(std::time::Duration::from_millis(3));
        prs.report_check(&k, "Totals on dev", "not-run", "the user said to leave it", "tower").unwrap();
        m.follow(crate::history::now_ms());
        assert_eq!(prs.get(&k).unwrap().follow.unwrap().state, "done");
        assert_eq!(said.lock().unwrap().len(), 2);

        // Its session is gone: its space's tower is asked to find another.
        let (prs, k) = owing("auto-dev-gone", 13);
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::Yes)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on, said.clone(), false));
        m.tick();
        m.follow(crate::history::now_ms());
        assert!(said.lock().unwrap()[0].contains("session has ended") && said.lock().unwrap().len() == 1, "{:?}", said.lock().unwrap());
        assert_eq!(prs.get(&k).unwrap().follow.unwrap().state, "handed");
    }

    #[test]
    fn its_reviewer_takes_back_a_check_that_could_run_before_the_merge() {
        let (_, prs, _) = unplanned("auto-dev-back", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
        assert!(prs.holds_after_all(k, "c7", "x", "t9").is_err());
        prs.holds_after_all(k, "Totals on dev", "the seed script makes the same orders locally", "t9").unwrap();
        agreed(&prs, k, 0);
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("Totals on dev (not run)")));
        let e = prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap_err().to_string();
        assert!(e.contains("the seed script makes the same orders locally"), "{e}");
        prs.report_check(k, "Totals on dev", "passed", "ran it on the seed", "t7").unwrap();
        prs.reported_ago(k, 60_000);
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k]);
    }

    /// Whether dev has it, as the state's release tracks say.
    #[test]
    fn dev_has_a_pr_once_its_release_track_says_deployed() {
        let track = |stage: &str, deployed: serde_json::Value| json!({ "shop": { "repos": [{ "repo": "o/app", "deployed": deployed, "changes": [{ "number": 12, "stage": stage }] }] } });
        let pr = Pr { repo: "O/app".into(), number: 12, ..Default::default() };
        let at = |v| super::super::on_dev(&v, &pr);
        assert_eq!(at(track("deployed", json!({ "sha": "a" }))), OnDev::Yes);
        assert_eq!(at(track("released", json!({ "sha": "a" }))), OnDev::Yes);
        assert_eq!(at(track("merged", json!({ "sha": "a" }))), OnDev::NotYet);
        assert_eq!(at(track("merged", json!(null))), OnDev::Unknown);
        assert_eq!(at(json!({})), OnDev::Unknown);
    }

    /// `tower pr hold` and `go`: a session can hold a PR, but never lets go what the user held.
    #[test]
    fn only_the_user_lets_a_held_pr_go() {
        let (_, prs, _) = unplanned("auto-pr-hold", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        let v = super::super::hold_pr(&prs, k, "not before the demo", false, None, &Caller::Unknown).unwrap();
        assert!(v["line"].as_str().unwrap().starts_with("on hold"), "{v}");
        assert_eq!(prs.get(k).unwrap().held.unwrap().words, "not before the demo");
        assert!(super::super::hold_pr(&prs, k, "", true, Some("t7"), &Caller::Session("t7".into())).is_err(), "a session");
        assert!(prs.get(k).unwrap().held.is_some());
        // From a shell of theirs in Herdr: a terminal, and no agent session.
        for c in [Caller::Unknown, Caller::Note("tower-shop".into())] {
            let e = super::super::hold_pr(&prs, k, "", true, Some("t80"), &c).unwrap_err().to_string();
            assert!(e.starts_with("the user holds o/app#") && prs.get(k).unwrap().held.is_some(), "{c:?}: {e}");
        }
        super::super::hold_pr(&prs, k, "", true, Some("t80"), &Caller::Brain("tower".into())).unwrap();
        assert!(prs.get(k).unwrap().held.is_none());
        // Held on its merge card, from the Mac or a phone: the PR is, until the card is let go. Another card's hold isn't its.
        let card = |kind: &str| json!({ "kind": kind, "prs": [{ "key": k }] });
        super::super::hold_its_prs(&prs, &card("question"), "later", false, "mac");
        assert!(prs.get(k).unwrap().held.is_none());
        super::super::hold_its_prs(&prs, &card("merge"), "after lunch", false, "phone:p1");
        assert_eq!(prs.get(k).unwrap().held.map(|h| (h.words, h.by)), Some(("after lunch".into(), "phone:p1".into())));
        super::super::hold_its_prs(&prs, &card("merge"), "", true, "phone:p1");
        assert!(prs.get(k).unwrap().held.is_none());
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

    /// Fewer checks than before at the same commit, those left all passed (a
    /// workflow run again makes its later jobs' checks as it reaches them):
    /// it isn't merged on what is left, whichever look saw it go and
    /// whatever restarted since. Back within a quarter of an hour, the tower
    /// merges it; else it is the user's.
    #[test]
    fn a_check_that_is_gone_holds_the_merge_until_it_is_back() {
        let run = |name: &str| json!({"__typename":"CheckRun","name":name,"status":"COMPLETED","conclusion":"SUCCESS"});
        let started = |name: &str| json!({"__typename":"CheckRun","name":name,"status":"IN_PROGRESS"});
        let k = "o/app#12";
        let two = |tag: &str| {
            let (gh, prs) = low_risk(tag);
            github_says(&gh, |v| v["statusCheckRollup"] = json!([run("test"), run("build")]));
            prs.poll(k);
            (gh, prs)
        };
        let (gh, prs) = two("auto-ci-one-gone");
        let on = |prs: &Prs| AutoMerger::new(prs.clone(), || true);
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("build")]));
        let e = on(&prs).last_look(&prs.get(k).unwrap(), "h1").unwrap_err();
        assert_eq!(e, "a check it had to come back (test)");
        // The background look has the new list, and the tower starts again: still missed.
        prs.poll(k);
        assert!(on(&prs).tick().is_empty());
        let prs = Prs::at(gh.with_file_name("prs-12.json"), gh.clone());
        prs.poll(k);
        assert!(on(&prs).tick().is_empty());
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("a check it had to come back (test)".into()));
        // None at all listed for a moment: the same, not "no checks ran".
        github_says(&gh, |v| v["statusCheckRollup"] = json!([]));
        prs.poll(k);
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits("a check it had to come back (build, test)".into()));
        // Back: merged.
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("test"), run("build")]));
        prs.poll(k);
        assert_eq!(on(&prs).tick(), [k]);

        // GitHub says nothing as the quarter of an hour is over: it isn't given up on that.
        let (gh, prs) = two("auto-ci-gone-silent");
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("build")]));
        prs.poll(k);
        std::fs::remove_file(gh.with_file_name("pr-12.json")).unwrap();
        prs.checks_waited(k, crate::history::now_ms() + crate::prs::GONE_MS);
        assert!(!prs.get(k).unwrap().had.unwrap().late);

        // Another still runs: its turn may be next, so the quarter of an hour begins after that.
        let (gh, prs) = two("auto-ci-gone-late");
        github_says(&gh, |v| v["statusCheckRollup"] = json!([started("build")]));
        prs.poll(k);
        let later = || crate::history::now_ms() + crate::prs::GONE_MS;
        prs.checks_waited(k, later());
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits(_)));
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("build")]));
        prs.poll(k);
        prs.checks_waited(k, later() - 60_000);
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Waits(_)), "not yet");
        prs.checks_waited(k, later());
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours("a check it had is gone and didn't come back (test)".into()));
        assert!(on(&prs).tick().is_empty() && merges(&gh) == 0);
        // It is back after all; or the PR is at another commit, which never had it.
        github_says(&gh, |v| v["statusCheckRollup"] = json!([run("build"), run("test")]));
        prs.poll(k);
        assert_eq!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Ready);
        github_says(&gh, |v| (v["statusCheckRollup"], v["headRefOid"]) = (json!([run("build")]), json!("h2")));
        prs.poll(k);
        assert!(prs.get(k).unwrap().had.unwrap().gone.is_empty());
    }

    // ---- Review of #47: what should hold and doesn't (each fails at 7fe0c9af9) ----

    /// Reviewed, reported on, CI green: the tower's to merge at its next look.
    fn ready(tag: &str, n: u64, files: &[&str]) -> (std::path::PathBuf, Prs, String) {
        let (gh, prs, _) = unplanned(tag, n, "dev", files);
        let k = format!("o/app#{n}");
        answered(&prs, &k);
        agreed(&prs, &k, 0);
        (gh, prs, k)
    }

    fn merges(gh: &std::path::Path) -> usize {
        calls(gh).matches("pr merge").count()
    }

    /// Switched off while a look goes through the PRs: the ones after it aren't merged.
    #[test]
    fn r47_switched_off_during_a_look_nothing_more_is_merged() {
        let (gh, prs, _) = ready("r47-off", 12, &["src/Cart.tsx"]);
        serve(&gh, 13, "dev", &["src/Menu.tsx"], "h1");
        prs.found(&[("o/app".into(), 13)], "t7", "web", Some("shop"), true);
        answered(&prs, "o/app#13");
        agreed(&prs, "o/app#13", 0);
        let on = Arc::new(AtomicBool::new(true));
        let o = on.clone();
        prs.on_merged(Box::new(move |_, _| o.store(false, Ordering::SeqCst)));
        AutoMerger::new(prs.clone(), move || on.load(Ordering::SeqCst)).tick();
        assert_eq!(merges(&gh), 1, "off after the first");
    }

    /// The reviewer said a check can run before the merge; the PR's session puts it off again.
    #[test]
    fn r47_its_session_cant_undo_its_reviewers_word_on_a_check() {
        let (gh, prs, _) = unplanned("r47-overruled", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
        prs.holds_after_all(k, "Totals on dev", "the seed script makes the same orders locally", "t9").unwrap();
        agreed(&prs, k, 0);
        prs.report_check(k, "Totals on dev", "not-run", "no time for the seed", "t7").unwrap();
        let again = prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7");
        prs.reported_ago(k, 60_000);
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((again.is_err(), done, merges(&gh)), (true, vec![], 0));
    }

    /// A deletion the tower's words and file names don't catch: its reviewer sees it in the diff, and says so.
    #[test]
    fn r47_its_reviewer_can_say_real_to_what_the_tower_didnt_find() {
        let (gh, prs, k) = ready("r47-unfound", 12, &["src/jobs/tidy.ts"]);
        assert!(into_dev::stands(&prs.get(&k).unwrap()).is_empty(), "nothing found by a word or a path");
        let said = prs.rule_as_told(&k, "data real It deletes every order older than a year.", "t9").map(|_| ()).map_err(|e| e.to_string());
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((said, done, merges(&gh)), (Ok(()), vec![], 0));
    }

    /// The harness file is gone from the PR, and the real one came with a push: what is asked names the real one.
    #[test]
    fn r47_after_a_push_its_reviewer_is_asked_about_the_file_the_pr_has_now() {
        let (gh, prs, k) = ready("r47-stale-reason", 12, &["scripts/harness/auth/store.ts"]);
        prs.rule_as_told(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
        serve(&gh, 12, "dev", &["src/auth/roles.ts"], "h2");
        prs.poll(&k);
        AutoMerger::new(prs.clone(), || true).tick();
        let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        assert!(asked.contains("src/auth/roles.ts") && !asked.contains("scripts/harness"), "{asked}");
    }

    /// Held on its card before the update (`Pr::held` is new): still held after it.
    #[test]
    fn r47_a_merge_card_held_before_the_update_still_holds() {
        let (gh, prs, k) = ready("r47-old-hold", 12, &["src/Cart.tsx"]);
        let mut b = crate::decisions::Book::default();
        let card = b.sync_merges(&prscore::for_the_user(&prs.list(), false), 1).fresh[0].clone();
        b.hold(&card, "not before the demo", "mac", 2).unwrap();
        assert_eq!(b.held_merge_prs(), [k.clone()]);
        // The new build starts with auto-merge on.
        super::super::carry_holds(&prs, &mut b);
        assert_eq!(prs.get(&k).unwrap().held.map(|h| (h.words, h.by, h.at_ms)), Some(("not before the demo".into(), "mac".into(), 2)));
        b.sync_merges(&prscore::for_the_user(&prs.list(), true), 3);
        let still = b.held_merge_prs();
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((still, done, merges(&gh)), (vec![k.clone()], vec![], 0));
        // Once: let go since (tower pr go), it isn't held again at the next start.
        prs.set_held(&k, None);
        super::super::carry_holds(&prs, &mut b);
        assert!(prs.get(&k).unwrap().held.is_none());
    }

    /// Nobody said how it was validated: whoever reads that it was merged is told so.
    #[test]
    fn r47_a_merge_without_any_reported_check_says_so() {
        let (_, prs, _) = unplanned("r47-silent", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        agreed(&prs, k, 0);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        prs.fresh_ask("validate-ask:o/app#12").unwrap();
        prs.validation_waited(k, crate::history::now_ms() + crate::prs::VALIDATION_WAIT_MS);
        assert_eq!(m.tick(), [k]);
        let why = prs.get(k).unwrap().auto.unwrap().why;
        assert!(why.contains("validated") || why.contains("check"), "{why}");
    }

    /// Broken on dev, and its space's tower says nothing: somebody hears of it again.
    #[test]
    fn r47_a_check_that_failed_on_dev_isnt_left_with_a_silent_tower() {
        const HOUR: u64 = 60 * 60_000;
        let (_, prs, _) = unplanned("r47-handed", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
        prs.reported_ago(k, 60_000);
        agreed(&prs, k, 0);
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::Yes)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on, said.clone(), true));
        m.tick();
        m.follow(crate::history::now_ms());
        for _ in 0..2 {
            std::thread::sleep(std::time::Duration::from_millis(3));
            prs.report_check(k, "Totals on dev", "failed", "off by the shipping cost", "t7").unwrap();
            m.follow(crate::history::now_ms());
        }
        assert_eq!(prs.get(k).unwrap().follow.unwrap().state, "handed");
        let n = said.lock().unwrap().len();
        for h in 1..=14 * 24 {
            m.follow(crate::history::now_ms() + h * HOUR);
        }
        assert!(said.lock().unwrap().len() > n, "two weeks broken, nothing more said after {:?}", said.lock().unwrap().last());
    }

    /// Herdr doesn't answer (hung, or restarting): the PR's session isn't the user.
    #[test]
    #[ignore = "run alone, with HERDER_TOWER_HC=/usr/bin/false"]
    fn r47_a_caller_herdr_cant_name_doesnt_let_a_held_pr_go() {
        assert!(std::env::var("HERDER_TOWER_HC").is_ok_and(|h| h == "/usr/bin/false"));
        let (_, prs, _) = unplanned("r47-caller", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        super::super::hold_pr(&prs, k, "not before the demo", false, None, &Caller::Unknown).unwrap();
        let from = Some("t7");
        let go = super::super::hold_pr(&prs, k, "", true, from, &super::super::caller(from));
        assert!(go.is_err() && prs.get(k).unwrap().held.is_some(), "{go:?}");
    }

    /// A push asks again: whoever rules on it then is told that it was found real before.
    #[test]
    fn r47_after_a_push_its_next_reviewer_is_told_it_was_real_before() {
        let (gh, prs, k) = ready("r47-real-before", 12, &["src/auth/roles.ts"]);
        prs.rule_as_told(&k, "auth real It drops the old totals column.", "t9").unwrap();
        serve(&gh, 12, "dev", &["src/auth/roles.ts", "README.md"], "h2");
        prs.poll(&k);
        AutoMerger::new(prs.clone(), || true).tick();
        let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        // The next one clears it, not knowing: merged.
        agreed(&prs, &k, 0);
        // (Not said yet: the user's.)
        assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(_)));
        prs.rule_as_told(&k, "auth clear Only the README changed since.", "t10").unwrap();
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert!(asked.contains("drops the old totals column"), "merged {done:?}, after asking only: {asked}");
        // Told, and cleared at this commit: its word counts, and it is no longer "real before".
        assert_eq!(done, [k.clone()]);
    }

    /// What its reviewer found and the tower didn't has no flag to come back
    /// with: a push asks the next reviewer all the same.
    #[test]
    fn what_a_reviewer_found_is_asked_again_after_a_push() {
        let (gh, prs, k) = ready("auto-found-before", 12, &["src/jobs/tidy.ts"]);
        prs.rule_as_told(&k, "data real It deletes every order older than a year.", "t9").unwrap();
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours("Needs review: deletes or overwrites data, found by its reviewer: It deletes every order older than a year.".into()));
        serve(&gh, 12, "dev", &["src/jobs/tidy.ts", "README.md"], "h2");
        prs.poll(&k);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        assert!(asked.contains("deletes every order older than a year") && asked.contains("tower review flag o/app#12 data real|clear"), "{asked}");
        // The next reviewer agrees and says nothing of it: the user's.
        agreed(&prs, &k, 0);
        assert_eq!((m.tick(), merges(&gh)), (vec![], 0));
        assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(w) if w.contains("deletes every order")));
        // Gone from it, and said so: the tower's again.
        prs.rule_as_told(&k, "data clear The job only counts them now.", "t10").unwrap();
        assert_eq!(m.tick(), [k]);
    }

    /// A PR that adds or changes a migration file is the user's, whatever its
    /// reviewer says of it. A title that only says the word is ruled on.
    #[test]
    fn a_migration_file_cant_be_cleared() {
        let (gh, prs, k) = ready("auto-migration-file", 12, &["db/migrations/0042_orders.sql"]);
        let e = prs.rule_as_told(&k, "migration clear It only adds an index.", "t9").unwrap_err().to_string();
        assert!(e.contains("a migration file") && e.contains("the user's"), "{e}");
        assert!(into_dev::to_rule(&prs.get(&k).unwrap()).is_empty(), "nothing to ask its reviewer");
        // A ruling kept from before that counts for nothing either.
        let mut pr = prs.get(&k).unwrap();
        pr.rulings = vec![into_dev::Ruling { kind: "migration".into(), real: false, reason: "It only adds an index.".into(), by: "t9".into(), sha: "h1".into(), at_ms: 1, ..Default::default() }];
        assert_eq!(prscore::auto_path(&pr, true), Path::Yours("Needs review: a database migration (db/migrations/0042_orders.sql)".into()));
        assert!(AutoMerger::new(prs, || true).tick().is_empty() && merges(&gh) == 0);
        // Its title says so too, or its plan declared it: the same.
        let both = prscore::combine(None, &prscore::real_score("Add the orders migration", &["db/migrations/0042_orders.sql".into()]), "h1");
        let mut declared = both.clone();
        declared.from.insert("migration".into(), into_dev::PLAN.into());
        for s in [both, declared.clone()] {
            let pr = Pr { score: Some(s), rulings: vec![], ..pr.clone() };
            assert!(into_dev::read_ruling(&pr, "migration clear It only adds an index.", "t9", 1).is_err());
            // Found real first, then cleared: still the user's.
            let mut pr = pr;
            pr.rulings = [true, false].map(|real| into_dev::Ruling { kind: "migration".into(), real, reason: "It only adds an index.".into(), by: "t9".into(), sha: "h1".into(), at_ms: 1, ..Default::default() }).to_vec();
            assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("a database migration")));
        }
        // A plan's word on anything else can't be cleared either, before or after it was found real.
        let auth = prscore::Score { flags: vec!["auth".into()], reasons: vec!["auth (who may edit orders)".into()], from: [("auth".to_string(), into_dev::PLAN.to_string())].into(), ..declared };
        let mut planned = Pr { score: Some(auth), rulings: vec![], ..pr.clone() };
        for _ in 0..2 {
            assert!(into_dev::read_ruling(&planned, "auth clear Nobody's rights change.", "t9", 1).is_err());
            planned.rulings.push(into_dev::read_ruling(&planned, "auth real It lets a viewer edit orders.", "t9", 1).unwrap());
        }
        // The file is gone from it since: its reviewer says what is left.
        let mut gone = prscore::combine(None, &prscore::real_score("Orders", &["db/migrations/0042_orders.sql".into()]), "h1");
        prscore::say_gone(&mut gone, &prscore::real_score("Orders", &["src/Cart.tsx".into()]));
        assert_eq!(gone.reasons, ["a database migration (db/migrations/0042_orders.sql), not in the PR as it is now"]);
        let pr2 = Pr { score: Some(gone), rulings: vec![], ..pr.clone() };
        assert!(into_dev::read_ruling(&pr2, "migration clear The file was taken out again.", "t9", 1).is_ok());
        // The word alone.
        let word = prscore::combine(None, &prscore::real_score("Migrate the cart to the new button", &["src/Cart.tsx".into()]), "h1");
        assert_eq!(word.flags, ["migration"]);
        let pr = Pr { score: Some(word), rulings: vec![], ..pr };
        assert_eq!(into_dev::to_rule(&pr).len(), 1);
        assert!(into_dev::read_ruling(&pr, "migration clear Only a button is moved over.", "t9", 1).is_ok());
    }

    /// An agreement kept before its commit was (stores have some): it doesn't cover what is pushed later.
    #[test]
    fn r47_an_agreement_without_its_commit_doesnt_cover_a_later_push() {
        let (gh, prs, k) = ready("r47-no-sha", 12, &["src/Cart.tsx"]);
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), reviewer: "t9".into(), base: "dev".into(), ..Default::default() }));
        serve(&gh, 12, "dev", &["src/Cart.tsx", "src/Totals.tsx"], "h2");
        prs.poll(&k);
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((done, merges(&gh)), (vec![], 0), "h2 was never reviewed");
    }

    // ---- What does hold up (these pass) ----

    #[test]
    fn r47_ok_what_was_said_of_it_survives_a_restart_and_a_poll() {
        let (gh, prs, k) = ready("r47-ok-restart", 12, &["src/auth/roles.ts"]);
        prs.rule_as_told(&k, "auth real It changes who may open the admin pages.", "t9").unwrap();
        prs.set_held(&k, Some(into_dev::Held { words: "not before the demo".into(), by: "mac".into(), at_ms: 1, card: false }));
        prs.report_check(&k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
        let again = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        again.poll(&k);
        let (a, b) = (prs.get(&k).unwrap(), again.get(&k).unwrap());
        assert_eq!((&a.rulings, &a.held, &a.validation), (&b.rulings, &b.held, &b.validation));
        assert!(b.held.is_some() && b.rulings.len() == 1);
        assert!(AutoMerger::new(again, || true).tick().is_empty());
    }

    #[test]
    fn r47_ok_a_failing_check_or_a_push_at_the_merge_stops_it() {
        for (tag, sha, end) in [("r47-ok-fail", "h1", "FAILURE"), ("r47-ok-push", "h2", "SUCCESS")] {
            let (gh, prs, _) = ready(tag, 12, &["src/Cart.tsx"]);
            let f = gh.with_file_name("pr-12.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["statusCheckRollup"][0]["conclusion"] = json!(end);
            v["headRefOid"] = json!(sha);
            std::fs::write(&f, v.to_string()).unwrap();
            assert!(AutoMerger::new(prs, || true).tick().is_empty(), "{tag}");
            assert_eq!(merges(&gh), 0, "{tag}");
        }
    }

    /// A repo whose only branch to ship from is dev: a merge there may be a release, so it is the user's.
    #[test]
    fn a_repo_with_no_branch_but_dev_isnt_merged_into() {
        let repo = |gh: &std::path::Path, main: &str| std::fs::write(gh.with_file_name("repo.json"), json!({ "viewerDefaultMergeMethod": "SQUASH", "defaultBranchRef": { "name": main } }).to_string()).unwrap();
        let has = |gh: &std::path::Path, name: Option<&str>| {
            let mut refs = json!({ "main": null, "master": null, "prod": null, "production": null, "release": null, "live": null });
            if let Some(n) = name {
                refs[n] = json!({ "name": n });
            }
            std::fs::write(gh.with_file_name("branches.json"), json!({ "data": { "repository": refs } }).to_string()).unwrap();
        };
        let (gh, prs, k) = ready("auto-only-dev", 12, &["src/Cart.tsx"]);
        let m = AutoMerger::new(prs.clone(), || true);
        // Dev is its main branch, and GitHub doesn't say what else there is: not merged, and not given up on.
        repo(&gh, "dev");
        assert_eq!((m.tick(), merges(&gh)), (vec![], 0));
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        // It names no main branch at all: the same.
        repo(&gh, "");
        assert_eq!((m.tick(), merges(&gh)), (vec![], 0));
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        // Nothing else to ship from: the user's, and why.
        repo(&gh, "dev");
        has(&gh, None);
        assert_eq!((m.tick(), merges(&gh)), (vec![], 0));
        let path = prscore::auto_path(&prs.get(&k).unwrap(), true);
        assert!(matches!(&path, Path::Yours(w) if w.contains("dev is the only branch it ships from")), "{path:?}");
        // They merge it as ever.
        assert_eq!(crate::prs::merge(&gh, "o/app", 12, "h1", false).unwrap().state, "merged");
        // Dev is only where its PRs go: it ships from prod.
        let (gh, prs, k) = ready("auto-dev-and-prod", 12, &["src/Cart.tsx"]);
        repo(&gh, "dev");
        has(&gh, Some("prod"));
        assert_eq!((AutoMerger::new(prs, || true).tick(), merges(&gh)), (vec![k], 1));
    }

    /// Broken on dev, and its space's tower does nothing: told once more after a day, the user asked after another.
    #[test]
    fn a_pr_left_broken_on_dev_comes_to_the_user() {
        let (_, prs, _) = unplanned("auto-left-broken", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        for c in ["Totals on dev", "Mail on dev"] {
            prs.report_check(k, c, "after-merge", "only dev has the orders", "t7").unwrap();
        }
        prs.reported_ago(k, 60_000);
        agreed(&prs, k, 0);
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::Yes)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on, said.clone(), true));
        assert_eq!(m.tick(), [k]);
        let now = crate::history::now_ms;
        m.follow(now());
        for _ in 0..2 {
            std::thread::sleep(std::time::Duration::from_millis(3));
            prs.report_check(k, "Totals on dev", "failed", "off by the shipping cost", "t7").unwrap();
            m.follow(now());
        }
        let (t, n) = (prs.get(k).unwrap().follow.unwrap().since_ms, said.lock().unwrap().len());
        let since = |n: usize| said.lock().unwrap()[n..].to_vec();
        m.follow(t + into_dev::SILENT_MS - 1);
        assert_eq!(since(n), [""; 0]);
        // A daemon that was off for a week says it, and doesn't ask the user in the same breath.
        let back = t + 7 * into_dev::SILENT_MS;
        for _ in 0..3 {
            m.follow(back);
        }
        assert!(matches!(&since(n)[..], [a] if a.starts_with("tower: PR #12") && a.contains("still broken there: Totals on dev: off by the shipping cost")), "{:?}", since(n));
        for d in 1..10 {
            m.follow(back + d * into_dev::SILENT_MS);
        }
        assert!(matches!(&since(n + 1)[..], [a] if a.starts_with("user: PR #12 (o/app) is in dev and a check of it still fails there: revert it, or keep it") && a.contains("off by the shipping cost")), "{:?}", since(n + 1));
        assert_eq!(prs.get(k).unwrap().follow.unwrap().card, "d1");
        // Mended before they answered: nothing left to decide.
        for c in ["Totals on dev", "Mail on dev"] {
            prs.report_check(k, c, "passed", "matches the order", "t7").unwrap();
        }
        m.follow(back + 20 * into_dev::SILENT_MS);
        assert_eq!(since(n + 2), ["settled: d1"]);
        assert_eq!(prs.get(k).unwrap().follow.unwrap().state, "done");
    }

    /// That decision is a card of its own, whatever else its session has open.
    #[test]
    fn each_pr_broken_on_dev_is_a_card_of_its_own() {
        let dir = fake_gh("auto-broken-cards").parent().unwrap().to_path_buf();
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let d = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let who = || Some(crate::decisions::Who::new("t7", "web"));
        let (task, ..) = d.failed(crate::decisions::Failure { space: Some("shop".into()), task: "k1".into(), who: who(), title: "Mend the totals".into(), ..Default::default() });
        let broken = |n: u64| {
            let check = prscore::Check { id: "c1".into(), what: "Totals on dev".into(), status: prscore::FAILED.into(), when: prscore::AFTER.into(), proof: "off by the shipping cost".into(), at_ms: Some(5), ..Default::default() };
            let pr = Pr {
                repo: "o/app".into(),
                number: n,
                base: "dev".into(),
                state: "merged".into(),
                session: "t7".into(),
                name: "web".into(),
                space: Some("shop".into()),
                validation: Some(prscore::Validation { checks: vec![check], ..Default::default() }),
                follow: Some(into_dev::Follow { state: "handed".into(), since_ms: 10, failed: 2, reminded_ms: 20, ..Default::default() }),
                ..Default::default()
            };
            let (_, Step::Raise(title, detail)) = into_dev::step(&pr, OnDev::Yes, "tower", 20 + into_dev::SILENT_MS) else { panic!("asked") };
            d.raise(broken_raise(&pr, who(), &title, &detail, "tower")).0
        };
        let (a, b) = (broken(12), broken(13));
        assert!(a.fresh && b.fresh && a.id != b.id && ![&a.id, &b.id].contains(&&task.id), "{a:?} {b:?}");
        let card = d.get(&a.id).unwrap();
        assert!(!card.held() && card.options.len() == 3 && card.detail.contains("off by the shipping cost"), "{card:?}");
        // Each answer goes to its session, about that PR.
        for (n, says) in [(0, "gh pr revert 12 --repo o/app"), (1, "in a new PR into dev"), (2, "tower validate o/app#12")] {
            let crate::decisions::Act::Send { to, text, .. } = crate::decisions::act(&card, &json!({ "choice": n }), true).unwrap() else { panic!("sent") };
            assert!(to[0].address == "t7" && text.contains(says), "{text}");
        }
        // The same PR again: the same card.
        assert_eq!(broken(12).id, a.id);
    }

    /// Only a tower known to be on the user's words speaks for them, and only they let a merge card go.
    #[test]
    fn a_tower_that_isnt_on_the_users_words_lets_nothing_go() {
        use super::super::{may_unhold, on_words};
        let tower = || "tower-shop".to_string();
        assert_eq!(on_words(tower(), Some(true), false), Caller::Brain(tower()));
        for (user, note) in [(None, false), (Some(false), false), (Some(false), true), (Some(true), true)] {
            assert_eq!(on_words(tower(), user, note), Caller::Note(tower()), "{user:?} {note}");
        }
        let hold = Some(crate::decisions::Hold { reason: "not yet".into(), ..Default::default() });
        let card = crate::decisions::Decision { id: "d1".into(), kind: crate::decisions::Kind::Merge, hold: hold.clone(), ..Default::default() };
        for c in [Caller::Unknown, Caller::Session("t7".into()), Caller::Note(tower())] {
            assert!(may_unhold(Some(&card), "", || c.clone()).unwrap_err().starts_with("the user holds d1"), "{c:?}");
        }
        assert!(may_unhold(Some(&card), "", || Caller::User).is_ok() && may_unhold(Some(&card), "", || Caller::Brain(tower())).is_ok());
        // Its button on the Mac or the phone; and a card that holds no merge.
        assert!(may_unhold(Some(&card), "mac", || Caller::Unknown).is_ok());
        let other = crate::decisions::Decision { kind: crate::decisions::Kind::Choice, ..card };
        assert!(may_unhold(Some(&other), "", || Caller::Unknown).is_ok());
    }

    /// Checks nobody ran break nothing: its space's tower hears once more, and the user isn't asked.
    #[test]
    fn a_check_never_run_on_dev_is_said_once_more_and_no_decision() {
        let (_, prs, _) = unplanned("auto-left-unrun", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap();
        prs.reported_ago(k, 60_000);
        agreed(&prs, k, 0);
        let (on, said) = (Arc::new(std::sync::Mutex::new(OnDev::Yes)), Arc::new(std::sync::Mutex::new(vec![])));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(aftercare(on, said.clone(), true));
        m.tick();
        let t = crate::history::now_ms();
        for h in 0..24 * 14 {
            m.follow(t + h * 60 * 60_000);
        }
        let said = said.lock().unwrap().clone();
        // Asked, handed on after four hours, and said once more.
        assert_eq!(said.iter().map(|s| s.split(':').next().unwrap()).collect::<Vec<_>>(), ["t7", "tower", "tower"], "{said:?}");
        assert!(said[2].contains("still have no result"), "{said:?}");
    }

    #[test]
    fn what_auto_merge_covers_now_is_said_once() {
        let dir = fake_gh("auto-wider").parent().unwrap().to_path_buf();
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let d = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let (config, said) = (dir.join("config.toml"), dir.join("said"));
        let say = |known: bool| say_wider(&d, &config, &said, known);
        // Settings that can't be read: nothing said, and not taken as said.
        std::fs::write(&config, "[prs\n").unwrap();
        assert!(say(true).is_none() && !said.exists());
        std::fs::write(&config, "[prs]\nauto_merge_low_risk = true\n").unwrap();
        let id = say(true).expect("said");
        let card = d.get(&id).unwrap();
        assert!(card.title.contains("more than low-risk PRs") && card.detail.contains("a database migration") && card.detail.contains("main or prod"), "{card:?}");
        assert!(card.detail.starts_with("Until you answer, it merges low-risk PRs only, as before."), "{card:?}");
        assert!(say(true).is_none(), "once");
        // What each answer does. Only a button's own words press it; more than that, typed on
        // the card, goes to the main tower and the card stays.
        let act = |body: Value| crate::decisions::act(&card, &body, true);
        assert_eq!(act(json!({ "choice": 1 })).unwrap(), crate::decisions::Act::AutoMerge { on: false, label: "Turn it off".into() });
        for (words, on) in [("Turn it on", true), ("turn it on.", true), ("turn it off", false)] {
            assert!(matches!(act(json!({ "other": words, "by": "mac" })).unwrap(), crate::decisions::Act::AutoMerge { on: o, .. } if o == on), "{words}");
        }
        for more in ["what does it cover?", "on, but not for the shop", "don't turn it off", "on Monday", "ok, later", "yes tomorrow", "no idea", "turn it on next week", "keep it on"] {
            let crate::decisions::Act::PrNote { to, text, .. } = act(json!({ "other": more, "by": "mac" })).unwrap() else { panic!("{more}: pressed a button") };
            assert!(text == more && to.len() == 1 && to[0].0 == crate::brain::name() && to[0].1.contains(more) && to[0].1.contains("Nothing was switched"), "{to:?}");
            // (A tower that passes them on hears at once that they answer nothing.)
            assert!(act(json!({ "other": more, "by": "phone:p1" })).is_ok(), "{more}");
            for by in ["cli", "terminal:t50", ""] {
                assert!(act(json!({ "other": more, "by": by })).is_err(), "{more}, by {by:?}");
            }
        }
        assert_eq!(d.get(&id).unwrap().state, crate::decisions::State::Open);
        crate::config::set_auto_merge(&config, false).unwrap();
        assert!(!crate::config::Config::from_text(&std::fs::read_to_string(&config).unwrap()).unwrap().prs.auto_merge);
        // Never set, on an install that knows PRs: said, as it was off before.
        let (none, said) = (dir.join("none.toml"), |n: &str| dir.join(format!("said-{n}")));
        d.dismiss(&id).unwrap();
        let id = say_wider(&d, &none, &said("a"), true).expect("said");
        assert!(d.get(&id).unwrap().detail.starts_with("Until you answer, every merge stays yours, as before."));
        d.dismiss(&id).unwrap();
        // A fresh install, one that set it since, and an old off: never.
        std::fs::write(&config, "[prs]\nauto_merge = true\n").unwrap();
        let old = dir.join("old.toml");
        std::fs::write(&old, "[prs]\nauto_merge_low_risk = false\n").unwrap();
        for (n, c, known) in [("b", &none, false), ("c", &config, true), ("d", &old, true)] {
            assert!(say_wider(&d, c, &said(n), known).is_none() && said(n).exists(), "{n}");
        }
    }

    // ---- r47b: second look at #47 ----

    #[test]
    fn r47b_orig_a_pr_moved_onto_main_since_the_last_look_is_not_merged() {
        let (gh, prs, k) = ready("r47-base", 12, &["src/Cart.tsx"]);
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        serve(&gh, 12, "main", &["src/Cart.tsx"], "h1");
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((done, merges(&gh)), (vec![], 0), "merged into {}", prs.get(&k).unwrap().base);
    }

    #[test]
    fn r47b_orig_a_check_that_runs_again_at_the_merge_stops_it() {
        let mut merged = vec![];
        for (tag, checks) in [("r47-pending", json!([{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS"}])), ("r47-none", json!([]))] {
            let (gh, prs, _) = ready(tag, 12, &["src/Cart.tsx"]);
            let f = gh.with_file_name("pr-12.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["statusCheckRollup"] = checks;
            std::fs::write(&f, v.to_string()).unwrap();
            AutoMerger::new(prs.clone(), || true).tick();
            if merges(&gh) > 0 {
                merged.push(tag);
            }
        }
        assert!(merged.is_empty(), "merged with: {merged:?}");
    }

    #[test]
    fn r47b_orig_an_agreement_without_its_commit_doesnt_cover_a_later_push() {
        let (gh, prs, k) = ready("r47-no-sha", 12, &["src/Cart.tsx"]);
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), reviewer: "t9".into(), ..Default::default() }));
        serve(&gh, 12, "dev", &["src/Cart.tsx", "src/Totals.tsx"], "h2");
        prs.poll(&k);
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((done, merges(&gh)), (vec![], 0), "h2 was never reviewed");
    }

    /// GitHub's `files` stops at 100: a migration after that is in the diff only.
    #[test]
    fn r47b_a_migration_after_the_hundredth_file_holds_the_merge() {
        let all: Vec<String> = (0..130).map(|i| format!("src/{i:03}.ts")).chain(["supabase/migrations/0042_orders.sql".into()]).collect();
        let (gh, prs, _) = unplanned("r47b-hundred", 12, "dev", &all[..100].iter().map(String::as_str).collect::<Vec<_>>());
        let diff: String = all.iter().map(|f| format!("diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -0,0 +1 @@\n+x\n")).collect();
        std::fs::write(gh.with_file_name("diff-12.patch"), diff).unwrap();
        std::fs::write(gh.with_file_name("files.txt"), all.join("\n")).unwrap();
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(gh.with_file_name("pr-12.json")).unwrap()).unwrap();
        v["changedFiles"] = json!(all.len());
        std::fs::write(gh.with_file_name("pr-12.json"), v.to_string()).unwrap();
        let k = "o/app#12".to_string();
        answered(&prs, &k);
        agreed(&prs, &k, 0);
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((done, merges(&gh)), (vec![], 0));
    }

    /// GitHub gives no diff of it, with these words (None: it does again).
    fn refuses(gh: &std::path::Path, with: Option<&str>) {
        let f = gh.with_file_name("refuses");
        match with {
            Some(w) => std::fs::write(f, w).unwrap(),
            None => std::fs::remove_file(f).unwrap(),
        }
    }

    const TOO_LARGE: &str = "gh: Sorry, the diff exceeded the maximum number of files (300). Consider using 'List pull requests files' API or locally cloning the repository instead. (HTTP 406)";

    /// A PR of `n` files, too large for a diff, whose first hundred `gh pr view`
    /// names and whose paged list has `listed` of (None: that call fails).
    fn large(tag: &str, n: usize, listed: Option<usize>) -> (std::path::PathBuf, Prs, String) {
        let all: Vec<String> = (0..n).map(|i| format!("src/{i:03}.ts")).collect();
        let (gh, prs, k) = ready(tag, 12, &all[..100].iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(l) = listed {
            std::fs::write(gh.with_file_name("files.txt"), all[..l].join("\n")).unwrap();
        }
        github_says(&gh, |v| v["changedFiles"] = json!(n));
        refuses(&gh, Some(TOO_LARGE));
        (gh, prs, k)
    }

    /// Files nobody could read are nobody's to vouch for: the user's, with
    /// why, whatever its reviewer says, until GitHub shows it whole.
    #[test]
    fn a_pr_whose_files_cant_all_be_read_is_the_users() {
        let (gh, prs, k) = large("files-short", 130, Some(120));
        let on = |prs: &Prs| AutoMerger::new(prs.clone(), || true);
        assert!(on(&prs).tick().is_empty());
        let why = |prs: &Prs| match prscore::auto_path(&prs.get(&k).unwrap(), true) {
            Path::Yours(why) => why,
            p => panic!("{p:?}"),
        };
        assert_eq!(why(&prs), "Needs review: it changes 130 files and GitHub lists only 120 of them");
        assert!(into_dev::to_rule(&prs.get(&k).unwrap()).is_empty(), "nothing its reviewer could rule on");
        let e = prs.rule_as_told(&k, "unlisted clear \"I read them all in the checkout\"", "t9").unwrap_err().to_string();
        assert!(e.contains("GitHub lists only 120 of them") && e.contains("that merge is the user's"), "{e}");
        // The rest is listed, but what it does with them isn't.
        std::fs::write(gh.with_file_name("files.txt"), (0..130).map(|i| format!("src/{i:03}.ts")).collect::<Vec<_>>().join("\n")).unwrap();
        read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap();
        assert_eq!(why(&prs), "Needs review: it changes 130 files, and GitHub gives no diff of a change that large, so nobody searched who depends on it");
        // Its diff is there: the flag is gone at the next reading.
        refuses(&gh, None);
        let (s, _) = read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap();
        assert!(!s.needs_review && s.line == prscore::LOW_LINE, "{s:?}");
        assert_eq!(on(&prs).tick(), [k.clone()]);
    }

    /// The list of its files couldn't be read, or a push came between: GitHub's
    /// answer is missing, not the files, so it is read again and nobody asked.
    #[test]
    fn a_file_list_github_couldnt_give_is_read_again() {
        let (gh, prs, k) = large("files-down", 130, None);
        let unlisted = || prs.get(&k).unwrap().score.unwrap().flags.iter().any(|f| f == prscore::UNLISTED);
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty() && !unlisted());
        // A hundred listed and no count of them all: the paged list is asked too.
        std::fs::write(gh.with_file_name("files.txt"), (0..130).map(|i| format!("src/{i:03}.ts")).collect::<Vec<_>>().join("\n")).unwrap();
        github_says(&gh, |v| v["changedFiles"] = json!(null));
        let read = crate::prs::fetch_merging(&gh, "o/app", 12).unwrap();
        assert_eq!((read.files.len(), read.of, read.too_large), (130, 0, true));
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty() && unlisted());

        // A push while the pages are read: they may be of either commit.
        let (gh, _, _) = large("files-moved", 130, Some(130));
        let script = std::fs::read_to_string(&gh).unwrap().replace(r#""api --paginate") cat"#, r#""api --paginate") sed -i '' 's/"headRefOid":"h1"/"headRefOid":"h2"/' "$D/pr-12.json"; cat"#);
        std::fs::write(&gh, script).unwrap();
        let e = crate::prs::fetch_merging(&gh, "o/app", 12).err().unwrap().to_string();
        assert_eq!(e, "a new commit (h2) came while its files were read");
        assert_eq!(crate::prs::fetch_merging(&gh, "o/app", 12).unwrap().head, "h2", "read again: all of the new one");
    }

    /// Too large for a diff, and a push between GitHub's word on the PR and the list of its files.
    #[test]
    fn the_names_of_another_commits_files_are_not_this_ones() {
        let (gh, _, _) = large("files-other-head", 130, Some(130));
        let commit = json!({ "oid": "made-12", "parents": { "nodes": [{ "oid": "base0" }, { "oid": "h1" }] } });
        let said = json!({ "data": { "repository": { "pullRequest": { "state": "OPEN", "headRefOid": "h1", "baseRef": { "target": { "oid": "base0" } }, "potentialMergeCommit": commit } } } });
        std::fs::write(gh.with_file_name("merging-12.json"), said.to_string()).unwrap();
        assert_eq!(crate::prs::fetch_merging(&gh, "o/app", 12).unwrap().head, "h1");
        github_says(&gh, |v| v["headRefOid"] = json!("h2"));
        let e = crate::prs::fetch_merging(&gh, "o/app", 12).unwrap_err().to_string();
        assert_eq!(e, "a new commit (h2) came while its files were read");
    }

    /// Found by the daemon when it is that large already: the user's from its first moment.
    #[test]
    fn a_pr_found_too_large_for_a_diff_is_the_users() {
        let gh = fake_gh("found-large");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "h1");
        refuses(&gh, Some(TOO_LARGE));
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let shared = super::super::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        let plans = super::super::plans::Plans::at(gh.with_file_name("plans.json"), shared, super::super::sendq::SendQueue::open());
        let gh2 = gh.clone();
        prs.on_score(Box::new(move |pr| super::super::score_found(&plans, &gh2, pr, &[])));
        prs.found(&[("o/app".into(), 12)], "t7", "web", Some("shop"), true);
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!(pr.score.as_ref().unwrap().flags, [prscore::UNLISTED]);
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.contains("GitHub gives no diff of a change that large")));
    }

    /// Its base went on, and with that GitHub gives its diff again, of the same
    /// files: who depends on it is searched then, not taken from when it couldn't be.
    #[test]
    fn a_diff_github_gives_again_is_searched() {
        let (gh, prs, k) = ready("diff-again", 12, &["src/Cart.tsx"]);
        refuses(&gh, Some(TOO_LARGE));
        read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap();
        assert!(prs.get(&k).unwrap().impact.unwrap().too_large);
        refuses(&gh, None);
        std::fs::write(gh.with_file_name("tip"), "base1").unwrap();
        // (Its merge is held, so this look only reads it.)
        prs.set_held(&k, Some(into_dev::Held { words: "wait".into(), by: "cli".into(), at_ms: 1, card: false }));
        AutoMerger::new(prs.clone(), || true).tick();
        let pr = prs.get(&k).unwrap();
        assert!(!pr.impact.unwrap().too_large && pr.score.unwrap().flags.is_empty());
    }

    /// A push that takes the file out that gave a flag: the flag stays for its
    /// reviewer, and says that it isn't in the PR any more.
    #[test]
    fn a_flag_whose_file_was_taken_out_says_so_at_the_next_look() {
        let (gh, prs, k) = ready("flag-gone", 12, &["infra/main.tf", "src/Cart.tsx"]);
        github_says(&gh, |v| (v["headRefOid"], v["files"]) = (json!("h2"), json!([{ "path": "src/Cart.tsx" }])));
        prs.poll(&k);
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        let s = prs.get(&k).unwrap().score.unwrap();
        assert!(s.sha == "h2" && s.reasons.len() == 1 && s.reasons[0].ends_with(prscore::GONE), "{s:?}");
    }

    /// Merged, its session can't put a check off until dev any more: dev has it.
    #[test]
    fn a_check_of_a_merged_pr_isnt_put_off() {
        let (gh, prs, k) = ready("after-merged", 12, &["src/Cart.tsx"]);
        github_says(&gh, |v| v["state"] = json!("MERGED"));
        prs.poll(&k);
        let e = prs.report_check(&k, "Totals", "after-merge", "only dev has the orders", "t7").unwrap_err().to_string();
        assert!(e.contains("is merged: run it on dev now"), "{e}");
        assert!(prs.report_check(&k, "Totals", "passed", "they match on dev", "t7").is_ok());
    }

    fn broken_pr(n: u64) -> Pr {
        let check = prscore::Check { id: "c1".into(), what: "Totals on dev".into(), status: prscore::FAILED.into(), when: prscore::AFTER.into(), proof: "off by the shipping cost".into(), at_ms: Some(5), ..Default::default() };
        Pr {
            repo: "o/app".into(),
            number: n,
            base: "dev".into(),
            state: "merged".into(),
            session: "t7".into(),
            name: "web".into(),
            space: Some("shop".into()),
            validation: Some(prscore::Validation { checks: vec![check], ..Default::default() }),
            follow: Some(into_dev::Follow { state: "handed".into(), since_ms: 10, failed: 2, reminded_ms: 20, ..Default::default() }),
            ..Default::default()
        }
    }

    fn raise_broken(d: &super::super::decisions::Decisions, n: u64, who: Option<crate::decisions::Who>) -> crate::decisions::Raised {
        let pr = broken_pr(n);
        let (_, Step::Raise(title, detail)) = into_dev::step(&pr, OnDev::Yes, "tower", 20 + into_dev::SILENT_MS) else { panic!("asked") };
        d.raise(broken_raise(&pr, who, &title, &detail, "tower")).0
    }

    fn cards(tag: &str) -> super::super::decisions::Decisions {
        let dir = fake_gh(tag).parent().unwrap().to_path_buf();
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        super::super::decisions::Decisions::at(shared, dir.join("decisions.json"))
    }

    /// The user answered about #12; #13 breaks a few minutes later, from the same session.
    #[test]
    fn r47b_a_second_pr_broken_on_dev_is_asked_after_the_first_was_answered() {
        let d = cards("r47b-second-broken");
        let who = || Some(crate::decisions::Who::new("t7", "web"));
        let a = raise_broken(&d, 12, who());
        d.answered(&a.id, "Revert PR #12");
        let b = raise_broken(&d, 13, who());
        assert!(b.fresh && b.id != a.id, "{b:?}");
    }

    /// Its fix is open and waits on a merge card when it is raised.
    #[test]
    fn r47b_a_broken_pr_shows_beside_the_merge_card_of_its_fix() {
        let d = cards("r47b-beside-fix");
        let (_, prs, _) = unplanned("r47b-beside-fix-prs", 14, "main", &["src/Cart.tsx"]);
        d.sync_prs(&prscore::for_the_user(&prs.list(), true));
        let r = raise_broken(&d, 12, Some(crate::decisions::Who::new("t7", "web")));
        let c = d.get(&r.id).unwrap();
        assert!(r.fresh && !c.held() && c.kind == crate::decisions::Kind::Choice, "{c:?}");
    }

    /// Nobody left to tell: its session and its space's tower have ended.
    #[test]
    fn r47b_a_broken_pr_nobody_works_on_can_still_be_answered() {
        let d = cards("r47b-nobody");
        let r = raise_broken(&d, 12, None);
        let c = d.get(&r.id).unwrap();
        let a = crate::decisions::act(&c, &json!({ "choice": 0 }), true);
        assert!(matches!(&a, Ok(crate::decisions::Act::Send { to, .. }) if !to.is_empty()), "{a:?}");
    }

    /// Held on its own for one reason, then with its card for another: letting the card go keeps the first.
    #[test]
    fn r47b_letting_a_card_go_keeps_what_was_held_on_a_pr_itself() {
        let (_, prs, _) = unplanned("r47b-two-holds", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        super::super::hold_pr(&prs, k, "not before legal has read it", false, None, &Caller::User).unwrap();
        let card = json!({ "kind": "merge", "prs": [{ "key": k }] });
        super::super::hold_its_prs(&prs, &card, "not before the demo", false, "mac");
        super::super::hold_its_prs(&prs, &card, "", true, "mac");
        assert!(prs.get(k).unwrap().held.is_some());
    }

    /// The deploy wait's hold gives way to a card's, comes back once the card
    /// is let go, and `tower pr go` ends what is on the PR.
    #[test]
    fn a_card_hold_and_a_deploy_wait_leave_each_other_alone() {
        let (_, prs, _) = unplanned("two-holds-deploys", 12, "dev", &["src/Cart.tsx"]);
        let k = "o/app#12";
        let m = AutoMerger::new(prs.clone(), || true).with_deploy_holds(|_| Some("you said to wait with dev deploys".into()));
        let held = || prs.get(k).unwrap().held.map(|h| (h.by, h.card));
        let card = json!({ "kind": "merge", "prs": [{ "key": k }] });
        m.tick();
        assert_eq!(held(), Some((into_dev::BY_DEPLOYS.into(), false)));
        super::super::hold_its_prs(&prs, &card, "not before the demo", false, "mac");
        m.tick();
        assert_eq!(held(), Some(("mac".into(), true)));
        super::super::hold_its_prs(&prs, &card, "", true, "mac");
        assert_eq!(held(), None);
        m.tick();
        assert_eq!(held(), Some((into_dev::BY_DEPLOYS.into(), false)));
        // Held on its own after its card: the card let go doesn't end that.
        super::super::hold_its_prs(&prs, &card, "not before the demo", false, "mac");
        super::super::hold_pr(&prs, k, "not before legal has read it", false, None, &Caller::User).unwrap();
        super::super::hold_its_prs(&prs, &card, "", true, "mac");
        assert_eq!(prs.get(k).unwrap().held.unwrap().words, "not before legal has read it");
        super::super::hold_pr(&prs, k, "", true, None, &Caller::User).unwrap();
        assert_eq!(held(), None);
    }

    /// Not asked while its answer would merge nothing: that isn't an
    /// unanswered question, and it is asked once the tower merges again.
    #[test]
    fn a_session_is_asked_only_once_the_tower_would_merge_on_its_answer() {
        let gh = fake_gh("asked-when-on");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "h1");
        let prs = found(&gh, 12, &ui(), false);
        let k = "o/app#12";
        let on = Arc::new(AtomicBool::new(false));
        let o = on.clone();
        prs.asks_when(Box::new(move || o.load(Ordering::SeqCst)));
        prs.on_unreported(Box::new(|_, _| true));
        agreed(&prs, k, 0);
        assert!(!prs.ask_validation(k) && !prs.get(k).unwrap().asked_validation);
        on.store(true, Ordering::SeqCst);
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert!(done.is_empty() && merges(&gh) == 0 && prs.get(k).unwrap().validation_wait_ms > 0, "asked now, and waited for");
    }

    /// The card switches it on, so its yes is the user's as `tower automerge on` is; its no is anyone's.
    #[test]
    fn a_yes_on_the_card_takes_the_users_word() {
        let d = cards("card-whose-yes");
        let dir = fake_gh("card-whose-yes-config").parent().unwrap().to_path_buf();
        let id = say_wider(&d, &dir.join("none.toml"), &dir.join("said"), true).unwrap();
        let card = d.get(&id);
        let may = |body: Value, who: Caller| super::super::may_answer(card.as_ref(), &body, || who);
        for who in [Caller::Session("t7".into()), Caller::Note("tower-shop".into()), Caller::Unknown] {
            assert!(may(json!({ "choice": 0 }), who.clone()).unwrap_err().contains("only the user"), "{who:?}");
            assert!(may(json!({ "other": "turn it on" }), who.clone()).is_err(), "{who:?}");
            assert!(may(json!({ "choice": 1 }), who.clone()).is_ok(), "{who:?}: off");
        }
        for who in [Caller::User, Caller::Brain("tower".into())] {
            assert!(may(json!({ "choice": 0 }), who).is_ok());
        }
        assert_eq!(super::super::presser(Some(crate::peers::PRESSED)), Caller::User, "pressed in a window");
        assert!(include_str!("mod.rs").contains("return match may_answer(self.decisions.get(&target).as_ref(), &answers, || presser(from.as_deref())) {"), "asked before it is answered");
        // Said in Settings or by command: the card is over.
        d.offer_auto_merge(None);
        assert!(d.get(&id).unwrap().closed_ms.is_some());
    }

    /// The first look after a start, before anybody can be asked (`on_unreported` comes later in `run`).
    #[test]
    fn r47b_the_first_look_doesnt_merge_what_nobody_could_be_asked_about() {
        let gh = fake_gh("r47b-first-look");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "h1");
        let file = gh.with_file_name("prs.json");
        let score = |prs: &Prs| {
            let gh2 = gh.clone();
            prs.on_score(Box::new(move |pr| {
                let m = crate::prs::fetch_merging(&gh2, &pr.repo, pr.number).unwrap();
                prscore::Scored { score: Some(prscore::combine(None, &prscore::real_score(&pr.title, &m.paths()), &m.head)), validation: None, impact: Some(crate::impact::Impact { sha: m.head, base: m.base, ..Default::default() }) }
            }));
        };
        let before = Prs::at(file.clone(), gh.clone());
        score(&before);
        before.found(&[("o/app".into(), 12)], "t7", "web", Some("shop"), true);
        agreed(&before, "o/app#12", 0);
        // The tower starts again.
        let prs = Prs::at(file, gh.clone());
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((done, merges(&gh)), (vec![], 0), "asked: {}", prs.get("o/app#12").unwrap().asked_validation);
    }

    /// How far the merger goes by these settings and this kept word, as the daemon reads them.
    fn by_settings(prs: &Prs, dir: &std::path::Path) -> AutoMerger {
        let (config, said) = (dir.join("config.toml"), dir.join("said"));
        AutoMerger::new(prs.clone(), move || crate::config::Config::from_text(&std::fs::read_to_string(&config).unwrap_or_default()).unwrap().prs.reach(nobody_to_ask(&said)))
    }

    /// The card on what it covers now is still open: nothing is merged, nor
    /// once it was dismissed (that is no answer), until they say so.
    #[test]
    fn r47b_nothing_wider_is_merged_before_the_user_answered_the_card() {
        let d = cards("r47b-card-open");
        let (gh, prs, k) = ready("r47b-card-open-pr", 12, &["src/Cart.tsx"]);
        let dir = gh.parent().unwrap();
        let m = by_settings(&prs, dir);
        // Before the card is raised, and while it is open.
        assert!(m.tick().is_empty());
        let id = say_wider(&d, &dir.join("config.toml"), &dir.join("said"), true).unwrap();
        m.tick();
        assert_eq!((merges(&gh), d.get(&id).unwrap().state), (0, crate::decisions::State::Open));
        // The PR is theirs meanwhile, and says why.
        let shown = prscore::for_the_user(&prs.list(), m.on());
        assert!(shown[0].waiting && prscore::auto_line(&shown[0], m.on()).unwrap().contains("haven't said yet"), "{:?}", prscore::auto_line(&shown[0], m.on()));
        d.dismiss(&id).unwrap();
        assert!(m.tick().is_empty(), "dismissed isn't yes");
        crate::config::set_auto_merge(&dir.join("config.toml"), true).unwrap();
        assert_eq!(m.tick(), [k]);
    }

    /// They had low-risk PRs merged before: those go on, and nothing wider.
    #[test]
    fn until_the_card_is_answered_only_what_was_merged_before_is() {
        let run = |tag: &str, config: &str, known: bool, change: &dyn Fn(&Prs, &str)| {
            let (gh, prs, _) = unplanned(tag, 12, "dev", &["src/Cart.tsx"]);
            let (dir, k) = (gh.parent().unwrap().to_path_buf(), "o/app#12");
            answered(&prs, k);
            agreed(&prs, k, 0);
            change(&prs, k);
            prs.reported_ago(k, 60_000);
            std::fs::write(dir.join("config.toml"), config).unwrap();
            say_wider(&cards(&format!("{tag}-cards")), &dir.join("config.toml"), &dir.join("said"), known);
            by_settings(&prs, &dir).tick().len()
        };
        let low = "[prs]\nauto_merge_low_risk = true\n";
        let nothing: &dyn Fn(&Prs, &str) = &|_, _| {};
        assert_eq!(run("asked-low", low, true, nothing), 1);
        assert_eq!(run("asked-default", "", true, nothing), 0, "every merge was theirs");
        assert_eq!(run("asked-fresh", &toml::to_string_pretty(&crate::config::Config::default()).unwrap(), false, nothing), 1, "a fresh install's file says on, and nobody is asked");
        assert_eq!(run("asked-empty", "", false, nothing), 0, "a file that says nothing is no yes");
        assert_eq!(run("asked-set", "[prs]\nauto_merge = true\n", true, nothing), 1);
        // What the wider rule added: a round of review, a cleared flag, a check left for dev, silence.
        let rounds: &dyn Fn(&Prs, &str) = &|prs, k| agreed(prs, k, 1);
        let on_dev: &dyn Fn(&Prs, &str) = &|prs, k| drop(prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t7").unwrap());
        for (tag, change) in [("rounds", rounds), ("on-dev", on_dev)] {
            assert_eq!(run(&format!("asked-{tag}"), low, true, change), 0, "{tag}");
            assert_eq!(run(&format!("said-{tag}"), "[prs]\nauto_merge = true\n", true, change), 1, "{tag}");
        }
    }

    // ---- r47c: third look at #47 ----

    /// The file with the user's "wait with dev deploys" can't be read for once.
    #[test]
    fn r47c_a_wait_that_cant_be_read_isnt_over() {
        let dir = std::env::temp_dir().join(format!("tower-r47c-holds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deploys.json");
        let (_, prs, k) = ready("r47c-holds", 12, &["src/Cart.tsx"]);
        let mut h = crate::deploys::Holds::default();
        h.wait(crate::deploys::Hold { space: "shop".into(), repos: vec!["o/app".into()], words: "not before the demo".into(), ..Default::default() }, 1);
        h.save(&path).unwrap();
        let p = path.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_deploy_holds(move |pr| crate::deploys::Holds::load(&p).over(pr.space.as_deref(), std::slice::from_ref(&pr.repo), crate::history::now_ms()).map(|h| h.why()));
        assert!(m.tick().is_empty() && prs.get(&k).unwrap().held.is_some(), "read: it waits");
        std::fs::write(&path, "{ \"holds\": [ {").unwrap();
        assert!(m.tick().is_empty(), "merged, though the user said to wait");
    }

    /// One that waits only because that file can't be read says so, and goes in once it reads again.
    #[test]
    fn a_pr_waits_while_the_file_of_waits_cant_be_read() {
        let (_, prs, k) = ready("holds-unread", 12, &["src/Cart.tsx"]);
        let path = std::env::temp_dir().join(format!("tower-holds-unread-{}.json", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let p = path.clone();
        let m = AutoMerger::new(prs.clone(), || true).with_deploy_holds(move |pr| crate::deploys::Holds::load(&p).over(pr.space.as_deref(), std::slice::from_ref(&pr.repo), crate::history::now_ms()).map(|h| h.why()));
        assert!(m.tick().is_empty());
        let why = prscore::auto_path(&prs.get(&k).unwrap(), true);
        assert!(matches!(&why, Path::Yours(w) if w.contains("can't be read") && !w.contains("you put it on hold")), "{why:?}");
        crate::deploys::Holds::default().save(&path).unwrap();
        assert_eq!(m.tick(), [k]);
        std::fs::remove_file(&path).unwrap();
    }

    /// GitHub gives no diff of a PR over its limits, at every try: it is the
    /// user's with that reason, nothing is asked again at that commit, and a
    /// smaller one pushed later is the tower's again. Any other failure is tried again.
    #[test]
    fn a_pr_too_large_for_a_diff_is_the_users_until_it_is_smaller() {
        let (gh, prs, k) = ready("diff-406", 12, &["src/Cart.tsx"]);
        let asked = || calls(&gh).matches("/commits/made-12").count();
        let m = AutoMerger::new(prs.clone(), || true);
        let before = asked();
        refuses(&gh, Some(TOO_LARGE));
        github_says(&gh, |v| v["headRefOid"] = json!("h2"));
        prs.poll(&k);
        agreed(&prs, &k, 0);
        assert!((0..3).all(|_| m.tick().is_empty()));
        assert_eq!(asked(), before + 1, "it stays so at that commit");
        let pr = prs.get(&k).unwrap();
        for said in [format!("{:?}", prscore::auto_path(&pr, true)), crate::prs::gate(&pr).warnings.join("\n")] {
            assert!(said.contains("GitHub gives no diff of a change that large"), "{said}");
        }
        assert!(pr.impact.as_ref().unwrap().line().starts_with("Not searched for who depends on it"));
        assert_eq!(prscore::for_the_user(std::slice::from_ref(&pr), true).iter().filter(|p| p.waiting).count(), 1);
        assert!(prs.rule_as_told(&k, "unlisted clear I read all of it in the checkout", "t9").is_err());
        // Found at that size: the same, from the start.
        assert!(crate::impact::of_pr("o/app", &crate::prs::fetch_merging(&gh, "o/app", 12).unwrap(), &[]).too_large);
        // GitHub is only down: what it said of the commit before stands, and it is asked again a minute later.
        refuses(&gh, Some("gh: Bad Gateway (HTTP 502)"));
        github_says(&gh, |v| v["headRefOid"] = json!("h3"));
        prs.poll(&k);
        agreed(&prs, &k, 0);
        let before = asked();
        assert!((0..3).all(|_| m.tick().is_empty()) && asked() > before);
        refuses(&gh, None);
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k]);
    }

    /// PR 12 changes these files at the same commit, now that its base went on to another one.
    fn base_moves(gh: &std::path::Path, files: &[&str], tip: &str) {
        serve(gh, 12, "dev", files, "h1");
        std::fs::write(gh.with_file_name("tip"), tip).unwrap();
    }

    /// One line of a file of PR 12, as the merge would add it.
    fn adds(gh: &std::path::Path, file: &str, line: &str) {
        std::fs::write(gh.with_file_name("diff-12.patch"), format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1 +1,2 @@\n one\n+{line}\n")).unwrap();
    }

    /// Its reviewer was asked about one file and is still reading. The base goes on meanwhile, and the
    /// same commit changes another file of that kind, or that one otherwise: its word is about what it
    /// was told of, so it is refused once, with the file's name, and counts when it is said again.
    #[test]
    fn r47f_a_word_given_after_the_base_moved_is_about_the_files_it_was_asked_about() {
        const TOOL: &str = "scripts/harness/auth/store.ts";
        const REAL: &str = "src/auth/session.ts";
        const CLEAR: &str = "auth clear Only the test harness keeps its token there.";
        for how in ["another", "otherwise", "unlooked", "same", "real", "somebody else"] {
            let (gh, prs, k) = ready(&format!("r47f-told-{}", how.replace(' ', "-")), 12, &[TOOL]);
            adds(&gh, TOOL, "const token = read();");
            read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap();
            let was = prs.get(&k).unwrap();
            assert!(into_dev::rule_lines(&was, "tower").contains(TOOL));
            prs.reviewer_told(&was, "t9");
            match how {
                "otherwise" => adds(&gh, TOOL, "const token = await signIn();"),
                "same" | "somebody else" => {}
                _ => {
                    let f = gh.with_file_name("diff-12.patch");
                    let was = std::fs::read_to_string(&f).unwrap();
                    adds(&gh, REAL, "export const ttl = 60;");
                    std::fs::write(&f, was + &std::fs::read_to_string(&f).unwrap()).unwrap();
                }
            }
            base_moves(&gh, if matches!(how, "another" | "unlooked" | "real") { &[TOOL, REAL] } else { &[TOOL] }, "base1");
            if how != "unlooked" {
                assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty(), "{how}");
            }
            let by = if how == "somebody else" { "t10" } else { "t9" };
            let said = prs.rule(&k, if how == "real" { "auth real It changes who may sign in." } else { CLEAR }, by);
            match how {
                "same" => assert_eq!((said.map(drop).map_err(|e| e.to_string()), AutoMerger::new(prs.clone(), || true).tick()), (Ok(()), vec![k])),
                "real" => assert!(said.is_ok(), "the user's, whatever else it changes"),
                // The tower knows of no other file yet: it does at the look before the merge.
                "unlooked" => assert!(said.is_ok() && AutoMerger::new(prs.clone(), || true).tick().is_empty()),
                _ => {
                    let e = said.unwrap_err().to_string();
                    assert!(e.starts_with("not kept yet") && e.contains(if how == "another" { REAL } else { TOOL }), "{how}: {e}");
                    assert_eq!(e.contains(TOOL), how != "another", "{how}: only what it wasn't told of: {e}");
                    assert!(prs.get(&k).unwrap().rulings.is_empty() && AutoMerger::new(prs.clone(), || true).tick().is_empty(), "{how}");
                    // It looked at that as well.
                    prs.rule(&k, CLEAR, by).unwrap();
                    assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k], "{how}");
                }
            }
        }
    }

    /// Its reviewer cleared a flag for the files that gave it then. The base went on, and the same
    /// commit changes something else of that kind now: nobody looked at that, so it isn't merged
    /// on the word about the others, and the card names the file. Less than before asks nobody.
    #[test]
    fn r47e_a_cleared_flag_is_clear_only_for_what_its_reviewer_saw() {
        const TOOL: &str = "scripts/harness/auth/store.ts";
        const OTHER: &str = "scripts/harness/auth/clock.ts";
        const REAL: &str = "src/auth/session.ts";
        let cases: [(&str, &[&str], &[&str], Option<&str>); 6] = [
            ("another", &[TOOL], &[TOOL, REAL], Some(REAL)),
            ("before-it", &[TOOL], &["app/auth/a.ts", TOOL], Some("app/auth/a.ts")),
            ("instead", &[TOOL], &[REAL], Some(REAL)),
            ("same", &[TOOL], &[TOOL, "src/Cart.tsx"], None),
            ("fewer", &[TOOL, OTHER], &[OTHER], None),
            ("none", &[TOOL], &["src/Cart.tsx"], None),
        ];
        for (how, was, now, new) in cases {
            let (gh, prs, k) = ready(&format!("r47e-{how}"), 12, was);
            prs.rule_as_told(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
            assert_eq!(auto_path(&prs.get(&k).unwrap(), true), Path::Ready, "{how}");
            base_moves(&gh, now, "base1");
            let done = AutoMerger::new(prs.clone(), || true).tick();
            let pr = prs.get(&k).unwrap();
            let Some(new) = new else {
                assert_eq!(done, [k], "{how}: nothing its reviewer didn't see");
                continue;
            };
            let why = format!("{:?}", auto_path(&pr, true));
            assert!(done.is_empty() && why.contains(new) && !why.contains(TOOL), "{how}: {done:?} {why}");
            assert!(prscore::for_the_user(std::slice::from_ref(&pr), true)[0].waiting, "{how}: in the user's queue");
            // Looked at too: it is merged.
            let asked = into_dev::rule_lines(&pr, "tower");
            assert!(asked.contains(new) && asked.contains("tower review flag o/app#12 auth real|clear"), "{how}: {asked}");
            prs.rule_as_told(&k, "auth clear It only renames a type there.", "t9").unwrap();
            assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k], "{how}");
        }
    }

    /// Its reviewer found it real: that stands at this commit, whatever joins it, and is said as theirs.
    #[test]
    fn r47e_what_its_reviewer_found_real_stays_so_when_another_file_joins() {
        const REAL: &str = "src/auth/session.ts";
        let (gh, prs, k) = ready("r47e-real", 12, &[REAL]);
        prs.rule_as_told(&k, "auth real It changes how a session is kept.", "t9").unwrap();
        base_moves(&gh, &[REAL, "src/auth/clock.ts"], "base1");
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        let pr = prs.get(&k).unwrap();
        assert!(into_dev::to_rule(&pr).is_empty(), "its reviewer is asked again: {:?}", into_dev::to_rule(&pr));
        let why = format!("{:?}", auto_path(&pr, true));
        assert!(why.contains("confirmed by its reviewer: It changes how a session is kept."), "{why}");
    }

    /// The same file, but merging the same commit changes something else in it now.
    #[test]
    fn r47e_a_file_that_changed_since_it_was_cleared_needs_a_new_look() {
        const TOOL: &str = "scripts/harness/auth/store.ts";
        let (gh, prs, k) = ready("r47e-changed", 12, &["src/Cart.tsx"]);
        adds(&gh, TOOL, "const token = 'made up'");
        base_moves(&gh, &[TOOL], "base1");
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        prs.rule_as_told(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
        adds(&gh, TOOL, "const token = await signIn(user)");
        base_moves(&gh, &[TOOL], "base2");
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        let why = format!("{:?}", auto_path(&prs.get(&k).unwrap(), true));
        assert!(why.contains(TOOL) && why.contains("changed since its reviewer looked"), "{why}");
        // As it was when it was cleared: nothing to look at again.
        adds(&gh, TOOL, "const token = 'made up'");
        base_moves(&gh, &[TOOL], "base3");
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k]);
    }

    /// A word given before the tower kept which files it was about: nobody knows what it clears, so it clears nothing.
    #[test]
    fn r47e_a_word_kept_without_its_files_clears_none() {
        const TOOL: &str = "scripts/harness/auth/store.ts";
        let (gh, prs, k) = ready("r47e-older", 12, &[TOOL]);
        prs.rule_as_told(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
        let store = gh.with_file_name("prs.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let pr = v["prs"].as_array_mut().unwrap().iter_mut().find(|p| p["number"] == 12).unwrap();
        assert!(pr["rulings"][0].as_object_mut().unwrap().remove("files").is_some(), "{pr}");
        std::fs::write(&store, v.to_string()).unwrap();
        let prs = Prs::at(store, gh);
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        let why = format!("{:?}", auto_path(&prs.get(&k).unwrap(), true));
        assert!(why.contains(TOOL), "{why}");
        prs.rule_as_told(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k], "said again, with its files");
    }

    /// GitHub's test merge isn't made again at once when the base moves, so the same change is read
    /// one way now and the other way a moment later: a file keeps its mark, or its reviewer would be asked for nothing.
    #[test]
    fn r47e_a_file_has_the_same_mark_whichever_way_the_pr_is_read() {
        let s = Stacked::new("r47e-ways");
        let marks = || prscore::as_read(prscore::Score::default(), &crate::prs::fetch_merging(&s.gh, "o/shop-api", 19).unwrap()).files;
        s.answers(Some("main"), "MERGEABLE");
        serve_api(&s.gh, 19, &["src/banner.ts"], &s.git(&["rev-parse", "upper"]));
        let by_merge = marks();
        assert!(by_merge["auth"].contains_key("src/auth/session.ts"), "{by_merge:?}");
        s.answers(None, "MERGEABLE");
        assert_eq!(marks(), by_merge, "compared with its base");
        // Its base goes on in another file: read both ways again.
        s.put(&[("src/price.ts", "export function price(item: Item) {\n  return 2;\n}\n")]);
        for test_merge in [Some("main"), None] {
            s.answers(test_merge, "MERGEABLE");
            assert_eq!(marks(), by_merge, "{test_merge:?}");
        }
        // Read anew, it has the files of that reading only.
        let one = |path: &str| crate::prs::Merging { files: vec![crate::impact::FileDiff { path: path.into(), ..Default::default() }], ..Default::default() };
        let again = prscore::as_read(prscore::as_read(prscore::Score::default(), &one("src/auth/a.ts")), &one("src/auth/b.ts"));
        assert_eq!(again.files["auth"].keys().collect::<Vec<_>>(), ["src/auth/b.ts"]);
    }

    /// Nobody reads that many files well: over 300 is the user's, though GitHub gives the whole diff.
    /// Docs, lock files and built ones don't count, no reviewer clears it, and a smaller commit ends it.
    #[test]
    fn r47e_over_300_files_is_the_users_whatever_github_gives() {
        let code: Vec<String> = (0..301).map(|i| format!("src/labels/l{i}.ts")).collect();
        let built: Vec<String> = (0..60).map(|i| format!("dist/l{i}.js")).chain(["yarn.lock", "docs/labels.md"].map(String::from)).collect();
        let files = |n: usize| code[..n].iter().chain(&built).map(String::as_str).collect::<Vec<_>>();
        let (gh, prs, k) = ready("r47e-large", 12, &files(301));
        assert!(AutoMerger::new(prs.clone(), || true).tick().is_empty());
        let pr = prs.get(&k).unwrap();
        assert!(!pr.impact.as_ref().unwrap().too_large, "GitHub gave its diff");
        for said in [format!("{:?}", auto_path(&pr, true)), crate::prs::gate(&pr).warnings.join("\n")] {
            assert!(said.contains("it changes 301 files") && said.contains("over 300"), "{said}");
        }
        assert!(prscore::for_the_user(std::slice::from_ref(&pr), true)[0].waiting);
        assert!(into_dev::to_rule(&pr).is_empty(), "nothing its reviewer could rule on");
        let kind = pr.score.unwrap().flags[0].clone();
        let e = prs.rule_as_told(&k, &format!("{kind} clear I read all of them in the checkout"), "t9").unwrap_err().to_string();
        assert!(e.contains("301 files") && e.contains("that merge is the user's"), "{e}");
        serve(&gh, 12, "dev", &files(300), "h2");
        prs.poll(&k);
        agreed(&prs, &k, 0);
        assert_eq!(AutoMerger::new(prs.clone(), || true).tick(), [k]);
    }

    /// The user had switched it off; the settings are empty or gone for a moment (written just then).
    #[test]
    fn r47c_an_empty_settings_file_switches_nothing_on() {
        for (how, text) in [("off", "[prs]\nauto_merge = false\n"), ("empty", ""), ("old off", "[prs]\nauto_merge_low_risk = false\n")] {
            assert_ne!(crate::config::Config::from_text(text).unwrap().prs.reach(true), Reach::On, "{how}");
        }
    }

    /// A push after which GitHub refuses the diff for good (over 300 files).
    #[test]
    fn r47c_a_pr_whose_diff_github_refuses_reaches_the_user() {
        for (how, breaks) in [("the diff is read", false), ("the diff is refused", true)] {
            let (gh, prs, k) = ready("r47c-diff", 12, &["src/Cart.tsx"]);
            if breaks {
                refuses(&gh, Some("the diff exceeded the maximum number of files (300)"));
            }
            github_says(&gh, |v| v["headRefOid"] = json!("h2"));
            prs.poll(&k);
            // Its reviewer agrees to the new commit.
            agreed(&prs, &k, 0);
            let m = AutoMerger::new(prs.clone(), || true);
            let mut merged = vec![];
            for _ in 0..5 {
                merged.extend(m.tick());
            }
            let p = prs.get(&k).unwrap();
            let shown = prscore::for_the_user(std::slice::from_ref(&p), true)[0].waiting;
            assert!(!merged.is_empty() || shown, "{how}: neither merged nor the user's: {:?}", prscore::auto_path(&p, true));
        }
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
                json!({ "oid": m, "parents": { "nodes": parents } })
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
        let old = json!({ "data": { "repository": { "pullRequest": { "state": "OPEN", "mergeable": "MERGEABLE", "headRefOid": "s1", "baseRef": { "target": { "oid": "base0" } }, "potentialMergeCommit": { "oid": "made-73", "parents": { "nodes": [{ "oid": "base0" }, { "oid": "s1" }] } } } } } });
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
}
