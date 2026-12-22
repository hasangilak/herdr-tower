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
//!   (`send_back`). Its first words are kept, and stand when no others come:
//!   none is stuck on its wording. (`tower raise` isn't sent back: a raise
//!   that isn't repeated would be lost);
//! - a headline made of a card's words (`crate::gist`) says what the code
//!   stands for, also of a title short enough to stand by itself.
//!
//! Either way the first words stay on the card, word for word, under the new
//! ones (`reword`, `gist::own`). No rule tells whether new words still say
//! the same ("into dev" can become "into main"), so none has to: new words
//! help to read a card, and can't hide anything.
//!
//! Whether "S2-04" is a step of a plan or the name of the very thing that
//! gets deleted can't be told from its letters. So words are added, and
//! none is taken away: the number stays, in brackets behind what it is
//! ("the gift note (S2-04)"), and so does every file, branch, ticket, PR
//! and amount (`names`). An ugly line is better than one that hides what a
//! yes would delete. Only a list's letter ("(d)") goes, for the words it
//! points to.

use crate::questions::{Rec, Tab, TabRecs};

/// A point of a list, as "(b)", "(b')", "(c-prime)" or "(ii)": where it is
/// in `text`, brackets and all. In doubt it is none: not "file(s)", a size
/// "(M)", "(c) 2026", nor the letters of a list the text spells out itself
/// ("(a) keep the old one, or (b) remove it").
fn points(text: &str) -> Vec<(usize, usize)> {
    let word_before = |i: usize| text[..i].chars().next_back().is_some_and(char::is_alphanumeric);
    let mut found: Vec<(usize, usize, &str)> = vec![];
    for (i, _) in text.match_indices('(') {
        let Some(n) = text[i..].find(')') else { break };
        let (inner, end) = (&text[i + 1..i + n], i + n + 1);
        let letter = inner.strip_suffix("-prime").unwrap_or(inner.trim_end_matches(['\'', '’', '′']));
        // (One "i" may be the letter, or the word.)
        let point = (letter.len() == 1 && letter != "i" && letter.bytes().all(|b| b.is_ascii_lowercase())) || ["ii", "iii", "iv", "vi"].contains(&letter);
        let year = inner == "c" && text[end..].trim_start().chars().take_while(char::is_ascii_digit).count() == 4;
        if point && !year && !word_before(i) {
            found.push((i, end, letter));
        }
    }
    let spelt = |end: usize| {
        let next = text[end..].split_whitespace().next().unwrap_or("");
        next.starts_with(char::is_alphabetic) && !["and", "or", "first", "then", "now", "later", "next", "only", "too", "instead"].contains(&next.trim_matches(|c: char| !c.is_alphanumeric()))
    };
    if found.len() > 1 && found.iter().zip('a'..).all(|((_, end, l), want)| l.starts_with(want) && spelt(*end)) {
        return vec![];
    }
    found.into_iter().map(|(i, end, _)| (i, end)).collect()
}

/// `text` without the points of a list.
fn without_points(text: &str) -> String {
    let (mut out, mut from) = (String::new(), 0);
    for (i, end) in points(text) {
        out.push_str(&text[from..i]);
        out.push(' ');
        from = end;
    }
    out + &text[from..]
}

/// The words of `text`, without the marks around them.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric())).map(|w| w.strip_suffix("'s").or(w.strip_suffix("’s")).unwrap_or(w)).filter(|w| !w.is_empty())
}

/// The codes in `text`, as they stand there: a list's points, and the
/// numbers of steps and findings. Such a number in brackets behind the words
/// that say what it is ("the price bug (f412)") is a handle, not a riddle:
/// it may stay.
pub fn all(text: &str) -> Vec<String> {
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
    points(text).into_iter().map(|(i, end)| text[i..end].to_string()).chain(words(&outside).filter(|w| is_number(w)).map(String::from)).collect()
}

/// The first code in `text`.
pub fn first(text: &str) -> Option<String> {
    all(text).into_iter().next()
}

/// "S2-04" (a step of a plan) or "f412" (a finding of the tower's), and
/// nothing like them: "V2-118" is somebody's ticket, "f8080" a port, and
/// with an ending or a folder ("f412.csv", "docs/S2-04.md") it is a file.
fn is_number(w: &str) -> bool {
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| n.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    w.strip_prefix('f').is_some_and(|n| digits(n, 3..=3)) || w.strip_prefix('S').and_then(|w| w.split_once('-')).is_some_and(|(a, b)| digits(a, 1..=2) && digits(b, 2..=2))
}

/// What `text` calls by its name, which nothing made of it may lose: each
/// word with a number, a folder or an ending in it ("f412.csv",
/// "feat/gift-note", "#407", "1,200", "users_old"), and what stands in
/// quotes. Not a list's letters.
pub fn names(text: &str) -> Vec<String> {
    let text = without_points(text);
    let mut out: Vec<String> = words(&text).filter(|w| w.contains(|c: char| c.is_ascii_digit() || matches!(c, '/' | '.' | '_'))).map(String::from).collect();
    for mark in ['`', '"'] {
        out.extend(text.split(mark).skip(1).step_by(2).map(|q| q.trim().to_string()).filter(|q| !q.is_empty() && text.matches(mark).count() % 2 == 0));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

/// `text` has `name` in it, word for word ("#407" isn't in "#4071").
pub fn says(text: &str, name: &str) -> bool {
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    text.match_indices(name).any(|(i, _)| edge(text[..i].chars().next_back()) && edge(text[i + name.len()..].chars().next()))
}

/// The first name of `old` that `new` doesn't have.
pub fn lost(old: &str, new: &str) -> Option<String> {
    names(old).into_iter().find(|n| !says(new, n))
}

/// What the brain is told when the words it wrote for a card (`texts`) carry a code.
pub fn send_back(texts: &[&str]) -> Option<String> {
    let (text, code) = texts.iter().find_map(|t| first(t).map(|c| (t.trim(), c)))?;
    Some(format!(
        "\"{}\" has the code {code} in it. The person who decides sees only the card, not the session's message, so a code says nothing to them. \
         Write each question and each option's label in words that say what it is or does (\"Gift note for everyone, prices first\", not \"(d) and (c)\"). \
         A bug's or step's number stays, in brackets behind its words (\"the gift note (S2-04)\"). Every file, branch, ticket, PR and amount stays \
         exactly as you wrote it, and so does the name of whatever would be deleted, merged or deployed: words that lose one are not taken. \
         Only the words change: the same questions with the same answers, and each answer's \"choice\" exactly as you gave it, codes and all \
         (the session knows them, and your new words are matched to the old ones by it). Run the command again now.",
        crate::agenda::clip(text, 120)
    ))
}

/// What stands before an answer's first label, under its new one.
pub const WAS: &str = "First called: ";
/// What stands before the tower's words for a question or an answer, under
/// its own, when those stay on top.
pub const ALSO: &str = "In the tower's words: ";
/// What fits the two lines a card has for an answer's first label.
const ROOM: usize = 95;

/// An answer's first label as it stands under the new one: as much of it as
/// leaves room for the reason (the summary has all of it then: `too_long`).
pub fn first_called(own: &str) -> String {
    let own = own.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{WAS}{}", crate::gist::cut_at_word(&own, ROOM - WAS.len()))
}

/// A question as it is said, whole: the words on top, then the others its
/// card has under them (what it asked first, `was`; the tower's for it,
/// `also`). Who only hears it can't look below, and a yes by voice counts. In
/// one line: what is said of a text ends at its first empty one. (Which words
/// matter is asked of no rule: "Tidy the queue" may be the new name of "Empty
/// the queue".)
pub fn aloud(top: &str, was: &str, also: &str) -> String {
    let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut said = line(top);
    for (mark, words) in [(crate::gist::ASKED, was), (ALSO, also)] {
        if !words.trim().is_empty() {
            let end = if said.ends_with(['?', '.', '!', '؟']) { "" } else { "." };
            said = format!("{said}{end} {mark}{}", line(words));
        }
    }
    said
}

/// `own` is too long to stand whole under an answer's new label.
pub fn too_long(own: &str) -> bool {
    WAS.len() + own.chars().count() > ROOM
}

/// The brain's first version of a card (`tabs`, `first`) with the words of
/// its second (`new_tabs`: None when a dialog asks in its own words; `new`).
///
/// Only words change: which answers there are, their order and what each one
/// sends are the first version's. An answer is matched to its new words by
/// what it sends, never by its place alone: the same answers in another
/// order would have the wrong first words under them. What had other words
/// before keeps them (`was`, and the first line of an answer's `why`).
/// Where a yes does something for good (`gist::for_good`), or a name is
/// gone from the new words, the first ones stay on top, and the new ones
/// stand under them as the tower's (`also`, and an answer's `why`): what
/// "(d)" is matters most where it is deleted.
///
/// None: the second version isn't the same card (a question is missing, or
/// an answer, or one sends something else now, or a question stands in
/// another one's place), and the first one stands.
pub fn reword(tabs: &[Tab], first: &[TabRecs], new_tabs: Option<&[Tab]>, new: &[TabRecs]) -> Option<(Vec<Tab>, Vec<TabRecs>)> {
    let mut tabs = tabs.to_vec();
    if let Some(new_tabs) = new_tabs {
        let same = |a: &Tab, b: &Tab| crate::decisions::normalise(&a.question) == crate::decisions::normalise(&b.question);
        let turned = |i: usize, n: &Tab| tabs.iter().enumerate().any(|(j, t)| j != i && same(n, t) && !same(&tabs[i], t));
        if new_tabs.len() != tabs.len() || new_tabs.iter().enumerate().any(|(i, n)| turned(i, n)) {
            return None;
        }
        for (i, (t, n)) in tabs.iter_mut().zip(new_tabs).enumerate() {
            let (own, now) = (t.question.trim().to_string(), n.question.trim());
            let answers = first.iter().find(|r| r.tab == i).map(|r| r.options.as_slice()).unwrap_or_default();
            if now == own || now.is_empty() {
                continue;
            }
            if crate::gist::asks_for_good(&own, answers) || lost(&own, now).is_some() {
                t.also = now.to_string();
            } else {
                (t.question, t.was) = (now.to_string(), own);
            }
        }
    }
    let mut out = vec![];
    for had in first {
        let now = new.iter().find(|r| r.tab == had.tab).map(|r| r.options.as_slice()).unwrap_or_default();
        let mut left: Vec<&Rec> = now.iter().collect();
        let mut options = vec![];
        for o in &had.options {
            let n = left.iter().position(|n| n.choice == o.choice)?;
            options.push(worded(o, left.remove(n)));
        }
        out.push(TabRecs { tab: had.tab, options });
    }
    Some((tabs, out))
}

/// Answer `o` in the words of `new`, the same answer.
fn worded(o: &Rec, new: &Rec) -> Rec {
    let (own, now) = (o.label.trim(), new.label.trim());
    let why = if new.why.trim().is_empty() { o.why.trim() } else { new.why.trim() };
    let under = |line: String| if why.is_empty() { line } else { format!("{line}\n{why}") };
    if now == own {
        return Rec { why: why.to_string(), ..o.clone() };
    }
    if crate::gist::for_good(own) || lost(own, now).is_some() {
        return Rec { why: under(format!("{ALSO}{now}")), ..o.clone() };
    }
    Rec { label: now.to_string(), was: own.to_string(), why: under(first_called(own)), choice: o.choice.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_found_and_plain_words_are_left_alone() {
        for (text, code) in [
            ("(d) and (c-prime)", "(d)"),
            ("(a) and (b)", "(a)"),
            ("(a) first, (b) later", "(a)"),
            ("Keep the green one (b')", "(b')"),
            ("Do (ii) first", "(ii)"),
            ("S2-04 for members only?", "S2-04"),
            ("Is S2-04's switch on?", "S2-04"),
            ("Wait for the f412 fix?", "f412"),
        ] {
            assert_eq!(first(text).as_deref(), Some(code), "{text}");
        }
        assert_eq!(all("S2-04 as (b) or (d), then f412"), ["(b)", "(d)", "S2-04", "f412"]);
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

    /// The names a reviewer found taken for codes: a card would have asked
    /// "Delete one CSV data file from production?", and not said which.
    #[test]
    fn a_real_name_is_not_a_code() {
        for text in [
            "Delete f412.csv from production?",
            "Restore backups/f2024.sql on staging?",
            "Merge feat/S2-04-gift-note into dev?",
            "Edit docs/S2-04.md?",
            "Fix V2-118 for everyone?",
            "Close P1-33 as done?",
            "Move K8-7 into this sprint?",
            "Is SHOP-530 ready?",
            "Revert commit f412abc?",
            "Revert commit f4123456?",
            "Cherry-pick a1b2c3d?",
            "Run migration 0042_add_col?",
            "Clear rows A2-40 in the sheet?",
            "Block the L4-7 rules?",
            "Ship it in Q4-26?",
            "Plan it for H1-27?",
            "Order the hoodie (M) for 40 euros?",
            "Change the footer to (c) 2026 Acme?",
            "Use an i7-12 or M4-16 runner?",
            "Print it on A4-90 paper?",
            "Pay $1,200 (a month)?",
            "Set the timeout to f(x)?",
            "Use port f8080?",
            "Send 5-10 mails?",
            "Room B2-14 at noon?",
            "Should I (a) keep the old API, or (b) remove it?",
            "Rename (i) to index?",
            "Turn on E2-4 machines?",
            "Pay invoice R1-204?",
        ] {
            assert_eq!(first(text), None, "{text}");
        }
    }

    #[test]
    fn a_name_is_kept_word_for_word() {
        for (text, all) in [
            ("Delete f412.csv from production?", vec!["f412.csv"]),
            ("Merge S2-04 (feat/gift-note) into dev?", vec!["S2-04", "feat/gift-note"]),
            ("S2-04 for everyone (b), or members only (d)?", vec!["S2-04"]),
            ("Pay invoice R1-204 for $1,200?", vec!["R1-204", "1,200"]),
            ("Drop `old orders` and users_old?", vec!["users_old", "old orders"]),
            ("Offer the gift note to everyone?", vec![]),
        ] {
            assert_eq!(names(text), all, "{text}");
        }
        assert_eq!(lost("Merge PR #407 into dev?", "Merge the gift note (PR #407) into dev?"), None);
        assert_eq!(lost("Merge PR #407 into dev?", "Merge PR #4071 into dev?").as_deref(), Some("407"));
        assert_eq!(lost("Delete f412.csv?", "Delete one CSV data file (f412)?").as_deref(), Some("f412.csv"));
    }

    /// Its reason stays in sight: a card has four lines for the two of them.
    #[test]
    fn a_long_first_label_leaves_room_for_the_reason() {
        let rec = |label: &str, why: &str| Rec { label: label.into(), why: why.into(), choice: serde_json::json!({ "other": "(d)." }), ..Default::default() };
        let own = "(d) with the note under the total, after signing in, and the old field hidden until the spring";
        let r = worded(&rec(own, "smaller"), &rec("Members only", "smaller"));
        let (first, reason) = r.why.split_once('\n').unwrap();
        assert_eq!((r.label.as_str(), r.was.as_str(), reason), ("Members only", own, "smaller"));
        assert!(first.starts_with("First called: (d) with the note") && first.ends_with('…') && first.chars().count() <= ROOM, "{first}");
        assert!(too_long(own) && !too_long("(d) with the note under the total"));
        assert_eq!(first_called("(d) with\nthe note"), "First called: (d) with the note");
    }

    #[test]
    fn wording_with_a_code_goes_back() {
        let said = send_back(&["Which one?", "(d) and (c)"]).unwrap();
        assert!(said.starts_with("\"(d) and (c)\" has the code (d) in it."), "{said}");
        assert_eq!(send_back(&["Gift note for everyone, prices first", "Yes, delete f412.csv"]), None);
    }
}
