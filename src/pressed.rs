//! Whether an answer was meant for the card it names. A card that comes up,
//! or whose answers move, under a finger already on its way gets an answer
//! nobody chose. So an answer says how long its card had stood still in view
//! when it was pressed (`shown_ms`); under `STOOD_MS` it isn't carried out,
//! the card stays open and says so. An app from before December 2026 says
//! nothing of an answer but its number: it can't have shown the card for
//! longer than since its own last answer on another card, or since this
//! one's answers changed. That is what counts then, with a longer limit
//! (`Press::guess`). The same answer again, once the user can have read why,
//! always goes in.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

/// How long a card stands still in view before an answer on it counts.
pub const STOOD_MS: u64 = 700;
/// The same where it is a guess (`Press::guess`).
pub const UNSAID_MS: u64 = 1500;
/// ... on a card whose answer can't be taken back (a deploy, a deletion, high risk).
pub const UNSAID_RISKY_MS: u64 = 3000;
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
    /// Without that: held to the longest its card can have been seen. Only
    /// for an app that sends each answer the moment it is tapped, as those
    /// from before did: one that holds answers back for an Undo sends well
    /// read ones right behind each other.
    pub guess: bool,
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
    /// What was refused lately, and when first: by sender, card and answer.
    refused: HashMap<(String, String, String), u64>,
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
            self.refused.retain(|_, at| now.saturating_sub(*at) < AGAIN_FOR_MS);
            let at = *self.refused.entry((p.by.to_string(), p.card.to_string(), p.what.clone())).or_insert(now);
            // The same one again, calmly: meant. (Not the second tap of a double one, nor on a card that only now came back.)
            if now.saturating_sub(at.max(self.stands_from(p).unwrap_or(0))) < AGAIN_MS {
                return Err(soon);
            }
        }
        self.left(p.by, p.card, now);
        Ok(())
    }

    /// `by` took `card` away: what stands in its place is new to them.
    pub fn left(&mut self, by: &str, card: &str, now: u64) {
        self.refused.retain(|(b, c, _), _| !(b == by && c == card));
        self.last.insert(by.to_string(), (card.to_string(), now));
    }

    /// Where it is a guess: since when the card can have stood there at most.
    fn stands_from(&self, p: &Press) -> Option<u64> {
        if p.shown_ms.is_some() || !p.guess {
            return None;
        }
        let other = self.last.get(p.by).filter(|(card, _)| card != p.card).map(|(_, at)| *at);
        other.into_iter().chain(p.since).max()
    }

    fn soon(&self, p: &Press, now: u64) -> Option<Soon> {
        let under = |shown_ms: u64, need_ms: u64| (shown_ms < need_ms).then_some(Soon { shown_ms, need_ms });
        if let Some(ms) = p.shown_ms {
            return under(ms, STOOD_MS);
        }
        let stood = self.stands_from(p).and_then(|from| under(now.saturating_sub(from), if p.risky { UNSAID_RISKY_MS } else { UNSAID_MS }));
        // That app says a refusal over the answers, which moves them: another one right after it is no choice either.
        let moved = || {
            let other = |(by, card, what): &(String, String, String)| by == p.by && card == p.card && *what != p.what;
            let at = self.refused.iter().filter(|(k, _)| p.guess && other(k)).map(|(_, at)| *at).max()?;
            under(now.saturating_sub(at), AGAIN_MS)
        };
        stood.or_else(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap<'a>(card: &'a str, what: &str) -> Press<'a> {
        Press { by: "phone:d1", card, what: what.into(), guess: true, ..Default::default() }
    }

    #[test]
    fn a_card_that_only_just_came_up_takes_no_answer() {
        let mut p = Presses::default();
        let on = |ms| Press { shown_ms: Some(ms), ..tap("a", "0") };
        assert_eq!(p.take(&on(699), 1000), Err(Soon { shown_ms: 699, need_ms: 700 }));
        assert_eq!(p.take(&on(700), 1000), Ok(()));
        // The Mac's window says it too; a command says nothing and is never too soon.
        assert!(p.take(&Press { by: "mac", ..on(20) }, 1000).is_err());
        assert_eq!(p.take(&Press { by: "", guess: false, ..tap("b", "0") }, 1001), Ok(()));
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
        // An app that holds its answers back sends them close together: no guess.
        assert_eq!(p.take(&Press { guess: false, ..risky("e") }, 15_700), Ok(()));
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

    /// The same number is another answer by now: the refusal before it is no pass.
    #[test]
    fn a_refused_number_that_means_something_else_now_is_a_first_try() {
        let mut p = Presses::default();
        let at = |since| Press { since: Some(since), ..tap("a", "0") };
        assert!(p.take(&at(20_000), 20_300).is_err(), "its answers had just changed");
        // They change again at 21,900; the finger comes down 100 ms later.
        let other = Press { what: "0, another answer".into(), ..at(21_900) };
        assert!(p.take(&other, 22_000).is_err(), "nobody can have read the new answers in 100 ms");
    }

    /// The refusal's own words push the answers down there: the next tap, 0.2 s later, lands on another one.
    #[test]
    fn another_answer_right_after_a_refusal_is_refused_too() {
        let mut p = Presses::default();
        p.left("phone:d1", "a", 10_000);
        assert!(p.take(&tap("b", "1"), 11_400).is_err());
        assert_eq!(p.take(&tap("b", "0"), 11_600), Err(Soon { shown_ms: 200, need_ms: 700 }), "though 1.5 s are over");
        assert_eq!(p.take(&tap("b", "1"), 12_100), Ok(()), "the first one again, 700 ms after its refusal");
        // An app that says the time says when its answers moved.
        assert!(p.take(&Press { shown_ms: Some(90), ..tap("c", "1") }, 13_000).is_err());
        assert_eq!(p.take(&Press { shown_ms: Some(800), ..tap("c", "0") }, 13_200), Ok(()));
    }

    /// An answer on another card in between: it is still the same one again.
    #[test]
    fn a_refusal_is_remembered_for_each_card() {
        let mut p = Presses::default();
        assert!(p.take(&tap("a", "0"), 10_000).is_ok());
        assert!(p.take(&tap("b", "0"), 11_000).is_err());
        assert!(p.take(&tap("c", "0"), 12_000).is_ok());
        assert!(p.take(&tap("b", "0"), 12_200).is_err(), "it only just came back into view");
        assert_eq!(p.take(&tap("b", "0"), 13_000), Ok(()));
    }

    #[test]
    fn a_refusal_hours_ago_is_no_pass() {
        let mut p = Presses::default();
        let on = |ms| Press { shown_ms: Some(ms), ..tap("a", "0") };
        assert!(p.take(&on(100), 10_000).is_err());
        assert!(p.take(&on(50), 10_000 + 2 * 3_600_000).is_err(), "two hours later it slides under the finger again");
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
            let press = Press {
                shown_ms: [None, Some(0), Some(roll(1_500))][roll(3) as usize],
                since: [None, Some(now - roll(4_000))][roll(2) as usize],
                risky: roll(2) == 0,
                ..tap(cards[roll(3) as usize], whats[roll(2) as usize])
            };
            if roll(5) == 0 {
                p.left("phone:d1", cards[roll(3) as usize], now);
            }
            if p.take(&press, now).is_err() {
                refused += 1;
                now += AGAIN_MS;
                assert_eq!(p.take(&press, now), Ok(()), "{press:?}");
            }
        }
        assert!(refused > 10_000, "{refused}");
    }

    /// The same without a tap in between: the first refusal still counts, or b would be 1 s behind c and refused again.
    #[test]
    fn an_answer_on_another_card_wipes_no_refusal() {
        let mut p = Presses::default();
        assert!(p.take(&tap("a", "0"), 10_000).is_ok());
        assert!(p.take(&tap("b", "0"), 11_000).is_err());
        assert!(p.take(&tap("c", "0"), 12_000).is_ok());
        assert_eq!(p.take(&tap("b", "0"), 13_000), Ok(()));
    }
}
