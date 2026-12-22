//! The short words of the cards in front of the user (`crate::gist`), made
//! in the daemon: each open question too long to read at a glance gets its
//! summary, the one waited on most first.
//!
//! One model call at a time, on a thread of its own (a PR's description
//! never holds a question up). A card shows whole sentences of its own
//! until its summary is there; a call that failed is tried again later,
//! three times at most for the same words.

use std::collections::HashMap;
use std::thread;
use std::time::Duration;

use anyhow::Result;

use super::decisions::Decisions;
use crate::decisions::Decision;
use crate::gist::{self, Gist};

/// How often the open cards are looked at.
const EVERY: Duration = Duration::from_secs(2);
/// A summary that failed: tried again after this long, this often at most.
const RETRY_MS: u64 = 60_000;
const TRIES: u32 = 3;

/// Card id → (the words it failed on, tries, not before).
type Failed = HashMap<String, (u64, u32, u64)>;

pub fn start(decisions: Decisions) {
    let spawned = thread::Builder::new().name("gist".into()).spawn(move || {
        let mut failed = Failed::new();
        loop {
            while round(&decisions, &mut failed, crate::history::now_ms(), &gist::make) {}
            thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        eprintln!("[gist] couldn't start: {e:#}");
    }
}

/// The first card that needs its short words now gets them (`make`).
/// Whether one was tried: the queue is read again before the next, so one
/// answered meanwhile costs no call.
fn round(decisions: &Decisions, failed: &mut Failed, now: u64, make: &dyn Fn(&Decision) -> Result<Gist>) -> bool {
    let open = decisions.without_gist();
    failed.retain(|id, _| open.iter().any(|d| &d.id == id));
    let due = |d: &&Decision| failed.get(&d.id).is_none_or(|(of, tries, until)| *of != gist::hash(d) || (*tries < TRIES && *until <= now));
    let Some(d) = open.iter().find(due) else { return false };
    let of = gist::hash(d);
    let started = std::time::Instant::now();
    match make(d) {
        Ok(g) => {
            failed.remove(&d.id);
            let kept = decisions.set_gist(&d.id, g);
            eprintln!("[gist] {} in {} ms{}", d.id, started.elapsed().as_millis(), if kept { "" } else { ": over by then, or it says something else now" });
        }
        Err(e) => {
            let tries = failed.get(&d.id).filter(|f| f.0 == of).map_or(1, |f| f.1 + 1);
            eprintln!("[gist] {}: no summary ({tries} of {TRIES}): {e:#}", d.id);
            failed.insert(d.id.clone(), (of, tries, now + RETRY_MS));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::{Shared, State};
    use crate::decisions::Raise;
    use std::cell::Cell;

    fn shared() -> Shared {
        Shared::new(State::new("ptt", "test", "test"))
    }

    fn raised(d: &Decisions, text: &str, detail: &str) -> String {
        d.raise(Raise { space: Some("shop".into()), text: text.into(), detail: detail.into(), why: "design".into(), ..Default::default() }).0.id
    }

    /// A card that says something else later: "Always do this?", changed in place.
    fn always(d: &Decisions, detail: &str) -> String {
        d.offer_always("mails", crate::failover::Card { title: "Always send both delivery mails?".into(), detail: detail.into(), options: vec![] }).unwrap()
    }

    fn made(d: &Decision) -> Result<Gist> {
        Ok(Gist { ask: "One mail or two?".into(), summary: "Shoppers get one mail instead of two.".into(), of: gist::hash(d) })
    }

    #[test]
    fn a_long_card_gets_its_short_words_once_and_nothing_else_of_it_moves() {
        let d = Decisions::new(shared());
        let long = raised(&d, "Keep both delivery mails?", &"The shop sends two of them now. ".repeat(30));
        raised(&d, "Blue or green?", "Either works.");
        let before = d.get(&long).unwrap();
        let mut failed = Failed::new();
        assert!(round(&d, &mut failed, 1, &made));
        assert!(!round(&d, &mut failed, 2, &|_| panic!("made already, and the short one needs none")));
        let after = d.get(&long).unwrap();
        assert_eq!((after.last_ms, after.count, after.told, after.seen()), (before.last_ms, before.count, before.told, before.seen()), "no update to the card");
        let v = d.list(None, false)["decisions"].as_array().unwrap().iter().find(|v| v["id"] == long.as_str()).unwrap().clone();
        assert_eq!(v["summary"], "Shoppers get one mail instead of two.");
        assert_eq!(v["title"], "Keep both delivery mails?", "a short question keeps its own words");
        assert!(v["full"].as_str().unwrap().len() > 900, "all of it on request");
        // Over: its line in the list has the summary, all of it is there by its id.
        d.dismiss(&long).unwrap();
        let listed = d.list(None, true)["closed"][0].clone();
        assert_eq!((listed["id"].as_str().unwrap(), listed["full"].as_str().unwrap(), listed["summary"].as_str().unwrap()), (long.as_str(), "", "Shoppers get one mail instead of two."));
        assert!(d.view(&long).unwrap()["full"].as_str().unwrap().len() > 900);
    }

    #[test]
    fn one_on_hold_stays_held_when_its_words_come() {
        let d = Decisions::new(shared());
        let id = raised(&d, "Keep both delivery mails?", &"The shop sends two of them now. ".repeat(30));
        d.hold(&id, "after the launch", "mac").unwrap();
        assert!(round(&d, &mut Failed::new(), 1, &made));
        let now = d.get(&id).unwrap();
        assert!(now.held() && now.back.is_none() && gist::of(&now).is_some());
        d.refresh();
        assert!(d.get(&id).unwrap().held());
    }

    #[test]
    fn a_call_that_fails_is_tried_three_times_and_the_card_shows_its_own_sentences() {
        let d = Decisions::new(shared());
        let id = always(&d, &"The shop sends two of them now. ".repeat(30));
        let calls = Cell::new(0);
        let fails = |_: &Decision| {
            calls.set(calls.get() + 1);
            anyhow::bail!("no usage left")
        };
        let mut failed = Failed::new();
        for now in [0, 1, RETRY_MS, 2 * RETRY_MS, 9 * RETRY_MS] {
            while round(&d, &mut failed, now, &fails) {}
        }
        assert_eq!(calls.get(), 3);
        let v = d.get(&id).unwrap().view(false);
        assert!(v["summary"].as_str().unwrap().starts_with("The shop sends two of them now."), "{v}");
        // It says something else: another try.
        assert_eq!(always(&d, &"Other words about the same mails. ".repeat(30)), id);
        assert!(round(&d, &mut failed, 10 * RETRY_MS, &made));
        assert!(gist::of(&d.get(&id).unwrap()).is_some());
    }

    #[test]
    fn words_made_of_what_a_card_no_longer_says_are_dropped() {
        let d = Decisions::new(shared());
        let id = always(&d, &"The shop sends two of them now. ".repeat(30));
        let old = made(&d.get(&id).unwrap()).unwrap();
        assert_eq!(always(&d, &"Other words about the same mails. ".repeat(30)), id);
        assert!(!d.set_gist(&id, old));
        assert!(d.get(&id).unwrap().gist.is_none());
    }
}
