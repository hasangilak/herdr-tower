//! The side questions the tower asks its sessions (`tower progress`), each
//! kept until its panel is closed.
//!
//! Claude Code shows a side question (`/btw`) in a panel that takes the
//! place of its input box: what is typed into the session while it stands is
//! lost, and once something of the session's waits behind it Claude Code
//! calls it a dialog, so the session counts as blocked. The tower keeps what
//! it asked (on disk: a restart forgets nothing), looks until the answer is
//! there, also when that is late, and closes the panel with one Esc, pressed
//! only while exactly that panel is on the screen: an Esc without it stops
//! the session's turn. A panel of the user's own is theirs: never closed,
//! and nothing is typed under it. Neither is anything to tell the user
//! (`needs_nobody`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::progress::{Panel, at_work, hc_plain, panel};
use crate::hc;

/// How long whoever asks waits for the answer to show.
const ANSWER_WITHIN: Duration = Duration::from_secs(90);
/// An answer that is late is looked for this long, all in all.
const GIVE_UP_MS: u64 = 10 * 60_000;
/// Between two looks at a late one.
const LATE_EVERY: Duration = Duration::from_secs(2);
/// What waits behind a panel of the user's own is said in it, and they sit
/// in front of it. Left alone for so long, it is a card.
const BEHIND_MS: u64 = 2 * 60_000;
/// Seen again after more than this, something waiting behind a panel is another.
const BEHIND_GAP_MS: u64 = 90_000;

/// A side question the tower asked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Asked {
    question: String,
    /// Which session asks (`tower progress` typed in it): a late answer goes there.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    at_ms: u64,
    /// Its panel was on the screen.
    shown: bool,
    /// What the panel answers so far, and for how many looks it has said just that.
    answer: String,
    same: u32,
}

/// What a look at the screen means for a question.
#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// Its panel stands, and is of no more use.
    Close,
    /// Its panel is gone, or never came.
    Over,
}

impl Asked {
    /// `p` is this question's panel (Claude Code cuts a long one with `…`).
    fn owns(&self, p: &Panel) -> bool {
        match p.question.strip_suffix('…') {
            Some(start) => self.question.starts_with(start.trim_end()),
            None => self.question == p.question,
        }
    }

    /// The same answer three looks running: written out.
    fn whole(&self) -> bool {
        self.same >= 2
    }

    fn step(&mut self, p: Option<&Panel>, now: u64) -> Step {
        let late = now.saturating_sub(self.at_ms) > GIVE_UP_MS;
        match p {
            Some(p) if self.owns(p) => {
                self.shown = true;
                if !at_work(&p.answer) {
                    self.same = if self.answer == p.answer { self.same + 1 } else { 0 };
                    self.answer = p.answer.clone();
                }
                // (What waits behind it can't be seen, let alone answered, before it is closed.)
                if self.whole() || p.request || late { Step::Close } else { Step::Wait }
            }
            // The user asked something of their own there, or closed it.
            Some(_) => Step::Over,
            None if self.shown || late => Step::Over,
            None => Step::Wait,
        }
    }
}

/// How a question ended.
#[derive(Debug, Default, PartialEq)]
struct End {
    /// Empty: it gave none that is whole.
    answer: String,
    /// Something of the session's waited behind the panel: it shows now.
    request: bool,
    /// The panel still stands after its one Esc.
    stands: bool,
}

/// The screen, and the one key.
struct Hands<'a> {
    screen: &'a dyn Fn() -> String,
    esc: &'a dyn Fn(),
    /// Between two looks whether it is gone.
    every: Duration,
}

/// One look at the screen for `asked`, and what follows from it. None: it goes on.
fn look(asked: &mut Asked, h: &Hands, now: u64) -> Option<End> {
    let p = panel(&(h.screen)());
    let step = asked.step(p.as_ref(), now);
    let mut end = End { request: p.is_some_and(|p| asked.owns(&p) && p.request), ..Default::default() };
    match step {
        Step::Wait => return None,
        Step::Over => {}
        Step::Close => end.stands = !close(asked, h),
    }
    // Closed by hand: what was read by then is the answer, unless it was still being written.
    if asked.whole() || (step == Step::Over && asked.same >= 1) {
        end.answer = asked.answer.clone();
    }
    Some(end)
}

/// Closes `asked`'s panel with one Esc, if it is on the screen this moment. Whether it is gone.
fn close(asked: &Asked, h: &Hands) -> bool {
    let there = || panel(&(h.screen)()).is_some_and(|p| asked.owns(&p));
    if !there() {
        return true;
    }
    (h.esc)();
    for _ in 0..10 {
        thread::sleep(h.every);
        if !there() {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct Book {
    asked: BTreeMap<String, Asked>,
    /// Those somebody waits for this moment (`ask`): not looked after here.
    waited: BTreeSet<String>,
    /// Sessions with something waiting behind a panel of the user's own: since when, and seen last.
    behind: HashMap<String, (u64, u64)>,
    path: PathBuf,
}

impl Book {
    fn at(path: PathBuf) -> Book {
        let asked = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Book { asked, path, ..Default::default() }
    }

    fn save(&self) {
        let written = serde_json::to_vec(&self.asked).map_err(std::io::Error::from).and_then(|b| crate::save::whole(&self.path, b));
        if let Err(e) = written {
            eprintln!("[progress] {} not written: {e:#}", self.path.display());
        }
    }

    /// The question of the tower's whose panel is `p`.
    fn own(&self, address: &str, p: &Panel) -> Option<&Asked> {
        self.asked.get(address).filter(|a| a.owns(p))
    }

    /// `needs_nobody`, for what `screen` shows at `now`.
    fn needs_nobody(&mut self, address: &str, screen: &str, now: u64) -> bool {
        let Some(p) = panel(screen) else { return false };
        // (The tower's own is closed in a moment, and what waits behind it shows then.)
        if !p.request || self.own(address, &p).is_some() {
            return true;
        }
        let since = match self.behind.get(address) {
            Some((since, last)) if now.saturating_sub(*last) < BEHIND_GAP_MS => *since,
            _ => now,
        };
        self.behind.insert(address.to_string(), (since, now));
        now.saturating_sub(since) < BEHIND_MS
    }
}

fn book() -> MutexGuard<'static, Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(|| Mutex::new(Book::at(crate::config::state_dir().join("side-questions.json")))).lock().unwrap_or_else(|e| e.into_inner())
}

/// What each made-up session shows, in a test.
#[cfg(test)]
pub static SCREENS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// All that `address` shows now.
pub fn screen_of(address: &str) -> String {
    #[cfg(test)]
    return SCREENS.lock().unwrap_or_else(|e| e.into_inner()).get(address).cloned().unwrap_or_default();
    #[cfg(not(test))]
    hc::run(&["read", address, "--lines", "0"]).map(|o| o.stdout).unwrap_or_default()
}

/// `f` with `address`'s screen and its Esc, while nothing else is typed there.
fn with_hands<T>(address: &str, f: impl FnOnce(&Hands) -> T) -> T {
    let _typing = hc::typing(address);
    let esc = || {
        let _ = hc_plain(&["keys", address, "esc"], Duration::from_secs(10));
    };
    f(&Hands { screen: &|| screen_of(address), esc: &esc, every: Duration::from_millis(300) })
}

/// Asks a working Claude Code session `question` with `/btw`, and closes its
/// panel. Err: why there is no answer now (said with the fallback). One that
/// comes later goes to `from`, the session that asks, and into the record.
pub fn ask(address: &str, question: &str, from: Option<&str>) -> Result<String, String> {
    if panel(&screen_of(address)).is_some() {
        return Err("a side question is already open on its screen".into());
    }
    let question = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut asked = Asked { question: question.clone(), from: from.map(String::from), at_ms: crate::history::now_ms(), ..Default::default() };
    {
        // (On disk before it is typed.)
        let mut b = book();
        if b.asked.contains_key(address) {
            return Err("the side question before this one isn't answered yet".into());
        }
        b.asked.insert(address.to_string(), asked.clone());
        b.waited.insert(address.to_string());
        b.save();
    }
    let forget = || {
        let mut b = book();
        b.asked.remove(address);
        b.waited.remove(address);
        b.save();
    };
    let typed = hc_plain(&["send", address, &format!("/btw {question}")], Duration::from_secs(30)).map_err(|e| format!("{e:#}"));
    if let Some(why) = typed.map_or_else(Some, |o| (o.code != 0).then(|| o.stderr.trim().lines().last().unwrap_or("hc send failed").to_string())) {
        forget();
        return Err(format!("it couldn't be typed: {why}"));
    }
    let began = Instant::now();
    while began.elapsed() < ANSWER_WITHIN {
        thread::sleep(Duration::from_secs(1));
        if let Some(end) = with_hands(address, |h| look(&mut asked, h, crate::history::now_ms())) {
            forget();
            after(address, &end);
            return if end.answer.is_empty() { Err("its side question was closed before it answered".into()) } else { Ok(end.answer) };
        }
    }
    // Late: looked after from here on (`look_on`).
    let mut b = book();
    b.asked.insert(address.to_string(), asked);
    b.waited.remove(address);
    b.save();
    let then = if from.is_some() { "it comes as a note once it is there" } else { "it is kept with the session once it is there" };
    Err(format!("no answer showed within {} s; {then}", ANSWER_WITHIN.as_secs()))
}

/// What waited behind the panel is read now; a panel that didn't go is said.
fn after(address: &str, end: &End) {
    if end.stands {
        eprintln!("[progress] {address}: its side question's panel still stands after Esc; not pressed again");
    }
    if end.request
        && let Some(read) = READ.get()
    {
        // (Apart: whoever types an answer in may hold what this reads.)
        let address = address.to_string();
        thread::spawn(move || read(&address));
    }
}

/// Reads a session's dialog again (`Asks::refresh`).
static READ: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// Looks after the questions whose answer is late, also those an earlier run asked.
pub fn start(read: impl Fn(&str) + Send + Sync + 'static) {
    let _ = READ.set(Box::new(read));
    thread::spawn(|| {
        loop {
            thread::sleep(LATE_EVERY);
            look_on();
        }
    });
}

fn look_on() {
    let late: Vec<(String, Asked)> = {
        let b = book();
        b.asked.iter().filter(|(a, _)| !b.waited.contains(*a)).map(|(a, q)| (a.clone(), q.clone())).collect()
    };
    for (address, mut asked) in late {
        let end = with_hands(&address, |h| look(&mut asked, h, crate::history::now_ms()));
        let mut b = book();
        // (Closed meanwhile, to let something in: `make_way` has said the rest.)
        if !b.asked.contains_key(&address) {
            continue;
        }
        match end {
            None => {
                b.asked.insert(address, asked);
            }
            Some(end) => {
                b.asked.remove(&address);
                b.save();
                drop(b);
                answered(&address, &asked, &end);
            }
        }
    }
}

/// A late question is over: its answer into the record, and to the session that asked.
fn answered(address: &str, asked: &Asked, end: &End) {
    after(address, end);
    if !end.answer.is_empty() {
        super::progress::record(address, &end.answer, "btw");
    }
    if let Some((to, note)) = note_of(address, asked, end) {
        super::sendq::note_to(&to, &note);
    }
}

/// The note for the session that asked, when there is something to say to it.
fn note_of(address: &str, asked: &Asked, end: &End) -> Option<(String, String)> {
    let to = asked.from.clone()?;
    let stands = if end.stands { format!(" Its panel still stands on {address}'s screen: what is typed there is lost until it is closed.") } else { String::new() };
    let said = match end.answer.as_str() {
        "" if end.stands => "no answer".to_string(),
        "" => return None,
        a => format!("\"{a}\""),
    };
    Some((to, format!("[progress] {address} answers your side question \"{}\" late: {said}.{stands}", asked.question)))
}

/// Something is to be typed into `address`: the panel of a question of the
/// tower's is closed for it. False: one of the user's own stands there, and
/// would take what is typed.
pub fn make_way(address: &str) -> bool {
    let Some(p) = panel(&screen_of(address)) else { return true };
    let Some(mut asked) = book().own(address, &p).cloned() else { return false };
    let gone = with_hands(address, |h| close(&asked, h));
    let mut b = book();
    if b.waited.contains(address) {
        // (Whoever waits for it sees that it is gone.)
        return gone;
    }
    if b.asked.remove(address).is_none() {
        // (`look_on` was faster, and says the rest.)
        return gone;
    }
    b.save();
    drop(b);
    // What it says this moment, if it said so before.
    asked.step(Some(&p), crate::history::now_ms());
    let answer = if asked.same >= 1 { asked.answer.clone() } else { String::new() };
    answered(address, &asked, &End { answer, request: p.request, stands: !gone });
    gone
}

/// `address` is blocked, and `screen` is what it shows: whether that is only
/// a side question's panel, which is nothing for the user. The tower's own is
/// closed by the tower. In front of their own they sit themselves; when
/// something of the session's waits behind it and it is left alone for
/// `BEHIND_MS`, it is theirs to know after all.
pub fn needs_nobody(address: &str, screen: &str) -> bool {
    book().needs_nobody(address, screen, crate::history::now_ms())
}

#[cfg(test)]
pub mod tests {
    use super::super::progress::tests::drawn;
    use super::*;
    use std::cell::Cell;

    const SMALL: &str = "c to copy · f to fork · esc to close";
    const BEHIND: &str = "  A request is waiting for your answer. It shows once this panel closes.";

    fn asked(question: &str) -> Asked {
        Asked { question: question.into(), at_ms: 1_000, ..Default::default() }
    }

    /// `question`'s looks over `screens`, one each (the last one stays), until
    /// it is over; `closes`: whether an Esc closes the panel. How it ended, and
    /// how often Esc was pressed.
    fn looked(question: &str, screens: &[String], closes: bool, now: u64) -> (Option<End>, u32) {
        let (n, escs) = (Cell::new(0), Cell::new(0));
        let screen = || if escs.get() > 0 && closes { "❯ ".to_string() } else { screens[n.get().min(screens.len() - 1)].clone() };
        let esc = || escs.set(escs.get() + 1);
        let mut a = asked(question);
        for i in 0..screens.len() + 5 {
            n.set(i);
            if let Some(end) = look(&mut a, &Hands { screen: &screen, esc: &esc, every: Duration::ZERO }, now) {
                return (Some(end), escs.get());
            }
        }
        (None, escs.get())
    }

    fn end(answer: &str) -> Option<End> {
        Some(End { answer: answer.into(), ..Default::default() })
    }

    /// Every way a question of the tower's ends: Esc once while its panel
    /// stands, never without it, and never twice.
    #[test]
    fn a_question_is_answered_and_its_panel_closed_with_one_esc() {
        let q = "is it tight?";
        let (writing, half, whole) = (drawn(&[], q, "    ✻ Answering…", "esc to close"), drawn(&[], q, "    The roof", SMALL), drawn(&[], q, "    The roof is.", SMALL));
        let none = || "❯ ".to_string();
        // Late or not: read once it is written out, and closed.
        assert_eq!(looked(q, &[none(), writing.clone(), half.clone(), whole.clone()], true, 2_000), (end("The roof is."), 1));
        // Still being written, or not there yet: it goes on, and nothing is pressed.
        assert_eq!(looked(q, &[none(), writing.clone()], true, 2_000), (None, 0));
        // For ten minutes: closed without an answer; never there: no Esc, it would stop the turn.
        assert_eq!(looked(q, std::slice::from_ref(&writing), true, 2_000 + GIVE_UP_MS), (end(""), 1));
        assert_eq!(looked(q, &[none()], true, 2_000 + GIVE_UP_MS), (end(""), 0));
        // Closed by hand: what was read is the answer, but not half of one.
        assert_eq!(looked(q, &[whole.clone(), whole.clone(), none()], true, 2_000), (end("The roof is."), 0));
        assert_eq!(looked(q, &[half, none()], true, 2_000), (end(""), 0));
        // The user's own on top of it is theirs.
        let theirs = drawn(&[q], "and the door?", "    It hangs.", SMALL);
        assert_eq!(looked(q, &[whole.clone(), theirs], true, 2_000), (end(""), 0));
        // It doesn't go: one Esc all the same, and said.
        assert_eq!(looked(q, &[whole], false, 2_000), (Some(End { answer: "The roof is.".into(), stands: true, ..Default::default() }), 1));
        // Something waits behind it: closed at once, for that to show.
        let behind = drawn(&[], q, &format!("    The roof\n\n{BEHIND}"), SMALL);
        assert_eq!(looked(q, &[behind], true, 2_000), (Some(End { request: true, ..Default::default() }), 1));
    }

    /// Its panel went between the look and the key, or one of the user's own
    /// stands in its place by then: no Esc.
    #[test]
    fn no_esc_when_its_panel_went_meanwhile() {
        let q = "is it tight?";
        let behind = drawn(&[], q, &format!("    The roof\n\n{BEHIND}"), SMALL);
        for (then, escs) in [("❯ ".to_string(), 0), (drawn(&[q], "and the door?", "    It hangs.", SMALL), 0), (behind.clone(), 1)] {
            let (reads, pressed) = (Cell::new(0), Cell::new(0));
            let screen = || {
                reads.set(reads.get() + 1);
                if reads.get() == 1 { behind.clone() } else { then.clone() }
            };
            let esc = || pressed.set(pressed.get() + 1);
            look(&mut asked(q), &Hands { screen: &screen, esc: &esc, every: Duration::ZERO }, 2_000).unwrap();
            assert_eq!(pressed.get(), escs, "{then}");
        }
    }

    #[test]
    fn a_panel_is_the_towers_by_its_question() {
        let a = asked("How is it going? In two or three short sentences.");
        let p = |q: &str| Panel { question: q.into(), ..Default::default() };
        assert!(a.owns(&p("How is it going? In two or three short sentences.")) && a.owns(&p("How is it going? In two or…")) && a.owns(&p("How is it going? …")));
        assert!(!a.owns(&p("How is it going?")) && !a.owns(&p("How is the roof…")));
    }

    /// A panel is nothing for the user: the tower's own never; their own, only
    /// when something waits behind it and they left it alone.
    #[test]
    fn a_panel_needs_nobody() {
        let mut b = Book { path: std::env::temp_dir().join(format!("tower-aside-{}.json", std::process::id())), ..Default::default() };
        let (free, behind) = (drawn(&[], "is it tight?", "    It is.", SMALL), drawn(&[], "is it tight?", &format!("    It is.\n\n{BEHIND}"), SMALL));
        assert!(b.needs_nobody("t5", &free, 1_000) && b.needs_nobody("t5", &free, 1_000 + 10 * BEHIND_MS));
        assert!(!b.needs_nobody("t5", "Do you want to proceed?\n❯ 1. Yes\n  2. No", 1_000), "a real prompt");
        // (A look every half a minute.)
        let looks = |b: &mut Book, from: u64, n: u64| (0..n).map(|i| b.needs_nobody("t5", &behind, from + i * 30_000)).collect::<Vec<_>>();
        assert_eq!(looks(&mut b, 1_000, 6), [true, true, true, true, false, false]);
        // Another one, later: its time starts anew.
        assert_eq!(looks(&mut b, 9_000_000, 2), [true, true]);
        b.asked.insert("t5".into(), asked("is it tight?"));
        assert!(looks(&mut b, 18_000_000, 8).iter().all(|q| *q), "the tower's own");
    }

    /// What was asked is there again after a restart.
    #[test]
    fn a_question_outlives_a_restart() {
        let path = std::env::temp_dir().join(format!("tower-aside-kept-{}.json", std::process::id()));
        let mut b = Book::at(path.clone());
        b.asked.insert("t5".into(), Asked { from: Some("t2".into()), ..asked("is it tight?") });
        b.save();
        let again = Book::at(path.clone());
        assert_eq!((again.asked["t5"].question.as_str(), again.asked["t5"].from.as_deref(), again.waited.len()), ("is it tight?", Some("t2"), 0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_late_answer_goes_to_the_session_that_asked() {
        let a = Asked { from: Some("t2".into()), ..asked("is it tight?") };
        let (to, note) = note_of("t5", &a, &end("The roof is.").unwrap()).unwrap();
        assert_eq!((to.as_str(), note.as_str()), ("t2", "[progress] t5 answers your side question \"is it tight?\" late: \"The roof is.\"."));
        assert_eq!(note_of("t5", &asked("is it tight?"), &end("The roof is.").unwrap()), None, "asked by the user: it is kept with the session");
        assert_eq!(note_of("t5", &a, &End::default()), None, "nothing to say");
        assert!(note_of("t5", &a, &End { stands: true, ..Default::default() }).unwrap().1.contains("still stands on t5's screen"));
    }

    /// Something is to be typed: a panel of the user's own holds it back, no panel doesn't.
    #[test]
    fn nothing_is_typed_under_a_panel_of_the_users() {
        let show = |s: &str| drop(SCREENS.lock().unwrap().insert("tw-way".into(), s.into()));
        show("❯ ");
        assert!(make_way("tw-way"));
        show(&drawn(&[], "is it tight?", "    It is.", SMALL));
        assert!(!make_way("tw-way"));
    }
}
