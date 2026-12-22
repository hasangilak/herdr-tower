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

/// Longer than a question takes no yes (`prchip::UNREAD`, `home::KEY_GAP_MS`).
const READ: u64 = 650;

/// Since `at` so much time went by that the question may count as read: this
/// machine stalled, and what the test is about can't be told.
fn stalled(at: Instant) -> bool {
    at.elapsed() >= Duration::from_millis(400)
}

fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn pr(n: u64, base: &str, checks: &str) -> Value {
    let failing: &[&str] = if checks == "failing" { &["lint"] } else { &[] };
    json!({ "repo": "acme/shop", "number": n, "base": base, "head_sha": format!("sha{n}"), "title": format!("Change {n}"), "state": "open", "mergeable": "mergeable",
        "checks": { "state": checks, "failing": failing } })
}

/// The merge card `m1` for PRs `prs`.
fn merge(prs: &[u64]) -> Value {
    let refs: Vec<Value> = prs.iter().map(|n| json!({ "key": format!("acme/shop#{n}"), "repo": "acme/shop", "number": n, "base": "main", "title": format!("Change {n}"), "url": "", "checks": "pass", "note": "", "session": "t5" })).collect();
    let now = crate::history::now_ms();
    json!({ "id": "m1", "key": "merge:m1", "kind": "merge", "space": "shop", "sessions": [], "waiting": 0, "title": "Merge", "why": "merge", "options": [], "prs": refs,
        "first_ms": now - 60_000, "last_ms": now, "count": 1, "state": "open" })
}

/// A card that stands before it in the queue.
fn before_it() -> Value {
    question("d1")
}

fn question(id: &str) -> Value {
    let now = crate::history::now_ms();
    json!({ "id": id, "key": format!("raise:{id}"), "kind": "choice", "space": "shop", "sessions": [], "waiting": 1, "title": "Which logo?", "why": "design",
        "options": [{ "label": "The blue one", "why": "", "pick": true }, { "label": "The red one", "why": "" }], "prs": [], "first_ms": now - 90_000, "last_ms": now, "count": 1, "state": "open" })
}

struct Win<'a> {
    panel: Entity<Panel>,
    dir: std::path::PathBuf,
    look: Choice,
    cx: &'a mut VisualTestContext,
}

impl Drop for Win<'_> {
    fn drop(&mut self) {
        TESTS.set(None);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Win<'_> {
    /// The small panel (or the full window) in `look`, on a state of its own.
    fn open<'a>(cx: &'a mut TestAppContext, name: &str, look: Choice, full: bool, cards: Vec<Value>, prs: Vec<Value>) -> Win<'a> {
        TESTS.set(Some(look));
        // One of its own: the tests run side by side.
        static NTH: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("tower-clicks-{name}-{}-{}", std::process::id(), NTH.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, cards, prs);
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

    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| drop(window.draw(cx)));
    }

    fn at(&mut self, id: &str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(Box::leak(id.to_string().into_boxed_str()))
    }

    fn place(&mut self, id: &str) -> Point<Pixels> {
        self.at(id).unwrap_or_else(|| panic!("{id} isn't drawn")).center()
    }

    /// Where the merge card's first button is.
    fn button(&mut self) -> Point<Pixels> {
        self.place(if self.look == Choice::Before { "merge-m1-0" } else { "answer-m1-0" })
    }

    /// A click, the `count`th of a quick series as macOS counts them; the
    /// drawing after it hangs for `hang` ms.
    fn click(&mut self, position: Point<Pixels>, count: usize, hang: u64) {
        let modifiers = Modifiers::default();
        self.cx.simulate_mouse_move(position, None, modifiers);
        self.cx.simulate_event(MouseDownEvent { position, modifiers, button: MouseButton::Left, click_count: count, first_mouse: false });
        HANG.set(hang);
        self.cx.simulate_event(MouseUpEvent { position, modifiers, button: MouseButton::Left, click_count: count });
        self.draw();
    }

    fn step(&mut self, n: u64) -> Step {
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

    /// A merge was sent off: in the new card on its way (Undo takes it back),
    /// in "As before" asked of `gh` or the tower, which aren't there.
    fn merges(&mut self) -> bool {
        self.panel.read_with(self.cx, |p, cx| {
            let acts = &p.tower.read(cx).acts;
            acts.sent.contains("m1") || acts.steps.values().any(|s| matches!(s, Step::Merging | Step::Failed(_)))
        })
    }

    /// Card `id` was answered: its answer is on its way (the new card).
    fn answered(&mut self, id: &str) -> bool {
        self.panel.read_with(self.cx, |p, cx| p.tower.read(cx).acts.sent.contains(id))
    }

    /// `state.json` and `prs.json` changed.
    fn now_has(&mut self, cards: Vec<Value>, prs: Vec<Value>) {
        write(&self.dir, cards, prs);
        let t = self.panel.read_with(self.cx, |p, _| p.tower.clone());
        t.update(self.cx, |t, cx| {
            t.read();
            cx.notify();
        });
        self.draw();
    }
}

fn write(dir: &std::path::Path, cards: Vec<Value>, prs: Vec<Value>) {
    std::fs::write(dir.join("state.json"), json!({ "running": true, "decisions": cards, "questions": [] }).to_string()).unwrap();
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
    w.cx.simulate_keystrokes("1");
    w.draw();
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

/// "Confirm: merge #57" became "… #57 and #58" as #58's checks passed: a
/// click right then was meant for #57 alone.
#[gpui::test]
fn a_question_that_grew_takes_no_yes_at_once_as_before(cx: &mut TestAppContext) {
    let mut w = Win::open(cx, "grew", Choice::Before, false, vec![merge(&[57, 58])], vec![pr(57, "dev", "passing"), pr(58, "main", "failing")]);
    wait(READ);
    let b = w.button();
    w.click(b, 1, 0);
    assert_eq!(w.step(57), Step::Confirm);
    wait(READ);
    let at = Instant::now();
    w.now_has(vec![merge(&[57, 58])], vec![pr(57, "dev", "passing"), pr(58, "main", "passing")]);
    let b = w.button();
    w.click(b, 1, 0);
    if stalled(at) {
        return;
    }
    assert!(!w.merges(), "it merges #58 too, which nobody had read");
    wait(READ);
    let b = w.button();
    w.click(b, 1, 0);
    assert!(w.merges(), "its button is dead");
}

/// Every card is as careful as a merge's: a question, a permission.
fn row_of_a_question_twice(cx: &mut TestAppContext, full: bool) {
    let mut w = Win::open(cx, "question", Choice::Night, full, vec![question("d1"), question("d2")], vec![]);
    wait(READ);
    let row = w.place("queue-d2");
    let at = Instant::now();
    w.click(row, 1, 0);
    let b = w.place("answer-d2-0");
    for n in [2, 1] {
        w.click(b, n, 0);
        if n == 1 && stalled(at) {
            return;
        }
        assert!(!w.answered("d2"), "click {n} right behind the row's answered it");
    }
    wait(READ);
    let b = w.place("answer-d2-0");
    w.click(b, 1, 0);
    assert!(w.answered("d2"), "its answer is dead");
}

#[gpui::test]
fn a_double_click_on_a_questions_row_answers_nothing(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, false);
}

#[gpui::test]
fn a_double_click_on_a_questions_row_answers_nothing_in_the_full_window(cx: &mut TestAppContext) {
    row_of_a_question_twice(cx, true);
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
