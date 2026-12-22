//! What a press on the open card means hangs on the PR, its commit and its
//! base, or on the answer's own words, never on a label or a place (`held`).

use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{Value, json};

use super::clicks::{EVERY, READ, Win, asked, merge, pr, question, set};
use super::held::News;
use super::still::No;
use crate::orb::look::Choice;

/// As if `ms` more had gone by.
fn later(w: &mut Win, ms: u64) {
    let by = Duration::from_millis(ms);
    w.panel.update(w.cx, |p, cx| {
        p.age(by);
        p.act(cx, |a| a.asked = a.asked.map(|at| at.checked_sub(by).unwrap()));
        p.tower.update(cx, |t, _| t.entered = t.entered.map(|at| at.checked_sub(by).unwrap()));
        cx.notify();
    });
    w.draw();
}

/// Somebody is at the window, and has read the card.
fn reads(w: &mut Win) {
    crate::protocol::SENT.set(Some(vec![]));
    later(w, 130_000);
    w.here();
    later(w, 5_000);
    w.here();
    w.draw();
}

fn news(w: &mut Win) -> News {
    w.panel.read_with(w.cx, |p, _| p.news())
}

fn told(w: &mut Win) -> Option<No> {
    w.panel.read_with(w.cx, |p, _| p.still.told())
}

/// All that went out or waits for its Undo to pass, in words.
fn went(w: &mut Win) -> Vec<String> {
    let mut out: Vec<String> = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.left_now()).into_iter().map(|(_, said)| said).collect();
    crate::protocol::SENT.with_borrow(|s| out.extend(s.iter().flatten().filter(|r| matches!(r["cmd"].as_str(), Some("answer" | "merge_chain" | "dismiss"))).map(Value::to_string)));
    out
}

/// Number `n` after a calm look: why it was refused, or `None` and it counted.
fn calm(w: &mut Win, n: usize) -> Option<No> {
    later(w, READ);
    w.here();
    w.number(n);
    told(w)
}

fn prs(list: &[u64]) -> Vec<Value> {
    list.iter().map(|n| pr(*n, "dev", "passing")).collect()
}

/// `question(id)` with these answers, each with why.
fn own(id: &str, answers: &[(&str, &str)]) -> Value {
    let mut d = question(id);
    d["options"] = answers.iter().enumerate().map(|(i, (l, why))| json!({ "label": l, "why": why, "pick": i == 0 })).collect();
    d
}

/// A dialog of two questions: the first asks `first` with `n` answers, the second `second` with two.
fn two(first: &str, n: usize, second: &str) -> Value {
    let mut s = set("d1", "claude-ask", 2, false);
    s["recommendations"] = Value::Null;
    (s["tabs"][0]["question"], s["tabs"][1]["question"]) = (json!(first), json!(second));
    s["tabs"][0]["options"] = ["Logs", "Backups", "Both"][..n].iter().map(|l| json!({ "label": l })).collect();
    s["tabs"][1]["options"] = json!([{ "label": "Yes" }, { "label": "No" }]);
    s
}

/// `s` asked anew: under another id, for the same card.
fn anew(mut s: Value) -> (Value, Value) {
    (s["id"], s["replaces"]) = (json!("q-d1b"), json!("q-d1"));
    let mut d = asked("d1", "choice");
    d["question_id"] = json!("q-d1b");
    (d, s)
}

/// The labels at the numbers of the open card.
fn labels(w: &mut Win) -> Vec<String> {
    w.panel.update(w.cx, |p, cx| p.drawn_card(cx).map(|d| p.card_answers(&d, cx).into_iter().map(|a| a.label).collect()).unwrap_or_default())
}

/// A card compared with itself is no news, and takes its first calm press.
#[gpui::test]
fn a_card_is_no_news_to_itself(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let same = |recs: bool| {
            let mut s = set("d1", "claude-ask", 1, false);
            let twice = json!([{ "label": "Yes", "why": "into dev", "choice": 0 }, { "label": "Yes", "why": "into main", "choice": 1 }]);
            if recs { s["recommendations"][0]["options"] = twice } else { (s["recommendations"], s["tabs"][0]["options"]) = (Value::Null, json!([{ "label": "Yes", "description": "into dev" }, { "label": "Yes", "description": "into main" }])) }
            s
        };
        let cards: Vec<(&str, Value, Option<Value>, Vec<Value>)> = vec![
            ("two answers in the same words", own("d1", &[("Yes", "into dev"), ("Yes", "into main")]), None, vec![]),
            ("two of the tower's in the same words", asked("d1", "choice"), Some(same(true)), vec![]),
            ("two of the dialog's in the same words", asked("d1", "choice"), Some(same(false)), vec![]),
            ("a merge", merge(&[57, 58]), None, prs(&[57, 58])),
            ("a merge while checks run", merge(&[57]), None, vec![pr(57, "dev", "pending")]),
            ("a merge with one left out", merge(&[57, 58]), None, vec![pr(57, "dev", "passing"), pr(58, "dev", "failing")]),
        ];
        for (what, d, s, list) in cards {
            let what = format!("{look:?} {full}: {what}");
            let mut w = Win::open(cx, "itself", look, full, vec![d.clone()], list.clone());
            let again = |w: &mut Win| match &s {
                Some(s) => w.asks(d.clone(), s.clone()),
                None => w.now_has(vec![d.clone()], list.clone()),
            };
            again(&mut w);
            reads(&mut w);
            for _ in 0..2 {
                again(&mut w);
                assert_eq!(news(&mut w), News::None, "{what}");
            }
            assert_eq!(calm(&mut w, 1), None, "{what}: refused");
        }
    }
}

/// The numbers are those of the question that shows, also while another one of the dialog is asked anew.
#[gpui::test]
fn the_numbers_are_those_of_the_question_that_shows(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for n in [3, 1] {
            for first in [true, false] {
                let what = format!("{look:?} {full}: {n} answers in the first, the first asked anew {first}");
                let mut w = Win::open(cx, "numbers", look, full, vec![question("d0")], vec![]);
                w.asks(asked("d1", "choice"), two("Delete which?", n, "Then push?"));
                reads(&mut w);
                w.number(1);
                later(&mut w, READ);
                w.here();
                assert_eq!(labels(&mut w), ["Yes", "No"], "{what}");
                let (d, s) = anew(if first { two("Delete which ones?", n, "Then push?") } else { two("Delete which?", n, "Then push and deploy?") });
                w.asks(d, s);
                assert_eq!((labels(&mut w), news(&mut w)), (vec!["Yes".into(), "No".into()], News::Changed), "{what}");
                let had = went(&mut w).len();
                assert_eq!((calm(&mut w, 2), went(&mut w).len()), (Some(No::Changed), had), "{what}");
                assert_eq!(news(&mut w), News::None, "{what}: it doesn't show what is");
            }
        }
    }
}

/// The PR it showed is gone and another one is ready: the same words in the same place merge another PR.
#[gpui::test]
fn another_pr_under_the_same_words_is_said(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for checks in ["passing", "pending"] {
            for there in [true, false] {
                let what = format!("{look:?} {full}: {checks}, there {there}");
                let mut w = Win::open(cx, "another", look, full, vec![merge(&[57])], vec![pr(57, "dev", checks)]);
                reads(&mut w);
                if !there {
                    later(&mut w, 70_000);
                }
                w.now_has(vec![merge(&[59])], vec![pr(59, "dev", checks)]);
                later(&mut w, READ);
                w.number(1);
                assert_eq!((told(&mut w), went(&mut w), w.merges()), (Some(No::Changed), vec![], false), "{what}");
                assert_eq!((calm(&mut w, 1), w.about()), (None, if look == Choice::Before { vec![59] } else { vec![] }), "{what}: dead");
            }
        }
    }
}

/// A PR leaves the card while its new commit is reviewed, and is back with it: that is said, and no press merges it before.
#[gpui::test]
fn a_new_commit_that_comes_back_is_said(cx: &mut TestAppContext) {
    let agreed = |n: u64, head: &str, status: &str| {
        let mut p = pr(n, "dev", "passing");
        (p["head_sha"], p["review"]) = (json!(head), json!({ "status": status, "head_sha": head, "sha": head }));
        p
    };
    for (look, full) in EVERY {
        for off in [true, false] {
            for there in [true, false] {
                let what = format!("{look:?} {full}: off the card {off}, there {there}");
                let one = agreed(57, "a0", "agreed");
                let mut w = Win::open(cx, "commit", look, full, vec![merge(&[57, 58])], vec![one.clone(), agreed(58, "b0", "agreed")]);
                reads(&mut w);
                w.now_has(vec![merge(if off { &[57] } else { &[57, 58] })], vec![one.clone(), agreed(58, "b1", "reviewing")]);
                assert_eq!(w.about(), [57], "{what}");
                later(&mut w, 20_000);
                if there { w.here() } else { later(&mut w, 60_000) }
                w.now_has(vec![merge(&[57, 58])], vec![one.clone(), agreed(58, "b1", "agreed")]);
                later(&mut w, READ);
                w.number(1);
                assert_eq!((told(&mut w), went(&mut w), w.merges()), (Some(No::Changed), vec![], false), "{what}");
                assert_eq!((calm(&mut w, 1), w.about().is_empty()), (None, look != Choice::Before), "{what}: dead");
            }
        }
    }
}

/// One that wasn't in the merge gets ready: the button goes on merging what it said, and the card names it.
#[gpui::test]
fn one_that_was_left_out_stays_out_until_it_was_seen(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for there in [true, false] {
            let what = format!("{look:?} {full}: there {there}");
            let mut w = Win::open(cx, "left-out", look, full, vec![merge(&[58, 59])], vec![pr(58, "dev", "passing"), pr(59, "dev", "failing")]);
            reads(&mut w);
            assert_eq!(w.about(), [58], "{what}");
            if !there {
                later(&mut w, 70_000);
            }
            w.now_has(vec![merge(&[58, 59])], prs(&[58, 59]));
            if there {
                assert_eq!((w.about(), news(&mut w)), (vec![58], News::More), "{what}");
                assert_eq!(calm(&mut w, 1), None, "{what}");
                let out = went(&mut w).join(" ");
                assert!(!out.contains("59") && (look == Choice::Before || out.contains("58")), "{what}: {out}");
            } else {
                later(&mut w, READ);
                w.number(1);
                assert_eq!((told(&mut w), went(&mut w)), (Some(No::Changed), vec![]), "{what}");
            }
            drop(w);
            // Looked at, it is in.
            let mut w = Win::open(cx, "left-out", look, full, vec![merge(&[58, 59])], vec![pr(58, "dev", "passing"), pr(59, "dev", "failing")]);
            reads(&mut w);
            w.now_has(vec![merge(&[58, 59])], prs(&[58, 59]));
            let word = w.at("card-news").expect("no word for it").center();
            w.click(word, 1, 0);
            assert_eq!((w.about(), news(&mut w)), (vec![58, 59], News::None), "{what}");
        }
    }
}

/// One that was in the merge fell out over a failed check, and is ready again, or its check only runs again: the button had left it out meanwhile, so it is in again only once that was seen.
#[gpui::test]
fn one_that_fell_out_and_is_back_is_no_part_of_the_merge_unsaid(cx: &mut TestAppContext) {
    let card = || vec![merge(&[58, 59])];
    let with = |checks: &str| vec![pr(58, "dev", "passing"), pr(59, "dev", checks)];
    for (look, full) in EVERY {
        for again in ["passing", "pending"] {
            for there in [true, false] {
                let what = format!("{look:?} {full}: {again} again, there {there}");
                let mut w = Win::open(cx, "fell-out", look, full, card(), with("passing"));
                reads(&mut w);
                assert_eq!(w.about(), [58, 59], "{what}");
                w.now_has(card(), with("failing"));
                assert_eq!(w.about(), [58], "{what}");
                if there {
                    later(&mut w, READ);
                    w.here();
                } else {
                    later(&mut w, 70_000);
                }
                w.now_has(card(), with(again));
                if there {
                    assert_eq!((w.about(), news(&mut w)), (vec![58], News::More), "{what}");
                    let said = calm(&mut w, 1);
                    let out = went(&mut w).join(" ");
                    assert_eq!(said, None, "{what}: {out}");
                    assert!(!out.contains("59") && (look == Choice::Before || out.contains("58")), "{what}: {out}");
                } else {
                    later(&mut w, READ);
                    w.number(1);
                    assert_eq!((told(&mut w), went(&mut w)), (Some(No::Changed), vec![]), "{what}");
                }
            }
        }
    }
}

/// The one PR of a card had a failing check, and passes now: "Merge anyway…" isn't "Merge" from one moment to the next.
#[gpui::test]
fn a_check_that_passes_is_said_where_it_failed(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "passes", look, full, vec![merge(&[58])], vec![pr(58, "dev", "failing")]);
        reads(&mut w);
        w.now_has(vec![merge(&[58])], prs(&[58]));
        assert_eq!((calm(&mut w, 1), went(&mut w), w.merges()), (Some(No::Changed), vec![], false), "{look:?} {full}");
        assert_eq!(calm(&mut w, 1), None, "{look:?} {full}: dead");
    }
}

/// Real merge cards have an answer for each PR: another pick, or a check more that is done, changes nothing the user goes by.
#[gpui::test]
fn what_a_merge_card_says_of_checks_refuses_no_press(cx: &mut TestAppContext) {
    let runs = |done: usize| {
        let mut p = pr(58, "dev", "pending");
        let left = &["lint", "build", "test", "deploy", "docs"][done..];
        p["checks"] = json!({ "state": "pending", "failing": [], "passed": done, "total": 5, "pending": left });
        p
    };
    for (look, full) in EVERY {
        for joins in [57, 59] {
            let what = format!("{look:?} {full}: #{joins} joins");
            let mut w = Win::open(cx, "joins", look, full, vec![merge(&[58])], prs(&[58]));
            reads(&mut w);
            w.now_has(vec![merge(&[58, joins])], prs(&[58, joins]));
            assert_eq!((news(&mut w), w.about()), (News::More, vec![58]), "{what}");
            assert_eq!(calm(&mut w, 1), None, "{what}");
            assert!(!went(&mut w).join(" ").contains(&joins.to_string()), "{what}");
            drop(w);
        }
        let mut w = Win::open(cx, "goes-on", look, full, vec![merge(&[58])], vec![runs(1)]);
        reads(&mut w);
        w.now_has(vec![merge(&[58])], vec![runs(2)]);
        assert_ne!(news(&mut w), News::Changed, "{look:?} {full}");
        assert_eq!(calm(&mut w, 1), None, "{look:?} {full}: a check that finished refused it");
    }
}

/// The same answers in another order stand where they stood, whatever the user or the tower does on the card.
#[gpui::test]
fn the_order_of_the_answers_stays(cx: &mut TestAppContext) {
    let (a, b) = (own("d1", &[("Go ahead", ""), ("Not yet", ""), ("Delete them", "")]), own("d1", &[("Delete them", ""), ("Go ahead", ""), ("Not yet", "")]));
    for (look, full) in EVERY {
        for by in ["nothing", "details", "asked back"] {
            let what = format!("{look:?} {full}: {by}");
            let mut w = Win::open(cx, "order", look, full, vec![a.clone()], vec![]);
            reads(&mut w);
            // (The tower would still pick the same one.)
            let mut b = b.clone();
            (b["options"][0]["pick"], b["options"][1]["pick"]) = (json!(false), json!(true));
            w.now_has(vec![b.clone()], vec![]);
            match by {
                "details" => {
                    w.panel.update(w.cx, |p, cx| p.toggle_details(cx));
                    w.draw();
                }
                "asked back" => {
                    b["asked_back"] = json!([{ "n": 1, "words": "Which?", "answer": "" }]);
                    w.now_has(vec![b], vec![]);
                }
                _ => {}
            }
            let refused = calm(&mut w, 2);
            let out = went(&mut w);
            assert!(refused == Some(No::Changed) && out.is_empty() || out.iter().all(|s| s.contains("Not yet")), "{what}: {refused:?} {out:?}");
            assert_eq!(refused, None, "{what}: the same answers refuse a press");
        }
    }
}

/// The tower's own answers came late and wait: what the user or the tower does on the card doesn't put them at the numbers of the dialog's.
#[gpui::test]
fn late_answers_take_no_number_that_was_read(cx: &mut TestAppContext) {
    let mk = |recs: bool, back: usize| {
        let (mut d, mut s) = (asked("d1", "choice"), set("d1", "claude-ask", 1, false));
        // The dialog's first is "One", the tower's is "Two".
        s["recommendations"] = if recs { json!([{ "tab": 0, "options": [{ "label": "Two", "why": "", "choice": 1 }, { "label": "One", "why": "", "choice": 0 }] }]) } else { Value::Null };
        d["asked_back"] = (0..back).map(|n| json!({ "n": n, "words": "Which?", "answer": "" })).collect();
        (d, s)
    };
    for (look, full) in EVERY {
        for by in ["asked back", "details"] {
            let what = format!("{look:?} {full}: {by}");
            let mut w = Win::open(cx, "late", look, full, vec![question("d0")], vec![]);
            let (d, s) = mk(false, 0);
            w.asks(d, s);
            reads(&mut w);
            let (d, s) = mk(true, 0);
            w.asks(d, s);
            if by == "details" {
                w.panel.update(w.cx, |p, cx| p.toggle_details(cx));
                w.draw();
            } else {
                let (d, s) = mk(true, 1);
                w.asks(d, s);
            }
            let refused = calm(&mut w, 1);
            // (As before the tower's take the numbers at once, which is said.)
            assert_eq!(refused, (look == Choice::Before).then_some(No::Changed), "{what}");
            let out = went(&mut w).join(" ");
            assert!(!out.contains("Two") && !out.contains("\"choice\":1"), "{what}: {out}");
        }
    }
}

/// `two(..)` as it was first read from its screen: the second question isn't there yet.
fn half(first: &str) -> Value {
    let mut s = two(first, 2, "");
    s["tabs"][1]["options"] = json!([]);
    s
}

/// The rest of a dialog is read while its first question is: the card stays where it is, and number 1 answers what it asks.
#[gpui::test]
fn a_question_that_comes_later_moves_nothing(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for there in [true, false] {
            let what = format!("{look:?} {full}: there {there}");
            let mut w = Win::open(cx, "comes-later", look, full, vec![question("d0")], vec![]);
            w.asks(asked("d1", "choice"), half("Which database?"));
            reads(&mut w);
            assert_eq!(labels(&mut w), ["Logs", "Backups"], "{what}");
            if !there {
                later(&mut w, 70_000);
            }
            let (d, s) = anew(two("Which database?", 2, "Delete the old exports?"));
            w.asks(d, s);
            assert_eq!((labels(&mut w), news(&mut w)), (vec!["Logs".into(), "Backups".into()], News::None), "{what}");
            assert_eq!((calm(&mut w, 1), went(&mut w), labels(&mut w)), (None, vec![], vec!["Yes".into(), "No".into()]), "{what}: it goes on to the second one");
        }
    }
}

/// At the review "Send" is number 1. A question of it is asked anew: no press on "Send" says yes to that one.
#[gpui::test]
fn send_never_becomes_a_yes(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for there in [true, false] {
            let what = format!("{look:?} {full}: there {there}");
            let mut w = Win::open(cx, "send", look, full, vec![question("d0")], vec![]);
            w.asks(asked("d1", "choice"), two("Delete which?", 3, "Then push?"));
            reads(&mut w);
            calm(&mut w, 1);
            calm(&mut w, 2);
            // (The new look sends them together after the last: taken back, all of them are there to look at.)
            w.panel.update(w.cx, |p, cx| {
                p.undo_answer("d1", cx);
                p.go("q-d1", 2, cx);
            });
            w.draw();
            later(&mut w, READ);
            w.here();
            w.draw();
            assert_eq!(labels(&mut w), ["Send", "Change"], "{what}");
            let had = went(&mut w).len();
            if !there {
                later(&mut w, 70_000);
            }
            let (d, s) = anew(two("Delete which?", 3, "Delete the backups too?"));
            w.asks(d, s);
            later(&mut w, READ);
            w.number(1);
            assert_eq!((told(&mut w), went(&mut w).len()), (Some(No::Changed), had), "{what}");
            // It shows the question by now, and the next press answers that.
            assert_eq!(labels(&mut w), ["Yes", "No"], "{what}");
            assert_eq!(calm(&mut w, 2), None, "{what}: dead");
        }
    }
}

/// A question is answered in the terminal, and the card goes on by itself: the first press there only shows it.
#[gpui::test]
fn a_card_that_goes_on_by_itself_takes_a_look_first(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let what = format!("{look:?} {full}");
        let mut w = Win::open(cx, "by-itself", look, full, vec![question("d0")], vec![]);
        w.asks(asked("d1", "choice"), two("Which database?", 2, "Delete the old exports?"));
        reads(&mut w);
        let mut s = two("Which database?", 2, "Delete the old exports?");
        (s["current_tab"], s["tabs"][0]["answered"]) = (json!(1), json!(true));
        w.asks(asked("d1", "choice"), s);
        assert_eq!(labels(&mut w), ["Yes", "No"], "{what}");
        assert!(w.at("card-news").is_some(), "{what}: nothing says so");
        assert_eq!((calm(&mut w, 1), went(&mut w)), (Some(No::Changed), vec![]), "{what}");
        assert_eq!(calm(&mut w, 1), None, "{what}: dead");
    }
}

/// The tower's short words for a question come a moment after the card, and put the whole one over the details: more to read, and a press counts.
#[gpui::test]
fn short_words_that_come_late_refuse_no_press(cx: &mut TestAppContext) {
    let whole = "Allow Bash: npm run paint?";
    let long = "The orders table of the shop has two columns that nothing reads any more since the last release went out. Drop both of them now, or keep them for the reports of this year?";
    for (look, full) in EVERY {
        let card = |title: &str, all: &str, detail: String| {
            let mut d = question("d1");
            (d["title"], d["title_full"], d["detail"]) = (json!(title), json!(all), json!(detail));
            d
        };
        let (head, rest) = crate::decisions::short_title(long);
        let pairs = [(card(whole, whole, "npm run paint".into()), card("Paint the shop?", whole, format!("{whole}\n\nnpm run paint"))), (card(&head, long, format!("{rest}\n\nTwo columns.")), card("Drop two columns?", long, format!("{long}\n\nTwo columns.")))];
        for (was, now) in pairs {
            let mut w = Win::open(cx, "short", look, full, vec![was], vec![]);
            reads(&mut w);
            w.now_has(vec![now], vec![]);
            assert_eq!((news(&mut w), calm(&mut w, 1)), (News::More, None), "{look:?} {full}");
        }
    }
}

/// What a dialog says of its own answer is another thing by now: said, on a dialog of several questions and on one to tick, too.
#[gpui::test]
fn the_words_under_an_answer_are_read_too(cx: &mut TestAppContext) {
    let mk = |tabs: usize, multi: bool, says: &str| {
        let mut s = set("d1", "claude-ask", tabs, multi);
        s["recommendations"] = Value::Null;
        s["tabs"][0]["options"] = json!([{ "label": "Clean up", "description": says }, { "label": "Two", "description": "" }]);
        s
    };
    for (look, full) in EVERY {
        for (tabs, multi) in [(1, false), (2, false), (1, true)] {
            let what = format!("{look:?} {full}: {tabs} questions, ticks {multi}");
            let mut w = Win::open(cx, "under", look, full, vec![question("d0")], vec![]);
            w.asks(asked("d1", "choice"), mk(tabs, multi, "Keeps the data."));
            reads(&mut w);
            w.asks(asked("d1", "choice"), mk(tabs, multi, "Deletes the data."));
            assert_eq!((news(&mut w), calm(&mut w, 1), went(&mut w)), (News::Changed, Some(No::Changed), vec![]), "{what}");
            assert_eq!(calm(&mut w, 1), None, "{what}: dead");
            drop(w);
            // Said only later, it is more to read.
            let mut w = Win::open(cx, "under", look, full, vec![question("d0")], vec![]);
            w.asks(asked("d1", "choice"), mk(tabs, multi, ""));
            reads(&mut w);
            w.asks(asked("d1", "choice"), mk(tabs, multi, "Keeps the data."));
            assert_eq!((news(&mut w), calm(&mut w, 1)), (News::More, None), "{what}");
        }
    }
}

/// Its answers became others with nobody there to see it: that stays on the card, however long after that somebody comes. Another card has nothing to say of that.
#[gpui::test]
fn what_changed_unseen_stays_said(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for (alone, rest) in [(61_000, 0), (90_000, 3_100), (600_000, 10_000)] {
            let what = format!("{look:?} {full}: {alone} ms, then {rest}");
            let mut w = Win::open(cx, "unseen", look, full, vec![own("d1", &[("Keep them", ""), ("Not yet", "")])], vec![]);
            reads(&mut w);
            later(&mut w, 70_000);
            w.now_has(vec![own("d1", &[("Delete them", ""), ("Not yet", "")])], vec![]);
            later(&mut w, alone);
            if rest > 0 {
                w.here();
                later(&mut w, rest);
            }
            let word = w.at("card-news").unwrap_or_else(|| panic!("{what}: nothing says so"));
            w.click(word.center(), 1, 0);
            assert!(w.at("card-news").is_none(), "{what}: said again");
            assert_eq!(calm(&mut w, 1), None, "{what}: dead");
            w.now_has(vec![question("d2")], vec![]);
            assert!(w.at("card-news").is_none(), "{what}: another card says it");
        }
        // The tower was off for a moment, and another card stands there after it.
        let mut w = Win::open(cx, "off", look, full, vec![own("d1", &[("Go ahead", ""), ("Not yet", "")])], vec![]);
        reads(&mut w);
        later(&mut w, 70_000);
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        let runs = |w: &mut Win, on: bool| {
            t.update(w.cx, |t, cx| {
                t.alive = on;
                cx.notify();
            });
            w.draw();
        };
        runs(&mut w, false);
        t.update(w.cx, |t, _| t.alive = true);
        w.now_has(vec![own("d2", &[("Push and open the PR", ""), ("Push, no PR yet", "")])], vec![]);
        runs(&mut w, true);
        later(&mut w, 2_000);
        w.number(2);
        assert_eq!((told(&mut w), went(&mut w)), (Some(No::Changed), vec![]), "{look:?} {full}");
    }
}

/// Back on a card that changed shows what is, and only then goes back.
#[gpui::test]
fn back_on_a_changed_card_shows_it(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let what = format!("{look:?} {full}");
        let mut w = Win::open(cx, "back", look, full, vec![question("d0")], vec![]);
        w.asks(asked("d1", "choice"), two("Delete which?", 3, "Then push?"));
        reads(&mut w);
        assert_eq!((calm(&mut w, 1), labels(&mut w)), (None, vec!["Yes".into(), "No".into()]), "{what}");
        let (d, s) = anew(two("Delete which ones?", 3, "Then push?"));
        w.asks(d, s);
        assert_eq!(news(&mut w), News::Changed, "{what}");
        w.panel.update(w.cx, |p, cx| p.turn_to("q-d1b", 0, cx));
        w.draw();
        assert_eq!((news(&mut w), labels(&mut w).len()), (News::None, 3), "{what}: the one that was asked anew");
    }
}

/// "Try again" is the user's own: the answers have the height they need, and take a press.
#[gpui::test]
fn try_again_is_no_news(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mk = |status: &str| {
            let mut s = set("d1", "claude-ask", 1, false);
            (s["status"], s["error"]) = (json!(status), json!("the dialog didn't answer"));
            s["tabs"][0]["question"] = json!("Which of the two pages goes first, the one for saved cards or the one for the orders of this year, and may the other one wait until the week after that? ".repeat(3));
            s
        };
        let mut w = Win::open(cx, "again", look, full, vec![question("d0")], vec![]);
        w.asks(asked("d1", "choice"), mk("failed"));
        reads(&mut w);
        assert_eq!(calm(&mut w, 2), None, "{look:?} {full}");
        for _ in 0..3 {
            w.draw();
        }
        assert_eq!(news(&mut w), News::None, "{look:?} {full}");
        assert_eq!((calm(&mut w, 1), went(&mut w).is_empty()), (None, false), "{look:?} {full}");
    }
}

/// Words in a field of a card that changed wait for a look: Hold's, too. Those for a merge card's PRs go to the ones it shows.
#[gpui::test]
fn typed_words_are_for_what_was_read(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let what = format!("{look:?} {full}");
        let mut w = Win::open(cx, "hold", look, full, vec![own("d1", &[("Keep them", ""), ("Not yet", "")])], vec![]);
        reads(&mut w);
        w.panel.update_in(w.cx, |p, window, cx| p.keys_hold("d1", window, cx));
        w.now_has(vec![own("d1", &[("Delete them", ""), ("Not yet", "")])], vec![]);
        w.cx.simulate_input("after lunch");
        w.cx.simulate_keystrokes("enter");
        w.draw();
        // (A key sent in a test also types itself; on the Mac Enter doesn't.)
        let held = w.panel.read_with(w.cx, |p, cx| p.hold_report("d1", cx));
        assert_eq!((told(&mut w), held.0.map(|t| t.trim().to_string()), held.1), (Some(No::Changed), Some("after lunch".into()), false), "{what}");
        later(&mut w, READ);
        w.cx.simulate_keystrokes("enter");
        w.draw();
        assert!(w.panel.read_with(w.cx, |p, cx| p.hold_report("d1", cx)).1, "{what}: dead");
        drop(w);
        let mut w = Win::open(cx, "for-pr", look, full, vec![merge(&[57])], prs(&[57]));
        reads(&mut w);
        w.now_has(vec![merge(&[57, 58])], prs(&[57, 58]));
        let to = |w: &mut Win, words: &str| w.panel.update(w.cx, |p, cx| p.words_for("m1", words, cx));
        assert_eq!((to(&mut w, "Smaller, please"), to(&mut w, "#58 as well")), (json!(["acme/shop#57"]), Value::Null), "{what}");
        w.now_has(vec![merge(&[57])], prs(&[57]));
        assert_eq!(to(&mut w, "Smaller, please"), Value::Null, "{what}");
    }
}

/// A dialog of several questions goes on in the terminal, and its card's title counts that: no change of what it asks here.
#[gpui::test]
fn what_is_counted_in_a_title_refuses_no_press(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mk = |title: &str| {
            let mut d = asked("d1", "choice");
            (d["title"], d["title_full"]) = (json!(title), json!(title));
            d
        };
        let s = || two("Which database?", 2, "Then push?");
        let mut w = Win::open(cx, "counted", look, full, vec![question("d0")], vec![]);
        w.asks(mk("Which database?"), s());
        reads(&mut w);
        w.asks(mk("Which database? (1 answered in the terminal)"), s());
        assert_ne!(news(&mut w), News::Changed, "{look:?} {full}");
        assert_eq!(calm(&mut w, 1), None, "{look:?} {full}");
    }
}

/// What the tower said of a PR it left out goes with that PR.
#[gpui::test]
fn what_was_said_of_a_pr_goes_with_it(cx: &mut TestAppContext) {
    for (look, full) in EVERY.into_iter().filter(|(look, _)| *look != Choice::Before) {
        let mut w = Win::open(cx, "said", look, full, vec![merge(&[57, 58])], prs(&[57, 58]));
        reads(&mut w);
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        t.update(w.cx, |t, cx| {
            t.deck.told("m1", "#58 has a new commit since the card showed it: it stays on the card for you.".into());
            cx.notify();
        });
        w.draw();
        assert!(w.at("word-m1").is_some(), "{look:?} {full}");
        w.now_has(vec![merge(&[57])], prs(&[57]));
        w.draw();
        assert!(w.at("word-m1").is_none(), "{look:?} {full}: #58 is gone");
    }
}

/// The cards the tower writes anew in place: a plan's question, the one for reopening sessions, its own ones, and one for a whole account that gets its first answers.
#[gpui::test]
fn a_card_written_anew_takes_no_press_meant_for_it(cx: &mut TestAppContext) {
    let with = |list: &[(&str, &str)]| -> Value { list.iter().enumerate().map(|(i, (l, text))| json!({ "label": l, "why": "", "pick": i == 0, "text": text })).collect() };
    for (look, full) in EVERY {
        for (place, was, now) in [
            // The same label, and other words that go out with it.
            ("other words behind it", with(&[("Yes, go on", "Go on with the orders page."), ("No", "")]), with(&[("Yes, go on", "Go on, and delete the old page."), ("No", "")])),
            ("reopening sessions", with(&[("Reopen all 3", "menu, shop, docs"), ("Let them go", "")]), with(&[("Reopen all 4", "menu, shop, docs, ads"), ("Let them go", "")])),
            ("its first answers", json!([]), with(&[("Log in", ""), ("Wait", "")])),
        ] {
            for there in [true, false] {
                let what = format!("{look:?} {full}: {place}, there {there}");
                let card = |options: &Value| {
                    let mut d = question("d1");
                    (d["kind"], d["options"]) = (json!(if options.as_array().unwrap().is_empty() { "raised" } else { "choice" }), options.clone());
                    d
                };
                let mut w = Win::open(cx, "anew", look, full, vec![card(&was)], vec![]);
                reads(&mut w);
                if !there {
                    later(&mut w, 70_000);
                }
                w.now_has(vec![card(&now)], vec![]);
                later(&mut w, READ);
                w.number(1);
                if was.as_array().unwrap().is_empty() {
                    // There was no answer to read one for another.
                    assert_eq!(told(&mut w), None, "{what}");
                    continue;
                }
                assert_eq!((told(&mut w), went(&mut w)), (Some(No::Changed), vec![]), "{what}");
                assert_eq!(calm(&mut w, 1), None, "{what}: dead");
            }
        }
    }
}
