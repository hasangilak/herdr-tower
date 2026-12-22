//! The keyboard: every button in reach of Tab, and the few keys that go
//! somewhere from anywhere. A bare number answers the open card
//! (`Panel::number_key`); these leave the message field alone.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::{AnyWindowHandle, App, Bounds, Context, Div, Focusable, KeyDownEvent, Keystroke, Pixels, ScrollHandle, Stateful, Subscription, Window, px};

use super::Panel;
use super::still::Still;
use crate::orb::look::rgb;
use crate::orb::nav::Scope;

/// The context of a button in reach of Tab: what is typed there goes to the message.
const REACH: &str = "TowerButton";

/// A ring on what has the keyboard, once Tab is used.
pub(super) trait Reach: Sized {
    /// In reach of Tab, pressed with Space or Enter. A click of the mouse
    /// leaves the keyboard where it is: in the message.
    fn reach(self) -> Self {
        self.ringed(true)
    }

    /// The same for one with a fill of its own (`filled`), on which a ring
    /// wouldn't show: it is outside then. (Outside one that has none it
    /// would be a block of colour behind the words.)
    fn reach_filled(self, filled: bool) -> Self {
        self.ringed(!filled)
    }

    fn ringed(self, inset: bool) -> Self;
}

thread_local! {
    /// Where the button is that Tab just went to, what it is seen through (its
    /// list, when it is in one) and in which window, until its list shows it.
    static WENT: Cell<Option<(AnyWindowHandle, Bounds<Pixels>, Bounds<Pixels>)>> = const { Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// The button Tab went to last, for the tests.
    pub(super) static AT: Cell<Bounds<Pixels>> = Cell::new(Bounds::default());
}

/// Room kept over and under a button a list scrolls to.
const ROOM: f32 = 20.0;

/// How far a list moves so that `top..bottom` shows in `from..to` (0: it does).
fn moved(top: f32, bottom: f32, from: f32, to: f32) -> f32 {
    let (over, under) = (top - ROOM - from, bottom + ROOM - to);
    match () {
        _ if over < 0.0 => over,
        // (Never so far that its top goes.)
        _ if under > 0.0 => under.min(over),
        _ => 0.0,
    }
}

/// Whether what is seen through `seen` is in the list `view`.
fn holds(view: Bounds<Pixels>, seen: Bounds<Pixels>) -> bool {
    let (a, b) = (view.dilate(px(1.0)), seen);
    a.left() <= b.left() && a.top() <= b.top() && a.right() >= b.right() && a.bottom() >= b.bottom()
}

/// Scrolls the list that holds what Tab went to, so it can be seen.
pub(super) fn show_went(lists: &[ScrollHandle], still: &Still, window: &Window) {
    let Some((_, at, seen)) = WENT.get().filter(|(w, ..)| *w == window.window_handle()) else { return };
    WENT.set(None);
    for list in lists {
        let view = list.bounds();
        // (A button over or under the list, or beside it, moves nothing.)
        if holds(view, seen) {
            let by = moved(at.top().into(), at.bottom().into(), view.top().into(), view.bottom().into());
            let mut to = list.offset();
            to.y = (to.y - px(by)).min(px(0.0)).max(-list.max_offset().y);
            if to != list.offset() {
                still.turns();
                list.set_offset(to);
            }
        }
    }
}

impl Reach for Stateful<Div> {
    fn ringed(self, inset: bool) -> Self {
        let at = Rc::new(Cell::new(Bounds::default()));
        let seen = Rc::new(Cell::new(Bounds::default()));
        let (drawn, through) = (at.clone(), seen.clone());
        self.tab_index(0)
            .key_context(REACH)
            .focus_visible(move |s| s.shadow(vec![gpui::BoxShadow { color: rgb(super::CYAN).into(), offset: gpui::point(px(0.0), px(0.0)), blur_radius: px(0.0), spread_radius: px(2.0), inset }]))
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            // The Tab that came here is let go here: what is around it scrolls (`show_went`).
            .on_key_up(move |ev, window, _| {
                if ev.keystroke.key == "tab" {
                    #[cfg(test)]
                    AT.set(at.get());
                    WENT.set(Some((window.window_handle(), at.get(), seen.get())));
                    window.refresh();
                }
            })
            .child(gpui::canvas(move |b, _, _| drawn.set(b), move |_, _, window, _| through.set(window.content_mask().bounds)).absolute().inset_0())
    }
}

/// The parts of a window in the order Tab goes through them: what is shown
/// (0, where nothing else is said), the sidebar, the message. (On a part without an id: with one, a click on
/// it would take the keyboard from the message.)
pub(super) const SIDE: isize = 1;
pub(super) const MESSAGE: isize = 2;

pub(super) fn part(el: Div, place: isize) -> Div {
    el.tab_index(place).tab_group()
}

/// Where a key goes, from anywhere.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Go {
    Find,
    New,
    Settings,
    All,
    /// The nth space of the sidebar (0 the first).
    Space(usize),
    Back,
    /// The answer just given, back.
    Undo,
    Details,
    /// The card after the open one, or before it.
    Card(isize),
    /// Tab, and with Shift.
    Next(bool),
}

/// What a key does. `free`: the message is empty and no other field has the keyboard.
pub(super) fn go(key: &str, command: bool, shift: bool, other: bool, free: bool) -> Option<Go> {
    if other {
        return None;
    }
    match (key, command, shift) {
        ("f", true, false) => Some(Go::Find),
        ("n", true, false) => Some(Go::New),
        (",", true, false) => Some(Go::Settings),
        ("0", true, false) => Some(Go::All),
        ("[", true, false) => Some(Go::Back),
        ("i", true, false) => Some(Go::Details),
        ("z", true, false) if free => Some(Go::Undo),
        ("down", false, false) if free => Some(Go::Card(1)),
        ("up", false, false) if free => Some(Go::Card(-1)),
        ("tab", false, back) => Some(Go::Next(!back)),
        (d, true, false) => d.parse::<usize>().ok().filter(|n| (1..=9).contains(n)).map(|n| Go::Space(n - 1)),
        _ => None,
    }
}

/// The keys as Settings lists them.
pub(super) const KEYS: &[(&str, &str)] = &[
    ("1 to 9", "Answer the open card"),
    ("↓ ↑", "The next card, the one before"),
    ("⌘Z", "Take the last answer back"),
    ("⌘I", "Details of the open card"),
    ("⌘F", "Find something in the record"),
    ("⌘N", "New space"),
    ("⌘0", "All spaces"),
    ("⌘1 to ⌘9", "A space, by its place in the list"),
    ("⌘[", "Back"),
    ("Tab, Space", "Move between buttons, press one"),
    ("Esc", "Put the window away"),
];

impl Panel {
    /// This window's keys that go somewhere, before the message field or its
    /// own Undo and Tab get them.
    pub(super) fn listen_keys(window: &Window, cx: &mut Context<Self>) -> Subscription {
        let (me, this) = (window.window_handle(), cx.weak_entity());
        cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle() == me && this.update(cx, |this, cx| this.second_press(&ev.keystroke, window, cx) || this.go_key(&ev.keystroke, window, cx)).unwrap_or(false) {
                cx.stop_propagation();
            }
        })
    }

    /// Space or Enter right after one that pressed a button, or sent what a
    /// field of its own held (a card's): the second of a quick two. By then
    /// another button can stand there ("Close anyway"), or the message has the
    /// keyboard, here or in the window that just opened, and Enter would send
    /// what is half written in it. It counts for nothing. With another key in
    /// between it is meant: "go on" typed after a press keeps its space.
    fn second_press(&mut self, key: &Keystroke, window: &Window, cx: &mut Context<Self>) -> bool {
        let last = self.tower.read(cx).entered;
        let (enter, space) = (key.key == "enter", key.key == "space");
        let soon = (enter || space) && last.is_some_and(|at| at.elapsed() < Duration::from_millis(super::home::KEY_GAP_MS));
        let on_button = window.context_stack().iter().any(|c| c.contains(REACH));
        let sends = enter && !key.modifiers.shift && window.focused(cx).is_some() && !self.message_focused(window, cx);
        let now = (soon || (enter || space) && on_button || sends).then(Instant::now);
        if now != last {
            self.tower.update(cx, |t, _| t.entered = now);
        }
        soon
    }

    /// A key that goes somewhere. True: it was one.
    fn go_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = &key.modifiers;
        // A field other than the message keeps its own arrows and Undo.
        let typing = self.message_focused(window, cx);
        let on_button = window.context_stack().iter().any(|c| c.contains(REACH));
        let free = self.text.read(cx).value().is_empty() && (typing || on_button || window.focused(cx).is_none());
        let Some(to) = go(&key.key, m.platform, m.shift, m.control || m.alt || m.function, free) else { return false };
        match to {
            Go::Next(_) => self.still.touch(),
            _ => self.still.act(),
        }
        match to {
            Go::Next(true) => window.focus_next(cx),
            Go::Next(false) => window.focus_prev(cx),
            Go::Undo => {
                let now = crate::history::now_ms();
                let Some(last) = self.tower.read(cx).deck.last_left(now).filter(|l| l.open(now)) else { return false };
                self.undo_answer(&last.id, cx);
            }
            Go::Card(by) => return self.step_card(by, cx),
            Go::Details => return self.toggle_details(cx),
            Go::Find => {
                // (Read by the window that shows it, which may not be this one.)
                self.tower.update(cx, |t, _| t.nav.find = true);
                self.go_view(Scope::Record, window, cx);
            }
            Go::New => self.go_view(Scope::New, window, cx),
            Go::Settings => self.go_view(Scope::Settings, window, cx),
            Go::All => self.go_view(Scope::All, window, cx),
            Go::Space(n) => {
                let Some(name) = self.space_at(n, cx) else { return false };
                self.go_view(Scope::Space(name), window, cx);
            }
            Go::Back => {
                let Some((_, to)) = self.tower.read(cx).nav.scope.back() else { return false };
                self.go_view(to, window, cx);
            }
        }
        true
    }

    fn message_focused(&self, window: &Window, cx: &App) -> bool {
        Focusable::focus_handle(self.text.read(cx), cx).is_focused(window)
    }

    /// The card after the one showing, or before it. False: there is none.
    fn step_card(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        if self.full.is_some() && !self.tower.read(cx).nav.scope.answers() {
            return false;
        }
        let Some(to) = self.shown_open.as_ref().and_then(|open| step(&self.shown_queue, open, by)) else { return false };
        self.pick_card(&to, cx);
        true
    }

    /// The nth space as the sidebar lists them.
    fn space_at(&self, n: usize, cx: &mut Context<Self>) -> Option<String> {
        let all = self.decisions(cx);
        let open = self.missions(&all, cx).open;
        let order = self.full.as_ref().map(|f| f.side_order.clone()).unwrap_or_default();
        super::window::side_order(&order, &open.iter().map(|m| m.name.as_str()).collect::<Vec<_>>()).get(n).cloned()
    }

    /// In this window, or in the full one from the panel.
    pub(super) fn go_view(&mut self, to: Scope, window: &mut Window, cx: &mut Context<Self>) {
        if self.full.is_some() {
            self.nav_to(to, cx);
        } else {
            self.show_full(to, window, cx);
        }
    }

    /// Letters typed while a button has the keyboard go to the message.
    pub(super) fn type_on(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let k = &ev.keystroke;
        let letter = k.key_char.as_ref().filter(|c| !c.trim().is_empty() && !k.modifiers.platform && !k.modifiers.control && !k.modifiers.function);
        let Some(letter) = letter.filter(|_| window.context_stack().iter().any(|c| c.contains(REACH))) else { return false };
        let letter = letter.clone();
        self.text.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(letter, window, cx);
        });
        true
    }
}

/// The one `by` places from `open` in the queue, if there is one.
fn step(queue: &[String], open: &str, by: isize) -> Option<String> {
    let at = queue.iter().position(|id| id == open)?;
    queue.get(at.checked_add_signed(by)?).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_scrolls_to_what_tab_went_to() {
        assert_eq!(moved(200.0, 230.0, 100.0, 600.0), 0.0, "in sight");
        assert_eq!(moved(700.0, 730.0, 100.0, 600.0), 150.0, "below: up by what is missing, with room");
        assert_eq!(moved(50.0, 80.0, 100.0, 600.0), -70.0, "above");
        assert_eq!(moved(700.0, 1500.0, 100.0, 600.0), 580.0, "taller than the list: its top shows");
    }

    #[test]
    fn the_arrows_stop_at_the_ends_of_the_queue() {
        let queue: Vec<String> = ["a", "b", "c"].map(String::from).into();
        assert_eq!((step(&queue, "b", 1).as_deref(), step(&queue, "b", -1).as_deref()), (Some("c"), Some("a")));
        assert_eq!((step(&queue, "c", 1), step(&queue, "a", -1), step(&queue, "gone", 1)), (None, None, None));
    }

    #[test]
    fn keys_go_somewhere_only_when_they_arent_the_messages() {
        let k = |key: &str, command: bool, free: bool| go(key, command, false, false, free);
        assert_eq!((k("f", true, false), k("f", false, true)), (Some(Go::Find), None));
        assert_eq!((k("1", true, false), k("9", true, false), k("0", true, false)), (Some(Go::Space(0)), Some(Go::Space(8)), Some(Go::All)));
        assert_eq!(k("1", false, true), None, "a bare number answers the card");
        // With words in the message its arrows and Undo are its own.
        assert_eq!((k("down", false, true), k("down", false, false)), (Some(Go::Card(1)), None));
        assert_eq!((k("z", true, true), k("z", true, false)), (Some(Go::Undo), None));
        assert_eq!((go("tab", false, false, false, false), go("tab", false, true, false, false)), (Some(Go::Next(true)), Some(Go::Next(false))));
        assert_eq!(go("f", true, false, true, true), None, "with Control or Option it is another key");
    }
}
