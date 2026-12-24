//! What the user said on a card and nobody got.
//!
//! No answer of theirs is thrown away without a word: when it can't go
//! anywhere any more, somebody who can do something about it hears so
//! (docs/answer-endings.md has every way an answer can end).
//!
//! - Words typed on a card stay the card's (`Decision::nobodys`, and its
//!   questions no tower has) until somebody has them: they are noted as going
//!   in, sent, or a tower has the question. A card that is over by itself
//!   before that gives them back, whole and with their files (`words_back`).
//!   Not when the user dismissed it, answered it otherwise since, or typed the
//!   same in the terminal. Whoever takes them off the card says what became of
//!   them, so nobody hears it twice.
//! - What is to be said is kept with the cards until it is said (`Owed`): a
//!   stop in between says it at the next start.
//! - The tower stopped as they went in: nobody can tell whether they did, and
//!   the note says that (`cut_off`).
//! - An answer for more than one session that one of them didn't get: a note
//!   says which (`missed`). Not for a question set: a session that wasn't
//!   answered has its own card still.
//! - A task is dropped, and the user's answer to its card ("try again, but …")
//!   waits for its session: a note says that it isn't sent (`dropped`). Not
//!   when they dropped it themselves.
//! - An answer to a card that names no session that is still there: the tower
//!   that raised it last hears (`reached_nobody`), and the user only when no tower
//!   can take it.
//!
//! Each note has a line in the record too, under what wasn't sent: a note is
//! an alert, and the Mac's Record leaves those out beside a card of the same
//! session.
//!
//! They are the user's own words, so a muted space or a card on hold keeps
//! none of this back. A space in focus holds it for later, like all news.

use std::sync::OnceLock;

use super::*;
use crate::decisions::{Nobodys, Owed};

/// Hands a note about a card to the tower called so; without a name, to its space's.
pub type Hands = Box<dyn Fn(Option<&str>, &Decision, &str) -> Result<()> + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Unheard {
    tower: Arc<OnceLock<Hands>>,
    /// What the record would have (tests never write the history).
    #[cfg(test)]
    written: Arc<Mutex<Vec<crate::history::Entry>>>,
}

/// The user's words, with the files that came with them. (Behind them, as `history::compose` has it: at the beginning
/// of a line it would go into the tower as no mark, `brain::one_mark`.)
fn whole(n: &Nobodys) -> String {
    let files = if n.files.is_empty() { String::new() } else { format!(" [attached: {}]", n.files.join(" | ")) };
    format!("\"{}\"{files}", n.words.trim())
}

/// What became of the words `n`, and why.
fn became(n: &Nobodys, why: &str) -> String {
    if n.cut_off { format!("may not have gone in: the tower stopped just then, and {why}") } else { format!("didn't go in: {why}") }
}

fn title(d: &Decision) -> String {
    crate::gist::cut_at_word(d.title.trim(), 160)
}

/// The record's line about what wasn't sent of the card `d`.
fn not_sent(d: &Decision, text: &str) -> crate::history::Entry {
    crate::history::Entry { kind: "queue".into(), status: Some("not-sent".into()), source: None, why: None, text: format!("Not sent: {text}"), ..entry_of(d) }
}

/// The record's line for what the user wrote on `d` and nobody got.
fn entry(d: &Decision, n: &Nobodys, why: &str) -> crate::history::Entry {
    not_sent(d, &format!("what you wrote on \"{}\" {}. You wrote: {}", title(d), became(n, why), whole(n)))
}

impl Decisions {
    /// What is owed and can be said by now. (At a start, cards close before
    /// anybody can say it: `on_back`, `on_nobody`.)
    pub(super) fn to_say(&self, b: &mut Book) -> Vec<(Decision, Owed)> {
        if self.back.get().is_some() { b.to_say(self.unheard.tower.get().is_some()) } else { vec![] }
    }

    /// Says `o`, about `d`. It is owed until then: a stop in between says it at the next start.
    pub(super) fn say_owed(&self, d: Decision, o: Owed) {
        if o.to_a_tower {
            let me = self.clone();
            thread::spawn(move || {
                me.reached_nobody(&d, &o.of.words, o.begun);
                me.change(|b, _| b.said(&o));
            });
            return;
        }
        if o.pressed {
            self.press_back(&d, &o.of.words, &o.why);
        } else {
            self.words_back(&d, &o.of, &o.why);
        }
        self.change(|b, _| b.said(&o));
    }

    /// The user's answer to `card` (`sent`, as it waited in the queue) isn't sent: its task was dropped.
    pub fn dropped(&self, card: &str, sent: &str) {
        self.change(|b, now| b.dropped(card, sent, now));
    }

    /// `words_back`, for a button they pressed.
    fn press_back(&self, d: &Decision, label: &str, why: &str) {
        eprintln!("[decisions] {}: the user's \"{label}\" didn't go in: {why}", d.id);
        self.write_down(not_sent(d, &format!("your answer to \"{}\", \"{label}\": {why}", title(d))));
        self.tell_anyway(d, format!("Your answer to \"{}\" didn't go in: {why}.\n\nYour answer: \"{label}\"", title(d)));
    }

    /// Nobody gets the words `n` that the user typed on `d` any more (`why`):
    /// they have them back, whole, and the record has a line.
    fn words_back(&self, d: &Decision, n: &Nobodys, why: &str) {
        eprintln!("[decisions] {}: what the user wrote on it {}", d.id, became(n, why));
        self.write_down(entry(d, n, why));
        self.tell_anyway(d, format!("What you wrote on \"{}\" {}.\n\nYou wrote: {}", title(d), became(n, why), whole(n)));
    }

    /// An answer to each of these question sets is noted as going in, or waits
    /// (`Asks::noted`): what the last run left of them is told there. What
    /// else it was carrying out isn't in.
    pub fn noted_there(&self, noted: &[(String, String)]) {
        self.change(|b, _| {
            noted.iter().for_each(|(set, said)| b.noted_there(set, said));
            b.nobody_carries_on();
        });
    }

    /// The user typed `words` in the terminal of the question set `set`. The
    /// same on its card, with nobody yet: its session has them.
    pub(in crate::daemon) fn typed_there_too(&self, set: &str, words: &str) {
        for id in self.for_question(set) {
            self.change(|b, _| b.said_there(&id, words));
        }
    }

    /// The answer `said` to `d` went to the sessions `got`, but not to those in
    /// `not` (each with why): the user hears which.
    pub(super) fn missed(&self, d: &Decision, said: &str, got: &[String], not: &[(String, String)]) {
        let name = |address: &String| d.sessions.iter().find(|w| w.address == *address).map(|w| w.name.trim()).filter(|n| !n.is_empty()).unwrap_or(address).to_string();
        let got: Vec<String> = got.iter().map(name).collect();
        let first = not.first().map(|(a, _)| a.clone());
        let not: Vec<String> = not.iter().map(|(a, why)| format!("{} ({})", name(a), why.trim().trim_end_matches('.'))).collect();
        let what = format!("answer to \"{}\" went to {}, but not to {}", title(d), got.join(" and "), not.join(" and "));
        // (Its line is with the session that didn't get it.)
        let its = first.as_ref().and_then(|a| d.sessions.iter().find(|w| w.address == *a)).map(|w| w.name.clone()).filter(|n| !n.is_empty());
        self.write_down(crate::history::Entry { session: first, name: its, ..not_sent(d, &format!("your {what}: \"{}\"", said.trim())) });
        self.tell_anyway(d, format!("Your {what}.\n\nYour answer: \"{}\"", said.trim()));
    }

    /// No session is there for the answer `said` to `d`: one tower that raised
    /// it hears that it is its to act on, the one that raised it last (else its
    /// space's), and the others hear who has it. The user only when none can take it.
    /// `again`: the last run stopped as it told one, who may know it already.
    fn reached_nobody(&self, d: &Decision, said: &str, again: bool) {
        let Some(hand) = self.unheard.tower.get() else { return };
        let answered = format!("[card] The user answered card {} (\"{}\"): \"{said}\".", d.id, title(d).split_whitespace().collect::<Vec<_>>().join(" "));
        let note = format!("{answered} It names no session that is still there, so nobody has the answer: it is yours to act on. The user has done their part, and wasn't told that.{}", if again { " (The tower stopped as this was handed over: if a tower has acted on it already, leave it.)" } else { "" });
        let mut has: Option<&str> = None;
        for name in d.raised_by.iter().rev() {
            match has {
                Some(has) => drop(hand(Some(name), d, &format!("{answered} {has} has it to act on: this is only news for you."))),
                None => has = hand(Some(name), d, &note).is_ok().then_some(name),
            }
        }
        if has.is_none()
            && let Err(e) = hand(None, d, &note)
        {
            eprintln!("[decisions] {}: its answer reached nobody, and no tower either: {e:#}", d.id);
            self.write_down(not_sent(d, &format!("your answer to \"{}\" reached nobody, its session is gone and no tower could take it: \"{said}\"", title(d))));
            self.tell_anyway(d, format!("Your answer to \"{}\" reached nobody: its session is gone, and no tower could take it.\n\nYour answer: \"{said}\"", title(d)));
        }
    }

    /// Who hears of an answer no session is there for (the daemon's).
    pub fn on_nobody(&self, hand: impl Fn(Option<&str>, &Decision, &str) -> Result<()> + Send + Sync + 'static) {
        let _ = self.unheard.tower.set(Box::new(hand));
        self.change(|_, _| ());
    }

    /// `entry` into the record.
    fn write_down(&self, entry: crate::history::Entry) {
        #[cfg(test)]
        lock(&self.unheard.written).push(entry);
        #[cfg(not(test))]
        crate::history::later(move || crate::history::append(entry));
    }

    /// The lines `write_down` had, as (session, text).
    #[cfg(test)]
    pub(in crate::daemon) fn written(&self) -> Vec<(String, String)> {
        let all = lock(&self.unheard.written).clone();
        assert!(all.iter().all(|e| e.kind == "queue" && e.status.as_deref() == Some("not-sent") && e.record));
        all.into_iter().map(|e| (e.session.unwrap_or_default(), e.text)).collect()
    }

    /// Says `line` about `d` in any case.
    fn tell_anyway(&self, d: &Decision, line: String) {
        if let Some(say) = self.back.get() {
            say(d, &line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record has it under what wasn't sent, whole, and not as a card that was answered.
    #[test]
    fn the_record_says_what_was_not_sent() {
        let words = format!("yes, but {}the oars last", "paint the pier, then count the boats, ".repeat(8));
        let d = Decision { id: "d1".into(), title: "Shall I put it online?".into(), space: Some("Shop".into()), state: State::Answered, answer: "in its terminal: no".into(), by: "mac".into(), why: "it waits for you".into(), ..Default::default() };
        let e = entry(&d, &Nobodys { words: words.clone(), ..Default::default() }, crate::decisions::OVER);
        assert_eq!((e.kind.as_str(), e.status.as_deref(), e.id.as_deref(), e.space.as_deref(), e.source, e.why, e.record), ("queue", Some("not-sent"), Some("d1"), Some("Shop"), None, None, true));
        assert_eq!(e.text, format!("Not sent: what you wrote on \"Shall I put it online?\" didn't go in: the card was over by then. You wrote: \"{words}\""));
    }

    /// The files' mark reaches the tower as it is, also behind words of several lines.
    #[test]
    fn the_files_go_with_the_words() {
        let n = Nobodys { words: "Look at this:\nthe pier".into(), files: vec!["/w/a.png".into(), "/w/b.png".into()], ..Default::default() };
        assert_eq!(whole(&n), "\"Look at this:\nthe pier\" [attached: /w/a.png | /w/b.png]");
        let note = format!("[card] What the user wrote didn't go in: {}", whole(&n));
        assert_eq!(crate::brain::one_mark(&note), note);
    }
}
