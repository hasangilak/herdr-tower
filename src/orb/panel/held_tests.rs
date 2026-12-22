//! The open card on a drawn panel: what comes while it is open, and what
//! stands in its place once it is over (`held`, `over`).

use gpui::TestAppContext;
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, question, set, wait};
use super::held::News;
use super::over::Pauses;
use super::still::No;
use crate::orb::look::Choice;

const LONG: &str = "The flag is in and both ways are wired behind it. With 10% first we see real numbers within a day; with everyone we learn faster and have nothing to compare with. The switch back takes a minute and touches one line.";

fn news(w: &mut Win) -> News {
    w.panel.read_with(w.cx, |p, _| p.news())
}

fn told(w: &mut Win) -> Option<No> {
    w.panel.read_with(w.cx, |p, _| p.still.told())
}

/// `question(id)` with its words, and what speaks for each answer.
fn worded(id: &str, summary: &str, why: &str) -> Value {
    let mut d = question(id);
    (d["summary"], d["detail"]) = (json!(summary), json!(summary));
    for o in d["options"].as_array_mut().unwrap() {
        o["why"] = json!(why);
    }
    d
}

/// Text that comes late moves nothing: a word says it is there, and a click on that shows it.
#[gpui::test]
fn what_came_late_waits_behind_a_word(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "late", look, full, vec![question("d1")], vec![]);
        w.here();
        let was = w.answer("d1");
        assert_eq!((news(&mut w), w.at("card-news")), (News::None, None), "{look:?} {full}");
        w.now_has(vec![worded("d1", LONG, "it is what the last three were")], vec![]);
        w.draw();
        assert_eq!((w.answer("d1"), news(&mut w)), (was, News::More), "{look:?} {full}");
        let word = w.at("card-news").expect("the word").center();
        w.click(word, 1, 0);
        w.draw();
        assert!(w.answer("d1").y > was.y + gpui::px(20.0), "{look:?} {full}: it doesn't show");
        assert_eq!((news(&mut w), w.at("card-news")), (News::None, None), "{look:?} {full}");
        // It still takes its answer.
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(w.answered("d1"), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// The answer to what the user asked on the card moves nothing under their
/// hand: a word says that it is there, a click shows it, and the card's own
/// answers still take a press meanwhile. A question they add is their own
/// doing: that one shows at once.
#[gpui::test]
fn the_answer_to_a_question_on_the_card_waits_behind_a_word(cx: &mut TestAppContext) {
    let line = |why: &str, asked: Value| {
        let mut d = question("d1");
        (d["again"], d["asked_back"]) = (json!({ "why": why, "at_ms": 1_700_000_000_000u64 }), asked);
        d
    };
    let waits = line("Waiting for the answer to \"is it tested?\", asked", json!([{ "n": 1, "words": "is it tested?", "answer": "" }]));
    let told = line(&format!("You asked \"is it tested?\": {LONG} Answered by the tower"), json!([{ "n": 1, "words": "is it tested?", "answer": LONG }]));
    let two = line("1. Waiting for the answer to \"is it tested?\"\n2. Waiting for the answer to \"who made it?\", asked", json!([{ "n": 1, "answer": "" }, { "n": 2, "answer": "" }]));
    for (look, full) in EVERY {
        for click in [true, false] {
            let mut w = Win::open(cx, "asked", look, full, vec![waits.clone()], vec![]);
            w.here();
            wait(READ);
            let was = w.answer("d1");
            w.now_has(vec![told.clone()], vec![]);
            w.draw();
            assert_eq!((w.answer("d1"), news(&mut w)), (was, News::Answer), "{look:?} {full}");
            if click {
                let word = w.at("card-news").expect("the word").center();
                w.click(word, 1, 0);
                w.draw();
                assert!(w.answer("d1").y > was.y + gpui::px(15.0), "{look:?} {full}: it doesn't show");
                assert_eq!(news(&mut w), News::None, "{look:?} {full}");
                wait(READ);
            }
            let spot = w.answer("d1");
            w.click(spot, 1, 0);
            assert!(w.answered("d1"), "{look:?} {full} {click}");
        }
        let mut w = Win::open(cx, "asked-two", look, full, vec![waits.clone()], vec![]);
        w.here();
        w.now_has(vec![two.clone()], vec![]);
        w.draw();
        assert_eq!(news(&mut w), News::None, "{look:?} {full}: their own second question");
    }
}

/// An answer may still be given while more waits to be read; not when what the card says isn't so any more.
#[gpui::test]
fn a_press_on_what_isnt_so_any_more_shows_what_is(cx: &mut TestAppContext) {
    let first = worded("d1", "Both are ready.", "");
    let more = worded("d1", "Both are ready.", "it is what the last three were");
    let other = worded("d1", "The red one was withdrawn this morning.", "");
    let mut stake = first.clone();
    stake["why"] = json!("it deletes the old one");
    let mut pick = first.clone();
    (pick["options"][0]["pick"], pick["options"][1]["pick"]) = (json!(false), json!(true));
    for (look, full) in EVERY {
        for key in [false, true] {
            for (now, holds) in [(&more, true), (&other, false), (&stake, false), (&pick, false)] {
                let mut w = Win::open(cx, "other", look, full, vec![first.clone()], vec![]);
                w.here();
                wait(READ);
                let was = w.answer("d1");
                w.now_has(vec![now.clone()], vec![]);
                w.draw();
                assert_eq!(w.answer("d1"), was, "{look:?} {full}: it moved");
                let press = |w: &mut Win| {
                    let spot = w.answer("d1");
                    if key { w.key_1() } else { w.click(spot, 1, 0) }
                };
                let what = format!("{look:?} {full} key {key} {now}");
                if holds {
                    press(&mut w);
                    assert!(w.answered("d1"), "{what}: {:?}", told(&mut w));
                    continue;
                }
                assert_eq!(news(&mut w), News::Changed, "{what}");
                press(&mut w);
                assert!(!w.answered("d1"), "{what}: it went by what was no longer so");
                assert_eq!((told(&mut w), news(&mut w)), (Some(No::Changed), News::None), "{what}");
                wait(READ);
                press(&mut w);
                assert!(w.answered("d1"), "{what}: the calm press is dead: {:?}", told(&mut w));
            }
        }
    }
}

/// Nobody touched the window for a while: the card is as it is now, and no word has to be clicked.
#[gpui::test]
fn with_nobody_there_a_card_is_as_it_is_now(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "alone", look, full, vec![question("d1")], vec![]);
        let was = w.answer("d1");
        w.now_has(vec![worded("d1", LONG, "")], vec![]);
        w.draw();
        assert!(w.answer("d1").y > was.y, "{look:?} {full}");
        assert_eq!(news(&mut w), News::None);
    }
}

/// The tower's own answers to a dialog come after its card: the dialog's stay where they are, and the one it would pick is marked.
#[gpui::test]
fn the_towers_answers_to_a_dialog_wait_too(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut early = set("d1", "claude-ask", 1, false);
        early["recommendations"] = Value::Null;
        let mut late = set("d1", "claude-ask", 1, false);
        late["recommendations"] = json!([{ "tab": 0, "options": [{ "label": "Two", "why": "it is the newer one", "choice": 1 }, { "label": "Both, one after the other", "why": "slower" }] }]);
        let mut w = Win::open(cx, "recs", Choice::Night, full, vec![asked("d1", "choice")], vec![]);
        w.asks(asked("d1", "choice"), early);
        w.here();
        let offers = |w: &mut Win| {
            let list = w.panel.update(w.cx, |p, cx| {
                let d = p.drawn_card(cx).unwrap();
                p.card_answers(&d, cx).into_iter().map(|a| (a.label, a.pick)).collect::<Vec<_>>()
            });
            list.into_iter().enumerate().map(|(i, (label, pick))| (label, pick, w.at(&format!("answer-d1-{i}")))).collect::<Vec<_>>()
        };
        let was = offers(&mut w);
        assert_eq!(was.iter().map(|o| (o.0.as_str(), o.1)).collect::<Vec<_>>(), [("One", false), ("Two", false)]);
        w.asks(asked("d1", "choice"), late);
        w.draw();
        let is = offers(&mut w);
        assert_eq!(is.iter().map(|o| (o.0.as_str(), o.1)).collect::<Vec<_>>(), [("One", false), ("Two", true)]);
        assert_eq!(is.iter().map(|o| o.2).collect::<Vec<_>>(), was.iter().map(|o| o.2).collect::<Vec<_>>());
        let word = w.at("card-news").expect("the word").center();
        w.click(word, 1, 0);
        w.draw();
        assert_eq!(offers(&mut w).iter().map(|o| o.0.clone()).collect::<Vec<_>>(), ["Two", "Both, one after the other", "One"]);
    }
}

/// What stands in the place of a card that is over, and what it says.
fn over(w: &mut Win) -> Option<String> {
    let line = w.panel.read_with(w.cx, |p, _| p.over_line());
    assert_eq!(line.is_some(), w.at("just-over").is_some());
    line
}

/// The moments these tests use: long enough to be looked at on a machine that stalls.
const LONG_MS: u64 = 1_500;

fn real(w: &mut Win) {
    let (here, elsewhere) = (std::time::Duration::from_millis(LONG_MS), std::time::Duration::from_millis(LONG_MS));
    w.panel.update(w.cx, |p, _| p.pauses = Pauses { here, elsewhere });
}

#[test]
fn an_own_answer_is_said_for_a_shorter_time_than_anothers() {
    assert_eq!((Pauses::REAL.here.as_millis(), Pauses::REAL.elsewhere.as_millis()), (500, 1_500));
}

/// The first answer of card `id` as it is drawn, if it is.
fn drawn(w: &mut Win, id: &str) -> bool {
    [format!("answer-{id}-0"), format!("act-{id}-0")].iter().any(|n| w.at(n).is_some())
}

/// The next card doesn't come under the finger: the one answered stays a
/// moment, as high as it was; then the next takes a press once it stood.
#[gpui::test]
fn the_next_card_waits_for_the_one_before(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "next", look, full, vec![question("d1"), question("d2")], vec![]);
        real(&mut w);
        wait(READ);
        let spot = w.answer("d1");
        let high = w.panel.read_with(w.cx, |p, _| p.kept.high());
        w.click(spot, 1, 0);
        // (The tower has it, and says so.)
        w.has(json!({ "running": true, "decisions": [question("d2")], "questions": [], "decisions_over": [{ "id": "d1", "state": "answered", "by": "mac", "answer": "The blue one", "closed_ms": crate::history::now_ms() }] }), &[]);
        assert_eq!(over(&mut w).as_deref(), Some("You answered: The blue one"), "{look:?} {full}");
        assert_eq!(f32::from(w.at("just-over").unwrap().size.height), high, "{look:?} {full}: as high as its card");
        assert!(!drawn(&mut w, "d2"), "{look:?} {full}");
        // The same spot, and key 1: nothing, and it isn't typed either.
        w.click(spot, 1, 0);
        w.key_1();
        assert_eq!(w.panel.read_with(w.cx, |p, cx| p.text.read(cx).value().to_string()), "", "{look:?} {full}");
        let d2 = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.said_of("d2"));
        assert_eq!(d2, None, "{look:?} {full}");
        wait(LONG_MS + 60);
        w.draw();
        assert_eq!(over(&mut w), None);
        assert!(drawn(&mut w, "d2"), "{look:?} {full}");
        // (As before, an answer goes to a tower that isn't there, which it says.)
        w.panel.update(w.cx, |p, _| p.status = None);
        let sent = |w: &mut Win| w.answered("d2");
        let spot = w.answer("d2");
        w.click(spot, 1, 0);
        assert_eq!((sent(&mut w), told(&mut w)), (false, Some(No::New)), "{look:?} {full}: it had only just come up");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(sent(&mut w), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// A card that somebody else settled says who, a little longer.
#[gpui::test]
fn a_card_settled_elsewhere_says_what_became_of_it(cx: &mut TestAppContext) {
    let over_by = |state: &str, by: &str, answer: &str| json!([{ "id": "d1", "state": state, "by": by, "answer": answer, "closed_ms": crate::history::now_ms() }]);
    let ends = [
        (over_by("answered", "phone:p1", "The red one"), "Answered on your phone: The red one"),
        (over_by("answered", "tower-shop", "The red one"), "The tower answered: The red one"),
        (over_by("stopped", "", ""), "Not needed any more"),
        (Value::Null, "Not open any more"),
    ];
    for (look, full) in EVERY {
        for (ends, says) in &ends {
            let mut w = Win::open(cx, "else", look, full, vec![question("d1"), question("d2")], vec![]);
            real(&mut w);
            w.here();
            w.draw();
            w.has(json!({ "running": true, "decisions": [question("d2")], "questions": [], "decisions_over": ends }), &[]);
            assert_eq!(over(&mut w).as_deref(), Some(*says), "{look:?} {full}");
            assert!(!drawn(&mut w, "d2"), "{look:?} {full}");
            wait(LONG_MS + 60);
            w.draw();
            assert!(over(&mut w).is_none() && drawn(&mut w, "d2"), "{look:?} {full}");
        }
    }
}

/// What is on its way for card `id`, as the tower gets it.
fn sends(w: &mut Win, id: &str) -> Value {
    w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.sends(id).cloned()).unwrap_or(Value::Null)
}

/// With an answer goes who gave it, the words it had and how long it had
/// stood there, a dialog's included: the tower checks them too.
#[gpui::test]
fn an_answer_says_how_long_it_had_stood(cx: &mut TestAppContext) {
    for full in [false, true] {
        for key in [false, true] {
            let mut w = Win::open(cx, "says", Choice::Night, full, vec![question("d1")], vec![]);
            wait(READ + 100);
            let spot = w.answer("d1");
            if key { w.key_1() } else { w.click(spot, 1, 0) }
            let body = sends(&mut w, "d1");
            assert_eq!((&body["choice"], &body["label"], &body["by"]), (&json!(0), &json!("The blue one"), &json!("mac")), "{body}");
            assert!(body["shown_ms"].as_u64().is_some_and(|ms| (READ + 100..60_000).contains(&ms)), "{body}");
        }
        let id = "d0123456789ab";
        let mut w = Win::open(cx, "says-set", Choice::Night, full, vec![asked(id, "choice")], vec![]);
        w.asks(asked(id, "choice"), set(id, "claude-ask", 1, false));
        wait(READ + 100);
        let spot = w.answer(id);
        w.click(spot, 1, 0);
        let body = sends(&mut w, id);
        assert_eq!((body["answers"].as_array().map(Vec::len), &body["by"]), (Some(1), &json!("mac")), "{body}");
        assert!(body["shown_ms"].as_u64().is_some_and(|ms| ms >= READ + 100), "{body}");
    }
}

/// The tower said no: the card is back with its answers, and with why.
#[gpui::test]
fn a_refusal_by_the_tower_shows_on_the_card(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "refused", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(drawn(&mut w, "d2"));
        let tower = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        tower.update(w.cx, |t, cx| {
            let n = t.deck.last_left(crate::history::now_ms()).map(|l| l.n).unwrap();
            assert!(t.deck.goes("d1", n).is_some());
            t.acts.sent_over("d1");
            t.deck.failed("d1", crate::pressed::TOO_SOON.into());
            cx.notify();
        });
        w.draw();
        // (It comes back in the queue; the one in view stays in view.)
        assert!(drawn(&mut w, "d2") && w.at("queue-d1").is_some(), "{full}");
        let row = w.at("queue-d1").unwrap().center();
        w.click(row, 1, 0);
        w.draw();
        assert!(drawn(&mut w, "d1") && w.at("trouble-d1").is_some(), "{full}");
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(w.answered("d1"), "{full}: {:?}", told(&mut w));
    }
}

/// Its space was muted: the card is still open, and nothing says it is over.
#[gpui::test]
fn a_card_whose_space_is_muted_isnt_called_over(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "muted", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        real(&mut w);
        let is = |mute: bool| {
            let mut first = question("d1");
            (first["space"], first["muted"]) = (json!("docs"), json!(mute));
            let spaces = [("docs", mute), ("shop", false)].map(|(name, mute)| json!({ "name": name, "goal": "", "state": "open", "mute": mute, "sessions": [] }));
            json!({ "running": true, "decisions": [first, question("d2")], "questions": [], "missions": { "spaces": spaces } })
        };
        w.has(is(false), &[]);
        assert!(drawn(&mut w, "d1"), "{full}");
        w.here();
        w.has(is(true), &[]);
        assert_eq!(over(&mut w).as_deref(), Some("Its space is muted now"), "{full}");
        wait(LONG_MS + 60);
        w.draw();
        assert!(over(&mut w).is_none() && drawn(&mut w, "d2"), "{full}");
    }
}

/// Settled while nobody was at the window: who comes back sees the next card, not what became of one they never saw.
#[gpui::test]
fn with_nobody_there_nothing_is_said_of_a_card(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "away", look, full, vec![question("d1"), question("d2")], vec![]);
        real(&mut w);
        w.draw();
        w.now_has(vec![question("d2")], vec![]);
        assert_eq!((over(&mut w), drawn(&mut w, "d2")), (None, true), "{look:?} {full}");
    }
}

/// A number typed after the card's moment, or where no card is, is a number.
#[gpui::test]
fn a_receipt_keeps_no_key_after_its_moment(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "keys", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        real(&mut w);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(over(&mut w).is_some());
        // Off to Settings within that half second, and nothing draws the card's place again.
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Settings, cx));
        w.draw();
        assert!(!w.panel.read_with(w.cx, |p, cx| p.keeps_keys(cx)), "{full}: another view");
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::All, cx));
        w.draw();
        wait(LONG_MS + 60);
        assert!(!w.panel.read_with(w.cx, |p, cx| p.keeps_keys(cx)), "{full}: its moment is over, drawn or not");
    }
}

/// A card picked from the rest says what became of it as any other does, and so does the one after it.
#[gpui::test]
fn a_picked_card_gets_its_receipt_too(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "picked", look, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
        real(&mut w);
        w.draw();
        let tower = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        tower.update(w.cx, |t, cx| {
            t.deck.focus = Some("d3".into());
            cx.notify();
        });
        w.draw();
        assert!(drawn(&mut w, "d3"), "{look:?} {full}");
        for (id, rest) in [("d3", vec!["d1", "d2"]), ("d1", vec!["d2"])] {
            wait(READ);
            w.panel.update(w.cx, |p, _| p.status = None);
            let spot = w.answer(id);
            w.click(spot, 1, 0);
            // (The tower has it, and says so.)
            let rest: Vec<Value> = rest.into_iter().map(question).collect();
            w.has(json!({ "running": true, "decisions": rest, "questions": [], "decisions_over": [{ "id": id, "state": "answered", "by": "mac", "answer": "The blue one", "closed_ms": crate::history::now_ms() }] }), &[]);
            assert!(over(&mut w).is_some(), "{look:?} {full} {id}: {:?}", told(&mut w));
            wait(LONG_MS + 60);
            w.draw();
            assert!(over(&mut w).is_none(), "{look:?} {full} {id}");
        }
    }
}

/// Undo, a card picked from the rest and another view don't wait.
#[gpui::test]
fn what_the_user_does_next_doesnt_wait_for_it(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "undo", Choice::Night, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
        real(&mut w);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(over(&mut w).is_some());
        let undo = w.at("take-back-d1").expect("Undo").center();
        w.click(undo, 1, 0);
        w.draw();
        assert!(over(&mut w).is_none() && drawn(&mut w, "d1"), "{full}: Undo brings it back at once");
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(over(&mut w).is_some(), "{full}: {:?}", told(&mut w));
        let row = w.at("queue-d3").expect("its row").center();
        w.click(row, 1, 0);
        w.draw();
        assert!(over(&mut w).is_none() && drawn(&mut w, "d3"), "{full}: picked");
    }
}
