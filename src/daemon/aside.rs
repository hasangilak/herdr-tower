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
//!
//! Where Claude Code has a side chat (`progress::Chat`), `/btw` is asked in
//! that. The typing stays in it after a question, so what is typed next would
//! be one more question there. It is closed too, once it answered, and by its
//! own keys: an Esc never closes it, and may stop the turn. The tower closes
//! only a chat that is all its own, with nothing half typed in it (`shut`),
//! and asks nothing where one of the user's is open. One that can't be closed
//! now is tried again later, and nobody is asked about it.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::progress::{Chat, Panel, Typing, at_work, chat, hc_plain, panel};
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
/// Between two tries to close a side chat.
const AGAIN_MS: u64 = 30_000;
/// And while it can't be told whose it is. (That may take a look at the whole transcript.)
const UNSURE_AGAIN_MS: u64 = 10 * 60_000;
/// Seen again after more than this, something waiting behind a panel is another.
const BEHIND_GAP_MS: u64 = 90_000;

/// What stands open on a session's screen, and may take what is typed.
#[derive(Debug, Clone, PartialEq)]
enum Open {
    Panel(Panel),
    Chat(Chat),
}

/// (A panel over the input box is in front of a chat beside it.)
fn open(screen: &str) -> Option<Open> {
    panel(screen).map(Open::Panel).or_else(|| chat(screen).map(Open::Chat))
}

/// The same question, however a narrow chat wraps it. (`/btw` stands before one that was typed in the chat itself.)
fn same_question(shown: &str, asked: &str) -> bool {
    let plain = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let shown = shown.trim();
    plain(shown.strip_prefix("/btw ").unwrap_or(shown)) == plain(asked)
}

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
    /// The tower's other questions in the same side chat.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mine: Vec<String>,
    /// When its side chat was tried to be closed last.
    #[serde(skip_serializing_if = "Option::is_none")]
    tried_ms: Option<u64>,
    /// So much of its side chat was under what showed at the last look.
    #[serde(skip)]
    under: usize,
    /// It couldn't be told that all of its side chat is the tower's, with the session at rest: first, and last.
    #[serde(skip)]
    unsure: Option<(u64, u64)>,
}

impl Asked {
    /// `p` is this question's panel (Claude Code cuts a long one with `…`).
    fn owns(&self, p: &Panel) -> bool {
        match p.question.strip_suffix('…') {
            Some(start) => self.question.starts_with(start.trim_end()),
            None => self.question == p.question,
        }
    }

    /// Something of the user's may be in its side chat. (Its transcript has the chat a moment after a turn's
    /// end, so once isn't enough.)
    fn unsure(&self) -> bool {
        self.unsure.is_some_and(|(first, last)| last.saturating_sub(first) >= AGAIN_MS)
    }

    /// The same answer three looks running: written out.
    fn whole(&self) -> bool {
        self.same >= 2
    }

    fn late(&self, now: u64) -> bool {
        now.saturating_sub(self.at_ms) > GIVE_UP_MS
    }

    /// This question in a side chat, as its panel would show it.
    fn in_chat(&self, c: &Chat) -> Option<Panel> {
        let (_, answer) = c.said.iter().rev().find(|(q, _)| same_question(q, &self.question))?;
        Some(Panel { question: self.question.clone(), answer: answer.clone(), request: false })
    }

    /// Every question a side chat shows is the tower's.
    fn all_mine(&self, c: &Chat) -> bool {
        !c.said.is_empty() && c.said.iter().all(|(q, _)| q.is_empty() || self.asked_it(q))
    }

    fn asked_it(&self, q: &str) -> bool {
        std::iter::once(&self.question).chain(&self.mine).any(|a| same_question(q, a))
    }

    /// The tower may close this chat: it is all its own, and nothing is half
    /// typed in it. What is scrolled away counts too: one row over what shows is
    /// no question with its answer, but under it anything may stand, however
    /// new the tower's question is. Else its transcript says it, which has the
    /// whole chat once the turn is over.
    fn may_close(&self, c: &Chat, h: &Hands) -> bool {
        if c.draft || c.request || c.typing == Typing::Unknown || !self.all_mine(c) {
            return false;
        }
        let first = c.over <= 1 && !c.said[0].0.is_empty();
        first && c.under == 0 || (h.rest)() && (h.kept)().is_some_and(|all| {
            let newest = c.said.iter().rev().find(|(q, _)| !q.is_empty());
            all.iter().all(|(q, _)| self.asked_it(q)) && all.last().is_some_and(|(q, _)| newest.is_none_or(|(n, _)| same_question(n, q)))
        })
    }

    /// A look at a screen that could be read. Whether its panel stands there.
    /// (Another one in its place is the user's: they asked something of their own.)
    fn sees(&mut self, o: Option<&Open>) -> bool {
        self.blind = 0;
        let (p, coming, under) = match o {
            Some(Open::Panel(p)) => (self.owns(p).then(|| p.clone()), false, 0),
            Some(Open::Chat(c)) => (self.in_chat(c), c.coming, c.under),
            None => (None, false, 0),
        };
        let Some(p) = p else {
            self.gone += 1;
            return false;
        };
        (self.shown, self.gone) = (true, 0);
        self.request |= p.request;
        if !at_work(&p.answer) {
            // (A long one goes on under what a chat shows of it.)
            self.same = if self.answer == p.answer && self.under == under && !coming { self.same + 1 } else { 0 };
            (self.answer, self.under) = (p.answer.clone(), under);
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
    /// Keys for its side chat, one after the other. False: Herdr refused them.
    keys: &'a dyn Fn(&[&str]) -> bool,
    /// Whether the session is at rest: no prompt can come up this very moment.
    rest: &'a dyn Fn() -> bool,
    /// The whole side chat, by the session's transcript (`arrived::side_chat`).
    kept: &'a dyn Fn() -> Option<Vec<(String, String)>>,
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

    /// A question of the tower's isn't over there yet: its answer is to come, or somebody is about to hear it.
    fn waits(&self, address: &str) -> bool {
        self.waited.contains_key(address) || self.asked.get(address).is_some_and(|a| !a.told || a.pressed_ms.is_some())
    }

    /// Nobody looks after the question asked at `at_ms` any more.
    fn drop_it(&mut self, address: &str, at_ms: u64) {
        if self.entry(address, at_ms).is_some() {
            self.asked.remove(address);
            self.save();
        }
    }

    /// The question of the tower's whose panel is open there, or whose side chat, with nothing half typed in it.
    fn own(&self, address: &str, o: &Open) -> Option<&Asked> {
        self.asked.get(address).filter(|a| match o {
            Open::Panel(p) => a.owns(p),
            Open::Chat(c) => a.all_mine(c) && !c.draft && !a.unsure(),
        })
    }

    /// `needs_nobody`, for what `screen` shows at `now` (None: it can't be read).
    fn needs_nobody(&mut self, address: &str, screen: Option<&str>, now: u64) -> bool {
        let Some(screen) = screen else { return self.asked.get(address).is_some_and(|a| a.shown && a.closes_soon(now)) };
        let Some(o) = open(screen) else { return false };
        // (A side chat takes nothing from the session, but for a request behind what is half typed in it.)
        if matches!(&o, Open::Chat(c) if !c.request) {
            return false;
        }
        // (The tower's own chat stays too, while something waits behind it.)
        if matches!(o, Open::Panel(_)) && self.own(address, &o).is_some_and(|a| a.closes_soon(now)) {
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
    let mut its_chat = None;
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
        let o = open(&screen);
        if !a.sees(o.as_ref()) {
            let end = a.over(now).then(|| (a.clone(), a.end(false, false)))?;
            b.drop_it(address, at_ms);
            return Some(end);
        }
        if let Some(Open::Chat(c)) = o {
            if a.told && !a.all_mine(&c) {
                // Somebody went on in it: theirs now.
                b.drop_it(address, at_ms);
                return None;
            }
            let between = if a.unsure() { UNSURE_AGAIN_MS } else { AGAIN_MS };
            let soon = a.tried_ms.is_some_and(|t| now.saturating_sub(t) < between);
            if !(now_please || a.told && !soon || !a.told && (a.whole() || a.late(now))) {
                return None;
            }
            a.tried_ms = Some(now);
            its_chat = Some((c, a.clone()));
        } else if a.pressed_ms.is_some() {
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
        if its_chat.is_none() && !(a.whole() || a.request || a.late(now) || now_please) {
            return None;
        }
        a.clone()
    };
    if let Some((c, asked)) = its_chat {
        return chat_over(book, address, asked, &c, h, now);
    }
    // Exactly its panel, this very moment: an Esc without it stops the session's turn, or says no to a request
    // that shows by then. So first the terminal, which may keep a key back, and then the look the Esc is for.
    let stands = || Some(matches!(open(&(h.screen)()?), Some(Open::Panel(p)) if asked.owns(&p)));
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

/// Its side chat `c` answered `asked`, or is to be closed whatever it says: how it ended, once. (It is told
/// that whether or not the chat can be closed now. One that can't stays in the book, and is tried again.)
fn chat_over(book: &Mutex<Book>, address: &str, mut asked: Asked, c: &Chat, h: &Hands, now: u64) -> Option<(Asked, End)> {
    // (Before it is closed: the transcript forgets it then.)
    if asked.whole() && !asked.told && c.under > 0 {
        let all = (h.rest)().then(|| (h.kept)()).flatten().unwrap_or_default();
        let whole = all.into_iter().rev().find(|(q, a)| same_question(q, &asked.question) && !a.trim().is_empty());
        asked.answer = whole.map_or_else(|| format!("{} …", asked.answer), |(_, a)| a.trim().to_string());
    }
    let closed = shut(&asked, c, h);
    let whose = !closed && !c.draft && !c.request && c.typing != Typing::Unknown && (h.rest)();
    let unsure = whose.then(|| !asked.may_close(c, h));
    if let Some(unsure) = unsure {
        let mut b = held(book);
        let a = b.entry(address, asked.at_ms)?;
        a.unsure = unsure.then(|| (a.unsure.map_or(now, |(first, _)| first), now));
    }
    if !(closed || asked.whole() || asked.late(now)) {
        // (It was in the way of something, and stays: its answer goes on being waited for.)
        return None;
    }
    let end = asked.end(closed, false);
    let mut b = held(book);
    let a = b.entry(address, asked.at_ms)?;
    let first = !a.told;
    a.told = true;
    if closed {
        b.drop_it(address, asked.at_ms);
    } else {
        b.save();
    }
    drop(b);
    if first && !closed {
        super::progress::record(address, "The side chat of this question isn't closed yet: tried again at the next quiet moment.", "open");
    }
    first.then_some((asked, end))
}

/// Closes the side chat of the tower's own question by its own keys. True: two
/// looks running don't show it any more.
///
/// `ctrl+x x` closes it only while the typing goes to it, as it does after a
/// question. It does nothing anywhere else, a prompt included, so it may be
/// pressed while the session works. `ctrl+x tab` gives it the typing first.
/// That moves the cursor of a prompt, from yes to no: only at rest, when none
/// can come up. And only while nothing is half typed in the session's own box:
/// whoever writes there would go on in the chat, and their Enter would ask it
/// half of their message. The chat is in nobody's way until then. Each key is
/// for what shows that very moment.
///
/// (Should the look before `ctrl+x x` say no after that, the typing stays in
/// the chat: only for somebody who began to type within that half second.)
fn shut(asked: &Asked, c: &Chat, h: &Hands) -> bool {
    if c.typing == Typing::Session && !(h.rest)() || !asked.may_close(c, h) {
        return false;
    }
    let shows = || match open(&(h.screen)()?) {
        Some(Open::Chat(c)) => Some(Some(c)),
        Some(Open::Panel(_)) => None,
        None => Some(None),
    };
    let ready = |to: Typing| shows().flatten().is_some_and(|c| c.typing == to && asked.may_close(&c, h));
    if !(h.free)() {
        return false;
    }
    if ready(Typing::Session) {
        let writes = || (h.screen)().and_then(|s| crate::restart::read(&s)).is_none_or(|s| !s.typed.is_empty());
        if writes() || !(h.rest)() || !(h.keys)(&["ctrl+x", "tab"]) {
            return false;
        }
        thread::sleep(h.every);
    }
    if !ready(Typing::Chat) || !(h.keys)(&["ctrl+x", "x"]) {
        return false;
    }
    let mut gone = 0;
    for _ in 0..10 {
        thread::sleep(h.every);
        match shows() {
            Some(None) => gone += 1,
            Some(Some(_)) => gone = 0,
            None => {}
        }
        if gone == 2 {
            return true;
        }
    }
    false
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
    let shown = Some(tests::shown(address));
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

/// Keys, one after the other, typed into `address`. False: refused.
fn keys_in(address: &str, keys: &[&str]) -> bool {
    #[cfg(test)]
    return tests::pressed(address, keys);
    #[cfg(not(test))]
    {
        let args: Vec<&str> = ["keys", address].iter().chain(keys).copied().collect();
        hc_plain(&args, KEY_WITHIN).is_ok_and(|o| o.code == 0)
    }
}

/// Whether the session at `address` is at rest.
fn rests(address: &str) -> bool {
    cfg!(test) || hc::get(address).is_some_and(|t| hc::status_live(&t).ready())
}

/// The whole side chat of `address`, by its transcript.
fn kept_of(address: &str) -> Option<Vec<(String, String)>> {
    #[cfg(test)]
    return tests::KEPT.lock().unwrap_or_else(|e| e.into_inner()).get(address).cloned();
    #[cfg(not(test))]
    super::arrived::side_chat(address)
}

/// What the tower asked `address` aside before, by its record; and what it asks when nobody says what.
fn asked_before(address: &str) -> Vec<String> {
    #[cfg(test)]
    return tests::BEFORE.lock().unwrap_or_else(|e| e.into_inner()).get(address).cloned().unwrap_or_default();
    #[cfg(not(test))]
    {
        let asked = |e: &crate::history::Entry| e.kind == "progress" && e.session.as_deref() == Some(address) && e.status.as_deref().is_some_and(|s| s.starts_with("asked:"));
        let mut all: std::collections::BTreeSet<String> = crate::history::load_tail(RECORD_BYTES).into_iter().filter(asked).map(|e| e.text).collect();
        all.insert(super::progress::DEFAULT_QUESTION.into());
        all.into_iter().collect()
    }
}

/// How far back the record is read for that.
#[cfg(not(test))]
const RECORD_BYTES: u64 = 32 * 1024 * 1024;

/// How long a look at a panel waits for whoever is at its terminal (the other sessions wait for this one).
const SOON: Duration = if cfg!(test) { Duration::from_millis(600) } else { hc::SOON };

/// `visit`, with `address`'s screen and its Esc, while nothing else is typed there.
fn look(address: &str, at_ms: u64, now_please: bool) -> Result<Option<(Asked, End)>, hc::NotFree> {
    let _typing = hc::typing_within(address, SOON)?;
    // (No key into one that is being restarted: what shows there next takes it.)
    if super::restart::holds(address) {
        return Ok(None);
    }
    let every = Duration::from_millis(if cfg!(test) { 2 } else { 300 });
    let hands = Hands {
        screen: &|| screen_of(address),
        free: &|| free_in(address),
        esc: &|| esc_in(address),
        keys: &|keys| keys_in(address, keys),
        rest: &|| rests(address),
        kept: &|| kept_of(address),
        every,
    };
    Ok(visit(shelf(), address, at_ms, now_please, &hands, crate::history::now_ms()))
}

/// The side chat that stands at `address` when the tower knows nothing of it
/// any more: when every question in it was the tower's, it is looked after
/// again, and closed at a quiet moment. (A tower that didn't know that kind
/// left its own open.)
fn adopt(address: &str) {
    if book().asked.contains_key(address) {
        return;
    }
    let Some(Open::Chat(c)) = screen_of(address).as_deref().and_then(open) else { return };
    let Some((newest, _)) = c.said.iter().rev().find(|(q, _)| !q.is_empty()) else { return };
    let mine = asked_before(address);
    // (Told long ago, so nobody waits for its answer: tried every half a minute.)
    let at_ms = crate::history::now_ms().saturating_sub(GIVE_UP_MS + 1);
    let a = Asked { question: newest.clone(), mine, at_ms, shown: true, told: true, ..Default::default() };
    let theirs = c.said.iter().any(|(q, _)| !q.is_empty() && !a.mine.iter().any(|m| same_question(q, m)));
    let mut b = book();
    if theirs || b.asked.contains_key(address) {
        return;
    }
    eprintln!("[progress] {address}: a side chat of the tower's own still stands there; closed at a quiet moment");
    b.asked.insert(address.to_string(), a);
    b.save();
}

/// Why nothing is asked while an earlier question of the tower's isn't over.
const NOT_ANSWERED: &str = "the side question before this one isn't answered yet";

/// A question as it is typed: on one line, each word as `hc::clean` has it, with one space between two. (The panel shows
/// it that way, and it is known by that.)
fn as_typed(question: &str) -> String {
    question.split_whitespace().map(hc::clean).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Asks a working Claude Code session `question` with `/btw`, and closes its
/// panel. Err: why there is no answer now (said with the fallback). One that
/// comes later goes to `from`, the session that asks, and into the record.
///
/// Where a side chat of the user's own is open, also one that is hidden now,
/// nothing is asked: it would go into that.
pub fn ask(address: &str, question: &str, from: Option<&str>) -> Result<String, String> {
    if book().waits(address) {
        return Err(NOT_ANSWERED.into());
    }
    // (One of the tower's own is out of the way first, when that can be: never one with an answer still to come.)
    if matches!(screen_of(address).as_deref().and_then(open), Some(Open::Chat(c)) if c.typing == Typing::Chat) {
        adopt(address);
        let told = book().asked.get(address).filter(|a| a.told).map(|a| a.at_ms);
        if let Some(at_ms) = told {
            let _ = look(address, at_ms, true);
        }
    }
    // Whatever is at its terminal now is over first: what follows is looked at as it is when this is typed.
    let typing = hc::typing_within(address, hc::HISTORY_ENDS).map_err(|e| format!("it couldn't be typed: {e}"))?;
    if super::restart::holds(address) {
        return Err("it is being restarted on a Claude Code update".into());
    }
    let shown = match screen_of(address).map(|s| open(&s)) {
        None => return Err("its screen can't be read now".into()),
        Some(Some(Open::Panel(_))) => return Err("a side question is already open on its screen".into()),
        Some(Some(Open::Chat(c))) if c.typing != Typing::Session => return Err("a side chat is open there, and takes what is typed".into()),
        Some(Some(Open::Chat(c))) => c.said,
        Some(None) => vec![],
    };
    let there: Vec<String> = shown.into_iter().chain(kept_of(address).unwrap_or_default()).map(|(q, _)| q).filter(|q| !q.is_empty()).collect();
    let mine = if there.is_empty() { vec![] } else { asked_before(address) };
    if there.iter().any(|q| !mine.iter().any(|m| same_question(q, m))) {
        return Err("a side chat of the user's own is open there".into());
    }
    let question = as_typed(question);
    let at_ms = crate::history::now_ms();
    {
        // (On disk before it is typed.)
        let mut b = book();
        if b.waits(address) {
            return Err(NOT_ANSWERED.into());
        }
        b.asked.insert(address.to_string(), Asked { question: question.clone(), from: from.map(String::from), at_ms, mine, ..Default::default() });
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

/// What waited behind the panel is read now that it is gone; a panel that didn't go is said. And a side
/// chat of the tower's that stood there before is looked after again.
fn after(address: &str, end: &End) {
    adopt(address);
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
        for t in hc::wholes().unwrap_or_default() {
            let here = t["address"].as_str().filter(|a| !a.contains('/') && !super::watch::left_alone(&t));
            if let Some(address) = here.filter(|_| hc::agent_app(&t).as_deref() == Some("claude-code")) {
                adopt(address);
            }
        }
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
    // (On disk by the words an earlier version knows: it has to read them after a way back. The next look
    // writes them anew.)
    /// The typing goes to a side chat of the user's own.
    #[serde(rename(serialize = "Theirs"))]
    Chat,
    /// Something like a side chat stands there, and nobody can tell where the typing goes.
    #[serde(rename(serialize = "Unread"))]
    Unknown,
    /// The typing goes to a side chat of the tower's own, which isn't closed yet. Nothing for anybody to do.
    #[serde(rename(serialize = "Stands"))]
    Own,
}

impl std::fmt::Display for InTheWay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InTheWay::Theirs => "a side question is open there, and what is typed under its panel is lost: close that first (Esc)",
            InTheWay::Stands => "the panel of a side question of the tower's still stands there, and what is typed under it is lost: close that first (Esc)",
            InTheWay::Unread => "its screen can't be read now",
            InTheWay::Chat => "what is typed there goes into its side chat, not into the session: ctrl+x tab gives the typing back (no Esc)",
            InTheWay::Unknown => "something stands beside it that the tower doesn't know, and may take what is typed",
            InTheWay::Own => "the side chat of a question of the tower's takes what is typed there: it is closed at the next quiet moment",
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
            InTheWay::Chat => "what is typed there goes into my side chat. They go in by themselves once the typing is back in the session. Tell me, so that I press ctrl+x tab there. Press nothing there yourself: an Esc may stop its turn".into(),
            InTheWay::Unknown => format!("something stands beside it that the tower doesn't know, and may take what is typed. They go in by themselves once it is gone. Read it (hc read {address} --lines 0), tell me what it is, and press nothing there"),
            InTheWay::Own => "the side chat of a question of the tower's isn't closed yet. The tower does that by itself, and they go in then".into(),
        }
    }

    /// Nobody is told: the tower sees to it.
    pub fn quiet(self) -> bool {
        self == InTheWay::Own
    }

    /// The same, aloud.
    pub fn aloud(self, name: &str) -> String {
        match self {
            InTheWay::Theirs | InTheWay::Stands => format!("{name} has a side question open, with instructions waiting."),
            InTheWay::Unread => format!("{name}'s screen can't be read, with instructions waiting."),
            InTheWay::Chat => format!("{name}'s side chat takes what is typed, with instructions waiting."),
            InTheWay::Unknown => format!("Something unknown is open in {name}, with instructions waiting."),
            InTheWay::Own => String::new(),
        }
    }
}

/// Between two looks at what is in the way.
const BETWEEN: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 300 });

/// What on `address`'s screen would take words that are typed there, by one
/// look. With it: when the question of the tower's was asked whose it is.
fn takes_words(address: &str) -> Result<(), (InTheWay, Option<u64>)> {
    let Some(screen) = screen_of(address) else { return Err((InTheWay::Unread, None)) };
    let Some(o) = open(&screen) else { return Ok(()) };
    let (theirs, own) = match &o {
        Open::Panel(_) => (InTheWay::Theirs, InTheWay::Stands),
        Open::Chat(Chat { typing: Typing::Session, .. }) => return Ok(()),
        Open::Chat(Chat { typing: Typing::Unknown, .. }) => return Err((InTheWay::Unknown, None)),
        Open::Chat(_) => (InTheWay::Chat, InTheWay::Own),
    };
    let at_ms = book().own(address, &o).map(|a| a.at_ms);
    Err((if at_ms.is_some() { own } else { theirs }, at_ms))
}

/// `make_way` said yes, and the terminal is held now (`hc::typing_within`):
/// nothing came up since that would take the words. (One of the tower's own
/// side questions may have gone in between.)
pub fn still_free(address: &str) -> Result<(), InTheWay> {
    if address.contains('/') { Ok(()) } else { takes_words(address).map_err(|(why, _)| why) }
}

/// Something is to be typed into `address`: the panel of a question of the
/// tower's is closed for it, and so is its side chat when that has the typing.
/// Err: one stands there still, or nobody can tell.
pub fn make_way(address: &str) -> Result<(), InTheWay> {
    let mut why = InTheWay::Unread;
    for last in [false, false, true] {
        match takes_words(address) {
            Ok(()) => return Ok(()),
            // (It may have been read as it was drawn.)
            Err((w @ (InTheWay::Unread | InTheWay::Unknown), _)) => why = w,
            Err((theirs, None)) => return Err(theirs),
            Err((own, Some(at_ms))) => {
                why = own;
                match look(address, at_ms, true) {
                    Ok(Some((asked, end))) => ended(address, &asked, end),
                    Ok(None) => {}
                    // Somebody else is at that terminal, and the panel stands there still: at the next round.
                    Err(e) => {
                        eprintln!("[progress] {address}: its side question's panel isn't closed yet: {e}");
                        return Err(why);
                    }
                }
                // (Gone, or pressed and there still: no use in another look. The book is let go before the next one.)
                let tried = book().entry(address, at_ms).map(|a| a.pressed_ms.is_some() || a.tried_ms.is_some());
                match tried {
                    // (Closed; or it is the user's by now, and nobody of the tower's looks after it.)
                    None => return takes_words(address).map_err(|(why, _)| why),
                    Some(true) => return Err(why),
                    Some(false) => {}
                }
            }
        }
        if !last {
            thread::sleep(BETWEEN);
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
    use super::super::progress::tests::{COMING, IN_CHAT, IN_SESSION, ROOF, beside, drawn, framed, half_typed};
    use super::*;
    use std::cell::{Cell, RefCell};

    /// The keys pressed for a side chat of each made-up session. They move it as they do in Claude Code, but not one
    /// of a session called `…-refuses`.
    pub static KEYS: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());
    /// What shows there once the screen was read.
    static NEXT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    /// What somebody else asks there in the moment the screen is read.
    static COMES: Mutex<BTreeMap<String, Asked>> = Mutex::new(BTreeMap::new());

    pub fn shown(address: &str) -> String {
        let mut screens = SCREENS.lock().unwrap_or_else(|e| e.into_inner());
        let now = screens.get(address).cloned().unwrap_or("❯ ".into());
        if let Some(next) = NEXT.lock().unwrap_or_else(|e| e.into_inner()).remove(address) {
            screens.insert(address.into(), next);
        }
        if let Some(a) = COMES.lock().unwrap_or_else(|e| e.into_inner()).remove(address) {
            book().asked.insert(address.into(), a);
        }
        now
    }

    /// The side chat its transcript has.
    pub static KEPT: Mutex<BTreeMap<String, Vec<(String, String)>>> = Mutex::new(BTreeMap::new());
    /// What the tower asked it before.
    pub static BEFORE: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

    /// Something has waited behind what is open at `address` for long, and nobody closed that.
    pub fn left_alone_there(address: &str) {
        let now = crate::history::now_ms();
        book().behind.insert(address.into(), (now - BEHIND_MS, now));
    }

    pub fn pressed(address: &str, keys: &[&str]) -> bool {
        KEYS.lock().unwrap().entry(address.into()).or_default().push(keys.join(" "));
        let mut screens = SCREENS.lock().unwrap();
        let shown = screens.get(address).cloned().unwrap_or_default();
        if address.ends_with("-refuses") {
            return false;
        }
        screens.insert(address.into(), after_keys(&shown, keys));
        true
    }

    /// The screen after `keys` for a side chat: `ctrl+x tab` gives it the typing or takes it, `ctrl+x x` closes it
    /// while it has that, and does nothing else.
    fn after_keys(shown: &str, keys: &[&str]) -> String {
        match (keys, chat(shown).map(|c| c.typing)) {
            (["ctrl+x", "tab"], Some(Typing::Session)) => shown.replace(IN_SESSION, IN_CHAT).replace("a side question", "a side question ⏎"),
            (["ctrl+x", "tab"], Some(Typing::Chat)) => shown.replace(IN_CHAT, IN_SESSION).replace(" ⏎", ""),
            (["ctrl+x", "x"], Some(Typing::Chat)) => "❯ ".into(),
            _ => shown.into(),
        }
    }

    /// A panel is closed with Esc, never with a side chat's keys.
    fn no_keys(keys: &[&str]) -> bool {
        panic!("{keys:?} for a panel")
    }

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
            if let Some((_, end)) = visit(&book, "t5", 1_000, false, &Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO }, now) {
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
    fn a_question_is_typed_on_one_line_without_keys() {
        assert_eq!(as_typed(" is the \u{202a}12 34 56\u{202c}\r\n  on the\tdoor\u{1b}[A? "), "is the 12 34 56 on the door[A?");
        // A sign that stands alone leaves nothing behind, no second space either.
        assert_eq!(as_typed("is it \u{200e} on the \u{2066}\u{2069} door? \u{1b} \u{200f}"), "is it on the door?");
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
            visit(&book, "t5", 1_000, false, &Hands { screen: &shown, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO }, now)
        };
        assert!((0..BLIND).all(|_| at(unread(), 2_000).is_none()));
        assert!(at(writing(), 2_000).is_none() && at(unread(), 2_000 + GIVE_UP_MS).is_none());
        assert!(held(&book).asked.contains_key("t5"));
        // What was read before that is its answer.
        let book = shelved("unread", Asked { shown: true, answer: "The roof is.".into(), same: 1, ..asked(Q) });
        let screen = || None;
        let esc = || panic!("nobody sees its panel");
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
            let told = visit(&book, "t5", 1_000, false, &Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO }, 2_000);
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
            let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
        let hands = Hands { screen: &screen, free: &free, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
        let look = |now: u64| visit(&book, "t5", 1_000, false, &hands, now);
        assert!(look(2_000).is_none() && look(3_000).is_none());
        let kept = held(&book).asked["t5"].clone();
        assert_eq!((pressed.get(), kept.pressed_ms, kept.refused), (0, None, true), "nobody pressed it, and it is tried again");
        // It is free now, and the user closed the panel while that was found out: what it hid shows.
        let free = || {
            *shows.borrow_mut() = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n".into();
            true
        };
        let hands = Hands { screen: &screen, free: &free, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
        visit(&book, "t5", 1_000, false, &hands, 4_000);
        assert_eq!(pressed.get(), 0, "not at a request");
        // Free, and it stands there still: closed.
        *shows.borrow_mut() = behind();
        goes.set(true);
        let free = || goes.get();
        let hands = Hands { screen: &screen, free: &free, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
            let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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
        let hands = Hands { screen: &screen, free: &|| true, esc: &esc, keys: &no_keys, rest: &|| true, kept: &|| None, every: Duration::ZERO };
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

    /// A session with a side chat, looked at by `visit`: what shows look by look, and the keys that went in.
    struct Side {
        book: Mutex<Book>,
        shown: RefCell<String>,
        keys: RefCell<Vec<String>>,
        rest: Cell<bool>,
        kept: RefCell<Option<Vec<(String, String)>>>,
    }

    const ROOF_Q: &str = "is the roof tight?";
    const ROOF_A: &str = "The roof is tight. The doors hang, and the windows are left.";

    fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
        all.iter().map(|(q, a)| (q.to_string(), a.to_string())).collect()
    }

    impl Side {
        fn new(name: &str, shown: String) -> Side {
            Side { book: shelved(name, asked(ROOF_Q)), shown: shown.into(), keys: vec![].into(), rest: false.into(), kept: None.into() }
        }

        fn look_at(&self, now_please: bool, now: u64) -> Option<End> {
            let keys = |k: &[&str]| {
                self.keys.borrow_mut().push(k.join(" "));
                let after = after_keys(&self.shown.borrow(), k);
                *self.shown.borrow_mut() = after;
                true
            };
            let hands = Hands {
                screen: &|| Some(self.shown.borrow().clone()),
                free: &|| true,
                esc: &|| panic!("an Esc for a side chat"),
                keys: &keys,
                rest: &|| self.rest.get(),
                kept: &|| self.kept.borrow().clone(),
                every: Duration::ZERO,
            };
            visit(&self.book, "t5", 1_000, now_please, &hands, now).map(|(_, end)| end)
        }

        fn look(&self, now: u64) -> Option<End> {
            self.look_at(false, now)
        }

        fn show(&self, shown: String) -> &Side {
            *self.shown.borrow_mut() = shown;
            self
        }

        /// The keys since the last time, and whether the question is still in the book.
        fn went(&self) -> (Vec<String>, bool) {
            (self.keys.take(), held(&self.book).asked.contains_key("t5"))
        }
    }

    impl Drop for Side {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&held(&self.book).path);
        }
    }

    const X: &str = "ctrl+x x";
    const TAB: &str = "ctrl+x tab";

    fn all(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    /// The typing is in the chat after a question: read once it is written out, and closed from there, also while the
    /// session works, and in both layouts.
    #[test]
    fn a_question_in_a_side_chat_is_read_and_its_chat_closed() {
        for draw in [beside, framed] {
            let writing = draw(&[], &["", " ❯ is the roof tight?", "", " ✳ Answering…"], None, COMING);
            let s = Side::new("chat", writing);
            assert_eq!((s.look(2_000), s.look(2_000), s.look(2_000), s.look(2_000)), (None, None, None, None));
            s.show(draw(&[], &ROOF, None, IN_CHAT));
            assert_eq!((s.look(3_000), s.look(3_000), s.went()), (None, None, (vec![], true)));
            assert_eq!((s.look(3_000), s.went()), (end(ROOF_A), (all(&[X]), false)));
        }
    }

    /// An answer longer than the chat stands still in it while it is still being written. It is told once it is there; the
    /// chat is closed only when its transcript says that nothing else is under what shows.
    #[test]
    fn a_long_answer_is_not_cut_off_in_a_side_chat() {
        let rows = ["", " ❯ is the roof tight?", "", " ⏺ 1. Heron", "   2. Tern", " ↑ 1 more · ↓ 14 more"];
        for (rest, kept, answer, closed) in [
            (false, None, "1. Heron\n2. Tern …", false),
            (true, Some(pairs(&[(ROOF_Q, "1. Heron\n2. Tern\n3. Gull")])), "1. Heron\n2. Tern\n3. Gull", true),
            (true, None, "1. Heron\n2. Tern …", false),
        ] {
            let s = Side::new("long", beside(&[], &rows, None, COMING));
            s.rest.set(rest);
            *s.kept.borrow_mut() = kept;
            assert!((0..6).all(|_| s.look(2_000).is_none()) && s.went() == (vec![], true));
            s.show(beside(&[], &rows, None, IN_CHAT));
            assert_eq!((s.look(3_000), s.went()), (None, (vec![], true)));
            assert_eq!((s.look(3_000), s.went()), (end(answer), if closed { (all(&[X]), false) } else { (vec![], true) }));
        }
    }

    /// The typing is back in the session, whose chat doesn't say that it is still being written: what grows out of
    /// sight counts.
    #[test]
    fn an_answer_that_grows_out_of_sight_goes_on() {
        let rows = |more: usize| beside(&[], &["", " ❯ is the roof tight?", "", " ⏺ 1. Heron", "   2. Tern", &format!(" ↓ {more} more")], None, IN_SESSION);
        let s = Side::new("grows", rows(3));
        assert!((3..9).all(|more| s.show(rows(more)).look(2_000).is_none()));
        assert_eq!((s.look(3_000), s.look(3_000)), (None, end("1. Heron\n2. Tern …")));
    }

    /// In the way of something, and it can't be closed: its answer comes all the same, once it is there.
    #[test]
    fn a_side_chat_that_stays_open_still_answers() {
        let s = Side::new("stays", beside(&[], &["", " ❯ is the roof tight?", "", " ⏺ The roof"], Some("and the"), COMING));
        assert_eq!((s.look_at(true, 2_000), s.look_at(true, 2_000), s.went()), (None, None, (vec![], true)));
        s.show(beside(&[], &ROOF, Some("and the"), IN_CHAT));
        assert_eq!((s.look(3_000), s.look(3_000), s.look(3_000)), (None, None, end(ROOF_A)));
        assert_eq!(s.went(), (vec![], true));
    }

    /// The typing is back in the session: giving it to the chat moves the cursor of a prompt that comes up then, so
    /// that waits until the session rests. The answer doesn't.
    #[test]
    fn a_side_chat_without_the_typing_is_closed_at_rest() {
        let s = Side::new("rest", beside(&["❯ paint the shed"], &ROOF, None, IN_SESSION));
        assert_eq!((s.look(2_000), s.look(2_000)), (None, None));
        assert_eq!((s.look(2_000), s.went()), (end(ROOF_A), (vec![], true)), "told, and nothing pressed while it works");
        s.rest.set(true);
        assert_eq!((s.look(2_000 + AGAIN_MS - 1), s.went()), (None, (vec![], true)), "not every two seconds");
        assert_eq!((s.look(2_000 + AGAIN_MS), s.went()), (None, (all(&[TAB, X]), false)), "closed, and not told twice");
    }

    /// Whoever writes in the chat has it: no key for it, whatever it is in the way of.
    #[test]
    fn a_side_chat_with_words_of_the_users_is_left_alone() {
        let more = ["", " ❯ is the roof tight?", "", " ⏺ It is.", "", " ❯ and the door?", "", " ⏺ It hangs."];
        let before = ["", " ❯ and the door?", "", " ⏺ It hangs.", "", " ❯ is the roof tight?", "", " ⏺ It is."];
        let scrolled = ["   It hangs.", "", " ❯ is the roof tight?", "", " ⏺ It is.", " ↑ 4 more"];
        for (rows, typed) in [(&more[..], None), (&before[..], None), (&scrolled[..], None), (&ROOF[..], Some("and the door"))] {
            for footer in [IN_CHAT, IN_SESSION] {
                let s = Side::new("theirs", beside(&[], rows, typed, footer));
                s.rest.set(true);
                *s.kept.borrow_mut() = Some(pairs(&[("and the door?", "It hangs."), (ROOF_Q, "It is.")])).filter(|_| typed.is_none());
                let ends: Vec<End> = (0..5).filter_map(|i| s.look_at(i > 3, 2_000 + i * AGAIN_MS)).collect();
                assert_eq!(ends.len(), 1, "its own answer is told, once: {rows:?}");
                assert_eq!(s.went().0, Vec::<String>::new(), "{rows:?} {typed:?} {footer}");
            }
        }
        // Somebody went on in it after it was told: nobody looks after it any more.
        let s = Side::new("theirs", beside(&[], &ROOF, None, IN_SESSION));
        assert!((0..3).filter_map(|_| s.look(2_000)).count() == 1);
        s.show(beside(&[], &more, None, IN_SESSION)).rest.set(true);
        assert_eq!((s.look(2_000 + AGAIN_MS), s.went()), (None, (vec![], false)));
    }

    /// What is scrolled away may be the user's: closed only when the transcript has nothing but the tower's.
    #[test]
    fn what_is_scrolled_away_in_a_side_chat_counts() {
        let rows = ["   It hangs.", "", " ❯ is the roof tight?", "", " ⏺ It is.", " ↑ 4 more · ↓ 3 more"];
        let both = pairs(&[("and the door?", "It hangs."), (ROOF_Q, "It is.")]);
        let newer = pairs(&[("and the door?", "It hangs."), (ROOF_Q, "It is."), ("and the door?", "It does.")]);
        for (kept, mine, rest, closed) in [
            (Some(both.clone()), true, true, true),
            (Some(both.clone()), true, false, false),
            (Some(both), false, true, false),
            // (Scrolled back by hand: another question stands under this one.)
            (Some(newer), true, true, false),
            (Some(vec![]), true, true, false),
            (None, true, true, false),
        ] {
            let what = format!("{kept:?} {mine} {rest}");
            let s = Side::new("scrolled", beside(&[], &rows, None, IN_CHAT));
            held(&s.book).asked.get_mut("t5").unwrap().mine = if mine { vec!["and the door?".into()] } else { vec![] };
            s.rest.set(rest);
            *s.kept.borrow_mut() = kept;
            assert_eq!((0..3).filter_map(|_| s.look(2_000)).count(), 1, "{what}");
            assert_eq!(s.went().0, if closed { all(&[X]) } else { vec![] }, "{what}");
            if closed {
                continue;
            }
            // Not told whose it is, at rest: a moment later it counts as the user's, so what waits there is
            // said. While it works its transcript doesn't have it yet.
            let its_own = || held(&s.book).own("t5", &open(&beside(&[], &rows, None, IN_CHAT)).unwrap()).is_some();
            assert!(its_own(), "{what}: once isn't enough");
            s.look(2_000 + AGAIN_MS);
            assert_eq!(its_own(), !rest, "{what}");
        }
    }

    /// Whose chat it is shows after all: it is closed then.
    #[test]
    fn a_side_chat_told_late_to_be_the_towers_is_closed() {
        let rows = [" ❯ is the roof tight?", "", " ⏺ It is.", " ↑ 4 more"];
        let s = Side::new("late", beside(&[], &rows, None, IN_CHAT));
        s.rest.set(true);
        for i in 0..5 {
            s.look(2_000 + i / 3 * AGAIN_MS);
        }
        assert_eq!(s.went().0, Vec::<String>::new());
        *s.kept.borrow_mut() = Some(pairs(&[(ROOF_Q, "It is.")]));
        s.look(2_000 + 3 * AGAIN_MS);
        assert_eq!(s.went().0, Vec::<String>::new(), "not every half a minute");
        s.look(2_000 + AGAIN_MS + UNSURE_AGAIN_MS);
        assert_eq!(s.went().0, all(&[X]));
    }

    /// Each of it alone: rows over what shows, an answer whose question is over it, and rows under it, however new it is.
    #[test]
    fn a_part_of_a_side_chat_is_no_proof() {
        const LATE: u64 = 3 * 60_000;
        let over = ["", " ❯ is the roof tight?", "", " ⏺ It is.", " ↑ 4 more"];
        let answer = ["   It hangs.", "", " ❯ is the roof tight?", "", " ⏺ It is."];
        let under = ["", " ❯ is the roof tight?", "", " ⏺ It is.", " ↓ 3 more"];
        let whole = ["", " ❯ is the roof tight?", "", " ⏺ It is.", " ↑ 1 more"];
        for (rows, after_ms, closed) in [(&over[..], 0, false), (&answer[..], 0, false), (&under[..], 0, false), (&under[..], LATE, false), (&whole[..], 0, true), (&whole[..], LATE, true)] {
            let s = Side::new("part", beside(&[], rows, None, IN_CHAT));
            s.rest.set(true);
            assert_eq!((0..3).filter_map(|_| s.look(1_000 + after_ms)).count(), 1, "{rows:?}");
            assert_eq!(s.went().0, if closed { all(&[X]) } else { vec![] }, "{rows:?} {after_ms}");
        }
    }

    /// A prompt or a line of the user's comes up as the typing goes to the chat: nothing more is pressed.
    #[test]
    fn each_key_for_a_side_chat_is_for_what_shows_that_moment() {
        for (then, keys) in [(beside(&["❯ paint the shed"], &ROOF, None, IN_SESSION), all(&[TAB])), (beside(&[], &ROOF, Some("and the"), IN_CHAT), all(&[TAB])), ("❯ ".into(), all(&[TAB]))] {
            let book = shelved("moment", Asked { shown: true, told: true, ..asked(ROOF_Q) });
            let (n, pressed) = (Cell::new(0), RefCell::new(vec![]));
            let shown = beside(&[], &ROOF, None, IN_SESSION);
            let hands = Hands {
                screen: &|| Some(if n.get() == 0 { shown.clone() } else { then.clone() }),
                free: &|| true,
                esc: &|| panic!("an Esc for a side chat"),
                keys: &|k| {
                    n.set(n.get() + 1);
                    pressed.borrow_mut().push(k.join(" "));
                    true
                },
                rest: &|| true,
                kept: &|| None,
                every: Duration::ZERO,
            };
            visit(&book, "t5", 1_000, false, &hands, 2_000);
            assert_eq!(pressed.take(), keys);
            let _ = std::fs::remove_file(&held(&book).path);
        }
    }

    /// Its session went to work since the look: the typing isn't given to the chat.
    #[test]
    fn a_side_chat_gets_the_typing_only_at_rest() {
        let s = Side::new("moment", beside(&[], &ROOF, None, IN_SESSION));
        let rests = Cell::new(1);
        let a = held(&s.book).asked["t5"].clone();
        let c = chat(&s.shown.borrow()).unwrap();
        let hands = Hands {
            screen: &|| Some(s.shown.borrow().clone()),
            free: &|| true,
            esc: &|| panic!("an Esc for a side chat"),
            keys: &|k| panic!("{k:?} while it works"),
            rest: &|| rests.replace(0) == 1,
            kept: &|| None,
            every: Duration::ZERO,
        };
        assert!(!shut(&a, &c, &hands));
    }

    /// Something is to be typed: who gets it, by what stands there.
    #[test]
    fn nothing_is_typed_into_a_side_chat() {
        let own = |a: &str| book().asked.insert(a.into(), Asked { question: ROOF_Q.into(), at_ms: crate::history::now_ms(), ..Default::default() });
        let unknown = "esc to leave it · ctrl+x x to close";
        let rows: [(&str, bool, String, Result<(), InTheWay>, &[&str]); 10] = [
            // The typing goes to the session: nothing waits, and nothing is pressed.
            ("ch1", false, beside(&[], &ROOF, None, IN_SESSION), Ok(()), &[]),
            ("ch2", true, beside(&[], &ROOF, None, IN_SESSION), Ok(()), &[]),
            ("ch3", false, framed(&[], &ROOF, Some("and the"), IN_SESSION), Ok(()), &[]),
            // It goes to the user's chat: it waits.
            ("ch4", false, beside(&[], &ROOF, None, IN_CHAT), Err(InTheWay::Chat), &[]),
            ("ch5", true, beside(&[], &ROOF, Some("and the"), IN_CHAT), Err(InTheWay::Chat), &[]),
            // To the tower's own: closed for it, or tried again.
            ("ch6", true, beside(&[], &ROOF, None, IN_CHAT), Ok(()), &[X]),
            ("ch7", true, framed(&[], &["", " ❯ is the roof tight?", "", " ✳ Answering…"], None, COMING), Ok(()), &[X]),
            ("ch8-refuses", true, beside(&[], &ROOF, None, IN_CHAT), Err(InTheWay::Own), &[X]),
            // Nobody can tell: never a free way.
            ("ch9", false, beside(&[], &ROOF, None, unknown), Err(InTheWay::Unknown), &[]),
            ("ch10", true, framed(&[], &ROOF, None, unknown), Err(InTheWay::Unknown), &[]),
        ];
        for (at, mine, shown, way, keys) in rows {
            SCREENS.lock().unwrap().insert(at.into(), shown);
            if mine {
                own(at);
            }
            let why = still_free(at);
            assert_eq!(why.is_ok(), way.is_ok() && keys.is_empty(), "{at}: {why:?}");
            assert_eq!(make_way(at), way, "{at}");
            assert_eq!(still_free(at), way, "{at}");
            assert_eq!(KEYS.lock().unwrap().remove(at).unwrap_or_default(), all(keys), "{at}");
            assert_eq!(ESCS.lock().unwrap().get(at), None, "{at}");
            book().asked.remove(at);
            book().ended.remove(at);
            SCREENS.lock().unwrap().remove(at);
        }
    }

    /// One of the tower's that may have something of the user's in it, and one whose session is being restarted.
    #[test]
    fn a_side_chat_that_isnt_surely_the_towers_or_is_restarted_keeps_its_keys() {
        let own = |a: &str, unsure| {
            SCREENS.lock().unwrap().insert(a.into(), beside(&[], &ROOF, None, IN_CHAT));
            book().asked.insert(a.into(), Asked { question: ROOF_Q.into(), at_ms: crate::history::now_ms(), unsure, ..Default::default() });
        };
        own("cu1", Some((1, 1 + AGAIN_MS)));
        assert_eq!(make_way("cu1"), Err(InTheWay::Chat));
        own("cu2", None);
        super::super::restart::hold_in_test("cu2", true);
        assert_eq!(make_way("cu2"), Err(InTheWay::Own));
        for at in ["cu1", "cu2"] {
            assert_eq!(KEYS.lock().unwrap().remove(at), None, "{at}");
        }
        super::super::restart::hold_in_test("cu2", false);
        assert_eq!(make_way("cu2"), Ok(()), "and once it runs again");
        // Its answer was told, and just now they went on in it: nobody of the tower's looks after it any more,
        // which is no free way.
        own("cu3", None);
        book().asked.get_mut("cu3").unwrap().told = true;
        let on = ["", " ❯ is the roof tight?", "", " ⏺ It is.", "", " ❯ and the door?", "", " ⏺ It hangs."];
        NEXT.lock().unwrap().insert("cu3".into(), beside(&[], &on, None, IN_CHAT));
        assert_eq!((make_way("cu3"), book().asked.contains_key("cu3")), (Err(InTheWay::Chat), false));
        assert_eq!(KEYS.lock().unwrap().remove("cu3"), None);
        for at in ["cu1", "cu2", "cu3"] {
            book().asked.remove(at);
            book().ended.remove(at);
            SCREENS.lock().unwrap().remove(at);
            KEYS.lock().unwrap().remove(at);
        }
    }

    /// A second question while the first one's answer is being written, or was just told and not heard yet: it isn't
    /// asked, and the chat stays, else that answer would be cut off and nobody would get it.
    #[test]
    fn a_question_doesnt_close_the_chat_another_one_waits_in() {
        let coming = ["", " ❯ is the roof tight?", "", " ✳ Answering…"];
        for (at, shown, told, waited) in [
            ("cw1", beside(&[], &coming, None, COMING), false, true),
            ("cw2", framed(&[], &coming, None, COMING), false, false),
            ("cw3", beside(&[], &ROOF, None, IN_CHAT), true, true),
        ] {
            SCREENS.lock().unwrap().insert(at.into(), shown);
            let at_ms = crate::history::now_ms();
            {
                let mut b = book();
                b.asked.insert(at.into(), Asked { question: ROOF_Q.into(), at_ms, told, ..Default::default() });
                if waited {
                    b.waited.insert(at.into(), at_ms);
                    b.ended.insert(at.into(), End { answer: "It is.".into(), ..Default::default() });
                }
            }
            assert_eq!(ask(at, "and the door?", None), Err(NOT_ANSWERED.to_string()), "{at}");
            assert_eq!(KEYS.lock().unwrap().remove(at), None, "{at}");
            let mut b = book();
            assert_eq!(b.asked.remove(at).map(|a| a.at_ms), Some(at_ms), "{at}");
            assert_eq!((b.waited.remove(at).is_some(), b.ended.remove(at).is_some()), (waited, waited), "{at}: whoever waits still hears it");
            drop(b);
            SCREENS.lock().unwrap().remove(at);
        }
        // Asked by somebody else in this very moment: its chat stays as well.
        SCREENS.lock().unwrap().insert("cw5".into(), beside(&[], &coming, None, COMING));
        COMES.lock().unwrap().insert("cw5".into(), Asked { question: ROOF_Q.into(), at_ms: crate::history::now_ms(), ..Default::default() });
        assert!(ask("cw5", "and the door?", None).is_err());
        assert_eq!((KEYS.lock().unwrap().remove("cw5"), book().asked.remove("cw5").map(|a| a.question)), (None, Some(ROOF_Q.to_string())));
        SCREENS.lock().unwrap().remove("cw5");
        // One that was told and heard is cleared away first.
        SCREENS.lock().unwrap().insert("cw4".into(), beside(&[], &ROOF, None, IN_CHAT));
        book().asked.insert("cw4".into(), Asked { question: ROOF_Q.into(), at_ms: crate::history::now_ms(), told: true, ..Default::default() });
        assert_ne!(ask("cw4", "and the door?", None), Err(NOT_ANSWERED.to_string()));
        assert_eq!(KEYS.lock().unwrap().remove("cw4"), Some(all(&[X])));
        book().asked.remove("cw4");
        SCREENS.lock().unwrap().remove("cw4");
    }

    /// None of the tower's questions goes into a chat of the user's, also when that is hidden now.
    #[test]
    fn nothing_is_asked_in_a_side_chat_of_the_users() {
        let theirs = "a side chat of the user's own is open there";
        for (at, shown, kept, says) in [
            ("ca1", beside(&[], &ROOF, None, IN_SESSION), None, theirs),
            ("ca2", "❯ ".to_string(), Some(pairs(&[(ROOF_Q, "It is.")])), theirs),
            ("ca3", beside(&[], &ROOF, None, IN_CHAT), None, "a side chat is open there, and takes what is typed"),
            ("ca4", beside(&[], &ROOF, None, "esc to leave it"), None, "a side chat is open there, and takes what is typed"),
        ] {
            SCREENS.lock().unwrap().insert(at.into(), shown);
            if let Some(kept) = kept {
                KEPT.lock().unwrap().insert(at.into(), kept);
            }
            assert_eq!(ask(at, "How far are you?", None).unwrap_err(), says, "{at}");
            assert!(!book().asked.contains_key(at) && KEYS.lock().unwrap().get(at).is_none(), "{at}");
            SCREENS.lock().unwrap().remove(at);
        }
    }

    /// The tower's own chats that a tower before this one left open are closed, and no others.
    #[test]
    fn a_side_chat_the_tower_forgot_is_closed() {
        let two = ["", " ❯ is the roof tight?", "", " ⏺ It is.", "", " ❯ and the door?", "", " ⏺ It hangs."];
        for (at, rows, before, keys) in [
            ("cf1", &ROOF[..], &[ROOF_Q][..], &[TAB, X][..]),
            ("cf2", &two[..], &["and the door?", ROOF_Q][..], &[TAB, X][..]),
            ("cf3", &two[..], &[ROOF_Q][..], &[][..]),
            ("cf4", &ROOF[..], &[][..], &[][..]),
        ] {
            SCREENS.lock().unwrap().insert(at.into(), beside(&[], rows, None, IN_SESSION));
            BEFORE.lock().unwrap().insert(at.into(), before.iter().map(|q| q.to_string()).collect());
            adopt(at);
            let at_ms = book().asked.get(at).map(|a| a.at_ms);
            assert_eq!(at_ms.is_some(), !keys.is_empty(), "{at}");
            if let Some(at_ms) = at_ms {
                assert!(look(at, at_ms, false).ok().flatten().is_none(), "its answer is told to nobody any more");
            }
            assert_eq!((KEYS.lock().unwrap().remove(at).unwrap_or_default(), book().asked.contains_key(at)), (all(keys), false), "{at}");
            SCREENS.lock().unwrap().remove(at);
        }
    }

    /// Asked where one of the tower's own still stands, and answered in a panel (its session has no side chats now):
    /// the chat goes on being looked after.
    #[test]
    fn a_side_chat_beside_a_panel_isnt_forgotten() {
        let at = "cb1";
        SCREENS.lock().unwrap().insert(at.into(), beside(&[], &ROOF, None, IN_SESSION));
        BEFORE.lock().unwrap().insert(at.into(), vec![ROOF_Q.into()]);
        assert_eq!(waited_for(at, end("It hangs.").unwrap()), Ok("It hangs.".into()));
        assert!(book().asked.remove(at).is_some_and(|a| a.told && a.question == ROOF_Q));
        SCREENS.lock().unwrap().remove(at);
        after(at, &End::default());
        assert!(!book().asked.contains_key(at));
    }

    /// A prompt behind what is half typed in the chat: they sit in front of it, and it is a card when it is left alone.
    #[test]
    fn a_request_behind_a_side_chat_is_told_when_it_is_left_alone() {
        let mut waits = vec!["❯ paint the shed"];
        waits.resize(19, "");
        waits.push("  Waiting for your answer… · esc to go back");
        let hidden = beside(&waits, &ROOF, Some("and the door"), IN_CHAT);
        let mut b = Book::default();
        assert!(b.needs_nobody("t5", Some(&hidden), 10_000));
        assert!(b.needs_nobody("t5", Some(&hidden), 10_000 + BEHIND_MS / 2));
        assert!(!b.needs_nobody("t5", Some(&hidden), 10_000 + BEHIND_MS));
        // Whatever else it waits for is seen beside the chat.
        assert!(!b.needs_nobody("t5", Some(&beside(&["❯ paint the shed"], &ROOF, None, IN_CHAT)), 10_000));
    }

    /// Written down in the words the version before knows, which reads the queue after a way back.
    #[test]
    fn new_reasons_are_written_in_old_words() {
        for (why, old) in [(InTheWay::Chat, "Theirs"), (InTheWay::Unknown, "Unread"), (InTheWay::Own, "Stands")] {
            assert_eq!(serde_json::to_value(why).unwrap(), old);
            assert!(serde_json::from_value::<InTheWay>(old.into()).is_ok());
            assert!(why == InTheWay::Own || !why.aloud("fix").is_empty());
        }
        // No Esc is asked for where one stops the turn.
        for why in [InTheWay::Chat, InTheWay::Unknown, InTheWay::Own] {
            assert!(!format!("{why} {}", why.for_the_brain("t5")).contains("(Esc)"));
        }
    }

    /// Half a message stands in the session's own box, and the typing is there: the chat stays until that is gone, else
    /// they would go on in the chat, and their Enter would ask it the rest. So it is when the box can't be read.
    #[test]
    fn a_side_chat_stays_while_somebody_writes_in_the_session() {
        for (name, shown) in [("beside", beside(&[], &ROOF, None, IN_SESSION)), ("framed", framed(&[], &ROOF, None, IN_SESSION))] {
            for told in [false, true] {
                for (what, now) in [("half typed", half_typed(&shown, "please paint the shed and")), ("not read", shown.replace("\n❯ \n", "\n  \n"))] {
                    let s = Side::new(&format!("writes-{name}-{told}-{}", &what[..3]), now);
                    s.rest.set(true);
                    held(&s.book).asked.get_mut("t5").unwrap().told = told;
                    (0..4).for_each(|i| drop(s.look(100_000 + i * 2_000)));
                    assert!(s.keys.borrow().is_empty(), "{name} {what}, told {told}: {:?}", s.keys.borrow());
                    // They sent it, or took it out.
                    *s.shown.borrow_mut() = shown.clone();
                    (0..2).for_each(|i| drop(s.look(107_000 + AGAIN_MS + i * 2_000)));
                    assert_eq!(*s.keys.borrow(), ["ctrl+x tab", X], "{name} {what}, told {told}");
                }
            }
        }
    }
}
