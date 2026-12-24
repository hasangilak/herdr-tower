//! The open card while what it asks changes under it: an answer that was read
//! at a number or a place is the one that is sent, or none is (`held`).

use gpui::{Pixels, Point, TestAppContext};
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, merge, pr, question, set, wait};
use super::held::News;
use super::over::SAYS;
use super::still::No;
use crate::orb::look::Choice;

/// The answer `i` of card `id`, as its look draws it.
fn spot(w: &mut Win, id: &str, i: usize) -> Point<Pixels> {
    let names = [format!("answer-{id}-{i}"), format!("act-{id}-{i}"), format!("merge-{id}-{i}"), format!("pick-q-{id}-0-{i}"), format!("pick-q-{id}b-0-{i}")];
    let drawn = names.iter().find_map(|n| w.at(n));
    drawn.unwrap_or_else(|| panic!("no answer {i} of {id} is drawn")).center()
}

/// Answer `i` of card `id`, by its number or by a click where it stood (`was`).
fn press(w: &mut Win, i: usize, was: Point<Pixels>, key: bool) {
    if key { w.number(i + 1) } else { w.click(was, 1, 0) }
}

fn news(w: &mut Win) -> News {
    w.panel.read_with(w.cx, |p, _| p.news())
}

fn told(w: &mut Win) -> Option<No> {
    w.panel.read_with(w.cx, |p, _| p.still.told())
}

/// What was sent so far, or waits for its Undo to pass: in words, or a merge's PRs.
fn sent(w: &mut Win) -> Vec<String> {
    let mut out: Vec<String> = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.left_now()).into_iter().map(|(_, said)| said).collect();
    crate::protocol::SENT.with_borrow(|s| {
        for r in s.iter().flatten() {
            match r["cmd"].as_str() {
                Some("merge_chain") => out.push(format!("Merging {}", r["prs"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().trim_start_matches("acme/shop")).collect::<Vec<_>>().join(", "))),
                Some("answer") => out.push(r["answers"].to_string()),
                _ => {}
            }
        }
    });
    out
}

fn prs(list: &[u64]) -> Vec<Value> {
    list.iter().map(|n| pr(*n, "dev", "passing")).collect()
}

/// `question(id)` with these answers.
fn with(id: &str, answers: &[&str]) -> Value {
    let mut d = question(id);
    d["options"] = answers.iter().enumerate().map(|(i, l)| json!({ "label": l, "why": "", "pick": i == 0 })).collect();
    d
}

/// Presses until the merge goes out: once, and as before a second time for its "Yes, merge".
fn merges_with(w: &mut Win, key: bool) {
    for _ in 0..2 {
        wait(READ);
        if !w.merges() {
            let at = w.button();
            press(w, 0, at, key);
        }
    }
}

/// A PR that joins an open merge card isn't in its button: the card names it, and merges what it showed.
#[gpui::test]
fn a_merge_button_merges_the_prs_it_showed(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let what = format!("{look:?} {full} key {key}");
            crate::protocol::SENT.set(Some(vec![]));
            let mut w = Win::open(cx, "joined", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
            w.here();
            wait(READ);
            let was = w.button();
            w.now_has(vec![merge(&[57, 58, 59])], prs(&[57, 58, 59]));
            w.draw();
            assert_eq!((w.button(), w.about(), news(&mut w)), (was, vec![57, 58], News::More), "{what}");
            assert!(w.at("card-news").is_some(), "{what}: nothing says that one came");
            merges_with(&mut w, key);
            let sent = sent(&mut w);
            assert!(!sent.is_empty(), "{what}: its button is dead: {:?}", told(&mut w));
            assert!(sent.iter().all(|s| s.contains("#58") && !s.contains("#59")), "{what}: {sent:?}");
            // It says what it showed, so the tower knows which one came since.
            if look == Choice::Before {
                let shown = crate::protocol::SENT.with_borrow(|s| s.iter().flatten().find(|r| r["cmd"] == "merge_chain").map(|r| r["shown"].clone()));
                assert_eq!(shown, Some(json!({ "acme/shop#57": { "head": "sha57", "base": "dev" }, "acme/shop#58": { "head": "sha58", "base": "dev" } })), "{what}");
            }
            crate::protocol::SENT.set(None);
        }
    }
}

/// The same with one PR, and between "Merge" and its "Yes, merge".
#[gpui::test]
fn one_that_joins_at_its_last_step_isnt_merged_either(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let what = format!("{look:?} {full} key {key}");
            let mut w = Win::open(cx, "joined-one", look, full, vec![merge(&[57])], prs(&[57]));
            w.here();
            wait(READ);
            if look == Choice::Before {
                let at = w.button();
                press(&mut w, 0, at, key);
                assert!(!w.merges(), "{what}: it didn't ask first");
                wait(READ);
            }
            w.now_has(vec![merge(&[57, 58])], prs(&[57, 58]));
            w.draw();
            assert_eq!(w.about(), [57], "{what}");
            assert_eq!(news(&mut w), News::More, "{what}");
        }
    }
}

/// As before, the word for it has room in the card's first line, at every step: the button stands where it would without it.
#[gpui::test]
fn as_before_the_word_for_it_moves_nothing(cx: &mut TestAppContext) {
    for full in [false, true] {
        let steps = |cx: &mut TestAppContext, joins: bool| {
            let mut w = Win::open(cx, "word", Choice::Before, full, vec![merge(&[57, 58])], prs(&[57, 58]));
            w.here();
            wait(READ);
            if joins {
                w.now_has(vec![merge(&[57, 58, 1259])], prs(&[57, 58, 1259]));
                w.draw();
                assert!(w.at("card-news").is_some());
            }
            let first = w.button();
            press(&mut w, 0, first, true);
            w.draw();
            (first, w.button())
        };
        assert_eq!(steps(cx, true), steps(cx, false), "{full}");
    }
}

/// Once the word was clicked the card shows all of them, and its button is about all.
#[gpui::test]
fn once_it_was_looked_at_the_button_is_about_all(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "looked", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        w.here();
        w.now_has(vec![merge(&[57, 58, 59])], prs(&[57, 58, 59]));
        w.draw();
        let word = w.at("card-news").expect("the word").center();
        w.click(word, 1, 0);
        w.draw();
        assert_eq!((news(&mut w), w.at("card-news")), (News::None, None), "{look:?} {full}");
        crate::protocol::SENT.set(Some(vec![]));
        merges_with(&mut w, false);
        let sent = sent(&mut w);
        assert!(!sent.is_empty() && sent.iter().all(|s| s.contains("#59")), "{look:?} {full}: {sent:?}");
        crate::protocol::SENT.set(None);
    }
}

/// The tower takes a "Merge all" and never says what came of it: neither that it doesn't run nor
/// that nothing was merged. The merging shows up after all: then the card shows that, and nothing else.
#[gpui::test]
fn a_press_the_tower_gives_no_answer_to_isnt_called_undone(cx: &mut TestAppContext) {
    use crate::orb::model::UNANSWERED;
    use crate::orb::panel::prchip::Step;
    for (look, full) in EVERY {
        let what = format!("{look:?} {full}");
        crate::protocol::SENT.set(Some(vec![]));
        crate::protocol::SILENT.set(true);
        let mut w = Win::open(cx, "silent", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        w.here();
        for _ in 0..if look == Choice::Before { 2 } else { 1 } {
            wait(READ);
            let at = w.button();
            press(&mut w, 0, at, false);
        }
        w.cx.executor().advance_clock(std::time::Duration::from_millis(crate::orb::model::TAKE_BACK_MS + 100));
        w.cx.run_until_parked();
        w.draw();
        let trouble = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.trouble("m1").map(String::from));
        if look == Choice::Before {
            assert!(matches!(w.step(57), Step::Failed(e) if e == UNANSWERED), "{what}");
        } else {
            assert_eq!((trouble(&mut w).as_deref(), w.at("trouble-m1").is_some()), (Some(UNANSWERED), true), "{what}");
        }
        let merges = |over: bool| {
            json!([{ "id": "mc1", "card": "m1", "over": over, "links": [
                { "key": "acme/shop#57", "number": 57, "line": "waiting for its checks", "step": { "step": "checks" } },
                { "key": "acme/shop#58", "number": 58, "line": "is next", "step": { "step": "next" } } ] }])
        };
        let state = |merges: serde_json::Value| json!({ "running": true, "decisions": [merge(&[57, 58])], "questions": [], "merges": merges });
        // (One that ended before the press says nothing of it.)
        w.has(state(merges(true)), &prs(&[57, 58]));
        assert_eq!(trouble(&mut w).is_some(), look != Choice::Before, "{what}");
        w.has(state(merges(false)), &prs(&[57, 58]));
        w.draw();
        assert_eq!((trouble(&mut w), w.at("trouble-m1").is_some()), (None, false), "{what}");
        let says = w.panel.update(w.cx, |p, cx| {
            let d = p.decisions(cx).remove(0);
            p.merge_acts(&d, cx)[0].0.clone()
        });
        assert_eq!(says, "Stop merging", "{what}");
        crate::protocol::SILENT.set(false);
        crate::protocol::SENT.set(None);
    }
}

/// What the tower says to a merge (a PR it left out) is on the card that is left: over its answers, or as before in the line a merge has.
#[gpui::test]
fn what_the_tower_left_out_is_said(cx: &mut TestAppContext) {
    let says = "#58 has a new commit since the card showed it: it stays on the card for you.";
    for (look, full) in EVERY {
        crate::protocol::SENT.set(Some(vec![]));
        crate::protocol::WITH.set(Some(json!({ "says": says })));
        let mut w = Win::open(cx, "says", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        w.here();
        for _ in 0..if look == Choice::Before { 2 } else { 1 } {
            wait(READ);
            let at = w.button();
            press(&mut w, 0, at, false);
        }
        // The moment for Undo, then the one in which the tower begins.
        for ms in [crate::orb::model::TAKE_BACK_MS + 100, 2600] {
            w.cx.executor().advance_clock(std::time::Duration::from_millis(ms));
            w.cx.run_until_parked();
        }
        // (A line goes after a good two seconds of the real time, which drawing may take here.)
        w.panel.read_with(w.cx, |p, _| p.tower.clone()).update(w.cx, |t, _| t.deck.receipts_stay());
        w.now_has(vec![merge(&[58])], prs(&[58]));
        w.draw();
        if look == Choice::Before {
            let lines: Vec<String> = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.receipts(0).into_iter().map(|r| r.text.clone()).collect());
            assert_eq!(lines, [says], "{full}");
        } else {
            assert_eq!(w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.word("m1").map(String::from)).as_deref(), Some(says), "{look:?} {full}");
            let (word, button) = (w.at("word-m1").expect("it isn't on the card"), w.button());
            assert!(word.bottom() <= button.y, "{look:?} {full}");
        }
        crate::protocol::SENT.set(None);
        crate::protocol::WITH.set(None);
    }
}

/// One of them was merged elsewhere: it is off the card at once, and what joined still waits. With none left of what it showed, it is another card.
#[gpui::test]
fn one_that_is_gone_is_off_the_button(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "left", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        w.here();
        w.now_has(vec![merge(&[58, 59])], prs(&[58, 59]));
        w.draw();
        assert_eq!(w.about(), [58], "{look:?} {full}");
        assert_eq!(news(&mut w), News::More, "{look:?} {full}");
        w.now_has(vec![merge(&[59])], prs(&[59]));
        w.draw();
        assert_eq!((w.about(), news(&mut w)), (vec![59], News::None), "{look:?} {full}");
    }
}

/// Into another branch than the card showed: that is another merge.
#[gpui::test]
fn another_base_isnt_merged_unseen(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let mut w = Win::open(cx, "base", look, full, vec![merge(&[57])], vec![pr(57, "dev", "passing")]);
            w.here();
            wait(READ);
            w.now_has(vec![merge(&[57])], vec![pr(57, "main", "passing")]);
            w.draw();
            assert_eq!(news(&mut w), News::Changed, "{look:?} {full}");
            // (As before, what to mind about main moves the button.)
            let at = w.button();
            press(&mut w, 0, at, key);
            assert!(!w.merges() && told(&mut w) == Some(No::Changed), "{look:?} {full} key {key}: {:?}", told(&mut w));
            merges_with(&mut w, key);
            assert!(w.merges(), "{look:?} {full} key {key}: its button is dead");
        }
    }
}

/// Other answers came to an open card: those it showed stay where they are and take no press, and the first press shows what is.
#[gpui::test]
fn other_answers_never_stand_where_one_was_read(cx: &mut TestAppContext) {
    let first = with("d1", &["Go ahead", "Not yet"]);
    for (look, full) in EVERY {
        for key in [false, true] {
            for now in [with("d1", &["Push and open the PR", "Push, no PR yet"]), with("d1", &["Go ahead", "Not yet", "Only the first"]), with("d1", &["Go ahead"])] {
                let what = format!("{look:?} {full} key {key} {}", now["options"]);
                let mut w = Win::open(cx, "others", look, full, vec![first.clone()], vec![]);
                w.here();
                wait(READ);
                let was = spot(&mut w, "d1", 1);
                w.now_has(vec![now], vec![]);
                w.draw();
                assert_eq!((spot(&mut w, "d1", 1), news(&mut w)), (was, News::Changed), "{what}");
                // (However long it stood.)
                wait(READ);
                press(&mut w, 1, was, key);
                assert!(!w.answered("d1"), "{what}: another answer was sent");
                assert_eq!((told(&mut w), news(&mut w)), (Some(No::Changed), News::None), "{what}");
                // What it says stands under the answers that are there now, not on them.
                w.draw();
                let word = w.at("not-sent").expect("it isn't said");
                let drawn: Vec<_> = (0..3).filter_map(|i| w.at(&format!("answer-d1-{i}")).or(w.at(&format!("act-d1-{i}")))).collect();
                assert!(!drawn.is_empty() && drawn.iter().all(|b| b.bottom() <= word.top()), "{what}: it covers an answer, or none is drawn");
                wait(READ);
                let at = spot(&mut w, "d1", 0);
                press(&mut w, 0, at, key);
                assert!(w.answered("d1"), "{what}: the calm press is dead: {:?}", told(&mut w));
            }
        }
    }
}

/// Another question over the same answers is another one to answer; only shorter words for the same are not.
#[gpui::test]
fn another_question_over_the_same_answers_takes_no_press(cx: &mut TestAppContext) {
    let titled = |title: &str, whole: &str| {
        let mut d = question("d1");
        (d["title"], d["title_full"]) = (json!(title), json!(whole));
        d
    };
    let long = "Which logo goes on the new start page, the blue one or the red one?";
    let first = titled(long, "");
    for (look, full) in EVERY {
        for key in [false, true] {
            for (now, is) in [(titled("Which logo on the start page?", long), News::More), (titled("Which logo should be deleted?", ""), News::Changed)] {
                let what = format!("{look:?} {full} key {key} {}", now["title"]);
                let mut w = Win::open(cx, "reworded", look, full, vec![first.clone()], vec![]);
                w.here();
                wait(READ);
                let was = spot(&mut w, "d1", 0);
                w.now_has(vec![now], vec![]);
                w.draw();
                assert_eq!((spot(&mut w, "d1", 0), news(&mut w)), (was, is), "{what}");
                press(&mut w, 0, was, key);
                assert_eq!(w.answered("d1"), is == News::More, "{what}: {:?}", told(&mut w));
            }
        }
    }
}

/// A dialog read again under a new id: the same is the same card; other answers, or the same words that send another one, take no press.
#[gpui::test]
fn a_dialog_read_again_keeps_what_was_read(cx: &mut TestAppContext) {
    let first = set("d1", "claude-ask", 1, false);
    let again = |change: &dyn Fn(&mut Value)| {
        let mut s = first.clone();
        (s["id"], s["replaces"]) = (json!("q-d1b"), json!("q-d1"));
        change(&mut s);
        s
    };
    let cases = [
        (again(&|_| {}), News::None),
        (again(&|s| s["tabs"][0]["options"] = json!([{ "label": "Three" }, { "label": "Four" }])), News::Changed),
        (again(&|s| s["tabs"][0]["question"] = json!("Delete which one?")), News::Changed),
        // "Yes" sends the other one by now.
        (again(&|s| (s["recommendations"][0]["options"][0]["choice"], s["recommendations"][0]["options"][1]["choice"]) = (json!(1), json!(0))), News::Changed),
    ];
    for (look, full) in EVERY {
        for key in [false, true] {
            for (now, is) in &cases {
                let what = format!("{look:?} {full} key {key} {is:?} {}", now["tabs"]);
                let mut w = Win::open(cx, "again", look, full, vec![asked("d1", "choice")], vec![]);
                w.asks(asked("d1", "choice"), first.clone());
                w.here();
                wait(READ);
                let was = spot(&mut w, "d1", 0);
                let mut card = asked("d1", "choice");
                card["question_id"] = now["id"].clone();
                w.asks(card, now.clone());
                w.draw();
                assert_eq!((spot(&mut w, "d1", 0), news(&mut w)), (was, *is), "{what}");
                // (However long it stood.)
                wait(READ);
                press(&mut w, 0, was, key);
                let went = w.answered("d1") || w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1b").1);
                assert_eq!(went, *is == News::None, "{what}: {:?}", told(&mut w));
            }
        }
    }
}

/// Words typed for a question go to that question: read again as another one, Enter shows it and keeps the words.
#[gpui::test]
fn typed_words_dont_answer_another_question(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "typed", look, full, vec![asked("d1", "choice")], vec![]);
        w.asks(asked("d1", "choice"), set("d1", "claude-ask", 1, false));
        w.here();
        w.panel.update_in(w.cx, |p, window, cx| p.open_other("q-d1", 0, "", window, cx));
        w.draw();
        w.cx.simulate_input("the older one");
        wait(READ);
        let mut now = set("d1", "claude-ask", 1, false);
        (now["id"], now["replaces"], now["tabs"][0]["question"]) = (json!("q-d1b"), json!("q-d1"), json!("Delete which one?"));
        let mut card = asked("d1", "choice");
        card["question_id"] = json!("q-d1b");
        w.asks(card, now);
        w.draw();
        assert_eq!(news(&mut w), News::Changed, "{look:?} {full}");
        w.cx.simulate_keystrokes("enter");
        w.draw();
        assert!(!w.answered("d1") && !w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1b").1), "{look:?} {full}: they went to another question");
        assert_eq!((told(&mut w), news(&mut w)), (Some(No::Changed), News::None), "{look:?} {full}");
        let words = w.panel.read_with(w.cx, |p, cx| p.asks.other_of_card("q-d1b").map(|f| f.read(cx).value().trim().to_string()));
        assert_eq!(words.as_deref(), Some("the older one"), "{look:?} {full}");
        // Read, the same Enter sends them.
        wait(super::clicks::KEYS);
        w.cx.simulate_keystrokes("enter");
        w.draw();
        assert!(w.answered("d1") || w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1b").1), "{look:?} {full}: Enter is dead: {:?}", told(&mut w));
    }
}

/// "As before" shows the tower's late answers at once, and they take the numbers of the dialog's own: the first press then shows it, and does nothing else.
#[gpui::test]
fn as_before_a_number_that_means_another_answer_takes_no_press(cx: &mut TestAppContext) {
    let mut early = set("d1", "claude-ask", 1, false);
    early["recommendations"] = Value::Null;
    let late = set("d1", "claude-ask", 1, false);
    for full in [false, true] {
        let mut w = Win::open(cx, "numbers", Choice::Before, full, vec![asked("d1", "choice")], vec![]);
        w.asks(asked("d1", "choice"), early.clone());
        w.here();
        wait(READ);
        w.asks(asked("d1", "choice"), late.clone());
        // (However long they stood: nothing on the card said that they came.)
        wait(READ);
        let nowhere = w.answer("d1");
        press(&mut w, 0, nowhere, true);
        assert!(!w.answered("d1") && told(&mut w) == Some(No::Changed), "{full}: {:?}", told(&mut w));
        wait(READ);
        press(&mut w, 0, nowhere, true);
        assert!(w.answered("d1"), "{full}: the calm press is dead: {:?}", told(&mut w));
    }
}

/// Somebody reads a long card without a touch for more than a minute: other answers show at once, and the first press on them is no answer.
#[gpui::test]
fn a_silent_reader_isnt_answered_for(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        // (Nobody has touched this window yet.)
        let mut w = Win::open(cx, "silent", look, full, vec![with("d1", &["Go ahead", "Not yet"])], vec![]);
        wait(READ);
        w.now_has(vec![with("d1", &["Push and open the PR", "Push, no PR yet"])], vec![]);
        w.draw();
        assert_eq!(news(&mut w), News::None, "{look:?} {full}");
        wait(READ);
        w.number(2);
        assert!(!w.answered("d1") && told(&mut w) == Some(No::Changed), "{look:?} {full}: {:?}", told(&mut w));
        wait(READ);
        w.number(2);
        assert!(w.answered("d1"), "{look:?} {full}: the calm press is dead: {:?}", told(&mut w));
    }
}

/// The same for a PR that joins: the button is about all of them, and says so first.
#[gpui::test]
fn a_silent_reader_merges_nothing_unseen(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "silent-merge", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        wait(READ);
        w.now_has(vec![merge(&[57, 58, 59])], prs(&[57, 58, 59]));
        w.draw();
        assert_eq!(w.about(), [57, 58, 59], "{look:?} {full}");
        wait(READ);
        w.number(1);
        assert!(!w.merges() && told(&mut w) == Some(No::Changed), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// A question behind the one that shows is asked anew: the card stays at the one that is read, and a press shows what changed.
#[gpui::test]
fn another_question_of_several_doesnt_take_its_place(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let what = format!("{look:?} {full} key {key}");
            let mut w = Win::open(cx, "several", look, full, vec![asked("d1", "choice")], vec![]);
            w.asks(asked("d1", "choice"), set("d1", "claude-ask", 3, false));
            w.here();
            // On to the second.
            wait(READ);
            let at = spot(&mut w, "d1", 0);
            press(&mut w, 0, at, key);
            assert_eq!(w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1").0), 1, "{what}");
            wait(READ);
            let mut now = set("d1", "claude-ask", 3, false);
            (now["id"], now["replaces"], now["tabs"][0]["question"]) = (json!("q-d1b"), json!("q-d1"), json!("Delete which one?"));
            let mut card = asked("d1", "choice");
            card["question_id"] = json!("q-d1b");
            w.asks(card, now);
            w.draw();
            assert_eq!(news(&mut w), News::Changed, "{what}");
            wait(READ);
            let chosen = |w: &mut Win| w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1b").2);
            let was = chosen(&mut w);
            let at = [1, 0].iter().find_map(|t| w.at(&format!("pick-q-d1b-{t}-0"))).map_or_else(|| spot(&mut w, "d1", 0), |b| b.center());
            press(&mut w, 0, at, key);
            assert_eq!((chosen(&mut w), told(&mut w), news(&mut w)), (was, Some(No::Changed), News::None), "{what}");
        }
    }
}

/// A question behind it that is read only now is no news: the one that shows takes its press.
#[gpui::test]
fn the_rest_of_the_questions_read_later_changes_nothing(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut early = set("d1", "claude-ask", 2, false);
        (early["tabs"][1]["question"], early["tabs"][1]["options"]) = (json!(""), json!([]));
        early["recommendations"].as_array_mut().unwrap().pop();
        let mut w = Win::open(cx, "rest", look, full, vec![asked("d1", "choice")], vec![]);
        w.asks(asked("d1", "choice"), early);
        w.here();
        wait(READ);
        w.asks(asked("d1", "choice"), set("d1", "claude-ask", 2, false));
        w.draw();
        assert_ne!(news(&mut w), News::Changed, "{look:?} {full}");
        wait(READ);
        w.number(1);
        assert_eq!(w.panel.read_with(w.cx, |p, _| p.asks.seen("q-d1").0), 1, "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// A card with answers of its own has a dialog behind it by now: its numbers are the dialog's, and the first press shows that.
#[gpui::test]
fn a_dialog_that_comes_to_a_card_takes_no_press_meant_for_it(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let mut w = Win::open(cx, "dialog", look, full, vec![question("d1")], vec![]);
            w.here();
            wait(READ);
            w.asks(asked("d1", "choice"), set("d1", "claude-ask", 1, false));
            wait(READ);
            let at = spot(&mut w, "d1", 0);
            press(&mut w, 0, at, key);
            assert!(!w.answered("d1") && told(&mut w) == Some(No::Changed), "{look:?} {full} key {key}: {:?}", told(&mut w));
            wait(READ);
            press(&mut w, 0, at, key);
            assert!(w.answered("d1"), "{look:?} {full} key {key}: the calm press is dead: {:?}", told(&mut w));
        }
    }
}

/// A countdown that ticks on in its words is no other question: the card takes its press, with somebody at it.
#[gpui::test]
fn a_countdown_is_no_change(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let at = |left: u32| {
                let mut s = set("d1", "claude-permission", 1, false);
                s["detail"] = json!(format!("⚠ Claude Code will automatically block this request in 1:{left}"));
                let mut d = asked("d1", "permission");
                d["detail"] = s["detail"].clone();
                (d, s)
            };
            let mut w = Win::open(cx, "ticks", look, full, vec![asked("d1", "permission")], vec![]);
            w.here();
            for left in (30..35).rev() {
                let (d, s) = at(left);
                w.asks(d, s);
                assert_ne!(news(&mut w), News::Changed, "{look:?} {full}: {left}");
                wait(200);
            }
            let spot = spot(&mut w, "d1", 0);
            press(&mut w, 0, spot, key);
            assert!(w.answered("d1"), "{look:?} {full} key {key}: dead while it ticks: {:?}", told(&mut w));
        }
    }
}

/// A card that had no answer to press yet shows its first ones at once: nothing is taken from under anybody's hand.
#[gpui::test]
fn the_first_answers_come_at_once(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "first", look, full, vec![with("d1", &[])], vec![]);
        w.here();
        wait(READ);
        w.now_has(vec![question("d1")], vec![]);
        w.draw();
        assert_eq!(news(&mut w), News::None, "{look:?} {full}");
        wait(READ);
        let at = w.answer("d1");
        press(&mut w, 0, at, false);
        assert!(w.answered("d1"), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// A press too soon on a card that changed as well: one refusal tells it, and the calm press after it goes in.
#[gpui::test]
fn a_quick_press_on_a_changed_card_is_refused_once(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for key in [false, true] {
            let what = format!("{look:?} {full} key {key}");
            let mut w = Win::open(cx, "quick", look, full, vec![with("d1", &["Ship it", "Wait"])], vec![]);
            w.here();
            w.draw();
            let was = spot(&mut w, "d1", 0);
            w.now_has(vec![with("d1", &["Delete it", "Wait"])], vec![]);
            w.draw();
            press(&mut w, 0, was, key);
            assert_eq!((told(&mut w), news(&mut w), w.answered("d1")), (Some(No::Changed), News::None, false), "{what}");
            wait(READ);
            w.draw();
            let at = spot(&mut w, "d1", 0);
            press(&mut w, 0, at, key);
            assert!(w.answered("d1"), "{what}: {:?}", told(&mut w));
        }
    }
}

/// A card that is gone for a moment and back (its dialog is read again) is the same one: with other answers it says so.
#[gpui::test]
fn a_card_that_comes_back_is_held_as_it_was(cx: &mut TestAppContext) {
    let first = || with("d1", &["Go ahead", "Not yet"]);
    for (look, full) in EVERY {
        for key in [false, true] {
            for rest in [vec![], vec![question("d2")]] {
                let what = format!("{look:?} {full} key {key} with {} more", rest.len());
                let all = |d: Value| [vec![d], rest.clone()].concat();
                let mut w = Win::open(cx, "back", look, full, all(first()), vec![]);
                w.panel.update(w.cx, |p, _| p.says = SAYS);
                w.here();
                wait(READ);
                let was = spot(&mut w, "d1", 1);
                w.now_has(rest.clone(), vec![]);
                w.draw();
                assert!(w.at("just-over").is_some(), "{what}: its place says nothing");
                // Back with the same: nothing to say.
                w.now_has(all(first()), vec![]);
                w.draw();
                assert_eq!((spot(&mut w, "d1", 1), news(&mut w)), (was, News::None), "{what}");
                w.now_has(rest.clone(), vec![]);
                w.draw();
                w.now_has(all(with("d1", &["Push and open the PR", "Push, no PR yet"])), vec![]);
                w.draw();
                assert_eq!((spot(&mut w, "d1", 1), news(&mut w)), (was, News::Changed), "{what}");
                wait(READ);
                w.draw();
                press(&mut w, 1, was, key);
                assert!(!w.answered("d1") && told(&mut w) == Some(No::Changed), "{what}: another answer was sent");
                wait(READ);
                w.draw();
                let at = spot(&mut w, "d1", 1);
                press(&mut w, 1, at, key);
                assert!(w.answered("d1"), "{what}: the calm press is dead: {:?}", told(&mut w));
            }
        }
    }
}

/// Somebody reads without a touch for more than a minute, and another card comes to stand there: the first press on it is no answer.
#[gpui::test]
fn a_silent_reader_doesnt_answer_another_card(cx: &mut TestAppContext) {
    let other = |id: &str| with(id, &["Push and open the PR", "Push, no PR yet"]);
    for (look, full) in EVERY {
        for (id, gap) in [("d9", false), ("d9", true), ("d1", true)] {
            let what = format!("{look:?} {full} {id} {gap}");
            // (Nobody has touched this window yet.)
            let mut w = Win::open(cx, "silent-other", look, full, vec![with("d1", &["Go ahead", "Not yet"])], vec![]);
            w.panel.update(w.cx, |p, _| p.says = SAYS);
            wait(READ);
            if gap {
                w.now_has(vec![], vec![]);
                w.draw();
            }
            w.now_has(vec![other(id)], vec![]);
            w.draw();
            wait(READ);
            w.draw();
            w.number(2);
            assert!(!w.answered(id) && told(&mut w) == Some(No::Changed), "{what}: {:?}", told(&mut w));
            wait(READ);
            w.draw();
            w.number(2);
            assert!(w.answered(id), "{what}: the calm press is dead: {:?}", told(&mut w));
        }
    }
}

/// One press, however long after a PR joined, by somebody at the window or by one who read in silence: it never merges the one that joined.
#[gpui::test]
fn one_press_never_merges_one_that_joined(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for ms in [300, 1000, 5000] {
            // (The long wait in the small panel only: it is the same rule.)
            if ms == 5000 && full {
                continue;
            }
            for (key, there) in [(false, true), (true, true), (false, false), (true, false)] {
                let what = format!("{look:?} {full} {ms} ms key {key} there {there}");
                crate::protocol::SENT.set(Some(vec![]));
                let mut w = Win::open(cx, "one-press", look, full, vec![merge(&[1])], prs(&[1]));
                if there {
                    w.here();
                }
                wait(READ);
                w.now_has(vec![merge(&[1, 2])], prs(&[1, 2]));
                w.draw();
                wait(ms);
                w.draw();
                let at = w.button();
                press(&mut w, 0, at, key);
                let first = sent(&mut w);
                assert!(first.iter().all(|s| !s.contains("#2")), "{what}: {first:?}");
                // One who was there merges what the card showed; one who wasn't is shown both first.
                if there && look != Choice::Before {
                    assert!(first.iter().any(|s| s.contains("#1")), "{what}: its button is dead: {:?}", told(&mut w));
                }
                if !there {
                    assert_eq!((first, told(&mut w)), (vec![], Some(No::Changed)), "{what}");
                }
                crate::protocol::SENT.set(None);
            }
        }
    }
}
