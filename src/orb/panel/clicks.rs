//! Real clicks on a drawn panel: what a double click on a card, or on its
//! row in the queue, does. Nothing leaves the test: `gh`, the socket and
//! the user's files are the test run's own (`config::state_dir`,
//! `prs::gh_bin`).

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::{Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, TestAppContext, VisualTestContext, px, size};
use gpui::prelude::*;
use serde_json::{Value, json};

use super::Panel;
use super::cli::TOLD;
use super::prchip::Step;
use crate::orb::look::{Choice, TESTS};

thread_local! {
    static HANG: Cell<u64> = const { Cell::new(0) };
}

/// The drawing under way takes this much longer, once (a window that hangs).
pub(super) fn hang() {
    let ms = HANG.take();
    if ms > 0 {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Longer than an answer has to stand still (`still::STOOD_MS`).
pub(super) const READ: u64 = 760;
/// Longer than two quick presses of a key lie apart (`KEY_GAP_MS`).
pub(super) const KEYS: u64 = 560;

/// Since `at` so much time went by that the question may count as read: this
/// machine stalled, and what the test is about can't be told.
pub(super) fn stalled(at: Instant) -> bool {
    let long = at.elapsed() >= Duration::from_millis(400);
    if long {
        eprintln!("[clicks] this machine stalled: not told");
    }
    long
}

pub(super) fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub(super) fn pr(n: u64, base: &str, checks: &str) -> Value {
    let failing: &[&str] = if checks == "failing" { &["lint"] } else { &[] };
    json!({ "repo": "acme/shop", "number": n, "base": base, "head_sha": format!("sha{n}"), "title": format!("Change {n}"), "state": "open", "mergeable": "mergeable",
        "checks": { "state": checks, "failing": failing } })
}

/// The merge card `m1` for PRs `prs`.
pub(super) fn merge(prs: &[u64]) -> Value {
    let refs: Vec<Value> = prs.iter().map(|n| json!({ "key": format!("acme/shop#{n}"), "repo": "acme/shop", "number": n, "base": "main", "title": format!("Change {n}"), "url": "", "checks": "pass", "note": "", "session": "t5" })).collect();
    let now = crate::history::now_ms();
    json!({ "id": "m1", "key": "merge:m1", "kind": "merge", "space": "shop", "sessions": [], "waiting": 0, "title": "Merge", "why": "merge", "options": [], "prs": refs,
        "first_ms": now - 60_000, "last_ms": now, "count": 1, "state": "open" })
}

/// A card that stands before it in the queue.
fn before_it() -> Value {
    question("d1")
}

pub(super) fn question(id: &str) -> Value {
    let now = crate::history::now_ms();
    json!({ "id": id, "key": format!("raise:{id}"), "kind": "choice", "space": "shop", "sessions": [], "waiting": 1, "title": "Which logo?", "why": "design",
        "options": [{ "label": "The blue one", "why": "", "pick": true }, { "label": "The red one", "why": "" }], "prs": [], "first_ms": now - 90_000, "last_ms": now, "count": 1, "state": "open" })
}

/// A card whose session waits at a dialog: question set `q-<id>`.
pub(super) fn asked(id: &str, kind: &str) -> Value {
    let mut d = question(id);
    d["kind"] = json!(kind);
    d["question_id"] = json!(format!("q-{id}"));
    d["options"] = json!([]);
    d
}

/// The dialog of `asked(id)`: `tabs` questions, each with the tower's two
/// answers and the session's own two (`multi`: to tick).
pub(super) fn set(id: &str, kind: &str, tabs: usize, multi: bool) -> Value {
    let tab = |t: usize| json!({ "title": format!("Part {t}"), "question": format!("Question {t}?"), "options": [{ "label": "One" }, { "label": "Two" }], "multi": multi, "allows_other": true });
    let recs = |t: usize| json!({ "tab": t, "options": [{ "label": "Yes", "why": "", "choice": 0 }, { "label": "No", "why": "", "choice": 1 }] });
    json!({ "id": format!("q-{id}"), "session": "t5", "name": "menu", "kind": kind, "title": "Which one?", "status": "open", "decision": "escalate", "submit_state": if tabs > 1 { "answering" } else { "single" },
        "tabs": (0..tabs).map(tab).collect::<Vec<_>>(), "recommendations": (0..tabs).map(recs).collect::<Vec<_>>(), "exact": true, "at_ms": 1 })
}

pub(super) struct Win<'a> {
    pub(super) panel: Entity<Panel>,
    dir: std::path::PathBuf,
    pub(super) look: Choice,
    pub(super) cx: &'a mut VisualTestContext,
}

impl Drop for Win<'_> {
    fn drop(&mut self) {
        TESTS.set(None);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Win<'_> {
    /// The small panel (or the full window) in `look`, on a state of its own.
    pub(super) fn open<'a>(cx: &'a mut TestAppContext, name: &str, look: Choice, full: bool, cards: Vec<Value>, prs: Vec<Value>) -> Win<'a> {
        TESTS.set(Some(look));
        // One of its own: the tests run side by side.
        static NTH: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("tower-clicks-{name}-{}-{}", std::process::id(), NTH.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, cards, prs);
        // (No words left by the window before.)
        let _ = std::fs::remove_file(crate::unsent::path());
        cx.update(gpui_kit::init);
        let (d, mut made) = (dir.clone(), None);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let tower = cx.new(|_| crate::orb::Tower::new(&d));
            let panel = cx.new(|cx| if full { Panel::full(tower, false, window, cx) } else { Panel::new(tower, true, window, cx) });
            made = Some(panel.clone());
            gpui_kit::base::Root::new(panel, window, cx)
        });
        if !full {
            cx.simulate_resize(size(px(super::W), px(super::H)));
        }
        let mut w = Win { panel: made.unwrap(), dir, look, cx };
        w.draw();
        w
    }

    pub(super) fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| drop(window.draw(cx)));
    }

    /// Number key 1.
    pub(super) fn key_1(&mut self) {
        self.number(1);
    }

    /// Number key `n`, with nothing typed in the field at the bottom.
    pub(super) fn number(&mut self, n: usize) {
        self.key(&n.to_string());
    }

    /// A key, with nothing typed in the field at the bottom: another test's window may
    /// have left its draft there (one run, one data folder), and with words in
    /// it a number is typed, not an answer.
    pub(super) fn key(&mut self, key: &str) {
        let text = self.panel.read_with(self.cx, |p, _| p.text.clone());
        self.cx.update(|window, cx| text.update(cx, |t, cx| t.set_value("", window, cx)));
        self.draw();
        self.cx.simulate_keystrokes(key);
        self.draw();
    }

    pub(super) fn at(&mut self, id: &str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(Box::leak(id.to_string().into_boxed_str()))
    }

    pub(super) fn place(&mut self, id: &str) -> Point<Pixels> {
        self.at(id).unwrap_or_else(|| panic!("{id} isn't drawn")).center()
    }

    /// Where the merge card's first button is.
    pub(super) fn button(&mut self) -> Point<Pixels> {
        self.place(if self.look == Choice::Before { "merge-m1-0" } else { "answer-m1-0" })
    }

    /// A click, the `count`th of a quick series as macOS counts them; the
    /// drawing after it hangs for `hang` ms.
    pub(super) fn click(&mut self, position: Point<Pixels>, count: usize, hang: u64) {
        let modifiers = Modifiers::default();
        self.cx.simulate_mouse_move(position, None, modifiers);
        self.cx.simulate_event(MouseDownEvent { position, modifiers, button: MouseButton::Left, click_count: count, first_mouse: false });
        HANG.set(hang);
        self.cx.simulate_event(MouseUpEvent { position, modifiers, button: MouseButton::Left, click_count: count });
        self.draw();
    }

    pub(super) fn step(&mut self, n: u64) -> Step {
        let k = format!("acme/shop#{n}");
        self.panel.read_with(self.cx, |p, cx| p.tower.read(cx).acts.steps.get(&k).cloned().unwrap_or_default())
    }

    /// A question of `n`'s is open since earlier.
    fn left_open(&mut self, n: u64, step: Step) {
        let t = self.panel.read_with(self.cx, |p, _| p.tower.clone());
        t.update(self.cx, |t, cx| {
            t.acts.steps.insert(format!("acme/shop#{n}"), step);
            cx.notify();
        });
        self.draw();
    }

    /// The PRs that the first button of the open merge card merges (as before: once it is confirmed), by number.
    pub(super) fn about(&mut self) -> Vec<u64> {
        use super::prchip::MergeAct::*;
        let before = self.look == Choice::Before;
        let keys = self.panel.update(self.cx, |p, cx| {
            let Some(d) = p.drawn_card(cx).filter(|d| d.kind == crate::orb::model::Kind::Merge) else { return vec![] };
            let act = if before {
                p.merge_acts(&d, cx).into_iter().next().map(|a| a.2)
            } else {
                p.card_answers(&d, cx).into_iter().next().and_then(|a| if let super::card::Press::Merge(act) = a.press { Some(act) } else { None })
            };
            match act {
                Some(GoAll(keys)) => keys,
                // (It asks about all of them next.)
                Some(Start(_)) => p.merge_lines(&d, cx).into_iter().filter(|l| l.clean()).map(|l| l.key).collect(),
                Some(Ask(k) | Go(k, _)) => vec![k],
                _ => vec![],
            }
        });
        keys.iter().filter_map(|k| k.rsplit('#').next()?.parse().ok()).collect()
    }

    /// A merge was sent off: in the new card on its way (Undo takes it back),
    /// in "As before" asked of `gh` or the tower, which aren't there.
    pub(super) fn merges(&mut self) -> bool {
        self.panel.read_with(self.cx, |p, cx| {
            let acts = &p.tower.read(cx).acts;
            acts.sent.contains("m1") || acts.steps.values().any(|s| matches!(s, Step::Merging | Step::Failed(_)))
        })
    }

    /// Card `id` was answered: its answer is on its way (the new card); in
    /// "As before" it was sent to a tower that isn't there, which it says.
    pub(super) fn answered(&mut self, id: &str) -> bool {
        let q = format!("q-{id}");
        self.panel.read_with(self.cx, |p, cx| {
            let sent = &p.tower.read(cx).acts.sent;
            sent.contains(id) || sent.contains(&q) || p.status.as_ref().is_some_and(|(ok, _)| !ok) || p.asks.seen(&q).1
        })
    }

    /// The question of `id`'s set that shows, and what is chosen for each.
    fn at_question(&mut self, id: &str) -> (usize, String) {
        let q = format!("q-{id}");
        let (step, _, chosen) = self.panel.read_with(self.cx, |p, _| p.asks.seen(&q));
        (step, chosen)
    }

    /// Card `id` was put away, by its x.
    fn put_away(&mut self, id: &str) -> bool {
        self.panel.read_with(self.cx, |p, cx| p.tower.read(cx).acts.dismissed.contains(id))
    }

    /// The first answer of card `id`, as its look draws it.
    pub(super) fn answer(&mut self, id: &str) -> Point<Pixels> {
        let names = [format!("answer-{id}-0"), format!("act-{id}-0"), format!("pick-q-{id}-0-0")];
        let drawn = names.iter().find_map(|n| self.at(n));
        drawn.unwrap_or_else(|| panic!("no answer of {id} is drawn")).center()
    }

    /// `state.json` and `prs.json` changed.
    pub(super) fn now_has(&mut self, cards: Vec<Value>, prs: Vec<Value>) {
        write(&self.dir, cards, prs);
        self.read_again();
    }

    /// The whole of `state.json`, and `prs.json`, changed.
    pub(super) fn has(&mut self, state: Value, prs: &[Value]) {
        std::fs::write(self.dir.join("state.json"), state.to_string()).unwrap();
        std::fs::write(self.dir.join("prs.json"), json!({ "prs": prs }).to_string()).unwrap();
        self.read_again();
    }

    /// `cards` are the queue from now on: what `look` finds after the very first drawing of them. (Any other way it is drawn twice.)
    pub(super) fn first_drawn<R>(&mut self, cards: Vec<Value>, look: impl FnOnce(&Panel) -> R) -> R {
        write(&self.dir, cards, vec![]);
        let (panel, t) = (self.panel.clone(), self.panel.read_with(self.cx, |p, _| p.tower.clone()));
        t.update(self.cx, |t, _| {
            t.read();
        });
        self.cx.update(|window, cx| {
            drop(window.draw(cx));
            look(panel.read(cx))
        })
    }

    pub(super) fn read_again(&mut self) {
        let t = self.panel.read_with(self.cx, |p, _| p.tower.clone());
        t.update(self.cx, |t, cx| {
            t.read();
            cx.notify();
        });
        self.draw();
    }
}

/// Every asked card's dialog has one question to answer; `write_sets` for more.
fn write(dir: &std::path::Path, cards: Vec<Value>, prs: Vec<Value>) {
    let sets = cards.iter().filter(|c| c["question_id"].is_string()).map(|c| set(c["id"].as_str().unwrap(), if c["kind"] == "permission" { "claude-permission" } else { "claude-ask" }, 1, false)).collect();
    write_sets(dir, cards, sets, prs);
}

/// Merge card `d` as the tower writes it for `prs`: its title, and an answer for each PR with what it says of it.
fn as_written(mut d: Value, prs: &[Value]) -> Value {
    if d["kind"] != "merge" || d["title"] != "Merge" {
        return d;
    }
    let of = |r: &Value| match prs.iter().find(|p| p["number"] == r["number"]) {
        Some(p) => crate::decisions::PrRef { session: r["session"].as_str().unwrap_or("").into(), ..crate::decisions::PrRef::of(&serde_json::from_value(p.clone()).unwrap()) },
        None => serde_json::from_value(r.clone()).unwrap(),
    };
    let mut refs: Vec<_> = d["prs"].as_array().unwrap().iter().map(of).collect();
    refs.sort_by_key(|r| (crate::prs::is_prod(&r.base), r.number));
    let (title, options) = crate::decisions::merge_card(&refs);
    (d["title"], d["title_full"], d["prs"]) = (json!(title), json!(title), json!(refs));
    d["options"] = options.iter().map(|o| json!({ "label": o.label, "why": o.why, "pick": o.pick })).collect();
    d
}

fn write_sets(dir: &std::path::Path, cards: Vec<Value>, sets: Vec<Value>, prs: Vec<Value>) {
    let cards: Vec<Value> = cards.into_iter().map(|c| as_written(c, &prs)).collect();
    std::fs::write(dir.join("state.json"), json!({ "running": true, "decisions": cards, "questions": sets }).to_string()).unwrap();
    std::fs::write(dir.join("prs.json"), json!({ "prs": prs }).to_string()).unwrap();
}

/// To the last question of a failing PR into main, by quick clicks.
fn quick_clicks(cx: &mut TestAppContext, look: Choice, full: bool) {
    let mut w = Win::open(cx, if full { "quick-full" } else { "quick" }, look, full, vec![merge(&[57])], vec![pr(57, "main", "failing")]);
    wait(READ);
    let at = Instant::now();
    for n in 1..=4 {
        // Where the button is now, also when it moved a little: the worst case.
        let b = w.button();
        w.click(b, n, 0);
        assert!(!w.merges(), "{look:?}: quick click {n} merged it");
        wait(20);
    }
    // Enter does nothing on it, nor the number key right behind the click.
    w.cx.simulate_keystrokes("enter");
    w.key_1();
    if stalled(at) {
        return;
    }
    assert!(!w.merges(), "{look:?}: a key right behind the clicks merged it");
    // Never dead: read, each question takes its click.
    for _ in 0..3 {
        if !w.merges() {
            wait(READ);
            let b = w.button();
            w.click(b, 1, 0);
        }
    }
    assert!(w.merges(), "{look:?}: its button is dead");
}

#[gpui::test]
fn quick_clicks_on_a_failing_pr_merge_nothing(cx: &mut TestAppContext) {
    quick_clicks(cx, Choice::Night, false);
}

#[gpui::test]
fn quick_clicks_merge_nothing_in_the_full_window(cx: &mut TestAppContext) {
    quick_clicks(cx, Choice::Night, true);
}

#[gpui::test]
fn quick_clicks_merge_nothing_as_before(cx: &mut TestAppContext) {
    quick_clicks(cx, Choice::Before, false);
}

/// The second click of a double click on the card's row in the queue: the
/// first opened the card, and its button came under the pointer.
fn row_twice(cx: &mut TestAppContext, look: Choice, full: bool, base: &str, checks: &str, left_open: Option<Step>) {
    let mut w = Win::open(cx, if full { "row-full" } else { "row" }, look, full, vec![before_it(), merge(&[57, 58])], vec![pr(57, base, checks), pr(58, base, checks)]);
    if let Some(step) = left_open {
        w.left_open(57, step);
    }
    wait(READ);
    let row = w.place("queue-m1");
    let at = Instant::now();
    w.click(row, 1, 0);
    let b = w.button();
    // As the second click of the series, and as one of its own (a slower one).
    for n in [2, 1] {
        w.click(b, n, 0);
        if n == 1 && stalled(at) {
            return;
        }
        assert!(!w.merges(), "{look:?}: click {n} right behind the row's merged it");
    }
    wait(READ);
    let b = w.button();
    w.click(b, 1, 0);
    assert!(w.merges(), "{look:?}: its button is dead");
}

#[gpui::test]
fn a_double_click_on_its_row_merges_nothing_into_dev(cx: &mut TestAppContext) {
    row_twice(cx, Choice::Night, false, "dev", "passing", None);
}

#[gpui::test]
fn a_double_click_on_its_row_merges_nothing_in_the_full_window(cx: &mut TestAppContext) {
    row_twice(cx, Choice::Night, true, "dev", "passing", None);
}

#[gpui::test]
fn a_double_click_on_its_row_answers_no_question_left_open(cx: &mut TestAppContext) {
    row_twice(cx, Choice::Night, false, "main", "failing", Some(Step::Confirm));
}

#[gpui::test]
fn a_double_click_on_its_row_answers_no_question_left_open_as_before(cx: &mut TestAppContext) {
    row_twice(cx, Choice::Before, false, "main", "failing", Some(Step::Override));
}

/// Two lines in the message field leave the list less room, and a card's
/// button may be below its end: a press there is the field's. With half of
/// the button scrolled into view, a press on that half goes in.
#[gpui::test]
fn a_button_half_in_view_takes_a_press_where_it_shows(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "strip", Choice::Before, false, vec![before_it(), merge(&[57, 58])], vec![pr(57, "main", "failing"), pr(58, "main", "failing")]);
    w.left_open(57, Step::Override);
    let text = w.panel.read_with(w.cx, |p, _| p.text.clone());
    w.cx.update(|window, cx| text.update(cx, |t, cx| t.set_value("one\ntwo", window, cx)));
    w.draw();
    wait(READ);
    let row = w.place("queue-m1");
    w.click(row, 1, 0);
    wait(READ);
    let b = w.button();
    w.click(b, 1, 0);
    assert!(!w.merges(), "that press was on the message field");
    let position = gpui::point(b.x, px(300.0));
    w.cx.simulate_event(gpui::ScrollEvent { position, delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-25.0))), ..Default::default() });
    w.draw();
    wait(READ);
    let b = w.at("merge-m1-0").expect("its button");
    w.click(gpui::point(b.center().x, b.origin.y + px(8.0)), 1, 0);
    assert!(w.merges(), "what is in view of it is dead");
}

/// The window hangs while it draws the next question; the second click waits
/// meanwhile, and comes when the question has been there for long.
fn hung(cx: &mut TestAppContext, look: Choice, step: Option<Step>) {
    let mut w = Win::open(cx, "hung", look, false, vec![merge(&[57])], vec![pr(57, "main", "failing")]);
    if let Some(step) = step {
        w.left_open(57, step);
    }
    wait(READ);
    let b = w.button();
    w.click(b, 1, READ);
    assert!(!w.merges());
    let b = w.button();
    w.click(b, 2, 0);
    assert!(!w.merges(), "{look:?}: merged by a double click while the window hung");
}

#[gpui::test]
fn a_double_click_merges_nothing_when_the_window_hangs(cx: &mut TestAppContext) {
    hung(cx, Choice::Night, None);
}

#[gpui::test]
fn a_double_click_merges_nothing_when_the_window_hangs_as_before(cx: &mut TestAppContext) {
    hung(cx, Choice::Before, Some(Step::Confirm));
}

/// #58's checks pass while "Confirm: merge #57" stands there: the button goes
/// on saying that, and a click right then is for #57 alone.
#[gpui::test]
fn a_yes_to_one_never_merges_another_as_before(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "grew", Choice::Before, false, vec![merge(&[57, 58])], vec![pr(57, "dev", "passing"), pr(58, "main", "failing")]);
    wait(READ);
    let b = w.button();
    w.click(b, 1, 0);
    assert_eq!(w.step(57), Step::Confirm);
    wait(READ);
    w.now_has(vec![merge(&[57, 58])], vec![pr(57, "dev", "passing"), pr(58, "main", "passing")]);
    let b = w.button();
    w.click(b, 1, 0);
    assert!(!matches!(w.step(58), Step::Merging | Step::Failed(_)), "it merges #58 too, which nobody had read");
    assert!(matches!(w.step(57), Step::Merging | Step::Failed(_)), "its button is dead");
}

/// Every card is as careful as a merge's: a question, a permission, a
/// session's dialog; in "As before" too.
fn row_of_a_question_twice(cx: &mut TestAppContext, look: Choice, full: bool, card: fn(&str) -> Value) {
    let mut w = Win::open(cx, "question", look, full, vec![question("d1"), card("d2")], vec![]);
    wait(READ);
    let row = w.place("queue-d2");
    let at = Instant::now();
    w.click(row, 1, 0);
    let b = w.answer("d2");
    for n in [2, 1] {
        w.click(b, n, 0);
        if n == 1 && stalled(at) {
            return;
        }
        assert!(!w.answered("d2"), "{look:?}: click {n} right behind the row's answered it");
    }
    wait(READ);
    let b = w.answer("d2");
    w.click(b, 1, 0);
    assert!(w.answered("d2"), "{look:?}: its answer is dead");
}

#[gpui::test]
fn a_double_click_on_a_questions_row_answers_nothing(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, Choice::Night, false, question);
}

#[gpui::test]
fn a_double_click_on_a_questions_row_answers_nothing_in_the_full_window(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, Choice::Night, true, question);
}

#[gpui::test]
fn a_double_click_on_a_questions_row_answers_nothing_as_before(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, Choice::Before, false, question);
}

#[gpui::test]
fn a_double_click_on_a_permissions_row_answers_nothing_as_before(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, Choice::Before, false, |id| asked(id, "permission"));
}

#[gpui::test]
fn a_double_click_on_a_dialogs_row_answers_nothing_as_before(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, Choice::Before, true, |id| asked(id, "choice"));
}

#[gpui::test]
fn one_double_click_answers_one_card_when_the_window_hangs(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "one", Choice::Night, false, vec![question("d1"), question("d2")], vec![]);
    wait(READ);
    let b = w.place("answer-d1-0");
    w.click(b, 1, READ);
    let next = w.place("answer-d2-0");
    w.click(next, 2, 0);
    assert_eq!((w.answered("d1"), w.answered("d2")), (true, false));
}

/// The same double click late, on a card picked from the queue.
#[gpui::test]
fn a_double_click_answers_nothing_when_the_window_hangs_as_before(cx: &mut TestAppContext) {
    for card in [question as fn(&str) -> Value, |id| asked(id, "permission")] {
        let mut w = Win::open(cx, "late", Choice::Before, false, vec![question("d1"), card("d2")], vec![]);
        wait(READ);
        let row = w.place("queue-d2");
        w.click(row, 1, READ);
        let b = w.answer("d2");
        w.click(b, 2, 0);
        assert!(!w.answered("d2"));
    }
}

/// Several questions in one dialog: a double click on the first's answer
/// leaves the second for reading, and one on the last's doesn't submit.
#[gpui::test]
fn a_double_click_answers_one_question_of_several_as_before(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "several", Choice::Before, false, vec![asked("d1", "choice")], vec![]);
    write_sets(&w.dir, vec![asked("d1", "choice")], vec![set("d1", "claude-ask", 2, false)], vec![]);
    w.read_again();
    for step in 0..2 {
        wait(READ);
        let at = Instant::now();
        let b = w.place(["pick-q-d1-0-0", "pick-q-d1-1-0"][step]);
        w.click(b, 1, 0);
        let now = w.at_question("d1");
        assert_eq!(now.0, step + 1, "its answer is dead");
        for n in [2, 1] {
            let next = w.place(["pick-q-d1-1-0", "submit-q-d1"][step]);
            w.click(next, n, 0);
            if n == 1 && stalled(at) {
                return;
            }
            assert_eq!(w.at_question("d1"), now, "click {n} answered the next question too");
            assert!(!w.answered("d1"), "click {n} submitted them");
        }
    }
    wait(READ);
    let b = w.place("submit-q-d1");
    w.click(b, 1, 0);
    assert!(w.answered("d1"), "Submit is dead");
}

/// Ticks go on one after the other, however quick.
#[gpui::test]
fn quick_ticks_all_count_as_before(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "ticks", Choice::Before, false, vec![asked("d1", "choice")], vec![]);
    write_sets(&w.dir, vec![asked("d1", "choice")], vec![set("d1", "claude-ask", 1, true)], vec![]);
    w.read_again();
    wait(READ);
    for (n, id) in [(1, "own-q-d1-0-0"), (2, "own-q-d1-0-1")] {
        let b = w.place(id);
        w.click(b, n, 0);
    }
    assert!(w.at_question("d1").1.contains("[0, 1]"), "{:?}", w.at_question("d1"));
    assert!(!w.answered("d1"));
}

/// The x of the next card comes up where the last one's was: a double click
/// puts one card away, not one nobody read.
#[gpui::test]
fn a_double_click_on_the_x_puts_one_card_away(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        for full in [false, true] {
            let mut w = Win::open(cx, "x", look, full, vec![question("d1"), question("d2"), question("d3")], vec![]);
            wait(READ);
            let x = w.place("dismiss-d1");
            let at = Instant::now();
            w.click(x, 1, 0);
            assert!(w.put_away("d1"), "{look:?}: its x is dead");
            assert_eq!(w.place("dismiss-d2"), x, "{look:?}: the next one's x is in its place");
            for n in [2, 1] {
                w.click(x, n, 0);
                if n == 1 && stalled(at) {
                    break;
                }
                assert!(!w.put_away("d2"), "{look:?}, full {full}: click {n} put the next one away, unread");
            }
            wait(READ);
            w.click(x, 1, 0);
            assert!(w.put_away("d2"), "{look:?}: its x is dead");
        }
    }
}

/// Never dead: read, a card takes its number key, and its words right after
/// they were typed.
#[gpui::test]
fn number_keys_and_typed_words_still_answer_as_before(cx: &mut TestAppContext) {
    let cards = [question as fn(&str) -> Value, |id| asked(id, "permission"), |id| asked(id, "choice")];
    for (i, card) in cards.into_iter().enumerate() {
        {
            let mut w = Win::open(cx, "key", Choice::Before, false, vec![card("d1")], vec![]);
            wait(READ);
            w.key_1();
            assert!(w.answered("d1"), "card {i}: its key 1 is dead");
        }
        // (Its own card: what is typed for one is kept in the run's data folder.)
        let mut w = Win::open(cx, "words", Choice::Before, false, vec![card("d9")], vec![]);
        wait(READ);
        let field = if i == 0 { "d9" } else { "q-d9" };
        let p = w.panel.clone();
        w.cx.update(|window, cx| p.update(cx, |p, cx| p.keys_open(field, window, cx)));
        w.draw();
        w.cx.simulate_input("the green one");
        w.draw();
        let send = w.place(if i == 0 { "send-d9" } else { "next-q-d9" });
        w.click(send, 1, 0);
        assert!(w.answered("d9"), "card {i}: its Answer is dead right after typing");
    }
    let mut w = Win::open(cx, "key", Choice::Before, false, vec![merge(&[57])], vec![pr(57, "dev", "passing")]);
    for _ in 0..2 {
        wait(READ);
        w.key_1();
    }
    assert!(w.merges(), "a merge's key 1 is dead");
}

// The same outside the card: a second click never does what the first one only asked about, nor the same to what comes next.

/// Clicks `id`; then, as the second click of the same double one, whatever stands there now.
fn double(w: &mut Win, id: &str) -> Point<Pixels> {
    let p = w.place(id);
    w.click(p, 1, 0);
    w.click(p, 2, 0);
    p
}

/// Page `to` of the full window, all of it in view.
fn go(w: &mut Win, to: crate::orb::nav::Scope) {
    w.cx.simulate_resize(size(px(1400.0), px(4000.0)));
    w.panel.clone().update(w.cx, |p, cx| p.nav_to(to, cx));
    w.draw();
    w.draw();
}

/// The cards whose answer can still be taken back.
fn on_their_way(w: &mut Win) -> Vec<String> {
    let mut v: Vec<String> = w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.leaving_ids()).into_iter().collect();
    v.sort();
    v
}

/// "Always" goes, and Undo moves into its place.
#[gpui::test]
fn a_double_click_on_always_doesnt_take_the_answer_back(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "always", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        wait(READ);
        let a = w.answer("d1");
        w.click(a, 1, 0);
        double(&mut w, "rule-d1");
        assert!(w.at("rule-d1").is_none(), "full {full}: Always is dead");
        assert_eq!(on_their_way(&mut w), ["d1"], "full {full}: its rule is asked for, and the answer taken back");
    }
}

/// The Undo of the answer before it comes up in the same place.
#[gpui::test]
fn a_double_click_on_undo_takes_one_answer_back(cx: &mut TestAppContext) {
    let mut second = question("d2");
    second["kind"] = json!("permission");
    let mut w = Win::open(cx, "undo", Choice::Night, false, vec![question("d1"), second, question("d3")], vec![]);
    for id in ["d1", "d2"] {
        wait(READ);
        let a = w.answer(id);
        w.click(a, 1, 0);
    }
    double(&mut w, "take-back-d2");
    assert_eq!(on_their_way(&mut w), ["d1"]);
}

#[gpui::test]
fn a_double_click_on_a_projects_remove_only_asks(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "project", Choice::Night, true, vec![], vec![]);
    go(&mut w, crate::orb::nav::Scope::Projects);
    w.panel.clone().update(w.cx, |p, cx| {
        p.full.as_mut().unwrap().launch.has_setups(&["one", "two"]);
        cx.notify();
    });
    w.draw();
    double(&mut w, "project-remove-0");
    assert!(w.at("project-remove-yes-0").is_some(), "it was removed, unasked");
    wait(READ);
    let yes = w.place("project-remove-yes-0");
    w.click(yes, 1, 0);
    assert!(w.at("project-remove-yes-0").is_none(), "its yes is dead");
}

/// The tests that write the paired phones, one at a time.
static PHONES: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[gpui::test]
fn a_double_click_on_a_phones_remove_only_asks(cx: &mut TestAppContext) {
    use crate::daemon::lan::auth::Devices;
    // (One file for the whole run.)
    let _alone = PHONES.lock().unwrap_or_else(|e| e.into_inner());
    let path = Devices::path();
    assert!(path.starts_with(std::env::temp_dir()), "not this run's own devices");
    let mut d = Devices::default();
    d.add("A phone", 1);
    d.save_to(&path).unwrap();
    let there = || Devices::load_from(&path).unwrap().devices.len();
    let mut w = Win::open(cx, "phone", Choice::Night, true, vec![], vec![]);
    go(&mut w, crate::orb::nav::Scope::Phone);
    let p = double(&mut w, &format!("revoke-{}", d.devices[0].id));
    assert_eq!(there(), 1, "it was removed, unasked");
    wait(READ);
    w.click(p, 1, 0);
    assert_eq!(there(), 0, "\"Remove it?\" is dead");
}

fn rules_named(start: &str) -> usize {
    crate::behaviors::Store::open().list().iter().filter(|b| b.title.starts_with(start)).count()
}

fn add_rule(title: &str) {
    crate::behaviors::apply(crate::behaviors::Op::Add { title: title.into(), category: "Voice".into(), summary: "s".into(), text: "t".into() }, "user").unwrap();
}

/// The page of the rules, rule `title` open (none by that name: the list).
fn rules_page<'a>(cx: &'a mut TestAppContext, title: &str) -> Win<'a> {
    let mut w = Win::open(cx, "rules", Choice::Night, true, vec![], vec![]);
    go(&mut w, crate::orb::nav::Scope::Behaviors);
    w.panel.clone().update(w.cx, |p, cx| {
        p.behaviors.want(title);
        p.behaviors_tick(cx);
    });
    w.draw();
    w
}

/// Whoever changes the run's one list of rules.
static RULES: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[gpui::test]
fn a_double_click_on_a_rules_delete_only_asks_and_on_undo_undoes_one(cx: &mut TestAppContext) {
    let _alone = RULES.lock().unwrap_or_else(|e| e.into_inner());
    add_rule("Click rule");
    {
        let mut w = rules_page(cx, "Click rule");
        let p = double(&mut w, "behavior-delete");
        assert_eq!(rules_named("Click rule"), 1, "it was deleted, unasked");
        wait(READ);
        w.click(p, 1, 0);
        assert_eq!(rules_named("Click rule"), 0, "\"Delete it?\" is dead");
    }
    // The Undo above the list, and the one on a rule's own page.
    for (page, undo) in [("none", "behaviors-undo"), ("Click undo 0", "behavior-undo")] {
        for n in 0..3 {
            add_rule(&format!("Click undo {n}"));
        }
        let mut w = rules_page(cx, page);
        double(&mut w, undo);
        assert_eq!(rules_named("Click undo"), 2, "{undo}");
        drop(w);
        for _ in 0..2 {
            crate::behaviors::apply(crate::behaviors::Op::Undo, "user").unwrap();
        }
    }
}

/// From now on the tower says `said` to whatever it is told; what it was told before is gone.
fn tower_says(said: Result<&str, &str>) {
    TOLD.set((vec![], Some(said.map(String::from).map_err(String::from))));
}

fn told() -> Vec<String> {
    TOLD.with_borrow(|(told, _)| told.clone())
}

/// A click of its own (not the second of a double one) on what the tower's
/// "no" has only just put at `p`: nothing more is sent than `sent`, and it says so there.
fn hasty(w: &mut Win, p: Point<Pixels>, sent: &[&str]) {
    let at = Instant::now();
    w.click(p, 1, 0);
    if !stalled(at) {
        assert_eq!(told(), sent, "the click after it went through");
        assert!(w.at("not-sent").is_some(), "it isn't said");
    }
}

/// The tower won't undo it, work would be lost: "Undo" becomes "Undo anyway" on the spot.
#[gpui::test]
fn a_double_click_on_undo_doesnt_undo_it_anyway(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "act", Choice::Night, true, vec![], vec![]);
    std::fs::write(w.dir.join("state.json"), json!({ "running": true, "decisions": [], "questions": [], "acts": [{ "id": "a1", "line": "Opened shop.", "state": "open", "undo": { "possible": true } }] }).to_string()).unwrap();
    w.read_again();
    let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
    t.update(w.cx, |t, cx| {
        t.nav.say(crate::orb::nav::Scope::All, "Opened shop.".into());
        t.nav.receipt_of(Some("a1".into()));
        cx.notify();
    });
    w.draw();
    tower_says(Err("tower undo: not undone: shop has work in it. Undo it anyway with --force"));
    let p = double(&mut w, "undo-a1");
    assert_eq!(told(), ["undo a1 --json"]);
    hasty(&mut w, p, &["undo a1 --json"]);
    wait(READ);
    w.click(p, 1, 0);
    assert_eq!(told().last().unwrap(), "undo a1 --json --force", "\"Undo anyway\" is dead");
}

/// The same for a space: "Resolve and close" becomes "Close anyway".
#[gpui::test]
fn a_double_click_on_resolve_doesnt_close_it_anyway(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "resolve", Choice::Night, true, vec![], vec![]);
    space_page(&mut w);
    tower_says(Ok("{}"));
    w.panel.clone().update(w.cx, |p, cx| p.resolve_from_start("shop", cx));
    w.draw();
    tower_says(Err("tower space: a session there works: --force closes it"));
    // (What it would end came up only just now.)
    let b = w.place("resolve-go");
    hasty(&mut w, b, &[]);
    wait(READ);
    // Its lower edge: the refusal, said above it, moves it down a little.
    let b = w.at("resolve-go").unwrap();
    let p = Point { x: b.center().x, y: b.bottom() - px(1.0) };
    w.click(p, 1, 0);
    assert!(w.at("resolve-go").unwrap().contains(&p), "\"Close anyway\" no longer comes up in its place: this test shows nothing");
    w.click(p, 2, 0);
    assert_eq!(told(), ["space resolve shop"]);
    hasty(&mut w, p, &["space resolve shop"]);
    wait(READ);
    w.click(p, 1, 0);
    assert_eq!(told().last().unwrap(), "space resolve shop --force", "\"Close anyway\" is dead");
}

/// The tower's "no" comes a while after the press: what it says pushes the
/// card under the box down, not "Close anyway" up to where the pointer is.
#[gpui::test]
fn close_anyway_doesnt_come_up_under_the_pointer(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "late-no", Choice::Night, true, (1..14).map(|n| question(&format!("d{n}"))).collect(), vec![]);
    space_page(&mut w);
    w.cx.simulate_resize(size(px(960.0), px(620.0)));
    w.draw();
    assert!(w.at("resolve-go").is_none());
    tower_says(Ok("{}"));
    w.panel.clone().update(w.cx, |p, cx| p.resolve_from_start("shop", cx));
    w.draw();
    let p = w.place("resolve-go");
    w.cx.simulate_mouse_move(p, None, Modifiers::default());
    w.draw();
    // (Longer than what moves counts as the user's own doing.)
    wait(READ);
    w.draw();
    let top = w.place("resolve-asks").y - w.at("resolve-asks").unwrap().size.height / 2.0;
    w.panel.clone().update(w.cx, |p, cx| {
        let why = "tower space: \"shop\" isn't closed: cart (t4) is working. Wait for it, or close it anyway with --force (its work in progress is cut off).";
        p.full.as_mut().unwrap().notes.insert("resolve:shop".into(), (false, why.into()));
        cx.notify();
    });
    w.draw();
    w.draw();
    assert!(w.at("resolve-said").is_some(), "it isn't said");
    assert!((w.at("resolve-asks").unwrap().origin.y - top).abs() < px(1.0), "the box went from where it was");
    assert!(!w.at("resolve-go").unwrap().contains(&p), "\"Close anyway\" came up under the pointer");
}

/// What the tower would end, or its "no", comes a while after the press. By then the pointer is at the
/// card under the box: that card stays, however much the box grows, and "Close anyway" isn't there.
#[gpui::test]
fn close_anyway_doesnt_come_up_over_an_answer(cx: &mut TestAppContext) {
    for (look, late_no) in [(Choice::Night, false), (Choice::Before, false), (Choice::Night, true)] {
        // (With eight sessions in its list the box grows by as much as "Close anyway" was above the answer.)
        for n in [1, 8] {
            let mut w = Win::open(cx, "late-list", look, true, (1..14).map(|n| question(&format!("d{n}"))).collect(), vec![]);
            space_page(&mut w);
            w.cx.simulate_resize(size(px(1200.0), px(700.0)));
            w.draw();
            tower_says(Ok("{}"));
            let ends = |n: i32| json!({ "ends": (1..=n).map(|i| json!({ "address": format!("t{i}"), "name": format!("api {i}"), "agent": true, "status": "working" })).collect::<Vec<_>>(), "herdr_space": "closed" });
            w.panel.clone().update(w.cx, |p, cx| p.asks_to_resolve("shop", late_no.then(|| ends(0)), cx));
            w.draw();
            wait(READ);
            w.draw();
            let was = w.answer("d1");
            w.cx.simulate_mouse_move(was, None, Modifiers::default());
            w.draw();
            let high = w.at("resolve-asks").unwrap().size.height;
            w.panel.clone().update(w.cx, |p, cx| {
                if late_no {
                    let who = (1..=n).map(|i| format!("cart {i} (t{i})")).collect::<Vec<_>>().join(", ");
                    let why = format!("tower space: \"shop\" isn't closed: {who} is working. Wait for it, or close it anyway with --force (its work in progress is cut off).");
                    p.full.as_mut().unwrap().notes.insert("resolve:shop".into(), (false, why));
                    cx.notify();
                } else {
                    p.asks_to_resolve("shop", Some(ends(n)), cx);
                }
            });
            w.draw();
            w.draw();
            assert!(w.at("resolve-asks").unwrap().size.height > high, "{look:?} {late_no} {n}: the box didn't grow");
            assert!((w.answer("d1").y - was.y).abs() < px(1.0), "{look:?} {late_no} {n}: the answer went from under the pointer");
            assert!(!w.at("resolve-go").unwrap().contains(&was), "{look:?} {late_no} {n}: \"Close anyway\" came up under the pointer");
        }
    }
}

/// The closing report's "Close anyway" comes up by itself, beside "Close this space".
#[gpui::test]
fn a_click_on_close_anyway_needs_its_time(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "closing", Choice::Night, true, vec![], vec![]);
    space_page(&mut w);
    let f = w.dir.join("state.json");
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    s["missions"] = json!([{ "name": "shop", "state": "ready", "report": "The shop is live." }]);
    std::fs::write(f, s.to_string()).unwrap();
    w.read_again();
    tower_says(Err("tower space: a session there works: --force closes it"));
    let close = w.place("space-close");
    w.click(close, 1, 0);
    assert_eq!(told(), ["space close shop"]);
    let p = w.place("space-close-anyway");
    hasty(&mut w, p, &["space close shop"]);
    wait(READ);
    w.click(p, 1, 0);
    assert_eq!(told().last().unwrap(), "space close shop --force", "\"Close anyway\" is dead");
}

/// "Stop" comes up where the merge was pressed, or near it: the click after that one stops nothing.
#[gpui::test]
fn a_click_on_stop_needs_its_time(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "stop", Choice::Night, false, vec![question("d1")], vec![pr(57, "dev", "passing")]);
    wait(READ);
    let mut going = merge(&[57]);
    going["state"] = json!("answering");
    let merges = json!([{ "id": "mc1", "card": "m1", "over": false, "links": [{ "key": "acme/shop#57", "number": 57, "line": "waiting for its checks", "step": { "step": "checks" } }] }]);
    let at = Instant::now();
    w.has(json!({ "running": true, "decisions": [question("d1"), going], "questions": [], "merges": merges }), &[pr(57, "dev", "passing")]);
    let p = w.place("stop-mc1");
    w.click(p, 1, 0);
    assert!(w.panel.read_with(w.cx, |p, _| p.still.told()) == Some(super::still::No::New) || stalled(at), "it was stopped");
    wait(READ);
    w.click(p, 1, 0);
    assert_eq!(w.panel.read_with(w.cx, |p, _| p.still.told()), None, "\"Stop\" is dead");
}

/// The bugs in line: the next one's Drop (or First) comes up in the same place.
#[gpui::test]
fn a_double_click_in_the_bug_line_moves_one_bug(cx: &mut TestAppContext) {
    for (button, how) in [("line-drop", "drop"), ("line-first", "bump")] {
        let mut w = Win::open(cx, "bugs", Choice::Night, true, vec![], vec![]);
        let line = |w: &mut Win, ids: &[&str]| {
            let queued: Vec<Value> = ids.iter().enumerate().map(|(i, id)| json!({ "place": i + 2, "id": id, "title": "The total is wrong", "space": "shop" })).collect();
            std::fs::write(w.dir.join("state.json"), json!({ "running": true, "decisions": [], "questions": [], "missions": { "spaces": [], "quiet": [], "closed_today": [], "findings": { "queued": queued } } }).to_string()).unwrap();
            w.read_again();
        };
        line(&mut w, &["f1", "f2", "f3"]);
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        t.update(w.cx, |t, cx| {
            t.acts.bodies.insert("fold:bugs".into());
            cx.notify();
        });
        w.cx.simulate_resize(size(px(1400.0), px(4000.0)));
        w.draw();
        tower_says(Ok(""));
        let p = w.place(&format!("{button}-f1"));
        w.click(p, 1, 0);
        line(&mut w, &["f2", "f3"]);
        assert_eq!(w.place(&format!("{button}-f2")), p, "the next one's is in its place");
        w.click(p, 2, 0);
        assert_eq!(told(), [format!("finding {how} f1")]);
        wait(READ);
        w.click(p, 1, 0);
        assert_eq!(told().last().unwrap(), &format!("finding {how} f2"), "{button} is dead");
    }
}

/// The next held card's button comes up in the same place.
#[gpui::test]
fn a_double_click_on_back_to_waiting_brings_one_back(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        let mut w = Win::open(cx, "held", look, true, vec![], vec![]);
        let held = |id: &str| {
            let mut d = question(id);
            d["hold"] = json!({ "reason": "", "by": "mac", "since_ms": 1 });
            d
        };
        std::fs::write(w.dir.join("state.json"), json!({ "running": true, "decisions": [], "decisions_held": [held("h1"), held("h2"), held("h3")], "questions": [] }).to_string()).unwrap();
        w.read_again();
        w.cx.simulate_resize(size(px(1400.0), px(4000.0)));
        w.draw();
        let p = double(&mut w, "unhold-h1");
        assert_eq!(w.place("unhold-h2"), p, "{look:?}: the next one's is in its place, still held");
        wait(READ);
        w.click(p, 1, 0);
        assert!(w.at("unhold-h2").is_none() && w.at("unhold-h3").is_some(), "{look:?}: the next one's is dead");
    }
}

/// Ticks made earlier, the card picked again by a double click on its row,
/// the window hanging: its Send, partly in the row's place by then, isn't pressed.
#[gpui::test]
fn a_late_second_click_doesnt_send_ticks(cx: &mut TestAppContext) {
    let mut own = set("d2", "claude-ask", 1, true);
    own["recommendations"] = json!([]);
    let mut w = Win::open(cx, "late-ticks", Choice::Night, false, vec![question("d1"), asked("d2", "choice")], vec![]);
    write_sets(&w.dir, vec![question("d1"), asked("d2", "choice")], vec![own], vec![]);
    w.read_again();
    let open = |w: &mut Win, id: &str| {
        wait(READ);
        let row = w.place(&format!("queue-{id}"));
        w.click(row, 1, 0);
    };
    open(&mut w, "d2");
    wait(READ);
    let tick = w.place("answer-d2-1");
    w.click(tick, 1, 0);
    let send = w.at("ticks-q-d2").unwrap();
    open(&mut w, "d1");
    let both = w.at("queue-d2").unwrap().intersect(&send);
    assert!(both.size.height > px(4.0), "its Send no longer comes up in the row's place: this test shows nothing");
    wait(READ);
    w.click(both.center(), 1, READ);
    assert_eq!(w.at("ticks-q-d2"), Some(send), "its Send isn't there");
    w.click(both.center(), 2, 0);
    assert!(!w.answered("d2"));
    wait(READ);
    w.click(both.center(), 1, 0);
    assert!(w.answered("d2"), "its Send is dead");
}

/// The state on file has the open space "shop" too.
fn with_space(w: &mut Win) {
    let f = w.dir.join("state.json");
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    s["missions"] = json!([{ "name": "shop", "state": "open" }]);
    std::fs::write(f, s.to_string()).unwrap();
    w.read_again();
}

/// The space's own page, which draws its cards too.
fn space_page(w: &mut Win) {
    with_space(w);
    let shop = crate::orb::nav::Scope::Space("shop".into());
    go(w, shop.clone());
    assert!(w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).nav.scope == shop), "another view shows");
}

/// Never dead: what ticks on in a card (Claude Code's countdown is in its
/// detail) doesn't make it a new one, in any view.
#[gpui::test]
fn a_card_whose_detail_ticks_on_takes_its_clicks(cx: &mut TestAppContext) {
    for (look, space, x) in [(Choice::Night, false, true), (Choice::Before, false, true), (Choice::Before, false, false), (Choice::Night, true, true), (Choice::Before, true, true), (Choice::Before, true, false)] {
        let mut w = Win::open(cx, "ticking", look, true, vec![asked("d1", "permission"), question("d2")], vec![]);
        if space {
            space_page(&mut w);
        }
        for left in (30..34).rev() {
            let mut s = set("d1", "claude-permission", 1, false);
            s["detail"] = json!(format!("⚠ Claude Code will automatically block this request in 1:{left}"));
            let mut d = asked("d1", "permission");
            d["detail"] = s["detail"].clone();
            d["last_ms"] = json!(crate::history::now_ms());
            write_sets(&w.dir, vec![d, question("d2")], vec![s], vec![]);
            with_space(&mut w);
            wait(200);
        }
        let id = if w.at("dismiss-q-d1").is_some() { "dismiss-q-d1" } else { "dismiss-d1" };
        let p = if x { w.place(id) } else { w.answer("d1") };
        w.click(p, 1, 0);
        assert!(if x { w.put_away("d1") } else { w.answered("d1") }, "{look:?}, space {space}, x {x}: dead while its detail ticks");
    }
}

/// On a space's own page as in the queue.
#[gpui::test]
fn a_double_click_on_the_x_puts_one_card_away_on_a_spaces_page(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        let mut w = Win::open(cx, "space-x", look, true, vec![question("d1"), question("d2")], vec![]);
        space_page(&mut w);
        wait(READ);
        let p = double(&mut w, "dismiss-d1");
        assert!(w.put_away("d1") && !w.put_away("d2"), "{look:?}");
        wait(READ);
        assert_eq!(w.place("dismiss-d2"), p);
        w.click(p, 1, 0);
        assert!(w.put_away("d2"), "{look:?}: its x is dead");
    }
}

/// Every look and window: the small panel and the full one, new and as before.
pub(super) const EVERY: [(Choice, bool); 4] = [(Choice::Night, false), (Choice::Night, true), (Choice::Before, false), (Choice::Before, true)];

/// The answer a card has only just put under the pointer takes no press:
/// nothing is sent, it says so there, and the next calm press goes in.
#[gpui::test]
fn what_has_only_just_come_up_takes_no_press_and_says_so(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "just", look, full, vec![question("d1"), question("d2")], vec![]);
        wait(READ);
        // d1 was settled on the phone: d2 stands in its place.
        let at = Instant::now();
        w.now_has(vec![question("d2")], vec![]);
        let spot = w.answer("d2");
        w.click(spot, 1, 0);
        if stalled(at) {
            continue;
        }
        assert!(!w.answered("d2"), "{look:?} {full}: a press right after it came up went in");
        assert!(w.panel.read_with(w.cx, |p, _| p.still.told()).is_some() && w.at("not-sent").is_some(), "{look:?} {full}: it doesn't say so");
        w.key_1();
        if stalled(at) {
            continue;
        }
        assert!(!w.answered("d2"), "{look:?} {full}: a number key right after it came up went in");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(w.answered("d2"), "{look:?} {full}: the calm press is dead");
        assert!(w.at("not-sent").is_none(), "{look:?} {full}: it is still said of an answer that went in");
    }
}

/// A text that comes late pushes the answers down: a press then does nothing until they stood still again.
#[gpui::test]
fn an_answer_that_moved_takes_no_press_until_it_stood_still(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "moved", look, full, vec![question("d1")], vec![]);
        wait(READ);
        let before = w.answer("d1");
        let mut late = question("d1");
        late["summary"] = json!("Both were drawn on Monday. The blue one is on the old site, the red one was asked for by two people who test it.");
        late["detail"] = late["summary"].clone();
        let at = Instant::now();
        w.now_has(vec![late], vec![]);
        let spot = w.answer("d1");
        assert!(spot.y - before.y > px(4.0), "{look:?} {full}: the test is about nothing, the answers stand where they did");
        w.click(spot, 1, 0);
        if stalled(at) {
            continue;
        }
        assert!(!w.answered("d1"), "{look:?} {full}: a press on an answer that had just moved went in");
        assert!(w.panel.read_with(w.cx, |p, _| p.still.told()).is_some(), "{look:?} {full}: it doesn't say so");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(w.answered("d1"), "{look:?} {full}: the calm press is dead");
    }
}

/// The card changes while the button is down: what stands there when it comes up isn't what was pressed.
#[gpui::test]
fn a_card_that_changes_under_a_held_button_takes_nothing(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "held", look, full, vec![question("d1")], vec![]);
        wait(READ);
        let position = w.answer("d1");
        let modifiers = Modifiers::default();
        w.cx.simulate_mouse_move(position, None, modifiers);
        w.cx.simulate_event(MouseDownEvent { position, modifiers, button: MouseButton::Left, click_count: 1, first_mouse: false });
        let mut other = question("d1");
        other["options"] = json!([{ "label": "Delete both", "why": "", "pick": true }, { "label": "Keep both", "why": "" }]);
        w.now_has(vec![other], vec![]);
        // Held for as long as an answer has to stand.
        wait(READ);
        w.draw();
        w.cx.simulate_event(MouseUpEvent { position, modifiers, button: MouseButton::Left, click_count: 1 });
        w.draw();
        assert!(!w.answered("d1"), "{look:?} {full}: an answer nobody pressed went in");
    }
}

/// A merge goes by the same rule: one that has just come up isn't confirmed.
#[gpui::test]
fn a_merge_that_has_only_just_come_up_isnt_pressed(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "justmerge", look, full, vec![question("d1"), merge(&[57])], vec![pr(57, "dev", "passing")]);
        wait(READ);
        let at = Instant::now();
        w.now_has(vec![merge(&[57])], vec![pr(57, "dev", "passing")]);
        let spot = w.button();
        w.click(spot, 1, 0);
        if stalled(at) {
            continue;
        }
        assert!(!w.merges() && matches!(w.step(57), Step::Idle), "{look:?} {full}: a merge that had just come up took the press");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(w.merges() || !matches!(w.step(57), Step::Idle), "{look:?} {full}: the calm press is dead");
    }
}

/// The state while a space is at work and the voice is on: every line that
/// runs on by itself says something else at each `n`, now short, now long.
fn ticking(n: u64, cards: &[Value]) -> Value {
    let now = crate::history::now_ms();
    let long = "step 3 of 5: running the whole checkout test suite on the preview, then the same with a card that has expired · Bash: npm test for 3 min · 41 min in · last update just now";
    let line = if n.is_multiple_of(2) { format!("step {n} of 40") } else { format!("{long} ({n})") };
    let phase = ["idle", "speaking", "thinking"][(n % 3) as usize];
    let session = |i: u64| {
        json!({ "address": format!("t{i}"), "name": format!("api {i}"), "status": if (n + i).is_multiple_of(3) { "idle" } else { "working" }, "said": line.clone(),
            "progress": { "line": line.clone(), "turn_ms": now - 60_000 * n, "last_ms": now, "done": n, "tool": line.clone(), "tool_ms": now - 1_000 * n },
            "brief": { "text": line.clone(), "asked": "Saved cards", "done": [], "now": line.clone(), "next": [], "changed_ms": now, "history": [] } })
    };
    json!({ "running": true, "updated_ms": now, "phase": phase, "speaking": n % 3 == 1, "said": line.clone(), "said_ms": now, "heard": line.clone(), "heard_ms": now,
        "decisions": cards, "questions": [], "agents": [],
        "missions": { "spaces": [{ "name": "shop", "goal": "Customers can pay with a saved card", "done_when": "A saved card pays", "state": "open", "review": true, "needs": cards.len(),
            "sessions": [session(1), session(2), session(3)], "requests": [{ "id": "a1", "title": "Saved cards", "state": "open", "done": n % 5, "total": 5 }],
            "active": { "at_ms": now, "now": true, "since_ms": now - 1_000 * n, "today_ms": 3_540_000 + 60_000 * n, "total_ms": 34_800_000 + 60_000 * n } }] } })
}

/// What runs on by itself (a working session's line, the voice, a clock) never holds an answer back.
#[gpui::test]
fn nothing_that_keeps_moving_holds_an_answer_back(cx: &mut TestAppContext) {
    let views = [(false, None), (true, None), (true, Some("shop"))];
    for look in [Choice::Night, Choice::Before] {
        for (full, space) in views {
            let cards = [question("d1"), question("d2")];
            let mut w = Win::open(cx, "ticks", look, full, cards.to_vec(), vec![]);
            let tick = |w: &mut Win, n: u64| {
                std::fs::write(w.dir.join("state.json"), ticking(n, &cards).to_string()).unwrap();
                w.read_again();
            };
            tick(&mut w, 0);
            let to = space.map_or(crate::orb::nav::Scope::All, |name| crate::orb::nav::Scope::Space(name.into()));
            if space.is_some() {
                w.panel.update(w.cx, |p, cx| p.nav_to(to.clone(), cx));
                w.draw();
            }
            let at = Instant::now();
            let mut n = 1;
            // (A slow machine ticks less often: until it did so often enough.)
            while at.elapsed() < Duration::from_millis(READ + 150) || n <= 5 {
                tick(&mut w, n);
                n += 1;
                wait(60);
            }
            // (It is drawn: the space is one that works, and the view is its own.)
            w.panel.read_with(w.cx, |p, cx| {
                let t = p.tower.read(cx);
                let m = crate::orb::model::missions_from_state(t.state.as_ref().unwrap()).unwrap();
                assert_eq!((&t.nav.scope, m.open.len(), m.open[0].workers().len()), (&to, 1, 3), "{look:?}");
            });
            let spot = w.answer("d1");
            w.click(spot, 1, 0);
            assert!(w.answered("d1"), "{look:?} full {full} {space:?}: {:?}", w.panel.read_with(w.cx, |p, _| p.still.told()));
        }
    }
}

impl Win<'_> {
    fn goes_down(&mut self, position: Point<Pixels>) {
        let modifiers = Modifiers::default();
        self.cx.simulate_mouse_move(position, None, modifiers);
        self.cx.simulate_event(MouseDownEvent { position, modifiers, button: MouseButton::Left, click_count: 1, first_mouse: false });
    }

    fn comes_up(&mut self, position: Point<Pixels>) {
        self.cx.simulate_event(MouseUpEvent { position, modifiers: Modifiers::default(), button: MouseButton::Left, click_count: 1 });
        self.draw();
    }

    /// The pointer moves over the window: somebody is there.
    pub(super) fn here(&mut self) {
        self.cx.simulate_mouse_move(gpui::point(px(5.0), px(200.0)), None, Modifiers::default());
    }

    /// Its dialog is `set` from now on.
    pub(super) fn asks(&mut self, card: Value, set: Value) {
        write_sets(&self.dir, vec![card], vec![set], vec![]);
        self.read_again();
    }
}

/// The question changes, its answers stay where they are and say the same: "Yes" is another answer now.
#[gpui::test]
fn the_same_words_under_another_question_are_new(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for (title, summary) in [("Delete the paid orders?", "They are on the test machine."), ("Delete the test orders?", "They are on the customer's machine.")] {
            let with = |title: &str, summary: &str| {
                let mut d = question("d1");
                (d["title"], d["summary"], d["detail"]) = (json!(title), json!(summary), json!(summary));
                d["options"] = json!([{ "label": "Yes", "why": "", "pick": true }, { "label": "No", "why": "" }]);
                d
            };
            let mut w = Win::open(cx, "same", look, full, vec![with("Delete the test orders?", "They are on the test machine.")], vec![]);
            wait(READ);
            let at = Instant::now();
            w.now_has(vec![with(title, summary)], vec![]);
            let spot = w.answer("d1");
            w.click(spot, 1, 0);
            if stalled(at) {
                continue;
            }
            assert!(!w.answered("d1"), "{look:?} {full}: “{title} {summary}” took the press meant for the one before");
            wait(READ);
            w.click(spot, 1, 0);
            assert!(w.answered("d1"), "{look:?} {full}: the calm press is dead");
        }
    }
}

/// The button goes down on one question's answer and comes up, after a while, on the next one's.
#[gpui::test]
fn a_held_press_never_answers_the_next_question(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        // Its dialog went on to the second question: answered in the terminal.
        {
            let mut w = Win::open(cx, "heldtabs", look, full, vec![asked("d1", "choice")], vec![]);
            w.asks(asked("d1", "choice"), set("d1", "claude-ask", 2, false));
            wait(READ);
            let spot = w.answer("d1");
            w.goes_down(spot);
            let mut next = set("d1", "claude-ask", 2, false);
            (next["tabs"][0]["answered"], next["tabs"][0]["answer"], next["current_tab"]) = (json!(true), json!("No"), json!(1));
            w.asks(asked("d1", "choice"), next);
            assert_eq!(w.at_question("d1").0, 1, "{look:?} {full}: the test is about nothing, it still asks the first");
            wait(READ);
            w.draw();
            w.comes_up(spot);
            assert_eq!((w.at_question("d1"), w.answered("d1")), ((1, "[]".into()), false), "{look:?} {full}: the second question took the press");
        }
        // Somebody pushed to the PR meanwhile, or its checks fail now.
        for (sha, checks) in [("another", "passing"), ("sha57", "failing")] {
            let mut w = Win::open(cx, "heldpush", look, full, vec![merge(&[57])], vec![pr(57, "dev", "passing")]);
            wait(READ);
            let spot = w.button();
            w.goes_down(spot);
            let mut new = pr(57, "dev", checks);
            new["head_sha"] = json!(sha);
            w.now_has(vec![merge(&[57])], vec![new]);
            wait(READ);
            w.draw();
            w.comes_up(spot);
            assert!(!w.merges() && matches!(w.step(57), Step::Idle), "{look:?} {full}: at {sha}, {checks}, the merge took the press");
        }
    }
}

/// Number key 1 on a card so long that its answers are out of view: nobody can have read them yet.
/// And held on, a key that didn't count isn't typed into the message.
#[gpui::test]
fn a_number_key_needs_its_time_also_on_a_long_card(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut long = question("d2");
        long["title"] = json!(format!("Delete the orders? {}", "They are in the archive, and nobody asked for them since the spring sale of the shop. ".repeat(40)));
        let mut w = Win::open(cx, "long", look, full, vec![question("d1"), long.clone()], vec![]);
        wait(READ);
        let at = Instant::now();
        w.now_has(vec![long], vec![]);
        w.key_1();
        if stalled(at) {
            continue;
        }
        assert!(!w.answered("d2"), "{look:?} {full}: key 1 answered a card that had only just come up");
        for _ in 0..4 {
            wait(150);
            let ev = gpui::KeyDownEvent { keystroke: gpui::Keystroke::parse("1").unwrap(), is_held: true, prefer_character_input: false };
            let on = w.cx.update(|window, cx| window.dispatch_event(gpui::PlatformInput::KeyDown(ev), cx).propagate);
            assert!(!on && !w.answered("d2"), "{look:?} {full}: the held key goes on");
        }
        wait(READ);
        w.key_1();
        assert!(w.answered("d2") || look != Choice::Before, "{look:?} {full}: the calm key is dead");
    }
}

/// The first click of a double one came too early; the second finds the
/// merge read for long enough, and still never merges.
#[gpui::test]
fn the_second_half_of_a_double_click_never_merges(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        for checks in ["passing", "failing"] {
            let mut w = Win::open(cx, "half", look, full, vec![question("d1"), merge(&[57])], vec![pr(57, "dev", checks)]);
            wait(READ);
            w.now_has(vec![merge(&[57])], vec![pr(57, "dev", checks)]);
            let spot = w.button();
            wait(450);
            w.click(spot, 1, 0);
            let first = w.panel.read_with(w.cx, |p, _| p.still.told());
            wait(320);
            w.click(spot, 2, 0);
            if first.is_none() {
                eprintln!("[clicks] this machine stalled: not told");
                continue;
            }
            assert!(!w.merges() && matches!(w.step(57), Step::Idle), "{look:?} {full} {checks}: the second half of a double click went in");
            wait(500);
            w.click(spot, 1, 0);
            assert!(w.merges() || !matches!(w.step(57), Step::Idle), "{look:?} {full} {checks}: the calm press is dead");
        }
    }
}

/// Pressed where an answer stood until a moment ago, with nothing there now: it says so.
#[gpui::test]
fn a_press_on_a_card_that_has_just_gone_says_so(cx: &mut TestAppContext) {
    use crate::orb::panel::still::No;
    for (look, full) in EVERY {
        for held in [false, true] {
            let mut w = Win::open(cx, "gone", look, full, vec![question("d1")], vec![]);
            wait(READ);
            let spot = w.answer("d1");
            if held {
                w.goes_down(spot);
            }
            let at = Instant::now();
            w.now_has(vec![], vec![]);
            w.draw();
            if !held {
                w.goes_down(spot);
            }
            w.comes_up(spot);
            if stalled(at) {
                continue;
            }
            assert_eq!(w.panel.read_with(w.cx, |p, _| p.still.told()), Some(No::Gone), "{look:?} {full} held {held}");
            assert!(w.at("not-sent").is_some() && !w.answered("d1"), "{look:?} {full} held {held}");
        }
    }
}

/// A second click right behind the one that answered finds nothing there:
/// "not sent" would be taken for the answer, which did go.
#[gpui::test]
fn a_click_right_behind_an_answer_says_nothing(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        let mut w = Win::open(cx, "behind", look, full, vec![question("d1")], vec![]);
        wait(READ);
        let spot = w.answer("d1");
        w.click(spot, 1, 0);
        assert!(w.answered("d1"), "{look:?} {full}");
        w.now_has(vec![], vec![]);
        w.draw();
        for n in [2, 1] {
            wait(120);
            w.click(spot, n, 0);
            assert_eq!(w.panel.read_with(w.cx, |p, _| p.still.told()), None, "{look:?} {full} {n}");
        }
    }
}

/// "As before": a merge card's "resolve conflicts" and a receipt's "Make it a rule" go by the rule too.
#[gpui::test]
fn the_other_buttons_as_before_need_their_time_too(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut stuck = pr(57, "dev", "passing");
        stuck["mergeable"] = json!("conflicting");
        // (Its session gave up on it: it is the user's.)
        stuck["fix"] = json!({ "what": "conflicts", "to": "t5", "to_name": "api", "head_asked": "sha57", "asked_ms": 1, "tries": 2, "back": "it couldn't" });
        let mut w = Win::open(cx, "resolve", Choice::Before, full, vec![question("d1"), merge(&[57])], vec![stuck.clone()]);
        wait(READ);
        let at = Instant::now();
        w.now_has(vec![merge(&[57])], vec![stuck]);
        let asks = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).acts.resolving.contains("acme/shop#57") || p.status.is_some());
        let spot = w.place("resolve-acme/shop#57");
        w.click(spot, 1, 0);
        if stalled(at) {
            continue;
        }
        assert!(!asks(&mut w), "{full}: it had only just come up");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(asks(&mut w), "{full}: \"resolve conflicts\" is dead");
        drop(w);

        let mut w = Win::open(cx, "rule", Choice::Before, full, vec![question("d1"), question("d2")], vec![]);
        w.panel.read_with(w.cx, |p, _| p.tower.clone()).update(w.cx, |t, _| {
            t.deck.receipts(crate::history::now_ms());
            t.deck.answered_with("d1", "Answered: The blue one.".into(), Some(crate::orb::model::RuleOffer { space: None, text: "Always the blue one".into() }));
        });
        let at = Instant::now();
        w.now_has(vec![question("d2")], vec![]);
        w.draw();
        let taken = |w: &mut Win| w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).deck.receipts(crate::history::now_ms()).iter().any(|r| r.text.starts_with("Asked")));
        let spot = w.place("rule-d1");
        w.click(spot, 1, 0);
        if stalled(at) {
            continue;
        }
        assert!(!taken(&mut w), "{full}: the rule had only just come up");
        wait(READ);
        w.click(spot, 1, 0);
        assert!(taken(&mut w), "{full}: \"Make it a rule\" is dead");
    }
}

/// `state.json` with `cards` open, and answers of the user's that wait for a turn to end.
fn waiting(cards: &[Value], waits: &[&str]) -> Value {
    let w: Vec<Value> = waits.iter().map(|d| json!({ "question": format!("q-{d}"), "decision": d, "session": "t5", "name": "menu", "space": "shop", "title": "Which logo?", "answer": format!("Yes to {d}"), "own": false, "at_ms": 1 })).collect();
    json!({ "running": true, "decisions": cards, "decisions_count": cards.len(), "questions": [], "answers_waiting": w, "missions": [{ "name": "shop", "state": "open" }] })
}

/// What the tower was asked to take back.
fn taken_back() -> Vec<String> {
    crate::protocol::SENT.with_borrow(|s| s.iter().flatten().filter(|r| r["cmd"] == "take_back").map(|r| r["id"].as_str().unwrap_or("").to_string()).collect())
}

/// `n` cards the user hasn't answered, so many that the last ones are under "Show all".
fn many(n: usize) -> Vec<Value> {
    (1..=n)
        .map(|i| {
            let mut q = question(&format!("d{i}"));
            q["title"] = json!(format!("Question number {i}?"));
            q
        })
        .collect()
}

/// The panel, the full window and a space's page, in the new look and as before, all of it in view.
fn each_place(cx: &mut TestAppContext, check: impl Fn(&mut Win, &str)) {
    for look in [Choice::Night, Choice::Before] {
        for place in ["panel", "window", "space"] {
            crate::protocol::SENT.set(Some(vec![]));
            let mut w = Win::open(cx, "waits", look, place != "panel", vec![], vec![]);
            w.cx.simulate_resize(size(px(if place == "panel" { super::W } else { 1400.0 }), px(4000.0)));
            if place == "space" {
                w.has(waiting(&[], &[]), &[]);
                let shop = crate::orb::nav::Scope::Space("shop".into());
                w.panel.clone().update(w.cx, |p, cx| p.nav_to(shop.clone(), cx));
                w.draw();
                assert!(w.panel.read_with(w.cx, |p, cx| p.tower.read(cx).nav.scope == shop), "another view shows");
            }
            check(&mut w, &format!("{look:?}, {place}"));
            crate::protocol::SENT.set(None);
        }
    }
}

/// Of two answers that wait, a double click on Undo takes back the one: with a
/// long queue its card is one more under "Show all", and the next Undo comes
/// up right there.
#[gpui::test]
fn a_double_click_takes_back_one_answer_that_waits(cx: &mut TestAppContext) {
    each_place(cx, |w, at| {
        let mut cards = many(9);
        w.has(waiting(&cards, &["d20", "d21"]), &[]);
        wait(READ);
        let p = w.place("undo-d20");
        w.click(p, 1, 0);
        assert_eq!(taken_back(), ["d20"], "{at}: its Undo is dead");
        assert!(w.at("undo-d20").is_none(), "{at}: it is back until the tower's state is in");
        w.click(p, 2, 0);
        cards.push(question("d20"));
        w.has(waiting(&cards, &["d21"]), &[]);
        w.click(p, 2, 0);
        assert_eq!(taken_back(), ["d20"], "{at}: the next one's too");
        assert_eq!(w.panel.read_with(w.cx, |p, _| p.shown_open.clone()).as_deref(), Some("d20"), "{at}: its card isn't the open one");
        wait(READ);
        let p = w.place("undo-d21");
        w.click(p, 1, 0);
        assert_eq!(taken_back(), ["d20", "d21"], "{at}: the other's Undo is dead");
    });
}

/// The first answer goes in by itself, and the next one's Undo comes up where
/// its was: the press meant for the first takes nothing back, and says so.
#[gpui::test]
fn an_answer_that_goes_in_leaves_the_next_ones_undo_unpressed(cx: &mut TestAppContext) {
    each_place(cx, |w, at| {
        for (cards, first, next) in [(vec![], "d20", "d21"), (many(1), "d30", "d31")] {
            crate::protocol::SENT.set(Some(vec![]));
            w.has(waiting(&cards, &[first, next]), &[]);
            wait(READ);
            let p = w.place(&format!("undo-{first}"));
            w.has(waiting(&cards, &[next]), &[]);
            let up = Instant::now();
            assert!(w.at(&format!("undo-{next}")).unwrap().contains(&p), "{at}: it no longer comes up in its place, this test shows nothing");
            w.click(p, 1, 0);
            if stalled(up) {
                continue;
            }
            assert_eq!(taken_back(), Vec::<String>::new(), "{at}, {} cards", cards.len());
            assert!(w.panel.read_with(w.cx, |p, _| p.still.told()).is_some() && w.at("not-sent").is_some(), "{at}, {} cards: and nothing was said", cards.len());
            wait(READ);
            w.click(p, 1, 0);
            assert_eq!(taken_back(), [next], "{at}: its calm press is dead");
        }
    });
}

/// "Merge both" says what the card showed of each of its PRs, in the old look too.
#[gpui::test]
fn a_chain_is_started_with_what_its_card_showed(cx: &mut TestAppContext) {
    let w = Win::open(cx, "shown", Choice::Night, false, vec![merge(&[1, 2, 3])], vec![pr(1, "dev", "passing"), pr(2, "main", "passing"), pr(3, "main", "failing")]);
    crate::protocol::SENT.set(Some(vec![]));
    w.panel.update(w.cx, |p, cx| {
        let d = p.decisions(cx).into_iter().find(|d| d.id == "m1").unwrap();
        p.merge_act(&d, super::prchip::MergeAct::GoAll(vec!["acme/shop#1".into(), "acme/shop#2".into()]), cx);
    });
    w.cx.run_until_parked();
    let sent = crate::protocol::SENT.take().unwrap();
    let start = sent.iter().find(|r| r["cmd"] == "merge_chain").expect("nothing was sent");
    assert_eq!((&start["action"], &start["prs"]), (&json!("start"), &json!(["acme/shop#1", "acme/shop#2"])));
    assert_eq!(start["shown"], json!({ "acme/shop#1": { "head": "sha1", "base": "dev" }, "acme/shop#2": { "head": "sha2", "base": "main" }, "acme/shop#3": { "head": "sha3", "base": "main" } }));
}

/// It went in before the tower could take it back: its line stays while the
/// state has it, and Undo can be pressed again.
#[gpui::test]
fn an_answer_that_isnt_taken_back_has_its_line_again(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "refused", Choice::Night, false, vec![], vec![]);
    w.has(waiting(&[], &["d20"]), &[]);
    wait(READ);
    let p = w.place("undo-d20");
    // (No tower: the test's window can't reach one.)
    w.click(p, 1, 0);
    assert!(w.at("undo-d20").is_some(), "its line is gone, and it still waits");
    assert!(w.panel.read_with(w.cx, |p, _| p.status.clone()).is_some_and(|(ok, _)| !ok), "nobody says that it failed");
    // Taken back, answered anew, and waiting again: another answer, with a line of its own.
    crate::protocol::SENT.set(Some(vec![]));
    wait(READ);
    w.click(p, 1, 0);
    assert!(w.at("undo-d20").is_none());
    let mut state = waiting(&[], &["d20"]);
    state["answers_waiting"][0]["at_ms"] = json!(2);
    w.has(state, &[]);
    assert!(w.at("undo-d20").is_some(), "the new answer's line never shows");
    crate::protocol::SENT.set(None);
}

/// "1 answer waits" is in the head, which doesn't change its height for it.
#[gpui::test]
fn the_head_says_that_an_answer_waits(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "head", Choice::Night, full, vec![], vec![]);
        // (Low, so the lines under the queue are out of view.)
        w.cx.simulate_resize(if full { size(px(1100.0), px(520.0)) } else { size(px(super::W), px(460.0)) });
        let cards = many(9);
        w.has(waiting(&cards, &[]), &[]);
        assert!(w.at("to-answers").is_none());
        let answer = w.answer("d1");
        w.has(waiting(&cards, &["d20"]), &[]);
        assert_eq!(w.answer("d1"), answer, "full {full}: the card moved");
        assert!(!w.panel.read_with(w.cx, |p, _| p.still.shown("undo-d20")), "full {full}: its line is in view anyway, this test shows nothing");
        assert!(w.at("to-answers").is_some(), "full {full}: nothing says that it waits");
    }
}

/// Undo far down in the list: the card it opens is in view, whether the
/// tower's new state comes before its (slow) yes, soon after it or late.
#[gpui::test]
fn undo_shows_the_card_it_opens(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        for (full, after) in [false, true].into_iter().flat_map(|f| [None, Some(300), Some(900)].map(|a| (f, a))) {
            crate::protocol::SENT.set(Some(vec![]));
            let mut w = Win::open(cx, "undo-top", look, full, vec![], vec![]);
            w.cx.simulate_resize(if full { size(px(1100.0), px(520.0)) } else { size(px(super::W), px(460.0)) });
            let mut cards = many(9);
            w.has(waiting(&cards, &["d20"]), &[]);
            let position = if full { gpui::point(px(900.0), px(300.0)) } else { gpui::point(px(190.0), px(250.0)) };
            w.cx.simulate_event(gpui::ScrollEvent { position, delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-5000.0))), ..Default::default() });
            w.draw();
            wait(READ);
            let p = w.place("undo-d20");
            cards.push(question("d20"));
            if let Some(ms) = after {
                w.click(p, 1, 0);
                wait(ms);
                w.has(waiting(&cards, &[]), &[]);
            } else {
                // The yes that comes when the card is back already, and the press is a while ago.
                w.has(waiting(&cards, &[]), &[]);
                w.panel.update(w.cx, |p, cx| p.pull_answer("d20", 1, cx));
            }
            w.draw();
            w.draw();
            assert_eq!(taken_back(), ["d20"], "{look:?}, full {full}, {after:?}");
            let a = w.answer("d20");
            let high = if full { 520.0 } else { 460.0 };
            assert!(a.y > px(60.0) && a.y < px(high), "{look:?}, full {full}, {after:?}: its answers are at {a:?}");
            crate::protocol::SENT.set(None);
        }
    }
}

/// An answer that waits is said once: not as a card "Sending your answer" too.
#[gpui::test]
fn an_answer_that_waits_is_said_once_as_before(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "once", Choice::Before, false, vec![], vec![]);
    let mut going = question("d20");
    going["state"] = json!("answering");
    w.has(waiting(&[going.clone()], &[]), &[]);
    assert!(w.at("sending-d20").is_some(), "one that goes in at once has its card");
    w.has(waiting(&[going], &["d20"]), &[]);
    assert!(w.at("sending-d20").is_none() && w.at("undo-d20").is_some());
}

/// Undo, and then on to another card before that one is back: the one they
/// are at stays open, and takes what they type.
#[gpui::test]
fn a_card_taken_back_doesnt_push_aside_the_one_the_user_went_on_to(cx: &mut TestAppContext) {
    each_place(cx, |w, at| {
        let open = |w: &mut Win| w.panel.read_with(w.cx, |p, _| p.shown_open.clone());
        // Another was picked, and only then came the tower's yes.
        let mut cards = many(3);
        w.has(waiting(&cards, &["d20"]), &[]);
        w.panel.clone().update(w.cx, |p, cx| {
            p.pull_answer("d20", 1, cx);
            p.pick("d2", cx);
        });
        w.draw();
        assert_eq!(taken_back(), ["d20"], "{at}");
        cards.push(question("d20"));
        w.has(waiting(&cards, &[]), &[]);
        assert_eq!(open(w).as_deref(), Some("d2"), "{at}: the card they picked is gone");
        // They write on the card in front when the state comes. (Its own card: what is typed is kept in the run's data folder.)
        let mine = format!("d{}", 50 + at.len());
        let mut cards = vec![question(&mine)];
        w.has(waiting(&cards, &["d30"]), &[]);
        wait(READ);
        let p = w.place("undo-d30");
        w.click(p, 1, 0);
        let panel = w.panel.clone();
        w.cx.update(|window, cx| panel.update(cx, |p, cx| p.keys_open(&mine, window, cx)));
        w.draw();
        w.cx.simulate_input("the green");
        cards.push(question("d30"));
        w.has(waiting(&cards, &[]), &[]);
        w.cx.simulate_input(" one");
        w.draw();
        assert_eq!(open(w).as_deref(), Some(mine.as_str()), "{at}: the card they write on is gone");
        let text = w.panel.read_with(w.cx, |p, cx| p.asks.other_of_card(&mine).map(|f| f.read(cx).value().to_string()));
        assert!(text.as_deref().is_some_and(|t| t.ends_with("the green one")), "{at}: {text:?}");
    });
}

/// The first card stands where it stood when answers begin to wait: in every
/// look and place, at the smallest window too.
#[gpui::test]
fn an_answer_that_waits_moves_no_card(cx: &mut TestAppContext) {
    for look in [Choice::Night, Choice::Before] {
        for (full, space, wide) in [(false, false, super::W), (true, false, super::FULL_MIN_W), (true, false, 1400.0), (true, true, super::FULL_MIN_W), (true, true, 1400.0)] {
            let mut w = Win::open(cx, "still-head", look, full, vec![], vec![]);
            w.cx.simulate_resize(size(px(wide), px(900.0)));
            let cards = many(3);
            let state = |waits: &[&str]| {
                let mut s = waiting(&cards, waits);
                // (Many spaces: the head's line is long.)
                s["missions"] = (0..14).map(|n| json!({ "name": if n == 0 { "shop".to_string() } else { format!("space {n}") }, "state": if n < 12 { "open" } else { "quiet" }, "sessions": [{ "address": format!("t{n}"), "name": "menu", "status": "working" }] })).collect();
                s
            };
            w.has(state(&[]), &[]);
            if space {
                w.panel.clone().update(w.cx, |p, cx| p.nav_to(crate::orb::nav::Scope::Space("shop".into()), cx));
                w.draw();
            }
            let stood = w.answer("d1");
            for waits in [&["d20"][..], &["d20", "d21", "d22"], &[]] {
                w.has(state(waits), &[]);
                assert_eq!(w.answer("d1"), stood, "{look:?}, full {full}, space {space}, {wide} wide: {} wait", waits.len());
            }
        }
    }
}

/// A key as the Mac sends it, down and up.
fn key(w: &mut Win, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    w.cx.simulate_event(gpui::KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
    w.cx.simulate_event(gpui::KeyUpEvent { keystroke });
    w.draw();
}

/// Twice, one right behind the other, in a window that hangs for `hang` ms as it draws after the first. False: the
/// machine stalled beside that, so the second may count as a calm one.
fn twice(w: &mut Win, k: &'static str, hang: u64) -> bool {
    let at = Instant::now() + Duration::from_millis(hang);
    HANG.set(hang);
    key(w, k);
    key(w, k);
    !stalled(at)
}

fn tab_to(w: &mut Win, id: &str) {
    for _ in 0..90 {
        let to = w.at(id).unwrap_or_else(|| panic!("{id} isn't drawn"));
        key(w, "tab");
        if to.contains(&super::keys::AT.get().center()) {
            return;
        }
    }
    panic!("{id} isn't in reach of Tab");
}

/// The message holds `text`, not sent yet.
fn writes(w: &mut Win, text: &'static str) {
    w.panel.clone().update_in(w.cx, |p, window, cx| p.text.update(cx, |s, cx| s.set_value(text, window, cx)));
    w.draw();
}

fn written(w: &mut Win) -> String {
    w.panel.read_with(w.cx, |p, cx| p.text.read(cx).value().to_string())
}

/// Enter twice on "Undo", which the tower refuses: the second isn't "Undo it anyway".
#[gpui::test]
fn enter_twice_on_undo_doesnt_undo_it_anyway(cx: &mut TestAppContext) {
    for k in ["enter", "space"] {
        let mut w = Win::open(cx, "k-act", Choice::Night, true, vec![], vec![]);
        std::fs::write(w.dir.join("state.json"), json!({ "running": true, "decisions": [], "questions": [], "acts": [{ "id": "a1", "line": "Opened shop.", "state": "open", "undo": { "possible": true } }] }).to_string()).unwrap();
        w.read_again();
        let t = w.panel.read_with(w.cx, |p, _| p.tower.clone());
        t.update(w.cx, |t, cx| {
            t.nav.say(crate::orb::nav::Scope::All, "Opened shop.".into());
            t.nav.receipt_of(Some("a1".into()));
            cx.notify();
        });
        w.draw();
        tower_says(Err("tower undo: not undone: shop has work in it. Undo it anyway with --force"));
        tab_to(&mut w, "undo-a1");
        key(&mut w, k);
        key(&mut w, k);
        assert_eq!(told(), ["undo a1 --json"], "{k}");
    }
}

/// The same on "Resolve and close": a session works there, and the button is "Close anyway" by then.
#[gpui::test]
fn enter_twice_on_resolve_doesnt_close_it_anyway(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "k-resolve", Choice::Night, true, vec![], vec![]);
    space_page(&mut w);
    tower_says(Ok("{}"));
    w.panel.clone().update(w.cx, |p, cx| p.resolve_from_start("shop", cx));
    w.draw();
    tower_says(Err("tower space: a session there works: --force closes it"));
    tab_to(&mut w, "resolve-go");
    // (It came up only just now, as for a click.)
    wait(READ);
    if !twice(&mut w, "enter", 0) {
        return;
    }
    assert_eq!(told(), ["space resolve shop"]);
    // One that comes before it could be read isn't meant either, a calm one is.
    wait(KEYS);
    let at = Instant::now();
    key(&mut w, "enter");
    assert!(told() == ["space resolve shop"] || stalled(at), "{:?}", told());
    wait(READ);
    tower_says(Ok("{}"));
    key(&mut w, "enter");
    assert_eq!(told(), ["space resolve shop --force"]);
}

/// Words stand half written in the message. An answer is given by key, on its button or in the
/// card's own field, with Enter twice: the second doesn't send them.
#[gpui::test]
fn a_second_enter_doesnt_send_what_is_half_written(cx: &mut TestAppContext) {
    for full in [false, true] {
        for field in [false, true] {
            let mut w = Win::open(cx, "k-draft", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
            tower_says(Ok("{}"));
            writes(&mut w, "half a thought");
            if field {
                w.panel.clone().update_in(w.cx, |p, window, cx| p.open_other("d1", 0, "", window, cx));
                w.cx.simulate_input("only on dev");
                w.draw();
            } else {
                tab_to(&mut w, "answer-d1-0");
            }
            wait(READ);
            key(&mut w, "enter");
            assert!(w.answered("d1"), "{full} {field}");
            key(&mut w, "enter");
            assert_eq!(written(&mut w), "half a thought", "{full} {field}: the draft was sent; told {:?}", told());
        }
    }
}

/// The two windows have one draft: Enter that opened the other window, and the second one there.
#[gpui::test]
fn a_second_enter_in_the_other_window_counts_for_nothing(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "k-two", Choice::Night, false, vec![question("d1")], vec![]);
    let (tower, mut made) = (w.panel.read_with(w.cx, |p, _| p.tower.clone()), None);
    let other = w.cx.add_window(|window, cx| {
        let panel = cx.new(|cx| Panel::full(tower, false, window, cx));
        made = Some(panel.clone());
        gpui_kit::base::Root::new(panel, window, cx)
    });
    let (panel, mut there) = (made.unwrap(), gpui::VisualTestContext::from_window(other.into(), w.cx));
    there.run_until_parked();
    panel.clone().update_in(&mut there, |p, window, cx| {
        p.text.update(cx, |s, cx| {
            s.set_value("half a thought", window, cx);
            s.focus(window, cx);
        });
    });
    there.update(|window, cx| drop(window.draw(cx)));
    tower_says(Ok("{}"));
    tab_to(&mut w, "answer-d1-0");
    wait(READ);
    key(&mut w, "enter");
    assert!(w.answered("d1"));
    for (calm, left) in [(false, "half a thought"), (true, "")] {
        if calm {
            wait(KEYS);
        }
        there.simulate_event(gpui::KeyDownEvent { keystroke: gpui::Keystroke::parse("enter").unwrap(), is_held: false, prefer_character_input: false });
        there.run_until_parked();
        assert_eq!(panel.read_with(&there, |p, cx| p.text.read(cx).value().to_string()), left, "calm: {calm}");
    }
}

/// Letters right after a press go to the message, with their spaces.
#[gpui::test]
fn what_is_typed_after_a_press_keeps_its_spaces(cx: &mut TestAppContext) {
    for full in [false, true] {
        let mut w = Win::open(cx, "k-spaces", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
        writes(&mut w, "");
        tab_to(&mut w, "answer-d1-0");
        wait(READ);
        key(&mut w, "enter");
        assert!(w.answered("d1"), "{full}");
        for c in "go on now".chars() {
            // (As the Mac names it: a space is the key "space".)
            let key = if c == ' ' { "space".to_string() } else { c.to_string() };
            w.cx.update(|window, cx| window.dispatch_keystroke(gpui::Keystroke { modifiers: Default::default(), key, key_char: Some(c.to_string()) }, cx));
            w.draw();
        }
        assert_eq!(written(&mut w), "go on now", "{full}");
    }
}

/// Enter twice on a merge card's button: where the second is what asks to be sure, it has to be calm.
#[gpui::test]
fn enter_twice_doesnt_merge(cx: &mut TestAppContext) {
    for (look, full) in EVERY {
        // (The new look asks to be sure only where something speaks against it, "As before" each time.)
        let (id, checks) = if look == Choice::Before { ("merge-m1-0", "passing") } else { ("answer-m1-0", "failing") };
        let mut w = Win::open(cx, "k-merge", look, full, vec![merge(&[57])], vec![pr(57, "dev", checks)]);
        tab_to(&mut w, id);
        wait(READ);
        key(&mut w, "enter");
        assert!(!w.merges(), "{look:?} {full}: one press merges");
        key(&mut w, "enter");
        assert!(!w.merges(), "{look:?} {full}: merged by a quick second Enter");
        wait(READ);
        w.draw();
        tab_to(&mut w, id);
        wait(READ);
        key(&mut w, "enter");
        assert!(w.merges(), "{look:?} {full}: a calm second one is dead");
    }
}

/// Enter twice on "Remove" of a paired phone only asks, also in a window that hangs in between.
#[gpui::test]
fn enter_twice_on_a_phones_remove_only_asks(cx: &mut TestAppContext) {
    use crate::daemon::lan::auth::Devices;
    // (One file for the whole run.)
    let _alone = PHONES.lock().unwrap_or_else(|e| e.into_inner());
    let path = Devices::path();
    assert!(path.starts_with(std::env::temp_dir()), "not this run's own devices");
    let mut d = Devices::default();
    d.add("A phone", 1);
    d.save_to(&path).unwrap();
    let there = || Devices::load_from(&path).unwrap().devices.len();
    for hang in [0, 900] {
        d.save_to(&path).unwrap();
        let mut w = Win::open(cx, "k-phone", Choice::Night, true, vec![], vec![]);
        go(&mut w, crate::orb::nav::Scope::Phone);
        tab_to(&mut w, &format!("revoke-{}", d.devices[0].id));
        if !twice(&mut w, "enter", hang) {
            continue;
        }
        assert_eq!(there(), 1, "hangs {hang}: it was removed, unasked");
        wait(READ);
        key(&mut w, "enter");
        assert_eq!(there(), 0, "hangs {hang}: a calm Enter on \"Remove it?\" is dead");
    }
}

/// Enter twice on "Delete" of a rule only asks, also in a window that hangs in between.
#[gpui::test]
fn enter_twice_on_a_rules_delete_only_asks(cx: &mut TestAppContext) {
    let _alone = RULES.lock().unwrap_or_else(|e| e.into_inner());
    for (hang, rule) in [(0, "Key rule"), (900, "Slow key rule")] {
        add_rule(rule);
        let mut w = rules_page(cx, rule);
        tab_to(&mut w, "behavior-delete");
        if !twice(&mut w, "enter", hang) {
            continue;
        }
        assert_eq!(rules_named(rule), 1, "{rule}: it was deleted, unasked");
        wait(READ);
        key(&mut w, "enter");
        assert_eq!(rules_named(rule), 0, "{rule}: a calm Enter on \"Delete it?\" is dead");
    }
}
