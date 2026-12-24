//! The open card on a drawn panel: what comes while it is open, and what
//! stands in its place once it is over (`held`, `over`).

use gpui::TestAppContext;
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, merge, pr, question, set, wait};
use super::held::News;
use super::over::SAYS;
use super::still::No;
use crate::orb::look::Choice;
use crate::orb::nav::Scope;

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

/// What an answer does for good is held with the question that says so, and the headline with it.
/// That it can't be taken back by now is another question: the first press only shows that.
#[gpui::test]
fn what_an_answer_does_is_held_with_the_question(cx: &mut TestAppContext) {
    let with = |does: Value| {
        let mut d = question("d1");
        (d["title"], d["does"]) = (json!("Reset the counters (f20)?"), does);
        d
    };
    let drawn = |w: &mut Win| w.panel.update(w.cx, |p, cx| p.drawn_card(cx)).expect("the card").does;
    for (look, full) in EVERY {
        for (was, now, other) in [(json!(["merge"]), json!([]), false), (json!(["delete"]), json!(["unsure"]), false), (json!([]), json!(["delete"]), true)] {
            let what = format!("{look:?} {full} {was} {now}");
            let mut w = Win::open(cx, "does", look, full, vec![with(was.clone())], vec![]);
            w.here();
            wait(READ);
            w.now_has(vec![with(now.clone())], vec![]);
            w.draw();
            assert_eq!((json!(drawn(&mut w)), news(&mut w)), (was, if other { News::Changed } else { News::None }), "{what}");
            let spot = w.answer("d1");
            w.click(spot, 1, 0);
            if other {
                assert!(!w.answered("d1") && told(&mut w) == Some(No::Changed), "{what}: {:?}", told(&mut w));
                w.draw();
                assert_eq!(json!(drawn(&mut w)), now, "{what}");
                wait(READ);
                w.draw();
                let spot = w.answer("d1");
                w.click(spot, 1, 0);
            }
            assert!(w.answered("d1"), "{what}: {:?}", told(&mut w));
        }
    }
}

/// That its session's PR has a conflict too comes late, and moves nothing either.
#[gpui::test]
fn what_else_its_session_has_waits_behind_a_word(cx: &mut TestAppContext) {
    let mut more = question("d1");
    more["too"] = json!(["Its PR #12 has a conflict, too."]);
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "too", look, full, vec![question("d1")], vec![]);
        w.here();
        wait(READ);
        let was = w.answer("d1");
        w.now_has(vec![more.clone()], vec![]);
        w.draw();
        assert_eq!((w.answer("d1"), news(&mut w)), (was, News::More), "{look:?} {full}");
        let word = w.at("card-news").expect("the word").center();
        w.click(word, 1, 0);
        w.draw();
        assert!(w.answer("d1").y > was.y + gpui::px(15.0) && news(&mut w) == News::None, "{look:?} {full}: it doesn't show");
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(w.answered("d1"), "{look:?} {full}");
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

/// Questions in a dialog the tower can't press: all of them with their options to read, and one button, to the session.
/// Once it can, the open card is one like any other.
#[gpui::test]
fn questions_to_be_answered_in_the_session_say_so(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        let mut there = set("d1", "claude-ask", 3, false);
        (there["recommendations"], there["cut"], there["reason"]) = (Value::Null, json!(true), json!(crate::questions::ONLY_THERE));
        let mut matched = there.clone();
        (matched["cut"], matched["reason"]) = (json!(false), json!("it needs your call"));
        let mut w = Win::open(cx, "there", look, true, vec![asked("d1", "choice")], vec![]);
        w.asks(asked("d1", "choice"), there);
        w.here();
        let before = look == Choice::Before;
        let answers = |w: &mut Win| w.panel.update(w.cx, |p, cx| p.drawn_card(cx).map(|d| p.card_answers(&d, cx).into_iter().map(|a| a.label).collect::<Vec<_>>())).unwrap();
        assert_eq!(answers(&mut w), ["Open the session"], "{look:?}");
        let id = w.panel.update(w.cx, |p, cx| p.drawn_card(cx).and_then(|d| p.set_of(&d, cx))).unwrap().id;
        assert!((0..3).all(|t| w.at(&format!("there-{id}-{t}")).is_some()), "{look:?}: every question");
        assert_eq!(w.at(&if before { format!("show-{id}") } else { "answer-d1-0".into() }).is_some(), true, "{look:?}: the way there");
        assert!(["own", "pick"].iter().all(|b| w.at(&format!("{b}-{id}-0-0")).is_none()) && w.at("answer-d1-1").is_none(), "{look:?}: nothing else to press");
        w.asks(asked("d1", "choice"), matched);
        w.draw();
        assert_eq!(answers(&mut w), ["One", "Two"], "{look:?}");
        assert!(w.at(&format!("there-{id}-0")).is_none() && news(&mut w) == News::None, "{look:?}");
    }
}

/// What stands in the place of a card that is over, and what it says.
fn over(w: &mut Win) -> Option<String> {
    let line = w.panel.read_with(w.cx, |p, _| p.over_line());
    assert_eq!(line.is_some(), w.at("just-over").is_some());
    line
}

/// As a window has it that nobody tests.
fn real(w: &mut Win) {
    w.panel.update(w.cx, |p, _| p.says = SAYS);
}

/// The state once card `id` was answered by `by`, and `rest` is left.
fn answered_by(id: &str, by: &str, rest: &[&str]) -> Value {
    let rest: Vec<Value> = rest.iter().map(|id| question(id)).collect();
    json!({ "running": true, "decisions": rest, "questions": [], "decisions_over": [{ "id": id, "state": "answered", "by": by, "answer": "The blue one", "closed_ms": crate::history::now_ms() }] })
}

/// The first answer of card `id` as it is drawn, if it is.
fn drawn(w: &mut Win, id: &str) -> bool {
    [format!("answer-{id}-0"), format!("act-{id}-0")].iter().any(|n| w.at(n).is_some())
}

/// After the user's own answer the next card stands there at once, where the
/// one before stood, and takes a press once it stood too.
#[gpui::test]
fn the_next_card_is_there_at_once_and_waits_for_its_press(cx: &mut TestAppContext) {
    // On a machine that stalled, the card had stood for long enough by the time it was pressed.
    let stood = |at: std::time::Instant| {
        let stood = at.elapsed().as_millis() as u64 >= super::still::STOOD_MS;
        if stood {
            eprintln!("[held] this machine stalled: not told");
        }
        stood
    };
    'looks: for (look, full) in EVERY {
        let mut w = Win::open(cx, "next", look, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
        real(&mut w);
        wait(READ);
        let sent = |w: &mut Win, id: &str| w.answered(id);
        for (id, next, rest) in [("d1", "d2", vec!["d2", "d3"]), ("d2", "d3", vec!["d3"])] {
            let spot = w.answer(id);
            w.click(spot, 1, 0);
            assert!(sent(&mut w, id), "{look:?} {full} {id}: {:?}", told(&mut w));
            // (As before, an answer goes to a tower that isn't there, which it says.)
            w.panel.update(w.cx, |p, _| p.status = None);
            let at = std::time::Instant::now();
            w.has(answered_by(id, "mac", &rest), &[]);
            assert_eq!((over(&mut w), drawn(&mut w, next)), (None, true), "{look:?} {full}");
            let there = w.answer(next);
            assert_eq!(there, spot, "{look:?} {full}: where the one before stood");
            // The same spot and key 1, right away: nothing goes, and nothing is typed.
            w.click(there, 1, 0);
            if sent(&mut w, next) && stood(at) {
                continue 'looks;
            }
            assert_eq!((sent(&mut w, next), told(&mut w)), (false, Some(No::New)), "{look:?} {full}: it had only just come up");
            w.key_1();
            if sent(&mut w, next) && stood(at) {
                continue 'looks;
            }
            assert!(!sent(&mut w, next), "{look:?} {full}");
            assert_eq!(w.panel.read_with(w.cx, |p, cx| p.text.read(cx).value().to_string()), "", "{look:?} {full}");
            wait(READ);
        }
        let spot = w.answer("d3");
        w.click(spot, 1, 0);
        assert!(sent(&mut w, "d3"), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// A card that somebody else settled says who, as high as it was.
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
            let high = w.panel.read_with(w.cx, |p, _| p.kept.high());
            w.has(json!({ "running": true, "decisions": [question("d2")], "questions": [], "decisions_over": ends }), &[]);
            assert_eq!(over(&mut w).as_deref(), Some(*says), "{look:?} {full}");
            assert!(!drawn(&mut w, "d2"), "{look:?} {full}");
            assert_eq!(f32::from(w.at("just-over").unwrap().size.height), high, "{look:?} {full}");
            // A number then is nobody's answer, and isn't typed either.
            w.key_1();
            assert_eq!(w.panel.read_with(w.cx, |p, cx| p.text.read(cx).value().to_string()), "", "{look:?} {full}");
            wait(SAYS.as_millis() as u64 + 60);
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
        wait(SAYS.as_millis() as u64 + 60);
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
        w.here();
        w.draw();
        w.has(answered_by("d1", "phone:p1", &["d2"]), &[]);
        assert!(over(&mut w).is_some() && w.panel.read_with(w.cx, |p, cx| p.keeps_keys(cx)));
        // Off to Settings within that moment, and nothing draws the card's place again.
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Settings, cx));
        w.draw();
        assert!(!w.panel.read_with(w.cx, |p, cx| p.keeps_keys(cx)), "{full}: another view");
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::All, cx));
        w.draw();
        wait(SAYS.as_millis() as u64 + 60);
        assert!(!w.panel.read_with(w.cx, |p, cx| p.keeps_keys(cx)), "{full}: its moment is over, drawn or not");
    }
}

/// A card picked from the rest says what became of it as any other does, and so does the one after it.
#[gpui::test]
fn a_picked_card_says_what_became_of_it_too(cx: &mut TestAppContext) {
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
            w.here();
            w.has(answered_by(id, "phone:p1", &rest), &[]);
            assert_eq!(over(&mut w).as_deref(), Some("Answered on your phone: The blue one"), "{look:?} {full} {id}");
            wait(SAYS.as_millis() as u64 + 60);
            w.draw();
            assert!(over(&mut w).is_none(), "{look:?} {full} {id}");
        }
    }
}

/// Undo, a card picked from the rest and another view don't wait for it.
#[gpui::test]
fn what_the_user_does_next_doesnt_wait_for_it(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "undo", Choice::Night, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
        real(&mut w);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(drawn(&mut w, "d2"));
        // The next one is answered on the phone while the user goes for Undo.
        w.has(answered_by("d2", "phone:p1", &["d1", "d3"]), &[]);
        assert!(over(&mut w).is_some(), "{full}");
        let undo = w.at("take-back-d1").expect("Undo").center();
        w.click(undo, 1, 0);
        w.draw();
        assert_eq!((over(&mut w), drawn(&mut w, "d1")), (None, true), "{full}: Undo brings it back at once");
        w.has(answered_by("d1", "phone:p1", &["d3", "d4"]), &[]);
        assert!(over(&mut w).is_some(), "{full}: {:?}", told(&mut w));
        let row = w.at("queue-d4").expect("its row").center();
        w.click(row, 1, 0);
        w.draw();
        assert!(over(&mut w).is_none() && drawn(&mut w, "d4"), "{full}: picked");
    }
}

/// Enter sends typed words by the same rule as the Send button: when what the
/// card says isn't so any more it shows what is, and the words stay.
/// (A card of its own: what is typed is kept for all tests of a run.)
#[gpui::test]
fn typed_words_go_by_the_same_rule_with_enter(cx: &mut TestAppContext) {
    let says = |s: &str, dialog: bool| {
        let mut d = if dialog { asked("typed1", "choice") } else { question("typed1") };
        (d["summary"], d["detail"]) = (json!(s), json!(s));
        let mut set = set("typed1", "claude-ask", 1, false);
        set["detail"] = json!(s);
        json!({ "running": true, "decisions": [d], "questions": if dialog { json!([set]) } else { json!([]) } })
    };
    for (look, full) in EVERY {
        for dialog in [false, true] {
            let what = format!("{look:?} {full} dialog {dialog}");
            let mut w = Win::open(cx, "typed", look, full, vec![question("typed1")], vec![]);
            w.has(says("Both are ready.", dialog), &[]);
            w.here();
            let (panel, id) = (w.panel.clone(), if dialog { "q-typed1" } else { "typed1" });
            w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(id, 0, "", window, cx)));
            w.draw();
            // (The test's Enter also types its line break; the key itself doesn't.)
            let words = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.asks.other_of_card(id).map(|f| f.read(cx).value().trim().to_string()));
            let field = w.panel.read_with(w.cx, |p, _| p.asks.other_of_card(id)).expect("the field");
            w.cx.update(|window, cx| field.update(cx, |t, cx| t.set_value("Yes, take that one", window, cx)));
            w.draw();
            w.has(says("The red one was withdrawn this morning.", dialog), &[]);
            assert_eq!(news(&mut w), News::Changed, "{what}");
            w.cx.simulate_keystrokes("enter");
            w.draw();
            assert!(!w.answered("typed1"), "{what}: they answer what it said before");
            assert_eq!((told(&mut w), news(&mut w), words(&mut w).as_deref()), (Some(No::Changed), News::None, Some("Yes, take that one")), "{what}");
            assert!(w.at("not-sent").is_some(), "{what}: it isn't said");
            // A quick second one is no answer to what it says now; read, the same Enter sends them.
            w.cx.simulate_keystrokes("enter");
            w.draw();
            assert!(!w.answered("typed1"), "{what}: nobody has read it yet");
            wait(super::clicks::KEYS);
            w.cx.simulate_keystrokes("enter");
            w.draw();
            assert!(w.answered("typed1"), "{what}: {:?}", told(&mut w));
        }
    }
}

/// Another commit, or another description than the one it showed: that isn't what the user read. One that comes only now is more to read.
#[gpui::test]
fn a_push_to_an_open_merge_card_isnt_merged_unseen(cx: &mut TestAppContext) {
    let had = |sha: &str, does: &str| {
        let mut p = pr(57, "dev", "passing");
        p["head_sha"] = json!(sha);
        if !does.is_empty() {
            (p["body"], p["described"]) = (json!(does), json!({ "summary": does, "of": 0 }));
        }
        p
    };
    let first = "Adds a second logo.";
    for (look, full) in EVERY {
        for (was, now, is) in [
            (had("a", first), had("b", "Deletes the old orders."), News::Changed),
            (had("a", first), had("b", first), News::Changed),
            (had("a", first), had("a", "Adds a third logo too."), News::Changed),
            (had("a", ""), had("a", first), News::More),
        ] {
            let mut w = Win::open(cx, "pushed", look, full, vec![merge(&[57])], vec![was]);
            w.here();
            wait(READ);
            w.now_has(vec![merge(&[57])], vec![now.clone()]);
            w.draw();
            assert_eq!(news(&mut w), is, "{look:?} {full} {now}");
            if is == News::More {
                continue;
            }
            let spot = w.button();
            w.click(spot, 1, 0);
            assert!(!w.merges() && told(&mut w) == Some(No::Changed) && news(&mut w) == News::None, "{look:?} {full} {now}");
            // Read, it merges (as before, it asks first).
            for _ in 0..2 {
                wait(READ);
                if !w.merges() {
                    let spot = w.button();
                    w.click(spot, 1, 0);
                }
            }
            assert!(w.merges(), "{look:?} {full}: its button is dead");
        }
    }
}

/// Answered here, asked again later under the same id, and then answered on the phone: that one is named.
#[gpui::test]
fn a_receipt_names_the_answer_that_ended_the_card(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "again", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        let tower = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        tower.update(w.cx, |t, cx| {
            let n = t.deck.last_left(crate::history::now_ms()).map(|l| l.n).unwrap();
            assert!(t.deck.goes("d1", n).is_some());
            t.acts.sent_over("d1");
            cx.notify();
        });
        w.now_has(vec![question("d2")], vec![]);
        w.now_has(vec![question("d1")], vec![]);
        w.here();
        w.draw();
        assert!(drawn(&mut w, "d1"), "{full}");
        real(&mut w);
        w.has(json!({ "running": true, "decisions": [], "questions": [], "decisions_over": [{ "id": "d1", "state": "answered", "by": "phone:p1", "answer": "The red one", "closed_ms": crate::history::now_ms() }] }), &[]);
        assert_eq!(over(&mut w).as_deref(), Some("Answered on your phone: The red one"), "{full}");
    }
}

/// A merge that fails once another card is open: the line over the queue says so, and leads to why.
#[gpui::test]
fn what_didnt_go_through_is_said_behind_another_card(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut m = merge(&[57]);
        m["first_ms"] = json!(crate::history::now_ms() - 900_000);
        let mut w = Win::open(cx, "failed", Choice::Night, full, vec![m, question("d1"), question("d2")], vec![pr(57, "dev", "passing")]);
        w.here();
        let row = w.at("queue-m1").map(|b| b.center());
        if let Some(row) = row {
            w.click(row, 1, 0);
        }
        wait(READ);
        let spot = w.button();
        w.click(spot, 1, 0);
        assert!(w.merges() && w.at("more-urgent").is_none(), "{full}");
        let tower = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        tower.update(w.cx, |t, cx| {
            let n = t.deck.last_left(crate::history::now_ms()).map(|l| l.n).unwrap();
            assert!(t.deck.goes("m1", n).is_some());
            t.acts.sent_over("m1");
            t.deck.failed("m1", "Not merged: a check fails".into());
            cx.notify();
        });
        w.draw();
        assert!(w.at("trouble-m1").is_none(), "{full}: the card in view stays");
        let line = w.at("more-urgent").expect("the line").center();
        w.click(line, 1, 0);
        w.draw();
        assert!(w.at("trouble-m1").is_some(), "{full}: its card says why");
    }
}

/// A reason that says the opposite by now isn't more to read: it is what they went by.
#[gpui::test]
fn a_reason_that_turned_round_is_a_change(cx: &mut TestAppContext) {
    let (was, now) = (worded("d1", "Both are ready.", "nothing uses the old one"), worded("d1", "Both are ready.", "two shops still use the old one"));
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "why", look, full, vec![was.clone()], vec![]);
        w.here();
        wait(READ);
        w.now_has(vec![now.clone()], vec![]);
        w.draw();
        assert_eq!(news(&mut w), News::Changed, "{look:?} {full}");
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(!w.answered("d1"), "{look:?} {full}");
    }
}

/// The state of two spaces: `shop` has `cards`, `docs` none.
fn two_spaces(cards: &[Value]) -> Value {
    let space = |name: &str, needs: usize| json!({ "name": name, "goal": "Customers can pay", "done_when": "A card pays", "state": "open", "review": true, "needs": needs, "sessions": [], "requests": [] });
    json!({ "running": true, "decisions": cards, "questions": [], "missions": { "spaces": [space("shop", cards.len()), space("docs", 0)], "quiet": [], "closed_today": [] } })
}

/// "Resolve …?" stands above a space's open card, and what it would end comes a moment later: it is read whole.
#[gpui::test]
fn what_stands_above_the_card_stays_in_reach(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        for high in [700.0, 1400.0] {
            let mut w = Win::open(cx, "resolve", look, true, vec![question("d1")], vec![]);
            w.cx.simulate_resize(gpui::size(gpui::px(900.0), gpui::px(high)));
            w.has(two_spaces(&[question("d1")]), &[]);
            let panel = w.panel.clone();
            panel.update(w.cx, |p, cx| p.nav_to(Scope::Space("shop".into()), cx));
            w.draw();
            w.here();
            panel.update(w.cx, |p, cx| p.asks_to_resolve("shop", None, cx));
            w.draw();
            w.draw();
            let top = |w: &mut Win| f32::from(w.at("resolve-asks").expect("the question").origin.y);
            let was = top(&mut w);
            wait(READ);
            let ends: Vec<Value> = (1..=6).map(|i| json!({ "address": format!("t{i}"), "name": format!("api {i}"), "agent": true, "status": "working" })).collect();
            panel.update(w.cx, |p, cx| p.asks_to_resolve("shop", Some(json!({ "ends": ends, "herdr_space": "closed" })), cx));
            w.draw();
            w.draw();
            // The wheel goes back up to its first line.
            for _ in 0..5 {
                let position = gpui::point(gpui::px(500.0), gpui::px(300.0));
                w.cx.simulate_event(gpui::ScrollEvent { position, delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(200.0))), ..Default::default() });
                w.draw();
            }
            assert!(top(&mut w) >= was - 1.0, "{look:?} {high}: {was} {}", top(&mut w));
        }
    }
}

/// A click in another view, where an answer stood in the one before, was meant for what is there.
#[gpui::test]
fn another_view_begins_anew(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        let mut w = Win::open(cx, "view", look, true, vec![question("d1")], vec![]);
        w.has(two_spaces(&[question("d1")]), &[]);
        w.here();
        wait(READ);
        let spot = w.answer("d1");
        let panel = w.panel.clone();
        panel.update(w.cx, |p, cx| p.nav_to(Scope::Space("docs".into()), cx));
        w.draw();
        w.click(spot, 1, 0);
        assert_eq!(told(&mut w), None, "{look:?}");
    }
}

/// A Resolve that didn't go is said once, in its box; with the box put away meanwhile, in the space.
#[gpui::test]
fn a_refused_resolve_is_said_once(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        for away in [false, true] {
            let mut w = Win::open(cx, "refused", look, true, vec![question("d1")], vec![]);
            w.has(two_spaces(&[question("d1")]), &[]);
            let panel = w.panel.clone();
            panel.update(w.cx, |p, cx| p.nav_to(Scope::Space("shop".into()), cx));
            w.draw();
            panel.update(w.cx, |p, cx| p.asks_to_resolve("shop", Some(json!({ "ends": [], "herdr_space": "closed" })), cx));
            w.draw();
            // (There is no tower in a test: every command is refused.)
            panel.update(w.cx, |p, cx| {
                p.resolve_go_from_start("shop", cx);
                if away {
                    p.full.as_mut().unwrap().resolve = None;
                }
            });
            w.cx.run_until_parked();
            w.draw();
            let said: Vec<String> = w.panel.read_with(w.cx, |p, _| p.full.as_ref().unwrap().notes.keys().cloned().collect());
            assert_eq!(said, [if away { "space:shop" } else { "resolve:shop" }], "{look:?}");
            assert_eq!(w.at("resolve-said").is_some(), !away, "{look:?}");
        }
    }
}

/// Whose card it is stands there whole, however long the name. What comes and
/// goes beside it (how long it waits, that there is news) moves no answer.
#[gpui::test]
fn the_spaces_name_is_whole_and_moves_no_answer(cx: &mut TestAppContext) {
    let long = "checkout-redesign \u{203A} bug-currency-for-guests-abroad";
    for full in [false, true] {
        for risky in ["", "it touches infrastructure", "it changes what a claude session may do"] {
            // (Every length: also the ones that only just fit, or only just don't.)
            for n in (4..=long.chars().count()).step_by(3) {
                let name: String = long.chars().take(n).collect();
                let what = format!("{full} {risky} “{name}”");
                let card = |detail: &str, waited_min: u64, times: u64| {
                    let mut d = question("d1");
                    (d["space"], d["full"], d["count"]) = (json!(name), json!(detail), json!(times));
                    (d["first_ms"], d["last_ms"]) = (json!(crate::history::now_ms() - waited_min * 60_000), json!(crate::history::now_ms()));
                    d["why"] = json!(risky);
                    d
                };
                let mut w = Win::open(cx, "whose", Choice::Night, full, vec![card("", 9, 1)], vec![]);
                w.here();
                let was = w.answer("d1");
                let (name_at, hold) = (w.at("whose-d1").expect("the name"), w.at("hold-d1").expect("Hold"));
                assert!(name_at.right() <= hold.left(), "{what}: {name_at:?} runs into {hold:?}");
                let stake = w.at("stake-d1");
                assert_eq!(stake.is_some(), !risky.is_empty(), "{what}");
                assert!(stake.is_none_or(|s| s.right() <= hold.left()), "{what}: {stake:?} runs into {hold:?}");
                w.now_has(vec![card("", 61, 3)], vec![]);
                w.draw();
                assert_eq!(w.answer("d1"), was, "{what}: it waits longer");
                w.now_has(vec![card(LONG, 61, 3)], vec![]);
                w.draw();
                assert_eq!((news(&mut w), w.answer("d1")), (News::More, was), "{what}: news");
                let word = w.at("card-news").expect("the word that there is news");
                assert!(word.right() <= hold.left(), "{what}: {word:?} runs into {hold:?}");
            }
        }
    }
}

/// A name that comes late, goes or is another one while the card is open waits behind the word, as other texts do.
#[gpui::test]
fn another_name_moves_no_answer(cx: &mut TestAppContext) {
    let long = "checkout-redesign \u{203A} bug-currency-for-guests-abroad";
    let named = |name: &str| {
        let mut d = question("d1");
        d["space"] = json!(name);
        d
    };
    for (look, full) in EVERY {
        for (first, then) in [("", long), ("shop", long), (long, "shop"), (long, "")] {
            let what = format!("{look:?} {full} \u{201C}{first}\u{201D}, then \u{201C}{then}\u{201D}");
            let mut w = Win::open(cx, "named", look, full, vec![named(first)], vec![]);
            w.here();
            wait(READ);
            let was = w.answer("d1");
            w.now_has(vec![named(then)], vec![]);
            w.draw();
            assert_eq!((w.answer("d1"), news(&mut w)), (was, News::More), "{what}");
            w.click(was, 1, 0);
            assert!(w.answered("d1"), "{what}: {:?}", told(&mut w));
        }
    }
}
