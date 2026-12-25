//! What goes out by a press, by typed words and by a number key, on a drawn panel.

use gpui::TestAppContext;
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, merge, pr, question, set, wait};
use crate::orb::look::Choice;

/// Everything that went out, or waits for its Undo to pass, in words.
fn went(w: &mut Win) -> Vec<String> {
    let mut out: Vec<String> = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.left_now()).into_iter().map(|(_, said)| said).collect();
    crate::protocol::SENT.with_borrow(|s| out.extend(s.iter().flatten().filter(|r| matches!(r["cmd"].as_str(), Some("answer" | "merge_chain"))).map(Value::to_string)));
    out
}

/// Number `n` once the card has stood there. (A card that came up with nobody at the window may take the first
/// press for a look: then it is pressed once more.)
fn number(w: &mut Win, n: usize) {
    let stands = |w: &mut Win| (went(w), w.panel.read_with(w.cx, |p, _| ["q-d1", "q-d2"].map(|q| p.asks.seen(q))));
    let before = stands(w);
    for _ in 0..2 {
        wait(READ);
        w.here();
        w.draw();
        w.cx.simulate_keystrokes(&n.to_string());
        w.draw();
        if stands(w) != before {
            return;
        }
    }
}

/// Undo, and then words of one's own: on a question that takes one answer they are the answer, not the one that was taken back.
#[gpui::test]
fn words_after_undo_are_the_answer(cx: &mut TestAppContext) {
    let last = |w: &mut Win| went(w).pop().unwrap_or_default();
    let asks_one = |w: &mut Win, multi: bool| {
        crate::protocol::SENT.set(Some(vec![]));
        let mut s = set("d1", "claude-ask", 1, multi);
        s["recommendations"] = Value::Null;
        w.asks(asked("d1", "choice"), s);
        w.here();
        w.draw();
    };
    let field = |w: &mut Win| {
        w.panel.update_in(w.cx, |p, window, cx| p.open_other("q-d1", 0, "", window, cx));
        w.draw();
    };
    for (look, full) in EVERY.into_iter().filter(|(look, _)| *look != Choice::Before) {
        for by_button in [false, true] {
            let what = format!("{look:?} {full}: by the button {by_button}");
            let send = |w: &mut Win| {
                wait(READ);
                if by_button {
                    let b = w.at("send-q-d1").expect("its button").center();
                    w.click(b, 1, 0);
                } else {
                    w.cx.simulate_keystrokes("enter");
                    w.draw();
                }
            };
            let mut w = Win::open(cx, "words", look, full, vec![question("d0")], vec![]);
            asks_one(&mut w, false);
            number(&mut w, 2);
            assert!(!went(&mut w).is_empty(), "{what}");
            w.panel.update(w.cx, |p, cx| p.undo_answer("d1", cx));
            w.draw();
            field(&mut w);
            // Nothing typed: nothing goes out by itself.
            let had = went(&mut w).len();
            send(&mut w);
            assert_eq!(went(&mut w).len(), had, "{what}: {}", last(&mut w));
            // (A click on the button took the keyboard from the field.)
            field(&mut w);
            w.cx.simulate_input("ask me tomorrow");
            send(&mut w);
            assert!(went(&mut w).len() == had + 1 && last(&mut w).contains("ask me tomorrow"), "{what}: {:?}", went(&mut w));
            drop(w);
            // Closed again with nothing typed: nothing goes, and a press on an answer is that answer.
            let mut w = Win::open(cx, "closed", look, full, vec![question("d0")], vec![]);
            asks_one(&mut w, false);
            number(&mut w, 2);
            w.panel.update(w.cx, |p, cx| p.undo_answer("d1", cx));
            w.draw();
            let had = went(&mut w).len();
            field(&mut w);
            let b = w.at("words-cancel-q-d1").expect("Cancel").center();
            w.click(b, 1, 0);
            assert_eq!(went(&mut w).len(), had, "{what}");
            number(&mut w, 1);
            assert_eq!(went(&mut w).len(), had + 1, "{what}: its answers are dead");
            drop(w);
            // Where several can be ticked, the words go with the ticks.
            let mut w = Win::open(cx, "ticks", look, full, vec![question("d0")], vec![]);
            asks_one(&mut w, true);
            number(&mut w, 2);
            field(&mut w);
            w.cx.simulate_input("and the tests");
            send(&mut w);
            assert!(last(&mut w).contains("and the tests") && last(&mut w).contains("Two"), "{what}: {}", last(&mut w));
            crate::protocol::SENT.set(None);
        }
    }
}

/// A card is dismissed, and its session asks the same again, word for word: that is another card. The dismissed one doesn't come back while the tower doesn't know it yet.
#[gpui::test]
fn a_dismissed_question_can_be_asked_again(cx: &mut TestAppContext) {
    let same = || {
        let mut s = set("d1", "claude-ask", 1, false);
        s["recommendations"] = Value::Null;
        s
    };
    let card = |id: &str| {
        let mut d = asked("d1", "choice");
        d["id"] = json!(id);
        d
    };
    let ids = |w: &mut Win| -> Vec<String> { w.panel.read_with(w.cx, |p, cx| p.decisions(cx).into_iter().map(|d| d.id).collect()) };
    for (look, full) in EVERY {
        // (The tower's word that the old one is over can come with the new one, or before it.)
        for at_once in [true, false] {
            let what = format!("{look:?} {full}: at once {at_once}");
            let mut w = Win::open(cx, "again", look, full, vec![question("d0")], vec![]);
            w.asks(card("d1"), same());
            assert_eq!(ids(&mut w), ["d1"], "{what}");
            w.panel.update(w.cx, |p, cx| {
                let d = p.decisions(cx).remove(0);
                p.dismiss_card(&d, cx);
            });
            w.draw();
            assert!(ids(&mut w).is_empty(), "{what}");
            // The tower doesn't know yet, and writes its state for other reasons: also with the dialog read again.
            w.asks(card("d1"), same());
            assert!(ids(&mut w).is_empty(), "{what}: back before the tower noted it");
            if !at_once {
                w.now_has(vec![], vec![]);
            }
            w.asks(card("d2"), same());
            assert_eq!(ids(&mut w), ["d2"], "{what}: the new one is hidden");
            assert!(w.at("card-d2").is_some() || w.at("hold-d2").is_some(), "{what}: it isn't drawn");
            crate::protocol::SENT.set(Some(vec![]));
            number(&mut w, 1);
            assert!(w.answered("d2") || !went(&mut w).is_empty(), "{what}: it takes no answer");
        }
        // Read again under another id before the tower noted it, the dialog is still the dismissed one.
        let mut w = Win::open(cx, "reread", look, full, vec![question("d0")], vec![]);
        w.asks(card("d1"), same());
        w.panel.update(w.cx, |p, cx| {
            let d = p.decisions(cx).remove(0);
            p.dismiss_card(&d, cx);
        });
        let (mut d, mut s) = (card("d1b"), same());
        (d["question_id"], s["id"], s["replaces"]) = (json!("q-d1b"), json!("q-d1b"), json!("q-d1"));
        for _ in 0..2 {
            w.asks(d.clone(), s.clone());
            assert!(ids(&mut w).is_empty(), "{look:?} {full}: the dismissed dialog is back");
        }
    }
}

/// Dismissed, and the card asked something else by then: the tower leaves it open and says so. It shows
/// again, however often its dialog was read before the window looked, when it is no dialog and nothing says
/// what it replaces, or when only another session of the card asks something else. One that went stays away.
#[gpui::test]
fn a_dismissal_the_tower_leaves_open_shows_again(cx: &mut TestAppContext) {
    let two = |id: &str, replaces: Option<&str>, second: &str| {
        let mut s = set("d1", "claude-ask", 2, false);
        s["recommendations"] = Value::Null;
        (s["id"], s["replaces"]) = (json!(id), json!(replaces));
        for (t, q) in ["Which boat?", second].iter().enumerate() {
            s["tabs"][t]["question"] = json!(q);
        }
        s
    };
    let card = |q: &str| {
        let mut d = asked("d1", "choice");
        (d["question_id"], d["title"]) = (json!(q), json!(format!("Asked by {q}")));
        d
    };
    let shows = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.decisions(cx).iter().any(|d| d.id == "d1"));
    for (look, full) in EVERY {
        for (now, replaces, state, back) in [
            ("q-3", Some("q-1"), "open", true),
            ("q-3", Some("q-2"), "open", true),
            ("q-3", None, "open", true),
            ("q-1", None, "open", true),
            ("q-1", None, "dismissed", false),
            ("q-3", None, "dismissed", false),
        ] {
            let mut w = Win::open(cx, "left-open", look, full, vec![question("d0")], vec![]);
            w.asks(card("q-1"), two("q-1", None, "Which shed?"));
            crate::protocol::SENT.set(Some(vec![]));
            crate::protocol::WITH.set(Some(json!({ "id": "d1", "state": state })));
            w.panel.update(w.cx, |p, cx| {
                let d = p.decisions(cx).into_iter().find(|d| d.id == "d1").unwrap();
                p.dismiss_card(&d, cx);
            });
            w.cx.run_until_parked();
            // (At the tower's answer, not only once it says anything new.)
            assert_eq!(shows(&mut w), back, "{look:?} {full}: {now} {replaces:?} {state}, at once");
            for _ in 0..2 {
                w.asks(card(now), two(now, replaces, "Which colour?"));
            }
            assert_eq!(shows(&mut w), back, "{look:?} {full}: {now} {replaces:?} {state}");
            crate::protocol::SENT.set(None);
        }
    }
}

/// Dismissed, and the session's next dialog has the same tab titles and asks something else, on a card of
/// its own or still on the same one: it shows, and takes its answer. The tower may know of the dismissal
/// by then or not. The press says which question it was for.
#[gpui::test]
fn a_dismissal_doesnt_hide_the_next_dialog_with_the_same_titles(cx: &mut TestAppContext) {
    let two = |id: &str, replaces: Option<&str>, questions: [&str; 2]| {
        let mut s = set("d1", "claude-ask", 2, false);
        s["recommendations"] = Value::Null;
        (s["id"], s["replaces"]) = (json!(id), json!(replaces));
        for (t, q) in questions.iter().enumerate() {
            s["tabs"][t]["question"] = json!(q);
            if q.is_empty() {
                s["tabs"][t]["options"] = json!([]);
            }
        }
        s
    };
    let card = |id: &str, q: &str| {
        let mut d = asked("d1", "choice");
        (d["id"], d["question_id"], d["title"]) = (json!(id), json!(q), json!(format!("Asked by {q}")));
        d
    };
    let ids = |w: &mut Win| -> Vec<String> { w.panel.read_with(w.cx, |p, cx| p.decisions(cx).into_iter().map(|d| d.id).collect()) };
    let first = ["Which boat?", "Which shed?"];
    for (look, full) in EVERY {
        for next in ["d1", "d2"] {
            for noted in [true, false] {
                let what = format!("{look:?} {full}: on card {next}, noted {noted}");
                let mut w = Win::open(cx, "titles", look, full, vec![question("d0")], vec![]);
                w.asks(card("d1", "q-1"), two("q-1", None, first));
                crate::protocol::SENT.set(Some(vec![]));
                w.panel.update(w.cx, |p, cx| {
                    let d = p.decisions(cx).remove(0);
                    p.dismiss_card(&d, cx);
                });
                w.cx.run_until_parked();
                let sent = crate::protocol::SENT.with_borrow(|s| s.iter().flatten().filter(|r| r["cmd"] == "dismiss").map(|r| r["shown"].clone()).collect::<Vec<_>>());
                assert_eq!(sent, [json!(["q-1"])], "{what}");
                if noted {
                    w.now_has(vec![], vec![]);
                } else {
                    // Read again, only half of it: the same dialog still, and what this read missed is known.
                    w.asks(card("d1", "q-1b"), two("q-1b", Some("q-1"), ["Which boat?", ""]));
                    assert!(ids(&mut w).is_empty(), "{what}: the dismissed dialog is back");
                }
                for _ in 0..2 {
                    w.asks(card(next, "q-2"), two("q-2", Some(if noted { "q-1" } else { "q-1b" }), ["Which boat?", "Which colour?"]));
                    assert_eq!(ids(&mut w), [next], "{what}: the other question is hidden");
                }
                crate::protocol::SENT.set(None);
            }
        }
    }
}

/// A view without the queue in it: a number key answers nothing there, whatever card was open before. Back on the queue it answers again.
#[gpui::test]
fn a_card_that_isnt_drawn_takes_no_number_key(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        let mut w = Win::open(cx, "undrawn", look, true, vec![question("d1")], vec![]);
        crate::protocol::SENT.set(Some(vec![]));
        wait(READ);
        w.here();
        w.draw();
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        let was = t.read_with(w.cx, |t, _| t.nav.scope.clone());
        // Just launched from here: its view opens, and Herdr doesn't list it yet.
        t.update(w.cx, |t, cx| {
            t.nav.launched_from(&was, "fresh", vec!["shop".into()], "Launched fresh.".into(), crate::history::now_ms());
            cx.notify();
        });
        w.draw();
        assert!(w.at("hold-d1").is_none(), "{look:?}: the card is drawn");
        for n in [1, 2] {
            number(&mut w, n);
            assert_eq!((went(&mut w), w.answered("d1")), (vec![], false), "{look:?}: {n} answered a card that isn't there");
        }
        t.update(w.cx, |t, cx| {
            t.nav.scope = was.clone();
            cx.notify();
        });
        w.draw();
        number(&mut w, 1);
        assert!(w.answered("d1") || !went(&mut w).is_empty(), "{look:?}: its answers are dead");
        crate::protocol::SENT.set(None);
    }
}

/// A failed check is read while its merge card is open (the repair comes first now), or a new commit isn't read yet (it goes again). A key or a
/// click at that moment never does what only just came there; once that was on the screen, it does what the card says.
#[gpui::test]
fn a_press_meant_for_the_old_order_of_a_merge_card_counts_for_no_other(cx: &mut TestAppContext) {
    use crate::failed::{Came, tests::run};
    let told = |read: bool| {
        let mut p = pr(1, "dev", "failing");
        if read {
            p["failed"] = json!({ "sha": "sha1", "runs": [run("lint", Came::Failed, "Run lint")] });
        }
        p
    };
    // (The repair was asked for, the merge anyway is asked about.)
    let did = |w: &mut Win| {
        let repair = crate::protocol::SENT.with_borrow(|s| s.iter().flatten().any(|r| r["cmd"] == "resolve_pr"));
        (repair, w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).acts.steps.contains_key("acme/shop#1")))
    };
    let first = |w: &mut Win| -> String {
        w.panel.update(w.cx, |p, cx| {
            let d = p.drawn_card(cx).expect("the open card");
            p.card_answers(&d, cx)[0].label.clone()
        })
    };
    for (look, full) in EVERY.into_iter().filter(|(look, _)| *look != Choice::Before) {
        for read in [true, false] {
            for by_key in [true, false] {
                let what = format!("{look:?} {full}: read {read}, by key {by_key}");
                let press = |w: &mut Win| {
                    if by_key {
                        w.cx.simulate_keystrokes("1");
                        w.draw();
                    } else {
                        let at = w.button();
                        w.click(at, 1, 0);
                    }
                };
                let mut w = Win::open(cx, "order", look, full, vec![merge(&[1])], vec![told(!read)]);
                crate::protocol::SENT.set(Some(vec![]));
                w.here();
                w.draw();
                assert_eq!(first(&mut w), if read { "Merge into dev anyway…" } else { "Have it repaired" }, "{what}");
                wait(READ);
                w.now_has(vec![merge(&[1])], vec![told(read)]);
                press(&mut w);
                let (repair, merge) = did(&mut w);
                assert!(!if read { repair } else { merge }, "{what}: a press for the old order did the new one's first");
                if !repair && !merge {
                    wait(READ);
                    let says = first(&mut w);
                    press(&mut w);
                    assert_eq!(did(&mut w), (says == "Have it repaired", says == "Merge into dev anyway…"), "{what}: {says}");
                }
                crate::protocol::SENT.set(None);
            }
        }
    }
}

/// "As before", the merges are confirmed and begin, and "Stop merging" comes up where that was pressed: the second click or key of a double one doesn't stop them.
#[gpui::test]
fn a_double_press_on_merge_all_doesnt_stop_it_as_before(cx: &mut TestAppContext) {
    let stops = || crate::protocol::SENT.with_borrow(|s| s.iter().flatten().filter(|r| r["cmd"] == "merge_chain" && r["action"] == "stop").count());
    for full in [false, true] {
        for by_key in [false, true] {
            let what = format!("full {full}, by key {by_key}");
            let list = [pr(57, "dev", "passing"), pr(58, "dev", "passing")];
            let mut w = Win::open(cx, "stops", Choice::Before, full, vec![merge(&[57, 58])], list.to_vec());
            crate::protocol::SENT.set(Some(vec![]));
            let press = |w: &mut Win| {
                if by_key {
                    w.key_1();
                } else {
                    let at = w.button();
                    w.click(at, 1, 0);
                }
            };
            wait(READ);
            w.here();
            // "Merge all", and then its confirmation.
            press(&mut w);
            wait(READ);
            press(&mut w);
            let merges = json!([{ "id": "mc1", "card": "m1", "over": false, "links": [
                { "key": "acme/shop#57", "number": 57, "line": "waiting for its checks", "step": { "step": "checks" } },
                { "key": "acme/shop#58", "number": 58, "line": "is next", "step": { "step": "next" } } ] }]);
            w.has(json!({ "running": true, "decisions": [merge(&[57, 58])], "questions": [], "merges": merges }), &list);
            let says = w.panel.update(w.cx, |p, cx| {
                let d = p.decisions(cx).remove(0);
                p.merge_acts(&d, cx)[0].0.clone()
            });
            assert_eq!(says, "Stop merging", "{what}: this test shows nothing");
            press(&mut w);
            assert_eq!(stops(), 0, "{what}: the second press stopped it");
            wait(READ);
            // (What the tower says to it is on the card.)
            crate::protocol::WITH.set(Some(json!({ "says": "It couldn't be written down yet." })));
            press(&mut w);
            assert_eq!(stops(), 1, "{what}: \"Stop merging\" is dead");
            w.cx.run_until_parked();
            let noted = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.receipts(crate::history::now_ms()).iter().map(|r| (r.id.clone(), r.text.clone())).collect::<Vec<_>>());
            assert_eq!(noted, [("m1".to_string(), "It couldn't be written down yet.".to_string())], "{what}");
            crate::protocol::WITH.set(None);
            crate::protocol::SENT.set(None);
        }
    }
}
