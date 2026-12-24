//! Somebody goes through their cards while the queue changes under them:
//! they read a card, aim at an answer, and press there 300 ms later, by a
//! click or by its number. In between new cards come in, others are settled,
//! texts come late, and the open card gets other answers or another PR. It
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
    /// The open one asks for something else: other answers, or one more PR to merge.
    Swap,
    /// Not the queue: what the window says around it (a space's brief and its PRs, a notice).
    Around,
}

const ALL: [Comes; 11] = [Comes::Urgent, Comes::Late, Comes::Swap, Comes::Quiet, Comes::Gone, Comes::Around, Comes::Order, Comes::Swap, Comes::Pick, Comes::Settled, Comes::Around];

/// Where the cards are gone through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Where {
    Panel,
    /// The full window at its smallest: every space's cards.
    All,
    /// The same, in a space's own view.
    Space,
}

#[derive(Debug, Default)]
pub(super) struct Told {
    presses: usize,
    /// The answer stood elsewhere when it was pressed than when it could first be read.
    moved: usize,
    /// ... though its card was still the one open.
    moved_there: usize,
    /// What came in when an answer of the open card moved, and how often.
    by: std::collections::BTreeMap<String, usize>,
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
    /// How often what is around the cards changed.
    around: usize,
}

impl World {
    /// `state.json` with the space they are from, and what goes on in it.
    fn state(&self) -> Value {
        let now = crate::history::now_ms();
        let n = self.around;
        let more = |text: &str| if n % 2 == 1 { format!("{text}. {LONG}") } else { text.to_string() };
        json!({ "running": true, "updated_ms": now, "phase": "idle", "said": more("Two are at work"), "said_ms": now, "decisions": self.cards, "questions": [], "agents": [],
            "missions": { "spaces": [{ "name": "shop", "goal": "Customers can pay with a saved card", "done_when": "A saved card pays", "state": if n % 3 == 2 { "ready" } else { "open" }, "review": true, "needs": self.cards.len(),
                "report": if n % 3 == 2 { LONG } else { "" },
                "brief": { "text": more("The form is in"), "goal": "Saved cards", "stage": more("Building it"), "doing": [more("The form")], "risks": if n % 2 == 1 { json!(["The test card expires on Friday"]) } else { json!([]) }, "changed_ms": now, "history": [] },
                "sessions": [{ "address": "t1", "name": "api", "status": "working", "said": more("On it") }], "requests": [{ "id": "a1", "title": "Saved cards", "state": "open", "done": n % 5, "total": 5 }] }] } })
    }

    fn comes(&mut self, what: Comes, open: &str) {
        let at = self.cards.iter().position(|c| c["id"] == open);
        match what {
            Comes::Quiet => {}
            Comes::Around => self.around += 1,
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
            Comes::Swap => {
                self.extra += 1;
                let n = self.extra as u64;
                let Some(c) = at.map(|i| &mut self.cards[i]) else { return };
                if c["kind"] == "merge" {
                    let mut one = merge("", &[60 + n], 0)["prs"][0].take();
                    one["note"] = json!("");
                    c["prs"].as_array_mut().unwrap().push(one);
                    self.prs.push(pr(60 + n, "dev", "passing"));
                } else {
                    for (i, o) in c["options"].as_array_mut().unwrap().iter_mut().enumerate() {
                        o["label"] = json!(format!("Way {} of plan {n}", i + 1));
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
                let prs: Vec<&str> = r["prs"].as_array().into_iter().flatten().filter_map(|k| k.as_str()?.rsplit('#').next()).collect();
                out.push((r["card"].as_str().unwrap_or("").into(), format!("Merging #{}", prs.join(", #"))));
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
        let shown = w.panel.read_with(w.cx, |p, _| p.still.shown(place));
        if shown && f32::from(b.center().y) < floor && f32::from(b.center().y) > 96.0 {
            return Some(b);
        }
        let dy = if f32::from(b.center().y) > floor / 2.0 { -40.0 } else { 40.0 };
        w.cx.simulate_event(ScrollEvent { position: list, delta: ScrollDelta::Pixels(point(px(0.0), px(dy))), ..Default::default() });
        w.draw();
    }
    w.at(place)
}

fn far(a: &Bounds<Pixels>, b: &Bounds<Pixels>) -> bool {
    let d = |x: Pixels, y: Pixels| (f32::from(x) - f32::from(y)).abs();
    d(a.origin.y, b.origin.y) > 2.0 || d(a.origin.x, b.origin.x) > 2.0
}

/// What the user aims at doesn't move while they are at it: whatever comes in,
/// the answers of the open card stay where they are, at the top of its list
/// and scrolled, in every view. (An answer that is another one by now may.)
#[gpui::test]
fn whatever_comes_the_open_cards_answers_stay(cx: &mut TestAppContext) {
    use Comes::*;
    let views = [(Choice::Night, Where::Panel), (Choice::Night, Where::All), (Choice::Night, Where::Space), (Choice::Before, Where::Panel), (Choice::Before, Where::All), (Choice::Before, Where::Space)];
    for (look, at) in views {
        for (id, scrolled) in [("d1", false), ("d2", false), ("d2", true), ("d3", false)] {
            let mut cards = eight();
            let i = cards.iter().position(|c| c["id"] == id).unwrap();
            cards.rotate_left(i);
            for (n, c) in cards.iter_mut().enumerate() {
                c["first_ms"] = json!(c["last_ms"].as_u64().unwrap() - 900_000 + 1_000 * n as u64);
            }
            let mut world = World { cards, prs: vec![pr(57, "dev", "passing"), pr(58, "dev", "passing"), pr(59, "dev", "passing")], extra: 0, around: 0 };
            let mut w = Win::open(cx, "stays", look, at != Where::Panel, world.cards.clone(), world.prs.clone());
            if at != Where::Panel {
                w.cx.simulate_resize(size(px(SMALL.0), px(SMALL.1)));
            }
            w.has(world.state(), &world.prs);
            if at == Where::Space {
                w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Space("shop".into()), cx));
            }
            w.draw();
            w.here();
            if scrolled {
                let list = if at == Where::Panel { point(px(190.0), px(300.0)) } else { point(px(SMALL.0 - 120.0), px(300.0)) };
                for _ in 0..3 {
                    w.cx.simulate_event(ScrollEvent { position: list, delta: ScrollDelta::Pixels(point(px(0.0), px(-40.0))), ..Default::default() });
                    w.draw();
                }
            }
            assert_eq!(open_id(&mut w).as_deref(), Some(id), "{look:?} {at:?}");
            let stand = |w: &mut Win| offers(w).into_iter().map(|o| (o.words, w.at(&o.place))).collect::<Vec<_>>();
            let was = stand(&mut w);
            assert!(!was.is_empty() && was.iter().all(|(_, b)| b.is_some()), "{look:?} {at:?} {id}: {was:?}");
            // (A merge card's late words say something new to mind there: another answer.)
            let comes: &[Comes] = if id == "d3" { &[Urgent, Around, Order, Settled, Around, Around, Settled] } else { &[Urgent, Around, Late, Order, Settled, Around, Around, Settled, Settled] };
            for what in comes {
                world.comes(*what, id);
                w.has(world.state(), &world.prs);
                w.draw();
                let is = stand(&mut w);
                let same = is.len() == was.len() && is.iter().zip(&was).all(|((a, x), (b, y))| a == b && x.zip(*y).is_some_and(|(x, y)| !far(&x, &y)));
                assert!(same, "{look:?} {at:?} {id} scrolled {scrolled}: {what:?} moved its answers\n{was:?}\n{is:?}");
            }
        }
    }
}

/// One round: every card is answered once, `seed` says what comes in when.
pub(super) fn round(cx: &mut TestAppContext, look: Choice, at: Where, seed: usize, told: &mut Told) {
    crate::protocol::SENT.set(Some(vec![]));
    let full = at != Where::Panel;
    let mut world = World { cards: eight(), prs: vec![pr(57, "dev", "passing"), pr(58, "dev", "passing"), pr(59, "dev", "passing")], extra: 0, around: 0 };
    let mut w = Win::open(cx, "replay", look, full, world.cards.clone(), world.prs.clone());
    if full {
        w.cx.simulate_resize(size(px(SMALL.0), px(SMALL.1)));
        w.draw();
    }
    w.has(world.state(), &world.prs);
    if at == Where::Space {
        w.panel.update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Space("shop".into()), cx));
        w.draw();
    }
    // The next card comes as it does for the user.
    w.panel.update(w.cx, |p, _| p.says = super::over::SAYS);
    // What a command of the user's said, at the top of the view.
    let notice = |w: &mut Win, n: usize| {
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        t.update(w.cx, |t, cx| {
            let scope = t.nav.scope.clone();
            t.nav.say(scope, if n % 2 == 1 { "“shop” was told: the saved cards first, then the receipts.".into() } else { String::new() });
            cx.notify();
        });
    };
    let (list, floor) = if full { (point(px(SMALL.0 - 120.0), px(300.0)), SMALL.1 - 20.0) } else { (point(px(190.0), px(300.0)), 540.0) };
    let mut spent: Vec<(String, Instant)> = vec![];
    for k in 0..8 {
        w.draw();
        // (What became of the card before stands there for a moment.)
        for _ in 0..40 {
            if open_id(&mut w).is_some() {
                break;
            }
            wait(50);
            w.draw();
        }
        let Some(id) = open_id(&mut w) else { break };
        let list_of = offers(&mut w);
        if list_of.is_empty() {
            break;
        }
        let n = list_of.len().min(if id == "d3" || id == "d6" { 1 } else { 3 });
        let pick = (k + seed) % n;
        let (place, words) = (list_of[pick].place.clone(), list_of[pick].words.clone());
        let Some(read) = bring(&mut w, &place, list, floor) else { continue };
        let read_prs = w.about();
        // Reading, the pointer over the card: something may come in.
        w.cx.simulate_mouse_move(list, None, gpui::Modifiers::default());
        wait(500);
        // (Answers given before are settled by now, as the tower says.)
        world.cards.retain(|c| !spent.iter().any(|(id, at)| c["id"] == *id && at.elapsed() > Duration::from_millis(1500)));
        let early = ALL[(k * 4 + seed) % ALL.len()];
        world.comes(early, &id);
        if early == Comes::Around && full {
            notice(&mut w, world.around);
        }
        w.has(world.state(), &world.prs);
        wait(450);
        w.draw();
        // Still the card they read? Else they begin again with the one there now.
        if open_id(&mut w).as_deref() != Some(id.as_str()) {
            told.moved += 1;
            told.lines.push(format!("{look:?} seed {seed}: {id} was replaced while it was read"));
            continue;
        }
        let there = offers(&mut w).iter().find(|o| o.words == words).map(|o| o.place.clone());
        let moved_read = there.as_ref().is_some_and(|p| w.at(p).is_none_or(|b| far(&b, &read)));
        // (Another answer stands there by now: they press where they read theirs, without looking again.)
        let Some(aim) = there.map_or(Some(read), |p| bring(&mut w, &p, list, floor)) else { continue };
        let spot = aim.center();
        let all = std::env::var_os("REPLAY_ALL").is_some();
        if moved_read {
            if all {
                println!("  [{k}] {id} “{words}” moved after {early:?}: {:?} -> {:?}", read, w.at(&place));
            }
            *told.by.entry(format!("{early:?}")).or_default() += 1;
            // It moved under their eyes: they look for it again.
            wait(600);
        }
        let done = carried(&mut w);
        // 300 ms from the decision to the press; something comes in half way.
        wait(150);
        let late = ALL[(k * 5 + seed * 2 + 1) % ALL.len()];
        world.comes(late, &id);
        if late == Comes::Around && full {
            notice(&mut w, world.around);
        }
        w.has(world.state(), &world.prs);
        wait(150);
        w.draw();
        let same = open_id(&mut w).as_deref() == Some(id.as_str());
        let now = offers(&mut w).iter().find(|o| o.words == words).map(|o| o.place.clone()).and_then(|p| w.at(&p)).filter(|_| open_id(&mut w).as_deref() == Some(id.as_str()));
        let moved_late = now.is_none_or(|b| far(&b, &aim));
        told.presses += 1;
        told.moved += (moved_read || moved_late) as usize;
        told.moved_late += moved_late as usize;
        told.moved_there += (moved_read || moved_late && same) as usize;
        if moved_late && same {
            if all {
                println!("  [{k}] {id} “{words}” moved after {late:?}: {:?} -> {:?}", aim, now);
            }
            *told.by.entry(format!("{late:?}")).or_default() += 1;
        }
        let key = (k + seed) % 4 == 3;
        if key { w.number(pick + 1) } else { w.click(spot, 1, 0) }
        let mut did = since(&mut w, &done);
        // Every third time a second press comes right behind it, where the first was.
        if k % 3 == 1 {
            wait(120);
            w.click(spot, 2, 0);
            wait(200);
            w.click(spot, 1, 0);
            did = since(&mut w, &done);
        }
        // (A merge: of the PRs the card named when it was read, and no other.)
        let read_all = |list: &str| list.split('#').skip(1).all(|n| n.trim_matches([',', ' ']).parse().is_ok_and(|n| read_prs.contains(&n)));
        let meant = |(card, said): &(String, String)| if id == "d3" || id == "d6" { (card == &id || card.contains('#')) && read_all(card) && read_all(said) } else { card == &id && said == &words };
        match did.as_slice() {
            [] => {
                told.nothing += 1;
                told.held += w.panel.read_with(w.cx, |p, _| p.still.told()).is_some() as usize;
            }
            list if list.iter().all(meant) => told.right += 1,
            list => {
                told.wrong += 1;
                told.lines.push(format!("{look:?} seed {seed}, {late:?} 150 ms before the press: meant {id} “{words}” {read_prs:?} (key {key}), did {list:?}"));
            }
        }
        if all {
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

fn replay(cx: &mut TestAppContext, look: Choice, at: Where) -> Told {
    let mut told = Told::default();
    // `REPLAY=<from>..<to>`: the rounds of a longer look (one is a test's).
    let range = std::env::var("REPLAY").ok().and_then(|r| r.split_once("..").and_then(|(a, b)| Some(a.parse().ok()?..b.parse().ok()?))).unwrap_or(0..1);
    for seed in range {
        round(cx, look, at, seed, &mut told);
    }
    for l in &told.lines {
        println!("  {l}");
    }
    println!(
        "{look:?} {at:?}: {} presses, moved {} (within the last 300 ms {}), did what was meant {}, something else {}, nothing {} (held back {}), moved on its card {} {:?}",
        told.presses,
        told.moved,
        told.moved_late,
        told.right,
        told.wrong,
        told.nothing,
        told.held,
        told.moved_there,
        told.by
    );
    told
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_panel(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Night, Where::Panel).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_window(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Night, Where::All).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_panel_as_before(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Before, Where::Panel).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_window_as_before(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Before, Where::All).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_space(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Night, Where::Space).wrong, 0);
}

#[gpui::test]
#[ignore = "a measurement, by the clock"]
fn a_press_does_what_was_aimed_at_in_the_space_as_before(cx: &mut TestAppContext) {
    assert_eq!(replay(cx, Choice::Before, Where::Space).wrong, 0);
}
