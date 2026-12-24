//! A PR that conflicts with its base, or fell behind it (the repo wants
//! branches up to date), is its session's to fix, not the user's to look at.
//!
//! - **Its session is told**, through the queue, once for each new conflict
//!   (`ask_text`): bring the branch up to date with its base, resolve the
//!   conflicts keeping what both sides meant, run its checks again, push.
//!   By itself the tower asks no other: one that is gone leaves the PR to the
//!   user. At their press it is another of the space in the PR's repo that is
//!   free, else one started there (the daemon's `fixes`). That one is told
//!   whose branch it is, and to work on it in a worktree of its own
//!   (`on_its_branch`): it has a branch, and work, of its own.
//! - **Only while it is true, once per head**: GitHub's "unknown" (still
//!   working out whether it merges) is no conflict. A notice still waiting
//!   in the session's queue when the PR merges cleanly again is taken back,
//!   and a push made before the session read it (another session's, or its
//!   own fix) is no failed try: the waiting notice stands for the new head
//!   too, and nothing more is sent. A head is asked about once.
//! - **Meanwhile it is not the user's**: in no merge decision
//!   (`Pr::ready_for_user`), its chip says who is fixing it (`line`). Once
//!   GitHub says it merges cleanly again, it comes to the user as any PR
//!   that waits for a merge.
//! - **Back to the user, once**: the session says it can't (`tower pr
//!   cant-fix`), or two tries didn't fix it (it pushed and it still
//!   conflicts), or it pushed nothing within `FIX_MS` of reading it; or its
//!   session is gone for `reopen::GRACE_MS`, or ended before it pushed. Then
//!   it is on its merge card, with why.
//! - **A notice unread for `FIX_MS`** (its session is busy, or waits for the
//!   user itself) is on that card too, and stays in the queue: whichever
//!   comes first has it (`Fix::busy`). Has the session a card of its own with
//!   the user, that one says it instead (`beside_line`).
//!
//! A check that failed is repaired much the same way (`crate::failed`): by
//! itself only with `[prs] repair_failed_checks` on; at the user's press always.
//!
//! A PR the user's "Merge all N" is merging is the chain's (`crate::merges`,
//! which asks its session itself): left alone here.

use serde::{Deserialize, Serialize};

use crate::failed::CHECKS;
use crate::prs::Pr;

/// A try with nothing pushed counts as failed after this long.
pub const FIX_MS: u64 = 60 * 60_000;
/// Tries before it is the user's.
pub const TRIES: u32 = 2;
/// Why a PR nobody was asked about by itself is the user's. (Gone, or Herdr
/// didn't answer for it: the same to the user.)
pub const NOBODY: &str = "its session can't be reached, and nobody else was asked";
pub const ENDED: &str = "the session on it ended before it pushed anything";
/// Why it is the user's too while its notice still waits (`Fix::busy`).
pub const BUSY: &str = "its session is busy and hasn't read it yet";

/// Its session asked to fix it, and how that goes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fix {
    /// `conflicts`, `behind` or `checks` (`crate::failed`).
    pub what: String,
    /// The session asked (its address) and its name.
    pub to: String,
    pub to_name: String,
    /// Its head commit when asked: a new one is its push.
    pub head_asked: String,
    /// The branch it went into when asked, as the request names it (empty: not known).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base: String,
    /// When it was asked (when the notice reached the session, once it waited in its queue).
    pub asked_ms: u64,
    pub tries: u32,
    /// It came back to the user (why): it is theirs now, and isn't asked again for this conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub back: Option<String>,
    /// The notice's id in the session's queue while it waits there, unread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<u64>,
    /// Somebody is being asked right now and nobody has it yet (`to` is
    /// empty): the run of the tower that asks (`run`). Starting a session
    /// takes minutes, and meanwhile the PR is nobody else's to ask about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asking: Option<u64>,
    /// Since when the session it was given to has been gone, with nothing
    /// pushed; or, with `to` empty, its own, so that nobody could be asked yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gone_ms: Option<u64>,
    /// Unread for `FIX_MS`, and its session has a card of its own with the
    /// user (this decision): that one says it too, and there is no second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
}

/// How long starting a session to fix one may take, until it is given up.
pub const START_MS: u64 = 180_000;

/// This run of the tower. What an earlier one was asking when it ended never comes to an end by itself.
pub fn run() -> u64 {
    static RUN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RUN.get_or_init(crate::history::now_ms)
}

impl Fix {
    /// Somebody is about to be asked to fix `what` of `pr`.
    pub fn claim(pr: &Pr, what: &str, tries: u32, now: u64) -> Fix {
        Fix { what: what.into(), head_asked: pr.head_sha.clone(), asked_ms: now, tries, asking: Some(run()), ..Default::default() }
    }

    /// Somebody is being asked right now. An earlier run of the tower was:
    /// so for as long as the session it was starting may still come up
    /// (it is found then, not started twice); after that, nobody has it.
    pub fn held(&self, now: u64) -> bool {
        self.asking.is_some_and(|by| by == run() || now.saturating_sub(self.asked_ms) < START_MS)
    }

    /// The user has it too while its notice still waits for a session that is
    /// busy: whichever comes first has it.
    pub fn busy(&self) -> bool {
        self.queued.is_some() && self.back.as_deref() == Some(BUSY)
    }

    /// Nobody has it yet: its session wasn't there to be asked, and is looked for again.
    pub fn unasked(&self) -> bool {
        self.to.is_empty() && self.back.is_none() && self.gone_ms.is_some()
    }

    /// Nobody was ever asked about it, and nobody is: its session has it, as it
    /// never handed it to the user, but isn't there (`daemon::fixes::left_alone`).
    pub fn looked_for(&self) -> bool {
        self.unasked() && self.tries == 0
    }

    /// `what` of `pr` with nobody asked about it: its session hasn't been there since `since`.
    /// `tries`: 0 when nobody is to be (`looked_for`).
    pub fn nobody(pr: &Pr, what: &str, tries: u32, since: u64, now: u64) -> Fix {
        Fix { what: what.into(), head_asked: pr.head_sha.clone(), asked_ms: now, tries, gone_ms: Some(since), ..Default::default() }
    }

    /// Its session has read the notice: it is on it from now on, and the user no longer.
    pub fn read(self, now: u64) -> Fix {
        Fix { queued: None, beside: None, back: self.back.filter(|b| b != BUSY), asked_ms: now, ..self }
    }

    /// Somebody has it or is being asked, and it isn't back with the user.
    pub fn taken(&self) -> bool {
        self.back.is_none() && (!self.to.is_empty() || self.asking.is_some())
    }
}

/// What keeps it from merging that its session fixes: `conflicts` or
/// `behind`, else `checks` that failed, while the tower asks about those by
/// itself or a session was asked already.
pub fn trouble(pr: &Pr) -> Option<&'static str> {
    // GitHub still working it out (after a push, or a change of its base) is no conflict yet.
    if !pr.open() || pr.draft || unknown(pr) {
        return None;
    }
    if pr.mergeable == "conflicting" || pr.merge_state == "dirty" {
        Some("conflicts")
    } else if pr.merge_state == "behind" {
        Some("behind")
    } else if crate::failed::by_itself(pr) || crate::failed::real(pr) && repair(pr).is_some() {
        Some(CHECKS)
    } else {
        None
    }
}

/// What the user's press has fixed: `trouble`, and a failed check whatever the switch says.
pub fn for_press(pr: &Pr) -> Option<&'static str> {
    trouble(pr).or_else(|| (!pr.draft && crate::failed::real(pr)).then_some(CHECKS))
}

/// The button a merge card's PR gets for its conflicts: "Resolve conflicts"
/// (or "Bring up to date", only behind its base; "Have it repaired" for a
/// check that really failed) while nobody is on them; None when it merges
/// cleanly or its session is fixing it.
pub fn button(pr: &Pr) -> Option<&'static str> {
    let what = for_press(pr)?;
    // (Or somebody is being asked right now.)
    if pr.fix.as_ref().is_some_and(|f| f.taken()) {
        return None;
    }
    Some(match what {
        "conflicts" => "Resolve conflicts",
        CHECKS => "Have it repaired",
        _ => "Bring up to date",
    })
}

/// What stands for a log's lines on the card: they are read when the button is pressed.
const LOG: &str = "[the lines of its log that say what failed]";

/// What that button sends (`daemon::fixes::resolve`): to its own session, as
/// far as that is there. (Another one at its address by now is told as any other: `Pr::strangers`.)
pub fn sends(pr: &Pr) -> Option<crate::decisions::Sends> {
    let label = button(pr)?;
    let (checks, own) = (for_press(pr) == Some(CHECKS), !pr.session.is_empty() && !pr.strangers.contains(&pr.session));
    let text = if checks {
        let quotes: Vec<_> = crate::failed::to_repair(pr).map(|r| (r.clone(), Some(LOG.to_string()))).collect();
        crate::failed::ask_text(pr, 1, own, &quotes)
    } else {
        ask_text(pr, for_press(pr)?, 1, &pr.key(), own)
    };
    let log = if checks { "The log is read when you press." } else { "" };
    let other = if own { "If another session gets this, because its own is gone, it hears that the PR isn't its own." } else { "" };
    crate::decisions::Sends::more(&pr.key(), label, text, format!("{log} {other}").trim())
}

/// A press on that button, which would send another text than the card showed.
#[derive(Debug)]
pub struct Other;

impl std::fmt::Display for Other {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Not sent: the PR changed since its card was shown, and so did what this button sends. Please look again.")
    }
}

impl std::error::Error for Other {}

/// `shown`: the text the card showed for it, when its sender says so. (With
/// no button any more, the press itself says why.)
pub fn still(pr: &Pr, shown: Option<&str>) -> Result<(), Other> {
    match (shown, sends(pr)) {
        (Some(shown), Some(now)) if now.text != shown => Err(Other),
        _ => Ok(()),
    }
}

/// Its session's repair of failed checks, asked for or back with the user.
fn repair(pr: &Pr) -> Option<&Fix> {
    pr.fix.as_ref().filter(|f| f.what == CHECKS)
}

/// GitHub is still working out whether it merges cleanly (right after a push, or a change of its base).
fn unknown(pr: &Pr) -> bool {
    pr.mergeable == "unknown" || pr.merge_state == "unknown"
}

/// Its session is on it (asked, not back with the user).
fn fixing(pr: &Pr) -> bool {
    pr.fix.as_ref().is_some_and(|f| f.back.is_none())
}

/// Whether its merge is the user's now: nothing to fix, or the fix came
/// back to them. One its session is fixing stays out until GitHub says it
/// merges cleanly (not while GitHub works its push out).
pub fn with_user(pr: &Pr) -> bool {
    if pr.fix.as_ref().is_some_and(|f| f.back.is_some()) {
        return true;
    }
    // A repair of its checks is over once they passed, not while they run again.
    if repair(pr).is_some() || crate::failed::reading(pr) {
        return false;
    }
    trouble(pr).is_none() && !(fixing(pr) && pr.open() && !pr.draft && unknown(pr))
}

/// What to do about it now.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Nothing,
    /// Ask its session (this many tries now).
    Ask { what: &'static str, tries: u32 },
    /// It merges cleanly again: the fix is done (and a notice still queued is taken back).
    Clear,
    /// A new head that still conflicts, pushed before its session read the
    /// notice: the notice stands for it (no failed try, nothing sent).
    Follow,
    /// It is the user's (why), once.
    Back(String),
}

/// What to do about `pr` at `now`. `unread`: the notice still waits in its session's queue.
pub fn step(pr: &Pr, now: u64, unread: bool) -> Act {
    let trouble = trouble(pr);
    let Some(f) = &pr.fix else {
        return match trouble {
            Some(CHECKS) => match crate::failed::may_ask(pr) {
                Ok(tries) => Act::Ask { what: CHECKS, tries },
                Err(why) => Act::Back(why),
            },
            Some(what) => Act::Ask { what, tries: 1 },
            None => Act::Nothing,
        };
    };
    // Being asked about right now: whatever GitHub says meanwhile, that comes to its end first.
    if f.held(now) {
        return Act::Nothing;
    }
    if f.what == CHECKS {
        return crate::failed::step(pr, f, trouble, now, unread);
    }
    let Some(what) = trouble.filter(|t| *t != CHECKS) else {
        // Pushed, and GitHub hasn't worked it out again yet: wait for it.
        if pr.open() && !pr.draft && unknown(pr) && (f.back.is_none() || f.busy()) {
            return Act::Nothing;
        }
        // Fixed (or closed, merged, back to a draft): done with; a new conflict is asked anew.
        return Act::Clear;
    };
    if f.back.is_some() && !f.busy() {
        return Act::Nothing;
    }
    // The tower ended while it was asking, or its session wasn't there: asked again.
    if f.asking.is_some() || f.unasked() {
        return Act::Ask { what, tries: f.tries.max(1) };
    }
    let pushed = pr.head_sha != f.head_asked;
    if unread {
        // Nothing its session did failed yet: it hasn't read the notice.
        return if pushed { Act::Follow } else { Act::Nothing };
    }
    if pushed {
        let why = match what {
            "conflicts" => format!("it still conflicts with {} after its session's update", pr.base),
            _ => format!("it is still behind {} after its session's update", pr.base),
        };
        return if f.tries >= TRIES { Act::Back(why) } else { Act::Ask { what, tries: f.tries + 1 } };
    }
    // Once per head: nothing pushed in time is no reason to say it again, it is the user's.
    if now.saturating_sub(f.asked_ms) >= FIX_MS {
        return Act::Back(format!("its session didn't push a fix within {} minutes", FIX_MS / 60_000));
    }
    Act::Nothing
}

/// A PR as a message to a session names it: from the store, a merge card, a review.
#[derive(Debug, Clone, Copy)]
pub struct On<'a> {
    pub repo: &'a str,
    pub number: u64,
    pub head: &'a str,
    pub base: &'a str,
}

impl<'a> From<&'a Pr> for On<'a> {
    fn from(p: &'a Pr) -> Self {
        On { repo: &p.repo, number: p.number, head: &p.head, base: &p.base }
    }
}

impl<'a> From<&'a crate::decisions::PrRef> for On<'a> {
    fn from(p: &'a crate::decisions::PrRef) -> Self {
        On { repo: &p.repo, number: p.number, head: &p.head, base: &p.base }
    }
}

impl<'a> From<&'a crate::reviews::Review> for On<'a> {
    fn from(r: &'a crate::reviews::Review) -> Self {
        On { repo: &r.repo, number: r.number, head: &r.head, base: &r.base }
    }
}

impl<'a> On<'a> {
    /// Its branch; `<branch>` when the tower doesn't know it yet (`find` says how to).
    pub fn branch(&self) -> &'a str {
        if self.head.trim().is_empty() { "<branch>" } else { self.head.trim() }
    }

    fn target(&self) -> &'a str {
        if self.base.trim().is_empty() { "<base>" } else { self.base.trim() }
    }

    /// How to find what the tower doesn't know; `base`: the text names that too.
    fn find(&self, base: bool) -> String {
        let unknown: Vec<&str> = [(self.head, "<branch>", true), (self.base, "<base>", base)].into_iter().filter(|(known, _, named)| *named && known.trim().is_empty()).map(|(_, name, _)| name).collect();
        if unknown.is_empty() {
            return String::new();
        }
        format!(" (`gh pr view {} --repo {} --json headRefName,baseRefName` says what {} is.)", self.number, self.repo, unknown.join(" and "))
    }
}

/// Where a session works on a PR, and how it pushes: every message that has
/// one change a PR ends with this, so none can forget it (`ask_text`,
/// `merges::fix_request`, `decisions::pr_note_text`, `reviews::owner_note`,
/// `reviews::stuck_decision`). The PR's own session may be on another branch
/// by now: it has several PRs, or it took this one over from a session that
/// is gone (`Prs::reown`). Its middle part is only for one that is: the rest
/// is for everybody. `base`: it is to bring in the base.
pub fn on_its_branch(prs: &[On], base: bool) -> String {
    let look = "Look first which branch you are on (`git branch --show-current`)";
    match prs {
        [pr] => format!(
            "{look}: this is about {head}, and only about it.{find}\n\nOn another branch: {beside}\n\nOn either: {always}",
            head = pr.branch(),
            find = pr.find(base),
            beside = beside(prs, base),
            always = always(pr.branch()),
        ),
        _ => {
            let each: Vec<String> = prs.iter().map(|p| format!("{} for PR #{}{}", p.branch(), p.number, p.find(base))).collect();
            format!(
                "{look}. Each PR has its own: {}. Take them one after another, each only on its own branch.\n\nFor one whose branch you aren't on: {}\n\nOn any of them: {}",
                each.join(", "),
                beside(prs, base),
                always("that branch"),
            )
        }
    }
}

/// What holds wherever it works on `head`.
fn always(head: &str) -> String {
    format!("no force push, no rebase. If a push is refused, somebody else pushed: take in what is on {head} by now, then push again.")
}

/// How to work on a PR's branch beside the branch a session is on: in a
/// folder of its own, and never by a bare `git merge`. A session's shell goes
/// back to its own folder between two commands: "do it all in that folder"
/// put the base into the session's own branch.
fn beside(prs: &[On], base: bool) -> String {
    let repo = prs.first().map(|p| p.repo).unwrap_or_default();
    let (head, into, number) = match prs {
        [pr] => (pr.branch(), pr.target(), pr.number.to_string()),
        _ => ("<branch>", "<base>", "<number>".to_string()),
    };
    let name = format!("{}-pr-{number}", crate::prscore::folder_name(repo));
    let base = if base { format!("- To bring in the base: `cd \"<folder>\" && git fetch origin {into} && git merge FETCH_HEAD`.\n") } else { String::new() };
    format!(
        "leave it and your uncommitted work as they are, and work in a folder of its own. `<folder>` is its full path: `{name}` next to the top folder of your checkout of {repo} \
         (what `git rev-parse --show-toplevel` says, then `/../{name}`).\n\
         - Make it: `git fetch origin {head} && git worktree add --detach \"<folder>\" FETCH_HEAD`. \
         There from last time: `cd \"<folder>\" && git fetch origin {head} && git checkout --detach FETCH_HEAD`, but with anything uncommitted or unpushed in it, take another name.\n\
         - Begin every command with `cd \"<folder>\" &&`, the tests too: your shell can go back to your own folder in between, and a change there lands on your own branch.\n\
         {base}\
         - To push: `cd \"<folder>\" && git push origin HEAD:{head}`. Refused: `cd \"<folder>\" && git fetch origin {head} && git merge FETCH_HEAD`, then push again."
    )
}

/// Where a session asked to repair a PR works on it. `own`: it is the PR's
/// own; another one always works beside its own branch. `base`: it is to bring in the base.
pub(crate) fn place(on: On, own: bool, base: bool) -> String {
    if own {
        return on_its_branch(&[on], base);
    }
    format!("Whatever branch you are on, {}{}\n\n{}", beside(&[on], base), on.find(base), crate::merges::capital(&always(on.branch())))
}

/// What a session is told (`tries`: this is the second time). `own`: it is
/// the PR's own session.
/// (Failed checks have their own: `failed::ask_text`.)
pub fn ask_text(pr: &Pr, what: &str, tries: u32, key: &str, own: bool) -> String {
    let on = On::from(pr);
    let (head, base) = (on.branch(), on.target());
    let why = match what {
        "conflicts" => format!("conflicts with {base}"),
        _ => format!("is behind {base}, and the repo wants branches up to date before they merge"),
    };
    let again = match (tries > 1, own) {
        (false, _) => "",
        (_, true) => " Your last update didn't fix it: GitHub still says so.",
        (_, false) => " The last update didn't fix it: GitHub still says so.",
    };
    let resolve = if what == "conflicts" { format!(", resolve the conflicts keeping what both sides meant ({} and what landed on the base)", if own { "yours" } else { "the PR's" }) } else { String::new() };
    let (whose, over) = if own { ("Your PR", "") } else { ("PR", " It isn't your PR: its own session can't take it up, and you take it over.") };
    let place = place(on, own, true);
    format!(
        "{whose} #{n} ({repo}, branch {head}) {why}, so it can't be merged.{again}{over} \
         On the PR's branch, bring {head} up to date: fetch and merge the latest {base} into it{resolve}, \
         run its checks and tests again, and push it to origin/{head}. \
         Merge nothing into the base yourself: once GitHub sees the PR merging cleanly, it goes to the user to merge. \
         If you can't resolve it, say so and why with `tower pr cant-fix {key} \"<why>\"`, and end your turn.\n\n{place}",
        n = pr.number,
        repo = pr.repo,
    )
}

/// What the card its session has with the user says of it (`Fix::beside`).
pub fn beside_line(pr: &Pr) -> Option<String> {
    let f = pr.fix.as_ref().filter(|f| f.beside.is_some() && pr.open())?;
    Some(match f.what.as_str() {
        "conflicts" => format!("Its PR #{} has a conflict, too.", pr.number),
        CHECKS => format!("Its PR #{} has a failed check, too.", pr.number),
        _ => format!("Its PR #{} is behind {}, too.", pr.number, pr.base),
    })
}

/// Its chip's line while a session fixes it, or once that came back: None otherwise.
pub fn line(pr: &Pr) -> Option<String> {
    let f = pr.fix.as_ref()?;
    if f.what == CHECKS {
        return crate::failed::line(pr, f);
    }
    trouble(pr).filter(|t| *t != CHECKS)?;
    let who = if f.to_name.is_empty() { f.to.as_str() } else { f.to_name.as_str() };
    if f.asking.is_some() && f.back.is_none() {
        return Some(match f.what.as_str() {
            "conflicts" => format!("A session is being asked to resolve its conflicts with {}.", pr.base),
            _ => format!("A session is being asked to bring it up to date with {}.", pr.base),
        });
    }
    if f.unasked() {
        return Some(match f.what.as_str() {
            "conflicts" => format!("Its session isn't there right now: it is looked for again, to resolve its conflicts with {}.", pr.base),
            _ => format!("Its session isn't there right now: it is looked for again, to bring it up to date with {}.", pr.base),
        });
    }
    if f.queued.is_some() && f.back.is_none() {
        return Some(match f.what.as_str() {
            "conflicts" => format!("{who} is asked to resolve its conflicts with {} once its turn is over.", pr.base),
            _ => format!("{who} is asked to bring it up to date with {} once its turn is over.", pr.base),
        });
    }
    let doing = match f.what.as_str() {
        "conflicts" => format!("resolving its conflicts with {}", pr.base),
        _ => format!("bringing it up to date with {}", pr.base),
    };
    Some(match &f.back {
        Some(why) => format!("Not fixed: {why}. Yours to look at."),
        None => format!("Being fixed by {who}: {doing}."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(mergeable: &str, merge_state: &str, sha: &str) -> Pr {
        Pr { repo: "eyzhub/eyzflow".into(), number: 841, base: "dev".into(), state: "open".into(), mergeable: mergeable.into(), merge_state: merge_state.into(), head_sha: sha.into(), session: "t13y".into(), ..Default::default() }
    }

    fn asked(p: Pr, tries: u32, at: u64) -> Pr {
        let fix = Fix { what: "conflicts".into(), to: "t13y".into(), to_name: "eyzflow".into(), head_asked: p.head_sha.clone(), asked_ms: at, tries, ..Default::default() };
        Pr { fix: Some(fix), ..p }
    }

    #[test]
    fn a_conflict_is_its_sessions_to_fix_once_and_the_user_sees_it_only_when_it_merges() {
        let clean = pr("mergeable", "clean", "a1");
        assert_eq!((trouble(&clean), step(&clean, 0, false), with_user(&clean)), (None, Act::Nothing, true));
        // It conflicts: its session is asked; the user isn't shown it.
        let dirty = pr("conflicting", "dirty", "a1");
        assert_eq!((trouble(&dirty), step(&dirty, 0, false), with_user(&dirty)), (Some("conflicts"), Act::Ask { what: "conflicts", tries: 1 }, false));
        assert_eq!(trouble(&pr("mergeable", "behind", "a1")), Some("behind"));
        // Asked: nothing more while it works on it (no second message).
        let p = asked(dirty, 1, 1_000);
        assert_eq!(step(&p, 1_000 + 30 * 60_000, false), Act::Nothing);
        assert_eq!(line(&p).as_deref(), Some("Being fixed by eyzflow: resolving its conflicts with dev."));
        // The notice still waits for its turn to end: nothing is being fixed yet.
        let queued = |merge_state: &str, what: &str| Pr { fix: p.fix.clone().map(|f| Fix { queued: Some(7), what: what.into(), to_name: "cart".into(), ..f }), merge_state: merge_state.into(), mergeable: if what == "behind" { "mergeable" } else { "conflicting" }.into(), ..p.clone() };
        assert_eq!(line(&queued("dirty", "conflicts")).as_deref(), Some("cart is asked to resolve its conflicts with dev once its turn is over."));
        assert_eq!(line(&queued("behind", "behind")).as_deref(), Some("cart is asked to bring it up to date with dev once its turn is over."));
        // It pushed; GitHub works it out again: wait.
        let pushed = Pr { head_sha: "a2".into(), mergeable: "unknown".into(), merge_state: "unknown".into(), ..p.clone() };
        assert_eq!((step(&pushed, 2_000, false), with_user(&pushed)), (Act::Nothing, false), "not the user's until GitHub says it merges");
        // Clean now: the fix is done, and it is the user's to merge.
        let fixed = Pr { mergeable: "mergeable".into(), merge_state: "clean".into(), ..pushed };
        assert_eq!((step(&fixed, 3_000, false), with_user(&fixed), line(&fixed)), (Act::Clear, true, None));
        // A new conflict later is asked anew.
        let again = Pr { fix: None, mergeable: "conflicting".into(), ..fixed };
        assert_eq!(step(&again, 4_000, false), Act::Ask { what: "conflicts", tries: 1 });
        // A draft or a closed PR is nobody's to fix.
        assert_eq!(trouble(&Pr { draft: true, ..pr("conflicting", "dirty", "a1") }), None);
        assert_eq!(trouble(&Pr { state: "closed".into(), ..pr("conflicting", "dirty", "a1") }), None);
    }

    #[test]
    fn two_failed_tries_bring_it_to_the_user_once() {
        // Pushed, and still conflicting: a second try.
        let first = asked(pr("conflicting", "dirty", "a1"), 1, 0);
        let still = Pr { head_sha: "a2".into(), ..first.clone() };
        assert_eq!(step(&still, 5 * 60_000, false), Act::Ask { what: "conflicts", tries: 2 });
        // The second fails too: the user's, with why.
        let second = asked(still, 2, 5 * 60_000);
        let again = Pr { head_sha: "a3".into(), ..second.clone() };
        assert_eq!(step(&again, 10 * 60_000, false), Act::Back("it still conflicts with dev after its session's update".into()));
        // Nothing pushed within the hour: the user's (the same head is never asked about twice).
        assert_eq!(step(&first, FIX_MS - 1, false), Act::Nothing);
        assert_eq!(step(&first, FIX_MS, false), Act::Back("its session didn't push a fix within 60 minutes".into()));
        assert_eq!(step(&second, 5 * 60_000 + FIX_MS, false), Act::Back("its session didn't push a fix within 60 minutes".into()));
        // Back with the user: on their queue, said so, never asked again for it.
        let mut back = again;
        back.fix.as_mut().unwrap().back = Some("it can't keep both: the column was removed on dev".into());
        assert_eq!((step(&back, 20 * 60_000, false), with_user(&back)), (Act::Nothing, true));
        assert_eq!(line(&back).as_deref(), Some("Not fixed: it can't keep both: the column was removed on dev. Yours to look at."));
    }

    #[test]
    fn githubs_unknown_is_no_conflict() {
        // Right after a push or a change of its base GitHub says UNKNOWN, with whatever state it had: nothing to ask.
        for state in ["unknown", "dirty", "blocked"] {
            let p = pr("unknown", state, "a2");
            assert_eq!((trouble(&p), step(&p, 0, false), line(&p)), (None, Act::Nothing, None), "{state}");
        }
        // Asked about a1, a new head still unknown: wait, neither a failed try nor done.
        let p = Pr { head_sha: "a2".into(), mergeable: "unknown".into(), merge_state: "dirty".into(), ..asked(pr("conflicting", "dirty", "a1"), 1, 0) };
        assert_eq!((step(&p, 60_000, false), with_user(&p)), (Act::Nothing, false));
    }

    #[test]
    fn a_notice_unread_in_the_queue_is_no_try_and_is_taken_back_once_resolved() {
        // eyzflow #884: asked at a1 while its session was busy; another session pushes a2, still conflicting.
        let first = asked(pr("conflicting", "dirty", "a1"), 1, 0);
        let moved = Pr { head_sha: "a2".into(), ..first.clone() };
        assert_eq!(step(&moved, 60_000, true), Act::Follow, "no second notice for a push the session never asked for");
        assert_eq!(step(&first, 2 * FIX_MS, true), Act::Nothing, "no hour runs out while it waits unread");
        // Then the conflict is resolved on a new head before the notice is read: taken back, nothing sent.
        let resolved = Pr { head_sha: "448ee669".into(), mergeable: "mergeable".into(), merge_state: "clean".into(), ..first };
        assert_eq!(step(&resolved, 120_000, true), Act::Clear);
        assert_eq!(step(&Pr { fix: None, ..resolved }, 130_000, false), Act::Nothing);
    }

    /// A PR of a made-up shop.
    fn photos() -> Pr {
        Pr { repo: "acme/shop".into(), number: 12, head: "menu-photos".into(), ..pr("conflicting", "dirty", "a1") }
    }

    #[test]
    fn its_session_is_told_what_to_do_and_how_to_say_it_cant() {
        let t = ask_text(&photos(), "conflicts", 1, "acme/shop#12", true);
        assert!(
            t.starts_with(
                "Your PR #12 (acme/shop, branch menu-photos) conflicts with dev, so it can't be merged. \
                 On the PR's branch, bring menu-photos up to date: fetch and merge the latest dev into it, resolve the conflicts keeping what both sides meant \
                 (yours and what landed on the base), run its checks and tests again, and push it to origin/menu-photos."
            ),
            "{t}"
        );
        assert!(
            t.contains(
                "On the PR's branch, bring menu-photos up to date: fetch and merge the latest dev into it, resolve the conflicts keeping what both sides meant \
                 (yours and what landed on the base), run its checks and tests again, and push it to origin/menu-photos."
            ),
            "{t}"
        );
        assert!(t.contains("`tower pr cant-fix acme/shop#12 \"<why>\"`") && t.contains("it goes to the user to merge"), "{t}");
        let t2 = ask_text(&Pr { mergeable: "mergeable".into(), merge_state: "behind".into(), ..photos() }, "behind", 2, "k", true);
        assert!(t2.contains("is behind dev, and the repo wants branches up to date") && t2.contains("Your last update didn't fix it") && !t2.contains("resolve the conflicts"), "{t2}");
    }

    /// Another session of the space was told "fetch and merge origin/dev into
    /// it" and nothing of which branch: it was on its own.
    #[test]
    fn another_session_is_told_whose_branch_it_is_and_to_keep_off_its_own() {
        let t = ask_text(&photos(), "conflicts", 1, "acme/shop#12", false);
        assert!(t.starts_with("PR #12 (acme/shop, branch menu-photos) conflicts with dev, so it can't be merged."), "{t}");
        assert!(t.contains("It isn't your PR: its own session can't take it up") && t.contains("`tower pr cant-fix acme/shop#12"), "{t}");
        let again = ask_text(&photos(), "behind", 2, "k", false);
        assert!(again.contains("The last update didn't fix it"), "{again}");
    }

    /// The PR's own session may be on another branch: it has two PRs, or the
    /// tower gave it the PR of a session that is gone, at its start. Every
    /// message that has one change a PR is here.
    #[test]
    fn every_text_names_the_branch_and_what_to_do_from_another_one() {
        let card = crate::decisions::PrRef::of(&photos());
        let review = crate::reviews::Review { repo: "acme/shop".into(), number: 12, head: "menu-photos".into(), base: "dev".into(), critical: 2, ..Default::default() };
        let stuck = crate::reviews::stuck_decision(&review).2.into_iter().find(|o| o.label == "Side with the reviewer").unwrap().text;
        let texts = [
            ask_text(&photos(), "conflicts", 1, "k", true),
            ask_text(&photos(), "behind", 2, "k", true),
            ask_text(&photos(), "conflicts", 1, "k", false),
            crate::merges::fix_request(&photos(), "conflicts", None),
            crate::merges::fix_request(&photos(), "behind", Some(11)),
            crate::merges::fix_request(&photos(), "checks", None),
            crate::decisions::pr_note_text(&[&card], "Also crop them."),
            crate::reviews::owner_note(&review),
            stuck,
        ];
        for (i, t) in texts.iter().enumerate() {
            for words in [
                "PR #12 (acme/shop",
                "menu-photos, and only about it",
                "leave it and your uncommitted work as they are",
                "`git fetch origin menu-photos && git worktree add --detach \"<folder>\" FETCH_HEAD`",
                "egin every command with `cd \"<folder>\" &&`",
                "`cd \"<folder>\" && git push origin HEAD:menu-photos`",
                "o force push, no rebase",
                "n the PR's branch",
            ] {
                assert!(t.contains(words) || (i == 2 && words.ends_with("only about it")), "{i}: {words}: {t}");
            }
            // First what to do, then where.
            let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{i}: {w}: {t}"));
            assert!(at("n the PR's branch") < at("leave it and your uncommitted"), "{i}: {t}");
            // For everybody: on its own, not inside the part for another branch. And no command there leaves out where it runs.
            let last = t.rsplit("\n\n").next().unwrap();
            assert!(last.contains("o force push, no rebase. If a push is refused, somebody else pushed: take in what is on menu-photos by now") && !last.contains('`'), "{i}: {last}");
            assert_eq!(t.matches("o force push").count(), 1, "said once: {t}");
            let aside = t.split("\n\n").find(|p| p.contains("leave it and your")).unwrap();
            let runs: Vec<&str> = aside.split('`').skip(1).step_by(2).filter(|c| c.contains("git ") && !c.starts_with("git rev-parse")).collect();
            assert!(runs.len() >= 4 && runs.iter().skip(1).all(|c| c.starts_with("cd \"<folder>\" && ")) && runs[0].contains("worktree add"), "{i}: {runs:?}");
            assert_eq!(t.matches("git merge FETCH_HEAD").count(), aside.matches("git merge FETCH_HEAD").count(), "{i}: {t}");
            assert_eq!(t.contains("git fetch origin dev && git merge FETCH_HEAD"), i < 6, "{i}: only who is to bring in the base: {t}");
            assert_eq!(t.contains("`git branch --show-current`"), i != 2, "its own session may be on it: {t}");
        }
        // Not known yet: it finds that out first.
        for own in [true, false] {
            let t = ask_text(&Pr { head: String::new(), ..photos() }, "conflicts", 1, "k", own);
            assert!(t.contains("`gh pr view 12 --repo acme/shop --json headRefName,baseRefName` says what <branch> is") && t.contains("HEAD:<branch>"), "{t}");
            let t = ask_text(&Pr { base: String::new(), ..photos() }, "conflicts", 1, "k", own);
            assert!(t.contains("says what <base> is") && t.contains("git fetch origin <base> &&"), "{t}");
        }
    }

    /// Words on a card with two PRs of one session: each on its own branch.
    #[test]
    fn a_message_about_several_prs_names_each_ones_branch() {
        let of = |number: u64, head: &str| crate::decisions::PrRef::of(&Pr { number, head: head.into(), ..photos() });
        let (a, b, c) = (of(12, "menu-photos"), of(13, "cart-total"), of(14, ""));
        let t = crate::decisions::pr_note_text(&[&a, &b], "Shorter titles.");
        for words in [
            "Before merging your PRs #12 (acme/shop, branch menu-photos, into dev) and #13 (acme/shop, branch cart-total, into dev), the user wants more on them: Shorter titles.",
            "Each PR has its own: menu-photos for PR #12, cart-total for PR #13.",
            "`shop-pr-<number>`",
            "`git fetch origin <branch> && git worktree add --detach \"<folder>\" FETCH_HEAD`",
            "git push origin HEAD:<branch>`",
            "On each PR's own branch, make this change: commit it and push, so each carries it.",
            "On any of them: no force push, no rebase. If a push is refused, somebody else pushed: take in what is on that branch by now",
            "`cd \"<folder>\" && git fetch origin <branch> && git merge FETCH_HEAD`",
        ] {
            assert!(t.contains(words), "{words}: {t}");
        }
        // One stored before the tower kept the branch on the card: it says how to find it.
        let t = crate::decisions::pr_note_text(&[&c], "Shorter titles.");
        assert!(t.contains("branch <branch>, into dev") && t.contains("`gh pr view 14 --repo acme/shop --json headRefName,baseRefName` says what <branch> is.)"), "{t}");
    }

    /// The text's own commands, each run from the session's own folder, as
    /// its shell does: the PR's branch gets the base, the session's stays.
    #[test]
    fn the_texts_commands_leave_the_sessions_own_branch_alone() {
        let root = std::env::temp_dir().join(format!("tower-fix-beside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let sh = |at: &std::path::Path, run: &str| {
            let mut c = std::process::Command::new("sh");
            for (k, v) in [("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_SYSTEM", "/dev/null"), ("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")] {
                c.env(k, v);
            }
            let o = c.arg("-c").arg(run).current_dir(at).output().unwrap();
            assert!(o.status.success(), "{run}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        // dev moved on after menu-photos; the session is on a branch built on menu-photos (where a push would go through).
        sh(&root, "git init -q --bare -b dev origin.git && git clone -q origin.git first 2>/dev/null");
        let first = root.join("first");
        sh(&first, "git checkout -q -b dev && echo a > a && git add a && git commit -qm a && git push -q origin dev");
        sh(&first, "git checkout -q -b menu-photos && echo p > p && git add p && git commit -qm p && git push -q origin menu-photos");
        sh(&first, "git checkout -q dev && echo b > b && git add b && git commit -qm b && git push -q origin dev");
        // (A clone of one branch only: it has no origin/menu-photos.)
        sh(&root, "git clone -q --single-branch -b dev \"file://$PWD/origin.git\" shop");
        let shop = root.join("shop");
        sh(&shop, "git fetch -q origin menu-photos && git checkout -q -b half-done FETCH_HEAD && mkdir sub && echo h > sub/h && git add sub && git commit -qm h && echo unsaved > p");
        let own = |what: &str| sh(&shop, what);
        let before = (own("git rev-parse HEAD"), own("git status --porcelain"));

        let text = ask_text(&photos(), "conflicts", 1, "k", false);
        let folder = format!("{}/../shop-pr-12", own("git rev-parse --show-toplevel"));
        let command = |begins: &str| {
            let c = text.split('`').find(|c| c.starts_with(begins)).unwrap_or_else(|| panic!("{begins}: {text}"));
            c.replace("<folder>", &folder)
        };
        let (make, base, push) = (command("git fetch origin menu-photos"), command("cd \"<folder>\" && git fetch origin dev"), command("cd \"<folder>\" && git push"));
        // (The other one that fetches the PR's branch into the folder checks it out anew.)
        let refused = text.split('`').find(|c| c.contains("git fetch origin menu-photos && git merge")).unwrap_or_else(|| panic!("{text}")).replace("<folder>", &folder);
        // From a subfolder: the folder is still made next to the checkout, not in it.
        for run in [&make, &base, &push] {
            sh(&shop.join("sub"), run);
        }
        let there = |what: &str| sh(&root.join("origin.git"), what);
        assert_eq!(there("git log --format=%s menu-photos --no-merges | sort | tr '\\n' ' '"), "a b p", "the base is in, and nothing of the session's own");
        assert_eq!((own("git rev-parse HEAD"), own("git status --porcelain")), before, "its own branch and its unsaved work");
        assert_eq!(there("git for-each-ref --format='%(refname:short)' refs/heads | tr '\\n' ' '"), "dev menu-photos");
        // The next time the folder is there: the branch as it is by then.
        sh(&first, "git checkout -q menu-photos && git pull -q origin menu-photos && echo q > q && git add q && git commit -qm q && git push -q origin menu-photos");
        sh(&first, "git checkout -q dev && echo c > c && git add c && git commit -qm c && git push -q origin dev");
        for run in [&command("cd \"<folder>\" && git fetch origin menu-photos"), &base, &push] {
            sh(&shop, run);
        }
        assert_eq!(there("git log --format=%s menu-photos --no-merges | sort | tr '\\n' ' '"), "a b c p q");
        assert_eq!((own("git rev-parse HEAD"), own("git status --porcelain")), before);
        // A real conflict, and somebody pushes to the branch meanwhile: the push is refused, not forced.
        let fails = |run: &str| !std::process::Command::new("sh").arg("-c").arg(run).current_dir(&shop).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap().status.success();
        sh(&first, "git checkout -q dev && echo other > p && git add p && git commit -qm d && git push -q origin dev");
        assert!(fails(&base), "it conflicts, in the folder");
        assert_eq!((own("git rev-parse HEAD"), own("git status --porcelain")), before);
        sh(&shop, &format!("cd \"{folder}\" && echo both > p && git add p && git commit -qm resolved"));
        sh(&first, "git checkout -q menu-photos && git pull -q origin menu-photos && echo r > r && git add r && git commit -qm r && git push -q origin menu-photos");
        assert!(fails(&push), "somebody else pushed");
        for run in [&refused, &push] {
            sh(&shop, run);
        }
        assert_eq!(there("git log --format=%s menu-photos --no-merges | sort | tr '\\n' ' '"), "a b c d p q r");
        assert_eq!((there("git show menu-photos:p"), own("git rev-parse HEAD"), own("git status --porcelain")), ("both".into(), before.0, before.1));
        let _ = std::fs::remove_dir_all(&root);
    }
}
