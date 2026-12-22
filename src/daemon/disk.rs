//! The disk the tower's state lies on, looked at every minute
//! (`crate::disk`): one note to each space's tower when it gets tight, one
//! card for the user when it is almost full. Both once per stretch of little
//! room, over a restart of the daemon too (`disk.json`).

use crate::disk::{Knows, Limits, Place, Stretch, Working, card, for_card, notes};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_secs(60);
const FIRST_CHECK: Duration = Duration::from_secs(40);

/// What a look needs of the rest of the tower.
trait World {
    /// The folders, measured (walked only when something is due).
    fn measured(&self) -> Vec<Place>;
    /// The space whose own tower takes what is about `space` (None: the main one).
    fn tower(&self, space: &str) -> Option<String>;
    /// The PRs that wait for their reviewer because of the disk, once one has waited `crate::disk::LATE_MS` (else 0).
    fn late_reviews(&self) -> usize;
    /// Whether a tower took it.
    fn tell(&self, space: Option<&str>, text: &str) -> bool;
}

struct Real;

impl World for Real {
    fn measured(&self) -> Vec<Place> {
        let until = Instant::now() + crate::disk::MEASURE_LIMIT;
        let hooks = super::sessions::registry().all();
        let sessions: Vec<Working> = crate::hc::list_on(None)
            .unwrap_or_default()
            .iter()
            .filter(|t| crate::hc::agent_app(t).is_some() && t["state"].as_str().is_none_or(|s| s == "live"))
            .filter_map(|t| {
                let address = t["address"].as_str()?.to_string();
                let transcript = hooks.iter().find(|h| h.terminal == address).map(|h| h.transcript.clone()).filter(|p| !p.is_empty() && Instant::now() < until);
                Some(Working {
                    name: crate::hc::spoken_name(t),
                    space: crate::spaces::space_of(t),
                    cwd: t["cwd"].as_str().unwrap_or("").to_string(),
                    scratch: transcript.and_then(|p| crate::calls::own(Path::new(&p), None).scratch),
                    address,
                })
            })
            .collect();
        let prs = crate::prs::load_from(&crate::config::ui_dir());
        let pr_of = |repo: &str, branch: &str| prs.values().filter(|p| p.head == branch && p.repo.eq_ignore_ascii_case(repo) && !p.session.is_empty()).max_by_key(|p| p.found_ms).map(|p| p.session.clone());
        let named: Vec<String> = crate::spaces::load().missions.into_keys().chain(sessions.iter().filter_map(|s| s.space.clone())).collect();
        let space_in = |folder: &str| named.iter().find(|s| crate::worktrees::folders(s).iter().any(|f| f == folder)).cloned();
        let mut places = crate::disk::places(&sessions, &Knows { pr_of: &pr_of, space_in: &space_in }, until);
        crate::disk::measure(&mut places, until);
        places
    }

    fn tower(&self, space: &str) -> Option<String> {
        super::brains::target(Some(space)).space
    }

    fn late_reviews(&self) -> usize {
        super::reviews::running().map_or(0, |r| r.late_for_the_disk(crate::history::now_ms()))
    }

    fn tell(&self, space: Option<&str>, text: &str) -> bool {
        super::brains::note(space, text, true).inspect_err(|e| eprintln!("[disk] no tower could take the note{} ({e:#}): again at the next look", space.map(|s| format!(" for {s}")).unwrap_or_default())).is_ok()
    }
}

/// Looks every `CHECK_EVERY` (not in a test daemon).
pub fn start(decisions: super::decisions::Decisions) {
    if super::watch::test_daemon() {
        return;
    }
    let _ = std::thread::Builder::new().name("disk-watch".into()).spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        let file = crate::config::state_dir().join("disk.json");
        let mut watch = Watch::open(file);
        loop {
            watch.look(crate::disk::free(), &Limits::now(), &decisions, &Real);
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

struct Watch {
    now: Stretch,
    file: PathBuf,
}

impl Watch {
    fn open(file: PathBuf) -> Watch {
        let now = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Watch { now, file }
    }

    fn look(&mut self, free: Option<f64>, l: &Limits, decisions: &super::decisions::Decisions, w: &dyn World) {
        let was = self.now.clone();
        let at = || {
            let now = crate::history::now_ms();
            crate::failover::when(now, now)
        };
        let due = self.now.step(free, l, decisions.disk_card_open(), w.late_reviews(), at);
        let left = free.unwrap_or_default();
        if due.over {
            eprintln!("[disk] {left:.1} GB left: the card stops");
            decisions.offer_disk(None);
        }
        // The card first, as it is; the folders come into it once they are measured.
        if due.card && let Some(said) = &self.now.card {
            eprintln!("[disk] {left:.1} GB left, under {}: the user is told ({} PRs wait for their review)", said.under, said.reviews);
            decisions.offer_disk(Some(card(said)));
        }
        if due.words && let Some(said) = &self.now.card {
            decisions.offer_disk(Some(card(said)));
        }
        // Kept before the walk: a daemon that ends in it tells nobody twice.
        self.keep(&was);
        if !due.note && !due.card {
            return self.send(w);
        }
        let before = self.now.clone();
        let places = w.measured();
        if due.note {
            self.now.unsent = notes(&places, &|s| w.tower(s), left, l);
            eprintln!("[disk] {left:.1} GB left, under {}: a note for {} of the towers", l.note, self.now.unsent.len());
        }
        if due.card
            && let Some(said) = self.now.card.as_mut()
        {
            said.biggest = for_card(&places);
            // (Not if the user took it in meanwhile: that would raise it again.)
            if decisions.disk_card_open() {
                decisions.offer_disk(Some(card(said)));
            }
        }
        self.keep(&before);
        self.send(w);
    }

    /// Hands out the notes that wait: one no tower takes now waits for the next look.
    fn send(&mut self, w: &dyn World) {
        let was = self.now.clone();
        self.now.unsent.retain(|(space, text)| !w.tell(space.as_deref(), text));
        self.keep(&was);
    }

    fn keep(&self, was: &Stretch) {
        if self.now != *was
            && let Ok(text) = serde_json::to_string_pretty(&self.now)
            && let Err(e) = crate::save::whole(&self.file, text)
        {
            eprintln!("[disk] {}: {e}", self.file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        walks: RefCell<usize>,
        /// No tower can take a note now.
        blocked: RefCell<bool>,
        late: RefCell<usize>,
        told: RefCell<Vec<(Option<String>, String)>>,
    }

    impl World for Fake {
        fn measured(&self) -> Vec<Place> {
            *self.walks.borrow_mut() += 1;
            let place = |path: &str, who: &str, space: &str, gb: f64| Place { path: path.into(), whose: vec![who.into()], spaces: [space.to_string()].into(), gb: Some(gb), ..Default::default() };
            vec![place("/w/shop/target", "t5 checkout", "Shop", 31.0), place("/w/menu/target", "t7 menu", "Menu", 4.0)]
        }
        fn tower(&self, space: &str) -> Option<String> {
            (space == "Shop").then(|| space.to_string())
        }
        fn late_reviews(&self) -> usize {
            *self.late.borrow()
        }
        fn tell(&self, space: Option<&str>, text: &str) -> bool {
            if *self.blocked.borrow() {
                return false;
            }
            self.told.borrow_mut().push((space.map(String::from), text.to_string()));
            true
        }
    }

    #[test]
    fn a_disk_that_fills_up_tells_each_tower_once_and_the_user_once() {
        let dir = std::env::temp_dir().join(format!("tower-disk-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let (l, w, file) = (Limits { note: 20, hold: 10, card: 5 }, Fake::default(), dir.join("disk.json"));
        let mut watch = Watch::open(file.clone());
        let count = || decisions.list(None, false)["count"].clone();

        // Room enough: nothing is walked, nothing is kept.
        watch.look(Some(60.0), &l, &decisions, &w);
        assert_eq!((*w.walks.borrow(), file.exists()), (0, false));
        // Under 20: a note to Shop's own tower, one to the main tower for the rest. Once.
        for free in [19.0, 18.0, 21.0, 19.0] {
            watch.look(Some(free), &l, &decisions, &w);
        }
        assert_eq!(*w.walks.borrow(), 1);
        assert_eq!(w.told.borrow().iter().map(|(s, _)| s.as_deref()).collect::<Vec<_>>(), [None, Some("Shop")]);
        assert_eq!(count(), 0, "nothing for the user yet");

        // Under 5: one card, with the folders. A restarted daemon raises no second one.
        watch.look(Some(4.6), &l, &decisions, &w);
        assert_eq!((count(), *w.walks.borrow(), w.told.borrow().len()), (1.into(), 2, 2));
        let list = decisions.list(None, false);
        let id = list["decisions"][0]["id"].as_str().unwrap().to_string();
        let d = decisions.get(&id).unwrap();
        assert_eq!((d.kind, d.why.as_str(), d.title.as_str()), (crate::decisions::Kind::Choice, crate::decisions::DISK_WHY, "The Mac's disk is almost full: under 5 GB left"));
        assert!(d.detail.contains("it had 4.6 GB left") && d.detail.contains("31.0 GB in /w/shop/target (build): t5 checkout"), "{}", d.detail);
        assert_eq!(crate::decisions::rule_for(d.kind, &d.why, &d.title, None, "Noted"), None, "never made a rule");
        let mut again = Watch::open(file.clone());
        for free in [4.2, 4.9, 5.1] {
            again.look(Some(free), &l, &decisions, &w);
        }
        assert_eq!((count(), decisions.get(&id).unwrap().detail == d.detail, *w.walks.borrow()), (1.into(), true, 2), "the same card in the same words");

        // Room again: it stops by itself.
        again.look(Some(6.0), &l, &decisions, &w);
        assert!(decisions.get(&id).unwrap().closed_ms.is_some());
        assert_eq!((count(), w.told.borrow().len()), (0.into(), 2), "still under 20: the towers know");

        // Taken in by the user: not raised again in this stretch, over a restart too.
        again.look(Some(4.0), &l, &decisions, &w);
        let second = decisions.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
        let d = decisions.get(&second).unwrap();
        assert!(matches!(crate::decisions::act(&d, &serde_json::json!({ "choice": 0 }), true).unwrap(), crate::decisions::Act::Noted { .. }));
        decisions.answered(&second, "Noted");
        again.look(Some(3.9), &l, &decisions, &w);
        Watch::open(file.clone()).look(Some(3.8), &l, &decisions, &w);
        assert_eq!(count(), 0);
        // Room for good, then tight once more: a new stretch, told again.
        let mut last = Watch::open(file.clone());
        last.look(Some(40.0), &l, &decisions, &w);
        last.look(Some(15.0), &l, &decisions, &w);
        assert_eq!(w.told.borrow().len(), 4);
        // A disk so full that not even this can be kept: it still tells, and only once.
        let mut full = Watch { now: Stretch::default(), file: file.clone() };
        crate::save::tests::with_room(0, || {
            full.look(Some(19.0), &l, &decisions, &w);
            full.look(Some(19.0), &l, &decisions, &w);
        });
        assert_eq!(w.told.borrow().len(), 6);
        // No tower can take it (each on a question of its own): it waits, over a restart too, and
        // nothing is measured again for it.
        let walks = *w.walks.borrow();
        *w.blocked.borrow_mut() = true;
        last.look(Some(40.0), &l, &decisions, &w);
        last.look(Some(15.0), &l, &decisions, &w);
        assert_eq!((w.told.borrow().len(), last.now.unsent.len()), (6, 2));
        *w.blocked.borrow_mut() = false;
        let mut next = Watch::open(file.clone());
        for _ in 0..2 {
            next.look(Some(15.0), &l, &decisions, &w);
        }
        assert_eq!((w.told.borrow().len(), next.now.unsent.len(), *w.walks.borrow()), (8, 0, walks + 1));
        // PRs wait long for their reviewer: the card comes at 8 GB, and stays one card as that changes.
        *w.late.borrow_mut() = 2;
        for free in [8.0, 7.9] {
            next.look(Some(free), &l, &decisions, &w);
        }
        let id = decisions.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
        assert_eq!((count(), decisions.get(&id).unwrap().title.as_str()), (1.into(), "2 PRs wait for their review: the Mac's disk has under 10 GB left"));
        let d = decisions.get(&id).unwrap();
        assert!(d.detail.contains("31.0 GB in /w/shop/target (build): t5 checkout"));
        assert_eq!(crate::decisions::rule_for(d.kind, &d.why, &d.title, None, "Noted"), None, "never made a rule");
        *w.late.borrow_mut() = 3;
        next.look(Some(7.8), &l, &decisions, &w);
        assert_eq!((count(), decisions.get(&id).unwrap().title.as_str()), (1.into(), "3 PRs wait for their review: the Mac's disk has under 10 GB left"));
        next.look(Some(4.0), &l, &decisions, &w);
        assert_eq!((count(), decisions.get(&id).unwrap().title.as_str()), (1.into(), "The Mac's disk is almost full: under 5 GB left"));
        *w.late.borrow_mut() = 0;
        next.look(Some(9.0), &l, &decisions, &w);
        assert_eq!(count(), 0);
        // Room again before a tower could take it: it is dropped.
        *w.blocked.borrow_mut() = true;
        next.look(Some(40.0), &l, &decisions, &w);
        next.look(Some(15.0), &l, &decisions, &w);
        next.look(Some(40.0), &l, &decisions, &w);
        *w.blocked.borrow_mut() = false;
        next.look(Some(40.0), &l, &decisions, &w);
        assert_eq!(w.told.borrow().len(), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
