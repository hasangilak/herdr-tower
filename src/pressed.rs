//! Whether an answer was meant for the card it names. A card that comes up,
//! or whose answers move, under a finger already on its way gets an answer
//! nobody chose. So an answer says how long its card had stood still in view
//! when it was pressed (`shown_ms`: the Mac's window and the phone's app both
//! do); under `STOOD_MS` it isn't carried out, the card stays open and says
//! so. The same answer again, once the user can have read why, always goes
//! in. An answer that says nothing of it (a command, the tower, typed words)
//! is never too soon.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

/// How long a card stands still in view before an answer on it counts.
pub const STOOD_MS: u64 = 700;
/// The same answer this long after it was refused is meant.
pub const AGAIN_MS: u64 = 700;
/// ... and this long at most: later the card may have slid under the finger anew.
pub const AGAIN_FOR_MS: u64 = 60_000;

/// What the user reads when an answer came too soon.
pub const TOO_SOON: &str = "Not sent: the card had only just come up. Please look and tap again.";

/// An answer as it comes in.
#[derive(Debug, Clone, Default)]
pub struct Press<'a> {
    /// Who gives it (`phone:<device>`, `mac`; empty: a command, which nobody taps by accident).
    pub by: &'a str,
    pub card: &'a str,
    /// Which answer it is, with the question and the words the card has for it
    /// now: the same number under another question is another answer.
    pub what: String,
    /// How long its card stood still, as its sender says.
    pub shown_ms: Option<u64>,
}

/// It came too soon: how long the card can have been seen, and how long it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Soon {
    pub shown_ms: u64,
    pub need_ms: u64,
}

/// What was refused lately, and when first: by sender, card and answer.
#[derive(Debug, Default)]
pub struct Presses(HashMap<(String, String, String), u64>);

/// Milliseconds since this process looked first: no clock change moves them.
pub fn now() -> u64 {
    static FROM: OnceLock<Instant> = OnceLock::new();
    // (Not from 0: "a minute ago" is there from the start.)
    FROM.get_or_init(Instant::now).elapsed().as_millis() as u64 + 3_600_000
}

impl Presses {
    /// Whether `p` counts.
    pub fn take(&mut self, p: &Press, now: u64) -> Result<(), Soon> {
        if let Some(shown_ms) = p.shown_ms.filter(|ms| *ms < STOOD_MS) {
            self.0.retain(|_, at| now.saturating_sub(*at) < AGAIN_FOR_MS);
            let at = *self.0.entry((p.by.to_string(), p.card.to_string(), p.what.clone())).or_insert(now);
            // The same one again, calmly: meant. (Not the second tap of a double one.)
            if now.saturating_sub(at) < AGAIN_MS {
                return Err(Soon { shown_ms, need_ms: STOOD_MS });
            }
        }
        // It went in: what was refused on this card before is no pass for later.
        self.0.retain(|(by, card, _), _| !(by == p.by && card == p.card));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap<'a>(card: &'a str, what: &str, shown_ms: u64) -> Press<'a> {
        Press { by: "phone:d1", card, what: what.into(), shown_ms: Some(shown_ms) }
    }

    #[test]
    fn a_card_that_only_just_came_up_takes_no_answer() {
        let mut p = Presses::default();
        assert_eq!(p.take(&tap("a", "0", 699), 1000), Err(Soon { shown_ms: 699, need_ms: 700 }));
        assert_eq!(p.take(&tap("a", "0", 700), 1000), Ok(()));
        // The Mac's window says it too; what says nothing is never too soon, however close it comes.
        assert!(p.take(&Press { by: "mac", ..tap("a", "0", 20) }, 1000).is_err());
        for by in ["", "tower", "phone:d1"] {
            assert_eq!(p.take(&Press { by, shown_ms: None, ..tap("b", "0", 0) }, 1001), Ok(()), "{by}");
        }
    }

    #[test]
    fn the_same_answer_is_never_refused_twice_when_it_comes_calmly() {
        let mut p = Presses::default();
        assert!(p.take(&tap("b", "0", 90), 10_300).is_err());
        assert!(p.take(&tap("b", "0", 290), 10_500).is_err(), "the second tap of a double one");
        assert_eq!(p.take(&tap("b", "0", 0), 11_000), Ok(()), "700 ms after the first refusal: an app whose clock stands still isn't locked out");
        // It went in: the next one is a first try again.
        assert!(p.take(&tap("b", "0", 90), 11_800).is_err());
        // Another answer than the refused one is a first try, and so is another phone's.
        assert!(p.take(&tap("b", "1", 90), 12_600).is_err());
        assert!(p.take(&Press { by: "phone:d2", ..tap("b", "0", 90) }, 12_600).is_err());
    }

    /// The same number is another answer by now (`what` has the question and the words): no pass.
    #[test]
    fn a_refused_number_that_means_something_else_now_is_a_first_try() {
        let mut p = Presses::default();
        assert!(p.take(&tap("a", "0, keep them", 300), 20_300).is_err());
        assert!(p.take(&tap("a", "0, delete them", 100), 22_000).is_err());
    }

    /// Another card in between: it is still the same one again.
    #[test]
    fn a_refusal_is_remembered_for_each_card() {
        let mut p = Presses::default();
        assert!(p.take(&tap("b", "0", 90), 11_000).is_err());
        assert!(p.take(&tap("c", "0", 900), 12_000).is_ok());
        assert_eq!(p.take(&tap("b", "0", 90), 12_200), Ok(()));
    }

    #[test]
    fn a_refusal_hours_ago_is_no_pass() {
        let mut p = Presses::default();
        assert!(p.take(&tap("a", "0", 100), 10_000).is_err());
        assert!(p.take(&tap("a", "0", 50), 10_000 + 2 * 3_600_000).is_err(), "two hours later it slides under the finger again");
    }

    /// Whatever came before, the same answer 700 ms after its refusal goes in.
    #[test]
    fn nobody_is_locked_out() {
        let mut seed = 83u64;
        let mut roll = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (cards, whats) = (["a", "b", "c"], ["0", "1"]);
        let (mut p, mut now, mut refused) = (Presses::default(), 100_000u64, 0);
        for _ in 0..200_000 {
            now += roll(2_000);
            let shown_ms = [None, Some(0), Some(roll(1_500))][roll(3) as usize];
            let press = Press { shown_ms, ..tap(cards[roll(3) as usize], whats[roll(2) as usize], 0) };
            if p.take(&press, now).is_err() {
                refused += 1;
                now += AGAIN_MS;
                assert_eq!(p.take(&press, now), Ok(()), "{press:?}");
            }
        }
        assert!(refused > 10_000, "{refused}");
    }
}
