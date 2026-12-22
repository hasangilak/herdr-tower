//! In the daemon: each PR that waits for the user's merge and conflicts
//! with its base (or fell behind it) has its session told to fix it, once
//! for each new conflict, through the queue (`crate::fixes`). A session
//! that is gone: another of the space working in the PR's repo, else one
//! started there for it. Nobody to ask, the session saying it can't, or two
//! tries that didn't fix it: it is the user's, on its merge card, once.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};

use super::sendq::SendQueue;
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
    /// A session started in `space` in `repo`'s folder, with `task`: its address and name.
    fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)>;
    /// Why no session opens by itself now (`crate::disk::hold`); None: it may.
    fn room(&self) -> Option<String>;
    /// `text` into the session's queue: its id there if it waits (the session is busy).
    fn tell(&self, address: &str, text: &str) -> Result<Option<u64>>;
    /// The queued notice `id` still waits there, unread.
    fn waits(&self, id: u64) -> bool;
    /// Takes the queued notice `id` back (it is no longer true).
    fn withdraw(&self, id: u64);
    /// The user's "Merge all N" is merging it (and asks its session itself).
    fn in_chain(&self, key: &str) -> bool;
}

/// One look at every PR: what each needs, done.
pub fn tick(prs: &Prs, hands: &dyn Hands, begun: u64) {
    let clock = std::time::Instant::now();
    for k in prs.list().iter().map(Pr::key).collect::<Vec<_>>() {
        // As it is now: asking about the one before it can have taken minutes.
        let Some(mut pr) = prs.get(&k) else { continue };
        let now = begun + clock.elapsed().as_millis() as u64;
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
                eprintln!("[fixes] {k} merges cleanly again");
                if let Some(id) = queued {
                    eprintln!("[fixes] {k}: its notice #{id} hadn't reached its session, taken back");
                    hands.withdraw(id);
                }
            }
            Act::Follow => {
                eprintln!("[fixes] {k}: new head {} still conflicts, its notice still waits: nothing more sent", pr.head_sha);
                prs.swap_fix(&k, &pr.fix, pr.fix.clone().map(|f| Fix { head_asked: pr.head_sha.clone(), ..f }));
            }
            Act::Back(why) => {
                eprintln!("[fixes] {k} is the user's: {why}");
                prs.swap_fix(&k, &pr.fix, pr.fix.clone().map(|f| Fix { back: Some(why), ..f }));
            }
            Act::Ask { what, tries } => {
                // A session would open for it by itself: not with little room on the disk. It stays as
                // it is, and is asked about again at each look. (One the user presses for opens: `resolve`.)
                if let Some(why) = hands.room()
                    && !space_of(&pr).is_empty()
                    && whom(&pr, hands).is_none()
                {
                    // (In the log once per head.)
                    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
                    if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{k} {}", pr.head_sha)) {
                        eprintln!("[fixes] {k}: a session for its {what} opens once there is room ({why})");
                    }
                    continue;
                }
                claim_and_ask(prs, &pr.fix, &pr, what, tries, hands, now);
            }
        }
    }
}

/// `ask`, with the PR claimed first (`Fix::claim`), so nobody else asks
/// about it however long that takes: how its fix then stands, nobody found
/// to ask included (it is the user's again). `was`: its fix as read. None,
/// and nobody asked: it isn't that any more, somebody else was faster.
fn claim_and_ask(prs: &Prs, was: &Option<Fix>, pr: &Pr, what: &str, tries: u32, hands: &dyn Hands, now: u64) -> Option<Fix> {
    let k = pr.key();
    let claim = Fix::claim(pr, what, tries, now);
    if !prs.swap_fix(&k, was, Some(claim.clone())) {
        return None;
    }
    // (A bug on the way must not leave it claimed by nobody.)
    let fix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(pr, what, tries, hands, now)))
        .unwrap_or_else(|_| Fix { asking: None, back: Some("the tower broke off while it asked for a fix".into()), ..claim.clone() });
    if !prs.swap_fix(&k, &Some(claim), Some(fix.clone())) {
        eprintln!("[fixes] {k}: its fix changed while {} was asked: left as it is", if fix.to.is_empty() { "somebody" } else { &fix.to });
    }
    Some(fix)
}

fn space_of(pr: &Pr) -> &str {
    pr.space.as_deref().unwrap_or_default()
}

/// Who is there to fix `pr`: the one asked last time, else its own session,
/// else another of its space in its repo. None: one would be started.
fn whom(pr: &Pr, hands: &dyn Hands) -> Option<(String, String)> {
    let asked_before = pr.fix.as_ref().map(|f| (f.to.clone(), f.to_name.clone())).filter(|(a, _)| !a.is_empty());
    let own = (!pr.session.is_empty()).then(|| (pr.session.clone(), pr.name.clone()));
    let there = asked_before.into_iter().chain(own).find(|(a, _)| hands.alive(a));
    there.or_else(|| (!space_of(pr).is_empty()).then(|| hands.find(space_of(pr), &pr.repo)).flatten())
}

/// Tells the PR's session (else another of its space in its repo, else one
/// started for it) to fix `what`: the fix as it now stands.
fn ask(pr: &Pr, what: &str, tries: u32, hands: &dyn Hands, now: u64) -> Fix {
    let k = pr.key();
    // (Whoever isn't its own session is told its branch, and to leave the one it is on alone.)
    let text = |own: bool| fixes::ask_text(pr, what, tries, &k, own);
    let mut fix = Fix { what: what.into(), head_asked: pr.head_sha.clone(), asked_ms: now, tries, ..Default::default() };
    let space = space_of(pr);
    let told = match whom(pr, hands) {
        Some((address, name)) => hands.tell(&address, &text(address == pr.session)).map(|q| (address, name, q)),
        None if space.is_empty() => Err(anyhow::anyhow!("it has no space to start a session in")),
        // (It may start in the space's own worktree, where others work.)
        None => hands.start(space, &pr.repo, &text(false)).map(|(a, n)| (a, n, None)),
    };
    match told {
        Ok((address, name, queued)) => {
            eprintln!("[fixes] {k} {} at {}: asked {address} to fix it (try {tries}{})", if what == "conflicts" { "conflicts" } else { "is behind" }, pr.head_sha, if queued.is_some() { ", queued" } else { "" });
            (fix.to, fix.to_name, fix.queued) = (address, name, queued);
        }
        Err(e) => {
            eprintln!("[fixes] {k}: nobody could be asked to fix it: {e:#}");
            fix.back = Some(format!("nobody could be asked to fix it ({e:#})"));
        }
    }
    fix
}

/// The user's "Resolve conflicts" on a PR's merge card (the Mac panel, the
/// phone, `tower pr resolve`): its own session (else another of its space in
/// its repo, else one started in its worktree's repo) is asked now, through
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
        let Some(what) = fixes::trouble(&pr) else {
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
        let Some(fix) = claim_and_ask(prs, &pr.fix, &fresh, what, 1, hands, now) else { continue };
        eprintln!("[fixes] {key}: {by} asked to resolve its {what}");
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
        let Some(what) = fixes::trouble(&pr) else {
            bail!("{key} has no conflicts with {} the tower knows of: nothing to give up on", pr.base);
        };
        let mut f = pr.fix.clone().unwrap_or_else(|| Fix { what: what.into(), to: by.into(), ..Default::default() });
        let why = why.trim();
        f.back = Some(if why.is_empty() { "its session says it can't resolve it".into() } else { format!("its session can't resolve it: {why}") });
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
}

impl Hands for Real {
    fn alive(&self, address: &str) -> bool {
        crate::hc::is_live(address)
    }

    fn find(&self, space: &str, repo: &str) -> Option<(String, String)> {
        let want = crate::prscore::folder_name(repo).to_lowercase();
        crate::missions::scan(&|a| crate::hc::get(a), &|_| None)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.space.trim().eq_ignore_ascii_case(space.trim()))
            .find(|s| {
                crate::hc::get(&s.address)
                    .and_then(|t| super::reviews::repo_of_terminal(&t))
                    .is_some_and(|r| r.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == want))
            })
            .map(|s| (s.address, s.name))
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
        Ok(match self.sendq.add(address, text, &[])?.0 {
            super::sendq::Added::Queued { id, .. } => Some(id),
            super::sendq::Added::Sent { .. } => None,
        })
    }

    fn waits(&self, id: u64) -> bool {
        // Being typed in right now counts as read.
        self.sendq.items().iter().any(|i| i.id == id && !matches!(i.state(), super::sendq::ItemState::Claimed { .. }))
    }

    fn withdraw(&self, id: u64) {
        if let Err(e) = self.sendq.cancel(id) {
            eprintln!("[fixes] couldn't take back #{id}: {e:#}");
        }
    }

    fn in_chain(&self, key: &str) -> bool {
        super::merges::get().is_some_and(|m| m.holds(key))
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
        can_start: bool,
        chain: Vec<String>,
        told: Mutex<Vec<(String, String)>>,
        /// Sessions busy: what they are told waits in their queue (ids from 100).
        busy: Vec<String>,
        /// Queued notices still unread.
        queue: Mutex<Vec<u64>>,
        withdrawn: Mutex<Vec<u64>>,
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
        fn start(&self, space: &str, repo: &str, task: &str) -> Result<(String, String)> {
            if !self.can_start {
                bail!("no folder of {repo} on this Mac");
            }
            self.started.lock().unwrap().push((space.into(), repo.into(), task.into()));
            Ok(("t77".into(), "sooner-eyzflow-fix".into()))
        }
        fn tell(&self, a: &str, text: &str) -> Result<Option<u64>> {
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
        fn alive(&self, a: &str) -> bool {
            a.starts_with("new-")
        }
        fn find(&self, _: &str, _: &str) -> Option<(String, String)> {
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
        assert_eq!((f.queued, f.asked_ms), (None, 5 * 60_000));
        tick(&prs, &hands, 5 * 60_000 + FIX_MS - 1);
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
}
