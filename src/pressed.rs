//! Whether an answer was meant for the card it names. A card that comes up,
//! or whose answers move, under a finger already on its way gets an answer
//! nobody chose. So an answer says how long its card had stood still in view
//! when it was pressed (`shown_ms`); under `STOOD_MS` it isn't carried out,
//! the card stays open and says so. An app that doesn't say it (before
//! December 2026) can't have shown the card for longer than since its own
//! last answer on another card, or since this one's answers changed: that
//! is what counts then, with a longer limit. The same answer again, once the
//! user can have read why, always goes in.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

/// How long a card stands still in view before an answer on it counts.
pub const STOOD_MS: u64 = 700;
/// The same for an app that doesn't say how long it stood.
pub const UNSAID_MS: u64 = 1500;
/// ... on a card whose answer can't be taken back (a merge, a deploy, high risk).
pub const UNSAID_RISKY_MS: u64 = 3000;
/// The same answer this long after it was refused is meant.
pub const AGAIN_MS: u64 = 700;

/// What the user reads when an answer came too soon.
pub const TOO_SOON: &str = "Not sent: the card had only just come up. Please look and tap again.";

/// An answer as it comes in.
#[derive(Debug, Clone, Default)]
pub struct Press<'a> {
    /// Who gives it (`phone:<device>`, `mac`; empty: a command, which nobody taps by accident).
    pub by: &'a str,
    pub card: &'a str,
    /// Which answer it is.
    pub what: String,
    /// How long its card stood still, as its sender says.
    pub shown_ms: Option<u64>,
    /// When the card came up, or its answers changed (`now`; none: longer ago than anyone knows).
    pub since: Option<u64>,
    pub risky: bool,
}

/// It came too soon: how long the card can have been seen, and how long it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Soon {
    pub shown_ms: u64,
    pub need_ms: u64,
}

/// What each sender pressed last.
#[derive(Debug, Default)]
pub struct Presses {
    /// The card each took away last (answered, dismissed, held, merged), and when.
    last: HashMap<String, (String, u64)>,
    /// The answer of each that was refused last, and when.
    refused: HashMap<String, (String, String, u64)>,
}

/// Milliseconds since this process looked first: no clock change moves them.
pub fn now() -> u64 {
    static FROM: OnceLock<Instant> = OnceLock::new();
    // (Not from 0: "a minute ago" is there from the start.)
    FROM.get_or_init(Instant::now).elapsed().as_millis() as u64 + 3_600_000
}

impl Presses {
    /// Whether `p` counts. If so its card is the sender's last one from here on.
    pub fn take(&mut self, p: &Press, now: u64) -> Result<(), Soon> {
        if let Some(soon) = self.soon(p, now) {
            // The same one again, calmly: meant. (Not the second tap of a double one.)
            let refused = self.refused.get(p.by).filter(|(card, what, _)| card == p.card && *what == p.what).map(|(.., at)| *at);
            if refused.is_none_or(|at| now.saturating_sub(at) < AGAIN_MS) {
                self.refused.insert(p.by.to_string(), (p.card.to_string(), p.what.clone(), refused.unwrap_or(now)));
                return Err(soon);
            }
        }
        self.left(p.by, p.card, now);
        Ok(())
    }

    /// `by` took `card` away: what stands in its place is new to them.
    pub fn left(&mut self, by: &str, card: &str, now: u64) {
        self.refused.remove(by);
        self.last.insert(by.to_string(), (card.to_string(), now));
    }

    fn soon(&self, p: &Press, now: u64) -> Option<Soon> {
        let (shown_ms, need_ms) = match p.shown_ms {
            Some(ms) => (ms, STOOD_MS),
            None if p.by.starts_with("phone:") => {
                let other = self.last.get(p.by).filter(|(card, _)| card != p.card).map(|(_, at)| *at);
                let from = other.into_iter().chain(p.since).max()?;
                (now.saturating_sub(from), if p.risky { UNSAID_RISKY_MS } else { UNSAID_MS })
            }
            None => return None,
        };
        (shown_ms < need_ms).then_some(Soon { shown_ms, need_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap<'a>(card: &'a str, what: &str) -> Press<'a> {
        Press { by: "phone:d1", card, what: what.into(), ..Default::default() }
    }

    #[test]
    fn a_card_that_only_just_came_up_takes_no_answer() {
        let mut p = Presses::default();
        let on = |ms| Press { shown_ms: Some(ms), ..tap("a", "0") };
        assert_eq!(p.take(&on(699), 1000), Err(Soon { shown_ms: 699, need_ms: 700 }));
        assert_eq!(p.take(&on(700), 1000), Ok(()));
        // The Mac's window says it too; a command says nothing and is never too soon.
        assert!(p.take(&Press { by: "mac", ..on(20) }, 1000).is_err());
        assert_eq!(p.take(&Press { by: "", ..tap("b", "0") }, 1001), Ok(()));
    }

    /// An app from before: what it can have shown at most is what counts.
    #[test]
    fn an_app_that_doesnt_say_it_is_held_to_its_last_answer() {
        let mut p = Presses::default();
        assert_eq!(p.take(&tap("a", "0"), 10_000), Ok(()), "its first");
        assert_eq!(p.take(&tap("b", "0"), 11_000), Err(Soon { shown_ms: 1000, need_ms: 1500 }), "another card, a second later");
        assert_eq!(p.take(&tap("a", "1"), 11_100), Ok(()), "the same card again was in view all the time");
        assert_eq!(p.take(&tap("b", "0"), 12_600), Ok(()));
        let risky = |card| Press { risky: true, ..tap(card, "0") };
        assert_eq!(p.take(&risky("c"), 15_500), Err(Soon { shown_ms: 2900, need_ms: 3000 }));
        assert_eq!(p.take(&risky("c"), 15_600), Ok(()), "3 s after b");
        // Another phone has its own.
        assert_eq!(p.take(&Press { by: "phone:d2", ..tap("d", "0") }, 15_700), Ok(()));
    }

    #[test]
    fn answers_that_changed_under_the_finger_are_new() {
        let mut p = Presses::default();
        let changed = |now, at| (Press { since: Some(at), ..tap("a", "1") }, now);
        let (press, now) = changed(20_000, 19_200);
        assert_eq!(p.take(&press, now), Err(Soon { shown_ms: 800, need_ms: 1500 }));
        let (press, now) = changed(21_600, 19_200);
        assert_eq!(p.take(&press, now), Ok(()));
    }

    #[test]
    fn the_same_answer_is_never_refused_twice_when_it_comes_calmly() {
        let mut p = Presses::default();
        p.left("phone:d1", "a", 10_000);
        let risky = |what: &str| Press { risky: true, ..tap("b", what) };
        assert!(p.take(&risky("0"), 10_300).is_err());
        assert!(p.take(&risky("0"), 10_500).is_err(), "the second tap of a double one");
        assert_eq!(p.take(&risky("0"), 11_000), Ok(()), "700 ms after the first refusal, though 3 s aren't over");
        // Another answer than the refused one is a first try.
        p.left("phone:d1", "b", 12_000);
        assert!(p.take(&tap("c", "0"), 12_100).is_err());
        assert!(p.take(&tap("c", "1"), 12_900).is_err());
        assert_eq!(p.take(&tap("c", "1"), 13_600), Ok(()));
        // An app whose clock stands still isn't locked out either.
        let stuck = || Press { shown_ms: Some(0), ..tap("d", "0") };
        assert!(p.take(&stuck(), 20_000).is_err());
        assert_eq!(p.take(&stuck(), 20_700), Ok(()));
    }
}
