//! The tower stops in the middle of an answer, and the next one starts on
//! what is in its folder at that moment (tests of `landed` and `read_again`).

use std::path::Path;
use std::time::Duration;

use super::tests::{Tmp, stored, text_q, tmp, until};
use super::*;
use crate::daemon::arrived::Place;
use crate::daemon::decisions::Decisions;

const HERE: &str = "tw-stop";
const YES: &str = "Yes, open it.";
const NO: &str = "No, wait.";
/// What a session can be at when the next tower starts: Herdr's count
/// goes up as a turn ends, for a dialog too.
const THERE: [(&str, u64); 6] = [("done", 4), ("working", 4), ("done", 5), ("blocked", 5), ("working", 5), ("", 5)];

fn row(status: &str, turn: u64) -> Value {
    json!({ "terminal_id": "x", "state": "live", "status": { "state": status }, "turn": turn, "created_ms": 1 })
}

fn live(status: &str, turn: u64) -> Terminal {
    Terminal::Live { created_ms: Some(1), status: SessionStatus::parse(status), turn: Some(turn) }
}

fn says(words: &str) -> [Answer; 1] {
    [Answer { tab: 0, choice: json!({ "options": [], "other": words }), attachments: vec![] }]
}

fn short(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// `HERE`'s question, asked now.
fn asks_now() -> QuestionSet {
    QuestionSet { created_ms: Some(1), at_ms: crate::history::now_ms(), ..text_q(HERE, "shop") }
}

/// One run of the tower on what is kept in a folder.
struct Run {
    a: Asks,
    d: Decisions,
    /// What the user was told, the brain was told, what was typed, what became a request, what the record has.
    heard: Arc<Mutex<Vec<String>>>,
    brain: Arc<Mutex<Vec<String>>>,
    typed: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    lines: Arc<Mutex<Vec<String>>>,
    /// What the transcript says of a text.
    is_there: Arc<Mutex<Option<bool>>>,
}

/// `at_typing`: runs before the first key.
fn run(dir: &Path, at_typing: impl Fn(&Asks) + Send + Sync + 'static) -> Run {
    let (mut a, _) = stored(&dir.join("questions.json"));
    (a.clock, a.waits.card_ms, a.waits.words_ms, a.waits.own_ms) = (Clock::still(), 60, 60, 0);
    (a.arrivals.within, a.arrivals.read) = (Duration::from_millis(40), Duration::from_millis(30));
    let new = || Arc::new(Mutex::new(Vec::<String>::new()));
    let (heard, brain, typed, requests, lines, is_there) = (new(), new(), new(), new(), new(), Arc::new(Mutex::new(Some(true))));
    a.finds = Arc::new(|_: &str| hc::Lookup::Found(row("done", 5)));
    let d = Decisions::at(a.shared.clone(), dir.join("decisions.json"));
    let mut a = a.with_decisions(d.clone());
    let (q, i, l, b, h) = (requests.clone(), is_there.clone(), lines.clone(), brain.clone(), heard.clone());
    a.requested = Arc::new(move |_: &str, words: &str, _: u64| q.lock().unwrap().push(words.to_string()));
    a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| Ok(*i.lock().unwrap()));
    a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap().push(e.text));
    a.brain = Arc::new(move |text: &str| b.lock().unwrap().push(text.to_string()));
    a.set_notify(move |_, text| h.lock().unwrap().push(text.to_string()));
    let (t, me) = (typed.clone(), a.clone());
    a.types = Arc::new(move |_: &str, text: &str| {
        at_typing(&me);
        t.lock().unwrap().push(text.to_string());
        Ok(())
    });
    Run { a, d, heard, brain, typed, requests, lines, is_there }
}

fn starts(r: &Run, dir: &Path, there: &Terminal) {
    r.a.restore_from(Saved::load(&dir.join("questions.json")), &mut |_| there.clone(), &|_| false, crate::history::now_ms());
}

/// The next run, on what the last one left.
fn next(dir: &Path, there: &Terminal, is_there: Option<bool>) -> Run {
    let r = run(dir, |_| ());
    *r.is_there.lock().unwrap() = is_there;
    starts(&r, dir, there);
    r
}

impl Run {
    fn heard(&self) -> Vec<String> {
        self.heard.lock().unwrap().clone()
    }
    fn typed(&self) -> Vec<String> {
        self.typed.lock().unwrap().clone()
    }
    /// What the card of the question `id` says of how it is back.
    fn line(&self, id: &str) -> String {
        let cards: Vec<crate::decisions::Decision> = self.d.for_question(id).iter().filter_map(|c| self.d.get(c)).filter(|c| c.closed_ms.is_none()).collect();
        assert!(cards.len() < 2, "one card: {cards:?}");
        cards.first().and_then(|c| c.again.clone()).map(|b| b.why).unwrap_or_default()
    }
    fn cards(&self) -> usize {
        self.a.shared.get().decisions.len()
    }
    fn seen(&self, status: &str, turn: u64) {
        self.a.seen(HERE, &row(status, turn), &SessionStatus::parse(status));
    }
    /// (As `Asks::answer`, with a terminal that is there.)
    fn answer(&self, id: &str, words: &str, status: &str, turn: u64) -> Result<QuestionSet> {
        let set = self.a.get(id).unwrap();
        match self.a.first_answer_first(&set, &says(words))? {
            Some(done) => Ok(done),
            None => self.a.reply_to(&set, &says(words), true, Some(row(status, turn))),
        }
    }
}

/// Copies what is kept in `from` to `to`, as it is at this moment.
fn copies(from: &Path, to: &Path) -> impl Fn() + Send + Sync + 'static {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    move || {
        for f in ["questions.json", "decisions.json"] {
            let _ = std::fs::copy(from.join(f), to.join(f));
        }
    }
}

/// How an answer comes to be typed: at once, or as the turn it waited for ends (its card over since
/// its session was seen at work, or not).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    AtOnce,
    Waited,
    WaitedUnseen,
}
const WAYS: [Way; 3] = [Way::AtOnce, Way::Waited, Way::WaitedUnseen];

/// A tower that is stopped in the middle of typing an answer (`by_user`:
/// the user's): what it leaves goes to `to`. The question's id.
fn stopped_typing(to: &Path, way: Way, by_user: bool) -> String {
    // (Named after where it goes: tests run side by side.)
    let dir = tmp(&format!("from-{}", to.file_name().unwrap().to_string_lossy()));
    let copy = copies(&dir.0, to);
    let r = run(&dir.0, move |_| copy());
    let q = r.a.asked_after(asks_now(), by_user);
    r.a.looked_turn(HERE, Some(1), 4, crate::history::now_ms());
    if !by_user {
        r.a.transition(&q.id, &Ev::Decide { auto: true }).unwrap();
    }
    let at = if way == Way::AtOnce { "done" } else { "working" };
    r.a.reply_to(&r.a.get(&q.id).unwrap(), &says(YES), by_user, Some(row(at, 4))).unwrap();
    if way == Way::Waited {
        r.seen("working", 4);
    }
    if way != Way::AtOnce {
        r.seen("done", 5);
    }
    assert_eq!(r.typed().len(), 1, "{way:?}");
    // (Without a stop nothing is left of it: the user's was seen there, and a tower's own was typed.)
    assert!(r.a.inner.lock().unwrap().going.is_empty() && Saved::load(&dir.0.join("questions.json")).going.is_empty(), "{way:?}");
    let left = Saved::load(&to.join("questions.json"));
    assert_eq!((left.going.len(), left.replies.len()), (1, 0), "{way:?}: written down before the first key, once");
    q.id
}

/// The tower stops while it types an answer. The next one asks the
/// session's transcript, whatever the session does by then: an answer that is
/// there is over; one that isn't, or that nobody can tell of, is on its card,
/// which says so with its words. Nothing is typed again by itself.
#[test]
fn a_start_settles_an_answer_the_last_one_was_typing() {
    std::thread::scope(|s| {
        for way in WAYS {
            for by_user in [true, false] {
                for is_there in [Some(true), Some(false), None] {
                    s.spawn(move || {
                        for (n, (status, turn)) in THERE.into_iter().enumerate() {
                            settled_at_the_start(way, by_user, &format!("{n}-{is_there:?}"), &live(status, turn + u64::from(way != Way::AtOnce)), is_there);
                        }
                    });
                }
                s.spawn(move || settled_at_the_start(way, by_user, "silent", &Terminal::Unknown, None));
            }
        }
    });
}

fn settled_at_the_start(way: Way, by_user: bool, n: &str, there: &Terminal, is_there: Option<bool>) {
    let at = format!("{way:?}, by the user {by_user}, {there:?}, there {is_there:?}");
    let dir = tmp(&format!("stop-left-{way:?}-{by_user}-{n}"));
    let id = stopped_typing(&dir.0, way, by_user);
    let r = next(&dir.0, there, is_there);
    let (status, turn) = if let Terminal::Live { status, turn, .. } = there { (status.word().to_string(), turn.unwrap()) } else { ("done".into(), 5) };
    r.seen(&status, turn);
    r.a.clock.forward(TYPED_MS + 5_000);
    short(80);
    r.seen(&status, turn);
    if is_there == Some(true) {
        until(&format!("{at}: over"), || r.a.get(&id).is_none() && r.cards() == 0 && Saved::load(&dir.0.join("questions.json")).going.is_empty());
        until(&format!("{at}: the user's words are their request there"), || r.requests.lock().unwrap().len() == usize::from(by_user));
        assert!(r.typed().is_empty() && r.heard().is_empty(), "{at}: {:?} {:?}", r.typed(), r.heard());
        if way == Way::AtOnce && by_user {
            let card = r.d.get(&r.d.answered_by(&id).unwrap()).unwrap();
            assert_eq!((card.closed_ms.is_some(), card.answer.as_str()), (true, YES), "{at}");
        }
        return;
    }
    let how = if is_there.is_some() { "didn't reach" } else { "may have gone in already" };
    let whose = if by_user { "Your answer " } else { "The tower's own answer " };
    let is_open = |r: &Run, when: &str| {
        until(&format!("{at}: {when}: its card says so"), || r.line(&id).contains(how));
        let set = r.a.get(&id).unwrap_or_else(|| panic!("{at}: gone {when}"));
        assert_eq!((set.state.phase, set.state.decision, r.a.list().len(), r.cards()), (Phase::Open, Decision::Escalated, 1, 1), "{at}: {when}");
        let line = r.line(&id);
        assert!(line.starts_with(whose) && line.contains(YES), "{at}: {when}: {line}");
    };
    is_open(&r, "at the start");
    until(&format!("{at}: told"), || r.heard().len() == 1);
    assert!(!by_user || r.heard()[0].contains(how) && r.heard()[0].contains(YES), "{at}: {:?}", r.heard());
    assert!(r.requests.lock().unwrap().is_empty() && r.typed().is_empty(), "{at}");
    // Another start: the same card, and nothing said.
    let r = next(&dir.0, there, is_there);
    short(100);
    is_open(&r, "at the next start");
    assert_eq!((r.heard(), r.typed()), (vec![], vec![]), "{at}");
    // It shows up there by a third one: over.
    let r = next(&dir.0, there, Some(true));
    until(&format!("{at}: over after all"), || r.a.list().is_empty() && r.cards() == 0);
    assert_eq!((r.heard(), r.typed()), (vec![], vec![]), "{at}");
}

/// A card whose answer may be in already: before the user's next one is
/// typed, the first is looked for once more. There, with the same words:
/// nothing is typed. There, with others: the card says so, and the next one goes in.
#[test]
fn the_first_answer_is_looked_for_before_another_is_typed() {
    for by_user in [true, false] {
        for (n, (is_there, words, goes_in)) in [(None, YES, true), (Some(false), YES, true), (Some(true), " yes, open  it.", false), (Some(true), NO, false)].into_iter().enumerate() {
            let at = format!("by the user {by_user}, there {is_there:?}, {words:?}");
            let dir = tmp(&format!("stop-again-{by_user}-{n}"));
            let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
            let r = next(&dir.0, &live("done", 5), None);
            until("its card says so", || r.line(&id).contains("may have gone in already"));
            short(40);
            *r.is_there.lock().unwrap() = is_there;
            let said = r.answer(&id, words, "done", 5);
            assert_eq!(r.typed(), if goes_in { vec![words.to_string()] } else { vec![] }, "{at}");
            if goes_in || words != NO {
                assert_eq!(said.unwrap().state.phase, Phase::Answered, "{at}");
                *r.is_there.lock().unwrap() = Some(true);
                until("its card is over", || r.a.get(&id).is_none());
            } else {
                let why = said.unwrap_err().to_string();
                let whose = if by_user { "your first answer" } else { "the tower's own answer" };
                assert!(why.contains(&format!("{whose} reached shop after all")) && why.contains(YES), "{at}: {why}");
                assert!(r.line(&id).contains("reached shop after all"), "{at}: {}", r.line(&id));
                short(40);
                r.answer(&id, words, "done", 5).unwrap();
                assert_eq!(r.typed(), vec![words.to_string()], "{at}: the user has read it");
            }
        }
    }
}

/// The same question asked once more, at the end of a later turn, has no
/// answer yet: the first one was to what was asked before, also over
/// another start. The user's next answer goes in, whatever it says.
#[test]
fn a_question_asked_anew_has_no_answer_yet() {
    for by_user in [true, false] {
        for again in [false, true] {
            let at = format!("by the user {by_user}, another start {again}");
            let dir = tmp(&format!("stop-anew-{by_user}-{again}"));
            let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
            let mut r = next(&dir.0, &live("working", 4), None);
            until("its card says so", || r.line(&id).contains("may have gone in already"));
            short(3);
            let q = r.a.asked_after(asks_now(), false);
            assert_eq!((q.id.as_str(), r.a.list().len()), (id.as_str(), 1), "{at}");
            *r.is_there.lock().unwrap() = Some(true);
            if again {
                r = next(&dir.0, &live("done", 5), Some(true));
                short(120);
            }
            assert!(r.a.get(&id).is_some_and(|s| s.state.phase == Phase::Open), "{at}");
            assert_eq!(r.answer(&id, YES, "done", 5).unwrap().state.phase, Phase::Answered, "{at}");
            assert_eq!(r.typed(), vec![YES.to_string()], "{at}");
        }
    }
}

/// Asked anew while the start still looks for the first answer, or just
/// before the stop: whatever became of that one, the question is open, on one
/// card, and the user hears of it once at most.
#[test]
fn a_question_asked_anew_while_the_first_answer_is_looked_for_stays_open() {
    for by_user in [true, false] {
        for on_disk in [false, true] {
            for is_there in [Some(true), Some(false), None] {
                let at = format!("by the user {by_user}, asked anew before the stop {on_disk}, there {is_there:?}");
                let dir = tmp(&format!("stop-meanwhile-{by_user}-{on_disk}-{is_there:?}"));
                let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
                let mut r = run(&dir.0, |_| ());
                // (It is found while the start still looks, however slow the computer is.)
                r.a.arrivals.within = Duration::from_millis(if is_there == Some(true) { 20_000 } else { 150 });
                *r.is_there.lock().unwrap() = Some(false);
                short(3);
                if on_disk {
                    let path = dir.0.join("questions.json");
                    let mut saved = Saved::load(&path);
                    saved.sets[0].set.at_ms = crate::history::now_ms();
                    saved.write(&path).unwrap();
                }
                starts(&r, &dir.0, &live("done", 5));
                short(20);
                if !on_disk {
                    r.a.asked_after(asks_now(), false);
                }
                *r.is_there.lock().unwrap() = is_there;
                let settled = |g: &landed::Going| g.leaves_open(&QuestionSet { id: id.clone(), ..Default::default() });
                until(&format!("{at}: it is known what became of it"), || !r.a.inner.lock().unwrap().going.iter().any(settled));
                r.a.clock.forward(5_001);
                until(&format!("{at}: it is the user's"), || r.a.get(&id).is_some_and(|s| s.state.phase == Phase::Open && s.state.decision == Decision::Escalated) && r.cards() == 1);
                // (The card is there a moment before what it says.)
                until(&format!("{at}: it says so, or has nothing to say"), || r.line(&id).is_empty() == (is_there == Some(true)));
                short(60);
                assert!(r.a.get(&id).is_some() && r.typed().is_empty() && r.heard().len() < 2, "{at}: {:?}", r.heard());
                assert_eq!(r.line(&id).is_empty(), is_there == Some(true), "{at}: {}", r.line(&id));
            }
        }
    }
}

/// The end of a turn is read a moment late: what it asks may be answered
/// by then, and is no newer than the answer that goes in. A stop at that
/// moment leaves it answered, as at any other.
#[test]
fn a_question_read_while_its_answer_goes_in_keeps_its_time() {
    for by_user in [true, false] {
        let (dir, left) = (tmp(&format!("stop-late-{by_user}")), tmp(&format!("stop-late2-{by_user}")));
        let copy = copies(&dir.0, &left.0);
        let r = run(&dir.0, move |a| {
            short(3);
            a.upsert(asks_now());
            a.save();
            copy();
        });
        let q = r.a.asked_after(asks_now(), true);
        r.a.reply_to(&q, &says(YES), by_user, Some(row("done", 4))).unwrap();
        let r = next(&left.0, &live("working", 4), Some(true));
        until(&format!("by the user {by_user}: it is over"), || r.a.get(&q.id).is_none() && r.cards() == 0);
    }
}

/// A note this tower can't read costs that note, not the cards.
#[test]
fn a_note_of_another_shape_costs_no_card() {
    let dir = tmp("stop-shape");
    let path = dir.0.join("questions.json");
    let id = stopped_typing(&dir.0, Way::AtOnce, true);
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let good = v["going"][0].clone();
    v["going"] = json!([{ "words": "from another tower" }, good, 7]);
    crate::save::whole(&path, &v.to_string()).unwrap();
    let saved = Saved::load(&path);
    assert_eq!((saved.sets.len(), saved.going.len()), (1, 1));
    assert!(saved.going[0].leaves_open(&saved.sets[0].set) && saved.sets[0].set.id == id);
}

/// The same card, answered while its session is at work: that answer waits, and goes in once.
#[test]
fn another_answer_waits_and_goes_in_once() {
    for by_user in [true, false] {
        let dir = tmp(&format!("stop-waits-{by_user}"));
        let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
        let r = next(&dir.0, &live("working", 4), None);
        until("its card says so", || r.line(&id).contains("may have gone in already"));
        assert_eq!(r.answer(&id, NO, "working", 4).unwrap().state.phase, Phase::Queued);
        // (The tower starts once more meanwhile.)
        let r = next(&dir.0, &live("working", 4), Some(true));
        r.seen("working", 4);
        r.seen("done", 5);
        r.seen("done", 5);
        assert_eq!((r.typed().len(), r.a.list().len()), (1, 0), "{:?}", r.typed());
        assert!(r.typed()[0].ends_with(NO));
    }
}

/// No tower answers a card that may be answered: not the one it was put
/// to, and not with its own pick.
#[test]
fn no_tower_answers_what_may_be_answered() {
    for is_there in [None, Some(false)] {
        let dir = tmp(&format!("stop-tower-{is_there:?}"));
        let id = stopped_typing(&dir.0, Way::AtOnce, false);
        let path = dir.0.join("questions.json");
        // (One that was the user's only because its tower took too long.)
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for of in ["/sets/0", "/going/0/reply/card"] {
            let set = v.pointer_mut(of).unwrap();
            (set["asks_tower"], set["reason"]) = (json!("tower-harbour"), json!(questions::NO_WORD));
        }
        crate::save::whole(&path, &v.to_string()).unwrap();
        let mut r = next(&dir.0, &live("done", 5), is_there);
        until("its card says so", || !r.line(&id).is_empty());
        r.a.relays = Arc::new(|_: &str, _: &str, _: &str, _: &str| Ok(true));
        assert!(r.a.told_by_tower("tower-harbour", HERE, "Yes, open it, please.").is_empty(), "{is_there:?}");
        let picks = json!([{ "label": "Open the PR", "why": "it is tested", "instruction": "Open the PR." }]);
        assert!(r.a.recommend(&id, &picks, Some("auto"), "", true).is_err());
        // (Nor with one that was decided before the card said so.)
        let set = r.a.get(&id).unwrap();
        assert!(r.a.reply_to(&set, &says(NO), false, Some(row("done", 5))).unwrap_err().is::<Late>());
        r.a.clock.forward(60_000);
        short(80);
        let set = r.a.get(&id).unwrap();
        assert_eq!((set.state.phase, set.state.decision, r.typed().len()), (Phase::Open, Decision::Escalated, 0), "{is_there:?}");
    }
}

/// An answer of the tower's own that waited comes due while the user's to the
/// same question is typed: it isn't typed, and nobody counts it as in.
#[test]
fn a_towers_waiting_answer_steps_back_for_the_users() {
    let dir = tmp("stop-back");
    let r = run(&dir.0, |_| ());
    let q = r.a.asked_after(asks_now(), true);
    r.a.reply_to(&q, &says(NO), false, Some(row("working", 4))).unwrap();
    let mut mine = r.a.clone();
    let (a, typed) = (r.a.clone(), r.typed.clone());
    mine.types = Arc::new(move |_: &str, text: &str| {
        typed.lock().unwrap().push(text.to_string());
        a.seen(HERE, &row("done", 5), &SessionStatus::parse("done"));
        Ok(())
    });
    let g = mine.type_in(HERE, Reply::to(&q, YES, None, &SessionStatus::Done, true, crate::history::now_ms()), YES.into(), None, true).unwrap();
    assert!(matches!(g, landed::Went::In(Some(_))) && r.typed() == [YES] && r.a.inner.lock().unwrap().went_in.is_empty(), "{:?}", r.typed());
    assert!(r.a.waiting_answers().is_empty() && Saved::load(&dir.0.join("questions.json")).replies.is_empty());
}

/// A dialog nobody had decided on was being answered by the user: its screen
/// says how it stands, and while it stands there it is somebody's.
#[test]
fn a_dialog_answered_at_the_stop_is_not_left_to_nobody() {
    let (dir, left) = (tmp("stop-dialog"), tmp("stop-dialog2"));
    let id = {
        let r = run(&dir.0, |_| ());
        let q = r.a.upsert(QuestionSet { created_ms: Some(1), ..super::command_tests::prompt(HERE, "node scripts/count.js boats") });
        r.a.keyed_in(&q, "Yes", crate::history::now_ms());
        copies(&dir.0, &left.0)();
        q.id
    };
    let saved = Saved::load(&left.0.join("questions.json"));
    assert_eq!((saved.going.len(), saved.sets.len(), saved.sets[0].set.state.decision), (1, 1, Decision::Deciding));
    let mut r = run(&left.0, |_| ());
    r.a.arrivals.look = Arc::new(|_: &Asks, _: &str| ());
    r.a.arrivals.result = Arc::new(|_: &QuestionSet, _: u64| None);
    starts(&r, &left.0, &live("blocked", 5));
    until("nothing is looked for", || r.a.inner.lock().unwrap().going.is_empty());
    r.a.clock.forward(3_600_000);
    until("it is the user's", || r.a.get(&id).is_some_and(|s| s.state.decision == Decision::Escalated) && r.cards() == 1);
}

/// While the tower's own answer is typed, the user's isn't, and the other
/// way round. One that can't be typed is out of the way of the next.
#[test]
fn one_answer_goes_in_at_a_time() {
    for first_by_user in [true, false] {
        let dir = tmp(&format!("stop-two-{first_by_user}"));
        let second = Arc::new(Mutex::new(None));
        let s = second.clone();
        let r = run(&dir.0, move |a| {
            if s.lock().unwrap().is_none() {
                *s.lock().unwrap() = Some(String::new());
                let set = a.list()[0].clone();
                let again = a.reply_to(&set, &says(NO), !first_by_user, Some(row("done", 4)));
                *s.lock().unwrap() = Some(format!("{:#}", again.unwrap_err()));
            }
        });
        let q = r.a.asked_after(asks_now(), true);
        r.a.reply_to(&q, &says(YES), first_by_user, Some(row("done", 4))).unwrap();
        assert_eq!(r.typed(), vec![YES.to_string()], "{first_by_user}");
        let why = second.lock().unwrap().clone().unwrap();
        assert!(why.contains(if first_by_user { "the user answered" } else { "already going in" }), "{first_by_user}: {why}");
    }
    let dir = tmp("stop-two-none");
    let mut r = run(&dir.0, |_| ());
    let q = r.a.asked_after(asks_now(), true);
    r.a.types = Arc::new(|_: &str, _: &str| bail!("no terminal"));
    assert!(r.a.reply_to(&q, &says(YES), false, Some(row("done", 4))).is_err());
    assert!(r.a.inner.lock().unwrap().going.is_empty() && Saved::load(&dir.0.join("questions.json")).going.is_empty() && r.a.get(&q.id).is_some());
}

/// One the tower had decided to answer, and hadn't begun to: its session
/// went on for another reason, and the user gets it.
#[test]
fn what_was_only_decided_is_not_answered() {
    for (n, (status, turn)) in THERE.into_iter().enumerate() {
        let dir = tmp(&format!("stop-decided-{n}"));
        let id = {
            let r = run(&dir.0, |_| ());
            let q = r.a.asked_after(asks_now(), false);
            r.a.looked_turn(HERE, Some(1), 4, crate::history::now_ms());
            r.a.transition(&q.id, &Ev::Decide { auto: true }).unwrap();
            q.id
        };
        let r = next(&dir.0, &live(status, turn), Some(true));
        r.a.clock.forward(5_001);
        until("it is the user's", || r.a.get(&id).is_some_and(|s| s.state.decision == Decision::Escalated) && r.cards() == 1);
        assert!(r.typed().is_empty(), "{status} {turn}");
    }
}

/// The session ended, or asks something else by now: no card for the
/// answer that was being typed. Lost: the user has their words back, and
/// the tower its own. When nobody can tell, the record says so.
#[test]
fn without_its_card_an_answer_leaves_a_line() {
    for by_user in [true, false] {
        for (what, there) in [("ended", Terminal::Gone), ("another", Terminal::Live { created_ms: Some(2), status: SessionStatus::Working, turn: Some(1) })] {
            let dir = tmp(&format!("stop-gone-{by_user}-{what}"));
            let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
            let r = next(&dir.0, &there, None);
            until("the record has it", || r.lines.lock().unwrap().iter().any(|l| l.contains("can't be told any more") && l.contains(YES)));
            assert_eq!((r.a.get(&id), r.cards(), r.typed().len()), (None, 0, 0), "{what}");
        }
        for is_there in [Some(false), None] {
            let dir = tmp(&format!("stop-else-{by_user}-{is_there:?}"));
            stopped_typing(&dir.0, Way::Waited, by_user);
            let other = questions::text_set(HERE, "shop", "The menu is green now. Should I delete the old one?", "");
            let mut saved = Saved::load(&dir.0.join("questions.json"));
            saved.sets = vec![SavedSet { created_ms: Some(1), ..SavedSet::of(&other) }];
            saved.write(&dir.0.join("questions.json")).unwrap();
            let r = next(&dir.0, &live("done", 6), is_there);
            let back = |to: &Arc<Mutex<Vec<String>>>| to.lock().unwrap().iter().filter(|l| l.contains(YES)).count();
            let lost = usize::from(is_there.is_some());
            until("whoever gave it, and the record, have it", || (back(&r.lines), back(&r.heard) + back(&r.brain)) == (1, lost));
            short(40);
            assert_eq!((r.a.list().len(), r.a.get(&other.id).is_some(), r.typed().len()), (1, true, 0));
            assert_eq!((back(&r.heard), back(&r.brain)), (lost * usize::from(by_user), lost * usize::from(!by_user)), "by the user {by_user}, {is_there:?}: {:?} {:?}", r.heard(), r.brain);
            assert_eq!(back(&r.lines), 1, "{:?}", r.lines);
        }
    }
}

/// A tower wrote to a session that had asked it something, and the last run
/// stopped before it was read whether that answers it. It is read again, and
/// until then nobody else is asked. When nobody can say, the card says that
/// it may be answered.
#[test]
fn what_a_tower_wrote_is_read_again() {
    const WROTE: &str = "A5, with the number.";
    for (n, (says, wrote)) in [(Some(true), true), (Some(false), true), (None, true), (Some(true), false)].into_iter().enumerate() {
        let at = format!("answers {says:?}, wrote {wrote}");
        let (dir, left): (Tmp, Tmp) = (tmp(&format!("stop-told-{n}")), tmp(&format!("stop-told2-{n}")));
        let id = {
            let mut r = run(&dir.0, |_| ());
            let copy = copies(&dir.0, &left.0);
            r.a.relays = Arc::new(move |_: &str, _: &str, _: &str, _: &str| {
                copy();
                Ok(true)
            });
            let q = r.a.put_to(asks_now(), "tower-harbour");
            assert_eq!(r.a.told_by_tower("tower-harbour", HERE, WROTE), vec![q.id.clone()], "{at}: without a stop it is over");
            q.id
        };
        let mut r = run(&left.0, |_| ());
        let (asked, go) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(false)));
        let (n, may) = (asked.clone(), go.clone());
        r.a.relays = Arc::new(move |_: &str, _: &str, _: &str, _: &str| {
            *n.lock().unwrap() += 1;
            while !*may.lock().unwrap() {
                short(2);
            }
            says.map_or_else(|| bail!("no model"), Ok)
        });
        r.a.wrote = Arc::new(move |tower: &str, session: &str, _: u64| if wrote && (tower, session) == ("tower-harbour", HERE) { vec![WROTE.into()] } else { vec![] });
        // (A card's own buttons are read before it comes.)
        r.a.choices = Some(Arc::new(|_: &str, _: &str, _: &str| {
            short(40);
            Ok(vec![questions::Rec { label: "Take A5".into(), why: String::new(), choice: json!({ "other": "Take A5." }), ..Default::default() }])
        }));
        r.a.waits.own_ms = OWN_MS;
        starts(&r, &left.0, &live("working", 4));
        if wrote {
            until("it is read again", || *asked.lock().unwrap() == 1);
            // However long that takes: nobody is asked meanwhile.
            r.a.clock.forward(3_600_000);
            short(60);
            assert_eq!((r.a.get(&id).is_some(), r.cards(), r.heard().len()), (true, 0, 0), "{at}");
        }
        *go.lock().unwrap() = true;
        match (says, wrote) {
            (Some(true), true) => {
                until("it is over", || r.a.get(&id).is_none() && r.cards() == 0);
                assert!(r.heard().is_empty(), "{at}: {:?}", r.heard());
            }
            (None, _) => {
                until("its card says so, and the user hears of it", || r.line(&id).contains("may be answered already") && r.heard().len() == 1);
                short(40);
                assert!(r.line(&id).contains(WROTE), "{at}: {}", r.line(&id));
                assert_eq!((r.cards(), r.heard().len()), (1, 1), "{at}: {:?}", r.heard());
            }
            _ => {
                short(60);
                r.a.clock.forward(3_600_000);
                until("the user's in the end", || r.cards() == 1);
                assert_eq!((r.a.get(&id).map(|s| s.state.decision), r.line(&id).as_str()), (Some(Decision::Escalated), ""), "{at}");
                assert_eq!(*asked.lock().unwrap(), usize::from(wrote), "{at}");
            }
        }
        assert!(r.typed().is_empty(), "{at}");
    }
}

/// The user's answer goes in while Herdr is asked where the transcript ends: the tower's own isn't typed behind it.
#[test]
fn the_towers_own_answer_steps_back_for_one_that_went_in_meanwhile() {
    let dir = tmp("stop-places");
    let r = run(&dir.0, |_| ());
    let q = r.a.asked_after(asks_now(), true);
    let users = r.a.clone();
    let mut own = r.a.clone();
    let set = q.clone();
    own.arrivals.places = Arc::new(move |_: &str| {
        users.reply_to(&set, &says(YES), true, Some(row("done", 4))).unwrap();
        vec![]
    });
    let said = own.reply_to(&q, &says(NO), false, Some(row("done", 4)));
    assert_eq!(r.typed(), vec![YES.to_string()], "{said:?}");
}

/// The tower was down for longer than an answer is on its way, and the first
/// looks fail. Whoever answers the card in that moment, on a screen that has
/// it still, waits for what becomes of the first one: nothing is typed twice.
#[test]
fn after_a_long_stop_the_first_answer_still_goes_in() {
    for (by_user, ago) in [(true, 10_000), (true, 4 * 60_000), (false, 10_000), (false, 4 * 60_000)] {
        let dir = tmp(&format!("stop-long-{by_user}-{ago}"));
        let id = stopped_typing(&dir.0, Way::AtOnce, by_user);
        let path = dir.0.join("questions.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let back = |v: &mut Value| *v = json!(v.as_u64().unwrap() - ago);
        back(v.pointer_mut("/going/0/typed_ms").unwrap());
        back(v.pointer_mut("/sets/0/at_ms").unwrap());
        crate::save::whole(&path, &v.to_string()).unwrap();
        let mut r = run(&dir.0, |_| ());
        r.a.arrivals.within = Duration::from_secs(60);
        let slow = Arc::new(Mutex::new(true));
        let s = slow.clone();
        r.a.arrivals.there = Arc::new(move |_: &str, _: &str, _: &[Place]| if *s.lock().unwrap() { Err(crate::daemon::arrived::NoWord) } else { Ok(Some(true)) });
        starts(&r, &dir.0, &live("done", 5));
        short(40);
        let _ = r.answer(&id, YES, "done", 5);
        *slow.lock().unwrap() = false;
        until("the first is in", || r.a.get(&id).is_none() && r.a.inner.lock().unwrap().going.is_empty());
        assert!(r.typed().is_empty() && r.heard().is_empty(), "by the user {by_user}, {ago}: {:?} {:?}", r.typed(), r.heard());
    }
}

/// One that waited is its card's answer itself: it is typed, once.
#[test]
fn the_towers_own_answer_that_waited_goes_in_once() {
    let dir = tmp("stop-waited-own");
    let r = run(&dir.0, |_| ());
    let q = r.a.asked_after(asks_now(), true);
    r.a.reply_to(&q, &says(NO), false, Some(row("working", 4))).unwrap();
    assert!(r.typed().is_empty());
    r.a.seen(&q.session, &row("done", 5), &crate::hc::SessionStatus::Done);
    short(60);
    assert_eq!(r.typed().len(), 1, "{:?}", r.typed());
    r.a.seen(&q.session, &row("done", 5), &crate::hc::SessionStatus::Done);
    short(60);
    assert_eq!(r.typed().len(), 1);
}

/// Asked anew before the stop, and the tower it was put to wrote there since:
/// that is read again, whatever becomes of its own answer to what was asked before.
#[test]
fn what_a_tower_wrote_to_a_question_asked_anew_is_read_again() {
    let dir = tmp("stop-anew-told");
    let id = stopped_typing(&dir.0, Way::AtOnce, false);
    short(3);
    let path = dir.0.join("questions.json");
    let mut saved = Saved::load(&path);
    let set = &mut saved.sets[0].set;
    set.at_ms = crate::history::now_ms();
    set.asks_tower = "tower-harbour".into();
    (set.status, set.decision) = ("open".into(), Some("deciding".into()));
    saved.write(&path).unwrap();
    let mut r = run(&dir.0, |_| ());
    // (The first answer is still looked for all the while.)
    r.a.arrivals.within = Duration::from_secs(60);
    *r.is_there.lock().unwrap() = Some(false);
    r.a.relays = Arc::new(|_: &str, _: &str, _: &str, _: &str| Ok(true));
    r.a.wrote = Arc::new(|_: &str, _: &str, _: u64| vec!["A5, with the number.".into()]);
    starts(&r, &dir.0, &live("working", 5));
    until("it is read, and over", || r.a.get(&id).is_none());
    assert!(r.typed().is_empty() && r.heard().is_empty(), "{:?}", r.heard());
}
