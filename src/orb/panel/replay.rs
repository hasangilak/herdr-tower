//! Somebody goes through their cards while the queue changes under them:
//! they read a card, aim at an answer, and press there 300 ms later. In
//! between new cards come in, others are settled, and texts come late. It
//! says how often an answer moved, and what each press did.
//!
//! It goes by the clock (a machine that stalls between two steps gives a
//! press its rest), so it is run by hand: `REPLAY=0..7 cargo test replay --
//! --ignored --nocapture`. What must hold is tested in `clicks` and `still`.

use std::time::{Duration, Instant};

use gpui::{Bounds, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, point, px, size};
use serde_json::{Value, json};

use super::clicks::{Win, pr, wait};
use crate::orb::look::Choice;
use crate::orb::model::Kind;

const LONG: &str = "The flag is in and both ways are wired behind it. On the test set the new one answers in 1.4 s, the old one in 2.6 s. With 10% first we see real numbers within a day; with everyone we learn faster and have nothing to compare with. The switch back takes a minute and touches one line.";

fn card(id: &str, title: &str, summary: &str, answers: &[(&str, &str)], waiting: u64, ago: u64) -> Value {
    let now = crate::history::now_ms();
    let options: Vec<Value> = answers.iter().enumerate().map(|(i, (l, why))| json!({ "label": l, "why": why, "pick": i == 0 })).collect();
    json!({ "id": id, "key": format!("raise:{id}"), "kind": "choice", "space": "shop", "sessions": [{ "address": "t1", "name": "api", "waiting": true }], "waiting": waiting, "title": title, "summary": summary,
        "why": "design", "options": options, "prs": [], "first_ms": now - ago, "last_ms": now, "count": 1, "state": "open" })
}

fn merge(id: &str, prs: &[u64], ago: u64) -> Value {
    let now = crate::history::now_ms();
    let refs: Vec<Value> = prs.iter().map(|n| json!({ "key": format!("acme/shop#{n}"), "repo": "acme/shop", "number": n, "base": "dev", "title": format!("Change {n}"), "url": "", "checks": "pass", "note": "" })).collect();
    json!({ "id": id, "key": format!("merge:{id}"), "kind": "merge", "space": "shop", "sessions": [], "waiting": 1, "title": "Merge", "why": "merge", "options": [], "prs": refs,
        "first_ms": now - ago, "last_ms": now, "count": 1, "state": "open" })
}

/// Eight cards of different heights.
fn eight() -> Vec<Value> {
    vec![
        card("d1", "Which logo?", "", &[("The blue one", ""), ("The red one", "")], 1, 900_000),
        card("d2", "Turn the new ranker on for everyone, or for 10% of users first?", LONG, &[("10% first", "a slow ranker would show for a few people only"), ("Everyone", "faster to learn"), ("Wait", "two hours more")], 1, 800_000),
        merge("d3", &[57], 700_000),
        card("d4", "Which of the two guides should new users see first?", "Both are written.", &[("The short one", "most leave before the first call"), ("The long one", "")], 1, 600_000),
        card("d5", "Delete the 3 old checkpoints?", "", &[("No, keep them", ""), ("Yes, delete them", ""), ("Only the oldest", "")], 1, 500_000),
        merge("d6", &[58, 59], 400_000),
        card("d7", "When a card is refused, show the other cards or a new form?", LONG, &[("The other cards", "one tap, no typing"), ("A new form", "simpler to build")], 1, 300_000),
        card("d8", "Keep the old names?", "", &[("Yes", ""), ("No", "")], 1, 200_000),
    ]
}

/// What comes in while a card is open.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Comes {
    /// Nothing.
    Quiet,
    /// A card that weighs more than the one open.
    Urgent,
    /// The rest in another order, the last of it first.
    Order,
    /// A card behind the open one was settled on the phone.
    Settled,
    /// The open one itself was.
    Gone,
    /// The summary of the open card, and what speaks for its answers.
    Late,
    /// Its answers were read again: another one is the pick.
    Pick,
}

const ALL: [Comes; 7] = [Comes::Urgent, Comes::Late, Comes::Quiet, Comes::Gone, Comes::Order, Comes::Pick, Comes::Settled];

#[derive(Debug, Default)]
pub(super) struct Told {
    presses: usize,
    /// The answer stood elsewhere when it was pressed than when it could first be read.
    moved: usize,
    /// ... than 300 ms before the press.
    moved_late: usize,
    /// The press did what was aimed at, something else, nothing.
    right: usize,
    wrong: usize,
    nothing: usize,
    /// ... of these: held back, and said so.
    held: usize,
    /// What went wrong, in words.
    lines: Vec<String>,
}

struct World {
    cards: Vec<Value>,
    prs: Vec<Value>,
    extra: usize,
}

impl World {
    fn comes(&mut self, what: Comes, open: &str) {
        let at = self.cards.iter().position(|c| c["id"] == open);
        match what {
            Comes::Quiet => {}
            Comes::Urgent => {
                self.extra += 1;
                let c = card(&format!("u{}", self.extra), "The sign-in is down for everyone: roll back now?", "It began with the last release.", &[("Roll back", "back in two minutes"), ("Wait", "")], 9_000, 60_000);
                self.cards.insert(0, c);
            }
            Comes::Order => {
                if let Some(mut c) = self.cards.pop() {
                    c["waiting"] = json!(50);
                    self.cards.insert(0, c);
                }
            }
            Comes::Settled => {
                if let Some(i) = self.cards.iter().rposition(|c| c["id"] != open).filter(|_| self.cards.len() > 1) {
                    self.cards.remove(i);
                }
            }
            Comes::Gone => {
                if let Some(i) = at {
                    self.cards.remove(i);
                }
            }
            Comes::Late => {
                let Some(c) = at.map(|i| &mut self.cards[i]) else { return };
                if c["kind"] == "merge" {
                    let keys: Vec<u64> = c["prs"].as_array().unwrap().iter().filter_map(|p| p["number"].as_u64()).collect();
                    for p in self.prs.iter_mut().filter(|p| p["number"].as_u64().is_some_and(|n| keys.contains(&n))) {
                        p["described"] = json!({ "summary": LONG, "of": 0 });
                        p["body"] = json!(LONG);
                        p["score"] = json!({ "needs_review": true, "line": "Needs review: a database migration (db/0051_query_log.sql)", "reasons": ["a database migration"], "flags": ["migration"] });
                    }
                } else {
                    c["summary"] = json!(LONG);
                    for o in c["options"].as_array_mut().unwrap() {
                        o["why"] = json!("it is what the last three were, and nothing speaks against it today");
                    }
                }
            }
            Comes::Pick => {
                let Some(c) = at.map(|i| &mut self.cards[i]) else { return };
                let n = c["options"].as_array().map_or(0, Vec::len);
                for (i, o) in c["options"].as_array_mut().into_iter().flatten().enumerate() {
                    o["pick"] = json!(i + 1 == n);
                }
            }
        }
    }
}

/// An answer in view: what it is called in the window, and its words.
struct Offer {
    place: String,
    words: String,
}

fn open_id(w: &mut Win) -> Option<String> {
    w.panel.read_with(w.cx, |p, _| p.shown_open.clone())
}

/// The answers of the open card as they are drawn.
fn offers(w: &mut Win) -> Vec<Offer> {
    let before = w.look == Choice::Before;
    let list = w.panel.update(w.cx, |p, cx| {
        let Some(id) = p.shown_open.clone() else { return vec![] };
        let Some(d) = p.drawn_card(cx) else { return vec![] };
        if !before {
            return p.card_answers(&d, cx).into_iter().enumerate().map(|(i, a)| Offer { place: format!("answer-{id}-{i}"), words: a.label }).collect();
        }
        if d.kind == Kind::Merge {
            return p.merge_acts(&d, cx).into_iter().enumerate().map(|(i, a)| Offer { place: format!("merge-{id}-{i}"), words: a.0.to_string() }).collect();
        }
        d.options.iter().enumerate().map(|(i, o)| Offer { place: format!("act-{id}-{i}"), words: o.label.clone() }).collect()
    });
    list
}

/// What was carried out so far: the card, and the answer's words.
fn carried(w: &mut Win) -> Vec<(String, String)> {
    let mut out = w.panel.read_with(w.cx, |p, cx| {
        let t = p.tower.read(cx);
        let mut out = t.deck.left_now();
        out.extend(t.acts.steps.iter().filter(|(_, s)| matches!(s, super::prchip::Step::Merging | super::prchip::Step::Failed(_))).map(|(k, _)| (k.clone(), "Merge".to_string())));
        out
    });
    crate::protocol::SENT.with_borrow(|s| {
        for r in s.iter().flatten() {
            if r["cmd"] == "answer" {
                out.push((r["target"].as_str().unwrap_or("").into(), r["answers"]["label"].as_str().unwrap_or("?").into()));
            }
            if r["cmd"] == "merge_chain" {
                out.push((r["card"].as_str().unwrap_or("").into(), "Merge".into()));
            }
        }
    });
    out
}

/// What was carried out since `before`: an answer on its way that has been
/// sent meanwhile is the same one.
fn since(w: &mut Win, before: &[(String, String)]) -> Vec<(String, String)> {
    let mut old = before.to_vec();
    carried(w)
        .into_iter()
        .filter(|c| match old.iter().position(|o| o == c) {
            Some(i) => {
                old.remove(i);
                false
            }
            None => true,
        })
        .collect()
}

/// The wheel until the answer at `place` is in view, as a person would.
fn bring(w: &mut Win, place: &str, list: Point<Pixels>, floor: f32) -> Option<Bounds<Pixels>> {
    for _ in 0..40 {
        let b = w.at(place)?;
        if f32::from(b.center().y) < floor && f32::from(b.center().y) > 96.0 {
            return Some(b);
        }
        let dy = if f32::from(b.center().y) >= floor { -40.0 } else { 40.0 };
        w.cx.simulate_event(ScrollEvent { position: list, delta: ScrollDelta::Pixels(point(px(0.0), px(dy))), ..Default::default() });
        w.draw();
    }
    w.at(place)
}

fn far(a: &Bounds<Pixels>, b: &Bounds<Pixels>) -> bool {
    let d = |x: Pixels, y: Pixels| (f32::from(x) - f32::from(y)).abs();
    d(a.origin.y, b.origin.y) > 2.0 || d(a.origin.x, b.origin.x) > 2.0
}

/// One round: every card is answered once, `seed` says what comes in when.
pub(super) fn round(cx: &mut TestAppContext, look: Choice, full: bool, seed: usize, told: &mut Told) {
    crate::protocol::SENT.set(Some(vec![]));
    let mut world = World { cards: eight(), prs: vec![pr(57, "dev", "passing"), pr(58, "dev", "passing"), pr(59, "dev", "passing")], extra: 0 };
    let mut w = Win::open(cx, "replay", look, full, world.cards.clone(), world.prs.clone());
    if full {
        w.cx.simulate_resize(size(px(SMALL.0), px(SMALL.1)));
        w.draw();
    }
    let (list, floor) = if full { (point(px(SMALL.0 - 120.0), px(300.0)), SMALL.1 - 20.0) } else { (point(px(190.0), px(300.0)), 540.0) };
    let mut spent: Vec<(String, Instant)> = vec![];
    for k in 0..8 {
        w.draw();
        let Some(id) = open_id(&mut w) else { break };
        let list_of = offers(&mut w);
        if list_of.is_empty() {
            break;
        }
        let n = list_of.len().min(if id == "d3" || id == "d6" { 1 } else { 3 });
        let pick = (k + seed) % n;
        let (place, words) = (list_of[pick].place.clone(), list_of[pick].words.clone());
        let Some(read) = bring(&mut w, &place, list, floor) else { continue };
        // Reading: something may come in.
        wait(500);
        // (Answers given before are settled by now, as the tower says.)
        world.cards.retain(|c| !spent.iter().any(|(id, at)| c["id"] == *id && at.elapsed() > Duration::from_millis(1500)));
        world.comes(ALL[(k * 3 + seed) % ALL.len()], &id);
        w.now_has(world.cards.clone(), world.prs.clone());
        wait(450);
        w.draw();
        // Still the card they read? Else they begin again with the one there now.
        if open_id(&mut w).as_deref() != Some(id.as_str()) {
            told.moved += 1;
            told.lines.push(format!("{look:?} seed {seed}: {id} was replaced while it was read"));
            continue;
        }
        let Some(i) = offers(&mut w).iter().position(|o| o.words == words) else { continue };
        let place = offers(&mut w)[i].place.clone();
        let moved_read = w.at(&place).is_none_or(|b| far(&b, &read));
        let Some(aim) = bring(&mut w, &place, list, floor) else { continue };
        let spot = aim.center();
        if moved_read {
            // It moved under their eyes: they look for it again.
            wait(600);
        }
        let done = carried(&mut w);
        // 300 ms from the decision to the press; something comes in half way.
        wait(150);
        let late = ALL[(k * 5 + seed * 2 + 1) % ALL.len()];
        world.comes(late, &id);
        w.now_has(world.cards.clone(), world.prs.clone());
        wait(150);
        w.draw();
        let now = offers(&mut w).iter().find(|o| o.words == words).map(|o| o.place.clone()).and_then(|p| w.at(&p)).filter(|_| open_id(&mut w).as_deref() == Some(id.as_str()));
        let moved_late = now.is_none_or(|b| far(&b, &aim));
        told.presses += 1;
        told.moved += (moved_read || moved_late) as usize;
        told.moved_late += moved_late as usize;
        w.click(spot, 1, 0);
        let mut did = since(&mut w, &done);
        // Every third time a second press comes right behind it, where the first was.
        if k % 3 == 1 {
            wait(120);
            w.click(spot, 2, 0);
            wait(200);
            w.click(spot, 1, 0);
            did = since(&mut w, &done);
        }
        let meant = |(card, said): &(String, String)| if id == "d3" || id == "d6" { card == &id || card.contains('#') } else { card == &id && said == &words };
        match did.as_slice() {
            [] => {
                told.nothing += 1;
                told.held += w.panel.read_with(w.cx, |p, _| p.still.told()).is_some() as usize;
            }
            list if list.iter().all(meant) => told.right += 1,
            list => {
                told.wrong += 1;
                told.lines.push(format!("{look:?} seed {seed}, {late:?} 150 ms before the press: meant {id} “{words}”, did {list:?}"));
            }
        }
        if std::env::var_os("REPLAY_ALL").is_some() {
            let told = w.panel.read_with(w.cx, |p, _| p.still.told());
            println!("  [{k}] {id} “{words}”: {late:?} came 150 ms before; did {did:?}; {}", told.map_or("", |no| no.line()));
        }
        for (card, _) in did {
            spent.push((card, Instant::now()));
        }
        // On to the next.
        wait(250);
    }
    crate::protocol::SENT.set(None);
}

/// The full window's smallest size.
const SMALL: (f32, f32) = (super::FULL_MIN_W, super::FULL_MIN_H);

fn replay(cx: &mut TestAppContext, look: Choice, full: bool) -> Told {
    let mut told = Told::default();
    // `REPLAY=<from>..<to>`: the rounds of a longer look (one is a test's).
    let range = std::env::var("REPLAY").ok().and_then(|r| r.split_once("..").and_then(|(a, b)| Some(a.parse().ok()?..b.parse().ok()?))).unwrap_or(0..1);
    for seed in range {
        round(cx, look, full, seed, &mut told);
    }
    for l in &told.lines {
        println!("  {l}");
    }
    println!(
        "{look:?} {}: {} presses, moved {} (within the last 300 ms {}), did what was meant {}, something else {}, nothing {} (held back {})",
        if full { "window" } else { "panel" },
        told.presses,
        told.moved,
        told.moved_late,
        told.right,
        told.wrong,
        told.nothing,
        told.held
    );
    told
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_panel(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Night, false).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_window(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Night, true).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_panel_as_before(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Before, false).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_window_as_before(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Before, true).wrong, 0);
}
