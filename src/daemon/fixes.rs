//! In the daemon: each PR that waits for the user's merge and conflicts
//! with its base (or fell behind it) has its session told to fix it, once
//! for each new conflict, through the queue (`crate::fixes`). The session
//! saying it can't, or two tries that didn't fix it: it is the user's, on
//! its merge card, once.
//!
//! The same look reads what a PR's failed checks really did
//! (`daemon::failed`), for its card, and has them repaired the same way: by
//! itself only with `[prs] repair_failed_checks` on (`crate::failed`).
//!
//! By itself the tower asks only the PR's own session. Is that not there
//! (gone, or Herdr doesn't answer), or did it end before it read the notice,
//! it is looked for again for `GRACE_MS` (`not_there`): it may go on in
//! another terminal. Then, or when it ended with nothing pushed (`orphaned`),
//! the PR is the user's: another session has it, or one is started for it,
//! only when they press. One too busy to read the notice for `FIX_MS`: the
//! user has it too, and the notice waits on (`unread`); one that was typed in
//! and that its session never took waits as well. So no PR is out of sight
//! with nobody on it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};

use super::sendq::{Item, ItemState, ParkWhy, SendQueue};
use crate::failed::{self, CHECKS, Run};
use crate::fixes::{self, Act, BUSY, ENDED, FIX_MS, Fix, NOBODY};
use crate::prs::{Pr, Prs};
use crate::reopen::GRACE_MS;

/// How often the PRs are looked at (each poll of GitHub changes them at most every 30 s).
const EVERY: Duration = Duration::from_secs(10);

/// What the fixer needs of Herdr, the queue and the merge chains.
pub trait Hands: Send + Sync {
    /// How long a look that began then has taken (in ms).
    fn took(&self, since: std::time::Instant) -> u64 {
        since.elapsed().as_millis() as u64
    }
    /// The session is there to be told (not ended, not gone).
    fn alive(&self, address: &str) -> bool;
    /// It ended, as Herdr says: not when Herdr doesn't answer, nor while it moves to another account.
    fn ended(&self, _address: &str) -> bool {
        false
    }
    /// Another session of `space` working in `repo` (`owner/name`) that is free to take a PR over (`free`), and isn't `but`: its address and name.
    fn idle(&self, space: &str, repo: &str, but: Option<&str>) -> Option<(String, String)>;
    /// A session started in `space` in `repo`'s folder, with `task`: its address and name.
    fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)>;
    /// `text` into the session's queue: its id there if it waits (the session is busy).
    fn tell(&self, address: &str, text: &str) -> Result<Option<u64>>;
    /// `tell` at the user's press: though it was told the same a moment ago (it came back since).
    fn tell_again(&self, address: &str, text: &str) -> Result<Option<u64>>;
    /// The queued notice `id` still waits there, unread: also while it is typed in (`going_in`), as
    /// what a session's screen swallowed comes back.
    fn waits(&self, id: u64) -> bool;
    /// It is being typed in right now: whether its session has it shows in a moment, and until then it can't be taken back.
    fn going_in(&self, _id: u64) -> bool {
        false
    }
    /// Its session ended before it read the notice `id`: that lies in its queue, for nobody.
    fn left_over(&self, _id: u64) -> bool {
        false
    }
    /// ... and another session is at its address now.
    fn another_there(&self, _id: u64) -> bool {
        false
    }
    /// Takes the queued notice `id` back. False: it couldn't, its session is reading it.
    fn withdraw(&self, id: u64) -> bool;
    /// The cards the session itself has open with the user: neither on hold, nor a merge's.
    fn cards(&self, _address: &str) -> Vec<String> {
        vec![]
    }
    /// The user dismissed that card, or put it on hold.
    fn set_aside(&self, _card: &str) -> bool {
        false
    }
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
        let now = begun + hands.took(clock);
        let Some(looked) = look(prs, hands, pr, on, now) else { continue };
        pr = looked;
        // Its notice is being typed in: whether it is read or still waits, the next look sees.
        if pr.fix.as_ref().and_then(|f| f.queued).is_some_and(|id| hands.going_in(id)) {
            continue;
        }
        // A notice that waited in its session's queue and left it: read from now on.
        if let Some(id) = pr.fix.as_ref().and_then(|f| f.queued)
            && !hands.waits(id)
        {
            let read = pr.fix.clone().map(|f| f.read(now));
            if !prs.swap_fix(&k, &pr.fix, read.clone()) {
                continue;
            }
            pr.fix = read;
        }
        let queued = pr.fix.as_ref().and_then(|f| f.queued);
        let chain = hands.in_chain(&k);
        let left = if chain { None } else { left_alone(prs, hands, &mut pr, now) };
        let mut act = fixes::step(&pr, now, queued.is_some());
        if let Some(id) = queued.filter(|_| !chain && matches!(act, Act::Nothing | Act::Follow)) {
            if hands.left_over(id) {
                never_read(prs, hands, &pr, id, now);
                continue;
            }
            // (The user's card says it, or its session's own: what is done about it stays.)
            if let Some(next) = unread(hands, &pr, now).map(Some)
                && prs.swap_fix(&k, &pr.fix, next.clone())
            {
                pr.fix = next;
            }
        }
        // (What a chain merges is the chain's. What is fixed or asked anew has its own end.)
        let orphan = if left.is_some() || chain || !matches!(act, Act::Nothing | Act::Follow) { left } else { orphaned(prs, hands, &mut pr, now) };
        let alone = orphan.is_some();
        if let Some(why) = orphan {
            act = Act::Back(why);
        }
        // An earlier run of the tower ended while it asked about it, or nobody was there: still to be done.
        let undone = pr.fix.as_ref().is_some_and(|f| f.asking.is_some() || f.unasked() && (pr.waiting || !f.looked_for()));
        // Only those handed to the user (another is still its session's work), and none a chain
        // merges: of the others, only a notice no longer true is taken back.
        let skip = !undone && !pr.waiting || chain;
        if skip && act != Act::Clear && !alone {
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
            Act::Back(why) => {
                if give_back(prs, &pr, why)
                    && let Some(id) = queued
                {
                    eprintln!("[fixes] {k}: its notice #{id} hadn't reached its session, taken back");
                    hands.withdraw(id);
                }
            }
            // Only its own session is asked by itself.
            Act::Ask { what, tries } if whom(&pr, hands, false).is_none() => match not_there(&pr, now) {
                Ok(_) if pr.fix.as_ref().is_some_and(Fix::unasked) => {}
                Ok(since) => {
                    eprintln!("[fixes] {k}: its session ({}) isn't there: looked for again", pr.session);
                    prs.swap_fix(&k, &pr.fix, Some(Fix::nobody(&pr, what, tries, since, now)));
                }
                Err(why) => {
                    give_back(prs, &pr, why.into());
                }
            },
            Act::Ask { what, tries } => {
                claim_and_ask(prs, &pr.fix, &pr, what, tries, hands, now, false);
            }
        }
    }
}

/// Its session isn't there to be asked about `pr`: since when it is looked
/// for, or why it is the user's now. (It may be moving to another terminal,
/// or Herdr didn't answer: `GRACE_MS`.)
fn not_there(pr: &Pr, now: u64) -> Result<u64, &'static str> {
    if pr.session.is_empty() {
        return Err("the tower knows no session of its own, and nobody else was asked");
    }
    let since = pr.fix.as_ref().filter(|f| f.unasked()).and_then(|f| f.gone_ms).unwrap_or(now);
    if now.saturating_sub(since) < GRACE_MS { Ok(since) } else { Err(NOBODY) }
}

/// Its session ended before it read the notice `id`: that is taken back at
/// once, and the session is looked for again. (With the user already, it stays there.)
fn never_read(prs: &Prs, hands: &dyn Hands, pr: &Pr, id: u64, now: u64) {
    let k = pr.key();
    let Some(f) = &pr.fix else { return };
    let next = if f.back.is_none() { Fix::nobody(pr, &f.what, f.tries, now, now) } else { Fix { queued: None, back: f.back.clone().map(|b| if b == BUSY { NOBODY.into() } else { b }), ..f.clone() } };
    let another = hands.another_there(id);
    if prs.swap(&k, |p| p.fix == pr.fix, |p| {
        p.fix = Some(next);
        if another {
            stranger(p, &f.to);
        }
    }) {
        eprintln!("[fixes] {k}: {} ended before it read notice #{id}, taken back{}", f.to, if another { "; another session is there now, and isn't asked" } else { "" });
        hands.withdraw(id);
    }
}

/// The session at `address` isn't the one that was asked about `p` there.
fn stranger(p: &mut Pr, address: &str) {
    if !p.strangers.iter().any(|a| a == address) {
        p.strangers.push(address.into());
    }
}

/// The same for the request a chain had asked `address` about `key` with.
pub(super) fn asked_there(prs: &Prs, key: &str, address: &str) {
    if prs.swap(key, |p| !p.strangers.iter().any(|a| a == address), |p| stranger(p, address)) {
        eprintln!("[merges] {key}: another session is at {address} now, and isn't asked");
    }
}

/// The fix of `pr` once its session hasn't read the notice for `FIX_MS`: it
/// is busy, or waits for the user itself. The user's too then (`Fix::busy`),
/// unless that session has a card of its own with them: that one says it
/// (`Fix::beside`) until it is dismissed or on hold. Is it answered, the
/// session goes on, and its time counts anew. None: as it is.
fn unread(hands: &dyn Hands, pr: &Pr, now: u64) -> Option<Fix> {
    let f = pr.fix.as_ref().filter(|f| f.queued.is_some() && f.back.is_none())?;
    let on = |card: &String| Fix { beside: Some(card.clone()), ..f.clone() };
    let busy = || {
        eprintln!("[fixes] {}: {} hasn't read its notice: the user's too", pr.key(), f.to);
        Fix { back: Some(BUSY.into()), beside: None, ..f.clone() }
    };
    let Some(card) = &f.beside else {
        return (now.saturating_sub(f.asked_ms) >= FIX_MS).then(|| hands.cards(&f.to).first().map_or_else(busy, on));
    };
    let cards = hands.cards(&f.to);
    if cards.contains(card) {
        return None;
    }
    if hands.set_aside(card) {
        return Some(busy());
    }
    Some(cards.first().map_or_else(|| Fix { beside: None, asked_ms: now, ..f.clone() }, on))
}

/// A "Merge all" that is over leaves its request (`f`) in the queue, unread:
/// it stands as any other notice from now on (`unread`).
pub(super) fn hand_over(prs: &Prs, hands: &dyn Hands, key: &str, f: Fix, now: u64) {
    let Some(pr) = prs.get(key) else { return };
    let f = unread(hands, &Pr { fix: Some(f.clone()), ..pr }, now).unwrap_or(f);
    prs.swap(key, Pr::open, |p| {
        // (The user pressed for it: its repair is followed whatever the switch says.)
        if let Some(k) = p.failed.as_mut().filter(|_| f.what == CHECKS) {
            (k.pressed, k.asked) = (true, vec![f.head_asked.clone()]);
        }
        p.fix = Some(f);
    });
}

/// Whether nobody has the fix of `pr` any more, and why: the session that
/// read about it ended. It may go on in another terminal (`Prs::carry_over`):
/// only once it has been gone for `GRACE_MS`. One that pushed did its part.
fn orphaned(prs: &Prs, hands: &dyn Hands, pr: &mut Pr, now: u64) -> Option<String> {
    let f = pr.fix.clone().filter(|f| f.back.is_none() && !f.to.is_empty() && f.queued.is_none())?;
    let gone_ms = (pr.head_sha == f.head_asked && hands.ended(&f.to)).then(|| f.gone_ms.unwrap_or(now));
    if gone_ms != f.gone_ms {
        let next = Some(Fix { gone_ms, ..f });
        if prs.swap_fix(&pr.key(), &pr.fix, next.clone()) {
            pr.fix = next;
        }
    }
    gone_ms.is_some_and(|t| now.saturating_sub(t) >= GRACE_MS).then(|| ENDED.into())
}

/// Whether nobody has `pr` that its session never handed to the user, and why
/// it is theirs: it is in conflict (or behind), and that session ended. Nobody
/// is asked, neither now nor when it is there again: then it has it as before.
/// It may go on in another terminal, as in `orphaned`: only once it has been
/// gone for `GRACE_MS`. One that is being fixed has its own end.
fn left_alone(prs: &Prs, hands: &dyn Hands, pr: &mut Pr, now: u64) -> Option<String> {
    let nobodys = pr.fix.as_ref().is_none_or(|f| f.looked_for() || f.back.is_some() && f.queued.is_none());
    if pr.waiting || !nobodys || pr.session.is_empty() {
        return None;
    }
    let what = fixes::trouble(pr).filter(|t| *t != CHECKS)?;
    let gone = hands.ended(&pr.session) || pr.strangers.contains(&pr.session);
    let next = match pr.fix.clone() {
        None => gone.then(|| Fix::nobody(pr, what, 0, now, now)),
        Some(f) if !gone && f.looked_for() => None,
        Some(f) => Some(Fix { gone_ms: gone.then(|| f.gone_ms.unwrap_or(now)), ..f }),
    };
    if next != pr.fix {
        if !prs.swap_fix(&pr.key(), &pr.fix, next.clone()) {
            return None;
        }
        pr.fix = next;
    }
    let f = pr.fix.as_ref()?;
    // (What was said of it before stays: that its session can't, say.)
    (now.saturating_sub(f.gone_ms?) >= GRACE_MS).then(|| f.back.clone().unwrap_or(NOBODY.into()))
}

/// `pr` is the user's now: `why`, on its merge card. (Also when its session never handed it
/// to them: a card is all that says so.) False: its fix changed meanwhile.
fn give_back(prs: &Prs, pr: &Pr, why: String) -> bool {
    let k = pr.key();
    eprintln!("[fixes] {k} is the user's: {why}");
    let f = pr.fix.clone().unwrap_or_else(|| Fix { what: fixes::trouble(pr).unwrap_or(CHECKS).into(), head_asked: pr.head_sha.clone(), ..Default::default() });
    let back = Fix { back: Some(why), queued: None, gone_ms: None, beside: None, ..f };
    prs.swap(&k, |p| p.fix == pr.fix, |p| (p.fix, p.waiting) = (Some(back), true))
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
    // (By itself, and nobody was there to ask: the user's, as in `give_back`. One who pressed is told at once.)
    let theirs = !pressed && fix.back.is_some();
    if !prs.swap(&k, |p| p.fix.as_ref() == Some(&claim), |p| (p.fix, p.waiting) = (Some(fix.clone()), p.waiting || theirs)) {
        eprintln!("[fixes] {k}: its fix changed while {} was asked: left as it is", if fix.to.is_empty() { "somebody" } else { &fix.to });
    }
    Some(fix)
}

fn space_of(pr: &Pr) -> &str {
    pr.space.as_deref().unwrap_or_default()
}

/// Who is there to fix `pr`. By itself: the one that has it
/// already, else its own session; None: nobody is asked. When the user
/// `pressed`: its own, else one that is free (`Hands::idle`); None: one is
/// started. Never the one that was too busy to read the notice (`Fix::busy`),
/// nor whoever is at the address of one that ended (`Pr::strangers`).
fn whom(pr: &Pr, hands: &dyn Hands, pressed: bool) -> Option<(String, String)> {
    let has_it = pr.fix.as_ref().filter(|_| !pressed).map(|f| (f.to.clone(), f.to_name.clone()));
    let own = (pr.session.clone(), pr.name.clone());
    let busy = pr.fix.as_ref().filter(|f| f.busy()).map(|f| f.to.as_str());
    let space = space_of(pr);
    has_it
        .into_iter()
        .chain([own])
        .find(|(a, _)| !a.is_empty() && busy != Some(a) && !pr.strangers.contains(a) && hands.alive(a))
        .or_else(|| if pressed && !space.is_empty() { hands.idle(space, &pr.repo, busy) } else { None })
}

/// It can be given another session's PR to fix: at its prompt with
/// nothing running or `waiting` for it, and a session like any other. A
/// reviewer, a planner or a space's home tab is none, by its label and
/// whatever it is called; one whose labels can't be seen isn't known to be.
/// (A tower's own session has neither label, and never comes this far: `missions::seen_of` leaves it out.)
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
    // (Whoever isn't its own session is told its branch, and to leave the one it is on alone. So is one that is
    // free at the address of its own, which ended.)
    let own = |a: &str| a == pr.session && !pr.strangers.iter().any(|s| s == a);
    let text = |own: bool| if what == CHECKS { failed::ask_text(pr, tries, own, quotes) } else { fixes::ask_text(pr, what, tries, &k, own) };
    let mut fix = Fix { what: what.into(), head_asked: pr.head_sha.clone(), base: pr.base.clone(), asked_ms: now, tries, ..Default::default() };
    let space = space_of(pr);
    let told = match whom(pr, hands, pressed) {
        Some((address, name)) => if pressed { hands.tell_again(&address, &text(own(&address))) } else { hands.tell(&address, &text(own(&address))) }.map(|q| (address, name, q)),
        // (It ended since it was looked for.)
        None if !pressed => Err(anyhow::anyhow!("its session can't be reached")),
        None if space.is_empty() => Err(anyhow::anyhow!("it has no space to start a session in")),
        // (It may start in the space's own worktree, where others work.)
        None => hands.start(space, &pr.repo, &text(false)).map(|(a, n)| (a, n, None)),
    };
    match told {
        Ok((address, name, queued)) => {
            eprintln!("[fixes] {k} {} at {}: asked {address} to fix it (try {tries}{})", match what { "conflicts" => "conflicts", CHECKS => "fails its checks", _ => "is behind" }, pr.head_sha, if queued.is_some() { ", queued" } else { "" });
            (fix.to, fix.to_name, fix.queued) = (address, name, queued);
        }
        // (Not up yet, or gone this moment: looked for again.)
        Err(e) if !pressed && let Ok(since) = not_there(pr, now) => {
            eprintln!("[fixes] {k}: {} can't be asked now: {e:#}", pr.session);
            fix = Fix::nobody(pr, what, tries, since, now);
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
/// its repo that is free, else one started in its worktree's repo, whatever room the disk has) is asked now, through
/// the queue, to merge the latest base into the branch, resolve the
/// conflicts, run its checks again and push, never merge; a fresh try,
/// even after one that came back to them. One being fixed already is left
/// to it (nothing sent twice). Is it theirs since its session is too busy
/// to read the notice, that is taken back, and another one is asked. Its merge card comes back once GitHub says it
/// merges cleanly. The PR as it is now, and whether someone was asked now.
/// `shown`: what the card showed the button to send, when the press says so. Only that goes in
/// (`fixes::still`), also when the PR changes while its log is read.
pub fn resolve(prs: &Prs, hands: &dyn Hands, key: &str, shown: Option<&str>, by: &str, now: u64) -> Result<(Pr, bool)> {
    // The fix whose session was too busy to read its notice, once that is taken back.
    let mut busy: Option<Fix> = None;
    loop {
        let pr = prs.known(key)?;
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
        fixes::still(&pr, shown)?;
        let mut was = pr.fix.clone();
        let unread = pr.fix.as_ref().filter(|f| f.busy()).and_then(|f| Some((f, f.queued?)));
        if let Some((f, id)) = unread {
            // Taken back first, and only once nobody else can ask.
            was = Some(Fix::claim(&pr, what, 1, now));
            if !prs.swap_fix(key, &pr.fix, was.clone()) {
                continue;
            }
            if !hands.withdraw(id) {
                eprintln!("[fixes] {key}: {by} asks to resolve it; {} is getting its notice #{id} just now", f.to);
                // (Does it come back unread, so does the card, at the next look: `asked_ms` stays.)
                prs.swap_fix(key, &was, Some(if hands.waits(id) { Fix { back: None, ..f.clone() } } else { f.clone().read(now) }));
                return Ok((prs.get(key).unwrap_or(pr), false));
            }
            busy = Some(f.clone());
        }
        // A fresh try: what came back to the user before is theirs no more. (But who is asked goes by who was too busy: `whom`.)
        let fresh = Pr { fix: busy.clone().or_else(|| pr.fix.clone().map(|f| Fix { back: None, tries: 0, ..f })), ..pr.clone() };
        let Some(fix) = claim_and_ask(prs, &was, &fresh, what, 1, hands, now, true) else {
            // (Changed while it was read: looked at anew, as it is now, and nobody is being asked.)
            if unread.is_some() {
                prs.swap_fix(key, &was, None);
            }
            continue;
        };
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
        let pr = prs.known(key)?;
        // (A repair of its checks can be given up while they run again, too.)
        let repair = pr.fix.as_ref().is_some_and(|f| f.what == CHECKS);
        if fixes::for_press(&pr).is_none() && !repair {
            bail!("{key} has no conflicts with {} the tower knows of: nothing to give up on", pr.base);
        }
        let mut f = pr.fix.clone().unwrap_or_else(|| Fix { what: fixes::for_press(&pr).unwrap_or("conflicts").into(), to: by.into(), ..Default::default() });
        let why = why.trim();
        let it = if f.what == CHECKS { "repair" } else { "resolve" };
        f.back = Some(if why.is_empty() { format!("its session says it can't {it} it") } else { format!("its session can't {it} it: {why}") });
        (f.asking, f.beside) = (None, None);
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
    pub decisions: super::decisions::Decisions,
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

/// Whether Herdr says that a session ended. (No answer says nothing of it.)
fn over(look: &crate::hc::Lookup) -> bool {
    use crate::hc::Lookup;
    match look {
        Lookup::Found(t) => t["state"] != "live",
        Lookup::Gone => true,
        Lookup::Unreachable(_) => false,
    }
}

/// Whether a session ended, for good as far as Herdr knows, and isn't moving to another account.
pub(super) fn ended(address: &str) -> bool {
    !super::failover::holds(address) && over(&crate::hc::lookup(address))
}

/// The queue's id of a message that waits for its session; None: it has it.
pub(super) fn waiting(added: super::sendq::Added) -> Option<u64> {
    match added {
        super::sendq::Added::Queued { id, .. } => Some(id),
        super::sendq::Added::Sent { .. } => None,
    }
}

/// Whether message `id` waits for a session that is gone. (The queue parks what is left then, not when
/// Herdr doesn't answer or the session moves to another account.)
pub(super) fn left_over(sendq: &SendQueue, id: u64) -> bool {
    left(&sendq.items(), id, &ended)
}

/// Whether another session is at the address message `id` waits for. (Its own ended.)
pub(super) fn another_there(sendq: &SendQueue, id: u64) -> bool {
    sendq.items().iter().any(|i| i.id == id && matches!(i.state(), ItemState::Parked(ParkWhy::Replaced)))
}

/// Whether message `id` is parked: nobody types it by itself any more.
pub(super) fn parked(sendq: &SendQueue, id: u64) -> bool {
    sendq.items().iter().any(|i| i.id == id && matches!(i.state(), ItemState::Parked(_)))
}

/// No hand-over takes this long (`hc send` has a minute, and may wait for the one before it).
const HAND_OVER_MS: u64 = 3 * 60_000;

/// Whether `items` has message `id` typed in right now. A claim older than that is one a crash left,
/// which the queue clears at its next start: until then nobody types it, and it waits.
fn typed_now(items: &[Item], id: u64, now: u64) -> bool {
    items.iter().any(|i| i.id == id && matches!(i.state(), ItemState::Claimed { since_ms, .. } if now.saturating_sub(since_ms) < HAND_OVER_MS))
}

/// The same of the queue's `items`. One parked for anything else, as when its session never took
/// it, is that session's as long as it hasn't `ended`: the queue doesn't park it a second time.
fn left(items: &[Item], id: u64, ended: &dyn Fn(&str) -> bool) -> bool {
    items.iter().find(|i| i.id == id).is_some_and(|i| match i.state() {
        ItemState::Parked(ParkWhy::Gone | ParkWhy::Replaced) => true,
        ItemState::Parked(_) => ended(&i.session),
        _ => false,
    })
}

impl Hands for Real {
    fn alive(&self, address: &str) -> bool {
        crate::hc::is_live(address)
    }

    fn ended(&self, address: &str) -> bool {
        ended(address)
    }

    fn idle(&self, space: &str, repo: &str, but: Option<&str>) -> Option<(String, String)> {
        let items = self.sendq.items();
        in_repo(space, repo, |t, s| but != Some(s.address.as_str()) && free(t, s, items.iter().any(|i| i.session == s.address)))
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
        self.sendq.items().iter().any(|i| i.id == id)
    }

    fn going_in(&self, id: u64) -> bool {
        typed_now(&self.sendq.items(), id, crate::history::now_ms())
    }

    fn left_over(&self, id: u64) -> bool {
        left_over(&self.sendq, id)
    }

    fn another_there(&self, id: u64) -> bool {
        another_there(&self.sendq, id)
    }

    fn withdraw(&self, id: u64) -> bool {
        let gone = self.sendq.cancel(id);
        if let Err(e) = &gone {
            eprintln!("[fixes] couldn't take back #{id}: {e:#}");
        }
        gone.is_ok()
    }

    fn cards(&self, address: &str) -> Vec<String> {
        self.decisions.cards_of(address)
    }

    fn set_aside(&self, card: &str) -> bool {
        self.decisions.set_aside(card)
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

    /// A press that says nothing of what its card showed.
    fn resolve(prs: &Prs, hands: &dyn Hands, key: &str, by: &str, now: u64) -> Result<(Pr, bool)> {
        super::resolve(prs, hands, key, None, by, now)
    }

    /// Sessions that are there or not, and what each was told.
    #[derive(Default)]
    struct Fake {
        alive: Vec<String>,
        /// Herdr doesn't answer: of one that isn't `alive` nothing is known.
        silent: bool,
        /// Those `alive` ended a moment ago, as Herdr said then.
        back: bool,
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
        /// What the queue has left to give is typed in this moment: it can't be taken back.
        reading: bool,
        /// The same of these, and they stay in the queue until their session has them.
        typing: Mutex<Vec<u64>>,
        /// Where a notice stands is a real queue's to say (`Shop::queue`).
        real: Mutex<Option<Real>>,
        /// The cards sessions have open with the user (whose, its id), and those dismissed or on hold.
        cards: Mutex<Vec<(String, String)>>,
        aside: Mutex<Vec<String>>,
    }

    impl Hands for Fake {
        /// (No time of its own: a test says when a look is, to the millisecond.)
        fn took(&self, _: std::time::Instant) -> u64 {
            0
        }
        fn alive(&self, a: &str) -> bool {
            self.alive.iter().any(|x| x == a)
        }
        fn ended(&self, a: &str) -> bool {
            (!self.alive(a) || self.back) && !self.silent
        }
        fn idle(&self, _: &str, _: &str, but: Option<&str>) -> Option<(String, String)> {
            self.idle.clone().filter(|(a, _)| but != Some(a))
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
            self.real.lock().unwrap().as_ref().map_or_else(|| self.queue.lock().unwrap().contains(&id), |r| r.waits(id))
        }
        fn going_in(&self, id: u64) -> bool {
            self.real.lock().unwrap().as_ref().map_or_else(|| self.typing.lock().unwrap().contains(&id), |r| r.going_in(id))
        }
        fn left_over(&self, id: u64) -> bool {
            self.real.lock().unwrap().as_ref().map_or_else(|| self.left_over.lock().unwrap().contains(&id), |r| left(&r.sendq.items(), id, &|a| self.ended(a)))
        }
        fn another_there(&self, id: u64) -> bool {
            self.real.lock().unwrap().as_ref().is_some_and(|r| r.another_there(id))
        }
        fn withdraw(&self, id: u64) -> bool {
            if let Some(r) = &*self.real.lock().unwrap() {
                return r.withdraw(id);
            }
            if self.going_in(id) {
                return false;
            }
            let mut queue = self.queue.lock().unwrap();
            let there = queue.contains(&id) && !self.reading;
            queue.retain(|&i| i != id);
            self.withdrawn.lock().unwrap().push(id);
            there
        }
        fn cards(&self, a: &str) -> Vec<String> {
            self.cards.lock().unwrap().iter().filter(|(of, _)| of == a).map(|(_, id)| id.clone()).collect()
        }
        fn set_aside(&self, card: &str) -> bool {
            self.aside.lock().unwrap().iter().any(|c| c == card)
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
        assert_eq!(fixes::line(&now), Some(format!("Being fixed by {}: resolving its conflicts with dev.", now.name)));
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
    fn a_session_for_a_conflict_opens_only_when_the_user_presses() {
        let of = |name: &str| {
            let prs = store(name);
            prs.put(shop_pr(12, "a1"), "found");
            prs
        };
        let can = |alive: &[&str]| Fake { can_start: true, alive: alive.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        // Nobody there: none is opened, however often it is looked at, and it is the user's.
        let prs = of("press-opens");
        let hands = can(&[]);
        for n in 1..=4 {
            tick(&prs, &hands, n * 60_000);
        }
        assert!(hands.started.lock().unwrap().is_empty() && prs.get(SHOP).unwrap().ready_for_user());
        // Their press opens one, as the first try.
        assert!(resolve(&prs, &hands, SHOP, "mac", 300_000).unwrap().1);
        assert_eq!((hands.started.lock().unwrap().len(), prs.get(SHOP).unwrap().fix.unwrap().tries), (1, 1));
        // Its session is there: told, that opens nothing.
        let prs = of("press-there");
        let hands = can(&["gone"]);
        tick(&prs, &hands, 1_000);
        assert_eq!((hands.told.lock().unwrap().len(), hands.started.lock().unwrap().len()), (1, 0));
    }

    #[test]
    fn its_own_session_is_told_once_and_gone_a_press_finds_or_starts_another() {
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

        // Its session gone: another of the space in the repo, at the user's press.
        let prs = store("other");
        prs.put(pr("mergeable", "behind", "a1"), "found");
        let hands = Fake { idle: Some(("t20".into(), "other".into())), ..Default::default() };
        assert!(resolve(&prs, &hands, &prs.list()[0].key(), "mac", 1_000).unwrap().1);
        let (to, text) = hands.told.lock().unwrap()[0].clone();
        assert_eq!(to, "t20");
        assert!(text.contains("It isn't your PR") && text.contains("HEAD:feat/answers"), "{text}");
        // Asked a second time (it pushed, and it is behind still): it isn't its own by then either.
        let p = prs.list().remove(0);
        prs.put(Pr { head_sha: "a2".into(), ..p }, "update");
        let hands = Fake { alive: vec!["t20".into()], ..Default::default() };
        tick(&prs, &hands, 2_000);
        assert!(hands.told.lock().unwrap()[0].1.contains("HEAD:feat/answers"));
        assert_eq!(prs.list()[0].fix.as_ref().unwrap().to_name, "other");

        // None free in the repo: one started there, told to check the branch out first.
        let prs = store("start");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        let hands = Fake { can_start: true, ..Default::default() };
        assert!(resolve(&prs, &hands, &prs.list()[0].key(), "mac", 1_000).unwrap().1);
        let started = hands.started.lock().unwrap().clone();
        assert_eq!((started.len(), started[0].0.as_str(), started[0].1.as_str()), (1, "sooner-chatbot-answers", "eyzhub/eyzflow"));
        assert!(started[0].2.contains(", branch feat/answers) conflicts with dev") && started[0].2.contains("HEAD:feat/answers"), "{}", started[0].2);
        assert_eq!(prs.get("eyzhub/eyzflow#841").unwrap().fix.unwrap().to, "t77");

        // Nobody at all, and none can be started: theirs at once, with why.
        let prs = store("nobody");
        prs.put(pr("conflicting", "dirty", "a1"), "found");
        assert!(resolve(&prs, &Fake::default(), &prs.list()[0].key(), "mac", 1_000).is_err());
        let p = prs.get("eyzhub/eyzflow#841").unwrap();
        assert!(p.fix.as_ref().unwrap().back.as_deref().is_some_and(|b| b.starts_with("nobody could be asked to fix it")) && p.ready_for_user());
    }

    /// Nobody there to be told: each PR pressed for has a session started,
    /// which takes as long as `meanwhile` does (the first time).
    struct Slow {
        prs: Prs,
        started: Mutex<Vec<String>>,
        meanwhile: Box<dyn Fn(&Slow) + Send + Sync>,
        works: bool,
        /// The PR's own session is there: that is asked, and takes as long.
        own: bool,
        /// A look takes the time it takes. (Else none: a test says when it is, to the millisecond.)
        clock: bool,
    }

    impl Slow {
        fn takes(&self, task: &str) -> Result<usize> {
            let n = {
                let mut started = self.started.lock().unwrap();
                started.push(task.split(" (").next().unwrap_or_default().trim_start_matches("Your ").into());
                started.len()
            };
            if n == 1 {
                (self.meanwhile)(self);
            }
            if !self.works {
                bail!("the folder is gone");
            }
            Ok(n)
        }
    }

    impl Hands for Slow {
        fn took(&self, since: std::time::Instant) -> u64 {
            if self.clock { since.elapsed().as_millis() as u64 } else { 0 }
        }
        fn tell_again(&self, a: &str, t: &str) -> Result<Option<u64>> {
            self.tell(a, t)
        }
        fn alive(&self, a: &str) -> bool {
            a.starts_with("new-") || self.own && a == "gone"
        }
        fn idle(&self, _: &str, _: &str, _: Option<&str>) -> Option<(String, String)> {
            None
        }
        fn start(&self, _: &str, _: &str, task: &str) -> Result<(String, String)> {
            Ok((format!("new-{}", self.takes(task)?), "shop fix".into()))
        }
        fn tell(&self, _: &str, task: &str) -> Result<Option<u64>> {
            self.takes(task).map(|_| None)
        }
        fn waits(&self, _: u64) -> bool {
            false
        }
        fn withdraw(&self, _: u64) -> bool {
            true
        }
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
        Slow { prs, started: Mutex::default(), meanwhile: Box::new(meanwhile), works, own: false, clock: false }
    }

    /// Read in the code: the PR's own session gone and none free in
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

        // The same while a look asks its own session.
        let s = Slow { own: true, ..slow("slow-look", true, meanwhile) };
        s.prs.put(shop_pr(13, "b1"), "found");
        tick(&s.prs, &s, 1_000);
        tick(&s.prs, &s, 24_000);
        assert_eq!(*found.lock().unwrap(), [as_asked(Some(false))]);
        assert_eq!(*s.started.lock().unwrap(), ["PR #12", "PR #13", "PR #12"], "each once, and #12 again for what was pushed meanwhile");
        assert_eq!([SHOP, "acme/shop#13"].map(|k| s.prs.get(k).unwrap().fix.unwrap().to), ["gone", "gone"]);
    }

    /// Asking about one takes minutes: the next in the look is claimed at its
    /// own time, or its wait after a restart would be over too early.
    #[test]
    fn a_claim_has_its_own_time_not_the_looks() {
        let s = Slow { own: true, clock: true, ..slow("own-time", true, |_| std::thread::sleep(Duration::from_millis(120))) };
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
    /// over; then its own session is asked after all, and is that gone the PR
    /// is the user's, on every PR it was begun for.
    #[test]
    fn what_an_earlier_run_was_asking_is_asked_again() {
        let earlier = |sha: &str| Some(Fix { asking: Some(1), ..Fix::claim(&shop_pr(12, sha), "conflicts", 1, 1_000) });
        let over = 1_000 + fixes::START_MS;
        for (own, p) in [(true, shop_pr(12, "a1")), (true, Pr { waiting: false, ..shop_pr(12, "a1") }), (false, shop_pr(12, "a1")), (false, Pr { waiting: false, ..shop_pr(12, "a1") }), (false, Pr { session: String::new(), ..shop_pr(12, "a1") })] {
            let s = Slow { own, ..slow("earlier-run", true, |_| {}) };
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
            assert_eq!(s.started.lock().unwrap().len(), own as usize);
            // (Not there: looked for a while, if the tower knows one of its own.)
            let known = !s.prs.get(SHOP).unwrap().session.is_empty();
            assert_eq!(fixes::with_user(&s.prs.get(SHOP).unwrap()), !own && !known);
            tick(&s.prs, &s, over + GRACE_MS);
            let p = s.prs.get(SHOP).unwrap();
            let why = if known { NOBODY } else { "the tower knows no session of its own, and nobody else was asked" };
            assert_eq!((p.fix.as_ref().unwrap().to.as_str(), back(&p), fixes::with_user(&p)), if own { ("gone", None, false) } else { ("", Some(why), true) });
            assert_eq!(resolve(&s.prs, &s, SHOP, "mac", over + 200_000).unwrap().1, !own, "their press then opens one");
            assert_eq!(s.started.lock().unwrap().len(), 1);
        }
        // Its session is there and can't be told: the user's too, also when it never handed the PR to them.
        for handed in [true, false] {
            let s = Slow { own: true, ..slow("earlier-untold", false, |_| {}) };
            s.prs.put(Pr { waiting: handed, ..shop_pr(12, "a1") }, "update");
            s.prs.set_fix(SHOP, earlier("a1"));
            for after in [0, 10_000, GRACE_MS] {
                tick(&s.prs, &s, over + after);
            }
            let p = s.prs.get(SHOP).unwrap();
            assert_eq!((back(&p), p.waiting, fixes::with_user(&p)), (Some("nobody could be asked to fix it (the folder is gone)"), true, true), "{handed}");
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
        fn took(&self, since: std::time::Instant) -> u64 {
            self.hands.took(since)
        }
        fn alive(&self, a: &str) -> bool {
            self.hands.alive(a)
        }
        fn ended(&self, a: &str) -> bool {
            self.hands.ended(a)
        }
        fn idle(&self, s: &str, r: &str, but: Option<&str>) -> Option<(String, String)> {
            self.hands.idle(s, r, but)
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
        fn going_in(&self, id: u64) -> bool {
            self.hands.going_in(id)
        }
        fn left_over(&self, id: u64) -> bool {
            self.hands.left_over(id)
        }
        fn another_there(&self, id: u64) -> bool {
            self.hands.another_there(id)
        }
        fn withdraw(&self, id: u64) -> bool {
            self.hands.withdraw(id)
        }
        fn cards(&self, a: &str) -> Vec<String> {
            self.hands.cards(a)
        }
        fn set_aside(&self, c: &str) -> bool {
            self.hands.set_aside(c)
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
        let cases: [Setup; 4] = [
            // (A file that can't be read is off: `config::repairs_checks`.)
            ("the switch is off", |s| *s.on.lock().unwrap() = false, 0),
            ("its session is gone", |s| s.hands.alive = vec![], 0),
            ("and one could be started", |s| (s.hands.alive, s.hands.can_start) = (vec![], true), 0),
            ("and others are there", |s| (s.hands.alive, s.hands.idle) = (vec!["t9".into()], Some(("t9".into(), "other".into()))), 0),
        ];
        for (n, (name, set, told)) in cases.into_iter().enumerate() {
            let mut s = Shop::new(&format!("checks-nobody-{n}"), true);
            s.at("a1", "passing", 0);
            set(&mut s);
            // (Its session may be on its way to another terminal: three minutes.)
            for min in [1, 3, 4, 60, 600] {
                let p = s.at("a1", "failing", min);
                assert!(p.ready_for_user() == (n == 0 || min >= 4) && fixes::for_press(&p) == Some(CHECKS), "{name}, {min} min");
            }
            assert_eq!((s.told(), s.hands.started.lock().unwrap().len()), (told, 0), "{name}");
            // The same once its first repair didn't do it.
            let mut s = Shop::new(&format!("checks-nobody-again-{n}"), true);
            assert!(!s.at("a1", "failing", 0).ready_for_user());
            set(&mut s);
            for min in [10, 12, 13, 60, 600] {
                let p = s.at("a2", "failing", min);
                assert!(p.ready_for_user() == (n == 0 || min >= 13) && fixes::for_press(&p) == Some(CHECKS), "{name}, again, {min} min");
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
        assert_eq!((fix.unasked(), s.told(), s.hands.started.lock().unwrap().len()), (true, 0, 0));
        // The user's press opens a session; its second try is asked of that one.
        let mut s = Shop::new("checks-nobody-press", true);
        (s.hands.alive, s.hands.can_start) = (vec!["t77".into()], true);
        let p = s.at("a1", "failing", 0);
        assert_eq!(fixes::line(&p).as_deref(), Some("Its session isn't there right now: it is looked for again, to repair its failed check CI / test."));
        let p = s.at("a1", "failing", 3);
        assert_eq!(fixes::line(&p).as_deref(), Some("Not repaired: its session can't be reached, and nobody else was asked. Yours to look at."));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().1);
        assert!(s.hands.started.lock().unwrap()[0].2.contains("It isn't your PR"));
        s.at("a2", "failing", 9);
        assert_eq!(s.hands.told.lock().unwrap().iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["t77"]);
    }

    /// Its session ended before it read the notice: that is taken back, and the card is there soon.
    #[test]
    fn r24_a_notice_its_session_never_reads_ends_too() {
        let mut s = Shop::new("checks-unread-gone", true);
        s.hands.busy = vec!["t5".into()];
        let id = s.at("a1", "failing", 0).fix.unwrap().queued.unwrap();
        // It is at work, or Herdr doesn't answer for a moment: the notice waits.
        s.hands.alive = vec![];
        assert!(!s.at("a1", "failing", 50).ready_for_user() && s.hands.withdrawn.lock().unwrap().is_empty());
        s.hands.left_over.lock().unwrap().push(id);
        assert!(!s.at("a1", "failing", 51).ready_for_user() && *s.hands.withdrawn.lock().unwrap() == [id]);
        // (They run again meanwhile: how that ends is waited for.)
        assert!(!s.at("a1", "pending", 53).ready_for_user());
        let p = s.at("a1", "failing", 54);
        assert_eq!((p.ready_for_user(), back(&p)), (true, Some(NOBODY)));
        // There again, it isn't asked again: that is the user's to say.
        s.hands.alive = vec!["t5".into()];
        assert!(s.at("a1", "failing", 55).ready_for_user() && s.told() == 1);
        assert!(resolve(&s.prs, &s, SHOP, "mac", 56 * 60_000).unwrap().1 && s.told() == 2);
        // Its session gone, GitHub no longer says what its checks did: that isn't waited for without end.
        let mut s = Shop::new("checks-unread-silent", true);
        s.hands.busy = vec!["t5".into()];
        s.hands.left_over.lock().unwrap().push(s.at("a1", "failing", 0).fix.unwrap().queued.unwrap());
        s.hands.alive = vec![];
        s.at("a1", "failing", 1);
        *s.shows.lock().unwrap() = None;
        assert!((2..9).any(|min| back(&s.at("a2", "failing", min)) == Some(NOBODY)));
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

    /// Its session ended and another one is at its address: that is told as any other one that has to
    /// leave its own branch alone, and the button says so. What it said before is another text.
    #[test]
    fn a_repairs_button_says_what_a_stranger_at_the_address_hears() {
        let said = |p: &Pr| crate::decisions::PrRef::of(p).repair.unwrap();
        for free in [true, false] {
            let prs = store(&format!("says-to-a-stranger-{free}"));
            let its = Pr { session: "t5".into(), ..shop_pr(12, "a1") };
            let p = Pr { strangers: vec!["t5".into()], ..its.clone() };
            prs.put(p.clone(), "found");
            let hands = Fake { alive: vec!["t5".into()], idle: free.then(|| ("t5".into(), "shop-two".into())), can_start: true, ..Default::default() };
            let (before, now) = (said(&its), said(&p));
            assert!(before.text != now.text && now.text.contains("It isn't your PR") && now.note.is_empty(), "{now:?}");
            let no = super::resolve(&prs, &hands, SHOP, Some(&before.text), "mac", 1_000).unwrap_err();
            assert!(no.is::<fixes::Other>() && prs.get(SHOP).unwrap().fix.is_none(), "{no:#}");
            assert!(super::resolve(&prs, &hands, SHOP, Some(&now.text), "mac", 2_000).unwrap().1);
            let told: Vec<(String, String)> = hands.told.lock().unwrap().clone();
            let started: Vec<String> = hands.started.lock().unwrap().iter().map(|(_, _, t)| t.clone()).collect();
            assert_eq!((told, started), if free { (vec![("t5".into(), now.text)], vec![]) } else { (vec![], vec![now.text]) });
        }
    }

    /// Only what the card showed goes in, also when the PR gets a new commit while the log is read: then
    /// nobody is asked, and the button is there again with what it sends now.
    #[test]
    fn a_repair_worded_anew_while_its_log_is_read_isnt_sent() {
        for says in [true, false] {
            let s = Shop::new(&format!("moves-while-read-{says}"), false);
            s.at("a1", "failing", 0);
            let entry = crate::decisions::PrRef::of(&s.at("a1", "failing", 5)).repair.unwrap();
            *s.meanwhile.lock().unwrap() = Some(Box::new(|prs: &Prs| {
                prs.put(Pr { fix: None, ..cart("b2", "failing") }, "update");
                let of = prs.get(SHOP).unwrap().checks.which.clone();
                let runs = Some(vec![run("CI / print the menu", Came::Failed, "Print")]);
                assert!(prs.swap(SHOP, |_| true, |p| p.failed = Some(failed::Failed { sha: "b2".into(), of: of.clone(), total: 1, runs: runs.clone(), ..Default::default() })));
            }));
            let press = |shown: Option<&str>| super::resolve(&s.prs, &s, SHOP, shown, "mac", 60_000).map(|(_, asked)| asked);
            let told = || s.hands.told.lock().unwrap().iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
            if !says {
                assert!(press(None).unwrap() && told()[0].contains("CI / print the menu"));
                continue;
            }
            let no = press(Some(&entry.text)).unwrap_err();
            assert!(no.downcast_ref::<fixes::Other>().is_some(), "{no:#}");
            let p = s.prs.get(SHOP).unwrap();
            assert!(told().is_empty() && p.fix.is_none(), "{:?} {:?}", told(), p.fix);
            let now = crate::decisions::PrRef::of(&p).repair.unwrap();
            assert!(now.text != entry.text && press(Some(&now.text)).unwrap() && told().len() == 1);
        }
    }

    /// Nor is a notice its session hasn't read taken back for a press that isn't carried out.
    #[test]
    fn a_press_that_isnt_carried_out_takes_no_notice_back() {
        let s = Shop::new("not-carried-out", false);
        s.at("a1", "failing", 0);
        let busy = Fix { queued: Some(7), back: Some(fixes::BUSY.into()), ..Fix::claim(&s.at("a1", "failing", 5), CHECKS, 1, 0) };
        let busy = Fix { asking: None, to: "t5".into(), ..busy };
        assert!(busy.busy() && s.prs.swap_fix(SHOP, &s.prs.get(SHOP).unwrap().fix, Some(busy.clone())));
        assert!(super::resolve(&s.prs, &s, SHOP, Some("another text"), "mac", 60_000).is_err());
        assert!(s.prs.get(SHOP).unwrap().fix == Some(busy) && s.hands.withdrawn.lock().unwrap().is_empty());
    }

    /// At a press: its own session, else one that is free, else a new one; never whoever happens to be there.
    #[test]
    fn r24_a_press_goes_to_its_session_a_free_one_or_a_new_one() {
        let named = |a: &str| Some((a.to_string(), "other".to_string()));
        for (name, alive, idle, to) in [("own", vec!["t5", "t9"], named("t9"), "t5"), ("free", vec!["t8", "t9"], named("t9"), "t9"), ("new", vec!["t8"], None, "t77")] {
            let mut s = Shop::new(&format!("checks-press-{name}"), false);
            (s.hands.alive, s.hands.idle, s.hands.can_start) = (alive.into_iter().map(String::from).collect(), idle, true);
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

    /// Acme's PR #12, handed to the user, as GitHub shows it at `sha`: in conflict, or merging cleanly.
    fn menu(sha: &str, clean: bool) -> Pr {
        let p = Pr { session: "t5".into(), ..shop_pr(12, sha) };
        if clean { Pr { mergeable: "mergeable".into(), merge_state: "clean".into(), ..p } } else { p }
    }

    impl Shop {
        /// GitHub shows it in conflict at `sha`, and the tower looks at `min` minutes.
        fn conflicts(&self, sha: &str, min: u64) -> Pr {
            self.prs.put(menu(sha, false), "update");
            tick(&self.prs, self, min * 60_000);
            self.prs.get(SHOP).unwrap()
        }
    }

    /// A conflict too: by itself the tower asks only its own session. Is that
    /// gone, nobody else is asked and nothing is started: the card comes once
    /// it has been looked for for three minutes. (One opened once the disk had room, and none until then: no
    /// card for as long as that took.)
    #[test]
    fn r25_a_conflict_nobody_is_asked_about_comes_to_the_user() {
        type Setup = (&'static str, fn(&mut Shop));
        let cases: [Setup; 4] = [
            ("its session is gone", |s| s.hands.alive = vec![]),
            ("Herdr doesn't answer", |s| (s.hands.alive, s.hands.silent) = (vec![], true)),
            ("and one could be started", |s| (s.hands.alive, s.hands.can_start) = (vec![], true)),
            ("and others are there", |s| (s.hands.alive, s.hands.idle) = (vec!["t9".into()], Some(("t9".into(), "other".into())))),
        ];
        let mut wrong = vec![];
        for (n, (name, set)) in cases.into_iter().enumerate() {
            let mut s = Shop::new(&format!("conflict-nobody-{n}"), false);
            set(&mut s);
            for min in [0, 2, 3, 60, 600] {
                let p = s.conflicts("a1", min);
                if p.ready_for_user() != (min >= 3) {
                    wrong.push(format!("{name}: {} after {min} min", if min >= 3 { "hidden" } else { "given up" }));
                }
                let says = if min >= 3 { "Not fixed: its session can't be reached, and nobody else was asked. Yours to look at." } else { "Its session isn't there right now: it is looked for again, to resolve its conflicts with dev." };
                if fixes::line(&p).as_deref() != Some(says) {
                    wrong.push(format!("{name}, {min} min: {:?}", fixes::line(&p)));
                }
            }
            if (s.told(), s.hands.started.lock().unwrap().len()) != (0, 0) {
                wrong.push(format!("{name}: asked {:?}, started {}", s.hands.told.lock().unwrap().iter().map(|t| &t.0).collect::<Vec<_>>(), s.hands.started.lock().unwrap().len()));
            }
            // The same once its session's first try didn't do it.
            let mut s = Shop::new(&format!("conflict-nobody-again-{n}"), false);
            assert!(!s.conflicts("a1", 0).ready_for_user() && s.told() == 1);
            set(&mut s);
            if s.conflicts("a2", 10).ready_for_user() || !s.conflicts("a2", 13).ready_for_user() || (s.told(), s.hands.started.lock().unwrap().len()) != (1, 0) {
                wrong.push(format!("{name}, on its second try"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// One the tower knows no session of has nobody to fix it either.
    #[test]
    fn r25_a_conflict_without_a_session_comes_to_the_user() {
        let s = Shop::new("conflict-no-session", false);
        s.prs.put(Pr { session: String::new(), name: String::new(), ..menu("a1", false) }, "found");
        tick(&s.prs, &s, 60_000);
        let p = s.prs.get(SHOP).unwrap();
        assert!(p.session.is_empty() && p.ready_for_user() && s.told() == 0, "{:?}", p.fix);
        assert_eq!(fixes::line(&p).as_deref(), Some("Not fixed: the tower knows no session of its own, and nobody else was asked. Yours to look at."));
    }

    #[test]
    fn r25_a_session_herdr_doesnt_answer_for_hasnt_ended() {
        use crate::hc::Lookup;
        let found = |state: &str| Lookup::Found(serde_json::json!({ "address": "t5", "state": state }));
        assert_eq!([found("live"), found("finished"), Lookup::Gone, Lookup::Unreachable("too slow".into())].map(|l| over(&l)), [false, true, true, false]);
    }

    /// Its session ended before it read the notice: taken back at once, and
    /// that session looked for again, as it may go on in another terminal.
    #[test]
    fn r25_a_notice_about_a_conflict_its_session_never_reads_ends_too() {
        let unread = |name: &str| {
            let mut s = Shop::new(name, false);
            s.hands.busy = vec!["t5".into()];
            let id = s.conflicts("a1", 0).fix.unwrap().queued.unwrap();
            (s.hands.alive, s.hands.silent) = (vec![], true);
            assert!(!s.conflicts("a1", 30).ready_for_user(), "Herdr doesn't answer for a moment: it waits");
            (s.hands.silent, s.hands.busy) = (false, vec![]);
            s.hands.left_over.lock().unwrap().push(id);
            // Pushed to meanwhile or not.
            let p = s.conflicts("a2", 31);
            assert_eq!((p.ready_for_user(), p.fix.unwrap().queued, s.hands.withdrawn.lock().unwrap().clone()), (false, None, vec![id]));
            s
        };
        let s = unread("conflict-unread-gone");
        assert!(!s.conflicts("a2", 33).ready_for_user());
        assert_eq!(back(&s.conflicts("a2", 34)), Some(NOBODY));
        assert!(s.conflicts("a2", 600).ready_for_user() && s.told() == 1);
        // It merges cleanly after all: nothing is left of it.
        s.prs.put(menu("a3", true), "update");
        tick(&s.prs, &s, 601 * 60_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none());
        // It goes on in another terminal: asked there, as the same try.
        let mut s = unread("conflict-unread-moved");
        s.hands.alive = vec!["t12".into()];
        s.prs.carry_over("t5", "t12", "menu 2", Some("menu"));
        tick(&s.prs, &s, 33 * 60_000);
        let f = s.prs.get(SHOP).unwrap().fix.unwrap();
        assert_eq!((f.to.as_str(), f.tries, f.back, f.gone_ms, s.told()), ("t12", 1, None, None, 2));
    }

    /// Herdr doesn't answer: that says nothing of its session, which is asked as soon as it does.
    #[test]
    fn r26_a_session_herdr_is_silent_about_is_asked_a_little_later() {
        let mut s = Shop::new("silent-then-there", false);
        (s.hands.alive, s.hands.silent) = (vec![], true);
        assert!(!s.conflicts("a1", 0).ready_for_user() && !s.conflicts("a1", 1).ready_for_user() && s.told() == 0);
        (s.hands.alive, s.hands.silent) = (vec!["t5".into()], false);
        let f = s.conflicts("a1", 2).fix.unwrap();
        assert_eq!((f.to.as_str(), f.back, s.told()), ("t5", None, 1));
        // Looked for to repair a check, and then there is a conflict: that is asked first.
        let mut s = Shop::new("silent-then-conflict", true);
        (s.hands.alive, s.hands.silent) = (vec![], true);
        assert!(s.at("a1", "failing", 0).fix.unwrap().unasked());
        s.hands.alive = vec!["t5".into()];
        s.prs.put(Pr { mergeable: "conflicting".into(), merge_state: "dirty".into(), ..cart("a1", "failing") }, "update");
        for min in [1, 2] {
            tick(&s.prs, &s, min * 60_000);
        }
        assert_eq!((s.prs.get(SHOP).unwrap().fix.unwrap().what.as_str(), s.told()), ("conflicts", 1));
        // Not handed to the user yet, but they pressed for it: that ends too.
        let mut s = Shop::new("silent-not-handed", false);
        s.hands.alive = vec![];
        s.conflicts("a1", 0);
        s.prs.swap(SHOP, |_| true, |p| p.waiting = false);
        tick(&s.prs, &s, 4 * 60_000);
        assert_eq!(back(&s.prs.get(SHOP).unwrap()), Some(NOBODY));
    }

    impl Shop {
        /// Its session is too busy to read the notice about its conflict, for `min` minutes.
        fn busy(name: &str, min: u64) -> (Shop, u64) {
            let mut s = Shop::new(name, false);
            s.hands.busy = vec!["t5".into()];
            let id = s.conflicts("a1", 0).fix.unwrap().queued.unwrap();
            assert!(!s.conflicts("a1", 59).ready_for_user());
            s.conflicts("a1", min);
            (s, id)
        }

        fn reads(&self, id: u64) {
            self.hands.queue.lock().unwrap().retain(|i| *i != id);
        }
    }

    /// An hour unread: the card comes and says so, and the notice waits on. Whichever is first has it.
    #[test]
    fn r26_a_notice_nobody_reads_for_an_hour_is_the_users_too() {
        let (s, id) = Shop::busy("busy-read", 60);
        let p = s.prs.get(SHOP).unwrap();
        assert!(p.ready_for_user() && fixes::for_press(&p) == Some("conflicts") && !p.fix.as_ref().unwrap().taken(), "on its card, with its button");
        assert_eq!(fixes::line(&p).as_deref(), Some("Not fixed: its session is busy and hasn't read it yet. Yours to look at."));
        assert!(s.hands.waits(id) && s.hands.withdrawn.lock().unwrap().is_empty());
        // Pushed to, by whomever, and GitHub works it out: it stays there.
        s.prs.put(Pr { mergeable: "unknown".into(), merge_state: "unknown".into(), ..menu("a2", false) }, "update");
        tick(&s.prs, &s, 70 * 60_000);
        assert!(s.prs.get(SHOP).unwrap().ready_for_user() && s.conflicts("a2", 71).ready_for_user() && s.told() == 1);
        // Its session takes it up: the card goes by itself, and it has an hour for it from then on.
        s.reads(id);
        let p = s.conflicts("a2", 90);
        assert!(!p.ready_for_user() && p.fix.as_ref().unwrap().taken() && s.told() == 1, "{:?}", p.fix);
        assert_eq!(fixes::line(&p).as_deref(), Some("Being fixed by shop: resolving its conflicts with dev."));
        assert!(!s.conflicts("a2", 149).ready_for_user());
        assert_eq!(back(&s.conflicts("a2", 150)), Some("its session didn't push a fix within 60 minutes"));
        // It merges cleanly without it: the notice is no longer true.
        let (s, id) = Shop::busy("busy-clean", 60);
        s.prs.put(menu("a2", true), "update");
        tick(&s.prs, &s, 61 * 60_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none() && *s.hands.withdrawn.lock().unwrap() == [id]);
        // A chain merges it by then: how long its session takes is the chain's to say.
        let (mut s, _) = Shop::busy("busy-chain", 59);
        s.hands.chain = vec![SHOP.into()];
        assert!(back(&s.conflicts("a1", 60)).is_none() && back(&s.conflicts("a1", 600)).is_none());
        // Its session ends: the card stays, and says that.
        let (mut s, id) = Shop::busy("busy-ends", 60);
        s.hands.alive = vec![];
        s.hands.left_over.lock().unwrap().push(id);
        let p = s.conflicts("a1", 61);
        assert_eq!((p.ready_for_user(), back(&p), s.hands.withdrawn.lock().unwrap().clone()), (true, Some(NOBODY), vec![id]));
        // It says itself that it can't, without having read it: those words count.
        let (s, id) = Shop::busy("busy-cant", 60);
        cant_fix(&s.prs, SHOP, "the column is gone", "t5").unwrap();
        s.reads(id);
        assert_eq!(back(&s.conflicts("a1", 61)), Some("its session can't resolve it: the column is gone"));
        // A failed check the same.
        let mut s = Shop::new("busy-checks", true);
        s.hands.busy = vec!["t5".into()];
        let id = s.at("a1", "failing", 0).fix.unwrap().queued.unwrap();
        assert!(!s.at("a1", "failing", 59).ready_for_user());
        assert_eq!(fixes::line(&s.at("a1", "failing", 60)).as_deref(), Some("Not repaired: its session is busy and hasn't read it yet. Yours to look at."));
        s.reads(id);
        assert!(!s.at("a1", "failing", 61).ready_for_user() && s.told() == 1);
    }

    /// Typed in, and its session's screen swallowed it, however often: nobody read it. The card says
    /// that after its hour, not that nothing was pushed, and the session is asked once.
    #[test]
    fn r27_a_notice_that_is_typed_in_hasnt_been_read_yet() {
        let typed = |s: &Shop, ids: &[u64]| *s.hands.typing.lock().unwrap() = ids.to_vec();
        let (s, id) = Shop::busy("typing-lost", 10);
        for min in [11, 13, 15] {
            typed(&s, &[id]);
            assert!(!s.conflicts("a1", min).ready_for_user());
            typed(&s, &[]);
            assert!(!s.conflicts("a1", min + 1).ready_for_user());
        }
        // (Parked by then, and its session is there.)
        assert!(!s.conflicts("a1", 59).ready_for_user());
        let p = s.conflicts("a1", 60);
        assert_eq!((back(&p), p.fix.as_ref().unwrap().queued, s.told()), (Some(BUSY), Some(id), 1));
        // Typed in once more just then: the card stays as it is until that is known.
        typed(&s, &[id]);
        assert_eq!(back(&s.conflicts("a1", 61)), Some(BUSY));
        // It arrived: it is on it from then on.
        typed(&s, &[]);
        s.reads(id);
        assert!(!s.conflicts("a1", 62).ready_for_user() && !s.conflicts("a1", 121).ready_for_user());
        assert_eq!(back(&s.conflicts("a1", 122)), Some("its session didn't push a fix within 60 minutes"));
        // Nothing left to fix while it is typed in: it can't be taken back then, but is once it came back.
        let (s, id) = Shop::busy("typing-clean", 10);
        typed(&s, &[id]);
        s.prs.put(menu("a2", true), "update");
        tick(&s.prs, &s, 11 * 60_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_some() && s.hands.withdrawn.lock().unwrap().is_empty());
        typed(&s, &[]);
        tick(&s.prs, &s, 12 * 60_000);
        assert!(s.prs.get(SHOP).unwrap().fix.is_none() && *s.hands.withdrawn.lock().unwrap() == [id]);
        // Pressed while it is typed in: nobody else is asked yet, and the card goes. Did it arrive,
        // its session has it; did it come back, so does the card, and the next press asks another.
        for arrives in [true, false] {
            let (mut s, id) = Shop::busy(&format!("typing-press-{arrives}"), 60);
            (s.hands.idle, s.hands.alive) = (Some(("t9".into(), "other".into())), vec!["t5".into(), "t9".into()]);
            typed(&s, &[id]);
            for _ in 0..2 {
                let (p, asked) = resolve(&s.prs, &s, SHOP, "mac", 61 * 60_000).unwrap();
                assert!(!asked && !p.ready_for_user() && s.told() == 1);
            }
            assert!(!s.conflicts("a1", 61).ready_for_user());
            typed(&s, &[]);
            if arrives {
                s.reads(id);
                assert!(!s.conflicts("a1", 62).ready_for_user() && !s.conflicts("a1", 121).ready_for_user());
                continue;
            }
            assert_eq!(back(&s.conflicts("a1", 62)), Some(BUSY));
            let (p, asked) = resolve(&s.prs, &s, SHOP, "mac", 63 * 60_000).unwrap();
            assert_eq!((asked, p.fix.unwrap().to.as_str(), s.hands.withdrawn.lock().unwrap().clone()), (true, "t9", vec![id]));
        }
    }

    /// A queue as its file has it: these messages for t5, each with what its state adds.
    fn queue_with(tag: &str, items: &[(u64, serde_json::Value)]) -> Real {
        let dir = std::env::temp_dir().join(format!("tower-fixes-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let items: Vec<serde_json::Value> = items
            .iter()
            .map(|(id, more)| {
                let mut v = serde_json::json!({ "id": id, "session": "t5", "name": "shop", "text": format!("fix it {id}"), "at_ms": 1 });
                v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
                v
            })
            .collect();
        std::fs::write(dir.join("queue.json"), serde_json::json!({ "next_id": 900, "items": items }).to_string()).unwrap();
        let shared = crate::daemon::state::Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        Real { sendq: SendQueue::at(dir.join("queue.json")), gh: "/nonexistent/gh".into(), decisions: crate::daemon::decisions::Decisions::new(shared) }
    }

    fn parked(why: &str) -> serde_json::Value {
        serde_json::json!({ "parked": why, "parked_ms": 5 })
    }

    /// The same by a real queue: a live session swallows its notice three times, with a look in each
    /// typing, and it is parked. One note, and after its hour the card says why.
    #[test]
    fn r27_a_notice_a_live_session_never_takes() {
        let wait = || serde_json::json!({});
        let typed = || serde_json::json!({ "sending_ms": crate::history::now_ms() });
        let at = |s: &mut Shop, id: u64, min: u64, state: serde_json::Value| {
            *s.hands.real.lock().unwrap() = Some(queue_with("never-taken", &[(id, state)]));
            s.conflicts("a1", min)
        };
        let swallowed = |name: &str| {
            let (mut s, id) = Shop::busy(name, 1);
            for min in [2, 4, 6] {
                assert!(!at(&mut s, id, min, typed()).ready_for_user() && !at(&mut s, id, min + 1, wait()).ready_for_user());
            }
            assert!(!at(&mut s, id, 8, parked("not-taken")).ready_for_user());
            assert_eq!((s.prs.get(SHOP).unwrap().fix.unwrap().queued, s.told()), (Some(id), 1), "asked once, and it hasn't read it");
            (s, id)
        };
        let (mut s, id) = swallowed("swallowed");
        assert!(!at(&mut s, id, 59, parked("not-taken")).ready_for_user());
        assert_eq!((back(&at(&mut s, id, 60, parked("not-taken"))), s.told()), (Some(BUSY), 1));
        // It ends later on, and the queue doesn't park it anew: that is said then.
        s.hands.alive = vec![];
        assert_eq!(back(&s.conflicts("a1", 61)), Some(NOBODY));
        assert!(!s.hands.waits(id), "taken back");
        // It ends before its hour is over: looked for again, and the user's after a few minutes.
        let (mut s, _) = swallowed("swallowed-ends");
        s.hands.alive = vec![];
        assert!(!s.conflicts("a1", 20).ready_for_user());
        assert_eq!((back(&s.conflicts("a1", 23)), s.told()), (Some(NOBODY), 1));
        // A crash left it as if it were typed in: the card comes all the same.
        let (mut s, id) = Shop::busy("claim-left", 1);
        assert_eq!(back(&at(&mut s, id, 60, serde_json::json!({ "sending_ms": 5 }))), Some(BUSY));
    }

    /// Its session ended before it read the notice, and another one is at that address by now: that
    /// one is never asked, by itself or at a press. A few minutes later it is the user's; is it its
    /// session's again elsewhere, or the one that is there now has it by its own `gh pr create`, that is asked.
    #[test]
    fn a_notice_isnt_asked_again_where_another_session_is() {
        let gone = |name: &str| {
            let (s, id) = Shop::busy(name, 1);
            *s.hands.real.lock().unwrap() = Some(queue_with(name, &[(id, parked("replaced"))]));
            assert!(!s.conflicts("a1", 2).ready_for_user());
            *s.hands.real.lock().unwrap() = None;
            assert_eq!((s.told(), s.hands.alive.clone()), (1, vec!["t5".to_string()]), "somebody is there");
            s
        };
        let s = gone("another-there");
        for min in [3, 4] {
            assert!(!s.conflicts("a1", min).ready_for_user());
        }
        assert_eq!((back(&s.conflicts("a1", 5)), s.told()), (Some(NOBODY), 1));
        // Pressed, it goes to one that is free, not to that address.
        let mut s = s;
        (s.hands.alive, s.hands.idle) = (vec!["t5".into(), "t9".into()], Some(("t9".into(), "other".into())));
        assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 6 * 60_000).unwrap().0.fix.unwrap().to, "t9");
        // Is just that one the free one, it takes the PR over as any other: it isn't told that it is its own.
        let mut s = gone("another-there-free");
        s.hands.idle = Some(("t5".into(), "shop-two".into()));
        assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 3 * 60_000).unwrap().0.fix.unwrap().to, "t5");
        let said = s.hands.told.lock().unwrap().last().unwrap().1.clone();
        assert!(said.starts_with("PR #") && said.contains("It isn't your PR"), "{said}");
        // Its own goes on in another terminal within these minutes: that one is asked.
        let mut s = gone("another-there-moved");
        s.hands.alive = vec!["t5".into(), "t7".into()];
        s.prs.carry_over("t5", "t7", "shop", None);
        tick(&s.prs, &s, 3 * 60_000);
        let p = s.prs.get(SHOP).unwrap();
        let f = p.fix.unwrap();
        assert_eq!((f.to.as_str(), s.told()), ("t7", 2));
        assert!(!p.base.is_empty() && f.base == p.base, "the branch its request names");
        // The one that is there now has it itself: a command says so, its transcript has the `gh pr create`
        // (looked at once as the tower starts), or its turn ends on it.
        let two = || crate::prs::Claimant { address: "t5".into(), name: "shop-two".into(), space: Some("menu".into()), created: Some(vec![("acme/shop".into(), 12)]), ..Default::default() };
        let track = |s: &Shop, space: Option<&str>| s.prs.track("acme/shop", 12, "t5", "shop-two", space).unwrap().1;
        type Way<'a> = &'a dyn Fn(&Shop);
        let ways: [(&str, Way); 5] = [
            ("nobody", &|_| ()),
            ("said", &|s| assert_eq!((track(s, None), track(s, None)), ("moved", "already"))),
            ("said-space", &|s| assert_eq!(track(s, Some("menu")), "moved")),
            ("created", &|s| assert_eq!((s.prs.reown(&[two()]), s.prs.reown(&[two()])), (vec![SHOP.to_string()], vec![]))),
            ("turn", &|s| {
                s.prs.on_owner(Box::new(move |_, _, _| Some(two())));
                s.prs.mentioned(&[("acme/shop".into(), 12)], "t5", "shop-two", Some("menu"), true);
            }),
        ];
        for (way, has_it) in ways {
            let s = gone(&format!("another-there-its-{way}"));
            // (Taken back: the queue knows those words no more, and the same may go in.)
            s.hands.told.lock().unwrap().clear();
            has_it(&s);
            for min in 3..7 {
                s.conflicts("a1", min);
            }
            let (p, its) = (s.prs.get(SHOP).unwrap(), way != "nobody");
            assert_eq!((p.strangers.is_empty(), back(&p), s.told()), (its, (!its).then_some(NOBODY), usize::from(its)), "{way}");
            assert!(s.hands.told.lock().unwrap().iter().all(|(to, text)| to == "t5" && text.starts_with("Your PR")), "{way}");
        }
        // A later conflict of a PR that was never handed over: whoever is there, its own session is gone.
        let s = Shop::new("another-there-later", false);
        s.prs.put(Pr { waiting: false, strangers: vec!["t5".into()], ..menu("a1", false) }, "found");
        for (min, theirs) in [(1, false), (3, false), (4, true)] {
            tick(&s.prs, &s, min * 60_000);
            let p = s.prs.get(SHOP).unwrap();
            assert_eq!((p.waiting, back(&p), s.told()), (theirs, theirs.then_some(NOBODY), 0), "{min} min");
        }
        // It only ended, and is there again: asked again, as before.
        let (s, id) = Shop::busy("only-ended", 1);
        *s.hands.real.lock().unwrap() = Some(queue_with("only-ended", &[(id, parked("gone"))]));
        s.conflicts("a1", 2);
        *s.hands.real.lock().unwrap() = None;
        assert_eq!(s.conflicts("a1", 3).fix.unwrap().to, "t5");
    }

    /// What the queue says of a notice, by where that stands there.
    #[test]
    fn r27_what_the_queue_says_of_a_notice() {
        let claimed = |at: u64| serde_json::json!({ "sending_ms": at });
        let hands = queue_with("queue-says", &[(1, serde_json::json!({})), (2, claimed(crate::history::now_ms())), (3, parked("gone")), (4, parked("replaced")), (5, parked("not-taken")), (6, claimed(5))]);
        let of = |f: &dyn Fn(u64) -> bool| (1..=7).filter(|id| f(*id)).collect::<Vec<u64>>();
        // Typed in is unread as well, and not to be taken back; what was delivered (7) is neither.
        assert_eq!(of(&|id| hands.waits(id)), [1, 2, 3, 4, 5, 6]);
        // (6 a crash left that way: nobody types it.)
        assert_eq!(of(&|id| hands.going_in(id)), [2]);
        assert!(!hands.withdraw(2) && hands.waits(2));
        // Never taken by a session that is there: that one's still, until it ends.
        let items = hands.sendq.items();
        assert_eq!(of(&|id| left(&items, id, &|_| false)), [3, 4]);
        assert_eq!(of(&|id| left(&items, id, &|a| a == "t5")), [3, 4, 5]);
    }

    /// Its session waits for the user with a card of its own: that one says it, and there is no second.
    #[test]
    fn r26_one_card_for_a_session_that_waits_for_the_user_itself() {
        let own = |name: &str| {
            let (mut s, _) = Shop::busy(name, 59);
            s.hands.cards = Mutex::new(vec![("t9".into(), "d1".into()), ("t5".into(), "d2".into())]);
            let p = s.conflicts("a1", 60);
            assert_eq!((p.ready_for_user(), p.fix.as_ref().unwrap().beside.as_deref()), (false, Some("d2")));
            assert_eq!(fixes::beside_line(&p).as_deref(), Some("Its PR #12 has a conflict, too."));
            assert!(!s.conflicts("a1", 600).ready_for_user());
            s
        };
        let cards = |s: &Shop, ids: &[&str]| *s.hands.cards.lock().unwrap() = ids.iter().map(|i| ("t5".to_string(), i.to_string())).collect();
        // Dismissed or on hold: the conflict has its card then, whatever else its session asks.
        let s = own("beside-dismissed");
        cards(&s, &["d3"]);
        s.hands.aside.lock().unwrap().push("d2".into());
        let p = s.conflicts("a1", 601);
        assert_eq!((p.ready_for_user(), back(&p), p.fix.as_ref().unwrap().beside.as_ref()), (true, Some(BUSY), None));
        cards(&s, &["d4"]);
        assert!(s.conflicts("a1", 602).ready_for_user(), "it stays there");
        // Answered, and the session asks the next thing: that card says it.
        let s = own("beside-next");
        cards(&s, &["d3"]);
        let p = s.conflicts("a1", 601);
        assert_eq!((p.ready_for_user(), p.fix.unwrap().beside.as_deref()), (false, Some("d3")));
        // Answered: the session goes on, and its hour counts anew.
        let s = own("beside-answered");
        cards(&s, &[]);
        assert!(!s.conflicts("a1", 601).ready_for_user() && !s.conflicts("a1", 660).ready_for_user());
        assert_eq!(back(&s.conflicts("a1", 661)), Some(BUSY));
        // It reads it meanwhile: nothing is said of it any more.
        let s = own("beside-read");
        s.hands.queue.lock().unwrap().clear();
        assert_eq!(fixes::beside_line(&s.conflicts("a1", 601)), None);
    }

    /// Their press while the notice waits on: it is taken back, and one that is free has it, never the busy one.
    #[test]
    fn r26_a_press_takes_an_unread_notice_back_and_asks_somebody_else() {
        for (name, idle, to) in [("free", Some("t9"), "t9"), ("only-itself", Some("t5"), "t77"), ("none", None, "t77")] {
            let (mut s, id) = Shop::busy(&format!("busy-press-{name}"), 60);
            (s.hands.idle, s.hands.can_start) = (idle.map(|a| (a.to_string(), "other".to_string())), true);
            s.hands.alive.extend(["t9".into(), "t77".into()]);
            let (p, asked) = resolve(&s.prs, &s, SHOP, "mac", 61 * 60_000).unwrap();
            let f = p.fix.clone().unwrap();
            assert_eq!((asked, f.to.as_str(), f.tries, f.back, f.queued, s.hands.withdrawn.lock().unwrap().clone()), (true, to, 1, None, None, vec![id]), "{name}");
            assert!(!s.conflicts("a1", 62).ready_for_user() && !resolve(&s.prs, &s, SHOP, "mac", 63 * 60_000).unwrap().1, "{name}: once");
            let said = s.hands.told.lock().unwrap().iter().map(|t| t.1.clone()).chain(s.hands.started.lock().unwrap().iter().map(|t| t.2.clone())).last().unwrap();
            assert!(said.contains("its own session can't take it up") && !said.contains("last update"), "{name}: {said}");
        }
        // Its session reads it in that moment: it has it, and nobody else is asked.
        let (mut s, _) = Shop::busy("busy-press-late", 60);
        (s.hands.reading, s.hands.idle, s.hands.can_start) = (true, Some(("t9".into(), "other".into())), true);
        let (p, asked) = resolve(&s.prs, &s, SHOP, "mac", 61 * 60_000).unwrap();
        let f = p.fix.clone().unwrap();
        assert_eq!((asked, f.to.as_str(), f.back, f.queued, f.asked_ms, s.told()), (false, "t5", None, None, 61 * 60_000, 1));
        assert!(!p.ready_for_user() && s.hands.started.lock().unwrap().is_empty());
        // Pushed to while the log of its failed check is read: there is nothing to repair at the new
        // commit yet, nobody is left being asked, and how its checks end there decides.
        let mut s = Shop::new("busy-press-pushed", true);
        s.hands.busy = vec!["t5".into()];
        s.at("a1", "failing", 0);
        assert!(s.at("a1", "failing", 60).ready_for_user());
        *s.meanwhile.lock().unwrap() = Some(Box::new(|prs| {
            prs.put(cart("a2", "pending"), "update");
        }));
        assert!(resolve(&s.prs, &s, SHOP, "mac", 61 * 60_000).is_err() && s.prs.get(SHOP).unwrap().fix.is_none());
        assert_eq!((s.at("a2", "failing", 62).fix.unwrap().to.as_str(), s.told()), ("t5", 2));
        // Nobody else could be asked: that is said, and their next press asks its own again.
        let (s, _) = Shop::busy("busy-press-nobody", 60);
        assert!(resolve(&s.prs, &s, SHOP, "mac", 61 * 60_000).is_err() && s.prs.get(SHOP).unwrap().ready_for_user());
        assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 62 * 60_000).unwrap().0.fix.unwrap().to, "t5");
    }

    /// A "Merge all" that is over left its request with a busy session: from then on as any other notice.
    #[test]
    fn r26_what_a_chain_leaves_unread_goes_on_as_any_notice() {
        let left = |name: &str, what: &str, cards: &[&str]| {
            let mut s = Shop::new(name, false);
            s.hands.queue.lock().unwrap().push(7);
            s.hands.cards = Mutex::new(cards.iter().map(|c| ("t5".to_string(), c.to_string())).collect());
            s.prs.put(if what == CHECKS { cart("a1", "failing") } else { menu("a1", false) }, "found");
            s.hands.chain = vec![SHOP.into()];
            tick(&s.prs, &s, 0);
            let f = Fix { what: what.into(), to: "t5".into(), head_asked: "a1".into(), tries: 1, queued: Some(7), ..Default::default() };
            hand_over(&s.prs, &s, SHOP, f, FIX_MS);
            s.hands.chain = vec![];
            s
        };
        for what in ["conflicts", CHECKS] {
            let s = left(&format!("left-{what}"), what, &[]);
            assert!(s.prs.get(SHOP).unwrap().ready_for_user(), "{what}: at once, no look without its card");
            for min in [60, 61, 90] {
                tick(&s.prs, &s, min * 60_000);
            }
            let p = s.prs.get(SHOP).unwrap();
            assert_eq!((back(&p), s.told(), s.hands.waits(7)), (Some(BUSY), 0, true), "{what}");
            s.reads(7);
            tick(&s.prs, &s, 91 * 60_000);
            assert!(!s.prs.get(SHOP).unwrap().ready_for_user() && s.told() == 0, "{what}");
        }
        assert_eq!(left("left-beside", "conflicts", &["d2"]).prs.get(SHOP).unwrap().fix.unwrap().beside.as_deref(), Some("d2"));
    }

    /// It read the notice and ended with nothing pushed: nobody has it any
    /// more. A few minutes later it is the user's, not after the hour a
    /// session has for a fix. A failed check the same.
    #[test]
    fn r25_a_fix_ends_with_the_session_that_was_on_it() {
        type Look = fn(&Shop, &str, u64) -> Pr;
        let looks: [(&str, bool, Look); 2] = [("conflict", false, |s, sha, min| s.conflicts(sha, min)), ("checks", true, |s, sha, min| s.at(sha, "failing", min))];
        for (name, on, look) in looks {
            let new = |tag: &str| Shop::new(&format!("{name}-{tag}"), on);
            let gone = |s: &mut Shop| s.hands.alive = vec![];
            let mut s = new("read-gone");
            assert!(!look(&s, "a1", 0).ready_for_user() && !look(&s, "a1", 5).ready_for_user(), "{name}: it is at work");
            gone(&mut s);
            for min in [6, 8] {
                let p = look(&s, "a1", min);
                assert!(!p.ready_for_user() && p.fix.unwrap().gone_ms == Some(6 * 60_000), "{name}: it may go on in another terminal, {min} min");
            }
            let p = look(&s, "a1", 9);
            assert_eq!((p.ready_for_user(), back(&p), s.told()), (true, Some(ENDED), 1), "{name}");
            assert!(p.fix.unwrap().gone_ms.is_none());
            // Seen again in between, or only not seen as Herdr doesn't answer: it has it still, and its time counts anew.
            let mut s = new("read-back");
            look(&s, "a1", 0);
            gone(&mut s);
            look(&s, "a1", 6);
            s.hands.silent = true;
            assert!(!look(&s, "a1", 30).ready_for_user(), "{name}");
            s.hands.silent = false;
            assert!(!look(&s, "a1", 31).ready_for_user() && look(&s, "a1", 34).ready_for_user(), "{name}");
            // Resumed in another terminal, it goes on there with what it was fixing.
            let mut s = new("read-moved");
            look(&s, "a1", 0);
            gone(&mut s);
            look(&s, "a1", 6);
            s.hands.alive = vec!["t12".into()];
            assert_eq!(s.prs.carry_over("t5", "t12", "menu 2", Some("menu")), [SHOP]);
            let p = look(&s, "a1", 20);
            let f = p.fix.clone().unwrap();
            assert_eq!((p.ready_for_user(), f.to.as_str(), f.to_name.as_str(), f.gone_ms), (false, "t12", "menu 2", None), "{name}");
            // Pushed and then ended: it did its part, and GitHub says how that went.
            let mut s = new("read-pushed");
            look(&s, "a1", 0);
            gone(&mut s);
            s.prs.put(Pr { mergeable: "unknown".into(), merge_state: "unknown".into(), checks: crate::prs::Checks { state: "pending".into(), ..Default::default() }, ..s.prs.get(SHOP).unwrap() }, "update");
            s.prs.put(Pr { head_sha: "a2".into(), ..s.prs.get(SHOP).unwrap() }, "update");
            for min in [1, 10] {
                tick(&s.prs, &s, min * 60_000);
                let p = s.prs.get(SHOP).unwrap();
                assert!(back(&p).is_none() && p.fix.is_some(), "{name}, pushed: {:?}", p.fix);
            }
        }
        // What a session took over goes on with it too, and a chain's PR is the chain's.
        let mut s = Shop::new("over-moved", false);
        (s.hands.alive, s.hands.idle) = (vec!["t9".into()], Some(("t9".into(), "other".into())));
        s.conflicts("a1", 0);
        assert_eq!(resolve(&s.prs, &s, SHOP, "mac", 1).unwrap().0.fix.unwrap().to, "t9");
        assert!(s.prs.carry_over("t9", "t13", "", None).is_empty(), "the PR stays its own session's");
        s.prs.carry_over("t1", "t2", "somebody else", None);
        let p = s.prs.get(SHOP).unwrap();
        assert_eq!((p.session.as_str(), p.fix.as_ref().unwrap().to.as_str(), p.fix.as_ref().unwrap().to_name.as_str()), ("t5", "t13", "other"));
        (s.hands.alive, s.hands.chain) = (vec![], vec![SHOP.into()]);
        assert!(back(&s.conflicts("a1", 30)).is_none() && back(&s.conflicts("a1", 40)).is_none());
        // Somebody is being asked, however long that takes: nobody has it yet, and nobody is missed.
        let claim = Some(Fix::claim(&menu("a1", false), "conflicts", 1, 0));
        let asked = Shop::new("over-asking", false);
        asked.prs.put(menu("a1", false), "found");
        assert!(asked.prs.swap_fix(SHOP, &None, claim.clone()));
        assert!(asked.conflicts("a1", 1).fix == claim && asked.conflicts("a1", 30).fix == claim);
        // It came back with its session's words: those stay when that ends later.
        let mut said = Shop::new("over-said", false);
        said.conflicts("a1", 0);
        cant_fix(&said.prs, SHOP, "the column is gone", "t5").unwrap();
        said.hands.alive = vec![];
        said.conflicts("a1", 1);
        assert_eq!(back(&said.conflicts("a1", 30)), Some("its session can't resolve it: the column is gone"));
        // One not handed to the user yet that they pressed for: it says so too.
        s.hands.chain = vec![];
        s.prs.swap(SHOP, |_| true, |p| p.waiting = false);
        for min in [41, 45] {
            tick(&s.prs, &s, min * 60_000);
        }
        assert_eq!(back(&s.prs.get(SHOP).unwrap()), Some(ENDED));
    }

    /// Its session never handed it to the user, and ended with it in conflict:
    /// nobody has it, so it comes to them, once and without anybody asked.
    #[test]
    fn a_conflict_its_session_left_behind_comes_to_the_user() {
        let cards = |s: &Shop| crate::decisions::Book::default().sync_merges(&s.prs.list(), 90 * 60_000).fresh.len();
        let not_handed = |s: &Shop, p: Pr| s.prs.put(Pr { waiting: false, ..p }, "found");
        let looks = |s: &Shop, mins: &[u64]| {
            for min in mins {
                tick(&s.prs, s, min * 60_000);
            }
            s.prs.get(SHOP).unwrap()
        };
        let behind = Pr { mergeable: "mergeable".into(), merge_state: "behind".into(), ..menu("a1", false) };
        for (name, p) in [("conflict", menu("a1", false)), ("behind", behind)] {
            let mut s = Shop::new(&format!("left-{name}"), false);
            not_handed(&s, p);
            // Its session is at work on it: whatever GitHub says, that is its own.
            assert!(looks(&s, &[0, 1, 500]).fix.is_none(), "{name}");
            s.hands.alive = vec![];
            let p = looks(&s, &[501, 503]);
            assert_eq!((cards(&s), p.waiting, p.fix.unwrap().gone_ms), (0, false, Some(501 * 60_000)), "{name}: it may go on in another terminal");
            let p = looks(&s, &[504]);
            assert_eq!((cards(&s), p.waiting, back(&p), s.told()), (1, true, Some(NOBODY), 0), "{name}");
            assert_eq!(fixes::line(&p).as_deref(), Some("Not fixed: its session can't be reached, and nobody else was asked. Yours to look at."), "{name}");
            // Once: later looks leave it so, each of them.
            for min in [505, 506, 900] {
                assert_eq!(looks(&s, &[min]), p, "{name}, {min} min");
            }
        }
        // The user pressed for its repair, and the session on that ended; or it said that it can't, and ended.
        let mut s = Shop::new("left-pressed", false);
        not_handed(&s, menu("a1", false));
        resolve(&s.prs, &s, SHOP, "phone", 60_000).unwrap();
        s.hands.alive = vec![];
        assert_eq!((cards(&s), looks(&s, &[2, 4]).waiting), (0, false));
        assert_eq!((back(&looks(&s, &[5])), cards(&s), s.told()), (Some(ENDED), 1, 1));
        let mut s = Shop::new("left-cant", false);
        not_handed(&s, menu("a1", false));
        cant_fix(&s.prs, SHOP, "the column is gone", "t5").unwrap();
        assert!(!looks(&s, &[1, 60]).waiting, "its session is there still, and hands it over itself");
        s.hands.alive = vec![];
        looks(&s, &[61, 63]);
        assert_eq!((back(&looks(&s, &[64])), cards(&s), s.told()), (Some("its session can't resolve it: the column is gone"), 1, 0));
    }

    /// The same, and it isn't left behind: no card, and nobody is told anything.
    #[test]
    fn a_conflict_not_left_behind_stays_where_it_is() {
        type Then = fn(&mut Shop);
        let cases: [(&str, Then); 8] = [
            ("its session is there again", |s| s.hands.alive = vec!["t5".into()]),
            ("it goes on in another terminal", |s| {
                s.hands.alive = vec!["t12".into()];
                s.prs.carry_over("t5", "t12", "menu 2", Some("menu"));
            }),
            ("Herdr doesn't answer", |s| s.hands.silent = true),
            ("a chain merges it", |s| s.hands.chain = vec![SHOP.into()]),
            ("a draft", |s| drop(s.prs.swap(SHOP, |_| true, |p| p.draft = true))),
            ("closed", |s| drop(s.prs.swap(SHOP, |_| true, |p| p.state = "closed".into()))),
            ("GitHub works it out again", |s| drop(s.prs.swap(SHOP, |_| true, |p| (p.mergeable, p.merge_state) = ("unknown".into(), "unknown".into())))),
            ("it merges cleanly by now", |s| drop(s.prs.swap(SHOP, |_| true, |p| (p.mergeable, p.merge_state) = ("mergeable".into(), "clean".into())))),
        ];
        for (n, (name, then)) in cases.into_iter().enumerate() {
            let mut s = Shop::new(&format!("not-left-{n}"), false);
            s.prs.put(Pr { waiting: false, ..menu("a1", false) }, "found");
            s.hands.alive = vec![];
            tick(&s.prs, &s, 60_000);
            assert!(s.prs.get(SHOP).unwrap().fix.is_some_and(|f| f.looked_for()), "{name}");
            then(&mut s);
            for min in [2, 4, 5, 30] {
                tick(&s.prs, &s, min * 60_000);
            }
            let p = s.prs.get(SHOP).unwrap();
            assert_eq!((p.waiting, back(&p), s.told()), (false, None, 0), "{name}: {:?}", p.fix);
            // Gone once more, its time counts from then.
            if n == 0 {
                assert!(p.fix.is_none());
                s.hands.alive = vec![];
                for (min, theirs) in [(31, false), (33, false), (34, true)] {
                    tick(&s.prs, &s, min * 60_000);
                    assert_eq!(s.prs.get(SHOP).unwrap().waiting, theirs, "{min} min");
                }
            }
        }
        // Handed to the user while it was looked for: its session is asked as for any other, once it is there.
        let mut s = Shop::new("not-left-handed", false);
        s.prs.put(Pr { waiting: false, ..menu("a1", false) }, "found");
        s.hands.alive = vec![];
        tick(&s.prs, &s, 60_000);
        s.prs.swap(SHOP, |_| true, |p| p.waiting = true);
        s.hands.alive = vec!["t5".into()];
        tick(&s.prs, &s, 2 * 60_000);
        let p = s.prs.get(SHOP).unwrap();
        assert_eq!((s.told(), p.fix.as_ref().unwrap().tries, back(&p)), (1, 1, None));
        // There again in the very moment it is looked at: nobody asks it, as it has it.
        let mut s = Shop::new("not-left-back", false);
        s.prs.put(Pr { waiting: false, ..menu("a1", false) }, "found");
        s.hands.alive = vec![];
        tick(&s.prs, &s, 60_000);
        (s.hands.alive, s.hands.back) = (vec!["t5".into()], true);
        tick(&s.prs, &s, 2 * 60_000);
        assert_eq!((s.told(), s.prs.get(SHOP).unwrap().waiting), (0, false));
        // Only its checks fail, and that was read while the user had it: that is no conflict.
        let s = Shop::new("not-left-checks", true);
        let read = crate::failed::Failed { sha: "a1".into(), runs: Some(vec![run("CI / test", Came::Failed, "")]), by_itself: true, ..Default::default() };
        s.prs.put(Pr { waiting: false, session: "gone".into(), failed: Some(read), ..cart("a1", "failing") }, "found");
        for min in [1, 5, 30] {
            tick(&s.prs, &s, min * 60_000);
        }
        let p = s.prs.get(SHOP).unwrap();
        assert_eq!(fixes::trouble(&p), Some(CHECKS), "this shows nothing");
        assert_eq!((p.waiting, p.fix.is_none(), s.told()), (false, true, 0));
    }

    /// At a press: its own session, else one that is free, else a new one; never whoever happens to be there.
    #[test]
    fn r25_a_press_on_a_conflict_goes_to_its_session_a_free_one_or_a_new_one() {
        let named = |a: &str| Some((a.to_string(), "other".to_string()));
        let mut wrong = vec![];
        for (name, alive, idle, to) in [("own", vec!["t5", "t9"], named("t9"), "t5"), ("free", vec!["t8", "t9"], named("t9"), "t9"), ("new", vec!["t8"], None, "t77")] {
            let mut s = Shop::new(&format!("conflict-press-{name}"), false);
            (s.hands.alive, s.hands.idle, s.hands.can_start) = (alive.into_iter().map(String::from).collect(), idle, true);
            s.prs.put(menu("a1", false), "found");
            let asked = resolve(&s.prs, &s, SHOP, "mac", 60_000).unwrap().0.fix.unwrap().to;
            if asked != to {
                wrong.push(format!("{name}: {asked} instead of {to}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn r24_a_free_session_has_no_role_and_nothing_to_do() {
        let seen = |status: &str| crate::missions::seen_of(&crate::hc::row(serde_json::json!({ "address": "t9", "status": status, "where": "cart / api", "name": "api" })), None, None).unwrap();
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
