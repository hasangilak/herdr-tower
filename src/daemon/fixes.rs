//! In the daemon: each PR that waits for the user's merge and conflicts
//! with its base (or fell behind it) has its session told to fix it, once
//! for each new conflict, through the queue (`crate::fixes`). A session
//! that is gone: another of the space working in the PR's repo, else one
//! started there for it. Nobody to ask, the session saying it can't, or two
//! tries that didn't fix it: it is the user's, on its merge card, once.
//!
//! The same look reads what a PR's failed checks really did
//! (`daemon::failed`), for its card, and has them repaired the same way: by
//! itself only with `[prs] repair_failed_checks` on (`crate::failed`), and
//! then only by the PR's own session. Is that gone, the PR is the user's at
//! once: another session has it, or one is started for it, only when they
//! press. Wherever the tower would ask and doesn't, the merge card comes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};

use super::sendq::SendQueue;
use crate::failed::{self, CHECKS, Run};
use crate::fixes::{self, Act, Fix};
use crate::prs::{Pr, Prs};

/// How often the PRs are looked at (each poll of GitHub changes them at most every 30 s).
const EVERY: Duration = Duration::from_secs(10);

/// What the fixer needs of Herdr, the queue and the merge chains.
pub trait Hands: Send + Sync {
    /// The session is there to be told (not ended, not gone).
    fn alive(&self, address: &str) -> bool;
    /// Another session of `space` working in `repo` (`owner/name`): its address and name.
    fn find(&self, space: &str, repo: &str) -> Option<(String, String)>;
    /// One of those that is free to take over a failed check (`free`).
    fn idle(&self, space: &str, repo: &str) -> Option<(String, String)>;
    /// A session started in `space` in `repo`'s folder, with `task`: its address and name.
    fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)>;
    /// Why no session opens by itself now (`crate::disk::hold`); None: it may.
    fn room(&self) -> Option<String>;
    /// `text` into the session's queue: its id there if it waits (the session is busy).
    fn tell(&self, address: &str, text: &str) -> Result<Option<u64>>;
    /// `tell` at the user's press: though it was told the same a moment ago (it came back since).
    fn tell_again(&self, address: &str, text: &str) -> Result<Option<u64>>;
    /// The queued notice `id` still waits there, unread.
    fn waits(&self, id: u64) -> bool;
    /// Its session ended before it read the notice `id`: that lies in its queue, for nobody.
    fn left_over(&self, _id: u64) -> bool {
        false
    }
    /// Takes the queued notice `id` back (it is no longer true).
    fn withdraw(&self, id: u64);
    /// The user's "Merge all N" is merging it (and asks its session itself).
    fn in_chain(&self, key: &str) -> bool;
    /// `[prs] repair_failed_checks` as the file says now.
    fn repairs(&self) -> bool {
        false
    }
    /// What each failed check of `pr` did, read on GitHub now.
    fn runs(&self, _pr: &Pr) -> Result<Vec<Run>> {
        bail!("not asked")
    }
    /// The lines of a failed check's log that say what failed.
    fn lines(&self, _repo: &str, _run: &Run) -> Option<String> {
        None
    }
}

/// What is known of `pr`'s failed checks, brought up to `now`; read on
/// GitHub when that is due. The PR as it is after that.
fn look(prs: &Prs, hands: &dyn Hands, pr: Pr, on: bool, now: u64) -> Option<Pr> {
    let k = pr.key();
    let mut next = Pr { failed: failed::seen(pr.failed.as_ref(), &pr, on, now), ..pr.clone() };
    if pr.waiting && failed::to_read(&next, now) {
        let runs = hands.runs(&pr);
        match &runs {
            Ok(r) => eprintln!("[fixes] {k} at {}: {}", pr.head_sha, r.iter().map(|r| format!("{} {:?} ({})", r.name, r.came, r.why)).collect::<Vec<_>>().join(", ")),
            Err(e) => eprintln!("[fixes] {k}: why its checks failed can't be read: {e:#}"),
        }
        next.failed = next.failed.map(|f| failed::read(&f, &pr, runs.ok(), now));
    }
    if next.failed != pr.failed {
        // (Pushed to meanwhile: looked at anew next time.)
        prs.swap(&k, |p| p.failed == pr.failed && p.head_sha == pr.head_sha && p.checks == pr.checks, |p| p.failed = next.failed);
    }
    prs.get(&k)
}

/// One look at every PR: what each needs, done.
pub fn tick(prs: &Prs, hands: &dyn Hands, begun: u64) {
    let clock = std::time::Instant::now();
    let on = hands.repairs();
    prs.set_repairs(on);
    for k in prs.list().iter().map(Pr::key).collect::<Vec<_>>() {
        // As it is now: asking about the one before it can have taken minutes.
        let Some(mut pr) = prs.get(&k) else { continue };
        let now = begun + clock.elapsed().as_millis() as u64;
        let Some(looked) = look(prs, hands, pr, on, now) else { continue };
        pr = looked;
        // One about failed checks whose session ended before it read it: nobody gets it any more.
        if let Some(f) = pr.fix.as_ref().filter(|f| f.what == CHECKS && f.back.is_none())
            && let Some(id) = f.queued
            && hands.left_over(id)
        {
            if prs.swap_fix(&k, &pr.fix, Some(Fix { queued: None, back: Some(NOBODY.into()), ..f.clone() })) {
                eprintln!("[fixes] {k} is the user's: {} ended before it read #{id}, taken back", f.to);
                hands.withdraw(id);
            }
            continue;
        }
        // A notice that waited in its session's queue and left it: read from now on.
        if let Some(id) = pr.fix.as_ref().and_then(|f| f.queued)
            && !hands.waits(id)
        {
            let read = pr.fix.clone().map(|f| Fix { queued: None, asked_ms: now, ..f });
            if !prs.swap_fix(&k, &pr.fix, read.clone()) {
                continue;
            }
            pr.fix = read;
        }
        let queued = pr.fix.as_ref().and_then(|f| f.queued);
        let act = fixes::step(&pr, now, queued.is_some());
        // An earlier run of the tower ended while it asked about it: that is still to be done.
        let undone = pr.fix.as_ref().is_some_and(|f| f.asking.is_some());
        // Only those handed to the user (another is still its session's work), and none a chain
        // merges: of the others, only a notice no longer true is taken back.
        let skip = !undone && (!pr.waiting || pr.session.is_empty() && pr.fix.is_none()) || hands.in_chain(&k);
        if skip && act != Act::Clear {
            continue;
        }
        // (Each only while its fix is still the one read above: a tap may have come in between.)
        match act {
            Act::Nothing => {}
            Act::Clear => {
                if !prs.swap_fix(&k, &pr.fix, None) {
                    continue;
                }
                eprintln!("[fixes] {k}: nothing left for its session to fix ({})", pr.checks_line());
                if let Some(id) = queued {
                    eprintln!("[fixes] {k}: its notice #{id} hadn't reached its session, taken back");
                    hands.withdraw(id);
                }
            }
            Act::Follow => {
                eprintln!("[fixes] {k}: new head {} still {}, its notice still waits: nothing more sent", pr.head_sha, if fixes::trouble(&pr) == Some(CHECKS) { "fails" } else { "conflicts" });
                prs.swap(&k, |p| p.fix == pr.fix, |p| {
                    // (Its failed checks: the notice stands for this commit instead of the one before.)
                    if let (Some(f), Some(CHECKS)) = (&mut p.failed, fixes::trouble(&pr)) {
                        f.asked.pop();
                        f.asked.push(pr.head_sha.clone());
                    }
                    p.fix = pr.fix.clone().map(|f| Fix { head_asked: pr.head_sha.clone(), ..f });
                });
            }
            Act::Back(why) => give_back(prs, &pr, why),
            // Only its own session is asked by itself: before the disk's room, which is about opening one.
            Act::Ask { what: CHECKS, .. } if whom(&pr, CHECKS, hands, false).is_none() => give_back(prs, &pr, NOBODY.into()),
            Act::Ask { what, tries } => {
                // A session would open for it by itself: not with little room on the disk. It stays as
                // it is, and is asked about again at each look. (One the user presses for opens: `resolve`.)
                if let Some(why) = hands.room()
                    && !space_of(&pr).is_empty()
                    && whom(&pr, what, hands, false).is_none()
                {
                    // (In the log once per head.)
                    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
                    if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{k} {}", pr.head_sha)) {
                        eprintln!("[fixes] {k}: a session for its {what} opens once there is room ({why})");
                    }
                    continue;
                }
                claim_and_ask(prs, &pr.fix, &pr, what, tries, hands, now, false);
            }
        }
    }
}

/// Why a failed check nobody was asked about by itself is the user's. (Gone,
/// or Herdr doesn't answer for it just now: the same to the user.)
const NOBODY: &str = "its session can't be reached, and nobody else was asked";

/// `pr` is the user's now: `why`, on its merge card.
fn give_back(prs: &Prs, pr: &Pr, why: String) {
    let k = pr.key();
    eprintln!("[fixes] {k} is the user's: {why}");
    let f = pr.fix.clone().unwrap_or_else(|| Fix { what: fixes::trouble(pr).unwrap_or(CHECKS).into(), head_asked: pr.head_sha.clone(), ..Default::default() });
    prs.swap_fix(&k, &pr.fix, Some(Fix { back: Some(why), ..f }));
}

/// `ask`, with the PR claimed first (`Fix::claim`), so nobody else asks
/// about it however long that takes: how its fix then stands, nobody found
/// to ask included (it is the user's again). `was`: its fix as read. None,
/// and nobody asked: it isn't that any more, somebody else was faster.
/// `pressed`: the user asked for it.
#[allow(clippy::too_many_arguments)]
fn claim_and_ask(prs: &Prs, was: &Option<Fix>, pr: &Pr, what: &str, tries: u32, hands: &dyn Hands, now: u64, pressed: bool) -> Option<Fix> {
    let k = pr.key();
    let checks = what == CHECKS;
    // The logs first: it can take a while, and what it is asked about has to be true when it is.
    let quotes: Vec<(Run, Option<String>)> = failed::to_repair(pr).filter(|_| checks).map(|r| (r.clone(), hands.lines(&pr.repo, r))).collect();
    let claim = Fix::claim(pr, what, tries, now);
    let still = |p: &Pr| p.fix == *was && (!checks || p.head_sha == pr.head_sha && failed::real(p));
    let claimed = prs.swap(&k, still, |p| {
        p.fix = Some(claim.clone());
        if let Some(f) = p.failed.as_mut().filter(|_| checks) {
            if pressed {
                (f.pressed, f.asked) = (true, vec![]);
            }
            if !f.asked.contains(&pr.head_sha) {
                f.asked.push(pr.head_sha.clone());
            }
        }
    });
    if !claimed {
        return None;
    }
    // (A bug on the way must not leave it claimed by nobody.)
    let fix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(pr, what, tries, &quotes, hands, now, pressed)))
        .unwrap_or_else(|_| Fix { asking: None, back: Some("the tower broke off while it asked for a fix".into()), ..claim.clone() });
    if !prs.swap_fix(&k, &Some(claim), Some(fix.clone())) {
        eprintln!("[fixes] {k}: its fix changed while {} was asked: left as it is", if fix.to.is_empty() { "somebody" } else { &fix.to });
    }
    Some(fix)
}

fn space_of(pr: &Pr) -> &str {
    pr.space.as_deref().unwrap_or_default()
}

/// Who is there to fix `what` of `pr`: the one asked last time, else its own
/// session, else another of its space in its repo. None: one would be started.
///
/// Its failed checks go to another only when the user `pressed`: to one that
/// is free (`Hands::idle`), after its own. By itself (None: nobody is asked)
/// only the one that has this repair already comes before its own.
fn whom(pr: &Pr, what: &str, hands: &dyn Hands, pressed: bool) -> Option<(String, String)> {
    let checks = what == CHECKS;
    let asked_before = pr.fix.as_ref().filter(|f| !checks || !pressed && f.what == CHECKS).map(|f| (f.to.clone(), f.to_name.clone())).filter(|(a, _)| !a.is_empty());
    let own = (!pr.session.is_empty()).then(|| (pr.session.clone(), pr.name.clone()));
    let space = space_of(pr);
    asked_before.into_iter().chain(own).find(|(a, _)| hands.alive(a)).or_else(|| match (checks, pressed) {
        _ if space.is_empty() => None,
        (false, _) => hands.find(space, &pr.repo),
        (true, true) => hands.idle(space, &pr.repo),
        (true, false) => None,
    })
}

/// It can be given another session's failed check: at its prompt with
/// nothing running or `waiting` for it, and a session like any other. A
/// reviewer, a planner or a space's home tab is none, by its label and
/// whatever it is called; one whose labels can't be seen isn't known to be.
fn free(t: &serde_json::Value, seen: &crate::missions::Seen, waiting: bool) -> bool {
    let label = |k: &str| t["labels"][k].as_str().is_some_and(|v| !v.is_empty());
    t["labels"].is_object()
        && !label(crate::reviews::LABEL_ROLE)
        && !super::watch::is_test(t)
        && crate::hc::SessionStatus::parse(&seen.status).ready()
        && seen.job.is_none()
        && !waiting
}

/// Tells whoever is there (`whom`), else one started for it, to fix `what`:
/// the fix as it now stands.
/// `quotes`: what the logs of its failed checks say; `pressed`: the user asked for it.
fn ask(pr: &Pr, what: &str, tries: u32, quotes: &[(Run, Option<String>)], hands: &dyn Hands, now: u64, pressed: bool) -> Fix {
    let k = pr.key();
    // (Whoever isn't its own session is told its branch, and to leave the one it is on alone.)
    let text = |own: bool| if what == CHECKS { failed::ask_text(pr, tries, own, quotes) } else { fixes::ask_text(pr, what, tries, &k, own) };
    let mut fix = Fix { what: what.into(), head_asked: pr.head_sha.clone(), asked_ms: now, tries, ..Default::default() };
    let space = space_of(pr);
    let told = match whom(pr, what, hands, pressed) {
        Some((address, name)) => if pressed { hands.tell_again(&address, &text(address == pr.session)) } else { hands.tell(&address, &text(address == pr.session)) }.map(|q| (address, name, q)),
        // (Its session ended since it was looked for.)
        None if what == CHECKS && !pressed => Err(anyhow::anyhow!("its session can't be reached")),
        None if space.is_empty() => Err(anyhow::anyhow!("it has no space to start a session in")),
        // (It may start in the space's own worktree, where others work.)
        None => hands.start(space, &pr.repo, &text(false)).map(|(a, n)| (a, n, None)),
    };
    match told {
        Ok((address, name, queued)) => {
            eprintln!("[fixes] {k} {} at {}: asked {address} to fix it (try {tries}{})", match what { "conflicts" => "conflicts", CHECKS => "fails its checks", _ => "is behind" }, pr.head_sha, if queued.is_some() { ", queued" } else { "" });
            (fix.to, fix.to_name, fix.queued) = (address, name, queued);
        }
        Err(e) => {
            eprintln!("[fixes] {k}: nobody could be asked to fix it: {e:#}");
            fix.back = Some(format!("nobody could be asked to fix it ({e:#})"));
        }
    }
    fix
}

/// The user's "Resolve conflicts" or "Have it repaired" (a check that really
/// failed, whatever `[prs] repair_failed_checks` says) on a PR's merge card
/// (the Mac panel, the phone, `tower pr resolve`): its own session (else another of its space in
/// its repo, for a failed check only one that is free; else one started in its worktree's repo) is asked now, through
/// the queue, to merge the latest base into the branch, resolve the
/// conflicts, run its checks again and push, never merge; a fresh try,
/// even after one that came back to them. One being fixed already is left
/// to it (nothing sent twice). Its merge card comes back once GitHub says it
/// merges cleanly. The PR as it is now, and whether someone was asked now.
pub fn resolve(prs: &Prs, hands: &dyn Hands, key: &str, by: &str, now: u64) -> Result<(Pr, bool)> {
    loop {
        let Some(pr) = prs.get(key) else { bail!("the tower doesn't know {key}") };
        if !pr.open() {
            bail!("{key} is {}: nothing to resolve", pr.state);
        }
        let Some(what) = fixes::for_press(&pr) else {
            if pr.checks.state == "failing" && !pr.draft {
                let shared = pr.failed.as_ref().and_then(|f| f.runs.as_ref()).is_some_and(|r| r.iter().any(|r| r.came == failed::Came::Failed));
                bail!("{key}: {}{}", pr.checks_line(), if shared { format!(". Its branch, {}, is worked on by others too: nothing the tower has repaired there", pr.head) } else { ". Nothing the tower knows to have run and failed, so nothing to repair".into() });
            }
            bail!("GitHub says {key} has no conflicts with {} (or is still working it out): nothing to resolve", if pr.base.is_empty() { "its base" } else { &pr.base });
        };
        if hands.in_chain(key) {
            bail!("{key} is being merged in order (\"Merge all\"): that asks its session itself");
        }
        // Asked already, and not back with the user: its session is on it, or somebody is being asked right now.
        if let Some(f) = pr.fix.as_ref().filter(|f| f.back.is_none() && (f.held(now) || !f.to.is_empty() && hands.alive(&f.to))) {
            eprintln!("[fixes] {key}: {by} asks to resolve it; {} already", if f.to.is_empty() { "somebody is being asked".into() } else { format!("{} is on it", f.to) });
            return Ok((pr.clone(), false));
        }
        // A fresh try: what came back to the user before is theirs no more.
        let fresh = Pr { fix: pr.fix.clone().map(|f| Fix { back: None, tries: 0, ..f }), ..pr.clone() };
        // (Changed while it was read: looked at anew, as it is now.)
        let Some(fix) = claim_and_ask(prs, &pr.fix, &fresh, what, 1, hands, now, true) else { continue };
        eprintln!("[fixes] {key}: {by} asked to have its {what} fixed");
        if let Some(why) = &fix.back {
            bail!("{key}: {why}");
        }
        return Ok((prs.get(key).unwrap_or(pr), true));
    }
}

/// The session said it can't resolve it (`tower pr cant-fix`): the user's, once, with its words.
pub fn cant_fix(prs: &Prs, key: &str, why: &str, by: &str) -> Result<Pr> {
    loop {
        let Some(pr) = prs.get(key) else { bail!("the tower doesn't know {key}") };
        // (A repair of its checks can be given up while they run again, too.)
        let repair = pr.fix.as_ref().is_some_and(|f| f.what == CHECKS);
        if fixes::for_press(&pr).is_none() && !repair {
            bail!("{key} has no conflicts with {} the tower knows of: nothing to give up on", pr.base);
        }
        let mut f = pr.fix.clone().unwrap_or_else(|| Fix { what: fixes::for_press(&pr).unwrap_or("conflicts").into(), to: by.into(), ..Default::default() });
        let why = why.trim();
        let it = if f.what == CHECKS { "repair" } else { "resolve" };
        f.back = Some(if why.is_empty() { format!("its session says it can't {it} it") } else { format!("its session can't {it} it: {why}") });
        f.asking = None;
        // (Changed while it was read: looked at anew, as it is now.)
        if prs.swap_fix(key, &pr.fix, Some(f)) {
            eprintln!("[fixes] {key}: {by} can't fix it, the user's now");
            return Ok(prs.get(key).unwrap_or(pr));
        }
    }
}

/// Herdr, the queue and the chains, for real.
pub struct Real {
    pub sendq: SendQueue,
    pub gh: PathBuf,
}

/// The first session of `space` working in `repo` that is `fit`: its address and name.
fn in_repo(space: &str, repo: &str, fit: impl Fn(&serde_json::Value, &crate::missions::Seen) -> bool) -> Option<(String, String)> {
    let want = crate::prscore::folder_name(repo).to_lowercase();
    crate::missions::scan(&|a| crate::hc::get(a), &|_| None)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.space.trim().eq_ignore_ascii_case(space.trim()))
        .find(|s| {
            crate::hc::get(&s.address).is_some_and(|t| {
                super::reviews::repo_of_terminal(&t).is_some_and(|r| r.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == want)) && fit(&t, s)
            })
        })
        .map(|s| (s.address, s.name))
}

/// The queue's id of a message that waits for its session; None: it has it.
fn waiting(added: super::sendq::Added) -> Option<u64> {
    match added {
        super::sendq::Added::Queued { id, .. } => Some(id),
        super::sendq::Added::Sent { .. } => None,
    }
}

impl Hands for Real {
    fn alive(&self, address: &str) -> bool {
        crate::hc::is_live(address)
    }

    fn find(&self, space: &str, repo: &str) -> Option<(String, String)> {
        in_repo(space, repo, |_, _| true)
    }

    fn idle(&self, space: &str, repo: &str) -> Option<(String, String)> {
        let items = self.sendq.items();
        in_repo(space, repo, |t, s| free(t, s, items.iter().any(|i| i.session == s.address)))
    }

    fn room(&self) -> Option<String> {
        crate::disk::hold()
    }

    fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)> {
        let Some(folder) = folder_of(space, repo) else { bail!("no folder of {repo} on this Mac") };
        let name = format!("{space}-{}-fix", crate::prscore::folder_name(repo));
        let folder_s = folder.display().to_string();
        let mut args: Vec<String> = ["start", "--no-act", "--name", &name, "--cwd", &folder_s, "--space", space].map(String::from).to_vec();
        // The space's own worktree of the repo, as its sessions have it.
        if is_worktree(&folder) {
            args.push("--no-worktree".into());
        }
        args.push(task.into());
        let mut cmd = std::process::Command::new(crate::config::tower_bin());
        cmd.args(&args);
        let out = crate::hc::output_within(cmd, "tower start", Duration::from_millis(fixes::START_MS))?;
        if out.code != 0 {
            bail!("{}{}", out.stderr.trim().trim_start_matches("tower: "), out.stdout.trim());
        }
        let v: serde_json::Value = serde_json::from_str(out.stdout.trim()).map_err(|_| anyhow::anyhow!("tower start printed {}", out.stdout.trim()))?;
        let Some(address) = v["address"].as_str() else { bail!("tower start named no session") };
        Ok((address.to_string(), name))
    }

    fn tell(&self, address: &str, text: &str) -> Result<Option<u64>> {
        Ok(waiting(self.sendq.add(address, text, &[])?.0))
    }

    fn tell_again(&self, address: &str, text: &str) -> Result<Option<u64>> {
        Ok(waiting(self.sendq.add_again(address, text)?.0))
    }

    fn waits(&self, id: u64) -> bool {
        // Being typed in right now counts as read.
        self.sendq.items().iter().any(|i| i.id == id && !matches!(i.state(), super::sendq::ItemState::Claimed { .. }))
    }

    fn left_over(&self, id: u64) -> bool {
        // (The queue parks what is left when a session is gone, not when Herdr doesn't answer or it moves to another account.)
        self.sendq.items().iter().any(|i| i.id == id && matches!(i.state(), super::sendq::ItemState::Parked(_)))
    }

    fn withdraw(&self, id: u64) {
        if let Err(e) = self.sendq.cancel(id) {
            eprintln!("[fixes] couldn't take back #{id}: {e:#}");
        }
    }

    fn in_chain(&self, key: &str) -> bool {
        super::merges::get().is_some_and(|m| m.holds(key))
    }

    fn repairs(&self) -> bool {
        crate::config::repairs_checks_now()
    }

    fn runs(&self, pr: &Pr) -> Result<Vec<Run>> {
        super::failed::read(&self.gh, pr)
    }

    fn lines(&self, repo: &str, run: &Run) -> Option<String> {
        super::failed::lines(&self.gh, repo, run)
    }
}

/// Where a session for `repo` in `space` works: the space's own worktree of
/// it when it has one, else the repo's checkout under the project roots.
fn folder_of(space: &str, repo: &str) -> Option<PathBuf> {
    let name = crate::prscore::folder_name(repo);
    let spaces = crate::spaces::load();
    let place = crate::missions::of(&spaces, space).and_then(|(_, m)| {
        m.worktrees.iter().find(|p| Path::new(&p.repo).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))).map(|p| PathBuf::from(&p.path))
    });
    place.filter(|p| p.is_dir()).or_else(|| crate::projects::best(name).map(|(m, _)| m.path).filter(|p| p.is_dir()))
}

fn is_worktree(folder: &Path) -> bool {
    folder.components().any(|c| c.as_os_str() == ".tower-worktrees")
}

pub fn start(prs: Prs, hands: Arc<dyn Hands>) {
    let spawned = thread::Builder::new().name("fixes".into()).spawn(move || {
        loop {
            tick(&prs, hands.as_ref(), crate::history::now_ms());
            thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        eprintln!("[fixes] couldn't start: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixes::FIX_MS;
    use std::sync::Mutex;

    /// Sessions that are there or not, and what each was told.
    #[derive(Default)]
    struct Fake {
        alive: Vec<String>,
        other: Option<(String, String)>,
        /// Another one that is free.
        idle: Option<(String, String)>,
        can_start: bool,
        chain: Vec<String>,
        told: Mutex<Vec<(String, String)>>,
        /// Sessions busy: what they are told waits in their queue (ids from 100).
        busy: Vec<String>,
        /// Queued notices still unread.
        queue: Mutex<Vec<u64>>,
        withdrawn: Mutex<Vec<u64>>,
        /// Those whose session ended before it read them.
        left_over: Mutex<Vec<u64>>,
        started: Mutex<Vec<(String, String, String)>>,
        /// Why no session opens by itself.
        room: Option<String>,
    }

    impl Hands for Fake {
        fn room(&self) -> Option<String> {
            self.room.clone()
        }
        fn alive(&self, a: &str) -> bool {
            self.alive.iter().any(|x| x == a)
        }
        fn find(&self, _: &str, _: &str) -> Option<(String, String)> {
            self.other.clone()
        }
        fn idle(&self, _: &str, _: &str) -> Option<(String, String)> {
            self.idle.clone()
        }
        fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)> {
            if !self.can_start {
                bail!("no folder of {repo} on this Mac");
            }
            self.started.lock().unwrap().push((space.into(), repo.into(), task.into()));
            Ok(("t77".into(), "sooner-eyzflow-fix".into()))
        }
        fn tell(&self, a: &str, text: &str) -> Result<Option<u64>> {
            // As the queue does: the same words once more are a retry, and nothing is sent.
            if self.told.lock().unwrap().contains(&(a.into(), text.into())) {
                return Ok(None);
            }
            self.tell_again(a, text)
        }
        fn tell_again(&self, a: &str, text: &str) -> Result<Option<u64>> {
            let mut told = self.told.lock().unwrap();
            told.push((a.into(), text.into()));
            if !self.busy.iter().any(|b| b == a) {
                return Ok(None);
            }
            let id = 99 + told.len() as u64;
            self.queue.lock().unwrap().push(id);
            Ok(Some(id))
        }
        fn waits(&self, id: u64) -> bool {
            self.queue.lock().unwrap().contains(&id)
        }
        fn left_over(&self, id: u64) -> bool {
            self.left_over.lock().unwrap().contains(&id)
        }
        fn withdraw(&self, id: u64) {
            self.queue.lock().unwrap().retain(|&i| i != id);
            self.withdrawn.lock().unwrap().push(id);
        }
        fn in_chain(&self, key: &str) -> bool {
            self.chain.iter().any(|k| k == key)
        }
    }

    pub(crate) fn store(name: &str) -> Prs {
        let dir = std::env::temp_dir().join(format!("tower-fixes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Prs::at(dir.join("prs.json"), PathBuf::from("/nonexistent/gh"))
    }

    pub(crate) fn pr(mergeable: &str, state: &str, sha: &str) -> Pr {
        Pr {
            repo: "eyzhub/eyzflow".into(),
            number: 841,
            base: "dev".into(),
            head: "feat/answers".into(),
            state: "open".into(),
            mergeable: mergeable.into(),
            merge_state: state.into(),
            head_sha: sha.into(),
            checks: crate::prs::Checks { state: "passing".into(), ..Default::default() },
            session: "t13y".into(),
            name: "sooner eyzflow".into(),
            space: Some("sooner-chatbot-answers".into()),
            waiting: true,
            ..Default::default()
        }
    }

    /// PR #994's merge sheet said "Conflicts with dev" with Merge greyed out
    /// and nothing to press. "Resolve conflicts" asks its own session now to
    /// merge the latest base in, resolve, re-run its checks and push (never
    /// merge), a fresh try even after one came back to the user; one on it
    /// already is left to it; gone, a session is started in its worktree.
    /// The PR is no merge card meanwhile, and is one again once it merges cleanly.
    #[test]
    fn resolve_conflicts_asks_its_session_now_and_the_card_waits_for_a_clean_merge() {
        let k = "eyzhub/eyzflow#841";
        // Came back to the user (two tries didn't fix it): on its merge card, with a Resolve button.
        let prs = store("resolve");
        let back = Fix { what: "conflicts".into(), to: "t13y".into(), head_asked: "a1".into(), asked_ms: 1, tries: 2, back: Some("it still conflicts with dev after its session's update".into()), ..Default::default() };
        prs.put(Pr { fix: Some(back), ..pr("conflicting", "dirty", "a1") }, "found");
        assert!(fixes::with_user(&prs.get(k).unwrap()), "the user's: on its card");
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        let (now, asked) = resolve(&prs, &hands, k, "phone:p1", 5_000).unwrap();
        assert!(asked);
        let told = hands.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].0, "t13y");
        for words in ["merge the latest dev into it", "resolve the conflicts", "run its checks and tests again, and push", "no force push, no rebase"] {
            assert!(told[0].1.contains(words), "{words}: {}", told[0].1);
        }
        assert!(!told[0].1.contains("didn't fix it"), "a fresh try: {}", told[0].1);
        let f = now.fix.clone().unwrap();
        assert_eq!((f.to.as_str(), f.tries, f.back.clone(), f.asked_ms), ("t13y", 1, None, 5_000));
        // Meanwhile no merge card: its session is on it (its chip says so).
        assert!(!fixes::with_user(&now));
        assert_eq!(fixes::line(&now).as_deref(), Some("Being fixed by t13y: resolving its conflicts with dev."));
        // Pressed again while it's on it: nothing sent twice.
        let (_, again) = resolve(&prs, &hands, k, "mac", 6_000).unwrap();
        assert!(!again);
        assert_eq!(hands.told.lock().unwrap().len(), 1);
        // It pushed and GitHub says it merges cleanly: the fix is done, and it is the user's to merge again.
        prs.put(Pr { fix: prs.get(k).unwrap().fix, ..pr("mergeable", "clean", "a2") }, "update");
        tick(&prs, &hands, 7_000);
        let clean = prs.get(k).unwrap();
        assert!(clean.fix.is_none() && fixes::with_user(&clean));

        // Its session gone and nobody else in the repo: one started in its space's worktree, told to check the branch out.
        let prs = store("resolve-gone");
        prs.put(pr("conflicting", "dirty", "b1"), "found");
        let hands = Fake { can_start: true, ..Default::default() };
        assert!(resolve(&prs, &hands, k, "mac", 1).unwrap().1);
        let started = hands.started.lock().unwrap().clone();
        assert_eq!((started[0].0.as_str(), started[0].1.as_str()), ("sooner-chatbot-answers", "eyzhub/eyzflow"));
        assert!(started[0].2.contains(", branch feat/answers) conflicts with dev") && started[0].2.contains("HEAD:feat/answers"), "{}", started[0].2);
        // Nobody at all: it says so, and stays the user's.
        let prs = store("resolve-nobody");
        prs.put(pr("conflicting", "dirty", "c1"), "found");
        assert!(resolve(&prs, &Fake::default(), k, "mac", 1).unwrap_err().to_string().contains("nobody could be asked"));
        // Behind only: brought up to date. Clean, or merged: nothing to resolve.
        let prs = store("resolve-other");
        prs.put(pr("mergeable", "behind", "d1"), "found");
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        assert!(resolve(&prs, &hands, k, "mac", 1).unwrap().1);
        assert!(hands.told.lock().unwrap()[0].1.contains("is behind dev"));
        prs.put(pr("mergeable", "clean", "d2"), "update");
        assert!(resolve(&prs, &hands, k, "mac", 2).unwrap_err().to_string().contains("no conflicts"));
        prs.put(Pr { state: "merged".into(), ..pr("mergeable", "clean", "d2") }, "update");
        assert!(resolve(&prs, &hands, k, "mac", 3).unwrap_err().to_string().contains("is merged"));
        assert!(resolve(&prs, &hands, "o/x#1", "mac", 3).is_err());
    }

    #[test]
    fn a_session_for_a_conflict_waits_for_room_on_the_disk_unless_the_user_presses() {
        let tight = |alive: &[&str]| Fake { can_start: true, alive: alive.iter().map(|s| s.to_string()).collect(), room: Some("the disk has 8.5 GB left, under 10".into()), ..Default::default() };
        let of = |name: &str| {
            let prs = store(name);
            prs.put(pr("conflicting", "dirty", "a1"), "found");
            let k = prs.list().remove(0).key();
            (prs, k)
        };
        // Nobody there: none is opened, however often it is looked at, and nothing is put on the PR.
        let (prs, k) = of("room");
        let hands = tight(&[]);
        for n in 1..=3 {
            tick(&prs, &hands, n * 10_000);
        }
        assert!(hands.started.lock().unwrap().is_empty() && prs.get(&k).unwrap().fix.is_none(), "it isn't back with the user either");
        // The user's press opens one all the same.
        assert!(resolve(&prs, &hands, &k, "mac", 40_000).unwrap().1);
        assert_eq!(hands.started.lock().unwrap().len(), 1);
        // Room again: opened, as the first try.
        let (prs, k) = of("room-again");
        tick(&prs, &tight(&[]), 1_000);
        let hands = Fake { can_start: true, ..Default::default() };
        tick(&prs, &hands, 11_000);
        assert_eq!((hands.started.lock().unwrap().len(), prs.get(&k).unwrap().fix.unwrap().tries), (1, 1));
        // Its session is there: told, that opens nothing.
        let (prs, k) = of("room-there");
        let own = prs.get(&k).unwrap().session;
        let hands = tight(&[&own]);
        tick(&prs, &hands, 1_000);
        assert_eq!((hands.told.lock().unwrap().len(), hands.started.lock().unwrap().len()), (1, 0));
    }

    #[test]
    fn its_own_session_is_told_once_and_gone_another_is_found_or_started() {
        let prs = store("own");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        tick(&prs, &hands, 1_000);
        tick(&prs, &hands, 2_000);
        let told = hands.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "once: {told:?}");
        assert_eq!(told[0].0, "t13y");
        assert!(told[0].1.starts_with("Your PR #841") && told[0].1.contains("branch feat/answers)") && told[0].1.contains("`git branch --show-current`"), "{told:?}");
        let f = prs.get("eyzhub/eyzflow#841").unwrap().fix.unwrap();
        assert_eq!((f.what.as_str(), f.to.as_str(), f.head_asked.as_str(), f.tries, f.back), ("conflicts", "t13y", "a1", 1, None));

        // Its session gone: another of the space in the repo.
        let prs = store("other");
        prs.put(pr("mergeable", "behind", "a1"), "found");
        let hands = Fake { other: Some(("t20".into(), "eyzflow 2".into())), ..Default::default() };
        tick(&prs, &hands, 1_000);
        let (to, text) = hands.told.lock().unwrap()[0].clone();
        assert_eq!(to, "t20");
        assert!(text.contains("It isn't your PR") && text.contains("HEAD:feat/answers"), "{text}");
        // Asked a second time (it pushed, and it is behind still): it isn't its own by then either.
        let p = prs.list().remove(0);
        prs.put(Pr { head_sha: "a2".into(), ..p }, "update");
        let hands = Fake { alive: vec!["t20".into()], ..Default::default() };
        tick(&prs, &hands, 2_000);
        assert!(hands.told.lock().unwrap()[0].1.contains("HEAD:feat/answers"));
        assert_eq!(prs.get("eyzhub/eyzflow#841").unwrap().fix.unwrap().to_name, "eyzflow 2");

        // None in the repo: one started there, told to check the branch out first.
        let prs = store("start");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { can_start: true, ..Default::default() };
        tick(&prs, &hands, 1_000);
        let started = hands.started.lock().unwrap().clone();
        assert_eq!((started.len(), started[0].0.as_str(), started[0].1.as_str()), (1, "sooner-chatbot-answers", "eyzhub/eyzflow"));
        assert!(started[0].2.contains(", branch feat/answers) conflicts with dev") && started[0].2.contains("HEAD:feat/answers"), "{}", started[0].2);
        assert_eq!(prs.get("eyzhub/eyzflow#841").unwrap().fix.unwrap().to, "t77");

        // Nobody at all: the user's at once, with why.
        let prs = store("nobody");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        tick(&prs, &Fake::default(), 1_000);
        let p = prs.get("eyzhub/eyzflow#841").unwrap();
        assert!(p.fix.as_ref().unwrap().back.as_deref().is_some_and(|b| b.starts_with("nobody could be asked to fix it")) && p.ready_for_user());
    }

    /// Nobody there to be told: each PR asked about has a session started,
    /// which takes as long as `meanwhile` does (the first time).
    struct Slow {
        prs: Prs,
        started: Mutex<Vec<String>>,
        meanwhile: Box<dyn Fn(&Slow) + Send + Sync>,
        works: bool,
    }

    impl Hands for Slow {
        fn room(&self) -> Option<String> {
            None
        }
        fn tell_again(&self, a: &str, t: &str) -> Result<Option<u64>> {
            self.tell(a, t)
        }
        fn alive(&self, a: &str) -> bool {
            a.starts_with("new-")
        }
        fn find(&self, _: &str, _: &str) -> Option<(String, String)> {
            None
        }
        fn idle(&self, _: &str, _: &str) -> Option<(String, String)> {
            None
        }
        fn start(&self, _: &str, _: &str, task: &str) -> Result<(String, String)> {
            let n = {
                let mut started = self.started.lock().unwrap();
                started.push(task.split(" (").next().unwrap_or_default().into());
                started.len()
            };
            if n == 1 {
                (self.meanwhile)(self);
            }
            if !self.works {
                bail!("the folder is gone");
            }
            Ok((format!("new-{n}"), "shop fix".into()))
        }
        fn tell(&self, _: &str, _: &str) -> Result<Option<u64>> {
            Ok(None)
        }
        fn waits(&self, _: u64) -> bool {
            false
        }
        fn withdraw(&self, _: u64) {}
        fn in_chain(&self, _: &str) -> bool {
            false
        }
    }

    const SHOP: &str = "acme/shop#12";

    fn shop_pr(number: u64, sha: &str) -> Pr {
        Pr { repo: "acme/shop".into(), number, head: "menu-photos".into(), space: Some("menu".into()), session: "gone".into(), name: "shop".into(), ..pr("conflicting", "dirty", sha) }
    }

    fn slow(name: &str, works: bool, meanwhile: impl Fn(&Slow) + Send + Sync + 'static) -> Slow {
        let prs = store(name);
        prs.put(shop_pr(12, "a1"), "found");
        Slow { prs, started: Mutex::default(), meanwhile: Box::new(meanwhile), works }
    }

    /// 22 Dec, read in the code: the PR's own session gone and no other in
    /// its repo, a session is started, which can take three minutes. Nothing
    /// said so until it was there, so each look and each tap meanwhile
    /// started another one on the same PR.
    #[test]
    fn a_pr_being_asked_about_is_nobody_elses_to_ask() {
        // (What it finds is looked at after: a panic in here is one of the asking, and caught there.)
        let found = Arc::new(Mutex::new(vec![]));
        let seen = found.clone();
        let meanwhile = move |s: &Slow| {
            tick(&s.prs, s, 11_000);
            // Whoever pushes to it meanwhile: still nothing to ask anew.
            s.prs.put(shop_pr(12, "a2"), "update");
            tick(&s.prs, s, 21_000);
            let (p, asked) = resolve(&s.prs, s, SHOP, "phone:p1", 22_000).unwrap();
            // The next in the list: the look in between asked about it, so a tap doesn't.
            let next = s.prs.get("acme/shop#13").map(|_| resolve(&s.prs, s, "acme/shop#13", "mac", 23_000).unwrap().1);
            seen.lock().unwrap().push((asked, fixes::with_user(&p), p.fix.as_ref().unwrap().taken(), fixes::line(&p), next));
        };
        // The second tap asks nobody. No card and no button for it, and what it says is true.
        let as_asked = |next| (false, false, true, Some("A session is being asked to resolve its conflicts with dev.".to_string()), next);
        let s = slow("slow-tap", true, meanwhile.clone());
        assert!(resolve(&s.prs, &s, SHOP, "mac", 1_000).unwrap().1);
        assert_eq!(*s.started.lock().unwrap(), ["PR #12"], "one session on it");
        assert_eq!(std::mem::take(&mut *found.lock().unwrap()), [as_asked(None)]);
        let p = s.prs.get(SHOP).unwrap();
        assert_eq!((p.fix.as_ref().unwrap().to.as_str(), p.fix.as_ref().unwrap().asking, p.head_sha.as_str()), ("new-1", None, "a2"));
        assert_eq!(fixes::line(&p).as_deref(), Some("Being fixed by shop fix: resolving its conflicts with dev."));

        let s = slow("slow-look", true, meanwhile);
        s.prs.put(shop_pr(13, "b1"), "found");
        tick(&s.prs, &s, 1_000);
        tick(&s.prs, &s, 24_000);
        assert_eq!(*found.lock().unwrap(), [as_asked(Some(false))]);
        assert_eq!(s.prs.get(SHOP).unwrap().fix.unwrap().to, "new-1");
        assert_eq!(s.started.lock().unwrap().iter().filter(|t| *t == "PR #13").count(), 1, "{:?}", s.started.lock().unwrap());
        assert_eq!(s.prs.get("acme/shop#13").unwrap().fix.unwrap().to, "new-2");
    }

    /// Asking about one takes minutes: the next in the look is claimed at its
    /// own time, or its wait after a restart would be over too early.
    #[test]
    fn a_claim_has_its_own_time_not_the_looks() {
        let s = slow("own-time", true, |_| std::thread::sleep(Duration::from_millis(120)));
        s.prs.put(shop_pr(13, "b1"), "found");
        tick(&s.prs, &s, 1_000);
        let at = |k: &str| s.prs.get(k).unwrap().fix.unwrap().asked_ms;
        let mut at = [at(SHOP), at("acme/shop#13")];
        at.sort();
        assert!(at[0] < 1_100 && at[1] >= 1_120, "{at:?}");
    }

    /// A session ends its turn on a PR that isn't its own: the tower reads the
    /// PR, asks who opened it (`meanwhile`), and writes back what it read.
    fn a_turn_ends_on_it(prs: &Prs, meanwhile: impl Fn() + Send + Sync + 'static) {
        prs.on_owner(Box::new(move |_, _, _| {
            meanwhile();
            None
        }));
        prs.mentioned(&[("acme/shop".into(), 12)], "t9", "menu", Some("menu"), true);
    }

    /// The asking ends while a writer of something else holds the PR as it was
    /// before: the claim that is over stays over. (It came back, and the PR
    /// was nobody's to ask about until the tower restarted.)
    #[test]
    fn a_claim_that_is_over_doesnt_come_back() {
        let s = slow("claim-back", true, |_| {});
        s.prs.put(Pr { waiting: false, ..shop_pr(12, "a1") }, "update");
        let claim = Fix::claim(&s.prs.get(SHOP).unwrap(), "conflicts", 1, 1_000);
        assert!(s.prs.swap_fix(SHOP, &None, Some(claim.clone())));
        let prs = s.prs.clone();
        a_turn_ends_on_it(&s.prs, move || {
            assert!(prs.swap_fix(SHOP, &Some(claim.clone()), Some(Fix { asking: None, to: "new-1".into(), ..claim.clone() })));
        });
        let p = s.prs.get(SHOP).unwrap();
        let f = p.fix.unwrap();
        assert_eq!((p.waiting, f.to.as_str(), f.asking), (true, "new-1", None));
    }

    /// The claim is made while such a writer holds the PR: it stays, and the
    /// next tap starts no second session.
    #[test]
    fn a_claim_is_not_wiped_by_who_writes_something_else() {
        let s = slow("claim-wiped", true, |_| {});
        s.prs.put(Pr { waiting: false, ..shop_pr(12, "a1") }, "update");
        let prs = s.prs.clone();
        a_turn_ends_on_it(&s.prs, move || {
            let claim = Fix::claim(&prs.get(SHOP).unwrap(), "conflicts", 1, 1_000);
            assert!(prs.swap_fix(SHOP, &None, Some(claim)));
        });
        assert!(s.prs.get(SHOP).unwrap().waiting, "what the turn wrote is in");
        assert!(!resolve(&s.prs, &s, SHOP, "phone:p1", 2_000).unwrap().1);
        assert!(s.started.lock().unwrap().is_empty());
    }

    /// The same with any other writer, many times over.
    #[test]
    fn other_writers_leave_the_fix_alone() {
        let s = slow("other-writers", true, |_| {});
        let stop = std::sync::atomic::AtomicBool::new(false);
        let wrong = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    n += 1;
                    s.prs.set_described(SHOP, crate::describe::Described { summary: format!("s{n}"), of: n });
                }
            });
            let wrong = (0..300)
                .filter(|i| {
                    let pr = s.prs.get(SHOP).unwrap();
                    let claim = Fix::claim(&pr, "conflicts", 1, *i);
                    let done = Fix { asking: None, to: "new-1".into(), ..claim.clone() };
                    let kept = s.prs.swap_fix(SHOP, &pr.fix, Some(claim.clone())) && s.prs.swap_fix(SHOP, &Some(claim), Some(done.clone()));
                    std::thread::sleep(Duration::from_micros(400));
                    !kept || s.prs.get(SHOP).unwrap().fix != Some(done)
                })
                .count();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            wrong
        });
        assert_eq!(wrong, 0, "of 300 askings beside another writer");
    }

    /// A session gives up while somebody else is claiming it: the claim isn't
    /// put back to the one before.
    #[test]
    fn giving_up_leaves_a_newer_claim() {
        let s = slow("gives-up", true, |_| {});
        let stop = std::sync::atomic::AtomicBool::new(false);
        let lost = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    cant_fix(&s.prs, SHOP, "the column is gone", "t5").unwrap();
                }
            });
            let lost = (1..=300u64)
                .filter(|i| {
                    let claim = Some(Fix::claim(&shop_pr(12, "a1"), "conflicts", 1, *i));
                    while !s.prs.swap_fix(SHOP, &s.prs.get(SHOP).unwrap().fix, claim.clone()) {}
                    std::thread::sleep(Duration::from_micros(400));
                    s.prs.get(SHOP).unwrap().fix.is_none_or(|f| f.asked_ms != *i)
                })
                .count();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            lost
        });
        assert_eq!(lost, 0, "of 300 claims beside one who gives up");
    }

    /// The same for a PR's other own fields: a score given beside a writer
    /// of something else stays.
    #[test]
    fn other_writers_leave_the_score_alone() {
        let s = slow("other-score", true, |_| {});
        let stop = std::sync::atomic::AtomicBool::new(false);
        let lost = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    n += 1;
                    s.prs.set_described(SHOP, crate::describe::Described { summary: format!("s{n}"), of: n });
                }
            });
            let lost = (1..=300u64)
                .filter(|i| {
                    s.prs.set_score(SHOP, Some(crate::prscore::Score { line: format!("score {i}"), ..Default::default() }));
                    std::thread::sleep(Duration::from_micros(400));
                    s.prs.get(SHOP).unwrap().score.is_none_or(|k| k.line != format!("score {i}"))
                })
                .count();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            lost
        });
        assert_eq!(lost, 0, "of 300 scores beside another writer");
    }

    /// It conflicts, is asked about, is fixed, and conflicts again: asked anew. Closed meanwhile, or clean: nothing is kept.
    #[test]
    fn a_second_conflict_is_asked_about_anew() {
        let clean = |sha: &str| Pr { mergeable: "mergeable".into(), merge_state: "clean".into(), ..shop_pr(12, sha) };
        let s = slow("second", true, |_| {});
        assert!(resolve(&s.prs, &s, SHOP, "phone:p1", 1_000).unwrap().1);
        s.prs.put(clean("a2"), "update");
        tick(&s.prs, &s, 20_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none());
        s.prs.put(shop_pr(12, "a2"), "update");
        assert!(resolve(&s.prs, &s, SHOP, "phone:p1", 30_000).unwrap().1 && !resolve(&s.prs, &s, SHOP, "mac", 32_000).unwrap().1);
        assert_eq!(s.started.lock().unwrap().len(), 2);
        for (name, then) in [("second-clean", clean("a3")), ("second-closed", Pr { state: "closed".into(), ..shop_pr(12, "a3") })] {
            let s = slow(name, true, move |s: &Slow| s.prs.put(then.clone(), "update"));
            assert!(resolve(&s.prs, &s, SHOP, "mac", 1_000).unwrap().1);
            tick(&s.prs, &s, 20_000);
            assert!(s.prs.get(SHOP).unwrap().fix.is_none(), "{name}");
        }
    }

    /// Two devices at the same moment, and the tower's own look: one of them asks.
    #[test]
    fn taps_at_the_same_moment_ask_once() {
        for round in 0..20 {
            let s = slow(&format!("same-moment-{round}"), true, |_| std::thread::sleep(Duration::from_millis(20)));
            let gate = std::sync::Barrier::new(6);
            let asked: usize = std::thread::scope(|scope| {
                let taps: Vec<_> = (0..5).map(|_| scope.spawn(|| (gate.wait(), resolve(&s.prs, &s, SHOP, "mac", 1_000).unwrap().1).1)).collect();
                scope.spawn(|| (gate.wait(), tick(&s.prs, &s, 1_000)));
                taps.into_iter().map(|t| usize::from(t.join().unwrap())).sum()
            });
            assert!(asked <= 1, "round {round}: {asked}");
            assert_eq!(s.started.lock().unwrap().len(), 1, "round {round}");
        }
    }

    /// Nobody could be asked, or the asking itself broke: the PR is the
    /// user's again, its button back, and the next tap asks anew.
    #[test]
    fn a_pr_nobody_could_be_asked_about_is_given_back() {
        let s = slow("gives-back", false, |_| {});
        assert!(resolve(&s.prs, &s, SHOP, "mac", 1_000).unwrap_err().to_string().contains("the folder is gone"));
        let p = s.prs.get(SHOP).unwrap();
        assert!(fixes::with_user(&p) && !p.fix.as_ref().unwrap().taken() && p.fix.as_ref().unwrap().asking.is_none(), "{:?}", p.fix);
        assert!(resolve(&s.prs, &s, SHOP, "mac", 2_000).is_err());
        assert_eq!(s.started.lock().unwrap().len(), 2, "the next tap asks anew");

        let s = slow("breaks-off", true, |_| panic!("a bug on the way (this test's)"));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 1_000).unwrap_err().to_string().contains("broke off"));
        assert!(fixes::with_user(&s.prs.get(SHOP).unwrap()));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 2_000).unwrap().1);
    }

    /// The tower ended in the middle of it, and is up again. The session it
    /// was starting may still come up, so nobody is asked until that is
    /// over; then the asking is done after all, on every PR it was begun for.
    #[test]
    fn what_an_earlier_run_was_asking_is_asked_again() {
        let earlier = |sha: &str| Some(Fix { asking: Some(1), ..Fix::claim(&shop_pr(12, sha), "conflicts", 1, 1_000) });
        let over = 1_000 + fixes::START_MS;
        for p in [shop_pr(12, "a1"), Pr { waiting: false, ..shop_pr(12, "a1") }, Pr { session: String::new(), ..shop_pr(12, "a1") }] {
            let s = slow("earlier-run", true, |_| {});
            s.prs.put(p, "update");
            s.prs.set_fix(SHOP, earlier("a1"));
            // Read from the file, as the next run does.
            let file: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::temp_dir().join(format!("tower-fixes-earlier-run-{}/prs.json", std::process::id()))).unwrap()).unwrap();
            assert_eq!(file["prs"][0]["fix"]["asking"], 1);
            tick(&s.prs, &s, over - 1);
            assert!(!resolve(&s.prs, &s, SHOP, "mac", over - 1).unwrap().1);
            assert!(s.started.lock().unwrap().is_empty());
            tick(&s.prs, &s, over);
            tick(&s.prs, &s, over + 10_000);
            assert_eq!(s.started.lock().unwrap().len(), 1);
            assert_eq!(s.prs.get(SHOP).unwrap().fix.unwrap().to, "new-1");
        }
        // By then it merges cleanly: nothing to ask, and nothing kept.
        let s = slow("earlier-clean", true, |_| {});
        s.prs.set_fix(SHOP, earlier("a1"));
        s.prs.put(Pr { mergeable: "mergeable".into(), merge_state: "clean".into(), ..shop_pr(12, "a2") }, "update");
        tick(&s.prs, &s, over);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none() && s.started.lock().unwrap().is_empty());
    }

    #[test]
    fn a_pr_not_handed_to_the_user_or_in_a_chain_is_left_alone() {
        let prs = store("alone");
        prs.put(Pr { waiting: false, ..pr("conflicting", "dirty", "a1") }, "found");
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        tick(&prs, &hands, 1_000);
        assert!(hands.told.lock().unwrap().is_empty());
        let prs = store("chain");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { alive: vec!["t13y".into()], chain: vec!["eyzhub/eyzflow#841".into()], ..Default::default() };
        tick(&prs, &hands, 1_000);
        assert!(hands.told.lock().unwrap().is_empty(), "the chain asks it itself");
    }

    /// The whole way, with a stubbed `gh`: eyzflow #841 conflicts with dev
    /// (14 Nov, 40 minutes in the user's queue). Its session is told once;
    /// meanwhile it is on no merge card; it pushes, GitHub works it out,
    /// then it merges cleanly and comes to the user as a card.
    #[test]
    fn a_conflict_goes_to_its_session_and_the_card_comes_once_it_merges() {
        let gh = crate::prs::tests::fake_gh("fix-flow");
        let serve = |mergeable: &str, state: &str, sha: &str| {
            let v = serde_json::json!({
                "number": 841, "title": "Knowledge gaps: Draft help page", "url": "https://github.com/eyzhub/eyzflow/pull/841", "state": "OPEN",
                "isDraft": false, "mergeable": mergeable, "mergeStateStatus": state, "baseRefName": "dev", "headRefName": "gaps-draft",
                "headRefOid": sha, "body": "Drafts a help page.",
                "statusCheckRollup": [{"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"}],
            });
            std::fs::write(gh.with_file_name("pr-841.json"), v.to_string()).unwrap();
        };
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        let book = std::cell::RefCell::new(crate::decisions::Book::default());
        let k = "eyzhub/eyzflow#841";
        let look = |now: u64| -> Vec<u64> {
            prs.poll(k);
            tick(&prs, &hands, now);
            book.borrow_mut().sync_merges(&prs.list(), now);
            book.borrow().open.iter().filter(|d| d.kind == crate::decisions::Kind::Merge).flat_map(|d| d.prs.iter().map(|p| p.number)).collect()
        };
        serve("MERGEABLE", "CLEAN", "a1");
        prs.found(&[("eyzhub/eyzflow".to_string(), 841)], "t13y", "sooner eyzflow", Some("sooner-chatbot-answers"), true);
        assert_eq!(look(60_000), [841], "it merges cleanly: the user's card");
        // dev moved on: it conflicts. Off the user's queue at the same look, and its session told.
        serve("CONFLICTING", "DIRTY", "a1");
        assert_eq!(look(2 * 60_000), Vec::<u64>::new());
        assert!(book.borrow().closed.iter().any(|d| d.kind == crate::decisions::Kind::Merge), "its card went");
        for i in 3..8 {
            assert_eq!(look(i * 60_000), Vec::<u64>::new(), "no card while its session fixes it");
        }
        let told = hands.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "told once: {told:?}");
        assert!(told[0].0 == "t13y" && told[0].1.starts_with("Your PR #841 (") && told[0].1.contains(", branch gaps-draft) conflicts with dev"), "{told:?}");
        assert_eq!(crate::fixes::line(&prs.get(k).unwrap()).as_deref(), Some("Being fixed by sooner eyzflow: resolving its conflicts with dev."));
        // It pushed; GitHub works it out: still not the user's.
        serve("UNKNOWN", "UNKNOWN", "a2");
        assert_eq!(look(8 * 60_000), Vec::<u64>::new());
        // Clean: the fix is done and the card comes, once.
        serve("MERGEABLE", "CLEAN", "a2");
        assert_eq!(look(9 * 60_000), [841]);
        assert_eq!((prs.get(k).unwrap().fix, hands.told.lock().unwrap().len()), (None, 1));
    }

    /// eyzflow #884 on 16 Nov, replayed with a stubbed `gh`: #883 merged and
    /// #884 conflicted while its session was busy, so the notice waited in its
    /// queue; another session pushed a commit (still conflicting), then merged
    /// dev in and resolved it (448ee669), all before the notice was read. Then
    /// two stale notices went in; now: one notice, taken back unread, nothing
    /// for GitHub's "unknown" on the way, and the card comes.
    #[test]
    fn a_conflict_resolved_on_a_new_head_before_its_notice_is_read_sends_nothing() {
        let gh = crate::prs::tests::fake_gh("fix-884");
        let serve = |mergeable: &str, state: &str, sha: &str| {
            let v = serde_json::json!({
                "number": 884, "title": "Live editor switch", "url": "https://github.com/eyzhub/eyzflow/pull/884", "state": "OPEN",
                "isDraft": false, "mergeable": mergeable, "mergeStateStatus": state, "baseRefName": "dev", "headRefName": "live-editor-switch",
                "headRefOid": sha, "body": "The switch.",
                "statusCheckRollup": [{"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"}],
            });
            std::fs::write(gh.with_file_name("pr-884.json"), v.to_string()).unwrap();
        };
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let hands = Fake { alive: vec!["t7h".into()], busy: vec!["t7h".into()], ..Default::default() };
        let k = "eyzhub/eyzflow#884";
        let look = |now: u64| {
            prs.poll(k);
            tick(&prs, &hands, now);
        };
        serve("MERGEABLE", "CLEAN", "1a1");
        prs.found(&[("eyzhub/eyzflow".to_string(), 884)], "t7h", "eyzflow", Some("sandbox"), true);
        look(60_000);
        // GitHub still working it out after #883 merged, whatever state it shows: nothing.
        serve("UNKNOWN", "DIRTY", "1a1");
        look(2 * 60_000);
        assert!(hands.told.lock().unwrap().is_empty(), "unknown is no conflict");
        // It conflicts: told once; the session is busy, so it waits in its queue.
        serve("CONFLICTING", "DIRTY", "1a1");
        look(3 * 60_000);
        assert_eq!(prs.get(k).unwrap().fix.unwrap().queued, Some(100));
        // Another session pushes 441a4d82, still conflicting: no second notice ("your last update didn't fix it").
        serve("CONFLICTING", "DIRTY", "441a4d82");
        for i in 4..10 {
            look(i * 60_000);
        }
        let f = prs.get(k).unwrap().fix.unwrap();
        assert_eq!((hands.told.lock().unwrap().len(), f.head_asked.as_str(), f.tries), (1, "441a4d82", 1));
        // dev merged in, resolved at 448ee669: GitHub works it out, then clean. The unread notice is taken back.
        serve("UNKNOWN", "UNKNOWN", "448ee669");
        look(10 * 60_000);
        assert_eq!(*hands.withdrawn.lock().unwrap(), Vec::<u64>::new(), "not before GitHub says it merges");
        serve("MERGEABLE", "CLEAN", "448ee669");
        look(11 * 60_000);
        assert_eq!(*hands.withdrawn.lock().unwrap(), [100]);
        assert!(hands.queue.lock().unwrap().is_empty() && prs.get(k).unwrap().fix.is_none() && prs.get(k).unwrap().ready_for_user());
        for i in 12..20 {
            look(i * 60_000);
        }
        assert_eq!(hands.told.lock().unwrap().len(), 1, "nothing more sent");
    }

    #[test]
    fn a_read_notice_is_asked_again_once_per_new_head_only() {
        let prs = store("per-head");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { alive: vec!["t13y".into()], busy: vec!["t13y".into()], ..Default::default() };
        tick(&prs, &hands, 1_000);
        // Read at 5 min (it left the queue): the hour counts from then.
        hands.queue.lock().unwrap().clear();
        tick(&prs, &hands, 5 * 60_000);
        let f = prs.get("eyzhub/eyzflow#841").unwrap().fix.unwrap();
        // (A look counts what it takes itself, so on a busy Mac that is some milliseconds later.)
        assert!(f.queued.is_none() && (5 * 60_000..6 * 60_000).contains(&f.asked_ms), "{f:?}");
        tick(&prs, &hands, f.asked_ms + FIX_MS - 10_000);
        assert_eq!(hands.told.lock().unwrap().len(), 1);
        // Its push still conflicts: asked once for that head, however often it is looked at.
        prs.put(pr("conflicting", "dirty", "a2"), "update");
        for i in 0..5 {
            tick(&prs, &hands, 70 * 60_000 + i * 10_000);
        }
        let told = hands.told.lock().unwrap().clone();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told[1].1.contains("Your last update didn't fix it"));
    }

    #[test]
    fn its_session_saying_it_cant_brings_it_to_the_user() {
        let prs = store("cant");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        tick(&prs, &hands, 1_000);
        assert!(!prs.get("eyzhub/eyzflow#841").unwrap().ready_for_user());
        let p = cant_fix(&prs, "eyzhub/eyzflow#841", "the column it edits was removed on dev", "t13y").unwrap();
        assert_eq!(p.fix.as_ref().unwrap().back.as_deref(), Some("its session can't resolve it: the column it edits was removed on dev"));
        assert!(p.ready_for_user());
        // Not asked again for it.
        tick(&prs, &hands, 3 * 60 * 60_000);
        assert_eq!(hands.told.lock().unwrap().len(), 1);
        // One without conflicts has nothing to give up on.
        let clean = store("cant-clean");
        clean.put(pr("mergeable", "clean", "a1"), "found");
        assert!(cant_fix(&clean, "eyzhub/eyzflow#841", "x", "t13y").is_err());
    }

    /// A shop whose PR #12 fails a check: what the switch says, what GitHub shows, and what was asked of it.
    struct Shop {
        prs: Prs,
        hands: Fake,
        on: Mutex<bool>,
        /// What the failed checks did; None: GitHub doesn't answer.
        shows: Mutex<Option<Vec<Run>>>,
        reads: Mutex<usize>,
        /// Done while GitHub is asked what they did.
        reading: Mutex<Option<Box<dyn FnOnce(&Prs) + Send>>>,
        /// Done while the log is read.
        meanwhile: Mutex<Option<Box<dyn FnOnce(&Prs) + Send>>>,
    }

    impl Hands for Shop {
        fn room(&self) -> Option<String> {
            self.hands.room()
        }
        fn alive(&self, a: &str) -> bool {
            self.hands.alive(a)
        }
        fn find(&self, s: &str, r: &str) -> Option<(String, String)> {
            self.hands.find(s, r)
        }
        fn idle(&self, s: &str, r: &str) -> Option<(String, String)> {
            self.hands.idle(s, r)
        }
        fn start(&self, s: &str, r: &str, t: &str) -> Result<(String, String)> {
            self.hands.start(s, r, t)
        }
        fn tell(&self, a: &str, t: &str) -> Result<Option<u64>> {
            self.hands.tell(a, t)
        }
        fn tell_again(&self, a: &str, t: &str) -> Result<Option<u64>> {
            self.hands.tell_again(a, t)
        }
        fn waits(&self, id: u64) -> bool {
            self.hands.waits(id)
        }
        fn left_over(&self, id: u64) -> bool {
            self.hands.left_over(id)
        }
        fn withdraw(&self, id: u64) {
            self.hands.withdraw(id)
        }
        fn in_chain(&self, k: &str) -> bool {
            self.hands.in_chain(k)
        }
        fn repairs(&self) -> bool {
            *self.on.lock().unwrap()
        }
        fn runs(&self, _: &Pr) -> Result<Vec<Run>> {
            *self.reads.lock().unwrap() += 1;
            if let Some(f) = self.reading.lock().unwrap().take() {
                f(&self.prs);
            }
            self.shows.lock().unwrap().clone().ok_or_else(|| anyhow::anyhow!("offline"))
        }
        fn lines(&self, repo: &str, run: &Run) -> Option<String> {
            if let Some(f) = self.meanwhile.lock().unwrap().take() {
                f(&self.prs);
            }
            Some(format!("{repo} {}: expected 3 to be 4", run.name))
        }
    }

    use crate::failed::{Came, tests::{pr as cart, run}};

    impl Shop {
        fn new(name: &str, on: bool) -> Shop {
            Shop {
                prs: store(name),
                hands: Fake { alive: vec!["t5".into()], ..Default::default() },
                on: Mutex::new(on),
                shows: Mutex::new(Some(vec![run("CI / test", Came::Failed, "Run npm test")])),
                reads: Mutex::default(),
                reading: Mutex::default(),
                meanwhile: Mutex::default(),
            }
        }

        /// GitHub shows its checks in `state` at `sha`, and the tower looks at `min` minutes.
        fn at(&self, sha: &str, state: &str, min: u64) -> Pr {
            self.prs.put(cart(sha, state), "update");
            tick(&self.prs, self, min * 60_000);
            self.prs.get(SHOP).unwrap()
        }

        fn told(&self) -> usize {
            self.hands.told.lock().unwrap().len()
        }
    }

    fn back(p: &Pr) -> Option<&str> {
        p.fix.as_ref()?.back.as_deref()
    }

    /// With the switch on: told once for each commit what failed, twice at most, and no card meanwhile.
    #[test]
    fn r24_its_session_repairs_failed_checks_and_the_card_waits_for_them() {
        let s = Shop::new("checks-on", true);
        let p = s.at("a1", "passing", 0);
        assert!(p.failed.is_none() && p.ready_for_user());
        // The very moment it fails, it is no card, though nobody has looked yet.
        s.prs.put(cart("a1", "failing"), "update");
        assert!(!s.prs.get(SHOP).unwrap().ready_for_user());
        for min in 1..4 {
            assert!(!s.at("a1", "failing", min).ready_for_user());
        }
        let told = s.hands.told.lock().unwrap().clone();
        assert_eq!((told.len(), told[0].0.as_str(), *s.reads.lock().unwrap()), (1, "t5", 1), "once");
        assert!(told[0].1.starts_with("Your PR #12") && told[0].1.contains("acme/shop CI / test: expected 3 to be 4"), "{}", told[0].1);
        // It pushes; the checks run again and fail again: the second try.
        for (state, min) in [("none", 10), ("pending", 11), ("failing", 20), ("failing", 21)] {
            assert!(!s.at("a2", state, min).ready_for_user(), "{state}");
        }
        assert_eq!(s.told(), 2);
        assert!(s.hands.told.lock().unwrap()[1].1.contains("Your last repair didn't do it."));
        // And again: the user's, with why. Nobody is asked any more, whatever is pushed.
        for (sha, state, min) in [("a3", "pending", 30), ("a3", "failing", 40), ("a4", "failing", 50)] {
            let p = s.at(sha, state, min);
            assert_eq!(p.ready_for_user(), state == "failing", "{sha} {state}");
        }
        assert_eq!((s.told(), back(&s.prs.get(SHOP).unwrap())), (2, Some("CI / test still fails after two repairs by its session")));
        // They pass: all forgotten.
        let p = s.at("a5", "passing", 60);
        assert_eq!((p.fix.clone(), p.failed.clone(), p.ready_for_user()), (None, None, true));
    }

    /// Pressed, given back, and pressed again at the same commit, within a minute: its session is told each time.
    #[test]
    fn r24_a_press_after_it_came_back_tells_its_session_again() {
        let s = Shop::new("checks-press-again", false);
        s.at("a1", "failing", 0);
        for n in 1..4 {
            assert!(resolve(&s.prs, &s, SHOP, "mac", n * 10_000).unwrap().1);
            assert_eq!(s.told(), n as usize, "press {n}");
            cant_fix(&s.prs, SHOP, "the payment service is down", "t5").unwrap();
        }
        // Conflicts go the same way.
        let prs = store("conflicts-press-again");
        prs.insert_for_test(pr("conflicting", "dirty", "a1"));
        let hands = Fake { alive: vec!["t13y".into()], ..Default::default() };
        let k = prs.list()[0].key();
        for n in 1..4 {
            assert!(resolve(&prs, &hands, &k, "mac", n * 10_000).unwrap().1);
            assert_eq!(hands.told.lock().unwrap().len(), n as usize, "press {n}");
            cant_fix(&prs, &k, "both changed the same rule", "t13y").unwrap();
        }
    }

    /// The tower starts, and the file has a PR whose checks fail: no card before its first look, when it repairs them by itself.
    #[test]
    fn r24_at_its_start_the_switch_counts_from_the_first_moment() {
        let s = Shop::new("checks-start", false);
        s.prs.put(cart("a1", "failing"), "open");
        let file = std::env::temp_dir().join(format!("tower-fixes-checks-start-{}/prs.json", std::process::id()));
        let again = |on| Prs::at(file.clone(), PathBuf::from("/nonexistent/gh")).opened(on);
        for (on, card) in [(true, false), (false, true)] {
            assert_eq!(again(on).get(SHOP).unwrap().ready_for_user(), card, "{on:?}");
        }
        // It repaired them when it stopped: that goes on, unless the file says off by now.
        s.prs.put(Pr { failed: again(true).get(SHOP).unwrap().failed, ..cart("a1", "failing") }, "update");
        *s.on.lock().unwrap() = true;
        s.at("a1", "failing", 1);
        let was = s.prs.get(SHOP).unwrap();
        let p = again(true).get(SHOP).unwrap();
        assert_eq!((p.ready_for_user(), p.fix, p.failed), (false, was.fix.clone(), was.failed.clone()));
        assert!(again(false).get(SHOP).unwrap().failed.is_some_and(|f| !f.by_itself));
    }

    /// Off (the default): the card comes at once and nobody is asked, however often it looks; a press works.
    #[test]
    fn r24_off_only_a_press_asks_its_session() {
        let s = Shop::new("checks-off", false);
        for min in 0..5 {
            s.prs.put(cart("a1", "failing"), "update");
            assert!(s.prs.get(SHOP).unwrap().ready_for_user());
            let p = s.at("a1", "failing", min);
            assert_eq!((p.ready_for_user(), p.fix.clone(), fixes::for_press(&p)), (true, None, Some(CHECKS)));
        }
        assert_eq!((s.told(), *s.reads.lock().unwrap()), (0, 1), "read once");
        let (p, asked) = resolve(&s.prs, &s, SHOP, "mac", 6 * 60_000).unwrap();
        assert!(asked && !p.ready_for_user() && s.told() == 1);
        assert_eq!(fixes::line(&p).as_deref(), Some("Being repaired by cart: its failed check CI / test."));
        assert!(!resolve(&s.prs, &s, SHOP, "phone:p1", 7 * 60_000).unwrap().1 && s.told() == 1, "it is on it already");
        // It has its two tries, then the card is back.
        assert!(!s.at("a2", "failing", 20).ready_for_user());
        assert_eq!(s.told(), 2);
        assert!(s.at("a3", "failing", 30).ready_for_user());
        assert_eq!(s.told(), 2);
        // Pressed again: two more.
        assert!(resolve(&s.prs, &s, SHOP, "mac", 31 * 60_000).unwrap().1);
        assert!(!s.hands.told.lock().unwrap()[2].1.contains("last repair"));
        s.at("a4", "failing", 40);
        assert!(s.told() == 4 && s.at("a5", "failing", 50).ready_for_user() && s.told() == 4);
    }

    #[test]
    fn r24_switched_off_meanwhile_or_unreadable() {
        // The notice waits in its session's queue: taken back, and the card is there at once.
        let mut s = Shop::new("checks-switched", true);
        s.hands.busy = vec!["t5".into()];
        let p = s.at("a1", "failing", 0);
        assert_eq!(fixes::line(&p).as_deref(), Some("cart is asked to repair its failed check CI / test once its turn is over."));
        *s.on.lock().unwrap() = false;
        let p = s.at("a1", "failing", 1);
        assert_eq!((p.ready_for_user(), p.fix.clone(), s.hands.withdrawn.lock().unwrap().len()), (true, None, 1));
        // One the user pressed for goes on.
        assert!(resolve(&s.prs, &s, SHOP, "mac", 2 * 60_000).unwrap().1);
        let p = s.at("a1", "failing", 3);
        assert!(!p.ready_for_user() && p.fix.is_some() && s.hands.withdrawn.lock().unwrap().len() == 1);
    }

    /// Whatever keeps the tower from asking, the merge card is there: at the first failure, and where the second try would come.
    #[test]
    fn r24_where_nobody_is_asked_the_card_comes() {
        type Setup = (&'static str, fn(&mut Shop), usize);
        let cases: [Setup; 5] = [
            // (A file that can't be read is off: `config::repairs_checks`.)
            ("the switch is off", |s| *s.on.lock().unwrap() = false, 0),
            ("its session is gone", |s| s.hands.alive = vec![], 0),
            ("and one could be started", |s| (s.hands.alive, s.hands.can_start) = (vec![], true), 0),
            ("and the disk is full", |s| (s.hands.alive, s.hands.can_start, s.hands.room) = (vec![], true, Some("9 GB free".into())), 0),
            ("and others are there", |s| (s.hands.alive, s.hands.other, s.hands.idle) = (vec!["t9".into()], Some(("t9".into(), "other".into())), Some(("t9".into(), "other".into()))), 0),
        ];
        for (n, (name, set, told)) in cases.into_iter().enumerate() {
            let mut s = Shop::new(&format!("checks-nobody-{n}"), true);
            s.at("a1", "passing", 0);
            set(&mut s);
            for min in [1, 2, 60, 600] {
                let p = s.at("a1", "failing", min);
                assert!(p.ready_for_user() && fixes::for_press(&p) == Some(CHECKS), "{name}, {min} min");
            }
            assert_eq!((s.told(), s.hands.started.lock().unwrap().len()), (told, 0), "{name}");
            // The same once its first repair didn't do it.
            let mut s = Shop::new(&format!("checks-nobody-again-{n}"), true);
            assert!(!s.at("a1", "failing", 0).ready_for_user());
            set(&mut s);
            for min in [10, 11, 60, 600] {
                let p = s.at("a2", "failing", min);
                assert!(p.ready_for_user() && fixes::for_press(&p) == Some(CHECKS), "{name}, again, {min} min");
            }
            assert_eq!((s.told(), s.hands.started.lock().unwrap().len()), (1, 0), "{name}, again");
        }
        // It ended between the look and the asking: nobody is started for it then either.
        let mut s = Shop::new("checks-nobody-late", true);
        *s.shows.lock().unwrap() = None;
        s.at("a1", "failing", 0);
        *s.shows.lock().unwrap() = Some(vec![run("CI / test", Came::Failed, "Run npm test")]);
        (s.hands.alive, s.hands.can_start, s.hands.idle) = (vec![], true, Some(("t9".into(), "other".into())));
        let p = s.prs.get(SHOP).unwrap();
        let p = Pr { failed: Some(failed::read(p.failed.as_ref().unwrap(), &p, s.runs(&p).ok(), 0)), ..p };
        assert!(s.prs.swap(SHOP, |_| true, |q| q.failed = p.failed.clone()));
        let fix = claim_and_ask(&s.prs, &None, &p, CHECKS, 1, &s, 0, false).unwrap();
        assert_eq!((fix.back.as_deref(), s.told(), s.hands.started.lock().unwrap().len()), (Some("nobody could be asked to fix it (its session can't be reached)"), 0, 0));
        // The user's press opens a session, whatever the disk says; its second try is asked of that one.
        let mut s = Shop::new("checks-nobody-press", true);
        (s.hands.alive, s.hands.can_start, s.hands.room) = (vec!["t77".into()], true, Some("9 GB free".into()));
        let p = s.at("a1", "failing", 0);
        assert_eq!(fixes::line(&p).as_deref(), Some("Not repaired: its session can't be reached, and nobody else was asked. Yours to look at."));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().1);
        assert!(s.hands.started.lock().unwrap()[0].2.contains("It isn't your PR"));
        s.at("a2", "failing", 9);
        assert_eq!(s.hands.told.lock().unwrap().iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["t77"]);
    }

    /// Its session ended before it read the notice: that is taken back, and the card is there at that look.
    #[test]
    fn r24_a_notice_its_session_never_reads_ends_too() {
        let mut s = Shop::new("checks-unread-gone", true);
        s.hands.busy = vec!["t5".into()];
        let id = s.at("a1", "failing", 0).fix.unwrap().queued.unwrap();
        // It is at work, or Herdr doesn't answer for a moment: the notice waits.
        s.hands.alive = vec![];
        assert!(!s.at("a1", "failing", 300).ready_for_user() && s.hands.withdrawn.lock().unwrap().is_empty());
        s.hands.left_over.lock().unwrap().push(id);
        let p = s.at("a1", "failing", 301);
        assert_eq!((p.ready_for_user(), back(&p), s.hands.withdrawn.lock().unwrap().clone()), (true, Some(NOBODY), vec![id]));
        // There again, it isn't asked again: that is the user's to say.
        s.hands.alive = vec!["t5".into()];
        assert!(s.at("a1", "failing", 302).ready_for_user() && s.told() == 1);
        assert!(resolve(&s.prs, &s, SHOP, "mac", 303 * 60_000).unwrap().1 && s.told() == 2);
        // The tower ended while it asked, and GitHub says nothing since: nobody has it.
        let s = Shop::new("checks-asking-silent", true);
        *s.shows.lock().unwrap() = None;
        s.prs.put(cart("a1", "failing"), "update");
        let claim = Fix { asking: Some(1), ..Fix::claim(&s.prs.get(SHOP).unwrap(), CHECKS, 1, 0) };
        assert!(s.prs.swap_fix(SHOP, &None, Some(claim)));
        for min in [5, 6] {
            assert!(!s.at("a1", "failing", min).ready_for_user());
        }
        let p = s.at("a1", "failing", 7);
        assert!(p.ready_for_user() && back(&p).unwrap().starts_with("the tower stopped before it had asked anybody"));
    }

    /// A PR's button on its merge card says what it sends: its session gets that, to the letter,
    /// with the log's lines where they were left out.
    #[test]
    fn a_repairs_button_says_what_it_sends() {
        let said = |p: &Pr| crate::decisions::PrRef::of(p).repair;
        let prs = store("says-what-it-sends");
        let p = Pr { session: "t5".into(), ..shop_pr(12, "a1") };
        prs.put(p.clone(), "found");
        let hands = Fake { alive: vec!["t5".into()], ..Default::default() };
        let entry = said(&p).unwrap();
        assert_eq!((entry.question.as_str(), entry.label.as_str()), (SHOP, "Resolve conflicts"));
        assert!(entry.note.starts_with("If another session gets this") && !entry.note.contains("log"), "{}", entry.note);
        // Only while that is what it would send; from one that doesn't say what was shown, as it is.
        assert!(fixes::still(&p, Some(&entry.text)).is_ok() && fixes::still(&p, None).is_ok());
        assert!(fixes::still(&Pr { head: "menu-pictures".into(), ..p.clone() }, Some(&entry.text)).is_err());
        assert!(resolve(&prs, &hands, SHOP, "mac", 1_000).unwrap().1);
        assert!(fixes::still(&prs.get(SHOP).unwrap(), Some(&entry.text)).is_ok(), "somebody is on it: the press itself says so");
        assert_eq!(hands.told.lock().unwrap().iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(), [entry.text]);
        assert_eq!(said(&prs.get(SHOP).unwrap()), None, "its session is on it: no button");
        // With no session of its own it is worded for another one from the start.
        let entry = said(&Pr { session: String::new(), ..p }).unwrap();
        assert!(entry.text.contains("It isn't your PR") && entry.note.is_empty());

        let s = Shop::new("says-what-a-repair-sends", false);
        s.at("a1", "failing", 0);
        let p = s.at("a1", "failing", 5);
        let entry = said(&p).unwrap();
        assert_eq!(entry.label, "Have it repaired");
        assert!(entry.note.starts_with("The log is read when you press.") && entry.text.contains("[the lines of its log"), "{entry:?}");
        assert!(resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().1);
        let told = s.hands.told.lock().unwrap().iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
        let (before, after) = entry.text.split_once("[the lines of its log that say what failed]").unwrap();
        assert!(told.len() == 1 && told[0].starts_with(before) && told[0].ends_with(after) && !told[0].contains("[the lines"), "{told:?}");
    }

    /// At a press: its own session, else one that is free, else a new one; never whoever happens to be there.
    #[test]
    fn r24_a_press_goes_to_its_session_a_free_one_or_a_new_one() {
        let named = |a: &str| Some((a.to_string(), "other".to_string()));
        for (name, alive, idle, to) in [("own", vec!["t5", "t9"], named("t9"), "t5"), ("free", vec!["t8", "t9"], named("t9"), "t9"), ("new", vec!["t8"], None, "t77")] {
            let mut s = Shop::new(&format!("checks-press-{name}"), false);
            (s.hands.alive, s.hands.other, s.hands.idle, s.hands.can_start) = (alive.into_iter().map(String::from).collect(), named("t8"), idle, true);
            s.at("a1", "failing", 0);
            assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().0.fix.unwrap().to, to, "{name}");
        }
        // The one that resolved its conflicts isn't asked about its checks for that.
        let mut s = Shop::new("checks-press-conflicts", false);
        s.hands.alive = vec!["t5".into(), "t8".into()];
        s.at("a1", "failing", 0);
        let was = Fix { what: "conflicts".into(), to: "t8".into(), head_asked: "a1".into(), back: Some("it said no".into()), ..Default::default() };
        assert!(s.prs.swap_fix(SHOP, &None, Some(was)));
        assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().0.fix.unwrap().to, "t5");
    }

    #[test]
    fn r24_a_free_session_has_no_role_and_nothing_to_do() {
        let seen = |status: &str| crate::missions::seen_of(&serde_json::json!({ "address": "t9", "status": status, "where": "cart / api", "name": "api" }), None, None).unwrap();
        let t = |labels: serde_json::Value| serde_json::json!({ "address": "t9", "name": "api", "labels": labels });
        let plain = t(serde_json::json!({ "tower.name": "api" }));
        assert!(free(&plain, &seen("idle"), false) && free(&plain, &seen("done"), false) && !free(&plain, &seen("idle"), true));
        for status in ["working", "blocked", "error", "starting"] {
            assert!(!free(&plain, &seen(status), false), "{status}");
        }
        for role in ["reviewer", "planner", "home"] {
            assert!(!free(&t(serde_json::json!({ "tower.role": role })), &seen("idle"), false), "{role}");
        }
        assert!(!free(&t(serde_json::json!({ "tower.test": "1" })), &seen("idle"), false));
        assert!(!free(&serde_json::json!({ "address": "vps/t9", "name": "api" }), &seen("idle"), false), "its labels can't be seen");
        let job = crate::missions::Seen { job: Some(crate::running::Shown::default()), ..seen("done") };
        assert!(!free(&plain, &job, false));
    }

    /// Run again on the same commit between two looks, it is another run: read anew, asked about and pressed for as one that failed.
    #[test]
    fn r24_run_again_on_the_same_commit_it_is_read_again() {
        for on in [false, true] {
            let s = Shop::new(&format!("checks-again-{on}"), on);
            let show = |which: &str, came: Came, min: u64| {
                *s.shows.lock().unwrap() = Some(vec![run("CI / test", came, "Run npm test")]);
                let mut p = cart("a1", "failing");
                p.checks.which = vec![which.into()];
                s.prs.put(p, "update");
                tick(&s.prs, &s, min * 60_000);
                s.prs.get(SHOP).unwrap()
            };
            let p = show("10:00 7", Came::Never, 0);
            assert!(p.ready_for_user() && resolve(&s.prs, &s, SHOP, "mac", 1).is_err());
            for min in 1..4 {
                assert!(show("10:00 7", Came::Never, min).ready_for_user());
            }
            assert_eq!(*s.reads.lock().unwrap(), 1, "once for each run");
            let p = show("11:00 8", Came::Failed, 600);
            assert_eq!((p.checks_line().as_str(), *s.reads.lock().unwrap(), s.told()), ("1 check failing: CI / test", 2, on as usize));
            assert_eq!(p.ready_for_user(), !on);
            assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 601 * 60_000).unwrap().1, !on);
            assert_eq!(s.told(), 1);
        }
    }

    #[test]
    fn r24_nobody_is_asked_about_what_never_ran_or_cant_be_read() {
        let s = Shop::new("checks-never", true);
        *s.shows.lock().unwrap() = Some(vec![run("CI / test", Came::Never, "GitHub never started it")]);
        let p = s.at("a1", "failing", 0);
        assert!(p.ready_for_user() && s.told() == 0 && p.checks_line() == "CI / test never ran: GitHub never started it");
        assert!(resolve(&s.prs, &s, SHOP, "mac", 1).unwrap_err().to_string().contains("never ran: GitHub never started it"));
        // GitHub is silent: three looks, then the card as ever. What comes late is said on it, and takes it away no more.
        let s = Shop::new("checks-silent", true);
        *s.shows.lock().unwrap() = None;
        for n in 1..=3 {
            assert_eq!(s.at("a1", "failing", 0).ready_for_user(), n == 3);
        }
        assert_eq!((s.at("a1", "failing", 1).checks_line().as_str(), *s.reads.lock().unwrap()), ("1 check failing: CI / test", 3));
        *s.shows.lock().unwrap() = Some(vec![run("CI / test", Came::Failed, "Run npm test")]);
        let p = s.at("a1", "failing", 6);
        assert!(p.ready_for_user() && s.told() == 0 && fixes::for_press(&p) == Some(CHECKS));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 7 * 60_000).unwrap().1);
        // Not handed to the user yet: its session is still at it, and sees its checks itself.
        let s = Shop::new("checks-early", true);
        s.prs.put(Pr { waiting: false, ..cart("a1", "failing") }, "update");
        tick(&s.prs, &s, 0);
        assert_eq!((s.told(), *s.reads.lock().unwrap()), (0, 0));
        // Nor once it is at work on it again.
        s.at("a1", "failing", 1);
        s.prs.put(Pr { waiting: false, ..cart("a2", "failing") }, "update");
        tick(&s.prs, &s, 2 * 60_000);
        assert_eq!(*s.reads.lock().unwrap(), 1);
        // The user's "Merge all" is on it, which asks by itself.
        let mut s = Shop::new("checks-chain", true);
        s.hands.chain = vec![SHOP.into()];
        s.at("a1", "failing", 0);
        assert_eq!(s.told(), 0);
        assert!(resolve(&s.prs, &s, SHOP, "mac", 1).is_err());
    }

    #[test]
    fn r24_what_happens_while_it_is_asked_counts() {
        // Pushed to while the log was read: the lines are of another commit by now, nobody is told them.
        let s = Shop::new("checks-moved", true);
        *s.meanwhile.lock().unwrap() = Some(Box::new(|prs: &Prs| prs.put(cart("a2", "pending"), "update")));
        let p = s.at("a1", "failing", 0);
        assert_eq!((s.told(), p.fix.clone(), p.head_sha.as_str()), (0, None, "a2"));
        assert!(p.failed.unwrap().asked.is_empty());
        // Or while GitHub was asked what they did: that was the commit before.
        for on in [true, false] {
            let s = Shop::new("checks-moved-early", on);
            *s.reading.lock().unwrap() = Some(Box::new(|prs: &Prs| prs.put(cart("a2", "failing"), "update")));
            let p = s.at("a1", "failing", 0);
            assert!(s.told() == 0 && p.head_sha == "a2" && p.failed.is_none_or(|f| f.sha == "a2" && f.runs.is_none()), "{on}");
        }
        // Its session can't: said while its checks run again too, and it is the user's.
        let s = Shop::new("checks-cant", true);
        s.at("a1", "failing", 0);
        s.at("a1", "pending", 1);
        let p = cant_fix(&s.prs, SHOP, "it fails on dev too", "t5").unwrap();
        assert_eq!(back(&p), Some("its session can't repair it: it fails on dev too"));
        let p = s.at("a1", "failing", 5);
        assert_eq!((fixes::line(&p).as_deref(), p.ready_for_user(), s.told()), (Some("Not repaired: its session can't repair it: it fails on dev too. Yours to look at."), true, 1));
        // Said unasked, or before the switch went off: what is with the user stays there, with its reason.
        let s = Shop::new("checks-cant-unasked", false);
        s.at("a1", "failing", 0);
        cant_fix(&s.prs, SHOP, "the service is down", "t5").unwrap();
        for min in 1..3 {
            let p = s.at("a1", "failing", min);
            assert_eq!((back(&p), p.ready_for_user()), (Some("its session can't repair it: the service is down"), true));
        }
        // Asked, and an older copy written over it: neither the repair nor the count is lost.
        let s = Shop::new("checks-older", true);
        let old = cart("a1", "failing");
        let p = s.at("a1", "failing", 0);
        s.prs.put(Pr { title: "from before".into(), ..old }, "update");
        let now = s.prs.get(SHOP).unwrap();
        assert_eq!((now.fix, now.failed), (p.fix, p.failed));
        // It pushed before it read the notice: that stands, for the new commit, as the first try.
        let mut s = Shop::new("checks-follow", true);
        s.hands.busy = vec!["t5".into()];
        s.at("a1", "failing", 0);
        let p = s.at("a2", "failing", 5);
        assert_eq!((s.told(), p.failed.unwrap().asked, p.fix.unwrap().head_asked), (1, vec!["a2".to_string()], "a2".to_string()));
        // So too when the user pressed for it.
        let mut s = Shop::new("checks-follow-press", false);
        s.hands.busy = vec!["t5".into()];
        s.at("a1", "failing", 0);
        resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap();
        let p = s.at("a2", "failing", 5);
        assert_eq!((s.told(), p.failed.unwrap().asked, p.fix.unwrap().head_asked), (1, vec!["a2".to_string()], "a2".to_string()));
        // A draft in between, and ready again on the commit it was asked about: the user's, said as what it is.
        let s = Shop::new("checks-draft", true);
        s.at("a1", "failing", 0);
        s.prs.put(Pr { draft: true, ..cart("a1", "failing") }, "update");
        tick(&s.prs, &s, 60_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none());
        let p = s.at("a1", "failing", 2);
        assert!(p.ready_for_user() && s.told() == 1);
        assert_eq!(fixes::line(&p).as_deref(), Some("Not repaired: CI / test still fails, and its session was asked about this commit already. Yours to look at."));
    }

    /// The tower ended between noting that it asks and asking: asked once it is back.
    #[test]
    fn r24_a_restart_while_asking_is_made_good() {
        let s = Shop::new("checks-restart", true);
        s.prs.put(cart("a1", "failing"), "update");
        tick(&s.prs, &s, 0);
        s.hands.told.lock().unwrap().clear();
        let p = s.prs.get(SHOP).unwrap();
        let claim = Fix { asking: Some(1), ..Fix::claim(&p, CHECKS, 1, 0) };
        assert!(s.prs.swap_fix(SHOP, &p.fix, Some(claim)));
        tick(&s.prs, &s, fixes::START_MS - 1);
        assert_eq!(s.told(), 0, "the session it was starting may still come up");
        tick(&s.prs, &s, fixes::START_MS);
        let p = s.prs.get(SHOP).unwrap();
        assert_eq!((s.told(), p.fix.unwrap().tries, p.failed.unwrap().asked), (1, 1, vec!["a1".to_string()]));
    }
}
