//! The keyboard on a drawn panel: Tab and Space on the open card, the arrows
//! and the list, by the same rules as a click (`still`, `stay`).

use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, px};
use serde_json::json;

use super::clicks::{EVERY, READ, Win, question, wait};
use super::keys::AT;
use super::still::No;
use crate::orb::look::Choice;
use crate::orb::nav::Scope;

/// `key` goes down and comes up.
fn key(w: &mut Win, key: &'static str) {
    let keystroke = Keystroke::parse(key).unwrap();
    w.cx.simulate_event(KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
    w.cx.simulate_event(KeyUpEvent { keystroke });
    w.draw();
}

/// Tab until it is on the first answer of `id`.
fn tab_to(w: &mut Win, id: &str) {
    for _ in 0..60 {
        let answer = w.answer(id);
        key(w, "tab");
        let to = AT.get().center();
        if (to.x - answer.x).abs() < px(2.0) && (to.y - answer.y).abs() < px(2.0) {
            return;
        }
    }
    panic!("the answer isn't in reach of Tab");
}

fn told(w: &mut Win) -> Option<No> {
    w.panel.read_with(w.cx, |p, _| p.still.told())
}

/// Space on an answer gives it once it has stood there for long enough, and says so before that.
#[gpui::test]
fn tab_and_space_answer_the_card(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for press in ["space", "enter"] {
            let mut w = Win::open(cx, "tab", look, full, vec![question("d1"), question("d2")], vec![]);
            tab_to(&mut w, "d1");
            wait(READ);
            key(&mut w, press);
            assert!(w.answered("d1"), "{look:?} {full} {press}: {:?}", told(&mut w));
        }
    }
}

/// Too soon by key is too soon, and the calm press after it goes in.
#[gpui::test]
fn a_press_by_key_waits_too(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "soon", look, full, vec![question("d1"), question("d2")], vec![]);
        tab_to(&mut w, "d1");
        let mut other = question("d1");
        other["title"] = "Which logo for the shop?".into();
        w.now_has(vec![other, question("d2")], vec![]);
        w.draw();
        key(&mut w, "space");
        assert!(!w.answered("d1") && told(&mut w).is_some(), "{look:?} {full}");
        wait(READ);
        w.draw();
        key(&mut w, "space");
        assert!(w.answered("d1"), "{look:?} {full}: {:?}", told(&mut w));
    }
}

/// The list goes to what Tab went to, and the held card doesn't pull it back.
#[gpui::test]
fn the_list_follows_tab(cx: &mut TestAppContext) {
    for full in [false, true] {
        let cards = (1..=14).map(|i| question(&format!("d{i}"))).collect();
        let mut w = Win::open(cx, "far", Choice::Night, full, cards, vec![]);
        w.here();
        if full {
            w.cx.simulate_resize(gpui::size(px(960.0), px(520.0)));
        }
        let tower = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        tower.update(w.cx, |t, _| t.acts.bodies.insert("queue:all".into()));
        w.draw();
        let list = w.panel.read_with(w.cx, |p, _| p.day.scroll.clone());
        for _ in 0..40 {
            key(&mut w, "tab");
            w.draw();
            if list.offset().y < px(-60.0) {
                break;
            }
        }
        let went = list.offset().y;
        let from = list.bounds();
        assert!(AT.get().center().y > from.top(), "{full}: for a button over the list");
        assert!(went < px(-60.0), "{full}: it stayed at {went:?}");
        w.draw();
        w.draw();
        assert_eq!(list.offset().y, went, "{full}: it was pulled back");
    }
}

/// A button that isn't in the list moves nothing: the message's own, and the header's.
#[gpui::test]
fn a_button_beside_the_list_moves_nothing(cx: &mut TestAppContext) {
    let cards = (1..=14).map(|i| question(&format!("d{i}"))).collect();
    let mut w = Win::open(cx, "beside", Choice::Night, false, cards, vec![]);
    w.here();
    let list = w.panel.read_with(w.cx, |p, _| p.day.scroll.clone());
    let mut beside = 0;
    for _ in 0..12 {
        let was = list.offset().y;
        key(&mut w, "tab");
        let at = AT.get().center().y;
        w.draw();
        if !(list.bounds().top()..list.bounds().bottom()).contains(&at) {
            beside += 1;
            assert_eq!(list.offset().y, was, "for a button at {at:?}");
        }
    }
    assert!(beside >= 3, "the message's buttons and the header's: {beside}");
}

/// The arrows go to the next card, which waits as any other does before it takes a number.
#[gpui::test]
fn an_arrow_shows_the_next_card(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "arrow", look, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
        w.here();
        wait(READ);
        let was = w.answer("d1");
        key(&mut w, "down");
        assert_eq!(w.answer("d2"), was, "{look:?} {full}: it stands where the first one stood");
        w.key_1();
        assert!(!w.answered("d2"), "{look:?} {full}: only just there");
        wait(READ);
        w.draw();
        w.key_1();
        assert!(w.answered("d2"), "{look:?} {full}: {:?}", told(&mut w));
        // (In "As before" only the words of the refusal tell that something was sent.)
        assert!(look == Choice::Before || !w.answered("d1"), "{look:?} {full}");
    }
}

/// ⌘Z takes the answer just given back: its card is there again, and nothing was sent.
#[gpui::test]
fn command_z_takes_the_last_answer_back(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "undo", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        w.here();
        wait(READ);
        w.key_1();
        assert!(w.answered("d1"), "{full}: {:?}", told(&mut w));
        key(&mut w, "cmd-z");
        assert!(!w.answered("d1"), "{full}");
        w.answer("d1");
        // It may be answered again, calmly.
        wait(READ);
        w.draw();
        w.key_1();
        assert!(w.answered("d1"), "{full}: {:?}", told(&mut w));
    }
}

/// Every view of the window is drawn, and Tab goes through its buttons: a
/// space that is ready to close, and a session whose question waits, too.
#[gpui::test]
fn every_view_is_drawn_and_in_reach_of_tab(cx: &mut TestAppContext) {
    let mut card = question("d1");
    card["sessions"] = json!([{ "address": "t5", "name": "menu" }]);
    let member = json!({ "address": "t5", "name": "menu", "status": "blocked", "said": "Asks which logo" });
    let state = json!({ "running": true, "decisions": [card], "questions": [], "missions": { "spaces": [
        { "name": "shop", "goal": "Customers can pay with a saved card", "done_when": "A saved card pays", "state": "ready", "review": true, "needs": 1, "follow": true, "sessions": [member], "tasks": [], "prs": [] },
        { "name": "docs", "goal": "The guide is short", "state": "ready", "needs": 0, "sessions": [member], "tasks": [], "prs": [] },
    ], "quiet": [], "closed_today": [] } });
    let session = |space: &str| Scope::Session { space: space.into(), addr: "t5".into() };
    for look in [Choice::Night, Choice::Before] {
        let mut w = Win::open(cx, "views", look, true, vec![], vec![]);
        w.has(state.clone(), &[]);
        w.cx.simulate_resize(gpui::size(px(960.0), px(520.0)));
        for to in [Scope::All, Scope::Space("shop".into()), Scope::Space("docs".into()), session("shop"), Scope::New, Scope::Record, Scope::Shots, Scope::Projects, Scope::Settings, Scope::Behaviors, Scope::Accounts] {
            w.panel.update(w.cx, |p, cx| p.nav_to(to.clone(), cx));
            w.draw();
            // (The two amber ones, where they are what is waited for.)
            match &to {
                Scope::Space(s) if s == "docs" => assert!(w.at("space-close").is_some(), "{look:?}"),
                Scope::Session { .. } => assert!(w.at("session-card").is_some(), "{look:?}"),
                _ => {}
            }
            let mut went = std::collections::HashSet::new();
            for _ in 0..12 {
                key(&mut w, "tab");
                let at = AT.get().center();
                went.insert((f32::from(at.x) as i32, f32::from(at.y) as i32));
            }
            assert!(went.len() >= 6, "{look:?} {to:?}: {went:?}");
        }
    }
}
