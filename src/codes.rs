//! Codes on a card that say nothing to who reads it: the letters and
//! numbers a session gives the points of its own message, plan or list
//! ("(d) and (c)", "S2-04", "f412").
//!
//! The user sees the card, not the message it came from. A design question
//! whose answers were two such letters came back again and again (20 Dec),
//! and was answered once they said what each one does. So:
//!
//! - what the tower's brain writes for a question's card (`tower
//!   recommend`) with such a code in it goes back to it once, with why
//!   (`send_back`). The second time it is taken as it is, and a question it
//!   never comes back to is the user's after a while anyway: none is stuck
//!   on its wording. (`tower raise` isn't sent back: a raise that isn't
//!   repeated would be lost);
//! - a headline made of a card's words (`crate::gist`) says what the code
//!   stands for, also of a title short enough to stand by itself.
//!
//! PR numbers and tickets ("#407", "SHOP-12") are the user's own names for
//! things, and stay.

use std::collections::HashMap;
use std::sync::Mutex;

/// Wording sent back this lately is not sent back again.
const ONCE_MS: u64 = 5 * 60_000;

/// The first code in `text`, as it stands there. A step's or finding's
/// number in brackets behind the words that say what it is ("the price
/// bug (f412)") is a handle, not a riddle: it may stay.
pub fn first(text: &str) -> Option<String> {
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    // "(b)", "(b')", "(c-prime)", "(ii)": a point of a list. Not "file(s)".
    for (i, _) in text.match_indices('(') {
        let rest = &text[i + 1..];
        let Some(end) = rest.find(')') else { break };
        let inner = &rest[..end];
        let letter = inner.strip_suffix("-prime").unwrap_or(inner.trim_end_matches(['\'', '’', '′']));
        let point = (letter.chars().count() == 1 && letter.chars().all(|c| c.is_ascii_alphabetic())) || ["ii", "iii", "iv", "vi"].contains(&letter);
        if point && edge(text[..i].chars().next_back()) {
            return Some(format!("({inner})"));
        }
    }
    let mut depth = 0;
    let outside: String = text
        .chars()
        .map(|c| {
            match c {
                '(' => depth += 1,
                ')' if depth > 0 => depth -= 1,
                _ => {}
            }
            if depth > 0 { ' ' } else { c }
        })
        .collect();
    outside.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).map(|w| w.trim_matches('-')).find(|w| is_code(w)).map(String::from)
}

/// "S2-04" (a step of a plan) or "f412" (a finding of the tower's).
fn is_code(w: &str) -> bool {
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| n.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(n) = w.strip_prefix('f') {
        // (Three digits at least: f16 and f32 are number formats.)
        return digits(n, 3..=4);
    }
    match w.split_once('-') {
        Some((a, b)) => a.starts_with(|c: char| c.is_ascii_uppercase()) && digits(&a[1..], 1..=2) && digits(b, 1..=3),
        None => false,
    }
}

/// What the brain is told when the words it wrote for a card (`texts`) carry
/// a code, once per `key` (the question): None, they are taken as they are.
pub fn send_back(key: &str, texts: &[&str], now: u64) -> Option<String> {
    static SENT: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    let (text, code) = texts.iter().find_map(|t| first(t).map(|c| (t.trim(), c)))?;
    let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
    let sent = sent.get_or_insert_with(HashMap::new);
    sent.retain(|_, at| now.saturating_sub(*at) < ONCE_MS);
    if sent.insert(key.to_string(), now).is_some() {
        return None;
    }
    Some(format!(
        "\"{}\" has the code {code} in it. The person who decides sees only the card, not the session's message, so a code says nothing to them. \
         Write each question and each option's label in words that say what it is or does (\"Gift note for everyone, prices first\", not \"(d) and (c)\"), \
         keep the codes in the reply the session gets (a bug's or step's number may follow its words in brackets), and run the command again now.",
        crate::agenda::clip(text, 120)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_found_and_plain_words_are_left_alone() {
        for (text, code) in [
            ("(d) and (c-prime)", "(d)"),
            ("Keep the green one (b')", "(b')"),
            ("Do (ii) first", "(ii)"),
            ("S2-04 for members only?", "S2-04"),
            ("Wait for the f412 fix?", "f412"),
        ] {
            assert_eq!(first(text).as_deref(), Some(code), "{text}");
        }
        for text in [
            "Gift note for everyone, prices first",
            "Merge PR #407 into dev?",
            "Fix SHOP-12 for everyone?",
            "Delete the old file(s) now?",
            "Convert the weights to f16 or f32?",
            "Ship v2.1 on 2026-12-24, between 10-12?",
            "Use H.264 (AVC) or H.265 (HEVC)?",
            "Plan for Q4-2026?",
            "Spend 5 dollars (about 4 euros)?",
            "An open bracket ( and no end",
            "Drop the price bug in the order mail (finding f412)?",
            "Offer the gift note (S2-04) to everyone?",
        ] {
            assert_eq!(first(text), None, "{text}");
        }
    }

    #[test]
    fn wording_with_a_code_goes_back_once() {
        let said = send_back("codes-test-1", &["Which one?", "(d) and (c)"], 1000).unwrap();
        assert!(said.starts_with("\"(d) and (c)\" has the code (d) in it."), "{said}");
        assert_eq!(send_back("codes-test-1", &["(d) and (c)"], 2000), None, "taken as it is");
        assert!(send_back("codes-test-2", &["(d) and (c)"], 2000).is_some(), "another question");
        assert_eq!(send_back("codes-test-3", &["Gift note for everyone, prices first"], 2000), None);
        assert!(send_back("codes-test-1", &["(a)"], 2000 + ONCE_MS).is_some(), "long after: a new one");
    }
}
