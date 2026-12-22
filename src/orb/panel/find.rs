//! The record in the new look: a field that finds, over everything kept
//! (the live history and the files put aside), read away from the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, Focusable, FontWeight, HighlightStyle, SharedString, StyledText, Subscription, Window, div, px};
use serde_json::Value;

use super::home::{LINE, SOFT, bay_label, empty_box, mbtn, tg};
use super::keys::Reach as _;
use super::record::{Row, What, rows};
use super::window::whead;
use super::{AMBER, CYAN, DONE, Panel, ROSE, clock, day_label, glass};
use crate::history;
use crate::orb::look::{self, rgb, rgba};

/// The most rows shown at once.
const SHOWN: usize = 200;
/// After the last key, before it looks (ms).
const PAUSE_MS: u64 = 140;

/// The record's field and what it found.
#[derive(Default)]
pub(super) struct FindUi {
    field: Option<Entity<TextareaState>>,
    _sub: Option<Subscription>,
    /// What was looked for, and what came of it (None: still looking).
    asked: String,
    found: Option<Found>,
    group: Group,
    /// The rows shown whole, by when they were.
    open: HashSet<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Found {
    pub rows: Vec<Row>,
    /// There is more than what is here.
    pub more: bool,
}

/// What kind of thing is looked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Group {
    #[default]
    All,
    Asked,
    Decisions,
    Finished,
    Wrong,
}

impl Group {
    const EACH: [(Group, &'static str); 5] = [(Group::All, "Everything"), (Group::Asked, "What you said"), (Group::Decisions, "Decisions"), (Group::Finished, "Finished"), (Group::Wrong, "Went wrong")];

    fn has(self, what: What) -> bool {
        match self {
            Group::All => true,
            Group::Asked => matches!(what, What::Asked | What::Typed | What::AnsweredThere),
            Group::Decisions => matches!(what, What::Raised | What::Decided | What::AnsweredThere | What::Dismissed | What::Over | What::Answered),
            Group::Finished => matches!(what, What::Finished | What::Receipt | What::SpaceReady | What::SpaceClosed | What::PullRequest),
            Group::Wrong => matches!(what, What::Failed | What::Undelivered | What::NotSent),
        }
    }
}

/// The words looked for, lower-cased; `today` and `yesterday` are days.
fn words(asked: &str) -> Vec<String> {
    asked.to_lowercase().split_whitespace().map(|w| w.trim_matches('"').to_string()).filter(|w| !w.is_empty()).collect()
}

fn is_day(word: &str) -> bool {
    matches!(word, "today" | "yesterday")
}

/// The row has every word, in what it says, where it was or its day.
fn matches(r: &Row, words: &[String]) -> bool {
    let hay = format!("{}\n{}", r.text, r.place()).to_lowercase();
    words.iter().all(|w| hay.contains(w) || (is_day(w) && day_label(r.at).to_lowercase() == *w))
}

/// The files the history is in, the live one first, then those put aside, newest first.
pub(super) fn files(live: &Path) -> Vec<PathBuf> {
    let mut aside: Vec<(u64, PathBuf)> = std::fs::read_dir(live.parent().unwrap_or(Path::new(".")))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix("history-")?.strip_suffix(".jsonl")?.parse().ok()?, e.path())))
        .collect();
    aside.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    std::iter::once(live.to_path_buf()).chain(aside.into_iter().map(|(_, p)| p)).collect()
}

/// The newest `most` rows with every word of `asked`. A file put aside is a
/// copy of what the live one was, so a line can be in two: it counts once.
pub(super) fn search(files: &[PathBuf], asked: &str, group: Group, space: Option<&str>, most: usize) -> Found {
    let words = words(asked);
    let plain: Vec<&String> = words.iter().filter(|w| !is_day(w)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Row> = vec![];
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        let mut hits: Vec<Value> = vec![];
        for line in text.lines() {
            // The raw line first: most of them have none of the words, and reading JSON costs more.
            if !plain.is_empty() {
                let low = line.to_lowercase();
                if !plain.iter().all(|w| low.contains(w.as_str())) {
                    continue;
                }
            }
            if seen.contains(line) {
                continue;
            }
            seen.insert(line.to_string());
            hits.extend(serde_json::from_str::<Value>(line));
        }
        out.extend(rows(&hits).into_iter().filter(|r| group.has(r.what) && space.is_none_or(|s| r.space == s) && matches(r, &words)));
        // The older files are older: enough is enough.
        if out.len() > most {
            break;
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.at));
    let more = out.len() > most;
    out.truncate(most);
    Found { rows: out, more }
}

/// The part of a long text round the first of the words, so the row shows why it was found.
fn excerpt(text: &str, words: &[String]) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let low = flat.to_lowercase();
    // (Lower case can be another length: then its places aren't the text's.)
    let at = if low.len() == flat.len() { words.iter().filter_map(|w| low.find(w.as_str())).min().filter(|at| flat.is_char_boundary(*at)).unwrap_or(0) } else { 0 };
    if at < 120 {
        return flat;
    }
    let from = flat[..at].char_indices().rev().filter(|(_, c)| *c == ' ').nth(6).map(|(i, _)| i + 1).unwrap_or(0);
    format!("…{}", &flat[from..])
}

/// Where the words are in `text`, in order, none over another.
fn places(text: &str, words: &[String]) -> Vec<std::ops::Range<usize>> {
    let low = text.to_lowercase();
    if low.len() != text.len() {
        return vec![];
    }
    let mut out: Vec<std::ops::Range<usize>> = words.iter().flat_map(|w| low.match_indices(w.as_str()).map(|(i, m)| i..i + m.len())).filter(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end)).collect();
    out.sort_by_key(|r| (r.start, std::cmp::Reverse(r.end)));
    let mut end = 0;
    out.retain(|r| {
        let keep = r.start >= end;
        if keep {
            end = r.end;
        }
        keep
    });
    out
}

/// What the row is called here, and its colour when it means something.
fn called(r: &Row) -> (String, Option<u32>) {
    match r.what {
        What::Receipt | What::Finished => ("Finished".into(), Some(DONE)),
        What::SpaceClosed => ("Closed".into(), Some(DONE)),
        What::Raised | What::NeedsYou => ("Needed you".into(), Some(AMBER)),
        What::Decided | What::AnsweredThere => ("You answered".into(), None),
        What::Failed | What::Undelivered => (r.label(), Some(ROSE)),
        _ => (r.label(), None),
    }
}

/// Whose it was and where; the user and the tower are named by what the row is called.
fn wherever(r: &Row) -> String {
    let place = r.place();
    match place.rsplit_once(" › ") {
        Some((space, "you" | "tower")) => space.to_string(),
        None if matches!(place.as_str(), "you" | "tower") => String::new(),
        _ => place,
    }
}

impl Panel {
    fn find_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        if let Some(f) = &self.find.field {
            return f.clone();
        }
        let f = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 1).submit_on_enter(true).placeholder("Find something: a word, a space, “yesterday”"));
        self.find._sub = Some(cx.subscribe_in(&f, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.look(cx);
            }
        }));
        self.find.field = Some(f.clone());
        f
    }

    /// Looks for what the field says, once the typing pauses.
    fn look(&mut self, cx: &mut Context<Self>) {
        let asked = self.find.field.as_ref().map(|f| f.read(cx).value().trim().to_string()).unwrap_or_default();
        self.find.asked = asked.clone();
        cx.notify();
        if asked.is_empty() {
            self.find.found = None;
            return;
        }
        let (group, space) = (self.find.group, self.tower.read(cx).nav.rec_filter.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(PAUSE_MS)).await;
            let still = |this: &Self, cx: &gpui::App| this.find.asked == asked && this.find.group == group && this.tower.read(cx).nav.rec_filter == space;
            if !this.update(cx, |this, cx| still(this, cx)).unwrap_or(false) {
                return;
            }
            let (a, s) = (asked.clone(), space.clone());
            let found = cx.background_executor().spawn(async move { search(&files(&history::path()), &a, group, s.as_deref(), SHOWN) }).await;
            let _ = this.update(cx, |this, cx| {
                if still(this, cx) {
                    this.find.found = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The record: the field, what kind, and a list a day at a time.
    pub(super) fn find_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (AnyElement, Vec<AnyElement>) {
        let g = glass();
        let field = self.find_field(window, cx);
        if self.tower.update(cx, |t, _| std::mem::take(&mut t.nav.find)) {
            field.update(cx, |f, cx| f.focus(window, cx));
        }
        let space = self.tower.read(cx).nav.rec_filter.clone();
        let (asked, group) = (self.find.asked.clone(), self.find.group);
        let looked = words(&asked);
        let read = self.loaded.is_some();
        let (list, more, looking): (Vec<Row>, bool, bool) = if asked.is_empty() {
            let all = self.full.as_ref().map(|f| f.record.as_slice()).unwrap_or_default();
            let mut of = all.iter().filter(|r| group.has(r.what) && space.as_deref().is_none_or(|s| r.space == s));
            let list = of.by_ref().take(SHOWN).cloned().collect();
            (list, of.next().is_some(), !read)
        } else {
            match &self.find.found {
                Some(f) => (f.rows.clone(), f.more, false),
                None => (vec![], false, true),
            }
        };
        let line = match (asked.is_empty(), looking, list.len()) {
            (_, true, 0) => if read { "Looking…".to_string() } else { "Reading…".into() },
            (true, ..) => "What you said, what was decided and what got finished, newest first.".into(),
            (false, _, 0) => "Nothing found.".into(),
            (false, _, 1) => "1 found.".into(),
            (false, _, n) if more => format!("The newest {n}. Another word finds fewer."),
            (false, _, n) => format!("{n} found."),
        };
        let head = whead("Record", vec![div().child(line).into_any_element()], None);

        let filled = !asked.is_empty();
        let narrowed = space.is_some() || group != Group::All;
        let input = h_flex()
            .w_full()
            .gap(px(8.0))
            .items_center()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(12.0))
            .bg(g.pill).map(look::edged)
            .text_color(g.pill_text)
            .child(div().flex_none().text_color(g.pill_muted).child(Icon::new(IconName::Search).small()))
            .child(div().flex_1().min_w_0().child(Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(15.0)).text_color(g.pill_text)))
            .when(filled, |el| {
                el.child(div().id("find-clear").reach().flex_none().px(px(6.0)).rounded(px(8.0)).cursor_pointer().text_size(px(12.5)).text_color(g.pill_muted).hover(|s| s.bg(g.pill_hover)).child("Clear").on_click(cx.listener(|this, _, window, cx| this.clear_find(window, cx))))
            });
        let chips = h_flex()
            .flex_wrap()
            .gap(px(6.0))
            .children(space.map(|s| {
                tg("find-space", &format!("Only {s}  ×"), true).on_click(cx.listener(|this, _, _, cx| {
                    this.tower.update(cx, |t, _| t.nav.rec_filter = None);
                    this.look(cx);
                }))
            }))
            .children(Group::EACH.iter().enumerate().map(|(i, (to, name))| {
                let to = *to;
                tg(SharedString::from(format!("find-group-{i}")), name, group == to).on_click(cx.listener(move |this, _, _, cx| {
                    this.find.group = to;
                    this.look(cx);
                }))
            }));
        let mut items = vec![v_flex().w_full().gap(px(10.0)).child(input).child(chips).into_any_element()];
        if list.is_empty() {
            if !looking {
                items.push(empty_box(if filled { "Try another word, or fewer." } else { "Nothing is kept of this yet." }));
                if narrowed {
                    items.push(
                        h_flex()
                            .child(mbtn("find-wider", "Look in everything", false, None).on_click(cx.listener(|this, _, _, cx| {
                                this.tower.update(cx, |t, _| t.nav.rec_filter = None);
                                this.find.group = Group::All;
                                this.look(cx);
                            })))
                            .into_any_element(),
                    );
                }
            }
            return (head, items);
        }
        let mut days: Vec<(String, Vec<Row>)> = vec![];
        for r in list {
            let day = day_label(r.at);
            match days.last_mut() {
                Some((d, rows)) if *d == day => rows.push(r),
                _ => days.push((day, vec![r])),
            }
        }
        for (day, rows) in days {
            let mut block = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT));
            for (i, r) in rows.into_iter().enumerate() {
                block = block.child(self.find_row(&r, i, &looked, cx));
            }
            items.push(v_flex().w_full().gap(px(8.0)).child(bay_label(&day)).child(block).into_any_element());
        }
        if more && !filled {
            items.push(div().px(px(4.0)).text_size(px(12.5)).text_color(g.muted).child("Older things are kept too: look for a word of them.").into_any_element());
        }
        (head, items)
    }

    /// What it says, then what it was, where and when; a click shows it whole.
    fn find_row(&mut self, r: &Row, i: usize, looked: &[String], cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let at = r.at;
        let open = self.find.open.contains(&at);
        let text = if open { r.text.clone() } else { excerpt(&r.text, looked) };
        let mark = HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(rgb(CYAN).into()), ..Default::default() };
        let hits: Vec<_> = places(&text, looked).into_iter().map(|p| (p, mark)).collect();
        let (name, color) = called(r);
        let rest = [Some(wherever(r)).filter(|p| !p.is_empty()), Some(clock(at))].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        v_flex()
            .id(SharedString::from(format!("find-{at}-{i}")))
            .reach()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .gap(px(1.0))
            .rounded(px(12.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(SOFT)))
            .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
            .child(div().text_size(px(13.5)).line_height(px(19.0)).when(!open, |el| el.line_clamp(2).text_ellipsis()).child(StyledText::new(text).with_highlights(hits)))
            .child(h_flex().gap(px(5.0)).text_size(px(12.0)).line_height(px(17.0)).text_color(g.muted).child(div().when_some(color, |el, c| el.text_color(rgb(c))).child(name)).child(format!("· {rest}")))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.find.open.remove(&at) {
                    this.find.open.insert(at);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// Empties the field; the keyboard stays in it.
    fn clear_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.find.field.clone() {
            f.update(cx, |f, cx| {
                f.set_value("", window, cx);
                f.focus(window, cx);
            });
        }
        self.look(cx);
    }

    /// Esc in a field with words empties it first. True: it did.
    pub(super) fn find_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let here = self.find.field.as_ref().is_some_and(|f| Focusable::focus_handle(f.read(cx), cx).is_focused(window) && !f.read(cx).value().is_empty());
        if here {
            self.clear_find(window, cx);
        }
        here
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: u64, kind: &str, space: &str, text: &str) -> String {
        serde_json::json!({ "at": at, "kind": kind, "space": space, "name": "", "session": "", "text": text }).to_string()
    }

    #[test]
    fn a_word_is_found_in_what_was_put_aside_too_each_line_once() {
        let dir = std::env::temp_dir().join(format!("tower-find-{}-{}", std::process::id(), history::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, both, new) = (line(1000, "request", "shop", "rename the cart"), line(900_000, "receipt", "shop", "The cart is renamed."), line(2_000_000, "request", "docs", "write about the Cart"));
        std::fs::write(dir.join("history-1500000.jsonl"), format!("{old}\n{both}\n")).unwrap();
        std::fs::write(dir.join("history.jsonl"), format!("{both}\n{new}\n")).unwrap();
        std::fs::write(dir.join("history.jsonl.before"), &old).unwrap();
        let files = files(&dir.join("history.jsonl"));
        assert_eq!(files.len(), 2);
        let said = |asked: &str, group, space, most| search(&files, asked, group, space, most).rows.iter().map(|r| r.at).collect::<Vec<_>>();
        assert_eq!(said("cart", Group::All, None, 9), [2_000_000, 900_000, 1000], "newest first, the line in both files once");
        assert_eq!(said("CART renamed", Group::All, None, 9), [900_000], "every word");
        assert_eq!(said("shop", Group::Asked, None, 9), [1000], "by its space's name, only what was said");
        assert_eq!(said("cart", Group::All, Some("docs"), 9), [2_000_000]);
        assert_eq!(said("nothing like it", Group::All, None, 9), Vec::<u64>::new());
        let few = search(&files, "cart", Group::All, None, 1);
        assert_eq!((few.rows.len(), few.more), (1, true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn today_and_yesterday_are_days() {
        let now = history::now_ms();
        let row = |at| Row { at, what: What::Asked, kind: "request".into(), space: "shop".into(), who: "you".into(), text: "merge it".into() };
        assert!(matches(&row(now), &words("today merge")));
        assert!(!matches(&row(now), &words("yesterday merge")));
        assert!(matches(&row(now - 24 * 60 * 60 * 1000), &words("yesterday")));
    }

    #[test]
    fn a_long_text_starts_near_the_word() {
        let long = format!("{} the ranker answers in 1.4 s", "word ".repeat(60));
        let part = excerpt(&long, &words("ranker"));
        assert!(part.starts_with('…') && part.contains("the ranker answers"), "{part}");
        assert_eq!(excerpt("short ranker", &words("ranker")), "short ranker");
        assert_eq!(places("The cart, the CART", &words("cart the")), [0..3, 4..8, 10..13, 14..18]);
        assert_eq!(places("nothing", &words("cart")), Vec::<std::ops::Range<usize>>::new());
    }

    /// (Lower case as long as the text, but other places in it: the Kelvin sign with "Ⱥ".)
    #[test]
    fn a_words_place_is_never_inside_a_letter() {
        let t = format!("{}\u{212A}\u{23A}\u{23A} ranker", "word ".repeat(40));
        assert_eq!(t.to_lowercase().len(), t.len());
        assert_eq!(excerpt(&t, &words("\u{2C65}")), t);
    }
}
