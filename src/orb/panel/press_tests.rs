//! What goes out by a press, by typed words and by a number key, on a drawn panel.

use gpui::TestAppContext;
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, question, set, wait};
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
