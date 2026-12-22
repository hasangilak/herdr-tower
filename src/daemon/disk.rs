//! The disk the tower's state lies on, looked at every minute
//! (`crate::disk`): one note to each space's tower when it gets tight, one
//! card for the user when it is almost full. Both once per stretch of little
//! room, over a restart of the daemon too (`disk.json`).

use crate::disk::{Knows, Limits, Looked, Others, Stretch, Time, Weighed, Working, card, for_card, notes, weights};
use crate::hc::Lookup;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_secs(60);
const FIRST_CHECK: Duration = Duration::from_secs(40);

/// What a look needs of the rest of the tower.
trait World {
    /// The folders, measured (walked only when something is due). `weighed`: what they weighed the last time.
    fn measured(&self, weighed: &BTreeMap<PathBuf, Weighed>) -> Looked;
    /// The space whose own tower takes what is about `space` (None: the main one).
    fn tower(&self, space: &str) -> Option<String>;
    /// The PRs that wait for their reviewer because of the disk, once one has waited `crate::disk::LATE_MS` (else 0).
    fn late_reviews(&self) -> usize;
    /// Whether a tower took it.
    fn tell(&self, space: Option<&str>, text: &str) -> bool;
}

struct Real;

impl World for Real {
    fn measured(&self, weighed: &BTreeMap<PathBuf, Weighed>) -> Looked {
        let time = Time::until(Instant::now() + crate::disk::MEASURE_LIMIT);
        let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
        // (Before the sessions are asked: one that starts meanwhile has none among these.)
        let kept: Vec<PathBuf> = crate::disk::scratchpads(&crate::disk::scratch_root()).iter().map(|p| real(&p.to_string_lossy())).collect();
        let rows = crate::hc::list_on(None).inspect_err(|e| eprintln!("[disk] the sessions couldn't be listed: {e:#}")).ok();
        let hooks = super::sessions::registry().all();
        let scratch = |t: &Value| -> Option<Vec<String>> {
            time.left()?;
            let hook = hooks.iter().find(|h| t["address"] == h.terminal.as_str() && !h.transcript.is_empty()).map(|h| PathBuf::from(&h.transcript));
            // (One the hooks haven't told of: its process says.)
            hook.or_else(|| crate::questions::transcript_path_of(crate::accounts::claude_pid(t)?)).map(|p| crate::calls::scratchpads(&p))
        };
        // (Herdr hanging takes no more than the time there is.)
        let whole = |a: &str| if time.left().is_some() { crate::hc::lookup(a) } else { Lookup::Unreachable("no time is left".into()) };
        let (sessions, all, known) = working(rows.as_deref(), &whole, &scratch);
        // Whose scratchpads are in use: every Claude Code that runs on this Mac, in a terminal of the tower or not.
        let running = crate::accounts::claudes();
        let mut others = Others { sure: known && all && running.is_some(), ..Default::default() };
        for pid in running.iter().flatten() {
            let at = time.left().and_then(|_| crate::questions::transcript_path_of(*pid));
            let of = at.as_deref().map(crate::calls::scratchpads).unwrap_or_default();
            others.copied.extend(at.as_deref().map(crate::calls::copied).unwrap_or_default().iter().map(|p| real(p)));
            others.sure &= !of.is_empty();
            others.running.extend(of.iter().map(|p| real(p)));
        }
        // And those of the sessions a restart lost, that the user can still have back.
        let book = crate::reopen::load_from(&crate::reopen::path()).unwrap_or_default();
        for k in book.sessions.iter().filter(|k| !k.transcript.is_empty()) {
            others.lost.extend(time.left().map(|_| crate::calls::scratchpads(std::path::Path::new(&k.transcript))).unwrap_or_default().iter().map(|p| real(p)));
        }
        let prs = crate::prs::load_from(&crate::config::ui_dir());
        let pr_of = |repo: &str, branch: &str| prs.values().filter(|p| p.head == branch && p.repo.eq_ignore_ascii_case(repo) && !p.session.is_empty()).max_by_key(|p| p.found_ms).map(|p| p.session.clone());
        let named: Vec<String> = crate::spaces::load().missions.into_keys().chain(sessions.iter().filter_map(|s| s.space.clone())).collect();
        let space_in = |folder: &str| named.iter().find(|s| crate::worktrees::folders(s).iter().any(|f| f == folder)).cloned();
        let mut places = crate::disk::places(&sessions, &Knows { pr_of: &pr_of, space_in: &space_in }, &time);
        crate::disk::add_others(&mut places, kept, &sessions, &others);
        // (Short while they were looked for, not while they were measured: those are named.)
        let partly = !all || time.was_short();
        crate::disk::measure(&mut places, &time, weighed);
        Looked { places, partly }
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

/// The sessions that work on this Mac, whether all of them could be told, and
/// whether each Claude Code's scratchpad is known.
/// `rows`: `hc ls` (None: it didn't answer). A row says neither which app a
/// session is nor which space it is in, so each is looked up whole.
/// `scratch`: its scratchpads (None: not known).
fn working(rows: Option<&[Value]>, whole: &dyn Fn(&str) -> Lookup, scratch: &dyn Fn(&Value) -> Option<Vec<String>>) -> (Vec<Working>, bool, bool) {
    let (mut found, mut all, mut known) = (vec![], rows.is_some(), true);
    for row in rows.unwrap_or_default() {
        let Some(address) = row["address"].as_str() else { continue };
        let t = match whole(address) {
            Lookup::Found(t) => t,
            Lookup::Gone => continue,
            Lookup::Unreachable(_) => {
                all = false;
                continue;
            }
        };
        let app = crate::hc::agent_app(&t);
        if app.is_none() || t["state"].as_str().is_some_and(|s| s != "live") {
            continue;
        }
        let scratch = scratch(&t).unwrap_or_default();
        known &= !scratch.is_empty() || app.as_deref() != Some("claude-code");
        found.push(Working {
            address: address.to_string(),
            name: crate::hc::spoken_name(&t),
            space: crate::spaces::space_of(&t),
            cwd: row["cwd"].as_str().unwrap_or("").to_string(),
            scratch,
        });
    }
    (found, all, known)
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
        let looked = w.measured(&self.now.weighed);
        self.now.weighed = weights(&looked.places, &self.now.weighed);
        if due.note {
            self.now.unsent = notes(&looked, &|s| w.tower(s), left, l);
            eprintln!("[disk] {left:.1} GB left, under {}: a note for {} of the towers", l.note, self.now.unsent.len());
        }
        if due.card
            && let Some(said) = self.now.card.as_mut()
        {
            said.biggest = for_card(&looked);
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
    use crate::disk::Place;
    use serde_json::json;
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
        fn measured(&self, _: &BTreeMap<PathBuf, Weighed>) -> Looked {
            *self.walks.borrow_mut() += 1;
            let place = |path: &str, who: &str, space: &str, gb: f64| Place { path: path.into(), whose: vec![who.into()], spaces: [space.to_string()].into(), gb: Some(gb), ..Default::default() };
            Looked { places: vec![place("/w/shop/target", "t5 checkout", "Shop", 31.0), place("/w/menu/target", "t7 menu", "Menu", 4.0)], partly: false }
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

    /// A row of `hc ls` has no app and no space: the sessions are found all the same.
    #[test]
    fn the_sessions_are_found_from_the_rows_herdr_lists() {
        let row = |a: &str, agent: &str, cwd: &str| json!({ "address": a, "agent": agent, "cwd": cwd, "state": "live", "status": "idle", "turn": 3, "where": "Shop / menu" });
        let rows = [row("t5", "claude-code", "/w/shop"), row("t6", "zsh", "/w/shop"), row("t7", "codex", "/w/docs"), row("t8", "claude-code", "/w/shop")];
        let whole = |a: &str| match a {
            "t5" => Lookup::Found(json!({ "address": a, "cwd": "/w/shop", "state": "live", "status": { "app": "claude-code", "state": "idle" }, "labels": { "where": "Shop / menu", "tower.name": "menu" } })),
            "t6" => Lookup::Found(json!({ "address": a, "cwd": "/w/shop", "state": "live", "labels": { "where": "Shop / shell" } })),
            "t7" => Lookup::Found(json!({ "address": a, "cwd": "/w/docs", "state": "live", "status": { "app": "codex", "state": "idle" } })),
            _ => Lookup::Gone,
        };
        let scratch = |t: &Value| (t["address"] == "t5").then(|| vec!["/tmp/s/1/scratchpad".to_string()]);
        let (found, all, known) = working(Some(&rows), &whole, &scratch);
        assert!(all && known, "one that ended meanwhile isn't missing, and Codex has no scratchpad");
        assert!(!working(Some(&rows), &whole, &|_| None).2, "a Claude Code whose scratchpad nobody knows");
        let of = |w: &Working| (w.address.clone(), w.space.clone(), w.cwd.clone(), w.scratch.len());
        assert_eq!(found.iter().map(of).collect::<Vec<_>>(), [("t5".into(), Some("Shop".into()), "/w/shop".into(), 1), ("t7".into(), None, "/w/docs".into(), 0)]);
        assert_eq!(found[0].name, "menu");
        // Herdr doesn't answer, for all or for one: they aren't all of them.
        assert_eq!(working(None, &whole, &scratch), (vec![], false, true));
        assert!(!working(Some(&rows), &|a| if a == "t7" { Lookup::Unreachable("busy".into()) } else { whole(a) }, &scratch).1);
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
