//! The files the user's word is kept in, watched while one can't be read
//! (`crate::kept`): what the spaces are for and which are closed
//! (`spaces.json`), the PRs with their stops (`prs.json`), and the reviews
//! (`reviews.json`).
//!
//! - **What depends on it waits** meanwhile, each in its own place: no space
//!   moves or closes, no PR is taken in or merged by the tower, no review
//!   begins or ends. A command that needs it says so.
//! - **It is tried again** every `EVERY`. Once it reads, all goes on, and
//!   what came meanwhile is taken up.
//! - **One card** per file after `TELL_AFTER_MS`: which file, why, and what
//!   waits. It closes by itself once the file reads. Answered with "wait"
//!   or dismissed, it isn't raised again until the file has read once.
//! - **"Go on without it"** is the user's alone, and never suggested: the
//!   file is put aside whole under another name, never deleted, and a new
//!   one begins.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use super::decisions::Decisions;
use super::reviews::Reviews;
use crate::failover::Card;
use crate::prs::Prs;

/// How often a file that can't be read is tried again.
pub const EVERY: Duration = Duration::from_secs(5);
/// A file is unread this long before the user is told.
pub const TELL_AFTER_MS: u64 = 60_000;
/// The card's options: go on waiting, or go on without the file.
pub const WAIT: &str = "unread:wait";
pub const WITHOUT: &str = "unread:without";

/// One of the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    Spaces,
    Prs,
    Reviews,
}

impl Kept {
    pub const ALL: [Kept; 3] = [Kept::Spaces, Kept::Prs, Kept::Reviews];

    /// In its card's key (`decisions::UNREAD_KEY`).
    pub fn word(self) -> &'static str {
        match self {
            Kept::Spaces => "spaces",
            Kept::Prs => "prs",
            Kept::Reviews => "reviews",
        }
    }

    pub fn of(word: &str) -> Option<Kept> {
        Kept::ALL.into_iter().find(|k| k.word() == word)
    }

    /// What is kept in it.
    fn what(self) -> &'static str {
        match self {
            Kept::Spaces => "your spaces",
            Kept::Prs => "its pull requests",
            Kept::Reviews => "its reviews",
        }
    }

    /// What waits while it can't be read.
    fn waits(self) -> &'static str {
        match self {
            Kept::Spaces => "no space opens, closes or changes by itself, and a goal, a mute or a focus you set isn't taken",
            Kept::Prs => "no pull request is taken in, shown or merged by the tower, and no space counts as finished",
            Kept::Reviews => "no review begins, ends or agrees, and no new pull request is taken in",
        }
    }

    /// What going on without it means.
    fn without(self) -> &'static str {
        match self {
            Kept::Spaces => "the goals are gone from the tower, and so is which spaces are closed, kept or muted",
            Kept::Prs => "your stops and what was reported on each are gone from the tower; the open ones of the last day and those with a review are found again, and each is yours to merge",
            Kept::Reviews => "the open pull requests lose their review and are yours to merge; new ones get a reviewer",
        }
    }
}

/// The card: which file, since when and why, what waits.
pub fn card(kept: Kept, path: &std::path::Path, since: &str, why: &str) -> Card {
    Card {
        title: format!("The tower can't read its file of {}", kept.what()),
        detail: format!(
            "Until it can, {}. Nothing is written over it. {} can't be read since {since}: {why}. This card closes by itself once it reads.",
            kept.waits(),
            path.display()
        ),
        options: vec![
            ("Wait for it".into(), "you see to the file; it is tried every few seconds".into(), WAIT.into(), false),
            ("Go on without it".into(), format!("it is put aside, not deleted, and a new one begins: {}", kept.without()), WITHOUT.into(), false),
        ],
    }
}

/// What a file's card should be, after a look.
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    Card { since_ms: u64, why: String },
    /// No card: an open one stops.
    None,
    /// As it is.
    Leave,
}

/// One file's looks so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Watch {
    /// Since when it can't be read, and why at first.
    since: Option<(u64, String)>,
    /// Its card was up: answered or dismissed, it isn't raised again until the file has read once.
    raised: bool,
}

impl Watch {
    /// After a look: `unread`, why it can't be read (None: it reads);
    /// `open`, whether its card is open now.
    pub fn step(&mut self, unread: Option<String>, open: bool, now: u64) -> Want {
        let Some(why) = unread else {
            *self = Watch::default();
            return Want::None;
        };
        let (since_ms, why) = self.since.get_or_insert((now, why)).clone();
        if now.saturating_sub(since_ms) < TELL_AFTER_MS || self.raised && !open {
            return Want::Leave;
        }
        self.raised = true;
        Want::Card { since_ms, why }
    }
}

/// What the watch looks after.
#[derive(Clone)]
pub struct Files {
    pub ui: PathBuf,
    pub prs: Prs,
    pub reviews: Reviews,
    pub decisions: Decisions,
    /// The merge cards as the PRs are, once they are known.
    pub known: std::sync::Arc<dyn Fn() + Send + Sync>,
}

static RUNNING: OnceLock<Files> = OnceLock::new();

/// "Go on without it", for the file `word` names: what was done, for the answer.
pub fn go_on_without(word: &str) -> anyhow::Result<String> {
    let files = RUNNING.get().ok_or_else(|| anyhow::anyhow!("the tower is still starting"))?;
    files.go_on_without(Kept::of(word).ok_or_else(|| anyhow::anyhow!("the tower keeps no file called {word}"))?)
}

impl Files {
    pub fn path(&self, kept: Kept) -> PathBuf {
        match kept {
            Kept::Spaces => crate::spaces::path_in(&self.ui),
            Kept::Prs => self.prs.path().to_path_buf(),
            Kept::Reviews => self.reviews.path().to_path_buf(),
        }
    }

    /// Why `kept` can't be read now, tried again (None: it reads).
    fn unread(&self, kept: Kept) -> Option<String> {
        match kept {
            Kept::Spaces => crate::spaces::read_in(&self.ui).err(),
            Kept::Prs => {
                if self.prs.read_again() {
                    self.reviews.tell_prs();
                    (self.known)();
                }
                self.prs.unread()
            }
            Kept::Reviews => {
                self.reviews.read_again();
                self.reviews.unread()
            }
        }
    }

    /// One look at the three, their cards raised, kept or stopped; then what was kept back meanwhile.
    pub fn look(&self, watches: &mut [Watch; 3], now: u64) {
        for (kept, watch) in Kept::ALL.into_iter().zip(watches) {
            let unread = self.unread(kept);
            let (was, open) = (watch.since.is_some(), self.decisions.unread_card_open(kept.word()));
            match watch.step(unread, open, now) {
                Want::Card { since_ms, why } => {
                    let card = card(kept, &self.path(kept), &crate::failover::when(since_ms, now), &why);
                    if let Some((id, _)) = self.decisions.offer_unread(kept.word(), Some(card))
                        && !open
                    {
                        eprintln!("[unread] {id}: {} can't be read ({why}): the user is told", self.path(kept).display());
                    }
                }
                Want::None => {
                    if was {
                        eprintln!("[unread] {} reads again", self.path(kept).display());
                    }
                    if open {
                        self.decisions.offer_unread(kept.word(), None);
                    }
                }
                Want::Leave => {}
            }
        }
        self.decisions.save_again();
        self.prs.save_again();
        // (Their file has all of it by now, and with it what only the cards' file kept until then.)
        if (self.decisions.holds_lost() || !self.decisions.marks_owed().is_empty()) && self.prs.saved() {
            (self.known)();
        }
        self.reviews.save_again();
        self.prs.take_missed();
    }

    pub fn go_on_without(&self, kept: Kept) -> anyhow::Result<String> {
        let path = self.path(kept);
        let aside = match kept {
            Kept::Spaces => crate::spaces::go_on_without(&self.ui),
            Kept::Prs => self.prs.go_on_without(),
            Kept::Reviews => self.reviews.go_on_without(),
        };
        let aside = aside.map_err(|e| anyhow::anyhow!("{} couldn't be put aside ({e}), so nothing was changed", path.display()))?;
        if kept == Kept::Prs {
            self.reviews.name_prs();
            self.reviews.tell_prs();
            (self.known)();
        }
        Ok(match aside {
            Some(to) => {
                eprintln!("[unread] the user goes on without {}: put aside as {}", path.display(), to.display());
                format!("{} is put aside as {}, and a new one begins.", path.display(), to.display())
            }
            None => format!("{} reads again by now: it stands, and nothing was put aside.", path.display()),
        })
    }
}

/// Looks every `EVERY`, from now on.
pub fn start(files: Files) {
    let _ = RUNNING.set(files.clone());
    let spawned = std::thread::Builder::new().name("unread".into()).spawn(move || {
        let mut watches: [Watch; 3] = Default::default();
        loop {
            files.look(&mut watches, crate::history::now_ms());
            std::thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        eprintln!("[unread] couldn't start: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::{Shared, State};
    use crate::kept::tests::{mend, spoil};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_file_is_told_after_a_minute_once_until_it_reads() {
        let mut w = Watch::default();
        let why = || Some("it is empty".to_string());
        let card = Want::Card { since_ms: 1_000, why: "it is empty".into() };
        assert_eq!(w.step(None, false, 0), Want::None);
        assert_eq!(w.step(why(), false, 1_000), Want::Leave);
        assert_eq!(w.step(why(), false, 1_000 + TELL_AFTER_MS - 1), Want::Leave);
        assert_eq!(w.step(why(), false, 1_000 + TELL_AFTER_MS), card);
        // Open: kept as it says, also when it is unread for another reason by now.
        assert_eq!(w.step(Some("permission denied".into()), true, 90_000), card);
        // Answered or dismissed: not again, until it has read once.
        assert_eq!(w.step(why(), false, 95_000), Want::Leave);
        assert_eq!(w.step(why(), false, 900_000), Want::Leave);
        assert_eq!(w.step(None, false, 900_005), Want::None);
        assert_eq!(w.step(why(), false, 901_000), Want::Leave);
        assert_eq!(w.step(why(), false, 901_000 + TELL_AFTER_MS), Want::Card { since_ms: 901_000, why: "it is empty".into() });
        // One still up from before a restart is left alone for that minute, and stops when it reads.
        let mut w = Watch::default();
        assert_eq!((w.step(why(), true, 0), w.step(None, true, 5_000)), (Want::Leave, Want::None));
    }

    #[test]
    fn each_card_says_what_waits_and_what_going_on_costs() {
        for (kept, waits, costs) in [(Kept::Spaces, "no space opens, closes", "the goals are gone"), (Kept::Prs, "merged by the tower", "your stops"), (Kept::Reviews, "no review begins", "yours to merge")] {
            assert_eq!(Kept::of(kept.word()), Some(kept));
            let c = card(kept, std::path::Path::new("/s/x.json"), "08:10", "it is empty");
            assert!(c.detail.contains(waits) && c.detail.contains("Nothing is written over it. /s/x.json can't be read since 08:10: it is empty."), "{}", c.detail);
            assert!(c.options[1].1.contains(costs) && c.options[1].1.contains("not deleted"), "{:?}", c.options);
            assert!(c.options.iter().all(|o| !o.3), "neither is suggested");
        }
        assert_eq!(Kept::of("agenda"), None);
    }

    /// The files kept under `dir`, and how often the cards were looked at (`look`).
    fn files(dir: &std::path::Path, decisions: Decisions, look: impl Fn(&Decisions, &Prs) + Send + Sync + 'static) -> (Files, Arc<AtomicU32>) {
        let prs = Prs::at(dir.join("ui/prs.json"), "/usr/bin/false".into());
        let hands = crate::daemon::reviews::Real { sendq: crate::daemon::sendq::SendQueue::at(dir.join("queue.json")), decisions: decisions.clone(), watches: Default::default() };
        let reviews = Reviews::at(dir.join("reviews.json"), dir.join("own"), prs.clone(), None, Arc::new(hands));
        let known: Arc<AtomicU32> = Arc::default();
        let (k, d, p) = (known.clone(), decisions.clone(), prs.clone());
        let known_now = move || {
            k.fetch_add(1, Ordering::SeqCst);
            look(&d, &p);
        };
        (Files { ui: dir.join("ui"), prs, reviews, decisions, known: Arc::new(known_now) }, known)
    }

    /// Which merges are on hold is lost, and the PRs' file can't be written with that. Once it can, the watch has it
    /// written, and that is the end of it: the cards are looked at once.
    #[test]
    fn lost_holds_are_settled_as_the_prs_can_be_written_again() {
        let dir = std::env::temp_dir().join(format!("tower-unread-lost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        let file = dir.join("ui/prs.json");
        std::fs::write(&file, br#"{"prs": [{"repo": "acme/shop", "number": 7, "state": "open"}]}"#).unwrap();
        std::fs::write(dir.join("decisions.json"), "{\"open\": [{").unwrap();
        let decisions = Decisions::at(Shared::new(State::new("off", "test", "test")), dir.join("decisions.json"));
        let (files, known) = files(&dir, decisions, |d, p| crate::daemon::sync_merges_as(d, p, true));
        let mut w: [Watch; 3] = Default::default();
        // (No file is moved onto a folder.)
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        crate::daemon::sync_merges_as(&files.decisions, &files.prs, true);
        files.look(&mut w, 0);
        assert_eq!((files.decisions.holds_lost(), known.load(Ordering::SeqCst)), (true, 0));
        std::fs::remove_dir(&file).unwrap();
        files.look(&mut w, 5_000);
        files.look(&mut w, 10_000);
        assert_eq!((files.decisions.holds_lost(), known.load(Ordering::SeqCst)), (false, 1));
        assert!(Prs::at(file, "/usr/bin/false".into()).get("acme/shop#7").unwrap().held_unknown);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same of a hold that only the cards' file has, long after its card let go of it.
    #[test]
    fn a_hold_the_prs_file_lacks_is_written_there_as_soon_as_it_can_be() {
        let dir = std::env::temp_dir().join(format!("tower-unread-owed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        let file = dir.join("ui/prs.json");
        std::fs::write(&file, br#"{"prs": [{"repo": "acme/shop", "number": 7, "state": "open"}]}"#).unwrap();
        let decisions = Decisions::at(Shared::new(State::new("off", "test", "test")), dir.join("decisions.json"));
        let (files, known) = files(&dir, decisions, |d, p| crate::daemon::sync_merges_as(d, p, true));
        let (mut w, k): ([Watch; 3], _) = (Default::default(), ["acme/shop#7".to_string()]);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        files.prs.hold_merging(&k, 5);
        files.decisions.owe_marks(&k, 5, false);
        files.decisions.owe_marks(&k, 4, true);
        files.look(&mut w, 0);
        assert_eq!((files.decisions.marks_owed()[&k[0]].since_ms, known.load(Ordering::SeqCst)), (5, 0));
        std::fs::remove_dir(&file).unwrap();
        files.look(&mut w, 5_000);
        files.look(&mut w, 10_000);
        assert_eq!((files.decisions.marks_owed().len(), known.load(Ordering::SeqCst)), (0, 1));
        assert_eq!(Prs::at(file, "/usr/bin/false".into()).get("acme/shop#7").unwrap().held_ms, Some(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cards couldn't be written, and nothing on them changes since: they are in their file all the same as soon as
    /// that can be, with a hold on a PR nobody knows yet.
    #[test]
    fn cards_no_file_had_are_written_as_soon_as_they_can_be() {
        let dir = std::env::temp_dir().join(format!("tower-unread-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        let (file, k) = (dir.join("decisions.json"), "acme/shop#8");
        let at = || Decisions::at(Shared::new(State::new("off", "test", "test")), dir.join("decisions.json"));
        let (files, _) = files(&dir, at(), |_, _| {});
        let mut w: [Watch; 3] = Default::default();
        // (No file is moved onto a folder.)
        std::fs::create_dir(&file).unwrap();
        files.decisions.hold_ahead(k, "not yet", "cli");
        files.look(&mut w, 0);
        assert!(files.decisions.list(None, false)["unkept"].is_string());
        std::fs::remove_dir(&file).unwrap();
        files.look(&mut w, 5_000);
        assert!(files.decisions.list(None, false)["unkept"].is_null());
        assert!(at().ahead(k).is_some_and(|a| a.reason == "not yet"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The three files unread as the tower starts, then watched: a card each
    /// after a minute, gone once each reads; the PRs' cards are looked at then.
    #[test]
    fn the_watch_tells_waits_and_takes_up_again() {
        let dir = std::env::temp_dir().join(format!("tower-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ui = dir.join("ui");
        std::fs::create_dir_all(&ui).unwrap();
        let paths = [ui.join("spaces.json"), ui.join("prs.json"), dir.join("reviews.json")];
        let good: [&[u8]; 3] = [br#"{"agendas": {"Shop": "Ship it"}}"#, br#"{"prs": []}"#, br#"{"reviews": []}"#];
        for (p, g) in paths.iter().zip(good) {
            std::fs::write(p, g).unwrap();
            spoil(p, "cut off");
        }
        let decisions = Decisions::new(Shared::new(State::new("off", "test", "test")));
        let (files, known) = files(&dir, decisions, |_, _| ());
        let mut w: [Watch; 3] = Default::default();
        let open = || Kept::ALL.map(|k| files.decisions.unread_card_open(k.word()));
        files.look(&mut w, 0);
        files.look(&mut w, TELL_AFTER_MS - 1);
        assert_eq!(open(), [false; 3]);
        files.look(&mut w, TELL_AFTER_MS);
        files.look(&mut w, TELL_AFTER_MS + 5_000);
        assert_eq!((open(), known.load(Ordering::SeqCst)), ([true; 3], 0));
        // One reads again: its card goes, the others' stay.
        mend(&paths[1], good[1]);
        files.look(&mut w, TELL_AFTER_MS + 10_000);
        assert_eq!((open(), known.load(Ordering::SeqCst)), ([true, false, true], 1));
        // The user goes on without one, and the other reads by then.
        let said = files.go_on_without(Kept::Reviews).unwrap();
        assert!(said.contains("is put aside as") && files.reviews.unread().is_none() && !paths[2].exists(), "{said}");
        mend(&paths[0], good[0]);
        assert!(files.go_on_without(Kept::Spaces).unwrap().contains("it stands, and nothing was put aside"));
        files.look(&mut w, TELL_AFTER_MS + 15_000);
        assert_eq!((open(), w), ([false; 3], Default::default()));
        // Not put aside: said, and nothing is begun.
        assert!(go_on_without("prs").unwrap_err().to_string().contains("still starting"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
