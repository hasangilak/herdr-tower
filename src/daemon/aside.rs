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
//! the session's turn. A screen that can't be read says nothing, and a panel
//! is gone only when two looks running don't show it. A panel of the user's
//! own is theirs: never closed, and nothing is typed under it. Neither is
//! anything to tell the user (`needs_nobody`).

use std::collections::{BTreeMap, HashMap};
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
/// So many looks in a row that can't read the screen, after that: its session is gone.
const BLIND: u32 = 5;
/// Between two looks at a late one.
const LATE_EVERY: Duration = Duration::from_secs(2);
/// What waits behind a panel of the user's own is said in it, and they sit
/// in front of it. Left alone for so long, it is a card.
const BEHIND_MS: u64 = 2 * 60_000;
/// Seen again after more than this, something waiting behind a panel is another.
const BEHIND_GAP_MS: u64 = 90_000;

/// A side question the tower asked. Everybody who looks after it works on
/// this one entry (`visit`), under `hc::typing_within`: its Esc is pressed once.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Asked {
    question: String,
    /// Which session asks (`tower progress` typed in it): a late answer goes there.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    /// Which question it is: the words are the same each time.
    at_ms: u64,
    /// Its panel was on the screen.
    shown: bool,
    /// What the panel answers so far, and for how many looks it has said just that.
    answer: String,
    same: u32,
    /// So many looks in a row showed a screen without its panel, or none at all.
    gone: u32,
    blind: u32,
    /// Something of the session's waits behind it.
    request: bool,
    /// Its Esc: noted before the key goes, and never a second one, unless Herdr refused the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pressed_ms: Option<u64>,
    /// Herdr refused the last one, or its terminal wasn't free for it: nobody knows when it closes.
    refused: bool,
    /// How it ended was told; only its panel stands there still.
    told: bool,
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

    fn late(&self, now: u64) -> bool {
        now.saturating_sub(self.at_ms) > GIVE_UP_MS
    }

    /// A look at a screen that could be read. Whether its panel stands there.
    /// (Another one in its place is the user's: they asked something of their own.)
    fn sees(&mut self, p: Option<&Panel>) -> bool {
        self.blind = 0;
        let Some(p) = p.filter(|p| self.owns(p)) else {
            self.gone += 1;
            return false;
        };
        (self.shown, self.gone) = (true, 0);
        self.request |= p.request;
        if !at_work(&p.answer) {
            self.same = if self.answer == p.answer { self.same + 1 } else { 0 };
            self.answer = p.answer.clone();
        }
        true
    }

    /// Its panel is gone, or never came. (One look may have met the screen as it was drawn anew.)
    fn over(&self, now: u64) -> bool {
        (self.shown || self.late(now)) && self.gone >= 2
    }

    /// The tower closes its panel in a moment: what waits behind that shows then.
    fn closes_soon(&self, now: u64) -> bool {
        self.pressed_ms.is_none() && !self.refused && !self.late(now)
    }

    /// How it ended. `closed`: by the tower, maybe while it was still being
    /// written, so only an answer that is `whole` counts. (Whoever closes it by
    /// hand has read it.)
    fn end(&self, closed: bool, stands: bool) -> End {
        let read = !self.told && (self.whole() || !closed && self.same >= 1);
        End { answer: if read { self.answer.clone() } else { String::new() }, request: self.request, stands }
    }
}

/// How a question ended.
#[derive(Debug, Clone, Default, PartialEq)]
struct End {
    /// Empty: it gave none that is whole, or that was told before.
    answer: String,
    /// Something of the session's waited behind the panel: it shows once that is gone.
    request: bool,
    /// The panel still stands after its one Esc.
    stands: bool,
}

/// The screen, and the one key.
struct Hands<'a> {
    /// None: it can't be read now, which says nothing about a panel.
    screen: &'a dyn Fn() -> Option<String>,
    /// Waits until a key goes in at once (`hc::free`). False: it doesn't.
    free: &'a dyn Fn() -> bool,
    /// False: Herdr refused it. (One that wasn't heard of again may have gone in.)
    esc: &'a dyn Fn() -> bool,
    /// Between two looks whether it is gone.
    every: Duration,
}

#[derive(Default)]
struct Book {
    asked: BTreeMap<String, Asked>,
    /// Those somebody waits for this moment (`ask`), and which question: not looked after here.
    waited: BTreeMap<String, u64>,
    /// How a waited one ended, when somebody else closed its panel (`make_way`).
    ended: BTreeMap<String, End>,
    /// Sessions with something waiting behind a panel nobody closes: since when, and seen last.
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

    /// The question asked of `address` at `at_ms`, if it is still that one.
    fn entry(&mut self, address: &str, at_ms: u64) -> Option<&mut Asked> {
        self.asked.get_mut(address).filter(|a| a.at_ms == at_ms)
    }

    /// Nobody looks after the question asked at `at_ms` any more.
    fn drop_it(&mut self, address: &str, at_ms: u64) {
        if self.entry(address, at_ms).is_some() {
            self.asked.remove(address);
            self.save();
        }
    }

    /// The question of the tower's whose panel is `p`.
    fn own(&self, address: &str, p: &Panel) -> Option<&Asked> {
        self.asked.get(address).filter(|a| a.owns(p))
    }

    /// `needs_nobody`, for what `screen` shows at `now` (None: it can't be read).
    fn needs_nobody(&mut self, address: &str, screen: Option<&str>, now: u64) -> bool {
        let Some(screen) = screen else { return self.asked.get(address).is_some_and(|a| a.shown && a.closes_soon(now)) };
        let Some(p) = panel(screen) else { return false };
        if self.own(address, &p).is_some_and(|a| a.closes_soon(now)) {
            return true;
        }
        // (The session is blocked, so something waits there, whatever words say so.)
        let since = match self.behind.get(address) {
            Some((since, last)) if now.saturating_sub(*last) < BEHIND_GAP_MS => *since,
            _ => now,
        };
        self.behind.insert(address.to_string(), (since, now));
        now.saturating_sub(since) < BEHIND_MS
    }
}

fn held(book: &Mutex<Book>) -> MutexGuard<'_, Book> {
    book.lock().unwrap_or_else(|e| e.into_inner())
}

/// One look at `address`'s screen for the question asked at `at_ms`, and what
/// follows from it: the question with how it ended, once. None: it goes on, or
/// is over already. `now_please`: its panel is in the way of something, and is
/// closed whatever it says.
///
/// Called under `hc::typing_within`, by whoever looks: the one who waits for the
/// answer, the one who looks after late ones, and the queue. All of them work
/// on the entry in the book, so what one did the next one knows.
fn visit(book: &Mutex<Book>, address: &str, at_ms: u64, now_please: bool, h: &Hands, now: u64) -> Option<(Asked, End)> {
    let screen = (h.screen)();
    let asked = {
        let mut b = held(book);
        let a = b.entry(address, at_ms)?;
        let Some(screen) = screen else {
            // (A session that is gone can't be read either: not for ever.)
            a.blind += 1;
            let end = (a.late(now) && a.blind >= BLIND).then(|| (a.clone(), a.end(false, false)))?;
            b.drop_it(address, at_ms);
            return Some(end);
        };
        if !a.sees(panel(&screen).as_ref()) {
            let end = a.over(now).then(|| (a.clone(), a.end(false, false)))?;
            b.drop_it(address, at_ms);
            return Some(end);
        }
        if a.pressed_ms.is_some() {
            // (Pressed by an earlier run, which said nothing of it.)
            if a.told {
                return None;
            }
            let end = (a.clone(), a.end(true, true));
            a.told = true;
            b.save();
            return Some(end);
        }
        // (What waits behind it can't be seen, let alone answered, before it is closed.)
        if !(a.whole() || a.request || a.late(now) || now_please) {
            return None;
        }
        a.clone()
    };
    // Exactly its panel, this very moment: an Esc without it stops the session's turn, or says no to a request
    // that shows by then. So first the terminal, which may keep a key back, and then the look the Esc is for.
    let stands = || Some(panel(&(h.screen)()?).is_some_and(|p| asked.owns(&p)));
    let free = (h.free)();
    if free {
        // (Noted before the key goes, and only now: a tower stopped while it waited has pressed nothing.)
        let mut b = held(book);
        b.entry(address, at_ms)?.pressed_ms = Some(now);
        b.save();
    }
    let there = !free || stands() == Some(true);
    if !free || !there || !(h.esc)() {
        let mut b = held(book);
        let a = b.entry(address, at_ms)?;
        (a.pressed_ms, a.refused) = (None, there);
        // (Refused for ten minutes: the answer doesn't wait for that.)
        let end = (there && a.late(now) && !a.told).then(|| (a.clone(), a.end(true, true)));
        a.told |= end.is_some();
        b.save();
        return end;
    }
    let mut gone = 0;
    for _ in 0..10 {
        thread::sleep(h.every);
        match stands() {
            Some(false) => gone += 1,
            Some(true) => gone = 0,
            None => {}
        }
        if gone == 2 {
            break;
        }
    }
    let mut b = held(book);
    let a = b.entry(address, at_ms)?;
    let end = (a.clone(), a.end(true, gone < 2));
    if gone == 2 {
        b.drop_it(address, at_ms);
    } else {
        a.told = true;
        b.save();
    }
    Some(end)
}

fn shelf() -> &'static Mutex<Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(|| Mutex::new(Book::at(crate::config::state_dir().join("side-questions.json"))))
}

fn book() -> MutexGuard<'static, Book> {
    held(shelf())
}

/// What each made-up session shows, in a test (one that isn't here: its input box).
#[cfg(test)]
pub static SCREENS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// How often Esc was pressed there. It closes a panel, but not one of a session called `…-stands`.
#[cfg(test)]
pub static ESCS: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());

/// All that `address` shows now. None: it can't be read, or nothing is there
/// (which no screen of Claude Code's is).
pub fn screen_of(address: &str) -> Option<String> {
    #[cfg(test)]
    let shown = Some(SCREENS.lock().unwrap_or_else(|e| e.into_inner()).get(address).cloned().unwrap_or("❯ ".into()));
    #[cfg(not(test))]
    let shown = hc::run(&["read", address, "--lines", "0"]).ok().filter(|o| o.code == 0).map(|o| o.stdout);
    shown.filter(|s| !s.trim().is_empty())
}

/// How long the terminal of a panel may take for a key, before it is left for the next look.
const KEY_WITHIN: Duration = Duration::from_secs(10);

/// Whether a key goes into `address` at once.
fn free_in(address: &str) -> bool {
    cfg!(test) || hc::free_within(address, KEY_WITHIN).inspect_err(|e| eprintln!("[progress] {address}: its side question's panel isn't closed yet: {e:#}")).is_ok()
}

/// Esc, typed into `address`. False: refused. A call that was cut off may have pressed it.
fn esc_in(address: &str) -> bool {
    #[cfg(test)]
    {
        *ESCS.lock().unwrap().entry(address.to_string()).or_default() += 1;
        if !address.ends_with("-stands") {
            SCREENS.lock().unwrap().insert(address.into(), "❯ ".into());
        }
        true
    }
    #[cfg(not(test))]
    hc_plain(&["keys", address, "esc"], KEY_WITHIN).map_or(true, |o| o.code <= 0)
}

/// How long a look at a panel waits for whoever is at its terminal (the other sessions wait for this one).
const SOON: Duration = if cfg!(test) { Duration::from_millis(600) } else { hc::SOON };

/// `visit`, with `address`'s screen and its Esc, while nothing else is typed there.
fn look(address: &str, at_ms: u64, now_please: bool) -> Result<Option<(Asked, End)>, hc::NotFree> {
    let _typing = hc::typing_within(address, SOON)?;
    let every = Duration::from_millis(if cfg!(test) { 2 } else { 300 });
    Ok(visit(shelf(), address, at_ms, now_please, &Hands { screen: &|| screen_of(address), free: &|| free_in(address), esc: &|| esc_in(address), every }, crate::history::now_ms()))
}

/// Asks a working Claude Code session `question` with `/btw`, and closes its
/// panel. Err: why there is no answer now (said with the fallback). One that
/// comes later goes to `from`, the session that asks, and into the record.
pub fn ask(address: &str, question: &str, from: Option<&str>) -> Result<String, String> {
    // Whatever is at its terminal now is over first: what follows is looked at as it is when this is typed.
    let typing = hc::typing_within(address, hc::HISTORY_ENDS).map_err(|e| format!("it couldn't be typed: {e}"))?;
    if super::restart::holds(address) {
        return Err("it is being restarted on a Claude Code update".into());
    }
    match screen_of(address) {
        None => return Err("its screen can't be read now".into()),
        Some(s) if panel(&s).is_some() => return Err("a side question is already open on its screen".into()),
        Some(_) => {}
    }
    let question = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let at_ms = crate::history::now_ms();
    {
        // (On disk before it is typed.)
        let mut b = book();
        if b.asked.contains_key(address) {
            return Err("the side question before this one isn't answered yet".into());
        }
        b.asked.insert(address.to_string(), Asked { question: question.clone(), from: from.map(String::from), at_ms, ..Default::default() });
        b.waited.insert(address.to_string(), at_ms);
        b.ended.remove(address);
        b.save();
    }
    let typed = hc_plain(&["send", address, &format!("/btw {question}")], Duration::from_secs(30)).map_err(|e| format!("{e:#}"));
    // (Its panel is closed by whoever looks, under the same lock.)
    drop(typing);
    if let Some(why) = typed.map_or_else(Some, |o| (o.code != 0).then(|| o.stderr.trim().lines().last().unwrap_or("hc send failed").to_string())) {
        let mut b = book();
        b.waited.remove(address);
        b.drop_it(address, at_ms);
        return Err(format!("it couldn't be typed: {why}"));
    }
    let began = Instant::now();
    while began.elapsed() < ANSWER_WITHIN {
        thread::sleep(Duration::from_secs(1));
        // (Closed by somebody else meanwhile, to let something in, or by this look.)
        let ended = book().ended.remove(address);
        if let Some(end) = ended.or_else(|| look(address, at_ms, false).ok().flatten().map(|(_, end)| end)) {
            book().waited.remove(address);
            return waited_for(address, end);
        }
    }
    // Late: looked after from here on (`look_on`).
    let ended = {
        let mut b = book();
        b.waited.remove(address);
        b.ended.remove(address)
    };
    if let Some(end) = ended {
        return waited_for(address, end);
    }
    let then = if from.is_some() { "it comes as a note once it is there" } else { "it is kept with the session once it is there" };
    Err(format!("no answer showed within {} s; {then}", ANSWER_WITHIN.as_secs()))
}

/// What whoever waited for the answer is told.
fn waited_for(address: &str, end: End) -> Result<String, String> {
    after(address, &end);
    if end.answer.is_empty() { Err("its side question was closed before it answered".into()) } else { Ok(end.answer) }
}

/// What waited behind the panel is read now that it is gone; a panel that didn't go is said.
fn after(address: &str, end: &End) {
    if end.stands {
        eprintln!("[progress] {address}: its side question's panel still stands after Esc; not pressed again");
    } else if end.request
        && let Some(read) = READ.get()
    {
        // (Apart: whoever types an answer in may hold what this reads. And once the prompt is
        // drawn, as whenever one comes up.)
        let address = address.to_string();
        thread::spawn(move || {
            thread::sleep(super::asks::DRAWN);
            read(&address)
        });
    }
}

/// Reads a session's dialog again (`Asks::refresh`).
static READ: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// Looks after the questions whose answer is late, also those an earlier run asked.
pub fn start(read: impl Fn(&str) + Send + Sync + 'static) {
    let _ = READ.set(Box::new(read));
    thread::spawn(|| {
        for round in 0u64.. {
            thread::sleep(LATE_EVERY);
            look_on(round);
        }
    });
}

/// (After ten minutes only a panel that doesn't go is left: a look every half a minute is enough.)
fn look_on(round: u64) {
    let now = crate::history::now_ms();
    let late: Vec<(String, u64)> = {
        let b = book();
        let mine = |(address, a): &(&String, &Asked)| !b.waited.contains_key(*address) && (!a.told || !a.late(now) || round.is_multiple_of(15));
        b.asked.iter().filter(mine).map(|(address, a)| (address.clone(), a.at_ms)).collect()
    };
    for (address, at_ms) in late {
        if let Ok(Some((asked, end))) = look(&address, at_ms, false) {
            ended(&address, &asked, end);
        }
    }
}

/// A question is over: whoever waits for it hears so, else its answer goes
/// into the record, and to the session that asked.
fn ended(address: &str, asked: &Asked, end: End) {
    {
        let mut b = book();
        if b.waited.get(address) == Some(&asked.at_ms) {
            b.ended.insert(address.to_string(), end);
            return;
        }
    }
    after(address, &end);
    if !end.answer.is_empty() {
        super::progress::record(address, &end.answer, "btw");
    }
    if let Some((to, note)) = note_of(address, asked, &end) {
        super::sendq::note_to(&to, &note);
    }
}

/// The note for the session that asked, when there is something to say to it.
fn note_of(address: &str, asked: &Asked, end: &End) -> Option<(String, String)> {
    let to = asked.from.clone()?;
    let stands = if end.stands { format!(" Its panel still stands on {address}'s screen: nothing can be typed there until it is closed.") } else { String::new() };
    let said = match end.answer.as_str() {
        "" if end.stands => "no answer".to_string(),
        "" => return None,
        a => format!("\"{a}\""),
    };
    Some((to, format!("[progress] {address} answers your side question \"{}\" late: {said}.{stands}", asked.question)))
}

/// Why nothing can be typed into a session now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InTheWay {
    /// A side question of the user's own is open there.
    Theirs,
    /// The panel of one of the tower's didn't go with its Esc.
    Stands,
    /// Its screen can't be read, so nobody knows what would take the text.
    Unread,
}

impl std::fmt::Display for InTheWay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InTheWay::Theirs => "a side question is open there, and what is typed under its panel is lost: close that first (Esc)",
            InTheWay::Stands => "the panel of a side question of the tower's still stands there, and what is typed under it is lost: close that first (Esc)",
            InTheWay::Unread => "its screen can't be read now",
        })
    }
}

impl std::error::Error for InTheWay {}

impl InTheWay {
    /// What the brain is told of the session at `address`, and to do about it.
    pub fn for_the_brain(self, address: &str) -> String {
        match self {
            InTheWay::Theirs => "a side question is open there, and what is typed under its panel is lost. They go in by themselves once it is closed. Tell me, so that I close it (Esc)".into(),
            InTheWay::Stands => "the panel of a side question of the tower's didn't close, and what is typed under it is lost. They go in by themselves once it is closed. Tell me, so that I close it (Esc)".into(),
            InTheWay::Unread => format!("its screen can't be read. They go in by themselves once it can. Read it (hc read {address}) and tell me if it needs help"),
        }
    }

    /// The same, aloud.
    pub fn aloud(self, name: &str) -> String {
        match self {
            InTheWay::Theirs | InTheWay::Stands => format!("{name} has a side question open, with instructions waiting."),
            InTheWay::Unread => format!("{name}'s screen can't be read, with instructions waiting."),
        }
    }
}

/// Something is to be typed into `address`: the panel of a question of the
/// tower's is closed for it. Err: one stands there still, or nobody can tell.
pub fn make_way(address: &str) -> Result<(), InTheWay> {
    let mut why = InTheWay::Unread;
    for last in [false, false, true] {
        if let Some(screen) = screen_of(address) {
            let Some(p) = panel(&screen) else { return Ok(()) };
            let Some(at_ms) = book().own(address, &p).map(|a| a.at_ms) else { return Err(InTheWay::Theirs) };
            why = InTheWay::Stands;
            match look(address, at_ms, true) {
                Ok(Some((asked, end))) => ended(address, &asked, end),
                Ok(None) => {}
                // Somebody else is at that terminal, and the panel stands there still: at the next round.
                Err(e) => {
                    eprintln!("[progress] {address}: its side question's panel isn't closed yet: {e}");
                    return Err(why);
                }
            }
            // (Gone, or pressed and there still: no use in another look.)
            match book().entry(address, at_ms) {
                None => return Ok(()),
                Some(a) if a.pressed_ms.is_some() => return Err(why),
                Some(_) => {}
            }
        }
        if !last {
            thread::sleep(Duration::from_millis(if cfg!(test) { 2 } else { 300 }));
        }
    }
    Err(why)
}

/// `address` is blocked, and `screen` is what it shows: whether that is only
/// a side question's panel, which is nothing for the user. The tower's own is
/// closed by the tower. In front of their own they sit themselves; when it is
/// left alone for `BEHIND_MS`, what waits behind it is theirs to know after
/// all, and so it is with one of the tower's that doesn't go.
pub fn needs_nobody(address: &str, screen: Option<&str>) -> bool {
    book().needs_nobody(address, screen, crate::history::now_ms())
}

#[cfg(test)]
pub mod tests {
    use super::super::progress::tests::drawn;
    use super::*;
    use std::cell::Cell;

    const SMALL: &str = "c to copy · f to fork · esc to close";
    const BEHIND: &str = "  A request is waiting for your answer. It shows once this panel closes.";

    const Q: &str = "is it tight?";

    fn asked(question: &str) -> Asked {
        Asked { question: question.into(), at_ms: 1_000, ..Default::default() }
    }

    /// A book of its own, with `a` asked of t5.
    fn shelved(name: &str, a: Asked) -> Mutex<Book> {
        let path = std::env::temp_dir().join(format!("tower-aside-{name}-{}.json", std::process::id()));
        Mutex::new(Book { asked: BTreeMap::from([("t5".to_string(), a)]), path, ..Default::default() })
    }

    /// The panel of `Q`: writing, half an answer, the whole one, and that with something waiting behind it.
    fn writing() -> String {
        drawn(&[], Q, "    ✻ Answering…", "esc to close")
    }
    fn half() -> String {
        drawn(&[], Q, "    The roof", SMALL)
    }
    fn whole() -> String {
        drawn(&[], Q, "    The roof is.", SMALL)
    }
    fn behind() -> String {
        drawn(&[], Q, &format!("    The roof\n\n{BEHIND}"), SMALL)
    }
    fn none() -> String {
        "❯ ".into()
    }

    /// `Q`'s looks over `screens`, one each (the last one stays; an empty one
    /// can't be read), until it is over; `closes`: whether an Esc closes the
    /// panel. How it ended, how often Esc was pressed, and whether it is still
    /// in the book.
    fn looked(name: &str, screens: &[String], closes: bool, now: u64) -> (Option<End>, u32, bool) {
        let book = shelved(name, asked(Q));
        let (n, escs) = (Cell::new(0), Cell::new(0));
        let screen = || Some(if escs.get() > 0 && closes { none() } else { screens[n.get().min(screens.len() - 1)].clone() }).filter(|s| !s.is_empty());
        let esc = || {
            escs.set(escs.get() + 1);
            true
        };
        let mut over = None;
        for i in 0..screens.len() + 8 {
            n.set(i);
            if let Some((_, end)) = visit(&book, "t5", 1_000, false, &Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO }, now) {
                assert_eq!(over.replace(end), None, "told once");
            }
        }
        let kept = held(&book).asked.contains_key("t5");
        let _ = std::fs::remove_file(&held(&book).path);
        (over, escs.get(), kept)
    }

    fn end(answer: &str) -> Option<End> {
        Some(End { answer: answer.into(), ..Default::default() })
    }

    #[test]
    fn no_side_question_goes_into_a_session_that_is_restarted() {
        super::super::restart::hold_in_test("bt1", true);
        assert_eq!(ask("bt1", "How far are you?", None).unwrap_err(), "it is being restarted on a Claude Code update");
        super::super::restart::hold_in_test("bt1", false);
    }

    /// Every way a question of the tower's ends: Esc once while its panel
    /// stands, never without it, and never twice.
    #[test]
    fn a_question_is_answered_and_its_panel_closed_with_one_esc() {
        let late = 2_000 + GIVE_UP_MS;
        // Late or not: read once it is written out, and closed.
        assert_eq!(looked("ways", &[none(), writing(), half(), whole()], true, 2_000), (end("The roof is."), 1, false));
        // Still being written, or not there yet: it goes on, and nothing is pressed.
        assert_eq!(looked("ways", &[none(), writing()], true, 2_000), (None, 0, true));
        assert_eq!(looked("ways", &[none(), none(), none(), writing()], true, 2_000), (None, 0, true), "its panel takes a while to come");
        // For ten minutes: closed without an answer; never there: no Esc, it would stop the turn.
        assert_eq!(looked("ways", &[writing()], true, late), (end(""), 1, false));
        assert_eq!(looked("ways", &[none()], true, late), (end(""), 0, false));
        // Closed by hand: what was read is the answer, but not half of one.
        assert_eq!(looked("ways", &[whole(), whole(), none()], true, 2_000), (end("The roof is."), 0, false));
        assert_eq!(looked("ways", &[half(), none()], true, 2_000), (end(""), 0, false));
        // The user's own on top of it is theirs.
        let theirs = drawn(&[Q], "and the door?", "    It hangs.", SMALL);
        assert_eq!(looked("ways", &[whole(), theirs], true, 2_000), (end(""), 0, false));
        // Something waits behind it: closed at once, for that to show.
        assert_eq!(looked("ways", &[behind()], true, 2_000), (Some(End { request: true, ..Default::default() }), 1, false));
        // It doesn't go: one Esc all the same, and said once. It stays in the book.
        assert_eq!(looked("ways", &[whole()], false, 2_000), (Some(End { answer: "The roof is.".into(), stands: true, ..Default::default() }), 1, true));
    }

    /// A screen that can't be read, or one that shows no panel for a moment,
    /// is no panel that went.
    #[test]
    fn a_look_that_fails_forgets_no_panel() {
        let unread = String::new;
        assert_eq!(looked("fails", &[whole(), unread(), whole(), whole(), whole()], true, 2_000), (end("The roof is."), 1, false));
        assert_eq!(looked("fails", &[whole(), none(), whole(), whole(), whole()], true, 2_000), (end("The roof is."), 1, false));
        assert_eq!(looked("fails", &[whole(), none(), unread(), unread(), whole(), none(), whole(), whole()], true, 2_000), (end("The roof is."), 1, false));
        // Never read again: its session is gone, but not before the ten minutes, nor after one such look.
        assert_eq!(looked("fails", &[whole(), whole(), unread()], true, 2_000), (None, 0, true));
        assert_eq!(looked("fails", &[unread()], true, 2_000 + GIVE_UP_MS), (end(""), 0, false));
        assert_eq!(looked("fails", &[unread(), unread(), unread(), writing()], true, 2_000 + GIVE_UP_MS), (end(""), 1, false), "a few of them are no end");
        // Those of long ago don't count: it was read in between.
        let book = shelved("blind", asked(Q));
        let at = |screen: String, now: u64| {
            let shown = || Some(screen.clone()).filter(|s| !s.is_empty());
            let esc = || panic!("nothing to close");
            visit(&book, "t5", 1_000, false, &Hands { screen: &shown, free: &|| true, esc: &esc, every: Duration::ZERO }, now)
        };
        assert!((0..BLIND).all(|_| at(unread(), 2_000).is_none()));
        assert!(at(writing(), 2_000).is_none() && at(unread(), 2_000 + GIVE_UP_MS).is_none());
        assert!(held(&book).asked.contains_key("t5"));
        // What was read before that is its answer.
        let book = shelved("unread", Asked { shown: true, answer: "The roof is.".into(), same: 1, ..asked(Q) });
        let screen = || None;
        let esc = || panic!("nobody sees its panel");
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
        let ends: Vec<_> = (0..2 * BLIND).filter_map(|_| visit(&book, "t5", 1_000, false, &hands, 2_000 + GIVE_UP_MS)).map(|(_, e)| e).collect();
        assert_eq!((ends, held(&book).asked.len()), (vec![end("The roof is.").unwrap()], 0));
        std::fs::remove_file(&held(&book).path).unwrap();
    }

    /// Its panel went between the look and the key, or one of the user's own
    /// stands in its place by then, or nobody can tell: no Esc, and the next
    /// look decides anew.
    #[test]
    fn no_esc_when_its_panel_went_meanwhile() {
        for (then, escs) in [(Some(none()), 0), (Some(drawn(&[Q], "and the door?", "    It hangs.", SMALL)), 0), (None, 0), (Some(behind()), 1)] {
            let book = shelved("meanwhile", asked(Q));
            let (reads, pressed) = (Cell::new(0), Cell::new(0));
            let screen = || {
                reads.set(reads.get() + 1);
                if reads.get() == 1 { Some(behind()) } else { then.clone() }
            };
            let esc = || {
                pressed.set(pressed.get() + 1);
                true
            };
            let told = visit(&book, "t5", 1_000, false, &Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO }, 2_000);
            assert_eq!((pressed.get(), told.is_some()), (escs, escs == 1), "{then:?}");
            assert_eq!(held(&book).asked["t5"].pressed_ms.is_some(), escs == 1, "{then:?}");
            let _ = std::fs::remove_file(&held(&book).path);
        }
    }

    /// An Esc Herdr refuses was never pressed: the next look presses it. One
    /// that was cut off may have been, so it is the only one. And it is noted
    /// on disk before the key goes.
    #[test]
    fn only_a_refused_esc_is_pressed_again() {
        for (goes, escs) in [(false, 3), (true, 1)] {
            let book = shelved(if goes { "goes" } else { "refused" }, asked(Q));
            let path = held(&book).path.clone();
            let pressed = Cell::new(0);
            let esc = || {
                pressed.set(pressed.get() + 1);
                assert!(Book::at(path.clone()).asked["t5"].pressed_ms.is_some(), "on disk by then");
                goes
            };
            let screen = || Some(behind());
            let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
            let told: Vec<_> = (0..3).filter_map(|i| visit(&book, "t5", 1_000, false, &hands, 2_000 + i)).collect();
            assert_eq!((pressed.get(), told.len()), (escs, usize::from(goes)));
            assert_eq!(Book::at(path.clone()).asked["t5"].pressed_ms.is_some(), goes);
            // What waits behind it: nobody can say any more when that shows, so its two minutes count.
            let looks: Vec<bool> = (0..6).map(|i| held(&book).needs_nobody("t5", Some(&behind()), 3_000 + i * 30_000)).collect();
            assert_eq!(looks, [true, true, true, true, false, false], "{goes}");
            // Refused for ten minutes: told all the same, once, that it stands there.
            let after: Vec<_> = (0..3).filter_map(|i| visit(&book, "t5", 1_000, false, &hands, 2_000 + GIVE_UP_MS + i)).map(|(_, e)| e.stands).collect();
            assert_eq!(after, if goes { vec![] } else { vec![true] });
            std::fs::remove_file(path).unwrap();
        }
    }

    /// Somebody types into the session as it is to be asked: the question waits for that, and is for what shows then.
    #[test]
    fn a_side_question_waits_for_whoever_types_there() {
        let at = "tw-ask-waits";
        let asked = {
            let _typing = hc::typing_within(at, hc::HISTORY_ENDS).unwrap();
            let asked = std::thread::spawn(move || ask(at, Q, None));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!asked.is_finished(), "it waits");
            SCREENS.lock().unwrap().insert(at.into(), behind());
            asked
        };
        assert_eq!(asked.join().unwrap(), Err("a side question is already open on its screen".into()));
        SCREENS.lock().unwrap().remove(at);
    }

    /// A look above the screen that began while the session was at rest keeps a key back. The Esc is only pressed
    /// once a key goes in at once, and on what shows then: with the panel closed by then and a request in its
    /// place, or a turn at work, it would say no to that, or stop it.
    #[test]
    fn an_esc_that_would_wait_is_not_pressed() {
        let book = shelved("kept-back", asked(Q));
        let (goes, pressed, shows) = (Cell::new(false), Cell::new(0), std::cell::RefCell::new(behind()));
        let esc = || {
            pressed.set(pressed.get() + 1);
            *shows.borrow_mut() = none();
            true
        };
        let screen = || Some(shows.borrow().clone());
        let path = held(&book).path.clone();
        let free = || {
            assert_eq!(Book::at(path.clone()).asked.get("t5").and_then(|a| a.pressed_ms), None, "not noted while it waits");
            goes.get()
        };
        let hands = Hands { screen: &screen, free: &free, esc: &esc, every: Duration::ZERO };
        let look = |now: u64| visit(&book, "t5", 1_000, false, &hands, now);
        assert!(look(2_000).is_none() && look(3_000).is_none());
        let kept = held(&book).asked["t5"].clone();
        assert_eq!((pressed.get(), kept.pressed_ms, kept.refused), (0, None, true), "nobody pressed it, and it is tried again");
        // It is free now, and the user closed the panel while that was found out: what it hid shows.
        let free = || {
            *shows.borrow_mut() = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n".into();
            true
        };
        let hands = Hands { screen: &screen, free: &free, esc: &esc, every: Duration::ZERO };
        visit(&book, "t5", 1_000, false, &hands, 4_000);
        assert_eq!(pressed.get(), 0, "not at a request");
        // Free, and it stands there still: closed.
        *shows.borrow_mut() = behind();
        goes.set(true);
        let free = || goes.get();
        let hands = Hands { screen: &screen, free: &free, esc: &esc, every: Duration::ZERO };
        let end = visit(&book, "t5", 1_000, false, &hands, 5_000);
        assert_eq!((pressed.get(), end.is_some_and(|(_, e)| !e.stands)), (1, true));
        std::fs::remove_file(&path).unwrap();
    }

    /// An earlier run pressed it and ended before it saw the panel go: no
    /// second one, and it is said that it stands there.
    #[test]
    fn an_esc_of_an_earlier_run_is_not_pressed_again() {
        let book = shelved("earlier", Asked { shown: true, pressed_ms: Some(1_500), ..asked(Q) });
        let screen = || Some(behind());
        let esc = || panic!("pressed twice");
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
        let told: Vec<_> = (0..3).filter_map(|_| visit(&book, "t5", 1_000, false, &hands, 2_000)).map(|(_, e)| e).collect();
        assert_eq!(told, [End { request: true, stands: true, ..Default::default() }]);
        std::fs::remove_file(&held(&book).path).unwrap();
    }

    /// Its answer was told while its panel still stood there: once that goes,
    /// the question is over, and nothing is told again.
    #[test]
    fn an_answer_that_was_told_is_not_told_again() {
        let told = Asked { shown: true, answer: "The roof is.".into(), same: 2, pressed_ms: Some(1_500), told: true, ..asked(Q) };
        let book = shelved("told", told);
        let screen = || Some(none());
        let esc = || panic!("nothing to close");
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
        let ends: Vec<_> = (0..4).filter_map(|_| visit(&book, "t5", 1_000, false, &hands, 2_000)).map(|(_, e)| e.answer).collect();
        assert_eq!((ends, held(&book).asked.len()), (vec![String::new()], 0));
        std::fs::remove_file(&held(&book).path).unwrap();
    }

    /// Closed for something that is to go in: an answer that may still have
    /// been written is none, one that stood there for a while is.
    #[test]
    fn half_an_answer_is_none_when_the_tower_closes_it() {
        for (looks, answer) in [(1, ""), (2, "The roof is.")] {
            let book = shelved("way", asked(Q));
            let pressed = Cell::new(0);
            let screen = || Some(if pressed.get() > 0 { none() } else { whole() });
            let esc = || {
                pressed.set(pressed.get() + 1);
                true
            };
            let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
            for _ in 0..looks {
                assert!(visit(&book, "t5", 1_000, false, &hands, 2_000).is_none());
            }
            let (_, end) = visit(&book, "t5", 1_000, true, &hands, 2_000).unwrap();
            assert_eq!((end.answer.as_str(), end.stands, pressed.get(), held(&book).asked.len()), (answer, false, 1, 0));
            let _ = std::fs::remove_file(&held(&book).path);
        }
    }

    /// The words of `tower progress` are the same each time: what is known of
    /// one question never ends the next one.
    #[test]
    fn a_look_at_an_earlier_question_leaves_the_next_one_alone() {
        let book = shelved("next", Asked { at_ms: 5_000, ..asked(Q) });
        let screen = || Some(whole());
        let esc = || panic!("not its panel");
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, every: Duration::ZERO };
        for _ in 0..4 {
            assert!(visit(&book, "t5", 1_000, true, &hands, 6_000).is_none());
        }
        held(&book).drop_it("t5", 1_000);
        assert_eq!(held(&book).asked["t5"].same, 0);
    }

    /// Somebody else is at a terminal (a look above its screen, or typing) as the tower's own panel there is to be
    /// closed for something: no Esc goes, whoever wants to type hears soon that it stands there still, and it is
    /// closed at the next round.
    #[test]
    fn a_panel_is_closed_once_nobody_else_is_at_its_terminal() {
        let (at, at_ms) = ("tw-way-busy", crate::history::now_ms());
        SCREENS.lock().unwrap().insert(at.into(), whole());
        book().asked.insert(at.into(), Asked { at_ms, ..asked(Q) });
        {
            let _typing = hc::typing_within(at, hc::HISTORY_ENDS).unwrap();
            let from = Instant::now();
            assert_eq!(thread::scope(|s| s.spawn(|| make_way(at)).join().unwrap()), Err(InTheWay::Stands));
            assert!(from.elapsed() < SOON * 2, "{:?}", from.elapsed());
            assert!(!ESCS.lock().unwrap().contains_key(at));
        }
        assert_eq!(make_way(at), Ok(()));
        assert_eq!(ESCS.lock().unwrap()[at], 1);
        SCREENS.lock().unwrap().remove(at);
    }

    /// Whoever asks waits, the queue wants to type, and the one who looks after
    /// late ones comes by, all at once, and the panel doesn't go: one Esc in all.
    #[test]
    fn many_who_look_press_one_esc() {
        let address = "tw-many-stands";
        let at_ms = crate::history::now_ms();
        SCREENS.lock().unwrap().insert(address.into(), behind());
        {
            let mut b = book();
            b.asked.insert(address.into(), Asked { at_ms, ..asked(Q) });
            b.waited.insert(address.into(), at_ms);
        }
        let ends: Vec<End> = thread::scope(|s| {
            let ways: Vec<_> = (0..3).map(|_| s.spawn(|| (0..4).map(|_| make_way(address)).collect::<Vec<_>>())).collect();
            let looks: Vec<_> = (0..3).map(|_| s.spawn(|| (0..4).filter_map(|_| look(address, at_ms, false).ok().flatten()).map(|(_, e)| e).collect::<Vec<_>>())).collect();
            for w in ways {
                assert!(w.join().unwrap().iter().all(|w| *w == Err(InTheWay::Stands)));
            }
            looks.into_iter().flat_map(|l| l.join().unwrap()).collect()
        });
        assert_eq!(ESCS.lock().unwrap()[address], 1);
        // Whoever pressed it, the one who waits hears how it ended, once.
        let kept = book().ended.remove(address);
        assert_eq!(ends.len() + usize::from(kept.is_some()), 1);
        assert!(ends.into_iter().chain(kept).all(|e| e.stands && e.request));
        // And what waits behind it is the user's to know after two minutes.
        let now = crate::history::now_ms();
        let looks: Vec<bool> = (0..6).map(|i| book().needs_nobody(address, Some(&behind()), now + i * 30_000)).collect();
        assert_eq!(looks, [true, true, true, true, false, false]);
        SCREENS.lock().unwrap().remove(address);
        let mut b = book();
        b.waited.remove(address);
        b.drop_it(address, at_ms);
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
        let mut b = Book::default();
        assert!(!b.needs_nobody("t5", Some("Do you want to proceed?\n❯ 1. Yes\n  2. No"), 1_000), "a real prompt");
        assert!(!b.needs_nobody("t5", None, 1_000), "nobody can tell");
        // (A look every half a minute.)
        let looks = |b: &mut Book, screen: &str, from: u64, n: u64| (0..n).map(|i| b.needs_nobody("t5", Some(screen), from + i * 30_000)).collect::<Vec<_>>();
        assert_eq!(looks(&mut b, &behind(), 1_000, 6), [true, true, true, true, false, false]);
        // Another one, later: its time starts anew.
        assert_eq!(looks(&mut b, &behind(), 9_000_000, 2), [true, true]);
        // It is blocked, so something waits there, also when the panel doesn't say so in these words.
        assert_eq!(looks(&mut b, &whole(), 18_000_000, 6), [true, true, true, true, false, false]);
        // The tower's own is closed by the tower...
        let mut b = Book::default();
        b.asked.insert("t5".into(), Asked { shown: true, ..asked(Q) });
        assert!(looks(&mut b, &behind(), 2_000, 8).iter().all(|q| *q) && b.needs_nobody("t5", None, 2_000));
        // ...but one that never showed says nothing of a screen that can't be read,
        b.asked.insert("t5".into(), asked(Q));
        assert!(!b.needs_nobody("t5", None, 2_000));
        // and one of the user's own is theirs, also while the tower's is still to come.
        let theirs = drawn(&[], "and the door?", &format!("    It hangs.\n\n{BEHIND}"), SMALL);
        assert_eq!(looks(&mut b, &theirs, 2_000, 6), [true, true, true, true, false, false]);
        // ...unless its Esc didn't close it, or it is ten minutes old: then it hides nothing for good.
        b.asked.insert("t5".into(), Asked { shown: true, pressed_ms: Some(1_500), ..asked(Q) });
        assert_eq!(looks(&mut b, &behind(), 27_000_000, 6), [true, true, true, true, false, false]);
        b.asked.insert("t5".into(), Asked { shown: true, ..asked(Q) });
        assert_eq!(looks(&mut b, &behind(), 36_000_000, 6), [true, true, true, true, false, false]);
        assert!(!b.needs_nobody("t5", None, 36_000_000));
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
        assert_eq!(make_way("tw-way"), Ok(()));
        show(&whole());
        assert_eq!(make_way("tw-way"), Err(InTheWay::Theirs));
        show("");
        assert_eq!(make_way("tw-way"), Err(InTheWay::Unread));
        assert!(!ESCS.lock().unwrap().contains_key("tw-way"));
        SCREENS.lock().unwrap().remove("tw-way");
    }

    /// For other tests: the tower's own question, its panel on the screen of `address`.
    pub fn asked_there(address: &str, question: &str, screen: String) {
        SCREENS.lock().unwrap().insert(address.into(), screen);
        book().asked.insert(address.into(), Asked { at_ms: crate::history::now_ms(), ..asked(question) });
    }

    /// One of the tower's own makes way at once, and its question is over.
    #[test]
    fn the_towers_own_panel_makes_way() {
        let (address, at_ms) = ("tw-own", crate::history::now_ms());
        SCREENS.lock().unwrap().insert(address.into(), writing());
        book().asked.insert(address.into(), Asked { at_ms, ..asked(Q) });
        assert_eq!(make_way(address), Ok(()));
        assert_eq!(ESCS.lock().unwrap()[address], 1);
        assert!(!book().asked.contains_key(address));
        assert_eq!(make_way(address), Ok(()));
        assert_eq!(ESCS.lock().unwrap()[address], 1);
        // Whoever waits for its answer hears that it is over.
        SCREENS.lock().unwrap().insert(address.into(), writing());
        {
            let mut b = book();
            b.asked.insert(address.into(), Asked { at_ms, ..asked(Q) });
            b.waited.insert(address.into(), at_ms);
        }
        assert_eq!(make_way(address), Ok(()));
        let mut b = book();
        assert_eq!((b.ended.remove(address), b.waited.remove(address)), (Some(End::default()), Some(at_ms)));
        SCREENS.lock().unwrap().remove(address);
    }
}
