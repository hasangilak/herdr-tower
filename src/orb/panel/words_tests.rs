//! The text of an open card on a drawn panel: whole, over answers that stay,
//! and read to its end before an answer that can't be taken back.

use gpui::{ScrollDelta, TestAppContext, size};
use serde_json::{Value, json};

use super::super::clicks::{EVERY, READ, Win, merge, pr, question, set, wait};
use super::super::held::News;
use super::super::prchip::Step;
use super::super::questions::NOT_ALL;
use super::super::{H, W};
use super::*;
use crate::orb::look::Choice;

const NEW: [(Choice, bool); 2] = [(Choice::Night, false), (Choice::Night, true)];

/// `question(id)` with a question of `n` sentences.
fn long(id: &str, n: usize, why: &str) -> Value {
    let mut d = question(id);
    d["title"] = json!(format!("Remove the old orders of the shop? {}", "They are in the archive, and nobody asked for them since the sale. ".repeat(n)));
    (d["summary"], d["why"]) = (json!("The page of old orders goes with them."), json!(why));
    d
}

const GONE: &str = "it deletes data for good";

/// A window with `cards`, the first of them only just come up; the full one a
/// small one. (A test's window is larger until it has its size: a long text is
/// all there for a moment.)
fn open<'a>(cx: &'a mut TestAppContext, name: &str, look: Choice, full: bool, cards: Vec<Value>, prs: Vec<Value>) -> Win<'a> {
    let mut w = Win::open(cx, name, look, full, vec![question("d0")], vec![]);
    if full {
        w.cx.simulate_resize(size(px(960.0), px(620.0)));
        w.draw();
    }
    // (Somebody is there: of what comes while nobody is, the first press only shows it.)
    w.here();
    w.now_has(cards, prs);
    w.draw();
    w
}

fn told(w: &mut Win) -> Option<No> {
    w.panel.read_with(w.cx, |p, _| p.still.told())
}

/// How far the text is scrolled, and how far it goes.
fn at(w: &mut Win) -> (f32, f32) {
    w.panel.read_with(w.cx, |p, _| (-f32::from(p.words.scroll.offset().y), f32::from(p.words.scroll.max_offset().y)))
}

fn read(w: &mut Win) -> bool {
    w.panel.read_with(w.cx, |p, _| p.words.seen.borrow().all.is_some())
}

fn wheel(w: &mut Win, by: f32) {
    let position = w.at("words").expect("the text").center();
    w.cx.simulate_event(ScrollEvent { position, delta: ScrollDelta::Pixels(point(px(0.0), px(by))), ..Default::default() });
    w.draw();
}

/// The answers of a long question are in view with it, and stay where they are while it is read.
#[gpui::test]
fn a_long_question_goes_by_over_its_answers(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut w = open(cx, "longq", look, full, vec![long("d1", 14, "design")], vec![]);
        w.here();
        let (was, high) = (w.answer("d1"), w.panel.read_with(w.cx, |p, _| p.kept.view()));
        assert!(at(&mut w).1 > 20.0, "{full}: it is all there");
        assert!(f32::from(w.at("answer-d1-1").expect("the second answer").bottom()) < f32::from(w.at("words").unwrap().top()) + high, "{full}: the answers are out of view");
        for _ in 0..12 {
            w.key("pagedown");
            assert_eq!(w.answer("d1"), was, "{full}: the answer moved");
        }
        let (there, end) = at(&mut w);
        assert!((there - end).abs() < 0.6 && read(&mut w), "{full}: {there} of {end}");
        // It can be taken back: nobody has to read it.
        w.key("pageup");
        wait(READ);
        w.click(was, 1, 0);
        assert!(w.answered("d1"), "{full}: {:?}", told(&mut w));
    }
}

/// An unread question that can be taken back takes its answer all the same.
#[gpui::test]
fn only_what_is_for_good_is_read_first(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for (n, why) in [(14, "design"), (0, GONE)] {
            let mut w = open(cx, "ungated", look, full, vec![long("d1", n, why)], vec![]);
            wait(READ);
            w.draw();
            if look == Choice::Before {
                w.key_1();
            } else {
                let spot = w.answer("d1");
                w.click(spot, 1, 0);
            }
            assert!(w.answered("d1"), "{look:?} {full} {why}: {:?}", told(&mut w));
        }
    }
}

/// One that can't: each press shows the next part, and counts once all of it was there for a moment.
#[gpui::test]
fn what_is_for_good_is_read_to_its_end_first(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for key in [false, true] {
            let mut w = open(cx, "gated", look, full, vec![long("d1", 24, GONE)], vec![]);
            let (spot, mut presses) = (w.answer("d1"), 0);
            let press = |w: &mut Win| {
                wait(READ);
                w.draw();
                if key { w.key_1() } else { w.click(spot, 1, 0) }
            };
            while !read(&mut w) {
                let before = at(&mut w).0;
                press(&mut w);
                assert!(!w.answered("d1"), "{full} {key}: answered unread");
                assert_eq!(told(&mut w), Some(No::Unread), "{full} {key}");
                assert!(at(&mut w).0 > before && w.answer("d1") == spot, "{full} {key}: nothing more shows");
                presses += 1;
                assert!(presses < 20, "{full} {key}: there is no end to it");
            }
            // The end has only just come up.
            if key { w.key_1() } else { w.click(spot, 1, 0) }
            assert!(!w.answered("d1"), "{full} {key}: answered at once");
            press(&mut w);
            assert!(w.answered("d1"), "{full} {key}: {:?}", told(&mut w));
        }
    }
}

/// In "As before" the question stays cut, and its card answers as it did.
#[gpui::test]
fn as_before_nothing_is_asked_for(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = open(cx, "gatedbefore", Choice::Before, full, vec![long("d1", 24, GONE)], vec![]);
        wait(READ);
        w.draw();
        w.key_1();
        assert!(w.answered("d1"), "{full}: {:?}", told(&mut w));
    }
}

/// The x sends nothing: it needs no reading.
#[gpui::test]
fn an_unread_card_can_be_put_away(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut w = open(cx, "unreadx", look, full, vec![long("d1", 24, GONE), question("d2")], vec![]);
        wait(READ);
        w.draw();
        let x = w.at("dismiss-d1").expect("the x").center();
        w.click(x, 1, 0);
        assert!(w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).acts.dismissed.contains("d1")), "{full}: {:?}", told(&mut w));
    }
}

/// A card with a long text is as high as the window: what one opens on it comes into view, with its
/// buttons, also when it grows. Closed again, the card is back where it stood.
#[gpui::test]
fn a_field_opened_on_a_long_card_is_in_view(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for (hold, resized) in [(false, false), (true, false), (false, true), (true, true)] {
            // (A card of its own: what is typed is kept for all tests of a run.)
            let (id, what) = (format!("field{full}{hold}{resized}"), format!("{full} {hold} {resized}"));
            let mut w = open(cx, "fieldinview", look, full, vec![long(&id, 24, "design")], vec![]);
            wait(READ);
            w.draw();
            let (was, name, panel) = (w.answer(&id), w.at("words").expect("the text").top(), w.panel.clone());
            let below = |w: &mut Win| {
                let button = w.at(&format!("{}-{id}", if hold { "hold-go" } else { "send" })).expect("its button");
                f32::from(w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list").bottom() - button.bottom())
            };
            if hold {
                let open = w.at(&format!("hold-{id}")).expect("Hold").center();
                w.click(open, 1, 0);
            } else {
                w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(&id, 0, "", window, cx)));
            }
            w.draw();
            w.draw();
            assert!(below(&mut w) >= 0.0 && w.answer(&id).y < was.y, "{what}: {}", below(&mut w));
            // It is the text that gives the room: whose card it is and its first line are still there.
            assert_eq!(w.at("words").expect("the text").top(), name, "{what}");
            let field = w.panel.read_with(w.cx, |p, _| if hold { p.hold_field(&id) } else { p.asks.other_of_card(&id) }).expect("the field");
            w.cx.update(|window, cx| field.update(cx, |t, cx| t.set_value("one\ntwo\nthree\nfour", window, cx)));
            for _ in 0..3 {
                w.draw();
            }
            assert!(below(&mut w) >= 0.0, "{what}, four lines: {}", below(&mut w));
            // In a lower window it comes into view again.
            let had = w.cx.update(|window, _| window.viewport_size());
            for size in [size(had.width, had.height - px(40.0)), had].into_iter().filter(|_| resized) {
                w.cx.simulate_resize(size);
                for _ in 0..5 {
                    w.draw();
                }
                assert!(below(&mut w) >= 0.0, "{what}, {size:?}: {}", below(&mut w));
            }
            let cancel = w.at(&format!("{}-{id}", if hold { "hold-cancel" } else { "words-cancel" })).expect("Cancel").center();
            w.click(cancel, 1, 0);
            w.draw();
            w.draw();
            assert_eq!(w.answer(&id), was, "{what}: closed again");
        }
    }
}

/// With both fields open the list still goes where the wheel takes it.
#[gpui::test]
fn two_open_fields_leave_the_list_to_the_wheel(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let id = format!("both{full}");
        let mut w = open(cx, "bothfields", look, full, vec![long(&id, 24, "design")], vec![]);
        let panel = w.panel.clone();
        w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(&id, 0, "", window, cx)));
        w.draw();
        let hold = w.at(&format!("hold-{id}")).expect("Hold").center();
        w.click(hold, 1, 0);
        for _ in 0..4 {
            w.draw();
        }
        let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
        assert!(w.at(&format!("hold-go-{id}")).expect("its button").bottom() <= list.bottom(), "{full}: out of view");
        for by in [4000.0, -4000.0, 30.0] {
            let was = w.answer(&id);
            w.cx.simulate_event(ScrollEvent { position: point(list.left() + px(4.0), list.top() + px(4.0)), delta: ScrollDelta::Pixels(point(px(0.0), px(by))), ..Default::default() });
            w.draw();
            let went = w.answer(&id);
            for _ in 0..3 {
                w.draw();
            }
            assert_eq!(w.answer(&id), went, "{full} {by}: it is pulled back");
            assert!(by > 100.0 || went.y != was.y, "{full} {by}: it stands still");
        }
    }
}

/// With more answers than the window has room for, the text is out of view at the last of them: a press
/// there brings it back, so each one gets a page further.
#[gpui::test]
fn the_text_comes_back_for_a_press_on_the_last_answer(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, GONE);
        let one = d["options"][0].clone();
        d["options"] = (0..7).map(|i| { let mut o = one.clone(); (o["label"], o["why"]) = (json!(format!("Way {i}")), json!("It is what the last three were, and nobody had to change a thing for it. ".repeat(3))); o }).collect();
        let mut w = open(cx, "lastanswer", look, full, vec![d], vec![]);
        for n in 0.. {
            assert!(n < 20, "{full}: there is no end to it");
            let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
            // (Beside the text, which would take the wheel.)
            w.cx.simulate_event(ScrollEvent { position: point(list.left() + px(4.0), list.top() + px(4.0)), delta: ScrollDelta::Pixels(point(px(0.0), px(-4000.0))), ..Default::default() });
            w.draw();
            wait(READ);
            w.draw();
            let last = w.at("answer-d1-6").expect("the last answer").center();
            assert!(last.y < list.bottom(), "{full}: out of view");
            w.click(last, 1, 0);
            if w.answered("d1") {
                assert!(n > 0, "{full}: answered unread");
                break;
            }
            assert_eq!(told(&mut w), Some(No::Unread), "{full} {n}");
            w.draw();
            assert!(w.at("words").expect("the text").top() >= list.top(), "{full} {n}: the text is out of view");
        }
    }
}

/// What gives no answer yet needs no reading by its number either, as by a click: a tick, and the way to its session.
#[gpui::test]
fn a_number_that_answers_nothing_needs_no_reading(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for (what, ticks, there, goes) in [("an answer", false, false, false), ("a tick", true, false, true), ("the way to its session", false, true, true)] {
            let mut d = long("d1", 24, GONE);
            // (An older tower says of the dialog alone that it is only for its session.)
            (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
            let mut s = set("d1", "claude-ask", 1, ticks);
            if ticks {
                s["recommendations"] = json!(null);
            }
            if there {
                (s["cut"], s["recommendations"]) = (json!(true), json!(null));
                s["title"] = json!("Which of them? They are in the archive, and nobody asked for them since the sale. ".repeat(24));
            }
            // (The card comes with its dialog.)
            let mut w = open(cx, "numbers", look, full, vec![question("d0")], vec![]);
            w.asks(d, s);
            for _ in 0..3 {
                wait(READ);
                w.draw();
            }
            assert!(!read(&mut w), "{full} {what}: it is all there");
            let counts = w.panel.update(w.cx, |p, cx| p.key_counts(0, cx));
            assert_eq!(counts, Some(goes), "{full} {what}: {:?}", told(&mut w));
            assert_eq!(told(&mut w), if goes { None } else { Some(No::Unread) }, "{full} {what}");
        }
    }
}

/// Hold answers nothing: with a reason, by its button or with Enter, it needs no reading either.
#[gpui::test]
fn an_unread_card_can_be_put_on_hold(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for enter in [false, true] {
            // (A card of its own each time: what is on hold is kept for a run.)
            let id = format!("held{full}{enter}");
            let mut w = open(cx, "unreadhold", look, full, vec![long(&id, 24, GONE), question("d2")], vec![]);
            wait(READ);
            w.draw();
            let hold = w.at(&format!("hold-{id}")).expect("Hold").center();
            w.click(hold, 1, 0);
            let field = w.panel.read_with(w.cx, |p, _| p.hold_field(&id)).expect("its field");
            w.cx.update(|window, cx| field.update(cx, |t, cx| t.set_value("the new archive", window, cx)));
            wait(READ);
            w.draw();
            assert!(!read(&mut w), "{full} {enter}");
            if enter {
                w.cx.simulate_keystrokes("enter");
            } else {
                let go = w.at(&format!("hold-go-{id}")).expect("its button").center();
                w.click(go, 1, 0);
            }
            // (It went out: its field closes. No tower is there to take it.)
            assert!(w.panel.read_with(w.cx, |p, _| p.hold_field(&id)).is_none(), "{full} {enter}: {:?}", told(&mut w));
            assert!(!w.answered(&id), "{full} {enter}");
        }
    }
}

/// Other words are read anew; a text with room for all of it was read when it came up.
#[gpui::test]
fn other_words_are_read_anew(cx: &mut TestAppContext) {
    let mut w = open(cx, "anew", Choice::Night, false, vec![long("d1", 24, GONE)], vec![]);
    for _ in 0..12 {
        w.key("pagedown");
    }
    assert!(read(&mut w));
    w.now_has(vec![long("d2", 25, GONE)], vec![]);
    w.draw();
    assert!(!read(&mut w) && at(&mut w).0 == 0.0);
    w.now_has(vec![long("d3", 0, GONE)], vec![]);
    w.draw();
    assert!(read(&mut w));
}

/// Another window size and a reply under the list are no news of the card.
#[gpui::test]
fn another_size_is_no_news(cx: &mut TestAppContext) {
    for n in [0, 3, 14] {
        let mut w = open(cx, "sizes", Choice::Night, false, vec![long("d1", n, GONE)], vec![]);
        w.here();
        for high in [H - 120.0, H + 200.0, H] {
            w.cx.simulate_resize(size(px(W), px(high)));
            for _ in 0..4 {
                w.draw();
            }
            assert_eq!(w.panel.read_with(w.cx, |p, _| p.news()), News::None, "{n} at {high}");
            assert!(w.at("card-news").is_none(), "{n} at {high}");
        }
    }
}

/// The wheel in the text moves the text alone, to the end of its turn; the next one moves the list.
#[gpui::test]
fn the_wheel_moves_one_thing(cx: &mut TestAppContext) {
    let rest: Vec<Value> = std::iter::once(long("d1", 24, "design")).chain((2..12).map(|n| question(&format!("d{n}")))).collect();
    let mut w = open(cx, "wheel", Choice::Night, false, rest, vec![]);
    let was = w.answer("d1");
    wheel(&mut w, -60.0);
    assert!((at(&mut w).0 - 60.0).abs() < 0.6 && w.answer("d1") == was);
    let end = at(&mut w).1;
    wheel(&mut w, -end - 500.0);
    wheel(&mut w, -80.0);
    assert!((at(&mut w).0 - end).abs() < 0.6 && w.answer("d1") == was, "the list went on with it");
    wait(GESTURE.as_millis() as u64 + 60);
    wheel(&mut w, -80.0);
    assert!(w.answer("d1").y < was.y, "the list stands still");
}

/// Words of one's own are an answer too: with Enter and by their button they wait for the end of the question, and stay in their field.
#[gpui::test]
fn typed_words_wait_for_the_end_too(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for enter in [true, false] {
            // (A card of its own: what is typed is kept for all tests of a run.)
            let (id, what) = (format!("typed{full}{enter}"), format!("{full} {enter}"));
            let mut w = open(cx, "unreadtyped", look, full, vec![long(&id, 24, GONE)], vec![]);
            let panel = w.panel.clone();
            w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(&id, 0, "", window, cx)));
            w.draw();
            let words = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.asks.other_of_card(&id).map(|f| f.read(cx).value().trim().to_string()));
            let field = w.panel.read_with(w.cx, |p, _| p.asks.other_of_card(&id)).expect("the field");
            w.cx.update(|window, cx| field.update(cx, |t, cx| t.set_value("Keep those of this year", window, cx)));
            for n in 0..20 {
                wait(READ);
                w.draw();
                let done = read(&mut w);
                if enter {
                    w.cx.simulate_keystrokes("enter");
                    w.draw();
                } else {
                    let send = w.at(&format!("send-{id}")).expect("Send").center();
                    w.click(send, 1, 0);
                }
                assert_eq!(w.answered(&id), done, "{what}: {n}, {:?}", told(&mut w));
                if done {
                    assert!(n > 0, "{what}: it was all there");
                    break;
                }
                assert_eq!((told(&mut w), words(&mut w).as_deref()), (Some(No::Unread), Some("Keep those of this year")), "{what}: {n}");
            }
            assert!(w.answered(&id), "{what}");
        }
    }
}

/// A merge into main can't be taken back, one into dev can.
#[test]
fn a_merge_into_main_is_for_good() {
    let of = |base: &str| {
        let mut m = merge(&[57]);
        m["prs"][0]["base"] = json!(base);
        serde_json::from_value::<Decision>(m).unwrap()
    };
    assert_eq!((for_good(&of("main")), for_good(&of("dev"))), (true, false));
}

/// "Details" on a merge card adds to its text: what was read to its end stays read, what wasn't is still to be read.
#[gpui::test]
fn details_dont_start_the_reading_again(cx: &mut TestAppContext) {
    let body = "The page for saved cards, with one list for all of them. It stays off until the switch is turned on, and the old page is as it was, with all its links and its own address.";
    let title = "One page for all saved cards, with a list that shows the newest first, a switch that keeps it off for now, and the old page left where it was until everybody has moved over to it";
    let ns = [57, 58, 59, 60];
    let list: Vec<Value> = ns.iter().map(|n| { let mut p = pr(*n, "main", "passing"); (p["title"], p["body"]) = (json!(title), json!(body)); p }).collect();
    for (look, full) in NEW {
        for reads in [true, false] {
            let mut m = merge(&ns);
            for p in m["prs"].as_array_mut().unwrap() {
                p["base"] = json!("main");
            }
            let mut w = open(cx, "details", look, full, vec![m], list.clone());
            for _ in 0..12 {
                if !reads || read(&mut w) {
                    break;
                }
                wheel(&mut w, -80.0);
            }
            wait(READ);
            w.draw();
            let had = read(&mut w);
            assert_eq!(had, reads, "{full}: for a text longer than its box");
            let to = w.at("details-m1").expect("no Details").center();
            w.click(to, 1, 0);
            for _ in 0..4 {
                w.draw();
            }
            assert!(at(&mut w).1 > 1.0, "{full}: with its Details the text has room for all");
            assert_eq!(read(&mut w), had, "{full} {reads}");
            // (Its first press only asks once more.)
            for _ in 0..2 {
                wait(READ);
                w.draw();
                w.key_1();
            }
            assert_eq!(told(&mut w), if had { None } else { Some(No::Unread) }, "{full} {reads}");
            assert_eq!(w.merges(), had, "{full} {reads}");
        }
    }
}

/// Merge card `m1` for `ns`, all into `base`, each with a long title and a description.
fn long_merge(ns: &[u64], base: &str) -> (Value, Vec<Value>) {
    let mut m = merge(ns);
    for p in m["prs"].as_array_mut().unwrap() {
        p["base"] = json!(base);
    }
    let list = ns.iter().map(|n| {
        let mut p = pr(*n, base, "passing");
        p["title"] = json!(format!("Page {n} for all saved cards{}", ", with a list that shows the newest first and the old page left where it was".repeat(if ns.len() > 2 { 1 } else { 6 })));
        p["body"] = json!("The page for saved cards, with one list for all of them. It stays off until the switch is turned on, and the old page is as it was.");
        p
    });
    (m, list.collect())
}

/// Reads the open card's text to its end, and lets that stand for a moment.
fn read_all(w: &mut Win) {
    assert!(at(w).1 > 20.0, "it is all there");
    for _ in 0..40 {
        if read(w) {
            break;
        }
        wheel(w, -80.0);
    }
    assert!(read(w), "there is no end to it");
    settle(w);
}

fn settle(w: &mut Win) {
    for _ in 0..4 {
        w.draw();
    }
    wait(READ);
    w.draw();
}

fn text(w: &mut Win) -> String {
    w.panel.read_with(w.cx, |p, _| p.words.text.clone())
}

/// What is said to a press stands under the text and over the answers, and the last of these is in view.
fn said_in_view(w: &mut Win, last: &str, what: &str) {
    let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
    let (words, said) = (w.at("words").expect("the text"), w.at("said").unwrap_or_else(|| panic!("{what}: nothing is said")));
    let (first, last) = (w.at(&format!("{}0", &last[..last.len() - 1])).expect("the first answer"), w.at(last).expect("the last answer"));
    assert!(said.top() >= words.bottom() && said.bottom() <= first.top(), "{what}: {said:?} between {words:?} and {first:?}");
    assert!(last.bottom() <= list.bottom() + px(0.5), "{what}: {last:?} in {list:?}");
    assert!(first.right() <= said.right() + px(0.5), "{what}: {first:?} sticks out of the card, {said:?}");
}

/// The second question of a merge into production is right over its buttons, wherever the text is.
#[gpui::test]
fn what_a_merge_asks_once_more_is_in_view(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let (m, list) = long_merge(&[57, 58], "main");
        let mut w = open(cx, "oncemore", look, full, vec![m], list);
        read_all(&mut w);
        w.key_1();
        settle(&mut w);
        assert_eq!(w.step(57), Step::Confirm, "{full}");
        said_in_view(&mut w, "answer-m1-1", &format!("{full}"));
        assert!(read(&mut w), "{full}: it is no other text");
        w.key_1();
        assert!(w.merges(), "{full}: {:?}", told(&mut w));
        drop(w);
        // Also where the answer is longer than its card is wide. (Here by a window narrower than it ever gets.)
        if full {
            let (m, list) = long_merge(&[57, 58], "main");
            let mut w = open(cx, "oncemorenarrow", look, full, vec![m], list);
            w.cx.simulate_resize(gpui::size(px(760.0), px(620.0)));
            settle(&mut w);
            w.key_1();
            settle(&mut w);
            assert_eq!(w.step(57), Step::Confirm);
            said_in_view(&mut w, "answer-m1-1", "narrow");
        }
    }
}

/// So is why a press on a question did nothing.
#[gpui::test]
fn why_a_press_did_nothing_is_in_view(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, GONE);
        (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
        let mut w = open(cx, "nothingtyped", look, full, vec![question("d0")], vec![]);
        w.asks(d, set("d1", "claude-ask", 1, false));
        settle(&mut w);
        read_all(&mut w);
        w.panel.update(w.cx, |p, cx| {
            let set = p.open_sets(cx).remove(0);
            p.commit_words(&set, 0, cx);
        });
        settle(&mut w);
        said_in_view(&mut w, "answer-d1-1", &format!("{full}"));
        assert!(read(&mut w), "{full}: it is no other text");
    }
}

/// A warning that comes after the reading is read too, before the merge goes; the text stays where it was.
#[gpui::test]
fn a_new_warning_is_read_too(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let (m, mut list) = long_merge(&[57, 58], "main");
        let mut w = open(cx, "warned", look, full, vec![m.clone()], list.clone());
        read_all(&mut w);
        w.key_1();
        settle(&mut w);
        let was = at(&mut w).0;
        assert!(read(&mut w) && was > 20.0, "{full}: {was}");
        list[0]["validation"] = json!({ "checks": [{ "id": "c1", "what": "The page opens", "status": "planned" }] });
        w.now_has(vec![m], list);
        assert!(!read(&mut w), "{full}: it counts as read");
        assert!((at(&mut w).0 - was).abs() < 0.6, "{full}: the text jumped");
        for n in 0.. {
            assert!(n < 20, "{full}: there is no end to it");
            settle(&mut w);
            let done = read(&mut w);
            w.key_1();
            if w.merges() {
                assert!(done && n > 0, "{full}: merged unread");
                break;
            }
            assert!(matches!(told(&mut w), Some(No::Changed | No::Unread)), "{full} {n}: {:?}", told(&mut w));
        }
    }
}

/// The way back, and what only asks once more, never wait for the reading.
#[gpui::test]
fn the_way_back_never_waits(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let (m, list) = long_merge(&[57, 58], "main");
        let mut w = open(cx, "wayback", look, full, vec![m], list);
        settle(&mut w);
        assert!(!read(&mut w), "{full}: it is all there");
        w.key_1();
        assert_eq!((w.step(57), told(&mut w)), (Step::Confirm, None), "{full}");
        settle(&mut w);
        w.key_1();
        assert!(!w.merges() && told(&mut w) == Some(No::Unread), "{full}: {:?}", told(&mut w));
        settle(&mut w);
        assert!(!read(&mut w), "{full}: read by now");
        let cancel = w.at("answer-m1-1").expect("Cancel").center();
        w.click(cancel, 1, 0);
        assert_eq!(w.step(57), Step::Idle, "{full}: {:?}", told(&mut w));
        drop(w);
        // "Try again", under a long reason why it didn't go in.
        let mut d = long("d1", 24, GONE);
        (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
        let mut s = set("d1", "claude-ask", 1, false);
        (s["status"], s["error"]) = (json!("failed"), json!("The dialog was gone, and nobody knows since when. ".repeat(60)));
        let mut w = open(cx, "waybackagain", look, full, vec![question("d0")], vec![]);
        w.asks(d, s);
        settle(&mut w);
        assert!(!read(&mut w), "{full}: the reason is all there");
        let again = w.at("answer-d1-1").expect("Try again").center();
        w.click(again, 1, 0);
        assert!(text(&mut w).contains("Remove the old orders"), "{full}: {:?}", told(&mut w));
    }
}

/// Every PR that goes into production is on its card, also one of many; into dev the rest is under Details.
#[gpui::test]
fn a_merge_into_main_leaves_none_out(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for (base, all) in [("main", true), ("dev", false)] {
            let (m, list) = long_merge(&[57, 58, 59, 60, 61, 62], base);
            let mut w = open(cx, "allofthem", look, full, vec![m], list);
            assert_eq!(text(&mut w).contains("Page 62 for all saved cards"), all, "{full} {base}");
        }
    }
}

/// A command that deletes is there to its last line, also under a summary of it, and read before it runs. One that can be
/// taken back stays under Details.
#[gpui::test]
fn a_whole_command_is_read_first(cx: &mut TestAppContext) {
    let command = (1..60).map(|n| format!("rm -rf lists/{}", 1900 + n)).collect::<Vec<_>>().join("\n");
    for (look, full) in NEW {
        for summary in ["", "It clears the lists of the old shop."] {
            let card = |why: &str| {
                let mut d = question("d1");
                (d["kind"], d["title"], d["why"]) = (json!("permission"), json!("Clear the old lists?"), json!(why));
                (d["summary"], d["detail"]) = (json!(summary), json!(command));
                d
            };
            let what = format!("{full} {summary:?}");
            let mut w = open(cx, "command", look, full, vec![card(GONE)], vec![]);
            settle(&mut w);
            let says = text(&mut w);
            assert!(says.contains(summary) && says.matches("lists/1959").count() == 1 && !read(&mut w), "{what}: {says}");
            w.key_1();
            assert!(!w.answered("d1") && told(&mut w) == Some(No::Unread), "{what}: {:?}", told(&mut w));
            read_all(&mut w);
            w.key_1();
            assert!(w.answered("d1"), "{what}: {:?}", told(&mut w));
            drop(w);
            let mut w = open(cx, "command", look, full, vec![card("design")], vec![]);
            assert!(!text(&mut w).contains("lists/1959"), "{what}: one that can be taken back");
        }
    }
}

/// The question that "Try again" brings back wasn't on the card that said its answer didn't go in.
#[gpui::test]
fn try_again_is_read_first(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, GONE);
        (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
        let mut s = set("d1", "claude-ask", 1, false);
        (s["status"], s["error"]) = (json!("failed"), json!("The dialog was gone."));
        let mut w = open(cx, "tryagain", look, full, vec![question("d0")], vec![]);
        w.asks(d, s);
        settle(&mut w);
        assert!(read(&mut w) && !text(&mut w).contains("Remove the old orders"), "{full}");
        w.panel.update(w.cx, |p, cx| {
            let set = p.open_sets(cx).remove(0);
            p.ask_key(&set, super::super::questions::Key::Again, cx);
        });
        settle(&mut w);
        assert!(!read(&mut w) && at(&mut w).1 > 20.0, "{full}: it counts as read");
        let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
        assert!(w.at("answer-d1-1").expect("the second answer").bottom() <= list.bottom(), "{full}: out of view");
        w.key_1();
        assert!(w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).acts.sent.is_empty()), "{full}: sent unread");
        assert_eq!(told(&mut w), Some(No::Unread), "{full}");
    }
}

/// Its dialog read again has another id, and the open field goes with it: Enter waits for the end there too.
#[gpui::test]
fn enter_waits_when_a_dialog_was_read_again(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, GONE);
        // (An id of its own: what is typed is kept for all tests of a run.)
        let (was, now) = (format!("q-reread{full}"), format!("q-reread{full}-b"));
        (d["question_id"], d["options"]) = (json!(was), json!([]));
        let mut s = set("d1", "claude-ask", 1, false);
        s["id"] = json!(was);
        let mut w = open(cx, "rereadenter", look, full, vec![question("d0")], vec![]);
        w.asks(d.clone(), s.clone());
        let panel = w.panel.clone();
        w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(&was, 0, "", window, cx)));
        w.draw();
        let field = w.panel.read_with(w.cx, |p, _| p.asks.other_of_card(&was)).expect("the field");
        w.cx.update(|window, cx| field.update(cx, |t, cx| t.set_value("Keep those of this year", window, cx)));
        (d["question_id"], s["id"], s["replaces"]) = (json!(now), json!(now), json!(was));
        w.asks(d, s);
        settle(&mut w);
        assert!(w.panel.read_with(w.cx, |p, _| p.asks.other_of_card(&now).is_some()), "{full}: the field stayed behind");
        assert!(!read(&mut w), "{full}: it is all there");
        w.cx.simulate_keystrokes("enter");
        w.draw();
        let kept = w.panel.read_with(w.cx, |p, cx| (p.tower.read(cx).acts.sent.is_empty(), p.asks.seen(&now).1, field.read(cx).value().trim().to_string()));
        assert_eq!((told(&mut w), kept), (Some(No::Unread), (true, false, "Keep those of this year".to_string())), "{full}");
    }
}

/// Another question of the same dialog, read only now, isn't the one that shows.
#[gpui::test]
fn another_question_doesnt_start_the_reading_again(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 0, GONE);
        (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
        let mut s = set("d1", "claude-ask", 2, false);
        s["tabs"][0]["question"] = json!("They are in the archive, and nobody asked for them since the sale. ".repeat(24));
        let whole = s.clone();
        (s["tabs"][1]["question"], s["tabs"][1]["options"]) = (json!(""), json!([]));
        let mut w = open(cx, "othertab", look, full, vec![question("d0")], vec![]);
        w.asks(d.clone(), s);
        settle(&mut w);
        read_all(&mut w);
        let was = at(&mut w).0;
        w.asks(d, whole);
        settle(&mut w);
        assert!(read(&mut w) && (at(&mut w).0 - was).abs() < 0.6, "{full}: {} after {was}", at(&mut w).0);
    }
}

/// Answers that come after the card get their room from the text: the last of them is in view.
#[gpui::test]
fn answers_that_come_later_are_in_view(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, "design");
        (d["question_id"], d["options"]) = (json!("q-d1"), json!([]));
        let mut s = set("d1", "claude-ask", 1, false);
        let mut recs = s["recommendations"].take();
        let mut w = open(cx, "lateanswers", look, full, vec![question("d0")], vec![]);
        w.asks(d.clone(), s.clone());
        w.here();
        settle(&mut w);
        let was = w.at("words").expect("the text").size.height;
        for o in recs[0]["options"].as_array_mut().unwrap() {
            o["why"] = json!("It is what the last three were, and nobody had to change a thing for it.");
        }
        s["recommendations"] = recs;
        w.asks(d, s);
        settle(&mut w);
        let news = w.at("card-news").expect("nothing says that they came").center();
        w.click(news, 1, 0);
        settle(&mut w);
        let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
        assert!(w.at("words").expect("the text").size.height < was, "{full}: they need no more room");
        assert!(w.at("answer-d1-1").expect("the second answer").bottom() <= list.bottom(), "{full}: out of view");
    }
}

/// Page Down goes on through the answers when the text is at its end, and stays there; Page Up comes back the same way.
#[gpui::test]
fn page_down_goes_on_through_the_answers(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long("d1", 24, "design");
        let one = d["options"][0].clone();
        d["options"] = (0..7).map(|i| { let mut o = one.clone(); (o["label"], o["why"]) = (json!(format!("Way {i}")), json!("It is what the last three were, and nobody had to change a thing for it. ".repeat(3))); o }).collect();
        let mut w = open(cx, "pagelist", look, full, vec![d], vec![]);
        settle(&mut w);
        let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
        let top = w.at("words").expect("the text").top();
        assert!(w.at("answer-d1-6").expect("the last answer").bottom() > list.bottom(), "{full}: it is all there");
        for _ in 0..16 {
            w.key("pagedown");
        }
        for _ in 0..3 {
            w.draw();
        }
        assert!(w.at("answer-d1-6").expect("the last answer").bottom() <= list.bottom() + px(0.5), "{full}: it is pulled back");
        for _ in 0..16 {
            let (there, was) = (w.at("words").expect("the text").top() >= list.top(), at(&mut w).0);
            w.key("pageup");
            assert!(there || at(&mut w).0 == was, "{full}: the text goes by out of view");
        }
        assert!(at(&mut w).0 == 0.0 && (w.at("words").expect("the text").top() - top).abs() < px(0.6), "{full}");
    }
}

/// The card and the question set of a prompt for `command` that is the user's for `why`, as the tower writes them for its
/// windows. Its screen shows `screen`, with the start gone.
fn prompted(command: &str, screen: &str, why: &str) -> (Value, Value) {
    let mut s = set("d1", "claude-permission", 1, false);
    (s["title"], s["detail"], s["command"], s["reason"], s["cut"]) = (json!("Allow: Clear the old lists?"), json!(screen), json!(command), json!(why), json!(true));
    s["tabs"][0]["question"] = json!("Allow: Clear the old lists?");
    let mut s: crate::questions::QuestionSet = serde_json::from_value(s).unwrap();
    crate::daemon::card::apply(&mut s, &crate::daemon::card::Ev::Escalate).unwrap();
    let mut book = crate::decisions::Book::default();
    let id = book.sync_questions(&[crate::decisions::asked(&s).expect("a card")], &|_| crate::decisions::State::Stopped, crate::history::now_ms()).fresh[0].clone();
    (book.find(&id).unwrap().view(false), serde_json::to_value(&s).unwrap())
}

/// A command of `n` characters that removes one list after the other, and what a low terminal shows of it: its end.
fn removes(n: usize) -> (String, String) {
    let all = (1001..).map(|i| format!("rm -rf lists/{i}\n")).take(n / 17 + 1).collect::<String>();
    // (Cut anywhere; a line of its own at the end, so that it is no blank.)
    let command = format!("{}#", &all[..n - 1]);
    let lines: Vec<&str> = command.lines().collect();
    let screen = lines[lines.len() - 8..].iter().map(|l| format!("│ {l}")).collect::<Vec<_>>().join("\n");
    (command, format!("{screen}\n{WARNS}"))
}

const WARNS: &str = "⚠ This removes folders for good";

/// The lengths at which the tower cuts a text (`DETAIL`, `READ`), and longer ones.
const LENGTHS: [usize; 6] = [360, 600, 601, 6000, 6001, 9000];

fn sent(w: &mut Win) -> bool {
    !w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).acts.sent.is_empty())
}

/// In a low terminal a prompt shows the end of its command only. Its card has all of it, at any length, with what Claude
/// Code says under it, and it is read before it runs.
#[gpui::test]
fn a_prompts_whole_command_is_on_its_card(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        for (n, summary) in LENGTHS.into_iter().map(|n| (n, "")).chain([(360, "It clears the lists of the old shop.")]) {
            let (command, screen) = removes(n);
            assert_eq!(command.chars().count(), n);
            let (mut d, s) = prompted(&command, &screen, GONE);
            if !summary.is_empty() {
                d["summary"] = json!(summary);
            }
            let what = format!("{full} {n} {summary:?}");
            let mut w = open(cx, "lowprompt", look, full, vec![question("d0")], vec![]);
            w.asks(d, s);
            settle(&mut w);
            let says = text(&mut w);
            assert_eq!((says.matches(&command).count(), says.matches(command.lines().last().unwrap()).count()), (1, 1), "{what}: not all of it, or some of it twice");
            assert!(says.contains(WARNS) && says.contains(summary) && !says.contains(NOT_ALL), "{what}");
            // (The press that doesn't count shows the next part of it: of a short one the last.)
            assert!(!read(&mut w), "{what}: it counts as read");
            w.key_1();
            assert!(!sent(&mut w) && told(&mut w) == Some(No::Unread), "{what}: {:?}", told(&mut w));
            if n < 700 {
                read_all(&mut w);
                w.key_1();
                assert!(sent(&mut w), "{what}: {:?}", told(&mut w));
            }
        }
    }
}

/// Where the tower knows only a part of a command, its card says so, and nothing on it can say yes: no answer, no number
/// key, no words. It is answered in the session. Once all of it is known the card is one like any other.
#[gpui::test]
fn a_command_known_in_part_is_answered_in_the_session(cx: &mut TestAppContext) {
    use crate::questions::UNREAD;
    for (look, full) in NEW.into_iter().chain([(Choice::Before, true)]) {
        // (The transcript has none, or another one.)
        for (n, other) in LENGTHS.into_iter().map(|n| (n, "")).chain([(600, "rm -rf photos")]) {
            let (command, screen) = removes(n);
            let what = format!("{look:?} {full} {n} {other:?}");
            let (d, s) = prompted(other, &screen, UNREAD);
            let mut w = open(cx, "partprompt", look, full, vec![question("d0")], vec![]);
            w.asks(d, s);
            settle(&mut w);
            let labels = |w: &mut Win| w.panel.update(w.cx, |p, cx| p.drawn_card(cx).map(|d| p.card_answers(&d, cx).into_iter().map(|a| a.label).collect::<Vec<_>>())).unwrap();
            assert_eq!(labels(&mut w), ["Open the session"], "{what}");
            let set_id = "q-d1";
            assert!(["pick", "own"].iter().all(|b| w.at(&format!("{b}-{set_id}-0-0")).is_none()) && w.at(&format!("other-{set_id}")).is_none(), "{what}: more to press");
            if look != Choice::Before {
                let says = text(&mut w);
                assert!(says.contains(NOT_ALL) && says.contains(command.lines().last().unwrap()) && !says.contains("photos"), "{what}: {says}");
            }
            // Number keys and Enter: nothing of it says yes.
            w.number(2);
            assert!(!sent(&mut w), "{what}");
            // The transcript has it now.
            let (d, s) = prompted(&command, &screen, GONE);
            w.asks(d, s);
            settle(&mut w);
            assert_eq!(labels(&mut w), ["Yes", "No"], "{what}");
            assert!(w.at(&format!("other-{set_id}")).is_some() || look == Choice::Before, "{what}: no words can be typed");
        }
    }
}

/// Where no card is drawn the page keys aren't the card's. (The small panel has no other view.)
#[gpui::test]
fn page_keys_are_the_cards_only_where_it_is(cx: &mut TestAppContext) {
    for (look, full) in NEW.into_iter().filter(|(_, full)| *full) {
        let mut w = open(cx, "pageelsewhere", look, full, vec![long("d1", 24, "design")], vec![]);
        settle(&mut w);
        assert!(at(&mut w).1 > 0.0, "it all fits");
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Settings, cx));
        w.draw();
        assert!(w.at("words").is_none(), "the card is still there");
        // (As from a text field there: only one that has the keyboard sends these keys on.)
        let panel = w.panel.clone();
        w.cx.update(|window, cx| panel.update(cx, |p, cx| p.page_key(true, window, cx)));
        w.draw();
        assert_eq!(at(&mut w).0, 0.0, "the text goes on, out of view");
    }
}

/// How far the list went for a field goes with its card: the next one stands where it would without it.
#[gpui::test]
fn the_next_card_isnt_moved_for_the_field_before(cx: &mut TestAppContext) {
    for (look, full) in NEW {
        let mut d = long(&format!("before{full}"), 24, "design");
        let id = d["id"].as_str().unwrap().to_string();
        let one = d["options"][0].clone();
        d["options"] = (0..7).map(|i| { let mut o = one.clone(); (o["label"], o["why"]) = (json!(format!("Way {i}")), json!("It is what the last three were, and nobody had to change a thing for it. ".repeat(3))); o }).collect();
        let rest: Vec<Value> = (2..14).map(|n| question(&format!("d{n}"))).collect();
        let mut w = open(cx, "nextcard", look, full, std::iter::once(d).chain(rest.clone()).collect(), vec![]);
        w.here();
        let panel = w.panel.clone();
        w.cx.update(|window, cx| panel.update(cx, |p, cx| p.open_other(&id, 0, "", window, cx)));
        for _ in 0..4 {
            w.draw();
        }
        assert!(w.panel.read_with(w.cx, |p, _| p.kept.went()) < -20.0, "{full}: the list stood still");
        let (open, went) = w.first_drawn(rest, |p| (p.on_screen().cloned(), p.kept.went()));
        assert_eq!((open.as_deref(), went), (Some("d2"), 0.0), "{full}: it still goes for the field of the card before");
        let was = w.answer("d2");
        for _ in 0..3 {
            w.draw();
            assert_eq!(w.answer("d2"), was, "{full}: it moved by itself");
        }
        let list = w.panel.read_with(w.cx, |p, _| p.kept.list_bounds()).expect("the list");
        assert!(w.at("dismiss-d2").expect("its x").top() < list.top() + px(40.0), "{full}: not from its first line");
    }
}

/// A session's own question has no rule that says so, but its words do.
#[test]
fn a_question_that_deletes_is_for_good() {
    let of = |does: serde_json::Value| serde_json::from_value::<Decision>(json!({ "kind": "question", "title": "Go on?", "does": does })).unwrap();
    for (does, yes) in [(json!(["delete"]), true), (json!(["merge", "deploy"]), true), (json!(["spend"]), true), (json!(["merge"]), false), (json!(["unsure"]), false), (json!(null), false)] {
        assert_eq!(for_good(&of(does.clone())), yes, "{does}");
    }
    // (One that is only for its session has no answer here that could wait for the reading.)
    let there = json!({ "kind": "question", "title": "Go on?", "does": ["delete"], "cut": true });
    assert!(!for_good(&serde_json::from_value(there).unwrap()));
}

#[test]
fn a_text_was_seen_when_no_part_is_left() {
    let now = Instant::now();
    let mut s = Seen { high: 300.0, ..Default::default() };
    assert!(!s.sees(0.0, 100.0, now) && !s.sees(200.0, 300.0, now));
    assert!(!s.sees(90.0, 190.0, now), "ten points were never there");
    assert!(s.sees(150.0, 220.0, now) && s.all == Some(now));
    assert!(!s.sees(0.0, 300.0, now), "that is told once");
}

#[test]
fn a_page_goes_to_the_very_end_when_little_is_left() {
    assert_eq!(paged(0.0, 500.0, 200.0, true), -176.0);
    assert_eq!(paged(0.0, 190.0, 200.0, true), -190.0);
    assert_eq!(paged(-500.0, 500.0, 200.0, true), -500.0);
    assert_eq!(paged(-190.0, 500.0, 200.0, false), 0.0);
}

#[test]
fn a_refused_press_shows_the_first_part_not_seen() {
    // (Of 1000 points, 200 at a time.)
    assert_eq!(unseen(&[], 800.0), 0.0);
    assert_eq!(unseen(&[(0.0, 200.0)], 800.0), -176.0);
    assert_eq!(unseen(&[(0.0, 200.0), (500.0, 1000.0)], 800.0), -176.0, "the end was seen, the middle wasn't");
    assert_eq!(unseen(&[(300.0, 1000.0)], 800.0), 0.0);
    assert_eq!(unseen(&[(0.0, 990.0)], 800.0), -800.0);
}

#[test]
fn a_text_scrolls_only_when_it_takes_most_of_the_window() {
    let view = 400.0;
    // It fits; it is short, and the answers are long; there is room for some of it; hardly any.
    assert_eq!(fitted(Fit::New, 120.0, 120.0, view), Fit::Whole);
    assert_eq!(fitted(Fit::New, 60.0, 200.0, view), Fit::Whole);
    assert_eq!(fitted(fitted(Fit::New, 250.0, 600.0, view), 222.0, 600.0, view), Fit::Box(222.0));
    assert_eq!(fitted(Fit::New, 60.0, 600.0, view), Fit::Box(180.0));
    assert_eq!(fitted(Fit::Box(222.0), 90.0, 600.0, view), Fit::Box(222.0));
}
