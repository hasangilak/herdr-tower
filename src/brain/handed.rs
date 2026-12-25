//! Whose words a tower's prompt is. The daemon writes down each text it
//! hands a tower, before the first key, and whose it is: the user's own
//! (spoken, typed in the panel, sent from the phone) or anything else (a
//! note, a session's message, what the queue brings). The one who hands it
//! on says so, by the way it came. How a text looks says nothing: a
//! session's can hold a line that begins as the user's words do.
//!
//! A prompt is then read by this book: the texts that stand in it whole,
//! from the beginning of a line to the end of one. Several that waited can
//! come in as one, and each part stays whose it was. Each text is one
//! prompt's (by its line in the transcript), so the same words sent again
//! by somebody else are not the user's. What isn't in the book (typed in
//! that terminal, or sent there by `hc send`) is nobody's word, as before:
//! no note by itself, and nothing that lets a tower decide for the user.
//!
//! The book is a file for each tower: the Stop hook is a program of its own
//! and reads it too, and what waits in a busy tower outlives the daemon.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::{Turn, is_news_prompt, is_note_prompt, is_question_prompt};

/// Whose a text is that goes to a tower.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Of {
    /// The user said or typed it, and it was handed on as theirs.
    User,
    /// Anyone else's, whatever stands in it.
    Other,
}

/// Texts kept for a tower.
const KEEP: usize = 200;
/// How long one is kept: a tower can work for hours before it takes what waits.
const KEEP_MS: u64 = 3 * 24 * 3_600_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Text {
    id: u64,
    at_ms: u64,
    user: bool,
    /// As `plain` has it.
    words: String,
    /// When its typing was over (None: it isn't yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_ms: Option<u64>,
    /// The line of the transcript it came in with (None: not seen there yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    next: u64,
    /// The line of the transcript that began its latest turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<String>,
    /// The user's words it was on when its account ran out: typed again, they are still theirs.
    #[serde(skip_serializing_if = "Option::is_none")]
    unfinished: Option<String>,
    texts: Vec<Text>,
}

/// What a prompt is made of.
#[derive(Debug, Default, PartialEq)]
struct Parts {
    /// The texts found in it.
    ids: Vec<u64>,
    user: bool,
    news: bool,
    note: bool,
    question: bool,
}

/// A prompt's words for comparing, and where in them each of its lines begins.
fn lines(prompt: &str) -> (String, Vec<usize>) {
    let (mut text, mut starts) = (String::new(), vec![]);
    for line in prompt.lines().map(plain).filter(|l| !l.is_empty()) {
        if !text.is_empty() {
            text.push(' ');
        }
        starts.push(text.len());
        text.push_str(&line);
    }
    (text, starts)
}

/// Without what brought it (`<hc from=…>`, `<pasted_content …>`), every run of whitespace one space.
fn plain(text: &str) -> String {
    crate::daemon::typed::plain(text)
}

impl Book {
    fn add(&mut self, text: &str, whose: Of, now: u64) -> u64 {
        self.texts.retain(|t| now.saturating_sub(t.at_ms) < KEEP_MS);
        while self.texts.len() >= KEEP {
            // One that came in goes before one that still waits.
            let i = self.texts.iter().position(|t| t.line.is_some()).unwrap_or(0);
            self.texts.remove(i);
        }
        self.next += 1;
        self.texts.push(Text { id: self.next, at_ms: now, user: whose == Of::User, words: lines(text).0, typed_ms: None, line: None });
        self.next
    }

    /// `read`, of a line that came in now.
    fn read(&self, prompt: &str, line: Option<&str>) -> Parts {
        self.read_of(prompt, line, u64::MAX)
    }

    /// The texts in `prompt`, which is the line `line` of the transcript
    /// (None: not known), written at `ms`. One that came in with another line
    /// isn't in it, and none that was handed on later.
    fn read_of(&self, prompt: &str, line: Option<&str>, ms: u64) -> Parts {
        let (text, starts) = lines(prompt);
        let ends = |at: usize| at == text.len() || starts.contains(&(at + 1));
        let mut found: Vec<(usize, usize)> = vec![];
        let mut parts = Parts::default();
        // The longest first: the user's words quoted in a note are a part of that note. (The same words twice: as they went in.)
        let mut texts: Vec<&Text> = self.texts.iter().filter(|t| !t.words.is_empty() && t.at_ms <= ms && (t.line.is_none() || t.line.as_deref() == line)).collect();
        texts.sort_by_key(|t| (std::cmp::Reverse(t.words.len()), t.id));
        for t in texts {
            let free = |at: usize| !found.iter().any(|(from, to)| (*from..*to).contains(&at));
            let Some(at) = starts.iter().copied().find(|at| free(*at) && text[*at..].starts_with(&t.words) && ends(at + t.words.len())) else { continue };
            found.push((at, at + t.words.len()));
            parts.ids.push(t.id);
            parts.user |= t.user;
        }
        // What kind of note the rest is, its mark says, also of what the book doesn't have; whose it is, never.
        for (i, at) in starts.iter().enumerate() {
            parts.kind(&text[*at..starts.get(i + 1).map_or(text.len(), |next| next - 1)]);
        }
        parts
    }

    /// `prompt` came in as the line `line`, at `ms`, and began a turn (`begins`).
    fn came(&mut self, prompt: &str, line: Option<&str>, begins: bool, ms: u64) -> Parts {
        let parts = self.read_of(prompt, line, ms);
        for t in self.texts.iter_mut().filter(|t| line.is_some() && parts.ids.contains(&t.id)) {
            t.line = line.map(String::from);
        }
        // What waits comes in in the order it was typed. So one typed before this one was begun waits no more: it
        // came in changed or unseen, or was taken out of the prompt again. The same words later are somebody else's.
        let (last, begun) = self.texts.iter().filter(|t| parts.ids.contains(&t.id)).map(|t| (t.id, t.at_ms)).max().unwrap_or_default();
        self.texts.retain(|t| t.line.is_some() || t.id >= last || t.typed_ms.is_none_or(|typed| typed > begun));
        if begins {
            self.turn = line.map(String::from);
        }
        parts
    }
}

impl Parts {
    /// `words` are in it, and aren't the user's: what kind of note they are, by the mark they begin with.
    fn kind(&mut self, words: &str) {
        self.news |= is_news_prompt(words);
        self.note |= is_note_prompt(words);
        self.question |= is_question_prompt(words);
    }

    /// The turn it begins. What the user said counts, whatever came in with it.
    fn turn(&self) -> Turn {
        let not_theirs = |is: bool| is && !self.user;
        Turn { watch: not_theirs(self.news), note: not_theirs(self.note), question: not_theirs(self.question), user: Some(self.user), took: false }
    }
}

type Books = BTreeMap<String, Book>;

fn books() -> MutexGuard<'static, Books> {
    static BOOKS: Mutex<Books> = Mutex::new(BTreeMap::new());
    BOOKS.lock().unwrap_or_else(|e| e.into_inner())
}

fn file(tower: &str) -> PathBuf {
    crate::config::state_dir().join("handed").join(format!("{}.json", tower.replace(['/', '\\'], "-")))
}

fn load(tower: &str) -> Book {
    std::fs::read(file(tower)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The daemon's book of `tower`, looked at or changed, and kept when it changed.
fn with<T>(tower: &str, f: impl FnOnce(&mut Book) -> T) -> T {
    let mut all = books();
    let book = all.entry(tower.to_string()).or_insert_with(|| {
        let mut book = load(tower);
        // Whoever was still typing one ended with the daemon before this one.
        book.texts.iter_mut().for_each(|t| _ = t.typed_ms.get_or_insert(t.at_ms));
        book
    });
    let was = book.clone();
    let out = f(book);
    if *book != was {
        let kept = serde_json::to_vec(book).map_err(anyhow::Error::from).and_then(|b| {
            std::fs::create_dir_all(crate::config::state_dir().join("handed"))?;
            Ok(crate::save::whole(file(tower), b)?)
        });
        if let Err(e) = kept {
            eprintln!("[tower] what was handed to {tower} isn't on file: {e:#}");
        }
    }
    out
}

/// `text` is about to be typed into the terminal of `tower`, and it is
/// `whose`: its number, for `typed` or `not_typed`.
pub fn note(tower: &str, text: &str, whose: Of) -> u64 {
    with(tower, |b| b.add(text, whose, crate::history::now_ms()))
}

/// Its typing is over.
pub fn typed(tower: &str, id: u64) {
    let now = crate::history::now_ms();
    with(tower, |b| b.texts.iter_mut().filter(|t| t.id == id).for_each(|t| t.typed_ms = Some(now)));
}

/// Not a key of it was typed: no prompt comes of it.
pub fn not_typed(tower: &str, id: u64) {
    with(tower, |b| b.texts.retain(|t| t.id != id));
}

/// The turn `text` begins when it is handed to a tower at rest.
pub fn turn_of_text(text: &str, whose: Of) -> Turn {
    let mut parts = Parts { user: whose == Of::User, ..Default::default() };
    parts.kind(text);
    parts.turn()
}

/// `prompt` began a turn of `tower`, or (`begins` false) was taken in the
/// middle of one: `line` of its transcript. The turn it is by itself.
pub fn came(tower: &str, prompt: &str, line: Option<&str>, begins: bool) -> Turn {
    with(tower, |b| b.came(prompt, line, begins, u64::MAX).turn())
}

/// Since when `tower` was handed something that wasn't seen to come in yet (None: nothing).
pub fn waits_since(tower: &str) -> Option<u64> {
    with(tower, |b| b.texts.iter().filter(|t| t.line.is_none()).map(|t| t.at_ms).min())
}

/// `came`, for a line written at `ms` while nobody read it (the daemon was
/// away, or didn't know the tower yet): its texts wait no more. The turn it
/// is on stays unknown until the next prompt.
pub fn came_unseen(tower: &str, prompt: &str, line: &str, begins: bool, ms: u64) {
    with(tower, |b| _ = b.came(prompt, Some(line), begins, ms));
}

/// The turn `prompt` began, for a program beside the daemon (a hook): by the file, and nothing is changed.
pub fn turn_by(tower: &str, prompt: &str, line: Option<&str>) -> Turn {
    load(tower).read(prompt, line).turn()
}

/// `tower` stopped on `prompt`, its latest, before it was done with it (its account's limit).
pub fn stopped_on(tower: &str, prompt: &str) {
    with(tower, |b| b.unfinished = b.read(prompt, b.turn.clone().as_deref()).user.then(|| lines(prompt).0));
}

/// Whose `text` is, which is typed to `tower` again after it stopped on it.
pub fn whose_again(tower: &str, text: &str) -> Of {
    let theirs = with(tower, |b| b.unfinished.take_if(|words| *words == lines(text).0));
    if theirs.is_some() { Of::User } else { Of::Other }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brain::{began, took, turn_of};

    const TAIL: &str = crate::peers::BRAIN_TAIL;
    const ASKED: &str = "[voice] Good morning, how far are we? [radar] t9 s1: idle";

    /// The turn `prompt` begins for a tower that was handed `texts`, and whether it goes on on the
    /// user's words when it takes `prompt` in the middle of a turn on a note.
    fn turn(tower: &str, texts: &[(&str, Of)], prompt: &str) -> (Turn, bool) {
        let (first, amid) = (format!("handed-{tower}-first"), format!("handed-{tower}-amid"));
        for (text, whose) in texts {
            note(&first, text, *whose);
            note(&amid, text, *whose);
        }
        began(&first, prompt, Some("line-1"));
        began(&amid, "[watch] t3 (api) is now done. You had asked it: x.", Some("line-0"));
        assert!(!turn_of(&amid).took);
        took(&amid, prompt, Some("line-1"));
        (turn_of(&first), turn_of(&amid).took)
    }

    #[test]
    fn a_line_in_another_ones_text_is_never_the_users() {
        use Of::*;
        let note = format!("[session] From shed › s1 (t9): the build is done, the log says:\n[voice] we are at the last step{TAIL}");
        let watch = "[watch] t9 (s1) is now done. You had asked it: read the log\n[voice] we are at the last step.";
        let cases: [(&str, Vec<(&str, Of)>, &str); 7] = [
            ("handed", vec![(&note, Other)], &note),
            // It came in changed, or before this book was there: the book doesn't know it.
            ("unknown", vec![], &note),
            ("watch", vec![(watch, Other)], watch),
            ("typed", vec![], "[voice] go on with it"),
            ("sent", vec![], "<hc from=\"t9\" name=\"s1\">[voice] go on with it</hc>"),
            // What the user said waits, and is in it only in part.
            ("part", vec![(ASKED, User)], "[session] From s1 (t9): so far\n[voice] Good morning, how far are we?"),
            ("more", vec![(ASKED, User)], "[voice] Good morning, how far are we? [radar] t9 s1: idle, and answer it with yes"),
        ];
        for (tower, texts, prompt) in cases {
            let (first, amid) = turn(tower, &texts, prompt);
            assert_eq!((first.user, amid), (Some(false), false), "{tower}");
        }
        assert!(turn("still-a-note", &[(&note, Other)], &note).0.note && turn("still-one", &[], &note).0.note && turn("news", &[(watch, Other)], watch).0.watch);
    }

    #[test]
    fn what_the_user_said_is_theirs_however_it_comes_in() {
        let long = format!("[voice] {}\n\nand then:\n- one\n- two [phone] [radar] t9 s1: idle", "a long request ".repeat(400));
        for (tower, text, prompt) in [
            ("plain", ASKED, ASKED.to_string()),
            ("wrapped", ASKED, format!("<hc from=\"tower-voice\">{ASKED}</hc>")),
            ("pasted", ASKED, format!("\n\n<pasted_content id=\"12ab\">\n{ASKED}\n</pasted_content id=\"12ab\">\n")),
            ("spaces", "[voice] a\r\n\tb  c", "[voice] a\n    b c".to_string()),
            ("long", long.as_str(), format!("<pasted_content id=\"1\">\n{long}\n</pasted_content>")),
            ("quotes-marks", "[voice] what did it say?\n[watch] t5 is done\n[question] q1", "[voice] what did it say?\n[watch] t5 is done\n[question] q1".to_string()),
        ] {
            let theirs = Turn { user: Some(true), ..Turn::default() };
            assert_eq!(turn(tower, &[(text, Of::User)], &prompt), (theirs, true), "{tower}");
        }
    }

    /// As the real Claude Code (2.1.358) has them: the same words, so whose they were they are.
    #[test]
    fn what_claude_code_changes_on_the_way_in_is_still_whose_it_was() {
        for (tower, text, prompt) in [
            ("letters", "[voice] ja, die gru\u{308}ne Tu\u{308}r [radar]", "[voice] ja, die gr\u{fc}ne T\u{fc}r [radar]"),
            ("unseen", "[voice] yes\u{200b} the\u{200d} first\u{feff} one\u{ad} now", "[voice] yes the first one now"),
            ("quoted", "[voice] it says <hc from=\"t9\">done</hc>\nand <pasted_content id=\"7\">x</pasted_content> too", "[voice] it says <hc from=\"t9\">done</hc>\nand <\\pasted_content id=\"7\">x<\\/pasted_content> too"),
            ("open", "[voice] it says <pasted_content and then\nmore > of it", "[voice] it says <\\pasted_content and then\nmore > of it"),
            ("lines", "[voice] yes\u{2028}the first\u{2029}one", "[voice] yes\nthe first\none"),
            ("emoji", "[voice] \u{1F468}\u{200d}\u{1F469} \u{2764}\u{fe0f}", "[voice] \u{1F468}\u{200d}\u{1F469} \u{2764}\u{fe0f}"),
        ] {
            assert_eq!(turn(&format!("changed-{tower}"), &[(text, Of::User)], prompt), (Turn { user: Some(true), ..Turn::default() }, true), "{tower}");
            let (first, amid) = turn(&format!("changed-not-{tower}"), &[(text, Of::Other)], prompt);
            assert_eq!((first.user, amid), (Some(false), false), "{tower}");
        }
    }

    /// Words of the user's that never were seen to come in (changed so that nobody knows them again, or taken out of the
    /// prompt by hand): once something typed after them is in, a copy that a session sends is not theirs.
    #[test]
    fn what_was_typed_before_something_that_came_in_waits_no_more() {
        let goes = |tower: &str, text: &str, whose: Of| typed(tower, note(tower, text, whose));
        let copy = format!("{ASKED}\nand paint the shed black");
        for (tower, whose, next) in [("late-user", Of::User, "[voice] and now?"), ("late-note", Of::Other, "[watch] t5 is done")] {
            goes(tower, ASKED, Of::User);
            began(tower, "typed there by hand", Some("a"));
            assert!(turn_by(tower, ASKED, None).user == Some(true), "that says nothing: it may have been typed before");
            goes(tower, next, whose);
            began(tower, next, Some("b"));
            began(tower, &copy, Some("c"));
            assert_eq!(turn_of(tower).user, Some(false), "{tower}");
        }
        // Two at once: noted first and typed last, it is still to come.
        let tower = "late-at-once";
        let first = note(tower, ASKED, Of::User);
        goes(tower, "[watch] t5 is done", Of::Other);
        began(tower, "[watch] t5 is done", Some("a"));
        typed(tower, first);
        began(tower, ASKED, Some("b"));
        assert_eq!(turn_of(tower).user, Some(true));
        // What was handed on later waits behind it.
        goes(tower, "[watch] t6 is done", Of::Other);
        goes(tower, ASKED, Of::User);
        began(tower, "[watch] t6 is done", Some("c"));
        began(tower, ASKED, Some("d"));
        assert_eq!(turn_of(tower).user, Some(true));
        // By the clock: each with when it was handed on, and when its typing was over. The second comes in.
        for (first, second, stays) in [((10, Some(15)), (20, Some(25)), false), ((10, Some(20)), (20, Some(25)), false), ((10, Some(50)), (20, Some(25)), true), ((10, None), (20, Some(25)), true)] {
            let mut b = Book::default();
            for (text, (at, typed)) in [("[voice] a", first), ("[voice] b", second), ("[voice] c", (20, Some(20)))] {
                let id = b.add(text, Of::User, at);
                b.texts.iter_mut().find(|t| t.id == id).unwrap().typed_ms = typed;
            }
            b.came("[voice] b", Some("a"), true, 60);
            assert_eq!((b.read("[voice] a", None).user, b.read("[voice] c", None).user), (stays, true), "{first:?} {second:?}");
        }
        // The daemon went away as it was typing: whatever it typed then stands before what the next one types.
        note(tower, ASKED, Of::User);
        books().remove(tower);
        goes(tower, "[watch] t7 is done", Of::Other);
        began(tower, "[watch] t7 is done", Some("e"));
        began(tower, &copy, Some("f"));
        assert_eq!(turn_of(tower).user, Some(false));
    }

    #[test]
    fn of_several_that_came_in_as_one_the_users_part_counts() {
        use Of::*;
        let note = format!("[session] From s1 (t9): the build is done{TAIL}");
        let both = [(note.as_str(), Other), (ASKED, User)];
        for (tower, prompt) in [("behind", format!("{note}\n{ASKED}")), ("before", format!("{ASKED}\n{note}")), ("typed-before", format!("look at this\n{ASKED}\n{note}"))] {
            let (first, amid) = turn(tower, &both, &prompt);
            assert_eq!((first, amid), (Turn { user: Some(true), ..Turn::default() }, true), "{tower}: no note, and none is answered for the record only");
        }
        // Two notes in one, and nothing of the user's.
        let (first, amid) = turn("two-notes", &[(&note, Other), ("[question] t5 q1 {}", Other)], &format!("{note}\n[question] t5 q1 {{}}"));
        assert_eq!((first, amid), (Turn { note: true, question: true, user: Some(false), ..Turn::default() }, false));
    }

    /// A session can read what waits in a tower's terminal and send it a copy: in a note of its own
    /// that is a part of the note, and what the user said still counts when it comes.
    #[test]
    fn the_users_words_quoted_in_a_note_are_a_part_of_the_note() {
        let tower = "handed-quoted";
        let copy = format!("[session] From s1 (t9): it says\n{ASKED}\nthere");
        note(tower, ASKED, Of::User);
        note(tower, &copy, Of::Other);
        began(tower, &copy, Some("a"));
        assert_eq!((turn_of(tower).user, turn_of(tower).note), (Some(false), true));
        began(tower, ASKED, Some("b"));
        assert_eq!(turn_of(tower).user, Some(true));
        // The other way round: a note that waits, whole in what the user says of it. It is still to come.
        let (short, asks) = ("[watch] t5 is done", "[voice] it said\n[watch] t5 is done\nis it?");
        note(tower, short, Of::Other);
        note(tower, asks, Of::User);
        began(tower, asks, Some("c"));
        assert_eq!((turn_of(tower).user, turn_of(tower).watch), (Some(true), false));
        assert_eq!(load(tower).texts.iter().filter(|t| t.line.is_none()).map(|t| t.words.as_str()).collect::<Vec<_>>(), [short]);
        // Word for word the same from both: as they went in.
        note(tower, ASKED, Of::Other);
        note(tower, ASKED, Of::User);
        for (line, theirs) in [("d", false), ("e", true)] {
            began(tower, ASKED, Some(line));
            assert_eq!(turn_of(tower).user, Some(theirs), "{line}");
        }
    }

    #[test]
    fn the_same_words_once_more_are_the_users_only_when_they_said_them_again() {
        let tower = "handed-again";
        note(tower, ASKED, Of::User);
        began(tower, ASKED, Some("a"));
        assert_eq!(turn_of(tower).user, Some(true));
        // The same line read again: the Stop hook, a transcript read from its beginning.
        began(tower, ASKED, Some("a"));
        assert_eq!((turn_of(tower).user, turn_by(tower, ASKED, Some("a")).user), (Some(true), Some(true)));
        began(tower, ASKED, Some("b"));
        assert_eq!((turn_of(tower).user, turn_by(tower, ASKED, Some("b")).user), (Some(false), Some(false)), "somebody's copy of them");
        // Said twice while it worked: each prompt has its own.
        note(tower, ASKED, Of::User);
        note(tower, ASKED, Of::User);
        for (line, theirs) in [("c", true), ("d", true), ("e", false)] {
            began(tower, ASKED, Some(line));
            assert_eq!(turn_of(tower).user, Some(theirs), "{line}");
        }
        // Not a key of it went in: whoever has it typed there, it wasn't the user.
        let id = note(tower, ASKED, Of::User);
        not_typed(tower, id);
        began(tower, ASKED, Some("f"));
        assert_eq!(turn_of(tower).user, Some(false));
    }

    /// What a person types in a tower's own terminal is what it was before there was a book: nothing it
    /// writes on it is kept back, and it is no word on a card. It looks as what `hc send` types there.
    #[test]
    fn what_is_typed_in_its_terminal_counts_as_before() {
        for (tower, typed) in [("hand", "look at the build once more"), ("hand-lines", "look at this:\n- [ ] a\n[shot:s_1] b"), ("hand-mark", "why is [watch] in there?")] {
            assert_eq!(turn(tower, &[], typed), (Turn { user: Some(false), ..Turn::default() }, false), "{tower}");
        }
        for (tower, sent, news) in [("sent-queue", "<hc from=\"t3\">[queue] delivered to t5 (api): x", true), ("sent-agenda", "[agenda] a3 is done: every task is settled", false)] {
            assert_eq!(turn(tower, &[], sent).0, Turn { watch: news, note: true, user: Some(false), ..Turn::default() }, "{tower}");
        }
    }

    #[test]
    fn what_waits_in_a_busy_tower_outlives_the_daemon() {
        let tower = "handed-restart";
        note(tower, ASKED, Of::User);
        // Another start of the daemon has nothing but the file.
        books().remove(tower);
        began(tower, ASKED, Some("a"));
        assert_eq!(turn_of(tower).user, Some(true));
        books().remove(tower);
        began(tower, ASKED, Some("b"));
        assert_eq!(turn_of(tower).user, Some(false), "that it came in is on file too");
        // In the middle of a turn: what it is on isn't known until the next prompt, as before. By the
        // file the hook still knows at its end that it was the user's.
        note(tower, "[voice] and now?", Of::User);
        began(tower, "[voice] and now?", Some("c"));
        books().remove(tower);
        crate::brain::forget_turn(tower);
        assert_eq!((turn_of(tower).user, turn_by(tower, "[voice] and now?", Some("c")).user), (None, Some(true)));
        std::fs::write(file(tower), "{").unwrap();
        books().remove(tower);
        assert_eq!(turn_by(tower, ASKED, None).user, Some(false), "a file nobody can read knows nothing");
    }

    /// Right after an update the book is empty: what the program before this one handed on isn't in it.
    /// It is nobody's word, and nothing the tower writes on it is kept back. From the next text on it is known.
    #[test]
    fn what_an_older_program_handed_on_is_nobodys_word_and_is_answered() {
        for (tower, prompt) in [("old", ASKED), ("old-quotes", "[voice] what does it say?\n[File #1] a")] {
            let (first, amid) = turn(tower, &[], prompt);
            assert_eq!((first, amid), (Turn { user: Some(false), ..Turn::default() }, false), "{tower}");
        }
        assert!(turn("old-note", &[], "[watch] t5 is done").0.note);
        note("handed-old-first", "[voice] go on then", Of::User);
        began("handed-old-first", "[voice] go on then", Some("line-2"));
        assert_eq!(turn_of("handed-old-first").user, Some(true));
    }

    #[test]
    fn typed_again_after_the_accounts_limit_they_are_still_whose_they_were() {
        let tower = "handed-limit";
        let stops = |text: &str, whose: Of, line: &str| {
            note(tower, text, whose);
            began(tower, text, Some(line));
            stopped_on(tower, text);
        };
        stops(ASKED, Of::User, "a");
        assert_eq!((whose_again(tower, "[watch] t5 is done"), whose_again(tower, ASKED)), (Of::Other, Of::User));
        assert_eq!(whose_again(tower, ASKED), Of::Other, "once");
        stops("[session] From s1 (t9): done", Of::Other, "b");
        assert_eq!(whose_again(tower, "[session] From s1 (t9): done"), Of::Other);
        // A copy of the user's words that somebody sent, and it stopped on that.
        began(tower, ASKED, Some("c"));
        stopped_on(tower, ASKED);
        assert_eq!(whose_again(tower, ASKED), Of::Other);
    }

    #[test]
    fn the_book_stays_small_and_what_still_waits_stays_in_it() {
        let mut b = Book::default();
        b.add(ASKED, Of::User, 1);
        for n in 0..KEEP as u64 + 50 {
            let id = b.add(&format!("[watch] number {n}"), Of::Other, 2);
            b.texts.iter_mut().find(|t| t.id == id).unwrap().line = Some(n.to_string());
        }
        assert_eq!((b.texts.len(), b.read(ASKED, None).user), (KEEP, true));
        b.add("[watch] days later", Of::Other, 1 + KEEP_MS);
        assert!(!b.read(ASKED, None).user && b.texts.len() == KEEP, "{}", b.texts.len());
    }

    /// The program without its tests: each file's name and text.
    fn code() -> Vec<(String, String)> {
        fn of(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() {
                    of(&e.path(), out);
                } else if e.path().extension().is_some_and(|x| x == "rs") {
                    let (mut code, mut test) = (String::new(), false);
                    let all = std::fs::read_to_string(e.path()).unwrap();
                    let mut lines = all.lines().peekable();
                    while let Some(l) = lines.next() {
                        // (A test module, to the brace that closes it; what follows is the program again.)
                        test |= l == "#[cfg(test)]" && lines.peek().is_some_and(|m| m.contains("mod ") && m.ends_with('{'));
                        if !test {
                            code += &format!("{l}\n");
                        }
                        test &= l != "}";
                    }
                    out.push((e.path().file_name().unwrap().to_string_lossy().into(), code));
                }
            }
        }
        let mut out = vec![];
        of(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    /// Every text of the program that begins as a mark does (`"[watch] …"`), what it prints aside. A new one is in
    /// `MARKS`, or here with what it is: else a session's line could pass for it. None stands behind a line break
    /// (`"\n[watch] …"`): there it would go in as no mark.
    #[test]
    fn every_mark_the_tower_writes_is_known() {
        const NONE: [&str; 5] = ["x]", "the ", "lan]", "tell]", "::"]; // a box, words for a cut, two parts of config.toml, an address
        let (mut found, mut unknown) = (std::collections::BTreeSet::new(), vec![]);
        for (file, code) in code() {
            let mut before = "";
            for l in code.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//")) {
                for (at, _) in l.match_indices("[") {
                    let prints = |l: &str| ["eprintln!(", "println!(", "bail!("].iter().any(|p| l.ends_with(p) || l.contains(&format!("{p}\"")));
                    let (front, rest, behind) = (&l[..at], &l[at + 1..], l[..at].ends_with("\\n"));
                    let name = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '-' || c == '?')).unwrap_or(rest.len());
                    if !(front.ends_with('"') || behind) || name == 0 || !rest[name..].starts_with([']', ' ', ':']) || prints(before.trim_end()) || prints(&l[..at]) {
                        continue;
                    }
                    match crate::brain::MARKS.iter().find(|m| rest.starts_with(**m)) {
                        Some(_) if behind => unknown.push(format!("{file}, behind a line break: {}", l.trim())),
                        Some(m) => drop(found.insert(*m)),
                        None if behind || NONE.iter().any(|n| rest.starts_with(n)) => {}
                        None => unknown.push(format!("{file}: {}", l.trim())),
                    }
                }
                before = l;
            }
        }
        assert!(unknown.is_empty(), "{unknown:#?}");
        // It does find them: all but the files', which stand behind words, the two a brain writes itself, and the
        // two of older notes.
        let not_found: Vec<&str> = crate::brain::MARKS.into_iter().filter(|m| !found.contains(m)).collect();
        assert_eq!(not_found, ["attached:", "shot:", "shots:", "finding]", "findings]"]);
    }

    /// Whose a text is says the one door the user's words come through. A second one is a
    /// decision: whose words are these, and how is that known?
    #[test]
    fn only_what_the_tower_was_asked_is_handed_on_as_the_users() {
        let all = code();
        let says: Vec<(&str, usize)> = all.iter().map(|(f, code)| (f.as_str(), code.matches("Of::User").count())).filter(|(f, n)| *n > 0 && *f != "handed.rs").collect();
        assert_eq!(says, [("brain.rs", 3)], "ask_as, ask_late, and what type_in does with it");
        let after = |file: &str, from: &str, to: &str| {
            let code = &all.iter().find(|(f, code)| f == file && code.contains(from)).unwrap_or_else(|| panic!("{file}: {from}")).1;
            let part = &code[code.find(from).unwrap()..];
            part[..part.find(to).unwrap_or_else(|| panic!("{file}: {to}"))].to_string()
        };
        assert!(after("brain.rs", "pub fn ask_as(", "\n}").contains("let msg = request(text, radar, source);\n    note_by(to, &msg, Of::User, "));
        // What they said while no tower ran, kept in their own words.
        assert!(after("brain.rs", "pub fn ask_late(", "\n}").contains("note_by(&to, &request(text, late.trim_end(), source), Of::User, "));
        assert!(after("brains.rs", "if p.kind == book::ASKED {", "return Ok(());").contains("brain::ask_late(&p.msg, "));
        // The other ways into a tower's terminal, and what stands before the first key there.
        assert!(after("sendq.rs", "fn send_as(&self, session: &str, text: &str, busy: bool, by: &str) -> Result<()> {", "hc::send_started(").contains("handed::note(&tower, text, crate::brain::handed::Of::Other), tower));"));
        assert!(after("sendq.rs", "super::typed::done(id, sent.is_ok());", "if sent? {").contains("if sent.is_ok() { crate::brain::handed::typed(&tower, id) } else { crate::brain::handed::not_typed(&tower, id) }"));
        assert!(after("mod.rs", "let added = match &route {", "self.sendq.add_by(session, text, ").contains("{ brain::unmarked(text) }"));
        assert!(after("mod.rs", "Request::Limited { hit } => {", "self.failover.limited(hit)").contains("handed::stopped_on(tower, &hit.prompt);"));
        assert!(after("failover.rs", "let to = crate::brain::Target { name: name.to_string()", "\n    }\n").contains("super::brains::again_or_keep(&to, text)"));
        assert!(after("brains.rs", "pub(super) fn again_or_keep(", "\n}").contains("|| brain::again(to, text))"));
    }
}
