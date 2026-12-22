//! How much room is left on the disk the tower's state lies on, and what
//! follows from it (`[disk]` in config.toml). A full disk stops the tower,
//! its queue and its files, and every session with it.
//!
//! - **Under `note_under_gb`** (20): each space's tower gets one note with the
//!   biggest build and temporary folders of its sessions, and whose they are.
//! - **Under `hold_under_gb`** (10): no session, reviewer, planner or bug
//!   space opens by itself (`hold`), and what waits says why. What the user
//!   presses, or types in a shell of their own, opens.
//! - **Under `card_under_gb`** (5): the user gets one card. It comes before
//!   that once a PR has waited `LATE_MS` for its reviewer because of the disk.
//!
//! The room is one system call (`free`), asked every minute and before
//! something opens. Folders are walked only when a note or the card is due,
//! at low priority and within `MEASURE_LIMIT`. The tower deletes nothing.
//! `HERDER_TOWER_DISK_FREE` stands in for the disk (a live check): the GB
//! left, or `@<file>` with them in it.

use crate::config;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The GB left (1024³ bytes, as `df -h` counts) from which something follows. 0: never.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub note: u64,
    pub hold: u64,
    pub card: u64,
}

impl Limits {
    /// As config.toml says now (in tests its defaults: they never read the user's).
    pub fn now() -> Limits {
        let c = if cfg!(test) { config::DiskCfg::default() } else { config::Config::live().disk };
        Limits { note: c.note_under_gb, hold: c.hold_under_gb, card: c.card_under_gb }
    }
}

/// The GB left on the disk the tower's state lies on. None: it can't be told
/// (and nothing follows). Tests never see the real disk.
pub fn free() -> Option<f64> {
    #[cfg(test)]
    return tests::LEFT.get();
    #[cfg(not(test))]
    match std::env::var("HERDER_TOWER_DISK_FREE") {
        Ok(v) if !v.trim().is_empty() => given(&v),
        _ => {
            let dir = config::state_dir();
            free_at(if dir.exists() { &dir } else { Path::new("/") })
        }
    }
}

/// `HERDER_TOWER_DISK_FREE`'s value.
fn given(v: &str) -> Option<f64> {
    match v.trim().strip_prefix('@') {
        Some(file) => std::fs::read_to_string(file).ok()?.trim().parse().ok(),
        None => v.trim().parse().ok(),
    }
}

/// The GB a program may still write on the disk `path` lies on.
pub fn free_at(path: &Path) -> Option<f64> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // (`statfs`, not `statvfs`: that one counts the blocks in 32 bits here.)
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(p.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as f64 * s.f_bsize as f64 / GB)
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Why nothing opens by itself now (None: it may): the disk, or every
/// Claude account out of usage where it may be paid (`failover::hold`).
pub fn hold() -> Option<String> {
    held(free(), Limits::now().hold).or_else(crate::failover::hold)
}

fn held(free: Option<f64>, limit: u64) -> Option<String> {
    free.filter(|f| *f < limit as f64).map(|f| format!("{HELD}{f:.1} GB left, under {limit}"))
}

const HELD: &str = "the disk has ";

/// `why` something waits is the disk (`hold`'s words), not memory or another limit.
pub fn is_why(why: &str) -> bool {
    why.starts_with(HELD)
}

/// A PR that has waited this long for its reviewer because of the disk is worth the card.
pub const LATE_MS: u64 = 30 * 60_000;

/// Why a session that `tower start`, `launch`, `dispatch` or `plan new` opens
/// waits (None: it may open): it is held when a tower or a session runs the
/// command. What the user presses or types in a shell of their own opens.
pub fn hold_start(force: bool) -> anyhow::Result<()> {
    if !force
        && let Some(why) = hold()
        && by_itself(&crate::peers::who(crate::peers::caller().as_deref()))
    {
        anyhow::bail!("{}", refusal(&why));
    }
    Ok(())
}

fn by_itself(who: &crate::peers::Caller) -> bool {
    use crate::peers::Caller::*;
    matches!(who, Brain(_) | Note(_) | Session(_))
}

fn refusal(why: &str) -> String {
    format!("not started: {why}: no session opens by itself until that is over. Give the work to a session that runs, or wait. --force opens it anyway: only for the user's own wish to have this one now")
}

// ---- one stretch of little room ----

/// What was said in this stretch of little room: kept in a file, so a
/// restarted daemon says none of it twice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stretch {
    /// The towers' notes are written.
    pub noted: bool,
    /// Those no tower could take yet (its space, None: the main one; the words).
    pub unsent: Vec<(Option<String>, String)>,
    /// The card, as it was raised.
    pub card: Option<Said>,
    /// The card has said that the disk is almost full (not only that PRs wait).
    pub full_said: bool,
}

/// What the card says, the same for the whole stretch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    pub at: String,
    pub left: f64,
    pub under: u64,
    pub opens_at: u64,
    /// The biggest folders, once they are measured.
    pub biggest: Vec<String>,
    /// The PRs that wait for their reviewer because of it, once one of them has waited `LATE_MS`; as it is now.
    pub reviews: usize,
    /// It came for those: the disk isn't almost full yet.
    pub only_reviews: bool,
}

/// What is due after a look.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Due {
    pub note: bool,
    pub card: bool,
    /// An open card changes its words.
    pub words: bool,
    /// An open card stops.
    pub over: bool,
}

/// A stretch ends only this much above its limit: builds come and go by
/// gigabytes, and a disk that swings around a limit is one stretch.
fn above(free: f64, limit: u64) -> bool {
    limit == 0 || free >= limit as f64 * 1.1
}

impl Stretch {
    /// After a look: `free`, the GB left; `open`, whether the card is open
    /// now; `reviews`, the PRs that wait for their reviewer because of the
    /// disk, once one of them has waited `LATE_MS` (else 0).
    pub fn step(&mut self, free: Option<f64>, l: &Limits, open: bool, reviews: usize, at: impl FnOnce() -> String) -> Due {
        let mut due = Due::default();
        let Some(free) = free else { return due };
        if above(free, l.note) {
            self.noted = false;
            self.unsent.clear();
        } else if free < l.note as f64 && !self.noted {
            (self.noted, due.note) = (true, true);
        }
        // Under its limit, and a card that said so stays until clearly above it.
        let full = match &self.card {
            Some(c) if !c.only_reviews => !above(free, l.card),
            _ => free < l.card as f64,
        };
        // (0 for the card: the user wants none, for the PRs neither.)
        let late = reviews > 0 && l.card > 0 && if self.card.is_some() { !above(free, l.hold) } else { free < l.hold as f64 };
        if !full && !late {
            // (Put away, and still little room: remembered, so the next PR that waits long doesn't bring it again.)
            if !open && self.card.as_ref().is_some_and(|c| c.only_reviews) && !above(free, l.hold) {
                return due;
            }
            due.over = self.card.is_some() || open;
            (self.card, self.full_said) = (None, false);
            return due;
        }
        // (A card kept by a tower that didn't know the other kind yet said it.)
        self.full_said |= self.card.as_ref().is_some_and(|c| !c.only_reviews);
        let was = self.card.take();
        let said = match &was {
            Some(c) if c.only_reviews != full => Said { reviews, ..c.clone() },
            _ => Said {
                at: at(),
                left: free,
                under: if full { l.card } else { l.hold },
                opens_at: l.hold,
                biggest: was.as_ref().map(|c| c.biggest.clone()).unwrap_or_default(),
                reviews,
                only_reviews: !full,
            },
        };
        // Raised once. Taken in while it only said that PRs wait, it comes back once when the disk is almost full.
        due.card = was.is_none() || (full && !self.full_said);
        due.words = !due.card && open && was.as_ref() != Some(&said);
        self.full_said |= full;
        self.card = Some(said);
        due
    }
}

/// The card's one option: taken in.
pub const NOTED: &str = "disk:noted";

pub fn card(s: &Said) -> crate::failover::Card {
    let biggest = if s.biggest.is_empty() { String::new() } else { format!(" The biggest build and temporary folders of the sessions: {}.", s.biggest.join("; ")) };
    let prs = match s.reviews {
        0 => String::new(),
        1 => "1 PR waits for its review".to_string(),
        n => format!("{n} PRs wait for their review"),
    };
    let (title, why) = if s.only_reviews {
        let come = if s.reviews == 1 { "it can't come" } else { "they can't come" };
        (
            format!("{prs}: the Mac's disk has under {} GB left", s.under),
            format!("A reviewer opens by itself once there are {} GB again, and until then {come} to you for a merge.{biggest} No session, reviewer or bug space opens by itself before that.", s.opens_at),
        )
    } else {
        let opens = if s.opens_at > 0 { format!(" No session, reviewer or bug space opens by itself until there are {} GB again.", s.opens_at) } else { String::new() };
        let wait = if prs.is_empty() { String::new() } else { format!(" {prs} because of that.") };
        (
            format!("The Mac's disk is almost full: under {} GB left", s.under),
            format!("On a full disk the tower can't keep its queue, and the sessions' work fails.{biggest}{opens}{wait}"),
        )
    };
    crate::failover::Card {
        title,
        detail: format!("Please make some room: at {} it had {:.1} GB left. {why} The tower deletes nothing itself.", s.at, s.left),
        options: vec![("Noted".into(), "this card closes by itself once there is room again".into(), NOTED.into(), false)],
    }
}

// ---- the folders ----

/// How long measuring may take in all, and one folder of it.
pub const MEASURE_LIMIT: Duration = Duration::from_secs(120);
const FOLDER_LIMIT: Duration = Duration::from_secs(30);
/// Smaller ones aren't worth a word; and no more than this many in one note.
const WORTH_GB: f64 = 1.0;
const IN_ONE_NOTE: usize = 8;

/// A session that works on this Mac.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Working {
    pub address: String,
    pub name: String,
    pub space: Option<String>,
    pub cwd: String,
    /// Its scratchpad, as Claude Code recorded it.
    pub scratch: Option<String>,
}

impl Working {
    fn said(&self) -> String {
        if self.name.is_empty() || self.name == self.address { self.address.clone() } else { format!("{} {}", self.address, self.name) }
    }
}

/// A build folder or a session's temporary files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    pub path: PathBuf,
    pub temporary: bool,
    /// The sessions that work there, as they are named to a tower.
    pub whose: Vec<String>,
    /// No session works there: what is known of it instead.
    pub hint: String,
    /// The spaces whose towers hear of it.
    pub spaces: BTreeSet<String>,
    /// None: not measured in time.
    pub gb: Option<f64>,
}

/// Folders builds write into. They count when git ignores them (a project's
/// own `build/` can be source), or mark themselves as a cache. Not
/// `node_modules`: what is in it is shared with a store as a rule, so
/// clearing it frees little of what it seems to weigh.
const BUILDS: [&str; 10] = ["target", ".next", "build", "dist", "out", ".gradle", ".turbo", ".nuxt", ".build", "DerivedData"];

/// The build folders in `root`, down to those of its packages.
fn builds_in(root: &Path, others: &BTreeSet<PathBuf>, until: Instant) -> Vec<PathBuf> {
    let (mut found, mut left) = (vec![], vec![(root.to_path_buf(), 0)]);
    while let Some((dir, deep)) = left.pop() {
        if Instant::now() >= until {
            break;
        }
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // (A link's own type: what it leads to is somebody else's.)
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if BUILDS.contains(&name.as_str()) {
                found.push(p);
            } else if deep < 3 && !name.starts_with('.') && name != "node_modules" && !others.contains(&p) && !p.join(".git").exists() {
                left.push((p, deep + 1));
            }
        }
    }
    let marked = |p: &PathBuf| p.join("CACHEDIR.TAG").exists();
    let ask: Vec<&PathBuf> = found.iter().filter(|p| !marked(p)).collect();
    let ignored = ignored(root, &ask, until);
    found.iter().filter(|p| marked(p) || ignored.contains(*p)).cloned().collect()
}

fn git(dir: &Path, args: &[&str], until: Instant) -> Option<String> {
    let limit = until.checked_duration_since(Instant::now())?.min(Duration::from_secs(10));
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    crate::hc::output_within(cmd, "git", limit).ok().filter(|o| o.code == 0).map(|o| o.stdout)
}

/// Those of `paths` that git ignores.
fn ignored(root: &Path, paths: &[&PathBuf], until: Instant) -> BTreeSet<PathBuf> {
    if paths.is_empty() {
        return BTreeSet::new();
    }
    let mut args = vec!["check-ignore", "--"];
    let named: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    args.extend(named.iter().map(String::as_str));
    git(root, &args, until).unwrap_or_default().lines().map(PathBuf::from).collect()
}

/// A checkout of a repo: its folder, and the branch it is on.
#[derive(Debug, Clone, PartialEq)]
struct Checkout {
    top: PathBuf,
    branch: String,
}

/// `git worktree list --porcelain`: the repo's own checkout first.
fn checkouts(text: &str) -> Vec<Checkout> {
    let mut out: Vec<Checkout> = vec![];
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("worktree ") {
            out.push(Checkout { top: PathBuf::from(p), branch: String::new() });
        } else if let (Some(b), Some(c)) = (l.strip_prefix("branch refs/heads/"), out.last_mut()) {
            c.branch = b.to_string();
        }
    }
    out
}

/// What else the tower knows of a checkout no session works in.
pub struct Knows<'a> {
    /// The session (its address) whose PR has this head branch in this repo (`owner/name`).
    pub pr_of: &'a dyn Fn(&str, &str) -> Option<String>,
    /// The space whose worktrees lie in a folder of this name (`crate::worktrees::folders`).
    pub space_in: &'a dyn Fn(&str) -> Option<String>,
}

/// Whose a checkout is that no session works in: what a tower is told of it,
/// and the spaces whose tower hears it. One tower, never each that works in
/// that repo: they would all ask about the same folder.
fn unused(c: &Checkout, repo: &str, near: &BTreeSet<String>, sessions: &[Working], k: &Knows) -> (String, BTreeSet<String>) {
    let branch = if c.branch.is_empty() { String::new() } else { format!("; its branch is {}", c.branch) };
    // A worktree the tower made: its folder says which space's.
    let made_for = c.top.components().skip_while(|p| p.as_os_str() != crate::worktrees::DIR).nth(1).map(|p| p.as_os_str().to_string_lossy().into_owned());
    if let Some(folder) = made_for {
        return match (k.space_in)(&folder) {
            Some(s) => (format!("a worktree of the space \"{s}\", no session works in it{branch}"), [s].into()),
            None => (format!("a worktree of a space that is gone ({folder}){branch}"), BTreeSet::new()),
        };
    }
    let owner = (!repo.is_empty() && !["", "dev", "main", "master"].contains(&c.branch.as_str())).then(|| (k.pr_of)(repo, &c.branch)).flatten();
    if let Some(s) = owner.and_then(|a| sessions.iter().find(|s| s.address == a)) {
        return (format!("no session's working folder{branch}, of a PR of {}", s.said()), s.space.iter().cloned().collect());
    }
    (format!("no session's working folder{branch}"), if near.len() == 1 { near.clone() } else { BTreeSet::new() })
}

/// The build folders of the checkouts the sessions work in, those of the same
/// repos no session works in, and the sessions' scratchpads; none measured yet.
pub fn places(sessions: &[Working], knows: &Knows, until: Instant) -> Vec<Place> {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut repos: Vec<(Vec<Checkout>, BTreeSet<String>)> = vec![];
    let mut places: Vec<Place> = vec![];
    // Each session's checkout: the repo's whose checkouts hold its folder.
    let holds = |c: &[Checkout], cwd: &Path| c.iter().filter(|c| cwd.starts_with(&c.top)).max_by_key(|c| c.top.components().count()).map(|c| c.top.clone());
    let mut at: Vec<Option<PathBuf>> = vec![];
    for s in sessions {
        let cwd = real(Path::new(&s.cwd));
        let known = repos.iter_mut().find_map(|(c, spaces)| holds(c, &cwd).map(|top| (top, spaces)));
        let top = match known {
            Some((top, spaces)) => {
                spaces.extend(s.space.clone());
                Some(top)
            }
            // (Never the home folder, or what holds it: no checkout, and no end to walk.)
            None if s.cwd.is_empty() || config::home().starts_with(&cwd) => None,
            None => {
                let mut c = checkouts(&git(&cwd, &["worktree", "list", "--porcelain"], until).unwrap_or_default());
                c.iter_mut().for_each(|c| c.top = real(&c.top));
                let top = holds(&c, &cwd);
                if top.is_some() {
                    repos.push((c, s.space.iter().cloned().collect()));
                }
                top
            }
        };
        at.push(top);
        if let Some(p) = s.scratch.as_deref().map(PathBuf::from).filter(|p| p.is_dir()) {
            places.push(Place { path: p, temporary: true, whose: vec![s.said()], spaces: s.space.iter().cloned().collect(), ..Default::default() });
        }
    }
    for (all, spaces) in &repos {
        let tops: BTreeSet<PathBuf> = all.iter().map(|c| c.top.clone()).collect();
        let repo = all.first().and_then(|c| git(&c.top, &["remote", "get-url", "origin"], until)).and_then(|u| crate::deploys::repo_of(u.trim())).unwrap_or_default();
        for c in all {
            let here: Vec<&Working> = sessions.iter().zip(&at).filter(|(_, t)| t.as_ref() == Some(&c.top)).map(|(s, _)| s).collect();
            let (hint, hear) = match here.is_empty() {
                true => unused(c, &repo, spaces, sessions, knows),
                false => (String::new(), here.iter().filter_map(|s| s.space.clone()).collect()),
            };
            for path in builds_in(&c.top, &tops, until) {
                places.push(Place {
                    path,
                    whose: here.iter().map(|s| s.said()).collect(),
                    hint: hint.clone(),
                    spaces: hear.clone(),
                    ..Default::default()
                });
            }
        }
    }
    places
}

/// Measures each, those sessions work in first, until the time is up.
pub fn measure(places: &mut [Place], until: Instant) {
    places.sort_by_key(|p| p.whose.is_empty());
    for p in places {
        let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { return };
        let mut cmd = Command::new("nice");
        cmd.args(["-n", "19", "du", "-skx", "--"]).arg(&p.path);
        // (A file that went meanwhile makes `du` complain: what it counted still stands.)
        p.gb = crate::hc::output_within(cmd, "du", left.min(FOLDER_LIMIT))
            .ok()
            .and_then(|o| o.stdout.split_whitespace().next().and_then(|n| n.parse::<f64>().ok()))
            .map(|kb| kb / (1024.0 * 1024.0));
    }
}

fn line_of(p: &Place) -> String {
    let home = config::home().to_string_lossy().into_owned();
    let path = p.path.to_string_lossy();
    let path = path.strip_prefix(&home).filter(|r| r.starts_with('/')).map_or_else(|| path.to_string(), |r| format!("~{r}"));
    let whose = if p.whose.is_empty() { p.hint.clone() } else { p.whose.join(", ") };
    let what = if p.temporary { "temporary files" } else { "build" };
    match p.gb {
        Some(gb) => format!("{gb:.1} GB in {path} ({what}): {whose}"),
        None => format!("{path} ({what}): {whose}"),
    }
}

/// The biggest of `places`, big ones first.
fn biggest<'a>(places: impl Iterator<Item = &'a Place>, n: usize) -> Vec<&'a Place> {
    let mut v: Vec<&Place> = places.filter(|p| p.gb.is_some_and(|g| g >= WORTH_GB)).collect();
    v.sort_by(|a, b| b.gb.partial_cmp(&a.gb).unwrap_or(std::cmp::Ordering::Equal));
    v.truncate(n);
    v
}

/// The biggest, for the card.
pub fn for_card(places: &[Place]) -> Vec<String> {
    biggest(places.iter(), 3).into_iter().map(line_of).collect()
}

/// The note of each tower that gets one: the space it goes to (None: the main
/// tower) and its words. `tower` says which space's own tower takes what is
/// about a space (None: the main one, which hears of all of those in one
/// note). A tower whose sessions have nothing big gets none; when none has,
/// the main one hears that.
pub fn notes(places: &[Place], tower: &dyn Fn(&str) -> Option<String>, free: f64, l: &Limits) -> Vec<(Option<String>, String)> {
    let takes = |p: &Place| -> BTreeSet<Option<String>> { if p.spaces.is_empty() { [None].into() } else { p.spaces.iter().map(|s| tower(s)).collect() } };
    let all: BTreeSet<Option<String>> = places.iter().flat_map(takes).collect();
    let told: Vec<(Option<String>, String)> = all
        .into_iter()
        .filter_map(|to| {
            let mine: Vec<&Place> = places.iter().filter(|p| takes(p).contains(&to)).collect();
            let top = biggest(mine.iter().copied(), IN_ONE_NOTE);
            let late: Vec<String> = mine.iter().filter(|p| p.gb.is_none()).take(IN_ONE_NOTE).map(|p| line_of(p)).collect();
            if top.is_empty() && late.is_empty() {
                return None;
            }
            let mut t = format!("{} The Mac's disk has {free:.1} GB left, under {}. ", crate::brain::DISK_TAG, l.note);
            t += &match &to {
                Some(s) => format!("The biggest build and temporary folders of the sessions of \"{s}\":"),
                None => "The biggest build and temporary folders where no space's own tower sees to it:".to_string(),
            };
            for p in top {
                t += &format!("\n- {}", line_of(p));
            }
            if !late.is_empty() {
                t += &format!("\nNot measured in time: {}.", late.join("; "));
            }
            t += "\nAsk each session named here, with `tower queue`, to clear its own folder when it can do without it. Where none is named, ask who uses it first. Delete nothing yourself.";
            if l.hold > 0 {
                t += &format!(" Under {} GB no session, reviewer or bug space opens by itself.", l.hold);
            }
            t += " This is the only note until there is room again.";
            Some((to, t))
        })
        .collect();
    if told.is_empty() {
        let t = format!("{} The Mac's disk has {free:.1} GB left, under {}. No build or temporary folder of a session is over {WORTH_GB:.0} GB: the room went elsewhere. This is the only note until there is room again.", crate::brain::DISK_TAG, l.note);
        return vec![(None, t)];
    }
    told
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// A stand-in for the disk: the GB left (None: it can't be told).
        pub static LEFT: Cell<Option<f64>> = const { Cell::new(None) };
    }

    const L: Limits = Limits { note: 20, hold: 10, card: 5 };

    #[test]
    fn each_limit_does_its_own_and_says_why() {
        assert_eq!(Limits::now(), L, "the defaults");
        // A disk that can't be read, or has room, holds nothing.
        assert_eq!((hold(), held(Some(10.0), 10), held(Some(3.0), 0)), (None, None, None));
        LEFT.set(Some(8.44));
        assert_eq!(hold().as_deref(), Some("the disk has 8.4 GB left, under 10"));
        LEFT.set(None);
        // No usage where it wouldn't be paid holds the same starts, in its own words.
        crate::failover::tests::HOLD.set(Some("every Claude account is out of usage".into()));
        assert_eq!(hold().as_deref(), Some("every Claude account is out of usage"));
        crate::failover::tests::HOLD.set(None);
        use crate::peers::Caller;
        assert!(by_itself(&Caller::Brain("tower-shop".into())) && by_itself(&Caller::Session("t5".into())) && by_itself(&Caller::Note("tower".into())));
        assert!(!by_itself(&Caller::User) && !by_itself(&Caller::Unknown), "a shell of the user's; a press on the Mac or the phone");
    }

    #[test]
    fn a_stretch_is_told_once_however_the_disk_swings() {
        let (mut s, at) = (Stretch::default(), || "14:32".to_string());
        let mut step = |free: f64, open: bool| s.step(Some(free), &L, open, 0, at);
        assert_eq!(step(25.0, false), Due::default());
        assert_eq!(step(19.9, false), Due { note: true, ..Default::default() });
        // Up and down around 20 GB, as builds come and go: the same stretch.
        for free in [19.0, 21.0, 19.5, 21.9, 12.0, 8.0] {
            assert_eq!(step(free, false), Due::default(), "{free}");
        }
        assert_eq!(step(4.8, false), Due { card: true, ..Default::default() });
        for free in [4.0, 5.2, 4.9] {
            assert_eq!(step(free, true), Due::default(), "{free}");
        }
        // Clearly above 5 again: the card stops; the towers still aren't told again.
        assert_eq!(step(5.6, true), Due { over: true, ..Default::default() });
        assert_eq!(step(4.8, false), Due { card: true, ..Default::default() }, "a new one, for a new fall");
        // The user took it in: not raised again while it lasts.
        assert_eq!(step(4.7, false), Due::default());
        assert_eq!(step(4.6, false), Due::default());
        assert_eq!(step(22.0, false), Due { over: true, ..Default::default() });
        assert_eq!(step(19.0, false), Due { note: true, ..Default::default() }, "a new stretch");
        // From plenty to nothing within one minute: both.
        let mut s = Stretch::default();
        assert_eq!(s.step(Some(3.0), &L, false, 0, at), Due { note: true, card: true, ..Default::default() });
        // Kept in a file, a restarted daemon says it no second time.
        let mut back: Stretch = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.step(Some(3.0), &L, true, 0, at), Due::default());
        // Not known, or switched off: nothing follows.
        assert_eq!(Stretch::default().step(None, &L, false, 0, at), Due::default());
        assert_eq!(Stretch::default().step(Some(1.0), &Limits { note: 0, hold: 0, card: 0 }, false, 3, at), Due::default());
    }

    #[test]
    fn prs_that_wait_long_for_their_reviewer_bring_the_one_card_early() {
        let (mut s, at) = (Stretch { noted: true, ..Default::default() }, || "14:32".to_string());
        let card_due = Due { card: true, ..Default::default() };
        let words = Due { words: true, ..Default::default() };
        let over = Due { over: true, ..Default::default() };
        assert_eq!(s.step(Some(8.5), &L, false, 0, at), Due::default(), "little room, but nobody waits long");
        assert_eq!(s.step(Some(12.0), &L, false, 2, at), Due::default(), "room: they open by themselves");
        assert_eq!(s.step(Some(8.5), &L, false, 1, at), card_due);
        let c = card(s.card.as_ref().unwrap());
        assert_eq!(c.title, "1 PR waits for its review: the Mac's disk has under 10 GB left");
        assert!(c.detail.contains("at 14:32 it had 8.5 GB left. A reviewer opens by itself once there are 10 GB again, and until then it can't come to you for a merge."), "{}", c.detail);
        // More of them: the same card, changed in place; nothing new for the same number.
        assert_eq!(s.step(Some(8.1), &L, true, 3, at), words);
        assert_eq!(card(s.card.as_ref().unwrap()).title, "3 PRs wait for their review: the Mac's disk has under 10 GB left");
        assert_eq!(s.step(Some(8.0), &L, true, 3, at), Due::default());
        // Almost full: the open card says so; clearly above that again, it says the other once more.
        assert_eq!(s.step(Some(4.5), &L, true, 3, at), card_due);
        let c = card(s.card.as_ref().unwrap());
        assert!(c.title == "The Mac's disk is almost full: under 5 GB left" && c.detail.contains("3 PRs wait for their review because of that."), "{c:?}");
        assert_eq!(s.step(Some(6.0), &L, true, 3, at), words);
        assert!(s.card.as_ref().unwrap().only_reviews);
        // Room, or nobody waits any more: it stops.
        assert_eq!(s.clone().step(Some(11.5), &L, true, 3, at), over);
        assert_eq!(s.step(Some(9.0), &L, true, 0, at), over);

        // Taken in: not again for more PRs. Once more when the disk is almost full, and then never again.
        assert_eq!(s.step(Some(8.5), &L, false, 1, at), card_due);
        assert_eq!(s.step(Some(8.4), &L, false, 4, at), Due::default());
        assert_eq!(s.step(Some(4.4), &L, false, 4, at), card_due);
        for free in [4.3, 6.0, 4.2, 9.0, 4.1] {
            assert_eq!(s.step(Some(free), &L, false, 4, at), Due::default(), "{free}");
        }
        // Kept by a tower that only knew the card under 5 GB, and taken in: it isn't raised again.
        let kept = r#"{"noted":true,"unsent":[],"card":{"at":"14:32","left":4.6,"under":5,"opens_at":10,"biggest":["31.0 GB in /w/shop/target (build)"]},"quiet":true}"#;
        let mut old: Stretch = serde_json::from_str(kept).unwrap();
        assert_eq!(old.step(Some(4.4), &L, false, 0, at), Due::default());
        assert_eq!(old.card.as_ref().unwrap().biggest.len(), 1);
        // Switched off: none, for the PRs neither.
        assert_eq!(Stretch::default().step(Some(8.0), &Limits { note: 0, hold: 10, card: 0 }, false, 3, at), Due::default());
        assert!(is_why(&held(Some(8.0), 10).unwrap()) && !is_why("memory is tight: macOS reports memory pressure warning"));
    }

    /// Put away, and the PR it came for is merged; ten minutes later the next
    /// one has waited 30 minutes. The disk never had room meanwhile.
    #[test]
    fn a_card_that_was_put_away_stays_away_until_there_is_room_again() {
        let (mut s, at) = (Stretch { noted: true, ..Default::default() }, || "14:32".to_string());
        let card_due = Due { card: true, ..Default::default() };
        assert_eq!(s.step(Some(8.5), &L, false, 1, at), card_due);
        assert_eq!(s.step(Some(8.4), &L, false, 1, at), Due::default(), "put away");
        s.step(Some(8.4), &L, false, 0, at);
        assert_eq!(s.step(Some(8.3), &L, false, 1, at), Due::default(), "the same little room: they know");
        assert_eq!(s.step(Some(4.4), &L, false, 1, at), card_due, "almost full: once more");
        // Room, and then none again: a new one.
        s.step(Some(30.0), &L, false, 0, at);
        s.step(Some(9.0), &L, false, 0, at);
        assert_eq!(s.step(Some(9.0), &L, false, 1, at), card_due);
    }

    fn place(path: &str, whose: &[&str], spaces: &[&str], gb: Option<f64>) -> Place {
        Place { path: path.into(), whose: whose.iter().map(|s| s.to_string()).collect(), spaces: spaces.iter().map(|s| s.to_string()).collect(), gb, ..Default::default() }
    }

    #[test]
    fn each_tower_hears_of_its_own_sessions_folders() {
        let all = [
            place("/w/shop/target", &["t5 checkout", "t9 fix login"], &["Shop"], Some(31.24)),
            place("/w/shop-b/target", &[], &["Shop"], Some(7.7)),
            Place { temporary: true, ..place("/tmp/s/1/scratchpad", &["t5 checkout"], &["Shop"], Some(2.0)) },
            place("/w/shop/web/.next", &["t5 checkout"], &["Shop"], Some(0.2)),
            place("/w/menu/target", &["t7 menu"], &["Menu"], Some(4.0)),
            place("/w/docs/dist", &["t8 docs"], &["Docs"], None),
            place("/w/small/dist", &["t4 small"], &["Small"], Some(0.1)),
            place("/w/both/target", &["t5 checkout", "t7 menu"], &["Shop", "Menu"], Some(1.0)),
        ];
        let all: Vec<Place> = all.into_iter().map(|p| if p.whose.is_empty() { Place { hint: "no session's working folder; its branch is cart, of a PR of t9 fix login".into(), ..p } } else { p }).collect();
        // Shop and Small have a tower of their own.
        let own = |s: &str| ["Shop", "Small"].contains(&s).then(|| s.to_string());
        let n = notes(&all, &own, 18.42, &L);
        assert_eq!(n.iter().map(|(to, _)| to.as_deref()).collect::<Vec<_>>(), [None, Some("Shop")], "Small's has nothing big");
        let shop = &n[1].1;
        assert!(shop.starts_with("[disk] The Mac's disk has 18.4 GB left, under 20. The biggest build and temporary folders of the sessions of \"Shop\":\n- 31.2 GB in /w/shop/target (build): t5 checkout, t9 fix login\n- 7.7 GB in /w/shop-b/target (build): no session's working folder; its branch is cart, of a PR of t9 fix login\n- 2.0 GB in /tmp/s/1/scratchpad (temporary files): t5 checkout\n- 1.0 GB in /w/both/target"), "{shop}");
        assert!(!shop.contains(".next") && !shop.contains("/w/menu/") && shop.contains("Under 10 GB no session"), "{shop}");
        // The others in one note of the main tower's, with what took too long.
        let main = &n[0].1;
        assert!(main.contains("- 4.0 GB in /w/menu/target (build): t7 menu") && main.contains("Not measured in time: /w/docs/dist (build): t8 docs."), "{main}");
        assert!(crate::brain::is_note_prompt(shop), "a note turn: nothing of it is said to the user");
        assert_eq!(crate::brain::note_session(shop), None, "about none of the sessions it names");
        let none = notes(&[place("/w/small/dist", &["t4 small"], &["Small"], Some(0.1))], &own, 18.42, &L);
        assert!(none.len() == 1 && none[0].0.is_none() && none[0].1.contains("is over 1 GB: the room went elsewhere"), "{none:?}");
        assert_eq!(for_card(&all).len(), 3);
    }

    #[test]
    fn the_folders_found_are_those_builds_made_and_whose_they_are() {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tower-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("shop");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let o = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), "/target\n.next\ndist\n").unwrap();
        // `build/` is the shop's own source: git doesn't ignore it.
        for d in ["build", "web/src", "docs"] {
            std::fs::create_dir_all(repo.join(d)).unwrap();
            std::fs::write(repo.join(d).join("a.txt"), "x").unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "a"]);
        let cart = base.join("shop-cart");
        git(&repo, &["worktree", "add", "-q", "-b", "cart", cart.to_str().unwrap()]);
        git(&repo, &["remote", "add", "origin", "https://github.com/acme/shop.git"]);
        // A worktree inside the repo is a checkout of its own.
        let inner = repo.join("trees/menu");
        git(&repo, &["worktree", "add", "-q", "-b", "menu", inner.to_str().unwrap()]);
        // Two the tower made, for a space that is still there and for one that is gone.
        let (docs, gone) = (base.join(".tower-worktrees/docs/shop"), base.join(".tower-worktrees/old/shop"));
        git(&repo, &["worktree", "add", "-q", "-b", "docs/shop", docs.to_str().unwrap()]);
        git(&repo, &["worktree", "add", "-q", "--detach", gone.to_str().unwrap()]);
        for d in [repo.join("target"), repo.join("web/.next"), cart.join("target"), inner.join("dist"), docs.join("target"), gone.join("target"), repo.join("node_modules/x/dist")] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("big"), vec![1u8; 300 * 1024]).unwrap();
        }
        let scratch = base.join("s/1/scratchpad");
        std::fs::create_dir_all(&scratch).unwrap();
        let w = |a: &str, n: &str, cwd: &Path, scratch: Option<&Path>| Working { address: a.into(), name: n.into(), space: Some("Shop".into()), cwd: cwd.display().to_string(), scratch: scratch.map(|s| s.display().to_string()) };
        let sessions = [w("t5", "checkout", &repo.join("web"), Some(&scratch)), w("t9", "", &repo, None), w("t8", "docs", &base, None)];
        let until = Instant::now() + Duration::from_secs(60);
        let knows = Knows { pr_of: &|repo, b| (repo == "acme/shop" && ["cart", "menu"].contains(&b)).then(|| if b == "cart" { "t9" } else { "t77" }.to_string()), space_in: &|f| (f == "docs").then(|| "Docs".to_string()) };
        let mut found = places(&sessions, &knows, until);
        measure(&mut found, until);
        let mut seen: Vec<(String, String, bool)> = found.iter().map(|p| (p.path.strip_prefix(&base).unwrap().display().to_string(), if p.whose.is_empty() { p.hint.clone() } else { p.whose.join(", ") }, p.gb.is_some_and(|g| g > 0.0002))).collect();
        seen.sort();
        let row = |p: &str, w: &str, measured: bool| (p.to_string(), w.to_string(), measured);
        assert_eq!(
            seen,
            [
                row(".tower-worktrees/docs/shop/target", "a worktree of the space \"Docs\", no session works in it; its branch is docs/shop", true),
                row(".tower-worktrees/old/shop/target", "a worktree of a space that is gone (old)", true),
                row("s/1/scratchpad", "t5 checkout", false),
                row("shop-cart/target", "no session's working folder; its branch is cart, of a PR of t9", true),
                row("shop/target", "t5 checkout, t9", true),
                row("shop/trees/menu/dist", "no session's working folder; its branch is menu", true),
                row("shop/web/.next", "t5 checkout, t9", true),
            ]
        );
        // Who hears of it: the space it was made for, else the only one that works in that repo.
        let hears = |p: &str| found.iter().find(|x| x.path == base.join(p)).unwrap().spaces.iter().cloned().collect::<Vec<_>>();
        assert_eq!((hears(".tower-worktrees/docs/shop/target"), hears(".tower-worktrees/old/shop/target"), hears("shop/trees/menu/dist")), (vec!["Docs".to_string()], vec![], vec!["Shop".to_string()]));
        // Two spaces in one repo: a folder nobody works in goes to neither, but to the main tower.
        let two = [sessions[0].clone(), Working { space: Some("Menu".into()), ..sessions[1].clone() }];
        let shared = places(&two, &knows, until);
        let of = |p: &str| shared.iter().find(|x| x.path == base.join(p)).unwrap().spaces.len();
        assert_eq!((of("shop/target"), of("shop/trees/menu/dist"), of("shop-cart/target")), (2, 0, 1));
        // No time left: nothing is walked, and none counts as measured.
        let mut late = found.clone();
        late.iter_mut().for_each(|p| p.gb = None);
        measure(&mut late, Instant::now());
        assert!(late.iter().all(|p| p.gb.is_none()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_room_is_read_from_the_disk_itself() {
        let dir = std::env::temp_dir();
        let (a, b) = (free_at(&dir).unwrap(), {
            let o = Command::new("df").arg("-k").arg(&dir).output().unwrap();
            let t = String::from_utf8_lossy(&o.stdout).into_owned();
            t.lines().last().unwrap().split_whitespace().nth(3).unwrap().parse::<f64>().unwrap() / (1024.0 * 1024.0)
        });
        // (Others build meanwhile.)
        assert!((a - b).abs() < 3.0, "{a} and df's {b}");
        assert_eq!(free_at(Path::new("/no/such/folder")), None);
        let f = dir.join(format!("tower-disk-left-{}", std::process::id()));
        std::fs::write(&f, "8.5\n").unwrap();
        assert_eq!((given(" 12.25 "), given(&format!("@{}", f.display())), given("@/no/such/file"), given("lots")), (Some(12.25), Some(8.5), None, None));
        let _ = std::fs::remove_file(&f);
    }
}
