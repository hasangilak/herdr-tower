//! A long text shows its first lines. "Show all" under it opens it right
//! there, and "Show less" folds it again: nobody has to go to another view
//! to read the end of a sentence.
//!
//! The switch is there only when lines are missing, which the drawing itself
//! tells (`Shown`). It stands under the text and stays where it is: the
//! tower's reply stands on the input and grows upwards, over the list and
//! what is in it, so the switch is still under the pointer, and the open card
//! hasn't moved. What it lay over takes a press only once it has been in view
//! again for a while (`still`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, Div, ElementId, FontWeight, GlobalElementId, InspectorElementId, LayoutId, Pixels, ScrollHandle, SharedString, StyledText, WeakEntity, Window, div, point, px};
use gpui_kit::component::v_flex;

use super::home::Once;
use super::{Panel, glass};
use crate::orb::look;

/// What an open reply leaves of the window: its first line, the top of the
/// open card, the input.
const LEAVES: f32 = 290.0;
/// An open reply has at least this much, however low the window.
const LEAST: f32 = 150.0;
/// A line of a reply.
const A_LINE: f32 = 20.0;

/// Which texts are open, and which have more than they show.
#[derive(Default)]
pub(super) struct Whole {
    open: HashSet<String>,
    seen: Rc<RefCell<Seen>>,
    /// How high the window is.
    pub(super) window: f32,
}

#[derive(Default)]
struct Seen {
    /// Drawn with lines missing.
    cut: HashSet<String>,
    /// Where an open one stands.
    at: HashMap<String, Bounds<Pixels>>,
}

impl Whole {
    pub(super) fn is_open(&self, key: &str) -> bool {
        self.open.contains(key)
    }

    /// How high an open reply gets before it scrolls in itself: down to the
    /// middle of a line, which tells that there is more.
    fn room(&self) -> f32 {
        ((self.window - LEAVES).max(LEAST) / A_LINE - 0.5).floor() * A_LINE + A_LINE / 2.0
    }
}

/// Where the text stands: in a list that grows with it, or on the input.
#[derive(Clone)]
pub(super) enum Grows {
    /// The whole of it, down; folded again the list goes back to its first line.
    Down(ScrollHandle),
    /// Up, over the list, as far as there is room.
    Up,
}

impl Panel {
    /// `text`: within `n` lines, the switch among them when there is more, or
    /// all of it once opened. Its size and colour are its parent's; `fits`
    /// says how it lies in there (a box more around a cut text has it wrapped
    /// twice in each drawing).
    pub(super) fn whole_text(&self, key: String, text: String, n: usize, grows: Grows, fits: impl FnOnce(Div) -> Div, cx: &mut Context<Self>) -> AnyElement {
        let (open, more) = (self.whole.is_open(&key), self.whole.seen.borrow().cut.contains(&key));
        let shown = Shown { child: StyledText::new(text.clone()), text, open, key: key.clone(), seen: self.whole.seen.clone(), panel: cx.weak_entity() };
        let body = div().when(!open, |el| el.map(look::lines(if more { n - 1 } else { n }))).child(shown);
        if !more {
            return fits(body).into_any_element();
        }
        let word = |word: &'static str| div().flex_none().text_size(px(12.5)).line_height(px(18.0)).font_weight(FontWeight::SEMIBOLD).text_color(glass().muted).child(word);
        let (more, text) = (format!("more-{key}"), format!("text-{key}"));
        let cell = fits(v_flex().gap(px(2.0)));
        if !open {
            // A click anywhere on it opens it. (One element that takes it, not two: the Record has many of these.)
            return cell
                .id(SharedString::from(format!("open-{key}")))
                .cursor_pointer()
                .child(body.debug_selector(move || text))
                .child(word("Show all").debug_selector(move || more))
                .on_press(cx.listener(move |this, _, _, cx| this.opens(&key, &grows, cx)))
                .into_any_element();
        }
        // In the open text a click folds nothing: somebody is reading it.
        let up = matches!(grows, Grows::Up);
        let body = div().id(SharedString::from(text.clone())).debug_selector(move || text).when(up, |el| el.max_h(px(self.whole.room())).overflow_y_scroll()).child(body);
        let fold = word("Show less").debug_selector(move || more).id(SharedString::from(format!("fold-{key}"))).cursor_pointer().hover(|s| s.text_color(glass().text));
        // (As wide as the text: wherever in that line it was opened, there it folds.)
        cell.child(body).child(fold.on_press(cx.listener(move |this, _, _, cx| this.opens(&key, &grows, cx)))).into_any_element()
    }

    /// Opens the text `key`, or folds it again.
    fn opens(&mut self, key: &str, grows: &Grows, cx: &mut Context<Self>) {
        if !self.whole.open.remove(key) {
            self.whole.open.insert(key.to_string());
        } else if let Grows::Down(list) = grows {
            // Read to its end, its first line is above what shows: back to that.
            let stands = self.whole.seen.borrow().at.get(key).copied();
            let above = stands.map_or(0.0, |b| f32::from(list.bounds().origin.y - b.origin.y) + LINE_ABOVE);
            if above > LINE_ABOVE {
                let to = (list.offset().y + px(above)).min(px(0.0));
                list.set_offset(point(list.offset().x, to));
            }
        }
        cx.notify();
    }
}

/// What a row of the Record has above its text, at most.
const LINE_ABOVE: f32 = 40.0;

/// The text itself, which finds out whether all of it shows. (The Record has
/// hundreds of them, drawn at each turn of the wheel: no box around it.)
struct Shown {
    child: StyledText,
    text: String,
    open: bool,
    key: String,
    seen: Rc<RefCell<Seen>>,
    panel: WeakEntity<Panel>,
}

impl IntoElement for Shown {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Shown {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, id: Option<&GlobalElementId>, inspected: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        self.child.request_layout(id, inspected, window, cx)
    }

    fn prepaint(&mut self, id: Option<&GlobalElementId>, inspected: Option<&InspectorElementId>, bounds: Bounds<Pixels>, laid: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(id, inspected, bounds, laid, window, cx);
        let mut seen = self.seen.borrow_mut();
        // (Open, nothing is missing; the switch stays, to fold it.)
        if self.open {
            seen.at.insert(self.key.clone(), bounds);
            return;
        }
        // (Not by its height: one with line breaks is cut before its lines are full.)
        let cut = self.child.layout().text() != self.text;
        if cut == seen.cut.contains(&self.key) {
            return;
        }
        if cut {
            seen.cut.insert(self.key.clone());
        } else {
            seen.cut.remove(&self.key);
        }
        let panel = self.panel.clone();
        window.on_next_frame(move |_, cx| {
            let _ = panel.update(cx, |_, cx| cx.notify());
        });
    }

    fn paint(&mut self, id: Option<&GlobalElementId>, inspected: Option<&InspectorElementId>, bounds: Bounds<Pixels>, laid: &mut (), ready: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(id, inspected, bounds, laid, ready, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Pixels, TestAppContext};
    use serde_json::json;

    use super::super::clicks::{READ, Win, question, wait};
    use super::super::still::No;
    use super::super::{Panel, record};
    use crate::history::{self, Entry};
    use crate::orb::look::Choice;
    use crate::orb::nav::Scope;

    const LONG: &str = "The ranker is behind its flag and the index builds twice as fast as last week. What is left is the evaluation on real queries, which runs now and needs about two hours, and the choice whether everybody gets it at once. The nightly build failed once because two indexes were in memory together; it builds them one after the other now. The docs page is written and waits for a look. Nothing else is open, and no session waits for another one.";

    fn told(w: &mut Win) -> Option<No> {
        w.panel.read_with(w.cx, |p, _| p.still.told())
    }

    /// The main tower was asked something, and said `text`.
    fn says(w: &mut Win, text: &str) -> u64 {
        let at = history::now_ms() - 20_000;
        let entry = |kind: &str, text: &str, at: u64| Entry { kind: kind.into(), text: text.into(), at, ..Default::default() };
        let entries = vec![entry("request", "how far is it?", at), entry("answer", text, at + 5_000)];
        w.panel.update(w.cx, |p: &mut Panel, cx| {
            p.entries = entries;
            cx.notify();
        });
        w.draw();
        // (Whether it is cut is known once it was drawn.)
        w.draw();
        at
    }

    fn place(w: &mut Win, id: &str) -> Bounds<Pixels> {
        w.at(id).unwrap_or_else(|| panic!("{id} isn't drawn"))
    }

    /// Open and folded, the switch and the card stay where they are, and no
    /// click of a quick series on the switch reaches an answer.
    #[gpui::test]
    fn a_long_reply_opens_where_it_stands(cx: &mut TestAppContext) {
        for look in [Choice::Night, Choice::Day] {
            let mut w = Win::open(cx, "reply", look, false, vec![question("d1"), question("d2")], vec![]);
            w.here();
            let at = says(&mut w, LONG);
            let (text, more) = (format!("text-reply-{at}"), format!("more-reply-{at}"));
            let (small, switch, card) = (place(&mut w, &text), place(&mut w, &more), w.answer("d1"));
            wait(READ);
            for n in 1..4 {
                w.click(switch.center(), n, 0);
                w.draw();
                assert!(place(&mut w, &text).size.height > small.size.height * 1.5, "{look:?}: click {n} of a series leaves it open");
                assert_eq!((place(&mut w, &more).origin, w.answer("d1")), (switch.origin, card), "{look:?} open");
            }
            for n in 1..4 {
                w.click(switch.center(), n, 0);
                w.draw();
                assert_eq!(place(&mut w, &text), small, "{look:?}: click {n} of a series leaves it folded");
                assert_eq!((place(&mut w, &more).origin, w.answer("d1")), (switch.origin, card), "{look:?} folded");
            }
            assert!(!w.answered("d1") && !w.answered("d2"));
            // A click on the text opens it; in the open text it folds nothing.
            w.click(small.center(), 1, 0);
            w.click(small.center(), 1, 0);
            assert!(place(&mut w, &text).size.height > small.size.height * 1.5, "{look:?}");
            // A short one is all there, without a switch.
            let at = says(&mut w, "It is done.");
            assert!(w.at(&format!("more-reply-{at}")).is_none(), "{look:?}: nothing is missing");
        }
    }

    /// Once it was seen to be cut it stays so: a text with line breaks, which
    /// leaves some of its lines empty, was cut in one drawing and whole in the
    /// next, and the window drew itself without end.
    #[gpui::test]
    fn a_text_is_cut_or_it_isnt(cx: &mut TestAppContext) {
        let mut w = Win::open(cx, "flips", Choice::Night, false, vec![question("d1")], vec![]);
        for text in ["What is left:\n\n- the evaluation, which runs now and needs about two hours\n\n- the docs page\n\n- the choice\n\n- the old index", &["one\n\n\n"; 9].concat(), &[LONG, "\n", LONG].concat(), "All\nof\nit.", "", "Done.\n", "Done.\r\nAll.", "One\ttwo.", "Done. \n\n"] {
            let at = says(&mut w, text);
            let seen: Vec<bool> = (0..6)
                .map(|_| {
                    w.panel.update(w.cx, |_, cx| cx.notify());
                    w.draw();
                    w.at(&format!("more-reply-{at}")).is_some()
                })
                .collect();
            assert!(seen.iter().all(|s| *s == (text.len() > 20)), "{text:?}: {seen:?}");
        }
    }

    /// An answer that a reply lay over takes no press while it does, nor right after.
    #[gpui::test]
    fn an_answer_from_under_a_reply_is_only_just_there(cx: &mut TestAppContext) {
        for by_itself in [false, true] {
            // (With a text, so its answers stand further down.)
            let mut d = question("d1");
            (d["summary"], d["detail"]) = (json!(LONG[..200]), json!(LONG[..200]));
            let mut w = Win::open(cx, "under", Choice::Night, false, vec![d], vec![]);
            w.here();
            // So long that it lies over the answers.
            let at = says(&mut w, &[LONG; 4].join(" "));
            let (more, answer) = (place(&mut w, &format!("more-reply-{at}")).center(), w.answer("d1"));
            wait(READ);
            w.click(more, 1, 0);
            w.draw();
            let text = place(&mut w, &format!("text-reply-{at}"));
            assert!(text.contains(&answer), "{text:?} doesn't lie over {answer:?}");
            wait(READ);
            w.click(answer, 1, 0);
            assert!(!w.answered("d1"), "a click in the reply reached the answer under it");
            w.key_1();
            assert!(!w.answered("d1") && told(&mut w) == Some(No::Hidden), "{:?}", told(&mut w));
            if by_itself {
                w.panel.update(w.cx, |p: &mut Panel, cx| {
                    p.entries.clear();
                    cx.notify();
                });
                w.draw();
            } else {
                w.click(more, 1, 0);
            }
            assert_eq!(w.answer("d1"), answer);
            w.click(answer, 1, 0);
            assert!(!w.answered("d1") && told(&mut w) == Some(No::New), "by itself {by_itself}: {:?}", told(&mut w));
            wait(READ);
            w.draw();
            w.click(answer, 1, 0);
            assert!(w.answered("d1"), "by itself {by_itself}: read by now, it counts");
        }
    }

    /// The Record too; folded after reading to its end, its first line is there again.
    #[gpui::test]
    fn a_row_of_the_record_opens_where_it_stands(cx: &mut TestAppContext) {
        let mut w = Win::open(cx, "rows", Choice::Night, true, vec![], vec![]);
        let now = history::now_ms();
        let row = |ago: u64, text: &str| json!({ "kind": "answer", "text": text, "at": now - ago, "id": format!("e{ago}") });
        let long = [LONG; 40].join(" ");
        let mut all: Vec<_> = (1..30).rev().map(|n| row(n * 1_000, "Short.")).collect();
        all.insert(20, row(9_500, &long));
        let rows = record::rows(&all);
        let key = rows.iter().find(|r| r.text == long).map(|r| format!("rec-{}-{}-{}", r.at, r.label(), r.text.len())).expect("the long row");
        w.panel.update(w.cx, |p: &mut Panel, cx| {
            p.full.as_mut().unwrap().record = rows;
            p.nav_to(Scope::Record, cx);
        });
        w.draw();
        w.draw();
        let (text, more) = (format!("text-{key}"), format!("more-{key}"));
        let (small, switch) = (place(&mut w, &text), place(&mut w, &more));
        w.click(switch.center(), 1, 0);
        w.draw();
        let open = place(&mut w, &text);
        assert_eq!(open.origin, small.origin, "it grows down");
        assert!(open.size.height > small.size.height * 4.0);
        // Read to its end: its first line is out of view.
        let list = w.panel.read_with(w.cx, |p, _| p.full.as_ref().unwrap().record_scroll.clone());
        let end = place(&mut w, &more);
        list.set_offset(gpui::point(gpui::px(0.0), list.bounds().bottom() - end.bottom() - gpui::px(20.0)));
        w.draw();
        let (up, end) = (place(&mut w, &text), place(&mut w, &more).center());
        assert!(up.origin.y < list.bounds().origin.y, "not scrolled: {up:?}");
        w.click(end, 1, 0);
        w.draw();
        let folded = place(&mut w, &text);
        assert_eq!(folded.size, small.size);
        assert!(folded.origin.y >= list.bounds().origin.y && folded.bottom() <= list.bounds().bottom(), "{folded:?} is out of {:?}", list.bounds());
    }
}
