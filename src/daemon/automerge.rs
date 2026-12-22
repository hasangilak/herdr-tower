//! The tower's own merges into dev (`crate::prscore::auto_path`), behind
//! `[prs] auto_merge` (off until the user says so: `tower automerge on`,
//! its card, Settings), and what is followed on dev after them.
//!
//! Every look (the PR thread's, every ten seconds):
//!
//! - A PR whose score was read at another commit (a push since) is read
//!   again on its own files at its head (`gh pr view --json files`): what it
//!   shows now is added to its score, so the card says it and nothing is
//!   merged on an old reading.
//! - A PR that is `Ready` (into dev, its reviewer agreed at its head, CI
//!   passes, clean, and nothing on the user's list holds it) is read
//!   once more right before the merge (one no plan predicted: once its
//!   session has reported nothing more for `REPORTING_MS`): its files, and then the PR as GitHub
//!   has it at that moment (`last_look`). Still `Ready`, into the branch it was reviewed for and with
//!   every check finished and passed, it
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
//!   new commit. So is one GitHub can't answer for (its diff, how it stands)
//!   half an hour long, while it answers for others (`waits_for_github`).

use std::sync::Arc;

use crate::into_dev::{self, OnDev, Step};
use crate::prs::{Pr, Prs, Refusal};
use crate::prscore::{self, Auto, Path, Reach};

/// Why the tower merged one, as its card and its session are told: what it
/// is merged on, what its reviewer cleared, and what it owes on dev.
pub fn merged_why(pr: &Pr) -> String {
    let mut s = String::from("its reviewer agreed, its CI passes and nothing of it is yours to decide");
    for (said, why) in crate::into_dev::cleared(pr) {
        s += &format!("; {said}: {}", crate::agenda::clip(&why, 160));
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
    /// The user is asked about a dev that stays broken since that PR (title, detail): the decision's id.
    pub raise_dev: Arc<dyn Fn(&Pr, &str, &str) -> Option<String> + Send + Sync>,
    /// What the user answered to that decision, once they did.
    pub answer: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// Whether that decision closed without an answer.
    pub let_go: Arc<dyn Fn(&str) -> bool + Send + Sync>,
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
    crate::decisions::Raise { space: pr.space.clone(), who, why: BROKEN_WHY.into(), text: title.into(), detail: detail.into(), options }
}

/// The answers of that card about PR `n` (`dev_raise`). Only the whole one
/// is it: "Merge on Monday, first …" are the user's own words.
pub fn revert_it(n: &str) -> String {
    format!("Revert PR #{n}")
}
pub fn keep_it(n: &str) -> String {
    format!("Repair it, keep PR #{n}")
}
pub fn merge_on(n: &str) -> String {
    format!("Merge on, #{n} is fine")
}
/// Its `why`, which the Mac and the phone show as it is: not `BROKEN_WHY`,
/// whose card is about one PR's checks.
pub const BROKEN_DEV_WHY: &str = "Dev is broken since the tower merged this PR";

/// The user's decision about a dev that is still broken after the tower's
/// merge of `pr`. It is sent to nobody: the daemon does what they answer
/// (`DevWatch::users_answer`), whoever is still there.
pub fn dev_raise(pr: &Pr, title: &str, detail: &str) -> crate::decisions::Raise {
    let n = pr.number.to_string();
    let opt = |label: String, why: &str, pick: bool| crate::decisions::Opt { label, why: why.into(), pick, ..Default::default() };
    let options = vec![
        opt(revert_it(&n), "dev works again; the change comes back in a new PR", true),
        opt(keep_it(&n), "nothing else goes into that dev until the repair is in", false),
        opt(merge_on(&n), "what fails there doesn't matter", false),
    ];
    crate::decisions::Raise { space: pr.space.clone(), who: None, why: BROKEN_DEV_WHY.into(), text: title.into(), detail: detail.into(), options }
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
    if let Err(e) = std::fs::write(said, format!("{kept}: what auto-merge covers since December 2026\n")) {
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
    /// Whether the devs it merged into still work.
    dev: Option<super::dev_watch::DevWatch>,
    /// Where a PR's dependents are looked for (`crate::impact::roots`).
    roots: Arc<dyn Fn() -> Vec<std::path::PathBuf> + Send + Sync>,
    /// The PRs GitHub couldn't answer for at the last look, by key.
    unsaid: Arc<std::sync::Mutex<std::collections::HashMap<String, Unsaid>>>,
    /// What GitHub last said to each question about each open PR (`Asked`).
    asked: Arc<std::sync::Mutex<std::collections::HashMap<(Part, String), Asked>>>,
    /// When another PR was last asked about, to tell whose trouble it is (`ask_another`).
    probed: Arc<std::sync::Mutex<std::collections::HashMap<Part, u64>>>,
}

/// What is asked of GitHub about a PR. Each part of it can be down alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    /// How it stands (`Prs::poll`).
    Look,
    /// Whether it merges cleanly, in that same answer.
    Merges,
    /// Its files and its diff (`read_again`).
    Files,
}

struct Asked {
    /// Which look it was (`Pr::checked_ms`), and when it was seen here.
    look: u64,
    at_ms: u64,
    ok: bool,
}

/// GitHub's own trouble by its words, whatever PR was asked about.
fn github_down(what: &str) -> bool {
    let what = what.to_lowercase();
    ["http 5", "http 429", "rate limit", "timeout", "timed out", "connecting", "connection", "no such host", "eof", "tls", "something went wrong"].iter().any(|w| what.contains(w))
}

/// How long GitHub has failed for one PR.
struct Unsaid {
    waited: super::Waited,
    /// The same, with no other PR to tell whose trouble it is too.
    open: super::Waited,
    /// How often GitHub had answered (`prs::answers`), and when that last grew.
    answers: u64,
    answered_ms: u64,
}

/// A PR GitHub can't answer for this long is the user's.
const UNSAID_MS: u64 = 30 * 60_000;

/// The same when it can't be told whose trouble it is: GitHub answers
/// something, and the same about no other PR either.
const UNTOLD_MS: u64 = 2 * 60 * 60_000;

/// How `Auto::why` says that only GitHub's silence made a PR the user's.
const TRYING: &str = "of trying, and ";

/// The PRs are looked at every ten seconds, and a look at GitHub may take as long again.
const LOOK_MS: u64 = 20_000;

/// GitHub answered something within this: it isn't silent for everything.
const ANSWERING_MS: u64 = 5 * 60_000;

impl AutoMerger {
    pub fn new<R: Into<Reach>>(prs: Prs, on: impl Fn() -> R + Send + Sync + 'static) -> AutoMerger {
        AutoMerger { prs, on: Arc::new(move || on().into()), roots: Arc::new(Vec::new), deploys_wait: Arc::new(|_| None), after: None, dev: None, unsaid: Arc::default(), asked: Arc::default(), probed: Arc::default() }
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

    /// Who looks at the devs it merged into.
    /// (All of it waits for the user's answer to the card about the wider merging: `Reach::On`.)
    pub fn with_dev_watch(mut self, d: super::dev_watch::DevWatch) -> AutoMerger {
        let on = self.on.clone();
        let d = d.with_on(move || on() == Reach::On);
        self.dev = Some(d);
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
        self.tick_at(crate::history::now_ms())
    }

    fn tick_at(&self, now: u64) -> Vec<String> {
        let on = self.on();
        let mut merged = vec![];
        if let Some(d) = &self.dev {
            d.tick(now);
        }
        let all = self.prs.list();
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).retain(|(_, k), _| all.iter().any(|p| p.key() == *k));
        let open: Vec<Pr> = all.into_iter().filter(Pr::open).collect();
        for p in &open {
            self.heard(Part::Look, &p.key(), p.checked_ms, p.error.as_ref().is_none_or(|e| crate::impact::refused(e)), now);
            if p.error.is_none() {
                self.heard(Part::Merges, &p.key(), p.checked_ms, p.mergeable != "unknown", now);
            }
        }
        // The others as this look found them: taken again after each merge.
        let mut all = self.prs.list();
        for pr in open {
            let k = pr.key();
            // Read at an older commit, or by older rules than the search's now.
            let stale = pr.score.as_ref().is_some_and(|s| s.sha != pr.head_sha) || pr.impact.as_ref().is_some_and(|i| i.sha != pr.head_sha || i.rules < crate::impact::RULES);
            let mut unsaid = pr.error.as_ref().map(|e| (Part::Look, format!("how it stands couldn't be read: {e}")));
            if pr.mergeable == "unknown" {
                unsaid.get_or_insert((Part::Merges, "whether it merges cleanly isn't known".into()));
            }
            // One the tower gave up on at this commit is read again about every five minutes only, for its card.
            let gave_up = pr.auto.as_ref().filter(|a| a.state == "failed" && a.sha == pr.head_sha).map(|a| now.saturating_sub(a.at_ms));
            // (One only GitHub's silence made the user's too, read or not: it may answer by now.)
            let silence = gave_up.is_some() && pr.auto.as_ref().is_some_and(|a| a.why.contains(TRYING));
            if (stale || silence) && !pr.head_sha.is_empty() && gave_up.is_none_or(|ms| ms % (5 * 60_000) < LOOK_MS) {
                unsaid = self.rescore(&pr, now).err().map(|e| (Part::Files, e)).or(unsaid);
                if silence && unsaid.is_none() && self.answers_before_a_merge(&pr, now).is_ok() {
                    eprintln!("[automerge] {k}: GitHub answers for it again: the tower's");
                    self.prs.set_auto(&k, None);
                }
            }
            if self.prs.get(&k).is_some_and(|p| p.waiting && matches!(auto_path(&p, on), Path::Waits(_))) {
                self.prs.ask_validation(&k);
            }
            self.prs.validation_waited(&k, now);
            self.prs.checks_waited(&k, now);
            self.hold_with_deploys(&k);
            self.stand_with(&k, on, &all);
            let Some(pr) = self.prs.get(&k) else { continue };
            let path = auto_path(&pr, on);
            // It would be the tower's, and nobody else is on it: only GitHub is waited for.
            let ours = matches!(path, Path::Ready | Path::Waits(_)) && pr.waiting && !pr.under_review();
            if path != Path::Ready || reporting(&pr, now) {
                self.waits_for_github(&pr, unsaid.filter(|_| ours), now);
                continue;
            }
            // The user's "Merge all N" has it: that chain merges it, not this.
            if super::merges::get().is_some_and(|m| m.holds(&k)) {
                continue;
            }
            match self.merge(&pr, now) {
                Ok(()) => {
                    merged.push(k);
                    all = self.prs.list();
                }
                Err(why) => {
                    eprintln!("[automerge] {k}: not merged: {why}");
                    let part = if self.prs.get(&k).is_some_and(|p| p.error.is_some()) { Part::Look } else { Part::Files };
                    self.waits_for_github(&pr, Some((part, why)).filter(|_| ours), now);
                }
            }
        }
        self.follow(now);
        merged
    }

    /// What GitHub couldn't say of `pr` at this look (None: it said all).
    /// Half an hour of that and the PR is the user's, with why. Only the time
    /// GitHub answers for something else counts: with it down, or the Mac
    /// offline, there is nothing to decide. Nor with that part of it down:
    /// the trouble has to be this PR's own (`its_own`). When no other PR
    /// shows which of the two it is, it is the user's after two hours: two
    /// in trouble would else wait for each other for ever.
    fn waits_for_github(&self, pr: &Pr, what: Option<(Part, String)>, now: u64) {
        let k = pr.key();
        let Some((part, what)) = what else {
            self.unsaid.lock().unwrap_or_else(|e| e.into_inner()).remove(&k);
            return;
        };
        if !crate::impact::refused(&what) {
            self.ask_another(part, pr, now);
        }
        let mut all = self.unsaid.lock().unwrap_or_else(|e| e.into_inner());
        let answers = crate::prs::answers(self.prs.gh());
        let u = all.entry(k.clone()).or_insert_with(|| Unsaid { waited: super::Waited::from(now), open: super::Waited::from(now), answers, answered_ms: now });
        if answers != u.answers {
            (u.answers, u.answered_ms) = (answers, now);
        }
        if now.saturating_sub(u.answered_ms) > ANSWERING_MS {
            u.waited.skip(now);
            u.open.skip(now);
            return;
        }
        let own = self.its_own(part, &k, &what, now);
        if !own {
            u.waited.skip(now);
        }
        let why = match u.open.look(now) {
            _ if own && u.waited.look(now) >= UNSAID_MS => format!("{} minutes {TRYING}{what}", UNSAID_MS / 60_000),
            ms if ms >= UNTOLD_MS => format!("{} hours {TRYING}{what} (nor for the other PRs it was asked about, so it may be GitHub)", UNTOLD_MS / 3_600_000),
            _ => return,
        };
        all.remove(&k);
        drop(all);
        eprintln!("[automerge] {k}: the user's now: {why}");
        self.prs.set_auto(&k, Some(Auto { state: "failed".into(), why, sha: pr.head_sha.clone(), at_ms: now }));
    }

    /// Asks GitHub the same about another PR, a merged one too, when it
    /// answered for none in the last five minutes: whether that part of it is
    /// down can't be told from `pr` alone. Once in five minutes: one that was
    /// fine when last asked, the latest first; else one never asked, then the
    /// one asked longest ago, so that one with trouble of its own doesn't
    /// decide it for good.
    fn ask_another(&self, part: Part, pr: &Pr, now: u64) {
        let k = pr.key();
        let lately = |at: u64| now.saturating_sub(at) <= ANSWERING_MS;
        let last: std::collections::HashMap<String, (u64, bool)> = {
            let asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
            asked.iter().filter(|((p, x), _)| *p == part && *x != k).map(|((_, x), a)| (x.clone(), (a.at_ms, a.ok))).collect()
        };
        // (One that fails as well is no answer: it may have trouble of its own, with `pr` as its proof.)
        let answered = last.values().any(|(at, ok)| *ok && lately(*at));
        let mut probed = self.probed.lock().unwrap_or_else(|e| e.into_inner());
        // (Whether one merges cleanly GitHub says of open ones only: those are looked at anyway.)
        if part == Part::Merges || answered || probed.get(&part).is_some_and(|at| lately(*at)) {
            return;
        }
        probed.insert(part, now);
        drop(probed);
        let all = self.prs.list();
        let Some(other) = all.iter().filter(|p| p.key() != k).min_by_key(|p| {
            let turn = match last.get(&p.key()) {
                Some((at, true)) => (0, u64::MAX - at),
                None => (1, 0),
                Some((at, false)) => (2, *at),
            };
            (turn, p.repo != pr.repo, std::cmp::Reverse(p.number))
        }) else { return };
        let gh = self.prs.gh();
        let said = match part {
            Part::Look | Part::Merges => crate::prs::fetch(gh, &other.repo, other.number).map(drop),
            Part::Files => crate::prs::read_files(gh, &other.repo, other.number).and_then(|_| crate::impact::fetch_diff(gh, &other.repo, other.number)).map(drop),
        };
        self.heard(part, &other.key(), now, said.as_ref().err().is_none_or(|e| crate::impact::refused(&format!("{e:#}"))), now);
    }

    /// GitHub was asked `part` about `k` at `look`, and answered (that its diff is too long, say) or didn't.
    fn heard(&self, part: Part, k: &str, look: u64, ok: bool, now: u64) {
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let a = asked.entry((part, k.to_string())).or_insert(Asked { look, at_ms: now, ok });
        if a.look != look {
            *a = Asked { look, at_ms: now, ok };
        }
    }

    /// GitHub not answering `part` about `k` is that PR's trouble: it said so,
    /// or it answers the same about another one. When it fails for the others
    /// too, that part of it is down; with no other to go by, its words decide.
    fn its_own(&self, part: Part, k: &str, what: &str, now: u64) -> bool {
        let asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let others: Vec<bool> = asked.iter().filter(|((p, x), a)| *p == part && x != k && now.saturating_sub(a.at_ms) <= ANSWERING_MS).map(|(_, a)| a.ok).collect();
        crate::impact::refused(what) || others.contains(&true) || others.is_empty() && !github_down(what)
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

    /// How `pr` stands on its own: leaving aside the PRs it goes in with.
    fn alone(pr: &Pr, on: Reach) -> Path {
        let with = into_dev::adapters(pr);
        auto_path(&Pr { behind: (!with.is_empty()).then(|| into_dev::Behind { with, ..Default::default() }), ..pr.clone() }, on)
    }

    /// The PRs that `k` goes into dev with, and whether that dev works, as
    /// of now: what `auto_path` reads of others.
    fn stand_with(&self, k: &str, on: Reach, all: &[Pr]) {
        let Some(pr) = self.prs.get(k).filter(|p| prscore::is_dev(&p.base)) else { return };
        let broken = self.dev.as_ref().map(|d| d.holds(&pr)).unwrap_or_default();
        let undoes = self.dev.as_ref().and_then(|d| d.stays(&pr)).unwrap_or_default();
        let left = self.dev.as_ref().map(|d| d.left(&pr, crate::history::now_ms())).unwrap_or_default();
        self.prs.set_behind(k, into_dev::group(&pr, all, &|p| Self::alone(p, on)), (&broken, &left), &undoes);
    }

    /// The first of PRs that go in together: each of the others as GitHub
    /// has it now, before any is merged. Err: one isn't ready after all.
    /// (That the setting is on is asked in the last look.)
    fn others_ready(&self, pr: &Pr, on: Reach) -> Result<(), String> {
        for k in into_dev::together(pr, &self.prs.list(), &|p| Self::alone(p, on)) {
            self.prs.poll(&k);
            let p = self.prs.get(&k).ok_or_else(|| format!("{k}, which it goes in with, went from the store"))?;
            if let Some(e) = &p.error {
                return Err(format!("GitHub couldn't say how {k}, which it goes in with, stands now: {e}"));
            }
            if let Path::Yours(why) | Path::Waits(why) = Self::alone(&p, on) {
                return Err(format!("{k}, which it goes in with, isn't ready: {why}"));
            }
        }
        Ok(())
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

    /// Its score with what its files at its head show now (GitHub asked).
    /// Err: what GitHub couldn't say.
    fn rescore(&self, pr: &Pr, now: u64) -> Result<(prscore::Score, String), String> {
        let read = read_again(&self.prs, pr, &(self.roots)());
        self.heard(Part::Files, &pr.key(), now, read.as_ref().err().is_none_or(|e| crate::impact::refused(e)), now);
        read
    }

    /// Whether GitHub answers what is only asked right before a merge. One
    /// that is the user's for its silence there isn't the tower's again just
    /// because its files can be read: its card would come and go.
    fn answers_before_a_merge(&self, pr: &Pr, now: u64) -> Result<(), String> {
        // (That it ships from there is an answer: the merge says so.)
        if let Err(Refusal::Changed(why)) = crate::prs::own_method(self.prs.gh(), &pr.repo, &pr.base) {
            return Err(why);
        }
        self.dev.as_ref().map_or(Ok(()), |d| d.before_merge(pr, now))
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
        if now.head_sha != sha {
            return Err(format!("a new commit ({}) since it was looked at", now.head_sha));
        }
        match auto_path(&now, self.on()) {
            Path::Ready => Ok(now),
            Path::Yours(why) | Path::Waits(why) => Err(why),
            Path::Off => Err("the setting is off".into()),
        }
    }

    /// Merges a ready PR: its files read once more at its head, a last look
    /// at the PR itself, then the merge, pinned to that commit.
    fn merge(&self, pr: &Pr, now: u64) -> Result<(), String> {
        let k = pr.key();
        let (score, sha) = self.rescore(pr, now)?;
        if sha != pr.head_sha {
            // A push since the last look: the next look sees it whole.
            return Err(format!("a new commit ({sha}) since it was looked at"));
        }
        // The dev it goes into, and the PRs it goes in with, as they are now.
        if let Some(d) = &self.dev {
            d.before_merge(pr, crate::history::now_ms())?;
        }
        let on = self.on();
        self.others_ready(pr, on)?;
        self.stand_with(&k, on, &self.prs.list());
        // What its files and GitHub show now, against what holds a merge.
        let pr = self.last_look(pr, &sha)?;
        let why = merged_why(&pr);
        eprintln!("[automerge] {k}: merging into {} ({}; {why})", pr.base, score.line);
        // Asked last, after GitHub: a break reported, a hold, the setting switched off meanwhile.
        let still = || {
            // (A wait with dev deploys is put on the PR here, not only at the next look.)
            self.hold_with_deploys(&k);
            // (And what the user answered about that dev, or a tower said of it.)
            if let Some(why) = self.dev.as_ref().and_then(|d| d.stays(&pr)) {
                return Err(why);
            }
            match self.prs.get(&k).map(|p| auto_path(&p, self.on())) {
                Some(Path::Ready) => Ok(()),
                Some(Path::Yours(why) | Path::Waits(why)) => Err(why),
                Some(Path::Off) => Err("the setting is off".into()),
                None => Err("it went from the store".into()),
            }
        };
        match crate::prs::merge_own(self.prs.gh(), &pr.repo, pr.number, &sha, &pr.base, pr.had.as_ref(), &still) {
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

/// A PR's score with what its files at its head show now (GitHub asked),
/// and who depends on what it changes, searched again under `roots`. Err:
/// what GitHub couldn't say. Any PR: an open one before a merge, or one
/// whose record older rules made, when it is asked for (`tower impact`).
///
/// GitHub and the search take seconds, and its reviewer may report
/// meanwhile: what was read goes onto the PR as it is then, in one go.
pub(crate) fn read_again(prs: &Prs, pr: &Pr, roots: &[std::path::PathBuf]) -> Result<(prscore::Score, String), String> {
    let k = pr.key();
    let mut files = match crate::prs::read_files(prs.gh(), &pr.repo, pr.number) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("[automerge] {k}: couldn't read its files: {e:#}");
            return Err(format!("its files couldn't be read: {e:#}"));
        }
    };
    // Who depends on what it changes, at that commit.
    let impact = crate::impact::of_pr(prs.gh(), &pr.repo, pr.number, &files.sha, roots).map_err(|e| {
        eprintln!("[automerge] {k}: couldn't read its diff: {e:#}");
        format!("its diff couldn't be read: {e:#}")
    })?;
    files.no_diff = impact.too_large;
    let mut read = None;
    prs.change(&k, |now| {
        let was = (now.impact.clone(), now.score.clone());
        read = Some(read_onto(now, impact, &files));
        was != (now.impact.clone(), now.score.clone())
    });
    read.map(|s| (s, files.sha)).ok_or_else(|| "it went from the store".into())
}

/// What a PR's files and the search show at their commit, onto `pr` as it is
/// now: every report given stays, also one given while they were read. Its score.
fn read_onto(pr: &mut Pr, mut impact: crate::impact::Impact, files: &crate::prs::Files) -> prscore::Score {
    let k = pr.key();
    impact.reports = pr.impact.as_ref().map(|o| o.reports.clone()).unwrap_or_default();
    let own = prscore::real_score(&pr.title, &files.files);
    let real = prscore::union(&own, &impact.score());
    let mut s = prscore::with_unlisted(prscore::combine(pr.score.as_ref(), &real, &files.sha), files);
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
        s.sha = files.sha.clone();
        if outdated {
            eprintln!("[automerge] {k}: read again by the search's newer rules: {}", impact.line());
        }
    }
    if pr.score.as_ref().is_some_and(|old| !old.needs_review) && s.needs_review {
        eprintln!("[automerge] {k}: at {} it {}", files.sha, s.line.to_lowercase());
    }
    (pr.impact, pr.score) = (Some(impact), Some(s.clone()));
    s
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
            let Ok((files, sha)) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number) else { return Default::default() };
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
                let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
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
        let pr = prs.rule("o/app#53", "auth real It lets a viewer edit orders.", "t9").unwrap();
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
                let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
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
            let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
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
            let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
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
        // (Its own session: nobody is looked up.)
        let validate = |prs: &Prs, pr: &str, check: &str, status: &str, proof: &str, from: Option<&str>| super::super::validate(prs, pr, check, status, proof, from, &|_| Caller::Unknown);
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
            let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
            let impact = crate::impact::of_pr(&gh2, &pr.repo, pr.number, &sha, &roots).unwrap();
            let real = prscore::union(&prscore::real_score(&pr.title, &files), &impact.score());
            let mut s = prscore::combine(Some(&prscore::score(&ui())), &real, &sha);
            s.planned = Some("p1#1".into());
            prscore::Scored { score: Some(s), validation: Some(planned_checks()), impact: Some(impact) }
        }));
        prs.found(&[("o/shop-api".into(), n)], "t7", "api", Some("shop"), true);
        let k = crate::prs::key("o/shop-api", n);
        pass_all(&prs, &k);
        prs.set_review(&k, Some(crate::reviews::Brief { status: "agreed".into(), reviewer: "t9".into(), base: "dev".into(), sha: prs.get(&k).unwrap().head_sha, ..Default::default() }));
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
        let clean = |by: &str| crate::impact::Report { verdict: "clean".into(), text: "go build, vet and test pass; the hits only share the name".into(), by: by.into(), at_ms: 1, sha: String::new(), ..Default::default() };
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
        let real = prscore::real_score("Release the model pacing", &files.map(String::from));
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
        let read = calls(&gh).matches("pr diff").count();
        m.tick();
        assert_eq!(calls(&gh).matches("pr diff").count(), read);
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
        let v = super::super::impact_request(&prs, k, "", "", &[], Some("t7"), &roots, &|_| Caller::Unknown).unwrap();
        assert_eq!((v["breaks"].as_bool(), v["impact"]["dependents"].as_array().map(Vec::len), v["impact"]["rules"].as_u64()), (Some(false), Some(0), Some(crate::impact::RULES as u64)), "{v}");
        assert_eq!(v["line"], "Nothing outside depends on what it changes (no name others can use changes; searched 3 repos; checked: go build, vet and test pass; the hits only share the name)");
        let pr = prs.get(k).unwrap();
        let s = pr.score.clone().unwrap();
        assert!(pr.state == "merged" && s.flags == real.flags && !s.line.contains("a breaking change"), "{s:?}");
        // Asked again: by the rules it has now, not read again.
        let read = calls(&gh).matches("pr diff").count();
        super::super::impact_request(&prs, k, "", "", &[], Some("t7"), &roots, &|_| Caller::Unknown).unwrap();
        assert_eq!(calls(&gh).matches("pr diff").count(), read);
    }

    #[test]
    fn a_clean_check_at_its_head_clears_what_the_search_found_and_its_breaking_reason() {
        let root = crate::impact::tests::scratch("impact-cleared");
        let gh = fake_gh("impact-cleared");
        serve_api(&gh, 65, &["src/money.ts", "src/api/messages.ts"], "c1");
        let prs = found_with_diff(&gh, 65, crate::impact::tests::BREAKING, &root);
        let report = |prs: &Prs, pr: &str, verdict: &str, text: &str, from: Option<&str>| super::super::impact_report(prs, pr, verdict, text, &[], from, &|_| Caller::Unknown);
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
        let report = |prs: &Prs, pr: &str, verdict: &str, text: &str, from: Option<&str>| super::super::impact_report(prs, pr, verdict, text, &[], from, &|_| Caller::Unknown);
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
        assert!(matches!(prscore::auto_path(&pr, true), Path::Yours(w) if w.starts_with("Needs review: a breaking change nobody has adapted (the mobile app's sync reads clean()")));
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
            let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap_or_default();
            let s = prscore::combine(None, &prscore::real_score(&pr.title, &files), &sha);
            prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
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

    /// 19 Dec, 19:14: found, agreed on two minutes later, and its session at
    /// work until 19:32, so the question how it was validated waited 16
    /// minutes in the queue. Ten minutes from the asking, its card had come;
    /// and the question reached a session whose PR was long merged.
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
            assert!(prs.rule(k, bad, "t9").is_err(), "{bad}");
        }
        // Real: the user's, with its reason.
        prs.rule(k, "auth real It changes who may open the admin pages.", "t9").unwrap();
        assert!(matches!(prscore::auto_path(&prs.get(k).unwrap(), true), Path::Yours(w) if w.contains("confirmed by its reviewer: It changes who may open the admin pages")));
        assert!(m.tick().is_empty());
        // Cleared, with why, which stays: on the card, and in the merge's word.
        prs.rule(k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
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
        prs.rule(k, "auth clear Still only the harness, and a comment in roles.ts.", "t9").unwrap();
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
        // (What a plan escalates in unknown words is ruled on item by item: a_reviewer_lets_an_escalated_item_through….)
        for kind in ["migration", "secrets", "money", "data", "infrastructure", "deploy", "auth", "security"] {
            assert!(matches!(prscore::auto_path(&ruled(pr(kind, into_dev::WORD), kind, true), true), Path::Yours(_)), "{kind}, real");
            assert_eq!(prscore::auto_path(&ruled(pr(kind, into_dev::WORD), kind, false), true), Path::Ready, "{kind}, cleared");
            // What its plan declares: a migration, secrets, money and deleted data are no guess to clear.
            let planned = prscore::auto_path(&ruled(pr(kind, into_dev::PLAN), kind, false), true);
            assert_eq!(matches!(planned, Path::Yours(_)), into_dev::vouch(kind).is_none(), "{kind}, as its plan declares: {planned:?}");
            assert!(matches!(prscore::auto_path(&pr(kind, into_dev::PLAN), true), Path::Yours(_)), "{kind}, nothing said of it");
        }
        // New dependencies aren't on that list.
        assert_eq!(prscore::auto_path(&pr("dependencies", into_dev::PATH), true), Path::Ready);
        // A break: only running what uses it says so, and the PR's own session can't clear one.
        let report = |mut p: Pr, verdict: &str, by: &str| {
            p.impact.as_mut().unwrap().reports.push(crate::impact::Report { verdict: verdict.into(), text: "npm test in shop-web".into(), by: by.into(), at_ms: 1, sha: "h1".into(), ..Default::default() });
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
            raise: Arc::new({
                let said = s3.clone();
                move |_, title, detail| {
                    said.lock().unwrap().push(format!("user: {title} | {detail}"));
                    Some("d1".into())
                }
            }),
            raise_dev: Arc::new(move |_, title, detail| {
                s3.lock().unwrap().push(format!("user: {title} | {detail}"));
                Some("d2".into())
            }),
            answer: Arc::new(|_| None),
            let_go: Arc::new(|_| false),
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
        let v = super::super::validate(&prs, k, "Totals on dev", "not-run", "waits for the deploy", Some("t7"), &|_| Caller::Unknown).unwrap();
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
        let said = prs.rule(&k, "data real It deletes every order older than a year.", "t9").map(|_| ()).map_err(|e| e.to_string());
        let done = AutoMerger::new(prs.clone(), || true).tick();
        assert_eq!((said, done, merges(&gh)), (Ok(()), vec![], 0));
    }

    /// The harness file is gone from the PR, and the real one came with a push: what is asked names the real one.
    #[test]
    fn r47_after_a_push_its_reviewer_is_asked_about_the_file_the_pr_has_now() {
        let (gh, prs, k) = ready("r47-stale-reason", 12, &["scripts/harness/auth/store.ts"]);
        prs.rule(&k, "auth clear Only the test harness keeps its token there.", "t9").unwrap();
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
        prs.rule(&k, "auth real It drops the old totals column.", "t9").unwrap();
        serve(&gh, 12, "dev", &["src/auth/roles.ts", "README.md"], "h2");
        prs.poll(&k);
        AutoMerger::new(prs.clone(), || true).tick();
        let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        // The next one clears it, not knowing: merged.
        agreed(&prs, &k, 0);
        // (Not said yet: the user's.)
        assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(_)));
        prs.rule(&k, "auth clear Only the README changed since.", "t10").unwrap();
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
        prs.rule(&k, "data real It deletes every order older than a year.", "t9").unwrap();
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours("Needs review: deletes or overwrites data, found by its reviewer: It deletes every order older than a year.".into()));
        serve(&gh, 12, "dev", &["src/jobs/tidy.ts", "README.md"], "h2");
        prs.poll(&k);
        let m = AutoMerger::new(prs.clone(), || true);
        m.tick();
        let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        assert!(asked.contains("deletes every order older than a year") && asked.contains("tower review flag o/app#12 data clear|real"), "{asked}");
        // The next reviewer agrees and says nothing of it: the user's.
        agreed(&prs, &k, 0);
        assert_eq!((m.tick(), merges(&gh)), (vec![], 0));
        assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(w) if w.contains("deletes every order")));
        // Gone from it, and said so: the tower's again.
        prs.rule(&k, "data clear The job only counts them now.", "t10").unwrap();
        assert_eq!(m.tick(), [k]);
    }

    /// A PR that adds or changes a migration file is the user's, whatever its
    /// reviewer says of it. A title that only says the word is ruled on.
    #[test]
    fn a_migration_file_cant_be_cleared() {
        let (gh, prs, k) = ready("auto-migration-file", 12, &["db/migrations/0042_orders.sql"]);
        let e = prs.rule(&k, "migration clear It only adds an index.", "t9").unwrap_err().to_string();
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
        // Nor can a plan's word on secrets, money or deleted data, before or after it was found real.
        for kind in ["secrets", "money", "customers", "data"] {
            let s = prscore::Score { flags: vec![kind.into()], reasons: vec![format!("{kind} (as planned)")], from: [(kind.to_string(), into_dev::PLAN.to_string())].into(), ..declared.clone() };
            let mut planned = Pr { score: Some(s), rulings: vec![], ..pr.clone() };
            for _ in 0..2 {
                assert!(into_dev::read_ruling(&planned, &format!("{kind} clear Nothing of that changes."), "t9", 1).is_err());
                planned.rulings.push(into_dev::read_ruling(&planned, &format!("{kind} real It does what the plan says."), "t9", 1).unwrap());
            }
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
        prs.rule(&k, "auth real It changes who may open the admin pages.", "t9").unwrap();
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

    /// A PR into dev the tower would merge at its next look: its plan's
    /// checks passed, its reviewer (t9) agreed at `sha`.
    fn mergeable(name: &str, n: u64, sha: &str) -> (std::path::PathBuf, Prs, String) {
        let gh = fake_gh(name);
        serve(&gh, n, "dev", &["src/Cart.tsx"], sha);
        let prs = found(&gh, n, &ui(), true);
        let k = crate::prs::key("o/app", n);
        pass_all(&prs, &k);
        agree(&prs, &k, sha);
        (gh, prs, k)
    }

    fn agree(prs: &Prs, k: &str, sha: &str) {
        prs.set_review(k, Some(crate::reviews::Brief { status: "agreed".into(), reviewer: "t9".into(), base: "dev".into(), sha: sha.into(), ..Default::default() }));
    }

    /// The user's merge card for `k`, if the tower would show one now.
    fn card(prs: &Prs, k: &str) -> Option<String> {
        let mut b = crate::decisions::Book::default();
        let fresh = b.sync_merges(&prscore::for_the_user(&prs.list(), true), 1).fresh;
        let d = fresh.iter().filter_map(|id| b.find(id)).find(|d| d.prs.iter().any(|p| p.key == k))?;
        Some(d.options[0].why.clone())
    }

    /// 22 Dec, the review of #56: a break reported while the tower read the
    /// PR (GitHub asked, every repo searched) was written over with the
    /// reports from before, and the PR merged. In the read right before its
    /// merge, and in the one after a push while its reviewer works.
    #[test]
    fn a_break_reported_while_the_pr_is_read_stays_and_holds_it() {
        for after_a_push in [false, true] {
            let (gh, prs, k) = mergeable(&format!("auto-break-meanwhile-{after_a_push}"), 12, "abc");
            if after_a_push {
                serve(&gh, 12, "dev", &["src/Cart.tsx"], "def");
                prs.poll(&k);
                prs.set_review(&k, Some(crate::reviews::Brief { status: "reviewing".into(), reviewer: "t9".into(), base: "dev".into(), ..Default::default() }));
            }
            // The roots are asked for once the read has begun: the report comes in there.
            let (p2, k2, told) = (prs.clone(), k.clone(), AtomicBool::new(false));
            let m = AutoMerger::new(prs.clone(), || true).with_roots(move || {
                if !told.swap(true, Ordering::SeqCst) {
                    p2.report_impact(&k2, "breaks", "the dashboard's cart no longer builds", "t9").unwrap();
                }
                vec![]
            });
            assert!(m.tick().is_empty(), "after a push: {after_a_push}");
            agree(&prs, &k, if after_a_push { "def" } else { "abc" });
            assert!(m.tick().is_empty() && m.tick().is_empty());
            assert!(!calls(&gh).contains("pr merge"), "{}", calls(&gh));
            let pr = prs.get(&k).unwrap();
            let (impact, score) = (pr.impact.clone().unwrap(), pr.score.clone().unwrap());
            assert!(impact.breaks() && impact.reports.len() == 1 && score.flags.contains(&"breaking".to_string()), "{impact:?} {score:?}");
            assert_eq!((impact.sha.as_str(), score.sha.as_str()), if after_a_push { ("def", "def") } else { ("abc", "abc") }, "and what was read is there too");
            assert!(matches!(auto_path(&pr, true), Path::Yours(w) if w.contains("breaking change")), "{:?}", auto_path(&pr, true));
        }
    }

    /// What comes up while GitHub answers for the merge itself stops it too.
    #[test]
    fn what_comes_up_while_the_merge_is_asked_for_stops_it() {
        let (gh, prs, k) = mergeable("auto-last-word", 12, "abc");
        // Asked in the look, for the PRs it goes in with, in the last look at GitHub, and right before the merge.
        let (p2, k2, asked) = (prs.clone(), k.clone(), std::sync::atomic::AtomicUsize::new(0));
        let m = AutoMerger::new(prs.clone(), move || {
            if asked.fetch_add(1, Ordering::SeqCst) == 2 {
                // (After the last look has read the PR: it is judged on that copy.)
                p2.report_impact(&k2, "breaks", "the dashboard's cart no longer builds", "t9").unwrap();
            }
            true
        });
        assert!(m.tick().is_empty());
        assert!(calls(&gh).contains("repo view") && !calls(&gh).contains("pr merge"), "it was about to merge it: {}", calls(&gh));
        assert!(prs.get(&k).unwrap().auto.is_none(), "not a merge GitHub refused");
        assert!(card(&prs, &k).is_some(), "the user's, with the break");
    }

    /// 22 Dec, the review of #56: any session, or one with no address, could
    /// clear a possible break or report a PR's checks, and it merged on that.
    #[test]
    fn only_its_reviewer_clears_a_break_and_only_its_session_or_reviewer_reports_a_check() {
        let (gh, prs, k) = mergeable("auto-who-may", 12, "abc");
        let mut found = crate::impact::Impact { sha: "abc".into(), ..Default::default() };
        found.things = vec![crate::impact::Thing { name: "cartTotal".into(), ..Default::default() }];
        found.dependents = vec![crate::impact::Dependent { repo: "dashboard".into(), file: "src/Cart.tsx".into(), uses: "cartTotal".into(), ..Default::default() }];
        prs.set_impact(&k, Some(found));
        assert!(prs.get(&k).unwrap().impact.unwrap().breaks());
        // t7: its own session; t9: its reviewer; t9a: a shell t9 started; t5: another; t8: an earlier round's reviewer.
        let who = |from: Option<&str>| match from {
            Some("t9a") => Caller::Session("t9".into()),
            Some("t1") => Caller::User,
            Some("t40") => Caller::Brain("tower-shop".into()),
            Some(a) => Caller::Session(a.into()),
            None => Caller::Unknown,
        };
        let impact = |verdict: &str, from: Option<&str>| super::super::impact_report(&prs, &k, verdict, "compiled the dashboard", &[], from, &who);
        let check = |status: &str, from: Option<&str>| super::super::validate(&prs, &k, "c1", status, "12 tests passed", from, &who);
        let before = prs.get(&k).unwrap();
        for (from, says) in [(Some("t7"), "you are t7, the session of the PR itself"), (Some("t5"), "you are t5"), (Some("t8"), "you are t8"), (Some("t40"), "you are tower-shop"), (None, "can't tell who is calling"), (Some(" "), "can't tell who is calling")] {
            let who_said = from.map(str::trim).filter(|f| !f.is_empty());
            let e = impact("clean", who_said).unwrap_err().to_string();
            assert!(e.contains("only its reviewer (t9) says that o/app#12 breaks nobody") && e.contains(says) && e.contains("tower impact o/app#12 breaks"), "{from:?}: {e}");
        }
        for from in [Some("t5"), Some("t8"), Some("t40"), None] {
            let e = check("failed", from).unwrap_err().to_string();
            assert!(e.contains("only the session of o/app#12 (t7) or its reviewer (t9) says how its checks went"), "{from:?}: {e}");
        }
        assert_eq!(prs.get(&k).unwrap(), before, "nothing was kept of it");
        // Its own session and its reviewer report a check; anyone looks.
        for from in ["t7", "t9", "t9a", "t1"] {
            check("passed", Some(from)).unwrap();
        }
        super::super::validate(&prs, &k, "", "", "", None, &who).unwrap();
        impact("", None).unwrap();
        // Its reviewer clears it, from a shell of its own too.
        impact("clean", Some("t9a")).unwrap();
        assert!(!prs.get(&k).unwrap().impact.unwrap().breaks());
        // Anyone reports a break, and it stands.
        impact("breaks", Some("t5")).unwrap();
        assert!(prs.get(&k).unwrap().impact.unwrap().breaks());
        // With no reviewer on it (its next one opens), only the user clears it.
        prs.set_review(&k, Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() }));
        assert!(impact("clean", Some("t9")).unwrap_err().to_string().contains("its reviewer (none is on it)"));
        assert!(impact("clean", Some("")).is_err(), "an empty address is no reviewer's");
        impact("clean", Some("t1")).unwrap();
        // Which of its plan's PRs it is decides its checks: the same rule, and no way round it.
        let plans = super::super::plans::Plans::at(
            gh.with_file_name("plans.json"),
            crate::daemon::state::Shared::new(crate::daemon::state::State::new("off", "test", "test")),
            crate::daemon::sendq::SendQueue::open(),
        );
        let remap = |body: Value| super::super::remap_plan_pr(&plans, &prs, "p1", Some(&body), &who).unwrap_err().to_string();
        for from in [json!("t5"), json!(null)] {
            assert!(remap(json!({ "n": 1, "pr": k, "free_only": true, "from": from })).contains("only the session of o/app#12 (t7)"), "{from}");
            assert!(remap(json!({ "n": 1, "pr": k, "caller": from })).contains("a tower's or the user's"), "{from}");
            assert!(remap(json!({ "n": 1, "pr": "none", "caller": from })).contains("a tower's or the user's"), "{from}");
        }
        for body in [json!({ "n": 1, "pr": k, "free_only": true, "from": "t7" }), json!({ "n": 1, "pr": k, "caller": "t40" }), json!({ "n": 1, "pr": k, "caller": "t1" })] {
            let e = remap(body);
            assert!(!e.contains("not kept") && !e.contains("the user's"), "past the rule (there is no such plan here): {e}");
        }
    }

    /// Naming a PR the tower doesn't know yet makes nobody its session who isn't.
    #[test]
    fn a_session_naming_another_ones_new_pr_doesnt_become_its_session() {
        let gh = fake_gh("auto-not-yours");
        serve(&gh, 12, "dev", &["src/Cart.tsx"], "abc");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        prs.on_owner(Box::new(|_, _, only_it| (!only_it).then(|| crate::prs::Claimant { address: "t7".into(), name: "web".into(), ..Default::default() })));
        let who = |from: Option<&str>| from.map_or(Caller::Unknown, |a| Caller::Session(a.into()));
        let e = super::super::validate(&prs, "o/app#12", "tests", "passed", "12 passed", Some("t5"), &who).unwrap_err().to_string();
        assert!(e.contains("only the session of o/app#12 (t7)"), "{e}");
        assert_eq!(prs.get("o/app#12").unwrap().session, "t7");
        super::super::validate(&prs, "o/app#12", "tests", "passed", "12 passed", Some("t7"), &who).unwrap();
    }

    /// Once merged, nothing is merged on what is reported: what is left on
    /// dev is settled by its space's tower, or by a session that tower handed it to.
    #[test]
    fn what_is_left_on_dev_is_reported_by_whoever_has_it() {
        let (_, prs, k) = mergeable("auto-who-on-dev", 12, "abc");
        prs.report_check(&k, "c2", "after-merge", "it reads orders only the dev database has", "t7").unwrap();
        prs.change(&k, |p| {
            p.state = "merged".into();
            true
        });
        let who = |from: Option<&str>| match from {
            Some("t40") => Caller::Note("tower-shop".into()),
            Some(a) => Caller::Session(a.into()),
            None => Caller::Unknown,
        };
        let check = |from: Option<&str>| super::super::validate(&prs, &k, "c2", "not-run", "the user leaves it", from, &who);
        assert!(check(Some("t5")).is_err() && check(None).is_err(), "still its session's");
        check(Some("t7")).unwrap();
        check(Some("t40")).unwrap();
        // Its session is gone, and its space's tower gave it to t5.
        prs.set_follow(&k, into_dev::Follow { state: "handed".into(), ..Default::default() });
        check(Some("t5")).unwrap();
        assert!(check(None).is_err());
    }

    /// CI that ran nothing (every check skipped) is no result: the user decides.
    #[test]
    fn a_pr_whose_checks_were_all_skipped_is_the_users() {
        let (gh, prs, k) = mergeable("auto-skipped", 12, "abc");
        let file = gh.with_file_name("pr-12.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        v["statusCheckRollup"] = json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SKIPPED"}]);
        std::fs::write(&file, v.to_string()).unwrap();
        // The tower's last look still had it passing: the look right before the merge sees it.
        assert_eq!(auto_path(&prs.get(&k).unwrap(), true), Path::Ready);
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty() && m.tick().is_empty());
        assert!(!calls(&gh).contains("pr merge"));
        assert_eq!(auto_path(&prs.get(&k).unwrap(), true), Path::Yours("no check ran on it (its one check was skipped)".into()));
        assert!(card(&prs, &k).is_some());
    }

    /// 22 Dec, the review of #56: a PR GitHub couldn't answer for (its diff,
    /// above all) stayed "ready" at every look, and nobody was told. After
    /// half an hour it is the user's, with why; not when GitHub is silent for everything.
    #[test]
    fn a_pr_github_cant_answer_for_becomes_the_users_after_half_an_hour() {
        const MIN: u64 = 60_000;
        for how in ["its diff, right before the merge", "its diff, after a push", "how it stands", "whether it merges"] {
            let (gh, prs, k) = mergeable(&format!("auto-unsaid-{}", how.len()), 12, "abc");
            serve(&gh, 13, "main", &["README.md"], "other");
            prs.found(&[("o/app".into(), 13)], "t8", "docs", Some("docs"), false);
            let says = match how {
                "how it stands" => {
                    std::fs::remove_file(gh.with_file_name("pr-12.json")).unwrap();
                    prs.poll(&k);
                    "couldn't be read: no pull requests found"
                }
                "whether it merges" => {
                    let file = gh.with_file_name("pr-12.json");
                    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("\"MERGEABLE\"", "\"UNKNOWN\"")).unwrap();
                    prs.poll(&k);
                    "whether it merges cleanly isn't known"
                }
                _ => {
                    if how.ends_with("push") {
                        serve(&gh, 12, "dev", &["src/Cart.tsx"], "def");
                        prs.poll(&k);
                        agree(&prs, &k, "def");
                    }
                    std::fs::write(gh.with_file_name("diff-12.fails"), "could not find pull request diff: HTTP 404: Not Found").unwrap();
                    "its diff couldn't be read: "
                }
            };
            let m = AutoMerger::new(prs.clone(), || true);
            let start = crate::history::now_ms() + 60 * MIN;
            let mut at = start;
            // Another PR is looked at every two minutes: GitHub answers.
            let mut looks = |n: u64, answers: bool| {
                for _ in 0..n {
                    if answers {
                        prs.poll("o/app#13");
                    }
                    assert!(m.tick_at(at).is_empty());
                    at += 2 * MIN;
                }
            };
            looks(15, true);
            assert_eq!(card(&prs, &k), None, "{how}: 28 minutes: still the tower's to try");
            looks(2, true);
            let pr = prs.get(&k).unwrap();
            let Path::Yours(why) = auto_path(&pr, true) else { panic!("{how}: {:?}", auto_path(&pr, true)) };
            assert!(why.contains("the tower couldn't merge it: 30 minutes of trying") && why.contains(says), "{how}: {why}");
            assert!(card(&prs, &k).is_some(), "{how}: the user has it");
            assert!(!calls(&gh).contains("pr merge"));
            // A push begins it again.
            assert!(!matches!(auto_path(&Pr { head_sha: "next".into(), ..pr }, true), Path::Yours(w) if w.contains("30 minutes")));
        }
        // GitHub says nothing at all for hours (it is down, the Mac is offline): nothing to decide.
        let (gh, prs, k) = mergeable("auto-unsaid-down", 12, "abc");
        std::fs::remove_file(gh.with_file_name("pr-12.json")).unwrap();
        prs.poll(&k);
        let m = AutoMerger::new(prs.clone(), || true);
        let start = crate::history::now_ms() + 60 * MIN;
        for i in 0..60 {
            m.tick_at(start + i * 2 * MIN);
        }
        assert_eq!(card(&prs, &k), None);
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

    // ---- The user's wider rule (22 Dec): auth, infrastructure and breaking changes ----

    /// What the reviewer says of a flag, and whose merge it is then.
    #[test]
    fn a_change_its_reviewer_vouches_for_is_the_towers() {
        let (_, prs, k) = ready("wider-vouch", 12, &["src/auth/guard.ts", "terraform/dev/queue.tf"]);
        let path = || prscore::auto_path(&prs.get(&k).unwrap(), true);
        let score = prs.get(&k).unwrap().score.unwrap();
        assert!(["auth", "infrastructure"].iter().all(|f| score.flags.contains(&f.to_string())), "{score:?}");
        assert!(matches!(path(), Path::Yours(w) if w.contains("its reviewer didn't say")));
        // Its word takes a look at the change itself, named.
        let said = |text: &str| into_dev::read_ruling(&prs.get(&k).unwrap(), text, "t9", 1);
        for bad in ["auth checked looks fine", "auth checked I read all of it and nothing in it is wrong", "auth dev-only The merge changes nothing outside dev at all", "infrastructure checked I read src/auth/guard.ts and it changes nothing at all", "infrastructure dev-only yes"] {
            assert!(said(bad).is_err(), "{bad}");
        }
        assert!(said("migration checked I read db/migrate.ts and it only adds one column").is_err());
        prs.rule(&k, "auth checked Editors may open a draft now, viewers still not: canEdit() in src/auth/guard.ts and its three callers", "t9").unwrap();
        assert!(matches!(path(), Path::Yours(w) if w.contains("infrastructure")), "one of two");
        prs.rule(&k, "infrastructure dev-only A push to dev applies terraform/dev only, in the dev account; no other stage reads that queue", "t9").unwrap();
        assert_eq!(path(), Path::Ready);
        let why = merged_why(&prs.get(&k).unwrap());
        assert!(why.contains("its reviewer checked the auth change itself: Editors may") && why.contains("its reviewer found that its infrastructure change stays in dev"), "{why}");
        // Changes production by itself: the user's.
        prs.rule(&k, "infrastructure real The push also applies the module that production's queue is in", "t9").unwrap();
        assert!(matches!(path(), Path::Yours(w) if w.contains("production's queue")));
        // Said of the commit before: a push asks again.
        prs.rule(&k, "infrastructure dev-only A push to dev applies terraform/dev only, in the dev account; no other stage reads that queue", "t9").unwrap();
        prs.change(&k, |p| {
            p.head_sha = "h2".into();
            true
        });
        assert_ne!(path(), Path::Ready);
        assert!(into_dev::rule_lines(&prs.get(&k).unwrap(), "tower").contains("(checked) at h1"), "{}", into_dev::rule_lines(&prs.get(&k).unwrap(), "tower"));
    }

    /// What stays the user's whoever vouches, and a ruling kept from before the wider rule.
    #[test]
    fn a_migration_secrets_money_customers_and_deleted_data_have_no_such_word() {
        let (_, prs, k) = ready("wider-never", 12, &["src/Cart.tsx"]);
        for kind in ["migration", "secrets", "money", "customers", "data"] {
            for word in ["checked", "dev-only"] {
                let e = into_dev::read_ruling(&prs.get(&k).unwrap(), &format!("{kind} {word} I read src/pay/charge.ts and it only runs on dev"), "t9", 1).unwrap_err().to_string();
                assert!(e.contains("the user decides") || e.contains("has no flag"), "{kind} {word}: {e}");
            }
            prs.rule(&k, &format!("{kind} real It does that, in src/pay/charge.ts"), "t9").unwrap();
            // Whatever a stored ruling says.
            prs.change(&k, |p| {
                p.rulings.last_mut().unwrap().vouched = "checked".into();
                p.score.as_mut().unwrap().flags = vec![kind.into()];
                p.score.as_mut().unwrap().reasons = vec![kind.into()];
                true
            });
            assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(_)), "{kind}");
        }
        let old: into_dev::Ruling = serde_json::from_str(r#"{"kind":"auth","real":true,"reason":"It lets viewers edit.","by":"t9","sha":"h1","at_ms":1}"#).unwrap();
        prs.change(&k, |p| {
            p.score.as_mut().unwrap().flags = vec!["auth".into()];
            p.score.as_mut().unwrap().reasons = vec!["auth".into()];
            p.rulings = vec![old.clone()];
            true
        });
        assert!(matches!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Yours(w) if w.contains("viewers edit")), "real, as it was said then");
    }

    /// Two PRs of the tower's to merge: #12 breaks what #13 adapts.
    fn breaking_pair(tag: &str) -> (std::path::PathBuf, Prs, AutoMerger) {
        let (gh, prs, k) = ready(tag, 12, &["src/api.ts"]);
        serve(&gh, 13, "dev", &["src/Menu.tsx"], "g1");
        prs.found(&[("o/app".into(), 13)], "t8", "web", Some("shop"), true);
        prs.report_check("o/app#13", "Menu tests", "passed", "8 passed", "t8").unwrap();
        prs.reported_ago("o/app#13", 60_000);
        agreed(&prs, "o/app#13", 0);
        prs.report_impact(&k, "breaks", "shop-web reads the field it renames", "t9").unwrap();
        let m = AutoMerger::new(prs.clone(), || true);
        (gh, prs, m)
    }

    fn adapted(prs: &Prs, by: &str, text: &str) -> anyhow::Result<Value> {
        super::super::impact_report(prs, "o/app#12", "adapted", text, &[by.to_string()], Some("t9"), &|_| Caller::Unknown)
    }

    #[test]
    fn a_break_goes_in_right_after_the_pr_that_adapts_it() {
        let (gh, prs, m) = breaking_pair("wider-pair");
        // Nobody has adapted it: the user's.
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w.contains("nobody has adapted")));
        // #13 isn't ready yet: neither goes in.
        prs.change("o/app#13", |p| {
            p.review.as_mut().unwrap().status = "reviewing".into();
            true
        });
        adapted(&prs, "o/app#13", "shop-web is adapted in #13: tsc and npm test pass there against this head").unwrap();
        assert!(m.tick().is_empty() && merges(&gh) == 0);
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Waits(w) if w.starts_with("o/app#13, which it goes in with (that one waits for its reviewer)")));
        assert!(card(&prs, "o/app#12").is_none(), "it waits for nobody");
        // Ready: #13 first, then #12.
        agreed(&prs, "o/app#13", 0);
        let mut done = m.tick();
        done.extend(m.tick());
        assert_eq!(done, ["o/app#13", "o/app#12"]);
        let (a, b) = (calls(&gh).find("pr merge 13").unwrap(), calls(&gh).find("pr merge 12").unwrap());
        assert!(a < b);
        assert!(prs.get("o/app#12").unwrap().auto.unwrap().why.contains("it goes in with o/app#13: shop-web is adapted"));
    }

    /// Each needs the other: one after the other in as few looks, none while one isn't ready.
    #[test]
    fn two_prs_that_need_each_other_go_in_together() {
        let (gh, prs, m) = breaking_pair("wider-both");
        adapted(&prs, "o/app#13", "shop-web is adapted in #13, tsc passes there").unwrap();
        prs.report_adapted("o/app#13", "shop-api answers the new field in #12", &["o/app#12".into()], "t9").unwrap();
        prs.change("o/app#13", |p| {
            p.checks.state = "pending".into();
            true
        });
        std::fs::write(gh.with_file_name("pr-13.json"), std::fs::read_to_string(gh.with_file_name("pr-13.json")).unwrap().replace("COMPLETED", "IN_PROGRESS")).unwrap();
        assert!(m.tick().is_empty() && merges(&gh) == 0);
        std::fs::write(gh.with_file_name("pr-13.json"), std::fs::read_to_string(gh.with_file_name("pr-13.json")).unwrap().replace("IN_PROGRESS", "COMPLETED")).unwrap();
        prs.poll("o/app#13");
        let mut done = m.tick();
        done.extend(m.tick());
        assert_eq!(done, ["o/app#12", "o/app#13"]);
    }

    /// The one that breaks turned out not ready on GitHub: the one that
    /// adapts isn't merged either, though the store had both ready.
    #[test]
    fn nothing_of_a_pair_goes_in_when_one_changed_on_github() {
        let (gh, prs, m) = breaking_pair("wider-look");
        adapted(&prs, "o/app#13", "shop-web is adapted in #13, tsc passes there").unwrap();
        let v = std::fs::read_to_string(gh.with_file_name("pr-12.json")).unwrap();
        std::fs::write(gh.with_file_name("pr-12.json"), v.replace("SUCCESS", "FAILURE")).unwrap();
        assert!(m.tick().is_empty());
        assert_eq!(merges(&gh), 0);
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w == "its checks fail"), "{:?}", prscore::auto_path(&prs.get("o/app#12").unwrap(), true));
    }

    #[test]
    fn a_break_whose_adapting_pr_is_the_users_or_closed_is_the_users() {
        let (gh, prs, m) = breaking_pair("wider-stuck");
        adapted(&prs, "o/app#13", "shop-web is adapted in #13, tsc passes there").unwrap();
        prs.set_held("o/app#13", Some(into_dev::Held { words: "not before Monday".into(), by: "mac".into(), at_ms: 1, card: false }));
        assert!(m.tick().is_empty());
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w.contains("o/app#13, which adapts what it breaks, is yours to merge first") && w.contains("not before Monday")));
        assert!(card(&prs, "o/app#12").is_some());
        // The user merged it: this one goes in, and its card says which half is there till then.
        prs.change("o/app#13", |p| {
            (p.state, p.merged_by) = ("merged".into(), Some("mac".into()));
            true
        });
        assert_eq!(m.tick(), ["o/app#12"]);
        assert_eq!(merges(&gh), 1);
        let (gh, prs, m) = breaking_pair("wider-closed");
        adapted(&prs, "o/app#13", "shop-web is adapted in #13, tsc passes there").unwrap();
        prs.change("o/app#13", |p| {
            p.state = "closed".into();
            true
        });
        assert!(m.tick().is_empty() && merges(&gh) == 0);
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w.contains("closed without a merge")));
    }

    /// What the tower takes as adapted: said by the reviewer, by PRs it can
    /// merge first, with a word on every repo the search named.
    #[test]
    fn adapted_names_prs_into_dev_and_every_repo_that_uses_it() {
        let (gh, prs, _) = breaking_pair("wider-words");
        let as_who = |from: &str| super::super::impact_report(&prs, "o/app#12", "adapted", "shop-web is adapted in #13", &["o/app#13".to_string()], Some(from), &|_| Caller::Unknown);
        assert!(as_who("t7").is_err() && as_who("t40").is_err(), "its own session, another");
        assert!(adapted(&prs, "o/app#12", "it adapts itself").unwrap_err().to_string().contains("this PR itself"));
        assert!(adapted(&prs, "o/other#5", "shop-web").unwrap_err().to_string().contains("doesn't follow o/other#5"));
        assert!(super::super::impact_report(&prs, "o/app#12", "adapted", "shop-web", &[], Some("t9"), &|_| Caller::Unknown).unwrap_err().to_string().contains("--by"));
        assert!(super::super::impact_report(&prs, "o/app#12", "clean", "shop-web", &["o/app#13".to_string()], Some("t9"), &|_| Caller::Unknown).is_err());
        serve(&gh, 14, "main", &["src/Menu.tsx"], "m1");
        prs.found(&[("o/app".into(), 14)], "t8", "web", Some("shop"), true);
        assert!(adapted(&prs, "o/app#14", "shop-web").unwrap_err().to_string().contains("goes into main, not into dev"));
        // The search named two repos: both are answered for.
        prs.change("o/app#12", |p| {
            p.impact.as_mut().unwrap().dependents = ["shop-web", "shop-mobile"].map(|r| crate::impact::Dependent { repo: r.into(), file: "src/api.ts".into(), uses: "total".into(), ..Default::default() }).to_vec();
            true
        });
        for r in [adapted(&prs, "o/app#13", "shop-web: tsc passes"), super::super::impact_report(&prs, "o/app#12", "clean", "shop-web: tsc passes", &[], Some("t9"), &|_| Caller::Unknown)] {
            assert!(r.unwrap_err().to_string().contains("shop-mobile uses what o/app#12 changes too"));
        }
        assert!(prs.get("o/app#12").unwrap().impact.unwrap().reports.iter().all(|r| r.verdict == "breaks"), "none was kept");
        adapted(&prs, "o/app#13", "shop-web: tsc passes in #13; shop-mobile never calls it").unwrap();
        assert!(matches!(into_dev::stands(&prs.get("o/app#12").unwrap()).as_slice(), [(k, into_dev::Stand::With(w, _))] if k == "breaking" && w == &["o/app#13"]));
        // A break found after that word takes it back.
        prs.report_impact("o/app#12", "breaks", "shop-mobile's sync fails too", "t9").unwrap();
        assert!(matches!(prscore::auto_path(&prs.get("o/app#12").unwrap(), true), Path::Yours(w) if w.contains("sync fails")));
    }

    // ---- Dev after the tower's merges ----

    /// What GitHub shows of dev: its commits, newest first, and the deploy's runs: (commit, passed).
    fn dev_shows(gh: &std::path::Path, commits: &[&str], deploys: &[(&str, bool)]) {
        let nodes: Vec<Value> = commits.iter().enumerate().map(|(i, c)| json!({ "oid": c, "parents": { "nodes": commits.get(i + 1).map(|p| json!({ "oid": p })).into_iter().collect::<Vec<_>>() }, "statusCheckRollup": null })).collect();
        std::fs::write(gh.with_file_name("dev-commits.json"), json!({ "data": { "repository": { "ref": { "target": { "history": { "nodes": nodes } } } } } }).to_string()).unwrap();
        let runs: Vec<Value> = deploys.iter().enumerate().map(|(i, (sha, ok))| json!({ "name": "Deploy", "path": ".github/workflows/deploy.yml", "event": "push", "workflow_id": 7, "head_branch": "dev", "head_sha": sha, "status": "completed", "conclusion": if *ok { "success" } else { "failure" }, "html_url": format!("https://github.com/o/app/actions/runs/{i}"), "updated_at": "2026-12-22T10:00:00Z" })).collect();
        std::fs::write(gh.with_file_name("dev-runs.json"), json!({ "workflow_runs": runs }).to_string()).unwrap();
    }

    /// Its merge will be commit `oid`.
    fn merges_as(gh: &std::path::Path, n: u64, oid: &str) {
        let p = gh.with_file_name(format!("pr-{n}.json"));
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        v["mergeCommit"] = json!({ "oid": oid });
        std::fs::write(p, v.to_string()).unwrap();
    }

    /// Another PR, the tower's to merge: `session`'s, opened now.
    fn another(gh: &std::path::Path, prs: &Prs, n: u64, session: &str, oid: &str) -> String {
        serve(gh, n, "dev", &["src/Other.tsx"], &format!("h{n}"));
        merges_as(gh, n, oid);
        prs.found(&[("o/app".into(), n)], session, "web", Some("shop"), true);
        let k = format!("o/app#{n}");
        prs.report_check(&k, "Tests", "passed", "3 passed", session).unwrap();
        prs.reported_ago(&k, 60_000);
        agreed(prs, &k, 0);
        k
    }

    type Said = Arc<std::sync::Mutex<Vec<String>>>;

    /// #12, merged by the tower as commit c2, broke dev's deploy; `reachable`: its session lives.
    fn broken_dev(tag: &str, reachable: bool) -> (std::path::PathBuf, Prs, AutoMerger, Said, super::super::dev_watch::DevWatch) {
        let (gh, prs, k) = ready(tag, 12, &["src/Cart.tsx"]);
        merges_as(&gh, 12, "c2");
        dev_shows(&gh, &["c1"], &[("c1", true)]);
        let said: Said = Arc::default();
        let after = aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), reachable);
        let d = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health.json"), after.clone(), |_| Some(("t50".into(), "shop tower".into())));
        let m = AutoMerger::new(prs.clone(), || true).with_aftercare(after).with_dev_watch(d.clone());
        assert_eq!(m.tick(), [k]);
        dev_shows(&gh, &["c2", "c1"], &[("c2", false), ("c1", true)]);
        (gh, prs, m, said, d)
    }

    #[test]
    fn nothing_but_the_repair_goes_into_a_dev_the_tower_broke_until_it_works() {
        const MIN: u64 = 60_000;
        let (gh, prs, m, said, d) = broken_dev("dev-broken", true);
        let other = another(&gh, &prs, 20, "t30", "c5");
        // Found right before the next merge, not a minute later.
        assert!(m.tick().is_empty());
        assert_eq!(said.lock().unwrap().len(), 1);
        assert!(said.lock().unwrap()[0].starts_with("t7: [tower] The tower merged your PR #12") && said.lock().unwrap()[0].contains("Deploy fails since #12"), "{said:?}");
        assert_eq!(prscore::auto_path(&prs.get(&other).unwrap(), true), Path::Waits("dev to work again (Deploy fails since #12)".into()));
        assert!(card(&prs, &other).is_none());
        // Another start knows it still.
        let again = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health.json"), aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), true), |_| None);
        assert_eq!(again.holds(&prs.get(&other).unwrap()), "Deploy fails since #12");
        // Into another repo's dev, or main, it holds nothing.
        assert_eq!(d.holds(&Pr { repo: "o/api".into(), ..prs.get(&other).unwrap() }), "");
        assert_eq!(d.holds(&Pr { base: "main".into(), ..prs.get(&other).unwrap() }), "");
        // The repair of its session goes in, by the same rules: not before its reviewer agrees.
        let fix = another(&gh, &prs, 21, "t7", "c3");
        prs.change(&fix, |p| {
            p.review.as_mut().unwrap().status = "reviewing".into();
            true
        });
        assert!(m.tick().is_empty());
        agreed(&prs, &fix, 0);
        assert_eq!(m.tick(), [fix]);
        // In, and dev's deploy hasn't said yet: the other one still waits.
        assert!(m.tick().is_empty());
        dev_shows(&gh, &["c3", "c2", "c1"], &[("c3", true), ("c2", false), ("c1", true)]);
        assert_eq!(m.tick_at(crate::history::now_ms() + 2 * MIN), [other]);
        assert!(said.lock().unwrap().last().unwrap().contains("works again"), "{said:?}");
        assert_eq!(d.request("status", "", "", 1).unwrap()[0]["works"], true);
    }

    #[test]
    fn with_its_session_gone_the_tower_opens_the_revert_and_it_goes_through_the_same_rules() {
        const MIN: u64 = 60_000;
        let (gh, prs, m, said, d) = broken_dev("dev-revert", false);
        serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
        merges_as(&gh, 30, "c3");
        std::fs::write(gh.with_file_name("revert-12"), "30").unwrap();
        let now = crate::history::now_ms();
        assert!(m.tick_at(now + 2 * MIN).is_empty(), "opened, not merged: nobody has read it");
        assert_eq!(calls(&gh).matches("pr revert 12").count(), 1);
        assert!(calls(&gh).contains("Reverts o/app#12.") && calls(&gh).contains("Deploy fails since #12"));
        let r = prs.get("o/app#30").unwrap();
        assert_eq!((r.session.as_str(), r.space.as_deref()), ("t50", Some("shop")), "its space's tower's, so a reviewer opens for it");
        assert_eq!(d.holds(&r), "");
        // Not a second one at the next looks.
        m.tick_at(now + 4 * MIN);
        assert_eq!(calls(&gh).matches("pr revert").count(), 1);
        // Nobody worked on it who could be asked how it was checked: it says what it is, and waits for no answer.
        agreed(&prs, "o/app#30", 0);
        assert_eq!(m.tick_at(now + 6 * MIN), ["o/app#30"]);
        assert!(prs.get("o/app#30").unwrap().validation.unwrap().checks[0].short().contains("takes back o/app#12"));
        assert!(said.lock().unwrap().is_empty(), "nobody to tell: {said:?}");
    }

    #[test]
    fn a_revert_that_cant_be_opened_goes_to_its_spaces_tower_and_then_to_the_user() {
        const MIN: u64 = 60_000;
        let (gh, _, m, said, d) = broken_dev("dev-no-revert", false);
        let now = crate::history::now_ms();
        for i in 1..=125 {
            m.tick_at(now + i * MIN);
        }
        let all = said.lock().unwrap().clone();
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[0].starts_with("tower: dev of o/app is broken") && all[0].contains("can't be reverted cleanly"), "{all:?}");
        assert!(all[1].starts_with("user: dev of o/app has been broken for two hours, since PR #12"), "{all:?}");
        assert_eq!(calls(&gh).matches("pr revert").count(), 1);
        // The user says it doesn't matter: the merges go on, the card goes, and that check blames nobody until it passed again.
        assert!(d.request("ok", "o/app", "", now).is_err(), "with why");
        assert!(d.request("ok", "o/api", "a service was down", now).is_err(), "another repo");
        d.request("ok", "app", "a service was down", now).unwrap();
        assert_eq!(said.lock().unwrap().last().unwrap(), "settled: d2");
        m.tick_at(now + 130 * MIN);
        assert!(d.request("status", "", "", now).unwrap()[0]["works"] == true && said.lock().unwrap().len() == 3);
    }

    /// GitHub says nothing: a dev that worked still does, a broken one stays so.
    #[test]
    fn a_look_github_doesnt_answer_changes_nothing() {
        const MIN: u64 = 60_000;
        let (gh, prs, m, said, d) = broken_dev("dev-silent", true);
        let other = another(&gh, &prs, 20, "t30", "c5");
        std::fs::rename(gh.with_file_name("dev-runs.json"), gh.with_file_name("kept.json")).unwrap();
        d.tick(crate::history::now_ms() + 2 * MIN);
        assert!(said.lock().unwrap().is_empty());
        std::fs::rename(gh.with_file_name("kept.json"), gh.with_file_name("dev-runs.json")).unwrap();
        d.tick(crate::history::now_ms() + 4 * MIN);
        std::fs::remove_file(gh.with_file_name("dev-runs.json")).unwrap();
        d.tick(crate::history::now_ms() + 6 * MIN);
        assert_eq!(d.holds(&prs.get(&other).unwrap()), "Deploy fails since #12");
        assert!(m.tick().is_empty());
    }

    /// That it needs no repair is never the word of the session whose PR broke it.
    #[test]
    fn who_may_say_that_a_dev_is_fine() {
        let may = |a: &str, w: Caller| super::super::may_say_dev(a, &w).is_ok();
        assert!(may("status", Caller::Unknown) && may("ok", Caller::User) && may("ok", Caller::Brain("t50".into())) && may("ok", Caller::Note("t50".into())));
        assert!(!may("ok", Caller::Session("t7".into())) && !may("ok", Caller::Unknown));
        let r = dev_raise(&Pr { repo: "o/app".into(), number: 12, base: "dev".into(), ..Default::default() }, "t", "d");
        assert!(r.options.iter().all(|o| o.label.contains("#12")) && r.options[2].label == merge_on("12"));
    }

    /// The daemon's own queue, kept in `file`, and the watch's way to it.
    fn queue(gh: &std::path::Path, file: &str, said: &Said) -> (super::super::decisions::Decisions, Aftercare) {
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let q = super::super::decisions::Decisions::at(shared, gh.with_file_name(file));
        let (r, a, s, g) = (q.clone(), q.clone(), q.clone(), q.clone());
        let after = Aftercare {
            raise_dev: Arc::new(move |pr, title, detail| Some(r.raise(dev_raise(pr, title, detail)).0.id)),
            answer: Arc::new(move |id| a.get(id).filter(|d| d.state == crate::decisions::State::Answered).map(|d| d.answer)),
            let_go: Arc::new(move |id| super::super::closed_unanswered(&g, id)),
            settle: Arc::new(move |id| drop(s.dismiss(id))),
            ..aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), false)
        };
        (q, after)
    }

    /// The open cards about a broken dev.
    fn dev_cards(q: &super::super::decisions::Decisions) -> Vec<crate::decisions::Decision> {
        let listed = q.list(None, false);
        listed["decisions"].as_array().or(listed.as_array()).into_iter().flatten().filter_map(|c| q.get(c["id"].as_str()?)).filter(|c| c.why == BROKEN_DEV_WHY).collect()
    }

    /// The daemon's own queue, a dev broken for two hours with nobody left
    /// there, and its card: (gh, prs, the queue, the watch, the card's id, what the tower was told, the time).
    fn dev_card(tag: &str, sure: bool) -> (std::path::PathBuf, Prs, super::super::decisions::Decisions, super::super::dev_watch::DevWatch, String, Said, u64) {
        const MIN: u64 = 60_000;
        let (gh, prs, _, said, _) = broken_dev(tag, false);
        if !sure {
            dev_shows(&gh, &["c3", "c2", "c1"], &[("c3", false), ("c1", true)]);
        }
        let (q, after) = queue(&gh, "decisions.json", &said);
        let d = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health-2.json"), after, |_| None);
        let now = crate::history::now_ms();
        for i in (1..=125).step_by(2) {
            d.tick(now + i * MIN);
        }
        let card = dev_cards(&q).pop().expect("a card");
        assert!(card.sessions.is_empty() && card.options.len() == 3, "{card:?}");
        (gh, prs, q.clone(), d, card.id.clone(), said, now + 126 * MIN)
    }

    /// The user answers the card, as the Mac or the phone does.
    fn answers(q: &super::super::decisions::Decisions, id: &str, body: Value) {
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let asks = super::super::asks::Asks::new(shared, Arc::new(super::super::lan::hub::Hub::default()), "normal");
        let send = |_: &str, _: &str| -> anyhow::Result<Value> { panic!("nobody is sent anything") };
        let agenda = |_: &crate::agenda::Cmd| -> crate::protocol::Response { panic!("nothing of an agenda") };
        let carry = super::super::decisions::Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &|_| panic!("nothing reopened"), accounts: &|_| panic!("no account"), plan: &|_, _, _| panic!("no plan") };
        q.answer_with(id, &body, true, &carry).unwrap_or_else(|e| panic!("{e:?}"));
    }

    /// Each answer has its effect with no session and no tower there to
    /// carry it out, once.
    #[test]
    fn the_users_answer_on_a_broken_dev_is_done_by_the_daemon() {
        const MIN: u64 = 60_000;
        // Revert: opened on their word, though the tower alone wasn't sure enough to.
        let (gh, prs, q, d, id, said, now) = dev_card("dev-answer-revert", false);
        assert!(!calls(&gh).contains("pr revert"), "two commits since the last pass");
        serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
        std::fs::write(gh.with_file_name("revert-12"), "30").unwrap();
        answers(&q, &id, json!({ "choice": 0 }));
        for i in 0..3 {
            d.tick(now + i * 2 * MIN);
        }
        assert_eq!((calls(&gh).matches("pr revert 12").count(), prs.get("o/app#30").is_some()), (1, true));
        assert_eq!(said.lock().unwrap().iter().filter(|s| s.starts_with("tower:")).count(), 1, "handed before the card, and not again: {said:?}");
        // Repair it: told to its space's tower, and the revert that is open isn't merged over it.
        let (gh, prs, q, d, id, said, now) = dev_card("dev-answer-keep", true);
        serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
        prs.found(&[("o/app".into(), 30)], "t50", "shop tower", Some("shop"), true);
        let f = gh.with_file_name("dev-health-2.json");
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"revert\": \"\"", "\"revert\": \"o/app#30\"")).unwrap();
        let d2 = d.again();
        let other = another(&gh, &prs, 20, "t30", "c5");
        answers(&q, &id, json!({ "choice": 1 }));
        for i in 0..3 {
            d2.tick(now + i * 2 * MIN);
        }
        assert!(said.lock().unwrap().last().unwrap().contains("the user answered its card: \"Repair it, keep PR #12\""), "{said:?}");
        assert_eq!(said.lock().unwrap().iter().filter(|s| s.contains("answered its card")).count(), 1);
        assert_eq!(prs.get("o/app#30").unwrap().state, "closed", "it stays, they said");
        assert_ne!(d2.holds(&prs.get(&other).unwrap()), "", "nothing else goes in until it is repaired");
        // Merge on: over, and the same failure doesn't start it again.
        let (gh, prs, q, d, id, _, now) = dev_card("dev-answer-on", true);
        let other = another(&gh, &prs, 20, "t30", "c5");
        assert_ne!(d.holds(&prs.get(&other).unwrap()), "");
        answers(&q, &id, json!({ "choice": 2 }));
        for i in 0..3 {
            d.tick(now + i * 2 * MIN);
            assert_eq!(d.holds(&prs.get(&other).unwrap()), "");
        }
        // In their own words: for its space's tower.
        let (_, _, q, d, id, said, now) = dev_card("dev-answer-words", true);
        answers(&q, &id, json!({ "other": "ask Jo, the queue was moved today" }));
        d.tick(now);
        assert!(said.lock().unwrap().last().unwrap().contains("ask Jo, the queue was moved today"), "{said:?}");
    }

    /// The user lets the card go without an answer: dev stays held, but not in silence.
    #[test]
    fn a_dev_whose_card_is_let_go_stays_held_and_says_so() {
        const MIN: u64 = 60_000;
        for (tag, closes) in [("dev-let-go", false), ("dev-space-over", true)] {
            let (gh, prs, q, d, id, said, now) = dev_card(tag, false);
            let (other, reading) = (another(&gh, &prs, 20, "t30", "c5"), another(&gh, &prs, 22, "t31", "c6"));
            prs.change(&reading, |p| {
                p.review.as_mut().unwrap().status = "reviewing".into();
                true
            });
            let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d.clone());
            let path = |k: &str| prscore::auto_path(&prs.get(k).unwrap(), true);
            // With the card open they wait for dev, and are nobody's decision.
            assert!(m.tick_at(now).is_empty());
            assert!(matches!(path(&other), Path::Waits(w) if w.starts_with("dev to work again")));
            let before = said.lock().unwrap().len();
            if closes {
                assert_eq!(q.space_over("shop", false), 1);
            } else {
                q.dismiss(&id).unwrap();
            }
            for i in 1..=150 {
                assert!(m.tick_at(now + i * 2 * MIN).is_empty(), "held");
            }
            // One note, that says whose work it is; another start says nothing again.
            let d = d.again();
            d.tick(now + 302 * MIN);
            let notes = said.lock().unwrap()[before..].to_vec();
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with("tower: dev of o/app is still broken (Deploy fails since #12") && notes[0].contains("closed without an answer") && notes[0].contains("don't raise it again"), "{notes:?}");
            assert!(notes[0].contains(&format!("Have the session of PR #12 ({}) repair it", prs.get("o/app#12").unwrap().name)), "{notes:?}");
            // No second card, nothing reverted on that, and each PR the tower would have merged is theirs with why.
            assert!(dev_cards(&q).is_empty() && !calls(&gh).contains("pr revert"));
            let Path::Yours(why) = path(&other) else { panic!("{:?}", path(&other)) };
            assert!(why.starts_with("dev has been held since ") && why.ends_with(", because it has been broken since #12 went in (Deploy fails)"), "{why}");
            assert!(card(&prs, &other).is_some() && card(&prs, &reading).is_none());
            assert_eq!(path(&reading), Path::Waits("its reviewer".into()), "one that isn't ready yet waits for that");
            assert!(crate::prs::gate(&prs.get(&other).unwrap()).warnings.iter().any(|w| w.starts_with("Dev has been held since")));
            assert!(d.request("status", "", "", now).unwrap()[0]["held"].as_str().unwrap().starts_with("dev of o/app has been held since"));
            assert_eq!(d.held("o/app", "dev").unwrap().since_ms, d.held("O/App", "dev").unwrap().since_ms);
            assert!(d.held("o/app", "main").is_none() && d.held("o/api", "dev").is_none());
            // What repairs it isn't held, and it ends by itself.
            let fix = another(&gh, &prs, 21, "t7", "c4");
            prs.change(&fix, |p| {
                (p.title, p.found_ms) = ("Repair the deploy #12 broke".into(), now + 304 * MIN);
                true
            });
            assert_eq!((d.holds(&prs.get(&fix).unwrap()), d.left(&prs.get(&fix).unwrap(), now)), (String::new(), String::new()));
            dev_shows(&gh, &["c4", "c3", "c2", "c1"], &[("c4", true), ("c3", false), ("c1", true)]);
            d.tick(now + 310 * MIN);
            assert!(d.held("o/app", "dev").is_none() && d.left(&prs.get(&other).unwrap(), now).is_empty());
            let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d.clone());
            assert!(m.tick_at(now + 312 * MIN).contains(&other), "the tower merges it now: {:?}", path(&other));
            assert_eq!(said.lock().unwrap()[before..].iter().filter(|s| s.starts_with("tower: dev of o/app is still broken")).count(), 1);
        }
    }

    /// Let go while GitHub shows that dev works again: nothing is said of a break that is over.
    #[test]
    fn a_card_let_go_as_dev_works_again_makes_no_work() {
        let (gh, _, q, d, id, said, now) = dev_card("dev-let-go-late", true);
        let before = said.lock().unwrap().len();
        q.dismiss(&id).unwrap();
        dev_shows(&gh, &["c3", "c2", "c1"], &[("c3", true), ("c2", false), ("c1", true)]);
        d.tick(now);
        assert!(!said.lock().unwrap()[before..].iter().any(|s| s.contains("still broken")), "{said:?}");
        assert!(d.held("o/app", "dev").is_none());
    }

    /// Its card and the one about the same PR's checks on dev are two.
    #[test]
    fn a_broken_devs_card_isnt_the_one_of_its_prs_checks() {
        let (_, prs, q, _, id, _, _) = dev_card("dev-two-cards", true);
        let pr = prs.get("o/app#12").unwrap();
        let who = crate::decisions::Who::new("t7", "web");
        let (other, _, _) = q.raise(broken_raise(&pr, Some(who), "PR #12's check fails on dev", "Totals on dev", "tower"));
        assert!(other.fresh && other.id != id);
    }

    /// `tower dev ok` while the tower is at it (GitHub asked, its session
    /// told): that word stands, and what was on its way for it is taken back.
    #[test]
    fn a_word_that_dev_is_fine_isnt_written_over() {
        const MIN: u64 = 60_000;
        for during in ["tell", "raise"] {
            let (gh, prs, _, said, _) = broken_dev(&format!("dev-ok-{during}"), false);
            let slot: Arc<std::sync::OnceLock<super::super::dev_watch::DevWatch>> = Arc::default();
            let (s1, s2) = (slot.clone(), slot.clone());
            let ok = |s: &std::sync::OnceLock<super::super::dev_watch::DevWatch>| drop(s.get().unwrap().request("ok", "o/app", "a service was down", 1));
            let after = Aftercare {
                tell: Arc::new(move |_, _| {
                    if during == "tell" {
                        ok(&s1);
                    }
                    during != "tell"
                }),
                raise_dev: Arc::new(move |_, _, _| {
                    ok(&s2);
                    Some("d9".into())
                }),
                ..aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), true)
            };
            let d = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health-3.json"), after, |_| None);
            slot.set(d.clone()).ok().unwrap();
            let now = crate::history::now_ms();
            for i in (1..=125).step_by(2) {
                d.tick(now + i * MIN);
            }
            assert_eq!(d.request("status", "", "", 1).unwrap()[0]["works"], true, "{during}");
            assert_eq!(calls(&gh).matches("pr revert").count(), if during == "tell" { 0 } else { 1 }, "{during}");
            assert_eq!(said.lock().unwrap().contains(&"settled: d9".to_string()), during == "raise", "the card that came too late goes: {said:?}");
        }
    }

    /// Broken since long ago, and its PR gone from the store: still looked
    /// at, still held, and over once it works.
    #[test]
    fn a_dev_broken_for_long_is_looked_at_until_it_works() {
        const MIN: u64 = 60_000;
        let (gh, prs, _, said, d) = broken_dev("dev-long", true);
        d.tick(crate::history::now_ms() + 2 * MIN);
        let other = another(&gh, &prs, 20, "t30", "c5");
        // Another start, whose store never had #12.
        let fresh = Prs::at(gh.with_file_name("other-prs.json"), gh.clone());
        let d = super::super::dev_watch::DevWatch::open(fresh, gh.with_file_name("dev-health.json"), aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said, true), |_| None);
        let later = crate::history::now_ms() + 30 * 24 * 60 * MIN;
        d.tick(later);
        assert_ne!(d.holds(&prs.get(&other).unwrap()), "");
        dev_shows(&gh, &["c3", "c2", "c1"], &[("c3", true), ("c2", false), ("c1", true)]);
        d.tick(later + 2 * MIN);
        assert_eq!(d.holds(&prs.get(&other).unwrap()), "");
    }

    /// A workflow whose recent runs all failed: whether it ever passed is
    /// asked of GitHub, for that workflow.
    #[test]
    fn a_workflow_with_no_recent_pass_is_asked_for_its_last() {
        const MIN: u64 = 60_000;
        let (gh, prs, _, said, _) = broken_dev("dev-last-pass", true);
        dev_shows(&gh, &["c2", "c1"], &[("c2", false)]);
        let open = |name: &str| super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name(name), aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), true), |_| None);
        let now = crate::history::now_ms() + 2 * MIN;
        open("a.json").tick(now);
        assert!(said.lock().unwrap().is_empty() && calls(&gh).contains("actions/workflows/7/runs?status=success"), "it never passed: {said:?}");
        let passed = std::fs::read_to_string(gh.with_file_name("dev-runs.json")).unwrap().replace("failure", "success").replace("c2", "c0");
        std::fs::write(gh.with_file_name("dev-passed.json"), passed).unwrap();
        open("b.json").tick(now);
        assert!(said.lock().unwrap()[0].contains("Deploy fails since #12"), "{said:?}");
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

    /// A PR of `n` files, whose first hundred `gh pr view` names and whose
    /// paged list has `listed` of (None: that call fails).
    fn large(tag: &str, n: usize, listed: Option<usize>) -> (std::path::PathBuf, Prs, String) {
        let all: Vec<String> = (0..n).map(|i| format!("src/{i:03}.ts")).collect();
        let (gh, prs, k) = ready(tag, 12, &all[..100].iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(l) = listed {
            std::fs::write(gh.with_file_name("files.txt"), all[..l].join("\n")).unwrap();
        }
        github_says(&gh, |v| v["changedFiles"] = json!(n));
        (gh, prs, k)
    }

    /// Files nobody could read are nobody's to vouch for: the user's, with
    /// why, whatever its reviewer says, until GitHub lists them all.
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
        let e = prs.rule(&k, "unlisted clear \"I read them all in the checkout\"", "t9").unwrap_err().to_string();
        assert!(e.contains("doesn't list all"), "{e}");
        // The rest is listed: the flag is gone at the next reading.
        std::fs::write(gh.with_file_name("files.txt"), (0..130).map(|i| format!("src/{i:03}.ts")).collect::<Vec<_>>().join("\n")).unwrap();
        let (s, _) = read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap();
        assert!(!s.needs_review && s.line == prscore::LOW_LINE, "{s:?}");
        assert_eq!(on(&prs).tick(), [k.clone()]);
    }

    /// Its reviewer vouches for the auth change it saw, which holds nothing
    /// then: what the files GitHub doesn't list change is still nobody's to say.
    #[test]
    fn a_vouched_auth_change_doesnt_carry_files_nobody_could_read() {
        let all: Vec<String> = std::iter::once("src/auth/guard.ts".to_string()).chain((1..130).map(|i| format!("src/{i:03}.ts"))).collect();
        let (gh, prs, k) = ready("files-short-auth", 12, &all[..100].iter().map(String::as_str).collect::<Vec<_>>());
        let list = |n: usize| std::fs::write(gh.with_file_name("files.txt"), all[..n].join("\n")).unwrap();
        github_says(&gh, |v| v["changedFiles"] = json!(130));
        list(120);
        let read = || read_again(&prs, &prs.get(&k).unwrap(), &[]).unwrap().0;
        assert_eq!(read().flags, ["auth", prscore::UNLISTED]);
        let checked = "checked Editors may open a draft now, viewers still not: canEdit() in src/auth/guard.ts and its three callers";
        prs.rule(&k, &format!("auth {checked}"), "t9").unwrap();
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty() && merges(&gh) == 0);
        assert!(matches!(auto_path(&prs.get(&k).unwrap(), true), Path::Yours(w) if w.contains("GitHub lists only 120")), "{:?}", auto_path(&prs.get(&k).unwrap(), true));
        // Nor is the missing list itself anyone's to vouch for.
        for word in ["checked", "dev-only", "clear"] {
            assert!(prs.rule(&k, &format!("unlisted {} src/auth/guard.ts and every other file, read in the checkout", word), "t9").is_err(), "{word}");
        }
        assert!(m.tick().is_empty() && merges(&gh) == 0);
        // All of them listed: the auth change is the only thing left, and that was checked.
        list(130);
        assert_eq!(read().flags, ["auth"]);
        assert_eq!(m.tick(), [k.clone()]);
    }

    /// The paged list couldn't be read, or a push came between: GitHub's
    /// answer is missing, not the files, so it is read again and nobody asked.
    #[test]
    fn a_file_list_github_couldnt_give_is_read_again() {
        let (gh, prs, k) = large("files-down", 130, None);
        let m = AutoMerger::new(prs.clone(), || true);
        assert!(m.tick().is_empty());
        assert!(!prs.get(&k).unwrap().score.unwrap().flags.iter().any(|f| f == prscore::UNLISTED));
        // A hundred listed and no count of them all: the paged list is asked too.
        std::fs::write(gh.with_file_name("files.txt"), (0..130).map(|i| format!("src/{i:03}.ts")).collect::<Vec<_>>().join("\n")).unwrap();
        github_says(&gh, |v| v["changedFiles"] = json!(null));
        let read = crate::prs::read_files(&gh, "o/app", 12).unwrap();
        assert_eq!((read.files.len(), read.of), (130, 0));
        assert_eq!(m.tick(), [k]);

        // A push while the pages are read: they may be of either commit.
        let (gh, _, _) = large("files-moved", 130, Some(130));
        let script = std::fs::read_to_string(&gh).unwrap().replace(r#""api --paginate") cat"#, r#""api --paginate") sed -i '' 's/"headRefOid":"h1"/"headRefOid":"h2"/' "$D/pr-12.json"; cat"#);
        std::fs::write(&gh, script).unwrap();
        let e = crate::prs::read_files(&gh, "o/app", 12).err().unwrap().to_string();
        assert_eq!(e, "a new commit (h2) came while its files were read");
        assert_eq!(crate::prs::read_files(&gh, "o/app", 12).unwrap().sha, "h2", "read again: all of the new one");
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
                let (files, sha) = crate::prs::fetch_files(&gh2, &pr.repo, pr.number).unwrap();
                prscore::Scored { score: Some(prscore::combine(None, &prscore::real_score(&pr.title, &files), &sha)), validation: None, impact: Some(crate::impact::Impact { sha, ..Default::default() }) }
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

    /// An auth change its reviewer vouches for, and a break that goes in with
    /// the PRs that adapt it, are wider than before too: neither goes in
    /// before the user has answered.
    #[test]
    fn nothing_vouched_for_goes_in_before_the_card_is_answered() {
        let low = "[prs]\nauto_merge_low_risk = true\n";
        let (gh, prs, k) = ready("asked-vouched", 12, &["src/auth/guard.ts"]);
        let dir = gh.parent().unwrap();
        std::fs::write(dir.join("config.toml"), low).unwrap();
        prs.rule(&k, "auth checked Editors may open a draft now, viewers still not: canEdit() in src/auth/guard.ts and its three callers", "t9").unwrap();
        assert_eq!(prscore::auto_path(&prs.get(&k).unwrap(), true), Path::Ready, "it would go in");
        let m = by_settings(&prs, dir);
        assert!(m.on() == Reach::Asked { low_risk: true } && m.tick().is_empty() && merges(&gh) == 0);
        std::fs::write(dir.join("config.toml"), "[prs]\nauto_merge = true\n").unwrap();
        assert_eq!(m.tick(), [k]);

        let (gh, prs, _) = breaking_pair("asked-pair");
        let dir = gh.parent().unwrap();
        std::fs::write(dir.join("config.toml"), low).unwrap();
        adapted(&prs, "o/app#13", "shop-web is adapted in #13: tsc and npm test pass there against this head").unwrap();
        let m = by_settings(&prs, dir);
        m.tick();
        m.tick();
        // (#13 is low-risk, so it goes in as before; one that is the user's to merge holds nobody it needs.)
        assert_eq!(["o/app#12", "o/app#13"].map(|k| prs.get(k).unwrap().state), ["open", "merged"], "the break waits for the answer");
        std::fs::write(dir.join("config.toml"), "[prs]\nauto_merge = true\n").unwrap();
        m.tick();
        m.tick();
        assert_eq!(["o/app#12", "o/app#13"].map(|k| prs.get(k).unwrap().state), ["merged", "merged"]);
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

    // ---- the review of #67 ----

    /// "wait with dev deploys", said while the tower reads the PR for its merge: that merge waits too.
    #[test]
    fn r67_a_wait_with_dev_deploys_said_while_it_is_read_stops_the_merge() {
        let (gh, prs, k) = mergeable("r67-deploy-hold", 12, "abc");
        let said = Arc::new(AtomicBool::new(false));
        let (s1, s2) = (said.clone(), said.clone());
        let m = AutoMerger::new(prs.clone(), || true)
            .with_deploy_holds(move |_| s1.load(Ordering::SeqCst).then(|| "not now".to_string()))
            .with_roots(move || {
                s2.store(true, Ordering::SeqCst);
                vec![]
            });
        let merged = m.tick();
        assert!(said.load(Ordering::SeqCst), "it was read");
        assert!(merged.is_empty() && !calls(&gh).contains("pr merge"), "merged {merged:?} after the user said to wait");
        let _ = k;
    }

    /// The part of GitHub every PR is asked from is down, another part (the
    /// release track's) answers: that isn't one PR's trouble, and nobody has to decide.
    #[test]
    fn r67_half_of_github_down_doesnt_hand_every_pr_to_the_user() {
        const MIN: u64 = 60_000;
        let (gh, prs, k) = mergeable("r67-half-down", 12, "abc");
        serve(&gh, 14, "dev", &["src/Menu.tsx"], "m14");
        prs.found(&[("o/app".into(), 14)], "t8", "menu", Some("menu"), true);
        let k14 = crate::prs::key("o/app", 14);
        prs.set_score(&k14, prs.get(&k).unwrap().score.map(|s| prscore::Score { sha: "m14".into(), ..s }));
        for n in [12, 14] {
            std::fs::remove_file(gh.with_file_name(format!("pr-{n}.json"))).unwrap();
        }
        prs.poll(&k);
        prs.poll(&k14);
        let m = AutoMerger::new(prs.clone(), || true);
        let start = crate::history::now_ms() + 60 * MIN;
        for i in 0..20 {
            crate::prs::answered(prs.gh()); // the release track's own question
            m.tick_at(start + i * 2 * MIN);
        }
        assert_eq!(card(&prs, &k), None, "all of them fail alike: {:?}", auto_path(&prs.get(&k).unwrap(), true));
        // It answers again for the other one, and still not for this: half an hour of that is this PR's trouble.
        serve(&gh, 14, "main", &["src/Menu.tsx"], "m14");
        for i in 20..36 {
            assert!(i > 34 || card(&prs, &k).is_none(), "{} minutes of it", (i - 20) * 2);
            prs.poll(&k14);
            m.tick_at(start + i * 2 * MIN);
        }
        assert!(card(&prs, &k).is_some());
    }

    /// GitHub fails for one PR's diff only, hour after hour, in the words it
    /// uses when it is down, and nobody else's diff is asked for meanwhile:
    /// the tower asks for another's itself. Theirs fails too: that part of
    /// GitHub is down, and the PR waits. (A diff that is too long is an answer.)
    #[test]
    fn a_diff_github_gives_for_every_pr_but_one_is_that_ones_trouble() {
        const MIN: u64 = 60_000;
        let down = "HTTP 502: Bad Gateway (https://api.github.com/graphql)";
        for (name, other, card_comes) in [("alone", None, true), ("down", Some(down), false), ("long", Some("HTTP 406: the diff exceeded the maximum number of lines (20000)"), true)] {
            let (gh, prs, k) = mergeable(&format!("diff-{name}"), 12, "abc");
            // Merged long ago: no look asks about it any more.
            serve(&gh, 14, "dev", &["src/Menu.tsx"], "m14");
            prs.found(&[("o/app".into(), 14)], "t8", "menu", Some("menu"), true);
            prs.change("o/app#14", |p| {
                p.state = "merged".into();
                true
            });
            std::fs::write(gh.with_file_name("diff-12.fails"), down).unwrap();
            if let Some(words) = other {
                std::fs::write(gh.with_file_name("diff-14.fails"), words).unwrap();
            }
            let m = AutoMerger::new(prs.clone(), || true);
            let start = crate::history::now_ms();
            for i in 0..14 {
                m.tick_at(start + i * 2 * MIN);
            }
            assert_eq!(card(&prs, &k), None, "{name}: not before half an hour");
            for i in 14..60 {
                m.tick_at(start + i * 2 * MIN);
            }
            assert_eq!(card(&prs, &k).is_some(), card_comes, "{name}: {:?}", prs.get(&k).unwrap().auto);
            assert_eq!(merges(&gh), 0);
            // The other is asked about now and then only.
            let asked = calls(&gh).lines().filter(|l| l.starts_with("pr diff 14")).count();
            assert!(asked <= 25, "{name}: {asked} in two hours");
        }
    }

    /// The only PR there is: GitHub's words say whose trouble it is.
    #[test]
    fn with_one_pr_only_the_words_say_whether_github_is_down() {
        for (says, its_own) in [("HTTP 502: Bad Gateway", false), ("API rate limit exceeded for user", false), ("dial tcp: i/o timeout", false), ("HTTP 406: the diff exceeded the maximum number of lines", true), ("no pull requests found", true)] {
            let m = AutoMerger::new(Prs::at("/dev/null/none".into(), "gh".into()), || true);
            assert_eq!(m.its_own(Part::Files, "o/app#12", says, 1), its_own, "{says}");
            // Another one whose files can't be read either: that part is down, unless it said what is wrong with this one.
            m.heard(Part::Files, "o/app#14", 1, false, 1);
            assert_eq!(m.its_own(Part::Files, "o/app#12", says, 1), says.contains("406"), "{says}");
            // Another part of GitHub failing says nothing of this one.
            assert_eq!(m.its_own(Part::Look, "o/app#12", says, 1), its_own, "{says}");
        }
    }

    /// A session that didn't open the PR takes it with one command (the one
    /// the refusal names), and then says itself how its checks went.
    #[test]
    fn r67_taking_a_pr_from_its_live_session_isnt_a_way_to_report_its_checks() {
        let (_, prs, k) = mergeable("r67-track", 12, "abc");
        let who = |from: Option<&str>| from.map_or(Caller::Unknown, |a| Caller::Session(a.into()));
        let check = |from: &str| super::super::validate(&prs, &k, "c1", "passed", "looks fine", Some(from), &who);
        assert!(check("t5").is_err());
        // t7, its own session, is still there.
        let terminal = |a: &str| Some(json!({ "address": a, "name": "helper", "labels": { "tower.space": "shop" } }));
        let _ = super::super::track_request(&prs, &k, None, Some("shop"), Some("t5"), &terminal, &who, &|_| None);
        let now = (prs.get(&k).unwrap().session, check("t5").is_ok(), check("t7").is_ok());
        assert_eq!(now, ("t7".to_string(), false, true), "whose it is; whether t5 may report; whether t7 may");
        // The refusals name no way around it.
        let track = |by: Caller, there: bool| {
            let terminal = move |a: &str| (there || a != "t7").then(|| json!({ "address": a, "name": "helper", "state": "live" }));
            super::super::track_request(&prs, &k, Some("t5"), Some("shop"), Some("t5"), &terminal, &move |_| by.clone(), &|_| None).map(|_| prs.get(&k).unwrap().session)
        };
        let no = track(Caller::Session("t5".into()), true).unwrap_err().to_string();
        assert_eq!(no, "o/app#12 is web (t7)'s, which is still there: only the user or the space's tower gives it to another session");
        assert!(!no.contains("track") && !check("t5").unwrap_err().to_string().contains("track"));
        assert!(track(Caller::Unknown, true).is_err() && track(Caller::Session("t7".into()), true).is_err());
        // On the user's word, or a tower's; or once its session is gone.
        for (by, there) in [(Caller::User, true), (Caller::Brain("tower".into()), true), (Caller::Note("tower-shop".into()), true), (Caller::Session("t5".into()), false)] {
            prs.track("o/app", 12, "t7", "web", Some("shop")).unwrap();
            assert_eq!(track(by.clone(), there).unwrap(), "t5", "{by:?}");
        }
    }

    /// (Should pass.) Reports from many sides while looks at GitHub come in: none is lost, nothing hangs.
    #[test]
    fn r67_nothing_reported_is_lost_with_many_at_once() {
        let (_, prs, k) = mergeable("r67-many", 12, "abc");
        std::thread::scope(|s| {
            for n in 0..6 {
                let (prs, k) = (prs.clone(), k.clone());
                s.spawn(move || {
                    for i in 0..5 {
                        prs.report_impact(&k, "breaks", &format!("caller {n}-{i} no longer builds"), &format!("t{n}")).unwrap();
                    }
                });
            }
            for _ in 0..3 {
                let (prs, k) = (prs.clone(), k.clone());
                s.spawn(move || {
                    for _ in 0..5 {
                        prs.poll(&k);
                        let _ = read_again(&prs, &prs.get(&k).unwrap(), &[]);
                    }
                });
            }
        });
        assert_eq!(prs.get(&k).unwrap().impact.unwrap().reports.len(), 30);
        assert!(matches!(auto_path(&prs.get(&k).unwrap(), true), Path::Yours(_)));
    }

    // ---- the second read of #67 ----

    const MINUTE: u64 = 60_000;

    /// Looks every two minutes for `hours`; after how many minutes `k` got its card.
    fn card_after(m: &AutoMerger, prs: &Prs, k: &str, hours: u64, mut each: impl FnMut(u64)) -> Option<u64> {
        let start = crate::history::now_ms();
        (0..hours * 30).find_map(|i| {
            each(i);
            crate::prs::answered(prs.gh()); // (the release track's own question)
            m.tick_at(start + i * 2 * MINUTE);
            card(prs, k).map(|_| i * 2)
        })
    }

    /// Open PR `n`, its files not read at its head yet: they are asked for at every look.
    fn another_unread(gh: &std::path::Path, prs: &Prs, n: u64) -> String {
        serve(gh, n, "dev", &["src/Menu.tsx"], &format!("m{n}"));
        prs.found(&[("o/app".into(), n)], "t8", "menu", Some("menu"), true);
        let k = crate::prs::key("o/app", n);
        let score = prs.get(&crate::prs::key("o/app", 12)).unwrap().score;
        prs.set_score(&k, score.map(|s| prscore::Score { sha: "before".into(), ..s }));
        k
    }

    fn merged_long_ago(prs: &Prs, k: &str) {
        prs.change(k, |p| {
            p.state = "merged".into();
            true
        });
    }

    /// Two open PRs GitHub never answers `part` for, though it does for
    /// everybody else: for a merged one nobody looks at, and (`beside`) for
    /// one more that is open. After how many minutes the first has its card,
    /// in ten hours, and how often the merged one was asked about.
    fn two_in_trouble(part: Part, beside: bool) -> (Option<u64>, usize) {
        let (gh, prs, k) = mergeable(&format!("r67c-{part:?}-{beside}").to_lowercase(), 12, "abc");
        let k14 = another_unread(&gh, &prs, 14);
        let k15 = another_unread(&gh, &prs, 15);
        merged_long_ago(&prs, &k15);
        let mut polled = vec![];
        if beside {
            // Open and healthy, read at its head: the user's, for it merges into main.
            serve(&gh, 16, "main", &["src/Menu.tsx"], "m16");
            prs.found(&[("o/app".into(), 16)], "t8", "menu", Some("menu"), true);
            let (k16, was) = (crate::prs::key("o/app", 16), prs.get(&k).unwrap());
            prs.change(&k16, |p| {
                p.score = was.score.clone().map(|s| prscore::Score { sha: "m16".into(), ..s });
                p.impact = was.impact.clone().map(|i| crate::impact::Impact { sha: "m16".into(), rules: crate::impact::RULES, ..i });
                true
            });
            prs.poll(&k16);
            let p = prs.get(&k16).unwrap();
            assert!(p.open() && p.error.is_none() && p.mergeable != "unknown" && p.score.unwrap().sha == p.head_sha, "healthy");
            polled.push(k16);
        }
        for n in [12, 14] {
            let f = gh.with_file_name(format!("pr-{n}.json"));
            match part {
                Part::Files => std::fs::write(gh.with_file_name(format!("diff-{n}.fails")), "HTTP 502: Bad Gateway (https://api.github.com/repos/o/app/pulls/1)").unwrap(),
                Part::Look => std::fs::remove_file(f).unwrap(),
                Part::Merges => std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("\"MERGEABLE\"", "\"UNKNOWN\"")).unwrap(),
            }
        }
        if part != Part::Files {
            polled.extend([k.clone(), k14]);
        }
        let m = AutoMerger::new(prs.clone(), || true);
        let at = card_after(&m, &prs, &k, 10, |_| polled.iter().for_each(|k| drop(prs.poll(k))));
        assert_eq!(merges(&gh), 0);
        let asked = calls(&gh).lines().filter(|l| l.starts_with(if part == Part::Files { "pr diff 15" } else { "pr view 15" })).count();
        println!("R67C {part:?}, a healthy open one beside: {beside}: card after {at:?} minutes, the merged one asked about {asked} times");
        (at, asked)
    }

    /// Each has the other as its proof that this part of GitHub is down.
    #[test]
    fn r67c_two_prs_with_diffs_github_never_gives_dont_hide_each_other() {
        let at = [false, true].map(|b| two_in_trouble(Part::Files, b).0);
        assert!(at.iter().all(Option::is_some), "hidden for ten hours: {at:?}");
    }

    #[test]
    fn r67c_two_prs_github_doesnt_know_dont_hide_each_other() {
        let at = [false, true].map(|b| two_in_trouble(Part::Look, b).0);
        assert!(at.iter().all(Option::is_some), "hidden for ten hours: {at:?}");
    }

    /// (With no healthy open one there is nobody to ask about it: two hours, then.)
    #[test]
    fn r67c_two_prs_github_never_says_merge_cleanly_dont_hide_each_other() {
        let at = [false, true].map(|b| two_in_trouble(Part::Merges, b).0);
        assert!(at.iter().all(Option::is_some), "hidden for ten hours: {at:?}");
        assert!(at[0] >= Some(120) && at[1] < Some(60), "{at:?}");
    }

    /// Two PRs whose diffs GitHub doesn't give, and no third one to ask
    /// about: neither proves anything of the other. After two hours they are
    /// the user's, and the tower's again once GitHub answers for them.
    #[test]
    fn with_nobody_to_go_by_a_pr_is_the_users_after_two_hours_and_the_towers_once_github_answers() {
        const MIN: u64 = 60_000;
        let (gh, prs, k) = mergeable("untold", 12, "abc");
        let k14 = another_unread(&gh, &prs, 14);
        for n in [12, 14] {
            std::fs::write(gh.with_file_name(format!("diff-{n}.fails")), "HTTP 502: Bad Gateway (https://api.github.com/repos/o/app/pulls/1)").unwrap();
        }
        let m = AutoMerger::new(prs.clone(), || true);
        let start = crate::history::now_ms();
        let look = |i: u64, answers: bool| {
            if answers {
                crate::prs::answered(prs.gh()); // (the release track's own question)
            }
            m.tick_at(start + i * 2 * MIN)
        };
        // With GitHub silent for everything there is nothing to decide, however long.
        let away = |from: &str, to: &str| [12, 14].iter().for_each(|n| std::fs::rename(gh.with_file_name(format!("pr-{n}{from}")), gh.with_file_name(format!("pr-{n}{to}"))).unwrap());
        away(".json", ".away");
        for i in 0..100 {
            look(i, false);
        }
        assert_eq!(card(&prs, &k), None);
        away(".away", ".json");
        let since = 100;
        let at = (since..since + 90).find(|i| {
            look(*i, true);
            card(&prs, &k).is_some()
        });
        let minutes = (at.expect("hidden for three hours") - since) * 2;
        assert!((110..=126).contains(&minutes), "after {minutes} minutes");
        let why = prs.get(&k).unwrap().auto.unwrap().why;
        assert!(why.starts_with("2 hours of trying, and ") && why.contains("so it may be GitHub"), "{why}");
        assert_eq!(merges(&gh), 0);
        // It is asked about again now and then; the other one's trouble goes on.
        std::fs::remove_file(gh.with_file_name("diff-12.fails")).unwrap();
        let from = at.unwrap() + 1;
        let merged = (from..from + 12).find_map(|i| look(i, true).first().cloned());
        assert_eq!(merged, Some(k));
        assert!(prs.get(&k14).unwrap().open());
    }

    /// Whom the tower asks about: one that was fine a short while ago, before one it knows nothing of.
    #[test]
    fn the_one_asked_about_is_one_that_was_fine() {
        const MIN: u64 = 60_000;
        let (gh, prs, k) = mergeable("ask-fine", 12, "abc");
        for n in [13, 14, 15] {
            merged_long_ago(&prs, &another_unread(&gh, &prs, n));
        }
        let m = AutoMerger::new(prs.clone(), || true);
        let now = crate::history::now_ms();
        let asked = || calls(&gh).lines().filter_map(|l| l.strip_prefix("pr diff ")).filter_map(|l| l.split(' ').next()?.parse::<u64>().ok()).collect::<Vec<_>>();
        m.heard(Part::Files, "o/app#13", now, true, now);
        m.heard(Part::Files, "o/app#15", now, false, now);
        // An hour later none of that is news any more.
        m.ask_another(Part::Files, &prs.get(&k).unwrap(), now + 60 * MIN);
        assert_eq!(asked(), [13]);
        // Not any more: then one never asked about, and the one that failed last.
        std::fs::write(gh.with_file_name("diff-13.fails"), "HTTP 502").unwrap();
        for i in 1..=3 {
            std::fs::write(gh.with_file_name(format!("diff-{}.fails", [14, 15, 13][i as usize - 1])), "HTTP 502").unwrap();
            m.ask_another(Part::Files, &prs.get(&k).unwrap(), now + (60 + 6 * i) * MIN);
        }
        assert_eq!(asked(), [13, 13, 14, 15]);
    }

    // ---- a dev that needs no repair any more, and what a plan declares ----

    /// The PR that takes #12 back, as `gh pr revert 12` makes it: `session`'s, or not known to the tower yet.
    fn revert_of_12(gh: &std::path::Path, prs: &Prs, n: u64, session: Option<&str>) -> String {
        serve(gh, n, "dev", &["src/Cart.tsx"], "r1");
        merges_as(gh, n, "c3");
        let f = gh.with_file_name(format!("pr-{n}.json"));
        std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace(&format!("\"feat-{n}\""), "\"revert-12-feat-12\"").replace(&format!("\"PR {n}\""), "\"Revert \\\"PR 12\\\" (#12)\"")).unwrap();
        std::fs::write(gh.with_file_name("list.json"), json!([{ "number": n, "headRefName": "revert-12-feat-12", "isCrossRepository": false }]).to_string()).unwrap();
        let k = format!("o/app#{n}");
        if let Some(t) = session {
            prs.found(&[("o/app".into(), n)], t, "web", Some("shop"), true);
            prs.report_check(&k, "It takes back o/app#12 and nothing else", "passed", "nothing added", t).unwrap();
            prs.reported_ago(&k, 60_000);
        }
        k
    }

    /// How often the tower closed PR `n`, and with which words.
    fn closed(gh: &std::path::Path, n: u64) -> Vec<String> {
        let start = format!("pr close {n} --repo o/app --comment ");
        calls(gh).lines().filter_map(|l| l.strip_prefix(&start).map(String::from)).collect()
    }

    /// The tower opened the revert, or the session did; then the deploy,
    /// started again, passes: #12 stays. The revert is closed with one
    /// sentence, and doesn't go in after that, opened again or not.
    #[test]
    fn a_revert_is_closed_once_dev_works_again_and_never_goes_in() {
        const MIN: u64 = 60_000;
        for by_its_session in [false, true] {
            let (gh, prs, m, said, d) = broken_dev(&format!("dev-heals-{by_its_session}"), by_its_session);
            let now = crate::history::now_ms();
            if by_its_session {
                assert!(m.tick_at(now + MIN).is_empty());
                revert_of_12(&gh, &prs, 30, Some("t7"));
                assert_eq!(d.holds(&prs.get("o/app#30").unwrap()), "", "while dev is broken it may go in");
            } else {
                serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
                merges_as(&gh, 30, "c3");
                std::fs::write(gh.with_file_name("revert-12"), "30").unwrap();
                assert!(m.tick_at(now + 2 * MIN).is_empty());
            }
            assert!(prs.get("o/app#30").unwrap().open() && closed(&gh, 30).is_empty());
            // The service is back: the deploy of the very same commit passes.
            dev_shows(&gh, &["c2", "c1"], &[("c2", true), ("c1", true)]);
            assert!(m.tick_at(now + 4 * MIN).is_empty());
            assert_eq!(closed(&gh, 30), ["Closed by the tower: #12 stays in dev, since dev works again with #12 in it."]);
            assert_eq!(prs.get("o/app#30").unwrap().state, "closed");
            assert_eq!(said.lock().unwrap().iter().filter(|s| s.contains("The tower closed o/app#30")).count(), 1, "{said:?}");
            // Somebody opens it again, and its reviewer, who started before that, agrees: the user's, and not closed twice.
            serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
            prs.poll("o/app#30");
            agreed(&prs, "o/app#30", 0);
            for i in 3..6 {
                assert!(m.tick_at(now + i * 2 * MIN).is_empty(), "a change that works was taken out of dev");
            }
            let pr = prs.get("o/app#30").unwrap();
            assert!(pr.open() && closed(&gh, 30).len() == 1);
            assert!(matches!(auto_path(&pr, true), Path::Yours(w) if w == "it reverts o/app#12, which stays: dev works again with #12 in it"), "{:?}", auto_path(&pr, true));
            assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w.starts_with("It reverts o/app#12, which stays")), "{:?}", crate::prs::gate(&pr).warnings);
        }
    }

    /// "Merge on, #12 is fine", or `tower dev ok`: the revert of #12 is
    /// closed, one that was on its way too, with GitHub silent at that look
    /// as well. GitHub refuses to close it: tried again, and not merged meanwhile.
    #[test]
    fn the_users_merge_on_closes_the_revert() {
        const MIN: u64 = 60_000;
        for (how, when, silent) in [("card", "open", false), ("card", "open", true), ("card", "later", false), ("tower dev ok", "open", false), ("tower dev ok", "later", false), ("tower dev ok", "refused", false)] {
            let name = format!("{how}, the revert {when}, GitHub silent: {silent}");
            let (gh, prs, q, d, id, said, now) = dev_card(&format!("dev-fine-{}-{when}-{silent}", how.len()), true);
            let open = || {
                revert_of_12(&gh, &prs, 30, Some("t50"));
                agreed(&prs, "o/app#30", 0);
            };
            if when != "later" {
                open();
            }
            if when == "refused" {
                std::fs::write(gh.with_file_name("close.fails"), "").unwrap();
            }
            if how == "card" { answers(&q, &id, json!({ "choice": 2 })) } else { drop(d.request("ok", "o/app", "a service was down", now).unwrap()) }
            if silent {
                std::fs::remove_file(gh.with_file_name("dev-runs.json")).unwrap();
            }
            let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d.clone());
            assert!(m.tick_at(now).is_empty(), "{name}");
            match when {
                "later" => open(),
                "refused" => {
                    assert!(prs.get("o/app#30").unwrap().open() && matches!(auto_path(&prs.get("o/app#30").unwrap(), true), Path::Yours(_)), "{name}");
                    std::fs::remove_file(gh.with_file_name("close.fails")).unwrap();
                }
                _ => {}
            }
            for i in 1..4 {
                assert!(m.tick_at(now + i * 2 * MIN).is_empty(), "{name}");
            }
            assert_eq!(prs.get("o/app#30").unwrap().state, "closed", "{name}");
            let why = if how == "card" { "the user answered \u{201c}Merge on, #12 is fine\u{201d}" } else { "what fails there needs no repair (a service was down)" };
            assert_eq!(closed(&gh, 30).last().unwrap(), &format!("Closed by the tower: #12 stays in dev, since {why}."), "{name}");
            assert_eq!(said.lock().unwrap().iter().filter(|s| s.contains("The tower closed o/app#30")).count(), 1, "{name}: {said:?}");
        }
    }

    /// One somebody opens hours after that is a wish, not a leftover: it
    /// isn't closed, and it isn't the tower's to merge.
    #[test]
    fn a_revert_opened_long_after_is_the_users() {
        const MIN: u64 = 60_000;
        let (gh, prs, _, d, _, _, now) = dev_card("dev-wish", true);
        d.request("ok", "o/app", "a service was down", now).unwrap();
        revert_of_12(&gh, &prs, 30, Some("t50"));
        prs.change("o/app#30", |p| {
            p.found_ms = now + 60 * MIN;
            true
        });
        agreed(&prs, "o/app#30", 0);
        let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d);
        assert!((61..64).all(|i| m.tick_at(now + i * MIN).is_empty()));
        let pr = prs.get("o/app#30").unwrap();
        assert!(pr.open() && closed(&gh, 30).is_empty());
        assert!(matches!(auto_path(&pr, true), Path::Yours(w) if w.contains("it reverts o/app#12, which stays") && w.contains("a service was down")));
    }

    /// A revert goes in only when a look right then says that dev is broken
    /// still: with GitHub silent it waits, though the tower remembers a break.
    #[test]
    fn a_revert_isnt_merged_while_github_says_nothing_of_dev() {
        const MIN: u64 = 60_000;
        let (gh, prs, m, _, _) = broken_dev("dev-revert-silent", true);
        let now = crate::history::now_ms();
        assert!(m.tick_at(now + MIN).is_empty());
        revert_of_12(&gh, &prs, 30, Some("t7"));
        agreed(&prs, "o/app#30", 0);
        let (runs, kept) = (gh.with_file_name("dev-runs.json"), gh.with_file_name("kept.json"));
        std::fs::rename(&runs, &kept).unwrap();
        assert!(m.tick_at(now + 2 * MIN).is_empty() && merges(&gh) == 1, "only #12 went in");
        std::fs::rename(&kept, &runs).unwrap();
        assert_eq!(m.tick_at(now + 4 * MIN), ["o/app#30"]);
    }

    /// The user's answer that comes while GitHub is asked for the merge: read once more right before it.
    #[test]
    fn an_answer_nobody_has_done_yet_holds_the_revert() {
        let (gh, prs, q, d, id, _, _) = dev_card("dev-answer-now", true);
        revert_of_12(&gh, &prs, 30, Some("t50"));
        let pr = prs.get("o/app#30").unwrap();
        assert_eq!((d.stays(&pr), d.holds(&pr).as_str()), (None, ""));
        answers(&q, &id, json!({ "choice": 2 }));
        assert!(d.stays(&pr).is_some_and(|w| w.contains("the user answered \u{201c}Merge on")));
        let (gh, prs, q, d, id, _, _) = dev_card("dev-answer-now-revert", true);
        revert_of_12(&gh, &prs, 30, Some("t50"));
        answers(&q, &id, json!({ "choice": 0 }));
        assert_eq!(d.stays(&prs.get("o/app#30").unwrap()), None);
    }

    /// Until the user has answered the card about the wider merging, and with
    /// the setting off, the tower tells nobody of a dev, and opens and closes nothing there.
    #[test]
    fn nothing_is_done_about_a_dev_before_the_users_answer() {
        const MIN: u64 = 60_000;
        for reach in [Reach::Asked { low_risk: true }, Reach::Asked { low_risk: false }, Reach::Off] {
            let (gh, prs, _, said, d) = broken_dev(&format!("dev-unasked-{}", format!("{reach:?}").len()), false);
            let m = AutoMerger::new(prs.clone(), move || reach).with_dev_watch(d.clone());
            revert_of_12(&gh, &prs, 30, None);
            std::fs::write(gh.with_file_name("revert-12"), "30").unwrap();
            let now = crate::history::now_ms();
            for i in 1..=70 {
                m.tick_at(now + 2 * i * MIN);
            }
            assert!(!calls(&gh).contains("pr revert") && !calls(&gh).contains("pr close") && said.lock().unwrap().is_empty(), "{reach:?}: {said:?}");
            // Answered with yes: from then on.
            let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d);
            std::fs::remove_file(gh.with_file_name("list.json")).unwrap();
            m.tick_at(now + 200 * MIN);
            assert_eq!(calls(&gh).matches("pr revert 12").count(), 1, "{reach:?}");
        }
    }

    /// Two merges broke a check each: both sessions hear of their own, and a
    /// repair of either goes in while the other is still broken.
    #[test]
    fn the_repairs_of_two_breaks_dont_wait_for_each_other() {
        const MIN: u64 = 60_000;
        let (gh, prs, _, said, d) = broken_dev("dev-two", true);
        let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d.clone());
        let now = crate::history::now_ms();
        // #13 went in on #12, by the tower, before either had an answer.
        let k = another(&gh, &prs, 13, "t13", "c3");
        prs.change(&k, |p| {
            (p.state, p.merged_by, p.merge_commit) = ("merged".into(), Some("tower".into()), "c3".into());
            (p.merged_ms, p.closed_ms) = (Some(now), Some(now));
            true
        });
        dev_shows(&gh, &["c3", "c2", "c1"], &[("c3", false), ("c2", false), ("c1", true)]);
        let f = gh.with_file_name("dev-runs.json");
        let mut runs: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        for (sha, end) in [("c3", "failure"), ("c2", "success")] {
            let mut r = runs["workflow_runs"][0].clone();
            (r["name"], r["workflow_id"], r["head_sha"], r["conclusion"]) = (json!("CI"), json!(8), json!(sha), json!(end));
            runs["workflow_runs"].as_array_mut().unwrap().push(r);
        }
        std::fs::write(&f, runs.to_string()).unwrap();
        assert!(m.tick_at(now + MIN).is_empty());
        let told = said.lock().unwrap().clone();
        assert!(told.len() == 2 && told.iter().any(|t| t.starts_with("t7: ") && t.contains("Deploy fails since #12")) && told.iter().any(|t| t.starts_with("t13: ") && t.contains("CI fails since #13")), "{told:?}");
        let other = another(&gh, &prs, 20, "t30", "c9");
        let fix = another(&gh, &prs, 21, "t13", "c4");
        prs.change(&fix, |p| {
            p.found_ms = now + 2 * MIN;
            true
        });
        assert_eq!(m.tick_at(now + 3 * MIN), [fix], "the other PR waits for both");
        assert_eq!(prs.get(&other).unwrap().dev_broken, "CI fails since #13 and Deploy fails since #12");
        assert_eq!(d.request("status", "", "", 1).unwrap()[0]["breaks"].as_array().unwrap().len(), 2);
        // That one of them needs no repair says nothing of the other: it has to be named.
        for which in ["o/app", "app", "o/app#14"] {
            let e = d.request("ok", which, "a flaky check", now + 3 * MIN).unwrap_err().to_string();
            assert!(e.contains("CI fails since #13 and Deploy fails since #12") && e.contains("tower dev ok"), "{which}: {e}");
        }
        let left = d.request("ok", "o/app#13", "a flaky check", now + 3 * MIN).unwrap();
        assert_eq!((left[0]["line"].as_str(), left[0]["works"].as_bool()), (Some("Deploy fails since #12"), Some(false)));
        revert_of_12(&gh, &prs, 30, Some("t7"));
        assert_eq!(d.stays(&prs.get("o/app#30").unwrap()), None, "#12's revert is still wanted");
    }

    /// #12 breaks another check later: the tower doesn't revert it over the
    /// user's word. When they then say to revert it, a new revert is opened
    /// and goes in, not the one it closed.
    #[test]
    fn a_kept_pr_is_reverted_only_on_the_users_newer_word() {
        const MIN: u64 = 60_000;
        let (gh, prs, q, d, id, said, now) = dev_card("dev-newer-word", true);
        // (One it couldn't open, before the card.)
        let reverts = || calls(&gh).matches("pr revert").count();
        let before = reverts();
        revert_of_12(&gh, &prs, 30, Some("t50"));
        agreed(&prs, "o/app#30", 0);
        answers(&q, &id, json!({ "choice": 2 }));
        let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d.clone());
        assert!(m.tick_at(now).is_empty() && prs.get("o/app#30").unwrap().state == "closed");
        // (GitHub's list still has it as open: it isn't taken up again.)
        // (Hours later. The queue's clock is the real one, and the same card within half an hour of its answer is none.)
        let (q, after) = queue(&gh, "decisions-later.json", &said);
        let d = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health-2.json"), after, |_| None);
        let m = AutoMerger::new(prs.clone(), || true).with_dev_watch(d);
        // A check that passed before #12 and fails with it, for the first time now.
        let f = gh.with_file_name("dev-runs.json");
        let mut runs: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        for (sha, end) in [("c2", "failure"), ("c1", "success")] {
            let mut r = runs["workflow_runs"][0].clone();
            (r["name"], r["workflow_id"], r["head_sha"], r["conclusion"]) = (json!("CI"), json!(8), json!(sha), json!(end));
            runs["workflow_runs"].as_array_mut().unwrap().push(r);
        }
        std::fs::write(&f, runs.to_string()).unwrap();
        for i in 1..=65 {
            assert!(m.tick_at(now + i * 2 * MIN).is_empty());
        }
        assert!(said.lock().unwrap().iter().any(|s| s.contains("CI fails since #12") && s.contains("It isn't reverted: the user answered")), "{said:?}");
        assert_eq!(reverts(), before);
        let card = dev_cards(&q).pop().expect("a second card");
        serve(&gh, 31, "dev", &["src/Cart.tsx"], "r2");
        merges_as(&gh, 31, "c4");
        std::fs::write(gh.with_file_name("revert-12"), "31").unwrap();
        answers(&q, &card.id, json!({ "choice": 0 }));
        assert!(m.tick_at(now + 132 * MIN).is_empty());
        assert_eq!(reverts(), before + 1, "a new one");
        agreed(&prs, "o/app#31", 0);
        assert_eq!(m.tick_at(now + 134 * MIN), ["o/app#31"]);
    }

    /// Its session's repair goes in at minute 44, or at minute 100 after a
    /// longer review, and its deploy still runs: nothing is reverted under
    /// it. When no result comes in 45 minutes, its space's tower looks.
    #[test]
    fn no_revert_while_a_repair_is_deploying() {
        const MIN: u64 = 60_000;
        for at in [44, 100] {
            let (gh, prs, m, said, d) = broken_dev(&format!("dev-repair-{at}"), true);
            let now = crate::history::now_ms();
            for i in 1..=20 {
                d.tick(now + i * MIN);
            }
            let fix = another(&gh, &prs, 21, "t7", "c3");
            // (Opened after the break: the test's clock runs ahead of the store's.)
            prs.change(&fix, |p| {
                p.found_ms = now + 20 * MIN;
                p.review.as_mut().unwrap().status = "reviewing".into();
                true
            });
            for i in 21..at {
                d.tick(now + i * MIN);
            }
            // The session opened a revert as well, to be safe, and it is agreed on.
            revert_of_12(&gh, &prs, 30, Some("t7"));
            std::fs::write(gh.with_file_name("revert-12"), "31").unwrap();
            agreed(&prs, &fix, 0);
            assert_eq!(m.tick_at(now + at * MIN), [fix.clone()]);
            // (Merged now, by the test's clock.)
            prs.change(&fix, |p| {
                p.merged_ms = Some(now + at * MIN);
                p.closed_ms = p.merged_ms;
                true
            });
            // Not deployed yet: GitHub shows the commit, and no result for it.
            dev_shows(&gh, &["c3", "c2", "c1"], &[("c2", false), ("c1", true)]);
            d.tick(now + (at + 1) * MIN);
            assert_eq!(d.holds(&prs.get("o/app#30").unwrap()), "Deploy fails since #12, o/app#21 is in, and no check has said yet whether it helped");
            agreed(&prs, "o/app#30", 0);
            assert!(m.tick_at(now + (at + 2) * MIN).is_empty(), "the revert, over a repair that may have helped");
            // (Given up again: nothing is open any more.)
            prs.change("o/app#30", |p| {
                p.state = "closed".into();
                true
            });
            let handed = || said.lock().unwrap().iter().filter(|s| s.starts_with("tower: ") && s.contains("o/app#21 is in, and 45 minutes later no check has said whether it helped")).count();
            for i in 3..=44 {
                d.tick(now + (at + i) * MIN);
            }
            assert_eq!(handed(), 0, "{said:?}");
            for i in 45..=60 {
                d.tick(now + (at + i) * MIN);
            }
            assert_eq!((handed(), calls(&gh).matches("pr revert 12").count()), (1, 0), "at minute {at}: {said:?}");
        }
    }

    /// The nightly run, end to end: it passed at the merge's commit, and
    /// fails there the night after. Or the same run started again fails:
    /// GitHub shows only that last try, and the tower remembers the pass.
    #[test]
    fn a_later_failure_doesnt_revert_what_the_check_passed_with() {
        const MIN: u64 = 60_000;
        for again in [false, true] {
            let (gh, prs, _, said, _) = broken_dev(&format!("dev-nightly-{again}"), false);
            let d = super::super::dev_watch::DevWatch::open(prs.clone(), gh.with_file_name("dev-health-9.json"), aftercare(Arc::new(std::sync::Mutex::new(OnDev::NotYet)), said.clone(), false), |_| None);
            let run = |sha: &str, ok: bool, day: u32| json!({ "name": "Nightly e2e", "path": ".github/workflows/nightly.yml", "event": "schedule", "workflow_id": 9, "head_branch": "dev", "head_sha": sha, "status": "completed", "conclusion": if ok { "success" } else { "failure" }, "html_url": "https://github.com/o/app/actions/runs/9", "updated_at": format!("2026-12-{day:02}T02:00:00Z") });
            let show = |runs: Vec<Value>| std::fs::write(gh.with_file_name("dev-runs.json"), json!({ "workflow_runs": runs }).to_string()).unwrap();
            serve(&gh, 30, "dev", &["src/Cart.tsx"], "r1");
            std::fs::write(gh.with_file_name("revert-12"), "30").unwrap();
            let now = crate::history::now_ms();
            show(vec![run("c2", true, 21), run("c1", true, 20)]);
            d.tick(now + MIN);
            let after = if again { vec![run("c2", false, 21), run("c1", true, 20)] } else { vec![run("c2", false, 22), run("c2", true, 21), run("c1", true, 20)] };
            show(after);
            // (Another start of the daemon knows it still.)
            let d = d.again();
            for i in 2..=5 {
                d.tick(now + i * MIN);
            }
            assert_eq!(calls(&gh).matches("pr revert 12").count(), 0, "started again: {again}");
            assert_eq!(d.request("status", "", "", 1).unwrap()[0]["works"], true);
        }
    }

    /// Said in a sentence that names a second danger first: money and
    /// deleted data stay the user's, whatever its reviewer says of the first.
    #[test]
    fn what_a_plan_declares_counts_under_every_kind_it_names() {
        let (_, prs, k) = ready("plan-kinds", 12, &["src/Cart.tsx"]);
        // What the reviewer can say of each flag: that it isn't so, or that it may go in.
        let rule = |s: &prscore::Score, clear: bool| {
            prs.change(&k, |p| {
                p.score = Some(prscore::Score { sha: p.head_sha.clone(), ..s.clone() });
                p.rulings.clear();
                true
            });
            assert!(matches!(auto_path(&prs.get(&k).unwrap(), true), Path::Yours(_)), "nothing said of it: {:?}", s.reasons);
            for kind in &s.flags {
                let word = if clear { "clear" } else { into_dev::vouch(kind).unwrap_or("real") };
                let _ = prs.rule(&k, &format!("{kind} {word} I read handler() in src/orders/job.ts, the merge changes nothing outside dev"), "t9");
            }
            auto_path(&prs.get(&k).unwrap(), true)
        };
        let plan = |items: &[&str], migration: bool| prscore::score(&prscore::Evidence { title: "Orders".into(), migration, escalate: items.iter().map(|x| x.to_string()).collect(), ..Default::default() });
        for item in [
            "an AWS Lambda that purges orders older than a year",
            "a deploy script that deletes all test orders",
            "a new SQS queue on AWS for Stripe refunds",
            "login: hard delete of accounts on logout",
            "a rollout that overwrites the saved addresses",
        ] {
            let s = plan(&[item], false);
            assert_eq!(s.flags.len(), 2, "{item}: {:?}", s.flags);
            for clear in [true, false] {
                assert!(matches!(rule(&s, clear), Path::Yours(_)), "{item}, cleared: {clear}");
            }
        }
        // Every item is said, also two of one kind, and one of a kind the plan declares anyway.
        for (items, migration) in [(["a new AWS queue for dev", "AWS: the DNS entry of the live shop"], false), (["a new font licence", "a new partner sees the roadmap"], false), (["a migration of the carts", "a backfill of the totals"], true)] {
            let s = plan(&items, migration);
            assert!(s.flags.len() == 1 && items.iter().all(|i| s.reasons[0].contains(i)), "{:?}", s.reasons);
        }
        // Words only a plan's item is searched for: a title that says them flags nothing.
        for (item, kind) in [("raises the price of the Pro plan", "money"), ("a live test that costs about 5 euros", "money"), ("erases orders older than a year", "data"), ("new certificates for the partner", "secrets")] {
            let s = plan(&[item], false);
            assert_eq!(s.flags, [kind], "{item}");
            assert_eq!(prscore::real_score(item, &[]).flags, Vec::<String>::new(), "{item}, as a title");
            for clear in [true, false] {
                assert!(matches!(rule(&s, clear), Path::Yours(_)), "{item}, cleared: {clear}");
            }
        }
        // Mails and messages that go to customers are the user's; one that isn't to them, or no message at all, isn't.
        for (item, theirs) in [
            ("the wording of the welcome mail", true),
            ("notifies subscribers when a price they follow drops", true),
            ("mails every shop a summary on Mondays", true),
            ("an SMS on every login", true),
            ("one more model call for each message", false),
            ("the user's email address is shown in the header", false),
            ("the support team is told in its own channel", false),
            ("a new message queue for the worker", false),
            ("no mails are sent on dev", false),
        ] {
            assert_eq!(plan(&[item], false).flags.contains(&"customers".to_string()), theirs, "{item}: {:?}", plan(&[item], false).flags);
        }
        // Words that say one of these only now and then are its reviewer's to judge.
        for item in ["removes the off switch of the old editor", "answers may have 1,500 output tokens instead of 900"] {
            assert_eq!(plan(&[item], false).flags, ["escalate"], "{item}");
        }
    }

    /// A PR whose plan put `items` on its escalate list, agreed on, into `base`.
    fn escalated(tag: &str, items: &[&str], base: &str) -> (Prs, String) {
        let (_, prs, k) = ready(tag, 12, &["src/Cart.tsx"]);
        let s = prscore::score(&prscore::Evidence { title: "Orders".into(), escalate: items.iter().map(|x| x.to_string()).collect(), ..Default::default() });
        prs.change(&k, |p| {
            p.score = Some(prscore::Score { sha: p.head_sha.clone(), ..s.clone() });
            p.rulings.clear();
            p.base = base.into();
            p.review.as_mut().unwrap().base = base.into();
            true
        });
        (prs, k)
    }

    const FONT: &str = "a new font licence: the font is free for any use, and nobody outside sees dev";
    const ROADMAP: &str = "a new partner sees the roadmap: only the page's layout changes here, who may open it stays as it is";

    /// (Edge 1.) Into dev the reviewer's word is enough. Into main it decides
    /// nothing, and the PR still carries every item of the list, for whoever judges that merge.
    #[test]
    fn an_escalated_item_a_reviewer_let_through_is_the_users_again_beyond_dev() {
        let items = ["a new font licence", "raises the price of the Pro plan"];
        for (base, goes) in [("dev", true), ("main", false), ("prod", false)] {
            let (prs, k) = escalated(&format!("edge-base-{base}"), &items[..1], base);
            prs.rule(&k, &format!("escalate checked {FONT}"), "t9").unwrap();
            assert_eq!(auto_path(&prs.get(&k).unwrap(), true) == Path::Ready, goes, "into {base}");
        }
        let (prs, k) = escalated("edge-items", &items, "dev");
        prs.rule(&k, &format!("escalate checked {FONT}"), "t9").unwrap();
        assert_eq!(prs.get(&k).unwrap().score.unwrap().escalate, items);
        // Read again at a later commit: the items stay with it.
        let s = prs.get(&k).unwrap().score.unwrap();
        let real = prscore::real_score("Orders", &["src/a.ts".into()]);
        assert_eq!(prscore::combine(Some(&s), &real, "h2").escalate, items);
        assert_eq!((prscore::union(&s, &real).escalate, prscore::union(&real, &s).escalate), (s.escalate.clone(), s.escalate));
    }

    /// (Edge 2.) A line for each item, by its words, that says why; in doubt
    /// it is the user's. The lines are on the PR and in the merge's record.
    #[test]
    fn a_reviewer_lets_an_escalated_item_through_only_with_a_line_of_its_own() {
        let (prs, k) = escalated("edge-lines", &["a new font licence", "a new partner sees the roadmap"], "dev");
        let path = || auto_path(&prs.get(&k).unwrap(), true);
        let task = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
        for word in ["a new font licence: <why", "a new partner sees the roadmap: <why", "money, customers, data, access, law", "in doubt", "approval on the PR"] {
            assert!(task.contains(word), "{word}: {task}");
        }
        for (said, why) in [
            (FONT.to_string(), "no line on \u{201c}a new partner sees the roadmap\u{201d}"),
            ("I looked at both and neither is a problem for dev".into(), "no line on"),
            (format!("{FONT} | a new partner sees the roadmap: fine"), "doesn't say why"),
            // The command as it was given, not filled in.
            (format!("{FONT} | a new partner sees the roadmap: <why it is none of these>"), "doesn't say why"),
            (format!("{FONT} | a new partner sees the roadmap: probably only the layout, the rights stay"), "in doubt it is the user's"),
        ] {
            for word in ["checked", "clear"] {
                let e = prs.rule(&k, &format!("escalate {word} {said}"), "t9").unwrap_err().to_string();
                assert!(e.contains(why) && e.contains("escalate real"), "{e}");
                assert!(matches!(path(), Path::Yours(_)), "{said}");
            }
        }
        for sep in [" | ", "; ", "\n"] {
            prs.rule(&k, &format!("escalate checked {ROADMAP}{sep}{}", FONT.replace("a new font licence", "\u{201c}A new font licence\u{201d}")), "t9").unwrap();
            assert_eq!(path(), Path::Ready);
        }
        // One of them is what its plan feared: the user's, with the reviewer's words.
        let agreed_on = prs.get(&k).unwrap().rulings;
        prs.rule(&k, "escalate real the partner sees what every customer pays", "t9").unwrap();
        assert!(matches!(path(), Path::Yours(w) if w.contains("confirmed by its reviewer: the partner sees what every customer pays")), "{:?}", path());
        prs.change(&k, |p| {
            p.rulings = agreed_on;
            true
        });
        let pr = prs.get(&k).unwrap();
        let (warnings, record) = (crate::prs::gate(&pr).warnings.join("\n"), merged_why(&pr));
        for line in [FONT, ROADMAP] {
            let (item, why) = line.split_once(": ").unwrap();
            assert!(pr.rulings[0].lines.contains(&into_dev::Line { item: item.into(), why: why.into() }), "{:?}", pr.rulings);
            for place in [&warnings, &record] {
                assert!(place.contains(item) && place.contains(why), "{place}");
            }
        }
        // The plan was changed and brings one more: nobody has a line on it.
        prs.change(&k, |p| {
            p.score.as_mut().unwrap().escalate.push("a new supplier for the maps".into());
            true
        });
        assert!(matches!(path(), Path::Yours(w) if w.contains("no line on \u{201c}a new supplier for the maps\u{201d}")));
        // Kept before the items were: nobody can have a line on them.
        prs.change(&k, |p| {
            p.score.as_mut().unwrap().escalate.clear();
            true
        });
        assert!(matches!(path(), Path::Yours(_)) && prs.rule(&k, &format!("escalate checked {FONT}"), "t9").is_err());
    }

    /// (Edge 3.) What the tower knows (money, prices, deleting, secrets, a
    /// migration) never reaches the reviewer's judgement, alone or beside an item that does.
    #[test]
    fn an_escalated_item_in_words_the_tower_knows_is_the_users_whatever_its_reviewer_says() {
        for (item, kind) in [("raises the price of the Pro plan", "money"), ("charges cards in live mode", "money"), ("deletes the old carts", "data"), ("a new api key for the partner", "secrets"), ("a backfill of the totals", "migration"), ("sends an email to every customer", "customers"), ("customers get a push when their order ships", "customers"), ("the checkout goes to live payments", "money")] {
            for items in [vec![item], vec!["a new font licence", item]] {
                let (prs, k) = escalated(&format!("edge-known-{kind}-{}-{}", item.len(), items.len()), &items, "dev");
                let asked = into_dev::rule_lines(&prs.get(&k).unwrap(), "tower");
                assert!(!asked.contains(item), "its reviewer isn't asked: {asked}");
                let _ = prs.rule(&k, &format!("escalate checked {FONT} | {item}: it changes nothing for anybody outside dev"), "t9");
                for word in ["clear", "checked", "dev-only"] {
                    assert!(prs.rule(&k, &format!("{kind} {word} I read handler() in src/orders/job.ts, it changes nothing outside dev"), "t9").is_err(), "{item}: {word}");
                }
                assert!(matches!(auto_path(&prs.get(&k).unwrap(), true), Path::Yours(w) if w.contains(item)), "{item}");
            }
        }
    }

    /// What the phone gets of a PR that waits: it reads the merge's warnings, not every field.
    #[test]
    fn a_hold_and_a_check_that_is_gone_are_among_the_merges_warnings() {
        let (_, prs, k) = ready("gate-hold", 12, &["src/Cart.tsx"]);
        let warnings = || crate::prs::gate(&prs.get(&k).unwrap()).warnings;
        assert_eq!(warnings(), Vec::<String>::new());
        prs.set_held(&k, Some(into_dev::Held { words: "not before Monday".into(), by: "mac".into(), at_ms: 1, card: true }));
        prs.change(&k, |p| {
            p.had = Some(crate::prs::Had { sha: p.head_sha.clone(), names: vec!["CI".into()], gone: vec!["CI".into()], since_ms: 1, late: true });
            true
        });
        assert_eq!(warnings(), ["You put it on hold: \u{201c}not before Monday\u{201d}.", "A check it had is gone: CI."]);
        // Of another commit, or once it is merged, neither says anything.
        prs.change(&k, |p| {
            (p.head_sha, p.held) = ("h2".into(), None);
            true
        });
        assert!(!warnings().iter().any(|w| w.contains("gone") || w.contains("hold")), "{:?}", warnings());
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

    /// GitHub refuses the diff of a PR over 300 files, at every try: it is the
    /// user's with that reason, nothing is asked again at that commit, and a
    /// smaller one pushed later is the tower's again. Any other failure is tried again.
    #[test]
    fn a_pr_too_large_for_a_diff_is_the_users_until_it_is_smaller() {
        let (gh, prs, k) = ready("diff-406", 12, &["src/Cart.tsx"]);
        let script = std::fs::read_to_string(&gh).unwrap();
        let first = script.find('\n').unwrap() + 1;
        let fails = |with: &str| std::fs::write(&gh, format!("{}case \"$*\" in \"pr diff\"*) echo \"$*\" >> \"$0.diffs\"; echo \"{with}\" >&2; exit 1;; esac\n{}", &script[..first], &script[first..])).unwrap();
        let asked = || std::fs::read_to_string(format!("{}.diffs", gh.display())).unwrap_or_default().lines().count();
        let m = AutoMerger::new(prs.clone(), || true);
        fails("could not find pull request diff: HTTP 406: Sorry, the diff exceeded the maximum number of files (300). (https://api.github.com/repos/o/app/pulls/12) PullRequest.diff too_large");
        github_says(&gh, |v| v["headRefOid"] = json!("h2"));
        prs.poll(&k);
        agreed(&prs, &k, 0);
        assert!((0..3).all(|_| m.tick().is_empty()));
        assert_eq!(asked(), 1, "it stays so at that commit");
        let pr = prs.get(&k).unwrap();
        for said in [format!("{:?}", prscore::auto_path(&pr, true)), crate::prs::gate(&pr).warnings.join("\n")] {
            assert!(said.contains("GitHub gives no diff of a change that large"), "{said}");
        }
        assert!(pr.impact.as_ref().unwrap().line().starts_with("Not searched for who depends on it"));
        assert_eq!(prscore::for_the_user(std::slice::from_ref(&pr), true).iter().filter(|p| p.waiting).count(), 1);
        assert!(prs.rule(&k, "unlisted clear I read all of it in the checkout", "t9").is_err());
        // Found at that size: the same, from the start.
        assert!(crate::impact::of_pr(&gh, "o/app", 12, "h2", &[]).unwrap().too_large);
        // GitHub is only down: tried again at the next look.
        fails("HTTP 502: Bad Gateway");
        github_says(&gh, |v| v["headRefOid"] = json!("h3"));
        prs.poll(&k);
        agreed(&prs, &k, 0);
        let before = asked();
        assert!((0..3).all(|_| m.tick().is_empty()) && asked() >= before + 3);
        std::fs::write(&gh, &script).unwrap();
        assert_eq!(m.tick(), [k]);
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
                let script = std::fs::read_to_string(&gh).unwrap();
                let first = script.find('\n').unwrap() + 1;
                std::fs::write(&gh, format!("{}case \"$*\" in \"pr diff\"*) echo \"the diff exceeded the maximum number of files (300)\" >&2; exit 1;; esac\n{}", &script[..first], &script[first..])).unwrap();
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

    /// GitHub answers for the PR itself, and for four hours never for what `broken` breaks. Once it is the
    /// user's its card stays, rather than coming and going; with the answer there it is merged.
    /// How often the card came, its minutes, and what it said.
    fn comes_and_goes(name: &str, broken: impl Fn(&std::path::Path), mended: impl Fn(&std::path::Path)) -> (usize, usize, String) {
        let (gh, prs, k) = mergeable(name, 12, "abc");
        serve(&gh, 16, "main", &["src/Menu.tsx"], "m16");
        prs.found(&[("o/app".into(), 16)], "t8", "menu", Some("menu"), true);
        broken(&gh);
        let m = AutoMerger::new(prs.clone(), || true);
        let start = crate::history::now_ms();
        let (mut shown, mut came, mut was, mut why) = (0, 0, false, String::new());
        for i in 0..4 * 60 {
            crate::prs::answered(prs.gh());
            m.tick_at(start + i * 60_000);
            let c = card(&prs, &k);
            if c.is_some() {
                why = prs.get(&k).unwrap().auto.unwrap().why;
            }
            shown += usize::from(c.is_some());
            came += usize::from(c.is_some() && !was);
            was = c.is_some();
        }
        assert_eq!(merges(&gh), 0);
        mended(&gh);
        for i in 0..12 {
            crate::prs::answered(prs.gh());
            m.tick_at(start + (4 * 60 + i) * 60_000);
        }
        assert_eq!((merges(&gh), card(&prs, &k)), (1, None), "GitHub answers again");
        (came, shown, why)
    }

    #[test]
    fn a_repo_github_says_nothing_of_leaves_one_card_that_stays() {
        // Its main branch; and, with dev as that one, which branches it has.
        let repo = |gh: &std::path::Path, what: &str| std::fs::write(gh.with_file_name("repo.json"), what).unwrap();
        let of = |main: &str| json!({ "viewerDefaultMergeMethod": "SQUASH", "defaultBranchRef": { "name": main } }).to_string();
        let a = comes_and_goes("silent-repo", |gh| repo(gh, "{}"), |gh| repo(gh, &of("main")));
        assert!(a.0 == 1 && a.1 > 3 * 60 && a.2.contains("main branch"), "{a:?}");
        let fails = |gh: &std::path::Path| gh.with_file_name("branches.json");
        let a = comes_and_goes(
            "silent-branches",
            |gh| {
                repo(gh, &of("dev"));
                let _ = std::fs::remove_file(fails(gh));
            },
            |gh| std::fs::write(fails(gh), json!({ "data": { "repository": { "main": { "name": "main" } } } }).to_string()).unwrap(),
        );
        assert!(a.0 == 1 && a.1 > 3 * 60 && a.2.contains("which branches"), "{a:?}");
    }

    #[test]
    fn a_diff_github_never_gives_leaves_one_card_that_stays() {
        let fails = |gh: &std::path::Path| gh.with_file_name("diff-12.fails");
        let a = comes_and_goes("silent-diff", |gh| std::fs::write(fails(gh), "HTTP 502: Bad Gateway").unwrap(), |gh| std::fs::remove_file(fails(gh)).unwrap());
        assert_eq!(a.0, 1, "{a:?}");
    }

    /// Four hours of looks, GitHub silent only about the dev a revert goes
    /// into, or about the PR another goes in with: one card, that stays.
    #[test]
    fn silence_about_dev_or_a_partner_leaves_one_card_that_stays() {
        let flips = |gh: &std::path::Path, prs: &Prs, m: &AutoMerger, k: &str| {
            let start = crate::history::now_ms() + 2 * 60_000;
            let (mut came, mut was, mut why) = (0, false, vec![]);
            for i in 0..4 * 60 {
                crate::prs::answered(gh);
                m.tick_at(start + i * 60_000);
                let c = card(prs, k);
                came += usize::from(c.is_some() && !was);
                was = c.is_some();
                if let Some(c) = c.filter(|c| why.last() != Some(c)) {
                    why.push(c);
                }
            }
            (came, was, why)
        };
        let (gh, prs, m, _, _) = broken_dev("silent-dev", true);
        assert!(m.tick_at(crate::history::now_ms() + 60_000).is_empty());
        let k = revert_of_12(&gh, &prs, 30, Some("t7"));
        agreed(&prs, &k, 0);
        std::fs::remove_file(gh.with_file_name("dev-runs.json")).unwrap();
        let a = flips(&gh, &prs, &m, &k);
        assert_eq!((a.0, a.1), (1, true), "dev: {a:?}");
        let (gh, prs, m) = breaking_pair("silent-partner");
        adapted(&prs, "o/app#13", "shop-web is adapted in #13, tsc passes there").unwrap();
        std::fs::remove_file(gh.with_file_name("pr-13.json")).unwrap();
        let a = flips(&gh, &prs, &m, "o/app#12");
        assert_eq!((a.0, a.1), (1, true), "partner: {a:?}");
    }

    /// The whole way: its session's own revert goes in at minute 40, its deploy runs.
    #[test]
    fn its_sessions_own_revert_is_in_and_the_tower_opens_no_second() {
        const MIN: u64 = 60_000;
        let (gh, prs, m, _, d) = broken_dev("own-revert", true);
        let now = crate::history::now_ms();
        for i in 1..=10 {
            d.tick(now + i * MIN);
        }
        revert_of_12(&gh, &prs, 30, Some("t7"));
        for i in 11..40 {
            d.tick(now + i * MIN);
        }
        agreed(&prs, "o/app#30", 0);
        assert_eq!(m.tick_at(now + 40 * MIN), ["o/app#30"]);
        prs.change("o/app#30", |p| {
            p.merged_ms = Some(now + 40 * MIN);
            p.closed_ms = p.merged_ms;
            true
        });
        std::fs::write(gh.with_file_name("list.json"), "[]").unwrap();
        serve(&gh, 31, "dev", &["src/Cart.tsx"], "r2");
        std::fs::write(gh.with_file_name("revert-12"), "31").unwrap();
        dev_shows(&gh, &["c3", "c2", "c1"], &[("c2", false), ("c1", true)]);
        for i in 41..=52 {
            m.tick_at(now + i * MIN);
        }
        assert_eq!(calls(&gh).matches("pr revert 12").count(), 0);
    }

    /// The user's own words that begin like one of the answers.
    #[test]
    fn the_users_own_words_that_begin_like_an_answer_are_none() {
        let mut bad = vec![];
        for (words, but) in [("Merge on Monday, first find out what broke it", "works"), ("Revert PR 12 only if Jo can't repair it today", "revert"), ("Merge on, #12 is fine", "")] {
            let (gh, _, q, d, id, _, now) = dev_card(&format!("own-words-{}", words.len()), true);
            let before = calls(&gh).matches("pr revert").count();
            answers(&q, &id, json!({ "other": words }));
            d.tick(now);
            d.tick(now + 2 * 60_000);
            let s = d.request("status", "", "", 1).unwrap();
            let reverts = calls(&gh).matches("pr revert").count() - before;
            if but == "works" && s[0]["works"] == true || but == "revert" && reverts > 0 {
                bad.push(words);
            }
        }
        assert!(bad.is_empty(), "taken for an answer they aren't: {bad:?}");
    }
}
