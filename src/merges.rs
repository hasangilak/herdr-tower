//! "Merge all N" on a merge card: the tower merges the card's pull
//! requests in order, by itself, once the user confirmed the whole chain
//! (`daemon::merges` runs it, a look every `POLL_MS`).
//!
//! - **In turn.** One at a time, in the card's order: the next one starts
//!   only once the one before has landed (GitHub says merged).
//! - **Waiting is not failing.** Right after a merge GitHub works out again
//!   whether the next one merges cleanly (`mergeable` UNKNOWN), and its
//!   checks may run: both are waited for (`RECOMPUTE_MS`, `CHECKS_MS`).
//! - **Fixed by its session.** One that fell behind its base (the repo
//!   wants branches up to date) or now conflicts with it: its session is
//!   asked, once, to bring the branch up to date or resolve the conflicts
//!   and push (one with no session left that only fell behind is updated on
//!   GitHub, `gh pr update-branch`). Checks that fail are its to fix too,
//!   once; ones that never ran are nobody's to fix (`crate::failed`), and
//!   it comes back to the user with why. Its push is waited for (`FIX_MS`), then its checks, then it is
//!   merged: the rest of the chain is never put back to the user for it.
//! - **Back to the user, once.** Only what can't be fixed: checks that
//!   still fail after its fix, conflicts still there after it, a draft, a
//!   rule of GitHub's (a required review), a merge GitHub refuses, or a wait
//!   that ran out. The chain stops there; the PRs after it stay on the card.
//! - **What the card showed.** The press names each PR with the commit and
//!   the base its card showed (`Shown`). One that is another by then
//!   (`unseen`) was never confirmed: the chain stops there.
//! - **What comes after the press** is part of seeing the merge through, as
//!   long as it brings nothing the card didn't show (`weigh`): a new guarded
//!   file (a migration, auth, …) or a new break comes back to the user, the
//!   chain's own fix too. Where a review is on, a commit nobody asked for
//!   needs the reviewer's word, and the chain's own fix waits for it. The
//!   same change on a newer base needs none of that, nor does what the chain
//!   itself merged into the PR's branch (`grew`). Another base comes back
//!   (`moved`), but for the one GitHub gives a PR when the PR it was stacked
//!   on lands.
//! - **Not into the branch of a PR that is in** (`stays_behind`): a PR
//!   stacked on another of its chain waits until GitHub has moved it on
//!   (`MOVE_MS`), else it comes back, and one somebody merged there isn't
//!   called merged. One on its own goes where the card said.
//! - Merging is still the user's: they confirmed this chain, and a PR is
//!   merged only when its checks pass. Never `--admin`, always pinned to the
//!   head looked at.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::fixes::BUSY;
use crate::prs::{Pr, Refusal};
use crate::reopen::GRACE_MS;

/// How often the PR in turn is looked at.
pub const POLL_MS: u64 = 15_000;
/// GitHub working out whether it merges cleanly, waited for this long.
pub const RECOMPUTE_MS: u64 = 15 * 60_000;
/// Its checks running, waited for this long.
pub const CHECKS_MS: u64 = 45 * 60_000;
/// Its session updating it, waited for this long.
pub const FIX_MS: u64 = 60 * 60_000;
/// What a chain waits for once its session pushed the fix it was asked for.
const REVIEWING: &str = "its reviewer is looking at its session's fix";
/// GitHub moving a stacked PR on once the one below it landed, waited for this long.
pub const MOVE_MS: u64 = 5 * 60_000;
/// Reading what its failed checks did, waited for this long: the tower waits
/// for the others that still run first (`failed::OTHERS_MS`).
const READ_MS: u64 = crate::failed::OTHERS_MS + 2 * 60_000;
const READING: &str = "the tower is reading why its checks failed";
/// A merge GitHub refuses for a reason the next look doesn't explain: tried this often.
const MERGE_TRIES: u32 = 3;

/// Where one PR of a chain stands.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "step", content = "why")]
pub enum Step {
    /// Its turn hasn't come.
    #[default]
    Queued,
    /// Its turn: waiting for GitHub or its checks (why).
    Waiting(String),
    Merging,
    /// Its session (or GitHub) is bringing it up to date, or fixing it (what).
    Fixing(String),
    Merged,
    /// It was closed meanwhile: passed over.
    Skipped(String),
    /// It can't be merged without the user (why): the chain stops here.
    Back(String),
}

impl Step {
    /// It is behind the chain: merged, or passed over.
    pub fn done(&self) -> bool {
        matches!(self, Step::Merged | Step::Skipped(_))
    }

    /// A line for the card.
    pub fn line(&self) -> String {
        match self {
            Step::Queued => "next".into(),
            Step::Waiting(why) | Step::Fixing(why) => why.clone(),
            Step::Merging => "merging…".into(),
            Step::Merged => "merged".into(),
            Step::Skipped(why) => format!("passed over: {why}"),
            Step::Back(why) => format!("back to you: {why}"),
        }
    }
}

/// One PR of a chain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// `owner/repo#n`.
    pub key: String,
    pub number: u64,
    /// The branch it goes into, as the user confirmed it (`moved`: where that leads by now).
    pub base: String,
    /// Its own branch: one stacked on it moves to `base` when it lands.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    pub step: Step,
    /// When its step began: its waits are counted from here.
    pub since_ms: u64,
    /// What it was asked to fix, once (`behind`, `conflicts`, `checks`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// Its head commit when the fix was asked for: a new one is its push.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub head_asked: String,
    /// The session asked for it (empty: GitHub does it), and the message while it waits for that.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<u64>,
    /// Since when its session has been gone, with nothing pushed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gone_ms: Option<u64>,
    /// What the user hadn't seen of it when they pressed (`unseen`): the chain stops there.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unseen: String,
    /// Its head commit as the card showed it (empty: not known, nothing to weigh).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub seen: String,
    /// The head its branch has since, by what the chain itself merged into it (`grew`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub grown: String,
    /// The commit the chain's own merge of it made.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub made: String,
    /// Its reviewer had agreed to that commit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub agreed: bool,
    /// The newer head whose changes were weighed, and whether they are others than the card's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub weighed: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub changed: bool,
    /// Merges GitHub refused that the next look didn't explain.
    #[serde(skip_serializing_if = "is_zero")]
    pub refused: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Link {
    /// Its newest head commit with nothing in it but what the card showed.
    pub fn known(&self) -> &str {
        if self.grown.is_empty() { &self.seen } else { &self.grown }
    }
}

/// What a merge card showed of its PRs when its button was pressed, by key.
pub type Shown = BTreeMap<String, As>;

/// One PR as the card showed it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct As {
    /// Its head commit.
    pub head: String,
    /// The branch it merges into.
    pub base: String,
}

/// What the user can't have seen of `pr` (as GitHub has it at the press) on
/// a card that showed it so: said after its number. None: nothing.
pub fn unseen(shown: &As, pr: &Pr) -> Option<String> {
    match () {
        _ if shown.head.is_empty() || shown.base.is_empty() => Some("wasn't read yet when the card showed it".into()),
        _ if pr.head_sha != shown.head => Some("has a new commit since the card showed it".into()),
        _ if pr.base != shown.base => Some(elsewhere(&pr.base, &shown.base)),
        _ => None,
    }
}

fn elsewhere(now: &str, shown: &str) -> String {
    format!("merges into {now} now, not into {shown} as the card showed")
}

/// What a head commit newer than the one the card showed changes.
#[derive(Debug, Clone, PartialEq)]
pub enum Brings {
    /// Merging it changes just what it did (its base was merged in).
    Same,
    /// Something else, but no reason to look that the card didn't show.
    Changed,
    /// Such a reason: "a database migration (db/migrations/0042_orders.sql)".
    New(String),
}

/// Whether `link` goes along at a head the user didn't see: None, or what to
/// do instead. Asked before it is merged and before anything is fixed on it.
fn weigh(chain: &Chain, link: &mut Link, pr: &Pr, w: &dyn World, now: u64) -> Option<Do> {
    if link.seen.is_empty() || pr.head_sha == link.known() {
        return None;
    }
    // Pushed after the chain asked for a fix: taken for that fix.
    let asked = link.fix.is_some();
    let wait = |link: &Link, why: &str, most: u64, back: &str| Some(wait_for(link, why, most, back, now));
    if link.weighed != pr.head_sha {
        let brings = match grew(chain, link, pr, w) {
            Ok(true) => {
                link.grown = pr.head_sha.clone();
                return None;
            }
            Ok(false) => w.brings(chain, link, pr),
            Err(e) => Err(e),
        };
        match brings {
            Err(e) => {
                eprintln!("[merges] {}: what {} brings isn't known: {e:#}", link.key, pr.head_sha);
                return wait(link, "GitHub is asked what its new commit changes", RECOMPUTE_MS, "GitHub couldn't say what its new commit changes");
            }
            Ok(Brings::New(what)) => {
                let who = if asked { "its session's fix" } else { "a commit pushed since the merge was confirmed" };
                return Some(Do::Back(format!("{who} brings something its card didn't show: {what}")));
            }
            Ok(b) => {
                link.weighed = pr.head_sha.clone();
                link.changed = b == Brings::Changed;
            }
        }
    }
    let review = pr.review.as_ref().filter(|r| link.changed && !r.agreed_at(&pr.head_sha))?;
    if !asked {
        return Some(Do::Back("it got a commit since the merge was confirmed, and its reviewer hasn't agreed to that".into()));
    }
    let none = "its reviewer hasn't agreed to its session's fix";
    match review.status.as_str() {
        // The user had confirmed it without the reviewer's word.
        _ if !link.agreed => None,
        "stuck" | "ended" => Some(Do::Back(none.into())),
        _ => wait(link, REVIEWING, FIX_MS, none),
    }
}

/// Waiting for `why`, `most` long since that began (another wait before it doesn't count), then `back`.
fn wait_for(link: &Link, why: &str, most: u64, back: &str, now: u64) -> Do {
    let since = if link.step == Step::Waiting(why.into()) { now.saturating_sub(link.since_ms) } else { 0 };
    if since >= most { Do::Back(back.into()) } else { Do::Wait(why.into()) }
}

/// Whether `pr`'s head is what the card showed with nothing but the chain's
/// own merges on top: the PRs stacked on it go into its branch first when it
/// goes into main itself. (A merge that rewrites the commits, `--rebase`,
/// can't be followed so: its changes are compared.)
fn grew(chain: &Chain, link: &Link, pr: &Pr, w: &dyn World) -> anyhow::Result<bool> {
    let mut at = pr.head_sha.clone();
    for _ in &chain.links {
        if !chain.links.iter().any(|l| l.key != link.key && !l.made.is_empty() && l.made == at) {
            return Ok(false);
        }
        at = w.parent(pr, &at)?;
        if at == link.known() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The PR of `chain` whose branch `base` is: what goes into it is stacked on
/// that one. None for a branch that lives on (dev, main, …), though a PR of
/// the chain merges it into another.
pub fn below<'a>(chain: &'a Chain, base: &str) -> Option<&'a Link> {
    chain.links.iter().find(|l| l.branch == base && !base.is_empty() && !crate::prs::is_base_branch(base))
}

/// The other PRs of the stack `link` is in: the one it is stacked on, what
/// that one is, and those stacked on it. What the card showed of them goes
/// where this one goes. Not another PR of the card: that goes elsewhere.
pub fn stack<'a>(chain: &'a Chain, link: &Link) -> Vec<&'a Link> {
    let under = |l: &Link| -> Vec<&'a Link> { std::iter::successors(below(chain, &l.base), |l| below(chain, &l.base)).take(chain.links.len()).collect() };
    let mut out = under(link);
    out.extend(chain.links.iter().filter(|l| under(l).iter().any(|u| u.key == link.key)));
    out.retain(|l| l.key != link.key);
    out
}

/// `pr` goes into another branch than the user confirmed of `link`, and not
/// because the PR of `chain` it was stacked on landed there.
fn moved(chain: &Chain, link: &Link, pr: &Pr) -> bool {
    let mut base = &link.base;
    for _ in &chain.links {
        match below(chain, base) {
            _ if pr.base == *base => return false,
            Some(l) if l.step == Step::Merged => base = &l.base,
            _ => return true,
        }
    }
    pr.base != *base
}

/// What to do instead of merging `pr` into a branch that takes nothing
/// further: GitHub moves it on when that branch lands, which is waited for.
fn stays_behind(chain: &Chain, link: &Link, pr: &Pr, w: &dyn World, now: u64) -> Option<Do> {
    let base = &pr.base;
    let under = below(chain, base)?;
    match under.step {
        Step::Skipped(_) => return Some(Do::Back(format!("#{}, which it was built on, was closed: nothing takes it along from {base}", under.number))),
        Step::Merged => {}
        _ => return None,
    }
    match w.landed_in(pr, under) {
        Ok(None) => None,
        Ok(Some(to)) => Some(wait_for(link, &format!("{base} is in: GitHub is moving it to {to}"), MOVE_MS, &format!("{base} is in {to} already, and GitHub hasn't moved it there: change its base to {to} first"), now)),
        Err(e) => {
            eprintln!("[merges] {}: whether {base} is in already isn't known: {e:#}", link.key);
            Some(wait_for(link, &format!("GitHub is asked whether {base} is in already"), RECOMPUTE_MS, &format!("GitHub couldn't say whether {base} is in already"), now))
        }
    }
}

/// One "Merge all N", as the user confirmed it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chain {
    pub id: String,
    /// The merge decision it came from.
    pub card: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// Who confirmed it (`mac`, `phone:<device>`).
    pub by: String,
    pub links: Vec<Link>,
    pub started_ms: u64,
    /// The user stopped it: nothing more is merged.
    pub stopped: bool,
}

impl Chain {
    pub fn new(id: &str, card: &str, space: Option<String>, by: &str, prs: &[Pr], now: u64) -> Chain {
        let links = prs.iter().map(|p| Link { key: p.key(), number: p.number, base: p.base.clone(), branch: p.head.clone(), since_ms: now, ..Default::default() }).collect();
        Chain { id: id.into(), card: card.into(), space, by: by.into(), links, started_ms: now, stopped: false }
    }

    /// The PR that came back to the user, and what was to be merged after it.
    pub fn behind(&self) -> Option<(&Link, Vec<String>)> {
        let i = self.links.iter().position(|l| matches!(l.step, Step::Back(_)))?;
        Some((&self.links[i], self.links[i + 1..].iter().map(|l| l.key.clone()).collect()))
    }

    /// Nothing more to do: all merged (or passed over), one back to the user, or stopped.
    pub fn over(&self) -> bool {
        self.stopped || self.links.iter().all(|l| l.step.done()) || self.links.iter().any(|l| matches!(l.step, Step::Back(_)))
    }

    /// The PR in turn.
    fn current(&mut self) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| !l.step.done())
    }
}

/// What to do about the PR in turn, as GitHub has it now.
#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    Wait(String),
    Merge(String),
    /// Its session is to fix this (`behind`, `conflicts`, `checks`).
    Fix(String),
    /// It is merged (by the chain, or by anyone).
    Landed,
    Skip(String),
    Back(String),
}

/// What to do about `link`, its PR as GitHub has it now (`pr`).
pub fn decide(link: &Link, pr: &Pr, now: u64) -> Do {
    match pr.state.as_str() {
        "merged" => return Do::Landed,
        "closed" => return Do::Skip("it was closed".into()),
        _ => {}
    }
    if !link.unseen.is_empty() {
        return Do::Back(format!("it {}", link.unseen));
    }
    if pr.draft {
        return Do::Back("it's a draft".into());
    }
    let waited = now.saturating_sub(link.since_ms);
    let base = &pr.base;
    // Asked to fix it, and nothing pushed yet.
    if link.fix.is_some() && pr.head_sha == link.head_asked {
        let what = link.fix.as_deref().unwrap_or("");
        return if waited >= FIX_MS && link.queued.is_some() {
            Do::Back(BUSY.into())
        } else if waited >= FIX_MS {
            Do::Back(format!("its session didn't push a fix within {} minutes ({})", FIX_MS / 60_000, fix_words(what, base)))
        } else {
            Do::Wait(format!("its session is {}", doing_words(what, base)))
        };
    }
    let conflicts = pr.mergeable == "conflicting" || pr.merge_state == "dirty";
    let behind = pr.merge_state == "behind";
    let unknown = pr.mergeable == "unknown" || pr.merge_state == "unknown";
    if conflicts || behind {
        let what = if conflicts { "conflicts" } else { "behind" };
        return match &link.fix {
            None => Do::Fix(what.into()),
            // Pushed, and still so: GitHub may not have looked again yet.
            Some(_) if waited < RECOMPUTE_MS => Do::Wait("GitHub is looking at its update".into()),
            Some(_) => Do::Back(if conflicts { format!("it still conflicts with {base} after its session's update") } else { format!("it is still behind {base} after its update") }),
        };
    }
    if unknown {
        return if waited >= RECOMPUTE_MS {
            Do::Back("GitHub didn't work out whether it merges cleanly".into())
        } else {
            Do::Wait("GitHub is working out whether it merges cleanly".into())
        };
    }
    match pr.checks.state.as_str() {
        "pending" if waited >= CHECKS_MS => return Do::Back(format!("its checks were still running after {} minutes", CHECKS_MS / 60_000)),
        "pending" => return Do::Wait("its checks are running".into()),
        "failing" => {
            let read_out = matches!(&link.step, Step::Waiting(w) if w == READING) && waited >= READ_MS;
            return match crate::failed::repairable(pr) {
                None if !read_out => Do::Wait(READING.into()),
                // None of them ever ran: nothing a session could repair.
                Some(false) => Do::Back(pr.checks_line()),
                _ if link.fix.is_none() => Do::Fix("checks".into()),
                _ => Do::Back(format!("{} after its session's fix", pr.checks_line())),
            };
        }
        _ => {}
    }
    if pr.merge_state == "blocked" {
        return Do::Back("GitHub's rules for the branch block it (a required review?)".into());
    }
    Do::Merge(pr.head_sha.clone())
}

fn fix_words(what: &str, base: &str) -> String {
    match what {
        "behind" => format!("bring its branch up to date with {base}"),
        "conflicts" => format!("resolve its conflicts with {base}"),
        _ => "fix its failing checks".into(),
    }
}

fn doing_words(what: &str, base: &str) -> String {
    match what {
        "behind" => format!("bringing its branch up to date with {base}"),
        "conflicts" => format!("resolving its conflicts with {base}"),
        _ => "fixing its failing checks".into(),
    }
}

/// What its session is asked, to fix `what` before the chain merges it.
pub fn fix_request(pr: &Pr, what: &str, before: Option<u64>) -> String {
    let why = match what {
        "behind" => format!("its branch is behind {} and the repo wants it up to date", pr.base),
        "conflicts" => format!("it now conflicts with {}", pr.base),
        _ => pr.checks_line(),
    };
    let after = before.map(|n| format!(" after #{n} went in")).unwrap_or_default();
    format!(
        "The user asked the tower to merge PR #{} ({}, branch {}) into {} in order with the others{after}, but {why}. On the PR's branch, {} (merge {} into the branch{}, run the tests), push, and end your turn. \
         The tower merges it by itself once GitHub sees it clean: don't merge it yourself.\n\n{}",
        pr.number,
        pr.repo,
        crate::fixes::On::from(pr).branch(),
        pr.base,
        fix_words(what, &pr.base),
        pr.base,
        if what == "conflicts" { ", resolve the conflicts" } else { "" },
        crate::fixes::on_its_branch(&[pr.into()], true),
    )
}

pub(crate) fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// What a chain needs of GitHub and the tower.
pub trait World {
    /// The PR as GitHub has it now.
    fn look(&self, key: &str) -> anyhow::Result<Pr>;
    /// What its head commit now changes that the card, `chain`'s PRs on it, didn't show.
    fn brings(&self, chain: &Chain, link: &Link, pr: &Pr) -> anyhow::Result<Brings>;
    /// The commit before `sha` on the branch it was made on (its first parent).
    fn parent(&self, pr: &Pr, sha: &str) -> anyhow::Result<String>;
    /// Where the branch it goes into landed with its PR `under`, which the chain saw go in
    /// (`prs::landed`; merged itself: before that). None: that branch lives on.
    fn landed_in(&self, pr: &Pr, under: &Link) -> anyhow::Result<Option<String>>;
    /// The user stopped it since this look began.
    fn stopped(&self, chain: &Chain) -> bool;
    /// Merges it, pinned to `sha` (`prs::merge`).
    fn merge(&self, pr: &Pr, sha: &str) -> Result<Pr, Refusal>;
    /// Brings its branch up to date on GitHub (`gh pr update-branch`).
    fn update_branch(&self, pr: &Pr) -> anyhow::Result<()>;
    /// Hands its session the request to fix `what` (Err: it has none to ask):
    /// the message's id while it waits for the session.
    fn ask(&self, pr: &Pr, what: &str, text: &str) -> anyhow::Result<Option<u64>>;
    /// A request of before the press, for something else than `what`, is being typed into its session
    /// right now: it can't be taken back, so nothing is asked until it shows who has it.
    fn asked_otherwise_now(&self, _pr: &Pr, _what: &str) -> bool {
        false
    }
    /// Whether that message was still waiting when its session ended.
    fn left_over(&self, id: u64) -> bool;
    /// ... If another session is at `address` now, that one is never asked about `pr`: noted.
    fn another_there(&self, pr: &Pr, address: &str, id: u64);
    /// The request `id` still waits in its session's queue, unread.
    fn waits(&self, id: u64) -> bool;
    /// It is being typed in right now: read or not shows in a moment, and it can't be taken back until then.
    fn going_in(&self, id: u64) -> bool;
    /// `link`'s session is too busy to read its request: that stays in its queue, and the PR is the user's too.
    fn hand_over(&self, link: &Link, pr: &Pr, now: u64);
    /// Takes it back: nobody is to act on it any more.
    fn withdraw(&self, id: u64);
    /// Whether the PR's session ended (Herdr not answering says nothing of it).
    fn ended(&self, pr: &Pr) -> bool;
    /// It landed: the session and the brain are told, as for any merge.
    fn landed(&self, pr: &Pr, by: &str);
    /// It is back with the user (once): why.
    fn back(&self, chain: &Chain, pr: &Pr, why: &str);
}

/// What a tick did.
#[derive(Debug, Clone, PartialEq)]
pub enum Tick {
    /// Look again at once (the next PR is in turn).
    Again,
    /// Look again after `POLL_MS`.
    Later,
    Over,
}

fn set(link: &mut Link, step: Step, now: u64) {
    if link.step != step {
        link.step = step;
        link.since_ms = now;
    }
}

/// What became of the request that waits in its session's queue.
fn follow(link: &mut Link, pr: &Pr, w: &dyn World, now: u64) {
    let Some(id) = link.queued.filter(|_| pr.open()) else { return };
    if !w.waits(id) {
        // Read: the time its session has for it counts from here.
        link.queued = None;
        if pr.head_sha == link.head_asked {
            link.since_ms = now;
        }
    } else if w.left_over(id) {
        // Its session ended before it read it: taken back, and asked anew once it is there again.
        w.another_there(pr, &link.to, id);
        take_back(link, w);
        (link.fix, link.gone_ms) = (None, Some(now));
    } else {
        // Whatever was pushed meanwhile, nobody was asked for it. Is it still in the way, the
        // request stands for that commit; else it is no longer true, and nothing was asked.
        let unknown = pr.mergeable == "unknown" || pr.merge_state == "unknown";
        let (still, unsure) = match link.fix.as_deref() {
            Some("checks") => (pr.checks.state == "failing", pr.checks.state == "pending"),
            Some("behind") => (pr.merge_state == "behind", unknown),
            _ => (pr.mergeable == "conflicting" || pr.merge_state == "dirty", unknown),
        };
        if still {
            link.head_asked = pr.head_sha.clone();
        } else if !unsure {
            take_back(link, w);
            link.fix = None;
        }
    }
}

/// Its request is on its way into its session.
fn typing(link: &Link, w: &dyn World) -> bool {
    link.queued.is_some_and(|id| w.going_in(id))
}

/// Takes the request back that its session hasn't read: whoever reads it later would push to a
/// PR nobody waits for any more.
fn take_back(link: &mut Link, w: &dyn World) {
    if let Some(id) = link.queued.take() {
        w.withdraw(id);
        link.to.clear();
    }
}

/// Whether nobody works on the fix the chain asked for any more, and why: its
/// session ended with nothing pushed, or while its reviewer wants more of it.
/// The same rule as for a fix outside a chain (`daemon::fixes`): once it has
/// been gone for `GRACE_MS`, since it may go on in another terminal.
fn orphaned(link: &mut Link, pr: &Pr, w: &dyn World, now: u64) -> Option<&'static str> {
    let reviewed = matches!(&link.step, Step::Waiting(w) if w == REVIEWING) && pr.review.as_ref().is_some_and(|r| r.status == "changes");
    let on_it = pr.open() && !link.to.is_empty() && link.queued.is_none() && (pr.head_sha == link.head_asked || reviewed);
    if link.to.is_empty() {
        return None;
    }
    link.gone_ms = (on_it && w.ended(pr)).then(|| link.gone_ms.unwrap_or(now));
    let why = if reviewed { "its reviewer wants changes to its session's fix, and that session has ended" } else { crate::fixes::ENDED };
    link.gone_ms.is_some_and(|t| now.saturating_sub(t) >= GRACE_MS).then_some(why)
}

/// One look at the PR in turn, and what it calls for.
pub fn tick(chain: &mut Chain, w: &dyn World, now: u64) -> Tick {
    if chain.over() {
        if chain.stopped {
            if chain.links.iter().any(|l| typing(l, w)) {
                return Tick::Later;
            }
            chain.links.iter_mut().for_each(|l| take_back(l, w));
        }
        return Tick::Over;
    }
    let before = chain.links.iter().rev().find(|l| l.step == Step::Merged).map(|l| l.number);
    let by = chain.by.clone();
    let snapshot = chain.clone();
    let Some(link) = chain.current() else { return Tick::Over };
    // Its turn has come: its waits count from now.
    if link.step == Step::Queued {
        link.since_ms = now;
    }
    let looked = w.look(&link.key);
    // (Whatever GitHub says, its request can't be taken back this moment.)
    if typing(link, w) {
        return Tick::Later;
    }
    let pr = match looked {
        Ok(pr) => pr,
        Err(e) => {
            // GitHub out of reach: as any other wait.
            if now.saturating_sub(link.since_ms) >= RECOMPUTE_MS && !matches!(link.step, Step::Fixing(_)) {
                let why = format!("GitHub couldn't be asked about it ({e:#})");
                take_back(link, w);
                set(link, Step::Back(why.clone()), now);
                w.back(&snapshot, &Pr { number: link.number, base: link.base.clone(), ..Default::default() }, &why);
                return Tick::Over;
            }
            return Tick::Later;
        }
    };
    let ours = link.step == Step::Merging;
    follow(link, &pr, w, now);
    let next = orphaned(link, &pr, w, now).map_or_else(|| decide(link, &pr, now), |why| Do::Back(why.into()));
    let what = match next {
        // Merged by somebody, and into the branch of a PR of this chain that was in already: it isn't where it should be.
        Do::Landed if !ours && let Some(under) = below(&snapshot, &pr.base).filter(|l| l.step == Step::Merged) => match w.landed_in(&pr, under) {
            Ok(None) => Do::Landed,
            Ok(Some(to)) => Do::Back(format!("it was merged into {} after that was in {to}: what it changes isn't in {to}", pr.base)),
            Err(e) => {
                eprintln!("[merges] {}: whether it came too late into {} isn't known: {e:#}", link.key, pr.base);
                wait_for(link, "GitHub is asked where it was merged", RECOMPUTE_MS, &format!("it was merged into {}, and GitHub couldn't say whether that goes any further", pr.base), now)
            }
        },
        // (Merged or closed already: nothing to merge anywhere.)
        d @ (Do::Landed | Do::Skip(_) | Do::Back(_)) => d,
        _ if moved(&snapshot, link, &pr) => Do::Back(format!("it {}", elsewhere(&pr.base, &link.base))),
        d @ (Do::Merge(_) | Do::Fix(_)) => weigh(&snapshot, link, &pr, w, now).or_else(|| stays_behind(&snapshot, link, &pr, w, now)).unwrap_or(d),
        d => d,
    };
    // (A look takes a while: nothing is done for a chain stopped meanwhile.)
    if matches!(what, Do::Merge(_) | Do::Fix(_)) && w.stopped(&snapshot) {
        take_back(link, w);
        chain.stopped = true;
        return Tick::Over;
    }
    match what {
        Do::Landed => {
            take_back(link, w);
            if ours {
                link.made = pr.merge_commit.clone();
            }
            set(link, Step::Merged, now);
            w.landed(&pr, if ours { &by } else { "github" });
            Tick::Again
        }
        Do::Skip(why) => {
            take_back(link, w);
            set(link, Step::Skipped(why), now);
            Tick::Again
        }
        Do::Wait(why) => {
            // Asked to fix it: its step says so until it pushes.
            if link.fix.is_some() && pr.head_sha == link.head_asked {
                set(link, Step::Fixing(why), now);
            } else {
                set(link, Step::Waiting(why), now);
            }
            Tick::Later
        }
        // (As it is: the next look asks.)
        Do::Fix(what) if w.asked_otherwise_now(&pr, &what) => Tick::Later,
        Do::Fix(what) => {
            let text = fix_request(&pr, &what, before);
            let asked = match w.ask(&pr, &what, &text) {
                Ok(queued) => {
                    (link.to, link.queued, link.gone_ms) = (pr.session.clone(), queued, None);
                    Ok(format!("its session is {}", doing_words(&what, &pr.base)))
                }
                // No session to ask: GitHub brings a branch that only fell behind up to date.
                Err(_) if what == "behind" => w.update_branch(&pr).map(|_| format!("GitHub is bringing its branch up to date with {}", pr.base)),
                Err(e) => Err(e),
            };
            match asked {
                Ok(doing) => {
                    link.fix = Some(what);
                    link.head_asked = pr.head_sha.clone();
                    set(link, Step::Fixing(doing), now);
                    Tick::Later
                }
                // It may go on in another terminal, or isn't up yet: asked again.
                Err(e) if !pr.session.is_empty() && now.saturating_sub(*link.gone_ms.get_or_insert(now)) < GRACE_MS => {
                    let waits = Step::Waiting("its session isn't there right now: it is looked for again".into());
                    if link.step != waits {
                        eprintln!("[merges] {}: its session can't be asked now: {e:#}", link.key);
                    }
                    set(link, waits, now);
                    Tick::Later
                }
                Err(e) => {
                    let why = format!("it needs its session to {}, and that couldn't be asked ({e:#})", fix_words(&what, &pr.base));
                    set(link, Step::Back(why.clone()), now);
                    w.back(&snapshot, &pr, &why);
                    Tick::Over
                }
            }
        }
        Do::Back(why) => {
            if why == BUSY {
                w.hand_over(link, &pr, now);
                link.queued = None;
            } else {
                take_back(link, w);
            }
            set(link, Step::Back(why.clone()), now);
            w.back(&snapshot, &pr, &why);
            Tick::Over
        }
        Do::Merge(sha) => {
            let was = link.step.clone();
            set(link, Step::Merging, now);
            match w.merge(&pr, &sha) {
                Ok(after) if after.state == "merged" => {
                    link.made = after.merge_commit.clone();
                    set(link, Step::Merged, now);
                    w.landed(&after, &by);
                    Tick::Again
                }
                // Merged, and GitHub doesn't say so yet: the next look tells.
                Ok(_) => Tick::Later,
                // Stopped while GitHub was asked: it wasn't merged, and nothing more is.
                Err(Refusal::Changed(_)) if w.stopped(&snapshot) => {
                    set(link, was, now);
                    chain.stopped = true;
                    Tick::Over
                }
                // It changed meanwhile: whatever becomes of it now isn't this merge.
                Err(Refusal::Changed(_) | Refusal::Blocked(_) | Refusal::NeedsOverride(_)) => {
                    set(link, Step::Waiting("it changed just now: looking again".into()), now);
                    Tick::Later
                }
                Err(Refusal::Failed(e)) => {
                    link.refused += 1;
                    if link.refused >= MERGE_TRIES {
                        let why = format!("GitHub refused to merge it: {e}");
                        set(link, Step::Back(why.clone()), now);
                        w.back(&snapshot, &pr, &why);
                        return Tick::Over;
                    }
                    set(link, Step::Waiting(format!("GitHub refused it once ({e}): looking again")), now);
                    Tick::Later
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};

    /// GitHub as a script: what each look at a PR answers, in turn (the last one stays).
    #[derive(Default)]
    struct Fake {
        looks: RefCell<BTreeMap<u64, VecDeque<Pr>>>,
        did: RefCell<Vec<String>>,
        no_session: Vec<u64>,
        /// Asked once, its session isn't there the next so many times.
        away: std::cell::Cell<u32>,
        /// The request's id while it waits, whether its session ended before it read that, and
        /// whether Herdr says so of the session, look by look (then: it runs).
        queued: Option<u64>,
        unread: bool,
        /// Read after so many looks at it (0: it waits on).
        reads: std::cell::Cell<u32>,
        /// Whether it is being typed in, look by look (then: it isn't).
        typed: RefCell<VecDeque<bool>>,
        gone: RefCell<VecDeque<bool>>,
        /// Whose address was looked at for another session, once a request was left over.
        others: RefCell<Vec<String>>,
        /// Whether an older request is being typed in, look by look.
        otherwise: RefCell<VecDeque<bool>>,
        /// What a newer head commit brings, and how often that was asked.
        brings: RefCell<BTreeMap<String, Brings>>,
        weighed: std::cell::Cell<u32>,
        /// GitHub has no answer to that so many times.
        silent: u32,
        /// The commit before a commit.
        before: BTreeMap<&'static str, &'static str>,
        /// The branches that are in already, and where; GitHub can't say it of "?".
        landed: BTreeMap<&'static str, &'static str>,
        /// Stopped while this PR is looked at.
        stop_at: u64,
        /// Stopped while GitHub is asked to merge this PR: it wasn't.
        stop_in: u64,
        looked: std::cell::Cell<u64>,
    }

    fn pr(n: u64, state: &str, mergeable: &str, merge_state: &str, checks: &str, sha: &str) -> Pr {
        Pr {
            repo: "acme/api".into(),
            number: n,
            base: "dev".into(),
            head_sha: sha.into(),
            state: state.into(),
            mergeable: mergeable.into(),
            merge_state: merge_state.into(),
            checks: crate::prs::Checks { state: checks.into(), failing: if checks == "failing" { vec!["test".into()] } else { vec![] }, ..Default::default() },
            session: format!("t{n}"),
            ..Default::default()
        }
    }

    impl Fake {
        fn script(&self, n: u64, looks: Vec<Pr>) {
            self.looks.borrow_mut().insert(n, looks.into());
        }
        fn now(&self, n: u64) -> Pr {
            let mut l = self.looks.borrow_mut();
            let q = l.get_mut(&n).expect("scripted");
            if q.len() > 1 { q.pop_front().unwrap() } else { q[0].clone() }
        }
    }

    impl World for Fake {
        fn look(&self, key: &str) -> anyhow::Result<Pr> {
            let n: u64 = key.rsplit('#').next().unwrap().parse().unwrap();
            self.looked.set(n);
            let pr = self.now(n);
            if pr.state == "?" {
                anyhow::bail!("offline");
            }
            Ok(pr)
        }
        fn parent(&self, _: &Pr, sha: &str) -> anyhow::Result<String> {
            self.before.get(sha).map(|s| s.to_string()).ok_or_else(|| anyhow::anyhow!("no answer"))
        }
        fn landed_in(&self, pr: &Pr, under: &Link) -> anyhow::Result<Option<String>> {
            assert_eq!((&under.branch, &under.step), (&pr.base, &Step::Merged));
            // (Its PR is still open until the chain merged it.)
            let below = self.looks.borrow().values().any(|q| q[0].head == pr.base && q[0].state == "open");
            if self.landed.get(pr.base.as_str()) == Some(&"?") {
                anyhow::bail!("no answer");
            }
            Ok(self.landed.get(pr.base.as_str()).filter(|_| !below).map(|to| to.to_string()))
        }
        fn stopped(&self, _: &Chain) -> bool {
            self.stop_at != 0 && self.looked.get() == self.stop_at || self.stop_in != 0 && self.did.borrow().iter().any(|d| *d == format!("merge #{} stopped", self.stop_in))
        }
        fn brings(&self, _: &Chain, _: &Link, pr: &Pr) -> anyhow::Result<Brings> {
            self.weighed.set(self.weighed.get() + 1);
            if self.weighed.get() <= self.silent {
                anyhow::bail!("no answer yet");
            }
            self.brings.borrow().get(&pr.head_sha).cloned().ok_or_else(|| anyhow::anyhow!("no answer"))
        }
        fn merge(&self, pr: &Pr, sha: &str) -> Result<Pr, Refusal> {
            if pr.number == self.stop_in {
                self.did.borrow_mut().push(format!("merge #{} stopped", pr.number));
                return Err(Refusal::Changed("you stopped the merging".into()));
            }
            self.did.borrow_mut().push(format!("merge #{} at {sha}", pr.number));
            // After it, GitHub says merged.
            let merged = Pr { state: "merged".into(), merge_commit: format!("m{}", pr.number), ..pr.clone() };
            self.script(pr.number, vec![merged.clone()]);
            Ok(merged)
        }
        fn update_branch(&self, pr: &Pr) -> anyhow::Result<()> {
            self.did.borrow_mut().push(format!("update-branch #{}", pr.number));
            Ok(())
        }
        fn left_over(&self, id: u64) -> bool {
            // (Only the first: it is there again for the next.)
            self.unread && id == 7 && !self.did.borrow().iter().any(|d| d == "withdraw 7")
        }
        fn asked_otherwise_now(&self, _: &Pr, _: &str) -> bool {
            self.otherwise.borrow_mut().pop_front().unwrap_or(false)
        }
        fn another_there(&self, pr: &Pr, address: &str, id: u64) {
            self.others.borrow_mut().push(format!("#{} {address} {id}", pr.number));
        }
        fn waits(&self, _: u64) -> bool {
            let n = self.reads.get();
            self.reads.set(n.saturating_sub(1));
            n != 1
        }
        fn going_in(&self, _: u64) -> bool {
            self.typed.borrow_mut().pop_front().unwrap_or(false)
        }
        fn hand_over(&self, link: &Link, _: &Pr, _: u64) {
            self.did.borrow_mut().push(format!("#{} stays with {} in {:?}", link.number, link.to, link.queued));
        }
        fn withdraw(&self, id: u64) {
            self.did.borrow_mut().push(format!("withdraw {id}"));
        }
        fn ended(&self, _: &Pr) -> bool {
            self.gone.borrow_mut().pop_front().unwrap_or(false)
        }
        fn ask(&self, pr: &Pr, _: &str, text: &str) -> anyhow::Result<Option<u64>> {
            let away = self.away.get().min(if self.did.borrow().is_empty() { 0 } else { u32::MAX });
            if self.no_session.contains(&pr.number) || away > 0 {
                self.away.set(away.saturating_sub(1));
                anyhow::bail!("no session");
            }
            self.did.borrow_mut().push(format!("ask {} to fix #{}: {}", pr.session, pr.number, text.split(" (merge").next().unwrap().rsplit(". ").next().unwrap()));
            Ok(self.queued)
        }
        fn landed(&self, pr: &Pr, by: &str) {
            self.did.borrow_mut().push(format!("landed #{} by {by}", pr.number));
        }
        fn back(&self, _: &Chain, pr: &Pr, why: &str) {
            self.did.borrow_mut().push(format!("back #{}: {why}", pr.number));
        }
    }

    /// Runs the chain to its end as the daemon does, a look every `POLL_MS`.
    fn run(chain: &mut Chain, w: &Fake, mut now: u64) -> u64 {
        for _ in 0..500 {
            match tick(chain, w, now) {
                Tick::Again => {}
                Tick::Later => now += POLL_MS,
                Tick::Over => return now,
            }
        }
        panic!("the chain never ended: {chain:?}");
    }

    #[test]
    fn merge_all_three_waits_for_github_and_has_a_behind_branch_updated_by_its_session() {
        let w = Fake::default();
        // #1 merges cleanly.
        w.script(1, vec![pr(1, "open", "mergeable", "clean", "passing", "a1")]);
        // #2: right after #1 lands GitHub works it out again (UNKNOWN twice), then it is clean.
        w.script(2, vec![pr(2, "open", "unknown", "unknown", "passing", "b1"), pr(2, "open", "unknown", "unknown", "passing", "b1"), pr(2, "open", "mergeable", "clean", "none", "b1")]);
        // #3 fell behind dev: its session is asked; it pushes b… then its checks run, then it is clean.
        w.script(3, vec![
            pr(3, "open", "mergeable", "behind", "passing", "c1"),
            pr(3, "open", "mergeable", "behind", "passing", "c1"),
            pr(3, "open", "mergeable", "behind", "passing", "c1"),
            pr(3, "open", "unknown", "unknown", "pending", "c2"),
            pr(3, "open", "mergeable", "blocked", "pending", "c2"),
            pr(3, "open", "mergeable", "clean", "passing", "c2"),
        ]);
        let prs: Vec<Pr> = (1..=3).map(|n| pr(n, "open", "mergeable", "clean", "passing", "x")).collect();
        let mut chain = Chain::new("m1", "d1", Some("shop".into()), "mac", &prs, 0);
        let end = run(&mut chain, &w, 0);
        assert!(chain.links.iter().all(|l| l.step == Step::Merged), "{chain:?}");
        assert_eq!(
            w.did.borrow().as_slice(),
            [
                "merge #1 at a1",
                "landed #1 by mac",
                "merge #2 at b1",
                "landed #2 by mac",
                "ask t3 to fix #3: On the PR's branch, bring its branch up to date with dev",
                "merge #3 at c2",
                "landed #3 by mac",
            ]
        );
        assert!(end >= 4 * POLL_MS, "it waited for GitHub and for the session");
        assert_eq!(chain.links[2].fix.as_deref(), Some("behind"));
        assert!(chain.over());
    }

    /// While an older request for something else is typed into its session, nothing is asked: a look or two later it is.
    #[test]
    fn nothing_is_asked_while_an_older_request_goes_in() {
        let w = Fake::default();
        w.otherwise.borrow_mut().extend([true, true]);
        w.script(1, vec![pr(1, "open", "conflicting", "dirty", "passing", "a1")]);
        let mut chain = Chain::new("m1", "d1", None, "mac", &[pr(1, "open", "mergeable", "clean", "passing", "x")], 0);
        for n in 1..=2 {
            assert_eq!(tick(&mut chain, &w, n * POLL_MS), Tick::Later);
            assert_eq!((w.did.borrow().len(), chain.links[0].fix.clone(), chain.links[0].gone_ms), (0, None, None), "look {n}");
        }
        assert_eq!(tick(&mut chain, &w, 3 * POLL_MS), Tick::Later);
        assert_eq!((w.did.borrow().len(), chain.links[0].fix.as_deref()), (1, Some("conflicts")));
    }

    #[test]
    fn checks_that_still_fail_after_the_fix_come_back_to_the_user_once() {
        let w = Fake::default();
        w.script(1, vec![pr(1, "open", "mergeable", "clean", "passing", "a1")]);
        // #2 conflicts once #1 is in: its session resolves them, and its checks then fail.
        w.script(2, vec![pr(2, "open", "conflicting", "dirty", "passing", "b1"), pr(2, "open", "conflicting", "dirty", "passing", "b1"), pr(2, "open", "mergeable", "unstable", "failing", "b2")]);
        w.script(3, vec![pr(3, "open", "mergeable", "clean", "passing", "c1")]);
        let prs: Vec<Pr> = (1..=3).map(|n| pr(n, "open", "mergeable", "clean", "passing", "x")).collect();
        let mut chain = Chain::new("m2", "d1", None, "mac", &prs, 0);
        run(&mut chain, &w, 0);
        let did = w.did.borrow().clone();
        assert_eq!(did[2], "ask t2 to fix #2: On the PR's branch, resolve its conflicts with dev");
        assert_eq!(did.iter().filter(|d| d.starts_with("back")).count(), 1, "once: {did:?}");
        assert_eq!(did.last().unwrap(), "back #2: 1 check failing: test after its session's fix");
        assert!(!did.iter().any(|d| d.contains("#3")), "the rest stays on the card");
        assert_eq!(chain.links[2].step, Step::Queued);
        assert!(matches!(chain.links[1].step, Step::Back(_)));
        // Ticking again does nothing more.
        assert_eq!(tick(&mut chain, &w, 10 * 60_000), Tick::Over);
        assert_eq!(w.did.borrow().len(), did.len());
    }

    /// Checks none of which ever ran are nobody's to repair: the PR comes back with why, and its session hears nothing.
    #[test]
    fn a_check_that_never_ran_comes_back_to_the_user_and_asks_nobody() {
        use crate::failed::{Came, Failed, READS, Run, tests::run as check};
        let failing = |failed: Option<Failed>| Pr { failed, ..pr(2, "open", "mergeable", "unstable", "failing", "b1") };
        let read = |runs: Vec<Run>| failing(Some(Failed { sha: "b1".into(), runs: Some(runs), ..Default::default() }));
        let ends = |looks: Vec<Pr>| {
            let w = Fake::default();
            w.script(2, looks);
            let mut chain = Chain::new("m1", "d1", None, "mac", &[pr(2, "open", "mergeable", "clean", "passing", "x")], 0);
            for min in 0..FIX_MS / 60_000 {
                tick(&mut chain, &w, min * 60_000);
                if !w.did.borrow().is_empty() {
                    return (min, w.did.borrow()[0].clone());
                }
            }
            panic!("nothing came of it: {chain:?}");
        };
        let never = check("test", Came::Never, "it was cancelled");
        assert_eq!(ends(vec![read(vec![never.clone()])]), (0, "back #2: test never ran: it was cancelled".into()));
        // Not read yet: waited for, then as it turns out.
        let unread = || failing(Some(Failed { sha: "b1".into(), ..Default::default() }));
        assert_eq!(ends(vec![unread(), unread(), read(vec![never.clone()])]), (2, "back #2: test never ran: it was cancelled".into()));
        // Its checks ran a long time before: the reading has its own time all the same.
        let ran = Pr { checks: crate::prs::Checks { state: "pending".into(), ..Default::default() }, ..unread() };
        assert_eq!(ends([vec![ran; 20], vec![unread(), read(vec![never])]].concat()), (21, "back #2: test never ran: it was cancelled".into()));
        // One that failed, or can't be told, is its session's as ever; so is one GitHub never tells of.
        let ask = "ask t2 to fix #2: On the PR's branch, fix its failing checks".to_string();
        for came in [Came::Failed, Came::Unknown] {
            assert_eq!(ends(vec![read(vec![check("test", came, "Run npm test")])]), (0, ask.clone()), "{came:?}");
        }
        assert_eq!(ends(vec![failing(Some(Failed { sha: "b1".into(), misses: READS, ..Default::default() }))]), (0, ask.clone()));
        // Never read at all, or only for another commit or run: the wait has an end.
        let mut again = read(vec![check("test", Came::Never, "it was cancelled")]);
        again.checks.which = vec!["11:00 8".into()];
        for p in [failing(None), unread(), Pr { head_sha: "b2".into(), ..unread() }, again] {
            assert_eq!(ends(vec![p]), (READ_MS / 60_000, ask.clone()));
        }
    }

    #[test]
    fn a_branch_with_no_session_left_is_brought_up_to_date_on_github_and_waits_have_an_end() {
        let w = Fake { no_session: vec![1], ..Default::default() };
        w.script(1, vec![pr(1, "open", "mergeable", "behind", "passing", "a1"), pr(1, "open", "mergeable", "clean", "passing", "a2")]);
        let mut chain = Chain::new("m3", "d1", None, "mac", &[pr(1, "open", "mergeable", "clean", "passing", "x")], 0);
        run(&mut chain, &w, 0);
        assert_eq!(w.did.borrow().as_slice(), ["update-branch #1", "merge #1 at a2", "landed #1 by mac"]);
        // GitHub never works it out: back to the user after RECOMPUTE_MS, not before.
        let w = Fake::default();
        w.script(5, vec![pr(5, "open", "unknown", "unknown", "passing", "e1")]);
        let mut chain = Chain::new("m4", "d1", None, "mac", &[pr(5, "open", "mergeable", "clean", "passing", "x")], 0);
        let end = run(&mut chain, &w, 0);
        assert!(end >= RECOMPUTE_MS && end < RECOMPUTE_MS + 2 * POLL_MS, "{end}");
        assert_eq!(w.did.borrow().as_slice(), ["back #5: GitHub didn't work out whether it merges cleanly"]);
        // Merged by someone else meanwhile, or closed: passed on.
        let w = Fake::default();
        w.script(6, vec![pr(6, "merged", "unknown", "", "passing", "f1")]);
        w.script(7, vec![pr(7, "closed", "unknown", "", "passing", "g1")]);
        let mut chain = Chain::new("m5", "d1", None, "mac", &[pr(6, "open", "", "", "", "x"), pr(7, "open", "", "", "", "x")], 0);
        run(&mut chain, &w, 0);
        assert_eq!(w.did.borrow().as_slice(), ["landed #6 by github"]);
        assert_eq!(chain.links[1].step, Step::Skipped("it was closed".into()));
    }

    /// Its session ends while the chain waits for its fix: that isn't waited for an hour.
    #[test]
    fn a_session_that_ended_is_not_waited_for() {
        let behind = |sha: &str| pr(1, "open", "mergeable", "behind", "passing", sha);
        let clean = pr(1, "open", "mergeable", "clean", "passing", "a2");
        let run = |w: &Fake, looks: Vec<Pr>| {
            w.script(1, looks);
            let mut chain = Chain::new("m6", "d1", None, "mac", &[behind("a1")], 0);
            let end = run(&mut chain, w, 0);
            (w.did.borrow()[1..].to_vec(), end)
        };
        let grace = crate::reopen::GRACE_MS;
        let looks = (grace / POLL_MS) as usize;
        let back = |why: &str| format!("back #1: {why}");
        // It never read the request: that is taken back at once, and it is asked anew when it is there again.
        let conflicts = |sha: &str| pr(1, "open", "conflicting", "dirty", "passing", sha);
        let w = Fake { queued: Some(7), unread: true, away: std::cell::Cell::new(looks as u32 - 1), ..Default::default() };
        let (did, _) = run(&w, vec![conflicts("a1"); looks + 4].into_iter().chain([clean.clone()]).collect());
        assert!(did[0] == "withdraw 7" && did[1].starts_with("ask t1 to fix #1"), "{did:?}");
        assert_eq!(*w.others.borrow(), ["#1 t1 7"], "whether another session is there now is looked at before it is taken back");
        // Not within three minutes: back.
        let w = Fake { queued: Some(7), unread: true, away: std::cell::Cell::new(u32::MAX), ..Default::default() };
        let (did, end) = run(&w, vec![conflicts("a1")]);
        assert_eq!(did, ["withdraw 7", "back #1: it needs its session to resolve its conflicts with dev, and that couldn't be asked (no session)"]);
        assert!((grace..grace + 3 * POLL_MS).contains(&end), "{end}");
        // It read it, and ended: once it has been gone for three minutes.
        let w = Fake { gone: RefCell::new(vec![true; looks + 5].into()), ..Default::default() };
        let (did, end) = run(&w, vec![behind("a1")]);
        assert_eq!(did, [back(crate::fixes::ENDED)]);
        assert!((grace..grace + 3 * POLL_MS).contains(&end), "{end}");
        // It goes on in another terminal within that time, twice: waited for, and merged when it pushed.
        let away = [vec![true; looks - 1], vec![false], vec![true; looks - 1], vec![false]].concat();
        let w = Fake { gone: RefCell::new(away.into()), ..Default::default() };
        let (did, _) = run(&w, vec![behind("a1"); 2 * looks + 4].into_iter().chain([clean.clone()]).collect());
        assert_eq!(did, ["merge #1 at a2", "landed #1 by mac"]);
        // It pushed before it ended: it did its part.
        let w = Fake { gone: RefCell::new(vec![true; 4 * looks].into()), ..Default::default() };
        let checks = Pr { checks: crate::prs::Checks { state: "pending".into(), ..Default::default() }, ..clean.clone() };
        let (did, _) = run(&w, [vec![behind("a1"); 2], vec![checks; 2 * looks], vec![clean.clone()]].concat());
        assert_eq!(did, ["merge #1 at a2", "landed #1 by mac"]);
        // Somebody merged it, or closed it, meanwhile: nothing is left to fix.
        for (state, last) in [("merged", Some("landed #1 by github")), ("closed", Some("withdraw 7"))] {
            let w = Fake { queued: Some(7), unread: true, gone: RefCell::new(vec![true; 9].into()), ..Default::default() };
            let (did, _) = run(&w, vec![behind("a1"), pr(1, state, "", "", "", "a1")]);
            assert_eq!(did.last().map(String::as_str), last, "{state}: {did:?}");
        }
        // GitHub brings it up to date itself: there is no session to miss.
        let w = Fake { no_session: vec![1], gone: RefCell::new(vec![true; 4 * looks].into()), ..Default::default() };
        let (did, _) = run(&w, vec![behind("a1"); 2 * looks].into_iter().chain([clean]).collect());
        assert_eq!(did, ["merge #1 at a2", "landed #1 by mac"]);
    }

    /// Its session is busy, or waits for the user itself: its request stays in its queue, unread.
    #[test]
    fn a_request_its_session_doesnt_read_is_the_users_after_an_hour() {
        let stuck = |sha: &str, state: &str| pr(1, "open", if state == "dirty" { "conflicting" } else { "mergeable" }, state, "passing", sha);
        let of = |w: &Fake, looks: Vec<Pr>| {
            w.script(1, looks);
            let mut chain = Chain::new("m7", "d1", None, "mac", &[stuck("a1", "clean")], 0);
            (chain.links[0].seen, chain.links[0].agreed) = ("a1".into(), true);
            let end = run(&mut chain, w, 0);
            (w.did.borrow()[1..].to_vec(), end, chain)
        };
        let waits = || Fake { queued: Some(7), ..Default::default() };
        // Nobody read it for an hour: the user's, and it waits on there.
        let (did, end, chain) = of(&waits(), vec![stuck("a1", "dirty")]);
        assert_eq!(did, ["#1 stays with t1 in Some(7)", "back #1: its session is busy and hasn't read it yet"]);
        assert!((FIX_MS..FIX_MS + 3 * POLL_MS).contains(&end) && chain.links[0].queued.is_none(), "{end}");
        // Pushed to meanwhile, and still so: the same request, the same hour.
        let (did, end, _) = of(&waits(), [vec![stuck("a1", "dirty"); 60], vec![stuck("a2", "dirty")]].concat());
        assert_eq!(did[0], "#1 stays with t1 in Some(7)");
        assert!((FIX_MS..FIX_MS + 3 * POLL_MS).contains(&end), "{end}");
        // GitHub works it out anew for a while: that says nothing of the conflict.
        let (did, _, _) = of(&waits(), [vec![stuck("a1", "dirty"); 9], vec![stuck("a2", "unknown"); 9], vec![stuck("a2", "dirty")]].concat());
        assert_eq!(did[0], "#1 stays with t1 in Some(7)", "{did:?}");
        // And then GitHub can't be asked any more: back, and nobody reads it later.
        let (did, _, _) = of(&waits(), [vec![stuck("a1", "dirty"); 9], vec![stuck("a2", "unknown"); 9], vec![Pr { state: "?".into(), ..stuck("a2", "") }]].concat());
        assert_eq!(did, ["withdraw 7", "back #1: GitHub couldn't be asked about it (offline)"]);
        // Read late: it has its hour from then on.
        let looks = (FIX_MS / POLL_MS) as u32 - 20;
        let w = Fake { reads: std::cell::Cell::new(looks), ..waits() };
        let (did, end, _) = of(&w, vec![stuck("a1", "dirty")]);
        assert_eq!(did, ["back #1: its session didn't push a fix within 60 minutes (resolve its conflicts with dev)"]);
        assert!(end >= 2 * FIX_MS - 25 * POLL_MS, "{end}");
        // What it was asked for is gone before it read it, by somebody else's push: taken back, and that
        // push is weighed as one nobody asked for.
        let new = "back #1: a commit pushed since the merge was confirmed brings something its card didn't show: a database migration (db/migrations/0042_orders.sql)";
        let w = waits();
        w.brings.borrow_mut().insert("a2".into(), migration());
        let (did, _, _) = of(&w, vec![stuck("a1", "dirty"), stuck("a1", "dirty"), stuck("a2", "unknown"), stuck("a2", "clean")]);
        assert_eq!(did, ["withdraw 7", new]);
        // It is behind only, by then: it is asked for that instead.
        let (did, _, _) = of(&waits(), vec![stuck("a1", "dirty"), stuck("a1", "dirty"), stuck("a1", "behind")]);
        assert!(did[0] == "withdraw 7" && did[1].ends_with("bring its branch up to date with dev"), "{did:?}");
        // Merged by somebody, or closed: nobody needs it any more.
        for (state, last) in [("merged", "landed #1 by github"), ("closed", "withdraw 7")] {
            let (did, _, _) = of(&waits(), vec![stuck("a1", "dirty"), stuck("a1", "dirty"), Pr { state: state.into(), ..stuck("a1", "dirty") }]);
            assert!(did[0] == "withdraw 7" && did.last().unwrap() == last, "{did:?}");
        }
        // Typed in at that moment, it can't be taken back: that waits for the next look, whatever GitHub says.
        for after in [Pr { state: "merged".into(), ..stuck("a1", "dirty") }, stuck("a2", "clean"), Pr { state: "?".into(), ..stuck("a1", "") }] {
            let w = waits();
            *w.typed.borrow_mut() = [false, true, true].into();
            w.brings.borrow_mut().insert("a2".into(), migration());
            // (A chain that waits for its session's push bears with GitHub's silence; one that waits for GitHub doesn't.)
            let before = if after.state == "?" { stuck("a2", "unknown") } else { stuck("a1", "dirty") };
            w.script(1, vec![stuck("a1", "dirty"), before, after.clone()]);
            let mut chain = Chain::new("m7", "d1", None, "mac", &[stuck("a1", "clean")], 0);
            let at = |chain: &mut Chain, n: u64| tick(chain, &w, if n < 2 { n * POLL_MS } else { n * RECOMPUTE_MS + POLL_MS });
            assert_eq!([0, 1, 2, 3].map(|n| at(&mut chain, n)), [0; 4].map(|_| Tick::Later), "{after:?}");
            assert_eq!((w.did.borrow().len(), chain.links[0].queued), (1, Some(7)), "{after:?}");
            at(&mut chain, 4);
            assert_eq!((w.did.borrow()[1].as_str(), chain.links[0].queued), ("withdraw 7", None), "{after:?}");
        }
        // The user stops the chain while it is typed in: the same.
        let w = waits();
        *w.typed.borrow_mut() = [true].into();
        w.script(1, vec![stuck("a1", "dirty")]);
        let mut chain = Chain::new("m7", "d1", None, "mac", &[stuck("a1", "clean")], 0);
        assert_eq!(tick(&mut chain, &w, 0), Tick::Later);
        chain.stopped = true;
        assert_eq!([1, 2].map(|n| tick(&mut chain, &w, n * POLL_MS)), [Tick::Later, Tick::Over]);
        assert_eq!(w.did.borrow()[1..], ["withdraw 7"]);
        // The user stops the chain: nobody reads later what it asked for. (Read by then, there is nothing to take back.)
        for (reads, did) in [(0, vec!["withdraw 7"]), (1, vec![])] {
            let w = Fake { reads: std::cell::Cell::new(reads), ..waits() };
            w.script(1, vec![stuck("a1", "dirty")]);
            let mut chain = Chain::new("m7", "d1", None, "mac", &[stuck("a1", "clean")], 0);
            assert_eq!([0, 1].map(|n| tick(&mut chain, &w, n * POLL_MS)), [Tick::Later, Tick::Later]);
            chain.stopped = true;
            assert_eq!([2, 3].map(|n| tick(&mut chain, &w, n * POLL_MS)), [Tick::Over, Tick::Over]);
            assert_eq!(w.did.borrow()[1..], did);
        }
    }

    /// PR `n` of a stack: its branch is `part-<n>`.
    fn into(n: u64, base: &str, sha: &str) -> Pr {
        Pr { base: base.into(), head: format!("part-{n}"), ..pr(n, "open", "mergeable", "clean", "passing", sha) }
    }

    /// The chain of these PRs, as a card showed them (agreed there), run to its end; what was done, and when that was.
    fn card(w: &Fake, shown: &[Pr]) -> (Chain, Vec<String>, u64) {
        let mut chain = Chain::new("m6", "d1", None, "mac", shown, 0);
        for (l, p) in chain.links.iter_mut().zip(shown) {
            (l.seen, l.agreed) = (p.head_sha.clone(), true);
        }
        let end = run(&mut chain, w, 0);
        let did = w.did.borrow().clone();
        (chain, did, end)
    }

    /// #2 was built on #1's branch: when #1 lands and its branch goes, GitHub gives #2 the base #1 went
    /// into. That is the press seen through; any other base isn't, nor that one before #1 is in.
    #[test]
    fn a_stacked_pr_follows_the_one_below_it_and_goes_nowhere_else() {
        let confirmed = [into(1, "dev", "a1"), into(2, "part-1", "b1")];
        for (goes, last) in [("dev", "landed #2 by mac"), ("main", "back #2: it merges into main now, not into part-1 as the card showed")] {
            let w = Fake { landed: [("part-1", "dev")].into(), ..Default::default() };
            w.script(1, vec![into(1, "dev", "a1")]);
            w.script(2, vec![into(2, goes, "b1")]);
            assert_eq!(card(&w, &confirmed).1.last().unwrap(), last, "{goes}");
        }
        // A stack of three: each moves to where the one below it went.
        let w = Fake::default();
        for (n, sha) in [(1, "a1"), (2, "b1"), (3, "c1")] {
            w.script(n, vec![into(n, "dev", sha)]);
        }
        let (chain, ..) = card(&w, &[into(1, "dev", "a1"), into(2, "part-1", "b1"), into(3, "part-2", "c1")]);
        assert!(chain.links.iter().all(|l| l.step == Step::Merged), "{chain:?}");
        // The one below wasn't merged: its base is nobody's confirmation, and its branch goes nowhere.
        for (goes, last) in [("dev", "back #2: it merges into dev now, not into part-1 as the card showed"), ("part-1", "back #2: #1, which it was built on, was closed: nothing takes it along from part-1")] {
            let w = Fake::default();
            w.script(1, vec![pr(1, "closed", "", "", "", "a1")]);
            w.script(2, vec![into(2, goes, "b1")]);
            assert_eq!(card(&w, &confirmed).1, [last]);
        }
    }

    /// A PR stacked on one that is in already is never merged into that one's branch, where it would stay:
    /// it waits until GitHub has moved it on.
    #[test]
    fn nothing_is_merged_into_a_branch_that_has_landed() {
        let confirmed = [into(1, "dev", "a1"), into(2, "part-1", "b1")];
        let in_dev = || Fake { landed: [("part-1", "dev")].into(), ..Default::default() };
        let of = |w: Fake, looks: Vec<Pr>| {
            w.script(1, vec![into(1, "dev", "a1")]);
            w.script(2, looks);
            let (chain, did, end) = card(&w, &confirmed);
            (chain, did[2..].to_vec(), end)
        };
        // Moved a minute later.
        let (_, did, _) = of(in_dev(), [vec![into(2, "part-1", "b1"); 4], vec![into(2, "dev", "b1")]].concat());
        assert_eq!(did, ["merge #2 at b1", "landed #2 by mac"]);
        // Never: it waits a few minutes, then says what is to be done. Nor is anybody asked to repair it there.
        let stays = "back #2: part-1 is in dev already, and GitHub hasn't moved it there: change its base to dev first";
        for look in [into(2, "part-1", "b1"), Pr { mergeable: "conflicting".into(), ..into(2, "part-1", "b1") }] {
            let (chain, did, end) = of(in_dev(), vec![look]);
            assert!(did == [stays] && (MOVE_MS..MOVE_MS + 3 * POLL_MS).contains(&end), "{did:?} {end}");
            assert!(matches!(chain.links[1].step, Step::Back(_)));
        }
        // Somebody merged it there: it isn't called merged.
        let (chain, did, _) = of(in_dev(), vec![Pr { state: "merged".into(), ..into(2, "part-1", "b1") }]);
        assert_eq!(did, ["back #2: it was merged into part-1 after that was in dev: what it changes isn't in dev"]);
        assert!(matches!(chain.links[1].step, Step::Back(_)));
        // It lives on, whatever its name: there is where it goes.
        let (_, did, _) = of(Fake::default(), vec![into(2, "part-1", "b1")]);
        assert_eq!(did, ["merge #2 at b1", "landed #2 by mac"]);
        // Nothing of its stack is on the card: it goes where the card said, and nobody is asked (that would fail here).
        for look in [into(2, "part-1", "b1"), Pr { state: "merged".into(), ..into(2, "part-1", "b1") }] {
            let w = Fake { landed: [("part-1", "?")].into(), ..Default::default() };
            w.script(2, vec![look]);
            let (chain, did, _) = card(&w, &confirmed[1..]);
            assert!(chain.links[0].step == Step::Merged && did.last().unwrap().starts_with("landed #2"), "{did:?}");
        }
        // GitHub can't say: not merged either, and not called merged.
        for (look, last) in [
            (into(2, "part-1", "b1"), "back #2: GitHub couldn't say whether part-1 is in already"),
            (Pr { state: "merged".into(), ..into(2, "part-1", "b1") }, "back #2: it was merged into part-1, and GitHub couldn't say whether that goes any further"),
        ] {
            let (_, did, end) = of(Fake { landed: [("part-1", "?")].into(), ..Default::default() }, vec![look]);
            assert!(did == [last] && end >= RECOMPUTE_MS, "{did:?} {end}");
        }
    }

    /// Main into production, and a fix into main: main lives on, so the fix goes where the card said and nowhere else.
    #[test]
    fn a_branch_that_lives_on_leads_nowhere_else() {
        let of = |n: u64, head: &str, base: &str, sha: &str| Pr { head: head.into(), ..into(n, base, sha) };
        let confirmed = [of(1, "main", "production", "a1"), of(2, "fix", "main", "b1")];
        for (goes, last) in [("main", "landed #2 by mac"), ("production", "back #2: it merges into production now, not into main as the card showed")] {
            let w = Fake::default();
            w.script(1, vec![confirmed[0].clone()]);
            w.script(2, vec![of(2, "fix", goes, "b1")]);
            assert_eq!(card(&w, &confirmed).1.last().unwrap(), last);
        }
        for (name, lives) in [("main", true), ("Main", true), ("live", true), ("Develop", true), ("staging", true), ("part-1", false), ("", false)] {
            let chain = Chain::new("m1", "d1", None, "mac", &[of(1, name, "dev", "a1")], 0);
            assert_eq!(below(&chain, name).is_none(), lives || name.is_empty(), "{name}");
        }
    }

    /// What goes into main comes last on a card, so a PR stacked on it goes into its branch first and gives it a
    /// new commit: the chain's own, with nothing in it but what the card showed.
    #[test]
    fn a_stack_into_main_lands_whole() {
        let read = |sha: &str| Pr { review: Some(crate::reviews::Brief { status: "agreed".into(), sha: "a1".into(), ..Default::default() }), ..into(1, "main", sha) };
        let not_read = "back #1: it got a commit since the merge was confirmed, and its reviewer hasn't agreed to that";
        // m2 is the commit #2's merge made.
        for (how, before, brings, last) in [
            ("just that", [("m2", "a1")], Brings::Changed, "landed #1 by mac"),
            ("with a migration, as #2's card showed", [("m2", "a1")], migration(), "landed #1 by mac"),
            ("on a commit nobody asked for", [("m2", "x9")], Brings::Changed, not_read),
        ] {
            let w = Fake { before: before.into(), ..Default::default() };
            w.script(2, vec![into(2, "part-1", "b1")]);
            w.script(1, vec![read("m2")]);
            *w.brings.borrow_mut() = [("m2".to_string(), brings)].into();
            let (_, did, _) = card(&w, &[into(2, "part-1", "b1"), read("a1")]);
            assert_eq!(did.last().unwrap(), last, "{how}: {did:?}");
            assert_eq!(w.weighed.get(), if last == not_read { 1 } else { 0 }, "{how}");
        }
        // Two on top of it, one after the other. And a commit on top of theirs is somebody's.
        for (head, last) in [("m3", "landed #1 by mac"), ("x9", not_read)] {
            let w = Fake { before: [("m2", "a1"), ("m3", "m2"), ("x9", "m3")].into(), ..Default::default() };
            w.script(2, vec![into(2, "part-1", "b1")]);
            w.script(3, vec![into(3, "part-1", "c1")]);
            w.script(1, vec![read(head)]);
            *w.brings.borrow_mut() = [("x9".to_string(), Brings::Changed)].into();
            assert_eq!(card(&w, &[into(2, "part-1", "b1"), into(3, "part-1", "c1"), read("a1")]).1.last().unwrap(), last);
        }
        // It fell behind besides: what its session's fix changes is compared with the branch as the chain left it.
        let w = Fake { before: [("m2", "a1")].into(), ..Default::default() };
        w.script(2, vec![into(2, "part-1", "b1")]);
        w.script(1, vec![Pr { merge_state: "behind".into(), ..read("m2") }, read("a3")]);
        *w.brings.borrow_mut() = [("a3".to_string(), Brings::Same)].into();
        let (chain, did, _) = card(&w, &[into(2, "part-1", "b1"), read("a1")]);
        assert_eq!((did.last().unwrap().as_str(), chain.links[1].known()), ("landed #1 by mac", "m2"));
    }

    /// Whose change on the card counts as shown for which: those of its own stack, both ways.
    #[test]
    fn a_stack_is_those_built_on_one_another() {
        let chain = Chain::new("m1", "d1", None, "mac", &[into(4, "part-2", "d1"), into(2, "part-1", "b1"), into(3, "part-1", "c1"), into(1, "main", "a1"), into(5, "main", "e1")], 0);
        for (n, with) in [(1, vec![4, 2, 3]), (2, vec![1, 4]), (3, vec![1]), (4, vec![2, 1]), (5, vec![])] {
            let link = chain.links.iter().find(|l| l.number == n).unwrap();
            assert_eq!(stack(&chain, link).iter().map(|l| l.number).collect::<Vec<_>>(), with, "#{n}");
        }
    }

    /// Stopped while the PR in turn was looked at: nothing is merged and nobody is asked any more.
    #[test]
    fn a_stop_counts_until_right_before_the_merge() {
        for merge_state in ["clean", "behind"] {
            let w = Fake { stop_at: 2, ..Default::default() };
            w.script(1, vec![into(1, "dev", "a1")]);
            w.script(2, vec![Pr { merge_state: merge_state.into(), ..into(2, "dev", "b1") }]);
            let (chain, did, _) = card(&w, &[into(1, "dev", "a1"), into(2, "dev", "b1")]);
            assert_eq!(did, ["merge #1 at a1", "landed #1 by mac"], "{merge_state}");
            assert!(chain.stopped && chain.over());
        }
    }

    /// Stopped while GitHub was asked right before the merge: the chain is over in that same look,
    /// and says of that PR what it said before, not that it merges.
    #[test]
    fn a_stop_right_before_the_merge_ends_the_chain_there() {
        let w = Fake { stop_in: 1, ..Default::default() };
        w.script(1, vec![into(1, "dev", "a1")]);
        w.script(2, vec![into(2, "dev", "b1")]);
        let mut chain = Chain::new("m6", "d1", None, "mac", &[into(1, "dev", "a1"), into(2, "dev", "b1")], 0);
        for l in &mut chain.links {
            (l.seen, l.agreed) = (if l.number == 1 { "a1" } else { "b1" }.into(), true);
        }
        let before = chain.links[0].step.clone();
        assert_eq!(tick(&mut chain, &w, 0), Tick::Over);
        assert_eq!((chain.stopped, &chain.links[0].step), (true, &before));
        assert_eq!(*w.did.borrow(), ["merge #1 stopped"]);
    }

    /// PR 1 as its card showed it (head `a1`, agreed there or not), and what comes after the press.
    fn pressed(w: &Fake, agreed: bool, looks: Vec<Pr>, brings: &[(&str, Brings)]) -> (Chain, Vec<String>, u64) {
        w.script(1, looks);
        *w.brings.borrow_mut() = brings.iter().map(|(sha, b)| (sha.to_string(), b.clone())).collect();
        let mut chain = Chain::new("m9", "d1", None, "mac", &[pr(1, "open", "mergeable", "clean", "passing", "a1")], 0);
        (chain.links[0].seen, chain.links[0].agreed) = ("a1".into(), agreed);
        let end = run(&mut chain, w, 0);
        let did = w.did.borrow().clone();
        (chain, did, end)
    }

    fn at(sha: &str, state: &str, review: Option<(&str, &str)>) -> Pr {
        let review = review.map(|(status, sha)| crate::reviews::Brief { status: status.into(), sha: sha.into(), ..Default::default() });
        Pr { review, ..pr(1, "open", "mergeable", state, "passing", sha) }
    }

    fn migration() -> Brings {
        Brings::New("a database migration (db/migrations/0042_orders.sql)".into())
    }

    /// A commit nobody in the chain asked for, pushed after the press and before the PR's turn.
    #[test]
    fn a_commit_after_the_press_goes_along_only_while_it_brings_nothing_new() {
        let new = "back #1: a commit pushed since the merge was confirmed brings something its card didn't show: a database migration (db/migrations/0042_orders.sql)";
        let unread = "back #1: it got a commit since the merge was confirmed, and its reviewer hasn't agreed to that";
        for (how, brings, review, last) in [
            ("no review", Brings::Changed, None, "landed #1 by mac"),
            ("its reviewer agreed to it", Brings::Changed, Some(("agreed", "a2")), "landed #1 by mac"),
            ("agreed to the one before", Brings::Changed, Some(("agreed", "a1")), unread),
            ("being read", Brings::Changed, Some(("reviewing", "")), unread),
            ("only its base merged in", Brings::Same, Some(("agreed", "a1")), "landed #1 by mac"),
            ("a migration", migration(), None, new),
            ("a migration its reviewer agreed to", migration(), Some(("agreed", "a2")), new),
        ] {
            let (_, did, _) = pressed(&Fake::default(), true, vec![at("a2", "clean", review)], &[("a2", brings)]);
            assert_eq!(did.last().unwrap(), last, "{how}: {did:?}");
            assert_eq!(did.iter().any(|d| d.starts_with("merge #1")), last.starts_with("landed"), "{how}");
        }
        // And one that fell behind besides: it is back before anything is asked for it, not taken for the fix.
        let (_, did, _) = pressed(&Fake::default(), true, vec![at("a2", "behind", None)], &[("a2", migration())]);
        assert_eq!(did, [new]);
        // As the card showed it: nothing to weigh.
        let w = Fake::default();
        let (_, did, _) = pressed(&w, false, vec![at("a1", "clean", Some(("changes", "")))], &[]);
        assert_eq!((did.last().unwrap().as_str(), w.weighed.get()), ("landed #1 by mac", 0));
    }

    /// The fix the chain asked for is seen through without a question: it waits for its reviewer.
    /// But not past something its card didn't show.
    #[test]
    fn the_chains_own_fix_waits_for_its_reviewer_and_stops_at_something_new() {
        let behind = |r| vec![at("a1", "behind", r), at("a1", "behind", r)];
        let seen = Some(("agreed", "a1"));
        let fixed = |w: &Fake, agreed, then: Vec<Pr>, b| {
            let (chain, did, end) = pressed(w, agreed, behind(seen).into_iter().chain(then).collect(), &[("a2", b)]);
            assert!(did[0].starts_with("ask t1 to fix #1"), "{did:?}");
            (chain, did.last().unwrap().clone(), end)
        };
        let reading = || at("a2", "clean", Some(("reviewing", "")));
        // Its reviewer reads the fix, then agrees: merged, and what it changes was asked once.
        let w = Fake::default();
        let (chain, last, _) = fixed(&w, true, vec![at("a2", "clean", seen), reading(), reading(), at("a2", "clean", Some(("agreed", "a2")))], Brings::Changed);
        assert_eq!((last.as_str(), w.weighed.get()), ("landed #1 by mac", 1), "{chain:?}");
        // Never: back to the user, once, after as long as a fix may take; at once when its review is over.
        let hasnt = "back #1: its reviewer hasn't agreed to its session's fix";
        let (_, last, end) = fixed(&Fake::default(), true, vec![reading()], Brings::Changed);
        assert!(last == hasnt && (FIX_MS..FIX_MS + 6 * POLL_MS).contains(&end), "{last} {end}");
        for over in ["stuck", "ended"] {
            let (_, last, end) = fixed(&Fake::default(), true, vec![at("a2", "clean", Some((over, "")))], Brings::Changed);
            assert!(last == hasnt && end < 6 * POLL_MS, "{over}: {last} {end}");
        }
        // Its reviewer wants changes, and its session has ended: nobody makes them, so that isn't waited for. While it
        // is there it is, and so is a reviewer that only reads.
        let looks = (GRACE_MS / POLL_MS) as usize;
        for (gone, status, why) in [(looks * 9, "changes", "back #1: its reviewer wants changes to its session's fix, and that session has ended"), (looks - 2, "changes", hasnt), (looks * 9, "reviewing", hasnt)] {
            let w = Fake { gone: RefCell::new([vec![false], vec![true; gone]].concat().into()), ..Default::default() };
            let (_, last, end) = fixed(&w, true, vec![at("a2", "clean", Some((status, "")))], Brings::Changed);
            assert!(last == why && (end < FIX_MS) == (why != hasnt), "{status} {gone}: {last} {end}");
        }
        // The same change on a newer base needs nobody; nor does a PR the user confirmed without its reviewer's word.
        assert_eq!(fixed(&Fake::default(), true, vec![at("a2", "clean", seen)], Brings::Same).1, "landed #1 by mac");
        assert_eq!(fixed(&Fake::default(), false, vec![reading()], Brings::Changed).1, "landed #1 by mac");
        // A new migration in it is the user's, whatever its reviewer says.
        let (_, last, _) = fixed(&Fake::default(), true, vec![at("a2", "clean", Some(("agreed", "a2")))], migration());
        assert_eq!(last, "back #1: its session's fix brings something its card didn't show: a database migration (db/migrations/0042_orders.sql)");
    }

    #[test]
    fn a_new_commit_github_cant_tell_about_isnt_merged() {
        let (_, did, end) = pressed(&Fake::default(), true, vec![at("a2", "clean", None)], &[]);
        assert_eq!(did, ["back #1: GitHub couldn't say what its new commit changes"]);
        assert!((RECOMPUTE_MS..RECOMPUTE_MS + 3 * POLL_MS).contains(&end), "{end}");
        // Only that wait counts, not the time its session took for the fix before.
        let slow = (0..RECOMPUTE_MS / POLL_MS + 4).map(|_| at("a1", "behind", None)).chain([at("a2", "clean", None)]).collect();
        let (_, did, _) = pressed(&Fake { silent: 1, ..Default::default() }, true, slow, &[("a2", Brings::Changed)]);
        assert_eq!(did.last().unwrap(), "landed #1 by mac", "{did:?}");
    }

    #[test]
    fn its_session_is_asked_in_words_it_can_act_on() {
        let p = pr(1375, "open", "mergeable", "behind", "passing", "x");
        let t = fix_request(&Pr { repo: "acme/api".into(), head: "menu-photos".into(), ..p }, "behind", Some(1374));
        assert!(
            t.starts_with(
                "The user asked the tower to merge PR #1375 (acme/api, branch menu-photos) into dev in order with the others after #1374 went in, but its branch is behind dev and the repo wants it up to date. \
                 On the PR's branch, bring its branch up to date with dev (merge dev into the branch, run the tests), push, and end your turn. \
                 The tower merges it by itself once GitHub sees it clean: don't merge it yourself.\n\n\
                 Look first which branch you are on (`git branch --show-current`): this is about menu-photos, and only about it.\n\nOn another branch: "
            ),
            "{t}"
        );
    }
}
