//! The floating panel (`docs/quiet-tower.md`, "Steps 4 and 6"; F1 to F9 and
//! I1 to I4 in the design): what needs the user, and nothing else. The queue
//! and the cards' parts drawn here are the full window's too (`window`).
//!
//! - **The status line**: how many decisions are the user's and how many
//!   spaces are at work; under it, faintly, what hovering the orb used to
//!   say (what the tower is doing, what it last heard or said, an error),
//!   and "Phone: pair again on this network" while the tower says it
//!   (`phone::phone_hint`).
//! - **The queue** (`crate::orb::model`): one card open, tagged `Next`, or
//!   `Picked` when it was chosen from behind the first; the rest as rows
//!   under "N more waiting", and a click on a row opens it. An answer on its
//!   way into a session is a short card of its own; one that landed leaves a
//!   one-line receipt for about two seconds.
//! - **The spaces**: the open ones as chips (an amber count, an outline when
//!   muted, a pulse at work, a tick at rest) and "+ N quiet". A chip opens
//!   its space in the full window.
//! - **The reply** to what the user last asked the tower, above the input,
//!   and one line while the tower works on it.
//! - **Number keys** answer the open card (1 is its first answer) while the
//!   message is empty and no other field has the keyboard.
//! - **Full window** opens the tower's window, or closes it; **Mute** is the
//!   tower-wide one (`tower mute`), as ⌥-click on the orb.
//!
//! The cards themselves: a question set's is in `questions` (`ask_card`), a
//! merge's in `prchip` (`merge_card`), any other decision's is `plain_card`.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AsyncApp, Context, FontWeight, SharedString, div, prelude::*, pulsating_between,
    px,
};
use crate::orb::look::{self, fill, rgb, rgba};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use serde_json::{Value, json};

use super::keys::Reach as _;
use super::{AMBER, CYAN, DONE, NAVY, PALE, Panel, ROSE, glass, span, working_words};
use crate::history::{self, Entry};
use crate::orb::Tower;
use crate::orb::model::{self, Chip, Decision, Kind, Missions, Stage};
use crate::orb::nav::Scope;
use crate::questions::QuestionSet;

/// The quiet views' surfaces on the glass: a card, a row behind it, a line.
pub(super) const CARD: u32 = 0xffffff1c;
pub(super) const SOFT: u32 = 0xffffff14;
pub(super) const LINE: u32 = 0xffffff2e;

/// The tower's reply to the last request stays above the input this long (ms).
const REPLY_FRESH_MS: u64 = 10 * 60 * 1000;

/// After a number key answered, the next one counts only this much later (ms).
pub(super) const KEY_GAP_MS: u64 = 500;

// ---------------------------------------------------------------------------
// Pieces every card is made of.

/// Whether it speaks: a speaker with its sound, and one crossed out.
const SPEAKER: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9.5v5h3.5L11 19V5L6.5 9.5z"/><path d="M15 9a4.2 4.2 0 0 1 0 6"/><path d="M18 6a8.5 8.5 0 0 1 0 12"/></svg>"#;
const SPEAKER_OFF: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9.5v5h3.5L11 19V5L6.5 9.5z"/><path d="M15.5 9.5l5 5"/><path d="M20.5 9.5l-5 5"/></svg>"#;

/// A section's heading: `SPACES`, `2 MORE WAITING`.
pub(super) fn bay_label(text: &str) -> gpui::Div {
    if !look::before() {
        return div().px(px(4.0)).text_size(px(13.0)).line_height(px(18.0)).font_weight(FontWeight::SEMIBOLD).text_color(glass().muted).child(text.to_string());
    }
    div().px(px(4.0)).text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(glass().faint).child(text.to_uppercase())
}

/// A card: the open one is edged in the orb's pale blue.
pub(super) fn card_box(open: bool) -> gpui::Div {
    v_flex().w_full().p(px(14.0)).gap(px(10.0)).rounded(px(18.0)).bg(rgba(CARD)).border_1().border_color(if open {
        rgb(PALE)
    } else {
        rgba(LINE)
    })
}

/// A card's first line: its tag (`Next`, `Picked`, `2 of 3`), its space, why
/// it is the user's, and `rest` (who waits and for how long, or `answering`).
pub(super) fn meta_row(tag: Option<&str>, space: &str, why: &str, rest: String) -> gpui::Div {
    let g = glass();
    h_flex()
        .flex_wrap()
        .gap_x(px(8.0))
        .gap_y(px(4.0))
        .items_center()
        .text_size(px(12.0))
        .text_color(g.muted)
        .children(tag.filter(|t| !t.is_empty()).map(|t| {
            div()
                .flex_none()
                .px(px(8.0))
                .py(px(1.0))
                .rounded_full()
                .bg(fill(PALE))
                .text_color(rgb(NAVY))
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .child(t.to_string())
        }))
        .when(!space.is_empty(), |el| el.child(div().font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(space.to_string())))
        .when(!why.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .px(px(8.0))
                    .py(px(1.0))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(AMBER))
                    .text_color(rgb(AMBER))
                    .text_size(px(11.0))
                    .child(why.to_string()),
            )
        })
        .when(!rest.is_empty(), |el| el.child(div().child(rest)))
}

/// A command or a plan on a card, as it is, in the small monospace block.
pub(super) fn verbatim(text: String) -> AnyElement {
    div().px_2().py_1().rounded(px(8.0)).bg(rgba(0x0000002e)).font_family("Menlo").text_xs().child(text).into_any_element()
}

/// The first `lines` lines of a command or a plan, and whether that is all
/// of it. Counted in the text (a long line as the rows it wraps to): what
/// doesn't fit is left out here, never cut by the box's edge.
pub(super) fn first_lines(text: &str, lines: usize) -> (String, bool) {
    const ROW: usize = 56;
    let text = text.trim();
    let (mut out, mut rows): (Vec<&str>, usize) = (vec![], 0);
    for l in text.lines() {
        let takes = l.chars().count().div_ceil(ROW).max(1);
        if rows + takes > lines {
            // Its first line alone is longer than all of that: its start.
            if out.is_empty() {
                return (crate::gist::cut_at_word(l, ROW * lines), false);
            }
            return (out.join("\n").trim_end().to_string(), false);
        }
        rows += takes;
        out.push(l);
    }
    (text.to_string(), true)
}

/// What a card is about, in a sentence or two: whole, never cut.
pub(super) fn summary_line(text: &str) -> AnyElement {
    div().text_size(px(14.0)).line_height(px(20.0)).text_color(glass().text).child(text.to_string()).into_any_element()
}

/// A markdown text as it reads (bold, lists, tables, code), in a quiet box:
/// a PR's description, a session's whole message. Pictures are links (none
/// is fetched), and only web links open.
pub(super) fn markdown(key: &str, text: &str) -> AnyElement {
    use gpui_kit::base::text::{TextView, TextViewStyle};
    let g = glass();
    // For text on the glass: without these a table and inline code keep a white ground.
    let code: gpui::Hsla = rgba(0x00000038).into();
    let ground = |c: gpui::Hsla| gpui::StyleRefinement::default().bg(c);
    // A table's cells wrap, so all of it is in view; one of many columns
    // would break its words for that, and scrolls sideways instead.
    let mut table = ground(gpui::transparent_black());
    if columns(text) > 4 {
        table.overflow.x = Some(gpui::Overflow::Scroll);
    }
    let style = TextViewStyle::default()
        .with_dark(crate::orb::look::now() != crate::orb::look::Look::Day)
        .with_foreground(g.muted)
        .with_muted_foreground(g.faint)
        .with_link(rgb(CYAN).into())
        .with_selection(super::talk::faded(CYAN, 0x66).into())
        .with_border(rgba(LINE).into())
        .with_code_background(code)
        .with_inline_code_style(ground(code))
        .with_table(table)
        .with_table_cell(gpui::StyleRefinement::default().px(px(5.0)).py(px(4.0)))
        .with_table_head(ground(code).font_weight(FontWeight::SEMIBOLD))
        .with_paragraph_gap(gpui::rems(0.5))
        .with_heading(|_| gpui::StyleRefinement::default().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD));
    div()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(rgba(0x0000001f))
        .text_size(px(12.0))
        .line_height(px(17.0))
        .text_color(g.muted)
        .child(
            TextView::markdown(SharedString::from(format!("md-{key}")), readable(text))
                .style(style)
                .selectable(true)
                .on_link_click(|url, _, _, cx| {
                    if url.starts_with("https://") || url.starts_with("http://") {
                        cx.open_url(url);
                    }
                }),
        )
        .into_any_element()
}

/// The columns of the widest table in a markdown text (0: it has none).
fn columns(text: &str) -> usize {
    let rule = |l: &&str| l.contains('|') && l.contains('-') && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '));
    text.lines().map(str::trim).filter(rule).map(|l| l.trim_matches('|').split('|').count()).max().unwrap_or(0)
}

/// A description's markdown as a person reads it: GitHub's hidden comments
/// out, a picture as a link to it.
fn readable(text: &str) -> String {
    crate::describe::shown(text).replace("![](", "![picture](").replace("![", "[").trim().to_string()
}

/// A card's question or headline.
pub(super) fn card_title(text: &str) -> AnyElement {
    div().text_size(px(16.0)).line_height(px(21.0)).font_weight(FontWeight::SEMIBOLD).child(text.to_string()).into_any_element()
}

/// A line of how it stands, under a card's title; `bad`: something went wrong.
/// A question's risk on its card: "Risk medium (it reaches a remote
/// service)" (amber when high). How sure the tower was, as a number, says
/// nothing to the user, and why it is theirs is the line above (`reason`)
/// or the badge.
pub(super) fn scores_stat(s: &crate::scoring::Scores) -> AnyElement {
    cstat(scores_text(s), s.risk == crate::scoring::Risk::High)
}

pub(super) fn scores_text(s: &crate::scoring::Scores) -> String {
    let mut out = format!("Risk {}", s.risk.word());
    if !s.risk_why.trim().is_empty() {
        out.push_str(&format!(" ({})", s.risk_why.trim()));
    }
    out
}

/// Whether words typed on `d` answer nothing: the card on what auto-merge
/// covers, unless they are a button's own (`crate::decisions::act`).
fn words_leave_it(d: &Decision, words: &str) -> bool {
    d.why == crate::decisions::AUTO_MERGE_WHY && !d.options.iter().any(|o| crate::decisions::presses(&o.label, words))
}

/// The session a blocked card's "Show in Herdr" shows: the one waiting, else its first.
pub(super) fn blocked_address(d: &Decision) -> Option<String> {
    d.sessions.iter().find(|s| s.waiting).or(d.sessions.first()).map(|s| s.address.clone())
}

pub(super) fn cstat(text: impl Into<SharedString>, bad: bool) -> AnyElement {
    div()
        .text_size(px(13.0))
        .line_height(px(18.0))
        .text_color(if bad { rgb(ROSE).into() } else { glass().muted })
        .child(text.into())
        .into_any_element()
}

/// The same, with a spinner: something is on its way.
pub(super) fn cstat_busy(text: impl Into<SharedString>) -> AnyElement {
    h_flex()
        .gap_2()
        .items_center()
        .text_size(px(13.0))
        .text_color(glass().muted)
        .child(Spinner::new().xsmall().color(glass().busy))
        .child(div().min_w_0().child(text.into()))
        .into_any_element()
}

/// The number key that does what the button or row it sits on does (`0` is key 1).
pub(super) fn kbd(n: usize) -> gpui::Div {
    div()
        .flex_none()
        .px(px(5.0))
        .rounded(px(5.0))
        .bg(rgb(NAVY))
        .text_color(fill(PALE))
        .text_size(px(10.0))
        .line_height(px(15.0))
        .font_weight(FontWeight::BOLD)
        .child((n + 1).to_string())
}

/// A button; the main one of its place is filled: blue, since amber is for
/// what needs the user (`asking`; before, every main one was amber).
pub(super) fn mbtn(id: impl Into<SharedString>, label: &str, primary: bool, key: Option<usize>) -> gpui::Stateful<gpui::Div> {
    button(id.into(), label, primary.then(look::before), key)
}

/// The main button where the user is what is waited for: amber.
pub(super) fn asking(id: impl Into<SharedString>, label: &str) -> gpui::Stateful<gpui::Div> {
    button(id.into(), label, Some(true), None)
}

/// `main`: it is the main one, and whether it is amber.
fn button(id: SharedString, label: &str, main: Option<bool>, key: Option<usize>) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id.clone())
        .debug_selector(|| id.to_string())
        .reach_filled(main.is_some())
        .flex_none()
        .max_w_full()
        .gap(px(8.0))
        .items_center()
        .px(px(14.0))
        .py(px(7.0))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .map(|el| match main {
            Some(true) => el.bg(fill(AMBER)).border_color(fill(AMBER)).text_color(rgb(NAVY)).hover(|s| s.bg(fill(0xffd98a))),
            Some(false) => el.bg(fill(CYAN)).border_color(fill(CYAN)).text_color(rgb(NAVY)).hover(|s| s.bg(fill(PALE))),
            None => el.border_color(rgba(LINE)).hover(|s| s.bg(rgba(SOFT))),
        })
        .children(key.map(kbd))
        .child(div().min_w_0().child(label.to_string()))
}

/// The buttons of a card, side by side, wrapping.
pub(super) fn acts_row() -> gpui::Div {
    h_flex().flex_wrap().gap(px(8.0)).items_center()
}

/// For a button that sends, removes or takes back: it does so once. The
/// second click of a double one was meant for what stood there before, and
/// by then its question, or the next one's button, stands there.
pub(super) trait Once: gpui::StatefulInteractiveElement {
    fn on_press(self, f: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static) -> Self {
        self.on_click(move |ev, window, cx| if ev.click_count() < 2 { f(ev, window, cx) })
    }
}
impl<E: gpui::StatefulInteractiveElement> Once for E {}

/// The little x that takes a card off the queue.
pub(super) fn dismiss_mark(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    glyph_mark(id, IconName::Close)
}

/// Minimizes the full window into the orb: a round switch on the glass, as
/// tall as the pills beside it (`tg`), its line in the middle.
pub(super) fn minimize_mark(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .reach()
        .flex_none()
        .size(px(28.0))
        .rounded_full()
        .border_1()
        .border_color(rgba(LINE))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(glass().muted)
        .hover(|s| s.bg(rgba(SOFT)).text_color(glass().text))
        .active(|s| s.bg(rgba(0xffffff2b)))
        .child(Icon::new(IconName::Minus).small())
}

fn glyph_mark(id: impl Into<SharedString>, icon: IconName) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(|| id.to_string())
        .reach()
        .flex_none()
        .p(px(3.0))
        .rounded_full()
        .cursor_pointer()
        .text_color(glass().faint)
        .hover(|s| s.bg(rgba(SOFT)))
        .child(Icon::new(icon).xsmall())
}

/// A space's mark, `size` points across: an amber count, the same as an
/// outline when it is muted, a pulse while it works, a tick at rest. `key`
/// names the pulse (one animation per mark).
pub(super) fn sign(chip: Chip, size: f32, key: impl Into<SharedString>) -> AnyElement {
    let mark =
        div().size(px(size)).flex_none().rounded_full().flex().items_center().justify_center().text_size(px((size * 0.6).round())).font_weight(FontWeight::BOLD);
    match chip {
        Chip::Yours(n) => mark.bg(fill(AMBER)).text_color(rgb(NAVY)).child(n.to_string()).into_any_element(),
        Chip::Muted(n) => mark.border_1().border_color(rgb(AMBER)).text_color(rgb(AMBER)).child(n.to_string()).into_any_element(),
        Chip::Stands => mark.child(div().size(px(9.0)).rounded_full().bg(rgb(AMBER))).into_any_element(),
        // Still: a pulse redraws the whole window sixty times a second for as long as it is open.
        Chip::Working if !look::before() => mark.child(div().size(px(9.0)).rounded_full().bg(rgb(CYAN))).into_any_element(),
        Chip::Working => mark
            .child(div().size(px(9.0)).rounded_full().bg(rgb(CYAN)).with_animation(
                key.into(),
                Animation::new(Duration::from_millis(1800)).repeat().with_easing(pulsating_between(0.3, 1.0)),
                |el, d| el.opacity(d),
            ))
            .into_any_element(),
        Chip::Done => mark.text_color(rgb(DONE)).child("✓").into_any_element(),
    }
}

/// A small switch on the glass (`Full window`, `Follow`, a setup): pale when it is on.
pub(super) fn tg(id: impl Into<SharedString>, text: &str, on: bool) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(|| id.to_string())
        .reach_filled(on)
        .flex_none()
        .px(px(12.0))
        .py(px(5.0))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .when(on, |el| el.bg(fill(PALE)).border_color(fill(PALE)).text_color(rgb(NAVY)))
        .when(!on, |el| el.border_color(rgba(LINE)).text_color(glass().muted).hover(|s| s.bg(rgba(SOFT))))
        .child(text.to_string())
}

/// Whether the panel names a space under what goes on: one that rests, or a
/// muted one with a card (its card is in no queue). The others have a row or a card.
fn chip_shows(chip: Chip) -> bool {
    matches!(chip, Chip::Done | Chip::Muted(_))
}

/// What a card offers, in one string: which decision it is, whose question
/// it shows, its answers in order, its PRs. While this stays the same, a
/// number means the same thing.
pub(super) fn face(d: &Decision) -> String {
    let options: Vec<&str> = d.options.iter().map(|o| o.label.as_str()).collect();
    let prs: Vec<&str> = d.prs.iter().map(|p| p.key.as_str()).collect();
    format!("{}|{}|{}|{}", d.id, d.question_id.as_deref().unwrap_or(""), options.join("\u{1f}"), prs.join("\u{1f}"))
}

/// A card has shown the same answers for long enough (`shown_ms`) that a
/// number key is meant for it, not for the one whose place it just took.
pub(super) fn settled(shown_ms: u64) -> bool {
    shown_ms >= super::still::STOOD_MS
}

/// The option a key answers: a bare digit (1 is the first; a Persian or
/// Arabic keyboard's digits too), while the message is empty and no "Other"
/// field has the keyboard.
pub(super) fn answer_key(key: &str, modified: bool, message_empty: bool, other_focused: bool) -> Option<usize> {
    if modified || !message_empty || other_focused {
        return None;
    }
    let mut chars = key.chars();
    let (Some(d), None) = (chars.next(), chars.next()) else { return None };
    [('1', '9'), ('۱', '۹'), ('١', '٩')].iter().find(|(one, nine)| (*one..=*nine).contains(&d)).map(|(one, _)| d as usize - *one as usize)
}

/// What the user last asked the tower, and what it said back.
#[derive(Debug, PartialEq)]
pub(super) struct Reply {
    pub asked: String,
    /// None while the tower still works on it.
    pub reply: Option<String>,
    /// When it was asked (Unix ms): which request this is.
    pub at: u64,
    /// What the tower opened in answer to it (`crate::acts`): its receipt.
    pub act: Option<ActShown>,
}

/// An act as the reply shows it: its line, what was assumed as chips, and
/// whether it can still be undone; once undone, how it closed.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct ActShown {
    pub id: String,
    pub line: String,
    /// What was assumed: (the chip's words, why).
    pub chips: Vec<(String, String)>,
    pub undone: bool,
    /// Undo is offered (false: undone, or work would be lost).
    pub can_undo: bool,
    /// Why undoing it needs more than a tap.
    pub why: Option<String>,
    /// What undoing it came to.
    pub closing: Option<String>,
}

impl ActShown {
    /// An act as the tower holds it now (`state.json`'s `acts`).
    pub fn of_view(v: &Value) -> Option<ActShown> {
        Some(ActShown {
            id: v["id"].as_str()?.to_string(),
            line: v["line"].as_str().unwrap_or("").to_string(),
            chips: v["assumed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| Some((c["value"].as_str().filter(|v| !v.is_empty())?.to_string(), c["why"].as_str().unwrap_or("").to_string())))
                .collect(),
            undone: v["state"] == "undone",
            can_undo: v["state"] != "undone" && v["undo"]["possible"] == true,
            why: v["undo"]["why"].as_str().map(String::from),
            closing: v["closing"].as_str().map(String::from),
        })
    }

    /// The act a request's history entries tell of (`kind: act`, in order):
    /// as the tower holds it now (`acts`), else as its last entry left it,
    /// with nothing to undo.
    pub fn of_entries(entries: &[&Entry], acts: &[Value]) -> Option<ActShown> {
        let last = entries.last()?;
        let id = last.id.as_deref()?;
        if let Some(now) = acts.iter().find(|a| a["id"].as_str() == Some(id)) {
            return Self::of_view(now);
        }
        let mut v = crate::chat::act_of_entry(last);
        if v["line"].is_null() {
            v["line"] = json!(entries.iter().rev().find(|e| e.status.as_deref() != Some("undone")).map(|e| e.text.clone()).unwrap_or_default());
        }
        Self::of_view(&v)
    }
}

/// The latest request and the first answer after it, while they are news:
/// until `REPLY_FRESH_MS` after the answer (or after asking, with none yet).
/// `space`: what was asked of that space's tower and what it said; `None`:
/// of the main tower.
///
/// - The answer is the tower's reply or the receipt it was told (`answer`,
///   `receipt`); never what was only written down (`record`: a note, a
///   receipt kept for the record).
/// - While spaces have no tower of their own, what is typed in a space's
///   view goes to the main tower with the space named in front (`cli::
///   in_space`): that request, and the reply to it, are that space's here.
#[cfg(test)]
pub(super) fn last_reply(entries: &[Entry], now_ms: u64, space: Option<&str>) -> Option<Reply> {
    last_reply_with(entries, now_ms, space, &[])
}

/// `last_reply`, with the acts as the tower holds them now (`state.json`'s
/// `acts`): what it opened in answer to the request shows with the reply,
/// as it is now (undone, or no longer to be undone lightly).
pub(super) fn last_reply_with(entries: &[Entry], now_ms: u64, space: Option<&str>, acts: &[Value]) -> Option<Reply> {
    let of = |e: &Entry| e.space.as_deref().filter(|s| !s.is_empty()).map(String::from);
    let named = space.map(|s| super::cli::in_space(s, ""));
    // What the request says, if it is this view's.
    let mine = |e: &Entry| -> Option<String> {
        if e.kind != "request" || e.held || e.record {
            return None;
        }
        match (space, of(e)) {
            (None, None) => Some(e.text.trim().to_string()),
            (Some(s), Some(es)) if es == s => Some(e.text.trim().to_string()),
            (Some(_), None) => e.text.trim().strip_prefix(named.as_deref()?.trim_end()).map(|rest| rest.trim().to_string()),
            _ => None,
        }
    };
    let (i, asked, text) = entries.iter().enumerate().rev().find_map(|(i, e)| mine(e).map(|text| (i, e, text)))?;
    // Its answer comes from the tower that was asked: a space's own answers
    // as that space; the main one's carry no space (a receipt may name the
    // space its request was about).
    let from = of(asked);
    let answer = entries[i + 1..].iter().find(|e| {
        matches!(e.kind.as_str(), "answer" | "receipt") && !e.record && !e.held && !e.text.trim().is_empty() && (of(e) == from || (from.is_none() && e.kind == "receipt"))
    });
    // What the tower opened for it: its receipt, whenever its words come.
    let opened: Vec<&Entry> = entries[i + 1..]
        .iter()
        .filter(|e| e.kind == "act" && !e.record && e.act.as_ref().is_some_and(|a| a["request_at"].as_u64() == Some(asked.at)))
        .collect();
    let act = ActShown::of_entries(&opened, acts);
    let latest = answer.map(|a| a.at).into_iter().chain(opened.last().map(|e| e.at)).max().unwrap_or(asked.at);
    if now_ms.saturating_sub(latest) >= REPLY_FRESH_MS {
        return None;
    }
    Some(Reply {
        asked: if text.is_empty() && !asked.attachments.is_empty() { "(files)".into() } else { text },
        reply: answer.map(|a| a.text.trim().to_string()),
        at: asked.at,
        act,
    })
}

/// `space › session` (the session that waits on it), or whichever of the two is known.
pub(super) fn whereabouts(d: &Decision) -> String {
    let name = d.lead().map(|s| s.label()).unwrap_or("");
    match (d.space.is_empty(), name.is_empty()) {
        (false, false) => format!("{} › {name}", d.space),
        (false, true) => d.space.clone(),
        (true, _) => name.to_string(),
    }
}

// ---------------------------------------------------------------------------
// The model, as this panel sees it.

impl Panel {
    /// Every decision, in queue order (none while the tower is off). What
    /// was dismissed or merged here is gone at once, and an answer given
    /// here counts as going in, before the daemon says so.
    pub(super) fn decisions(&self, cx: &App) -> Vec<Decision> {
        let t = self.tower.read(cx);
        if !t.alive {
            return vec![];
        }
        let state = t.state.as_ref().unwrap_or(&Value::Null);
        let acts = &t.acts;
        let mut all = model::decisions(state, &t.prs, &|addr| self.space_of(addr), history::now_ms());
        all.retain_mut(|d| {
            if acts.dismissed.contains(&d.id) || d.question_id.as_ref().is_some_and(|q| acts.dismissed.contains(q)) {
                return false;
            }
            // Put on hold here a moment ago: out of the queue already.
            if self.hold.holding(&d.id) || acts.held_here(&d.id) {
                return false;
            }
            if d.kind == Kind::Merge && d.prs.iter().any(|p| acts.merged.contains(&p.key())) {
                d.prs.retain(|p| !acts.merged.contains(&p.key()));
                if d.prs.is_empty() {
                    return false;
                }
                d.title = model::merge_title(d.prs.len());
            }
            let sending = acts.sent.contains(&d.id) || d.question_id.as_ref().is_some_and(|q| acts.sent.contains(q));
            // One the tower merges right now asks nothing either.
            let merging = !look::before() && d.kind == Kind::Merge && super::prchip::Run::of(state, &d.id).is_some_and(|r| !r.over);
            if d.state == Stage::Open && (sending || merging) {
                d.state = Stage::Answering;
            }
            true
        });
        all
    }

    /// The spaces as missions, with what each needs and its switches as
    /// they stand (what was just set here counts before the state says so).
    pub(super) fn missions(&self, all: &[Decision], cx: &App) -> Missions {
        let t = self.tower.read(cx);
        let known = crate::spaces::known(&self.live, &self.entries, &t.spaces);
        // While the tower is off its last word on the missions is stale:
        // Herdr's own spaces and `spaces.json` are read instead.
        let state = t.state.as_ref().filter(|_| t.alive).unwrap_or(&Value::Null);
        let mut m = model::missions(state, &t.spaces, &self.live, &known, all);
        m.mark(&t.follows, &model::muted_spaces(all, state, &t.mutes, &t.marks), &t.marks);
        if !look::before() {
            let mut answering = super::questions::answered_by_tower(state);
            answering.extend(t.stopped.just(history::now_ms()));
            m.stand(all, &model::held(state), &answering, &model::asked(state));
        }
        m
    }

    /// The question set behind a decision, if it has one that is still open:
    /// of the open card as that shows it (`held`).
    pub(super) fn set_of(&self, d: &Decision, cx: &App) -> Option<QuestionSet> {
        self.live_set(d, cx).map(|set| self.held_set(d, set))
    }

    /// The same as the tower has it now.
    pub(super) fn live_set(&self, d: &Decision, cx: &App) -> Option<QuestionSet> {
        let id = d.question_id.as_ref()?;
        self.open_sets(cx).into_iter().find(|s| &s.id == id)
    }

    pub(super) fn pick(&mut self, id: &str, cx: &mut Context<Self>) {
        self.tower.update(cx, |t, cx| {
            t.deck.pick(id);
            cx.notify();
        });
        cx.notify();
    }

    /// A decision that isn't a question set or a merge: one of its options,
    /// by its place (`tower answer <id> --choice <n>`).
    fn answer_plain(&mut self, id: &str, choice: usize, label: &str, cx: &mut Context<Self>) {
        // With what the card showed at that number: the tower refuses it if that changed meanwhile.
        self.answer_decision(id, json!({ "choice": choice, "label": label }), label, label, cx);
    }

    /// The same, in the user's own words (`tower answer <id> --other "…"`):
    /// what the card's "Other" field holds, with the files dropped on it.
    pub(super) fn answer_words(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(field) = self.asks.other_of_card(id) else { return };
        let (text, files) = super::message_parts(&field.read(cx).content());
        if text.is_empty() && files.is_empty() {
            return;
        }
        let kept: Vec<String> = files.iter().map(|p| history::keep_attachment(p).display().to_string()).collect();
        let said = text.lines().next().unwrap_or("").to_string();
        self.asks.close_other();
        // It went: what was typed for it is not kept.
        crate::unsent::clear(&crate::unsent::Key::others_of(id));
        // A merge card: more for its PRs, to their sessions; the card stays for the merge.
        if let Some(d) = self.decisions(cx).into_iter().find(|d| d.id == id && d.kind == Kind::Merge) {
            self.asks.forget_typed(id);
            // A change asked for (a fix): what was asked before it on this card is over.
            self.forget_merge_steps(&d, cx);
            self.send_pr_words(id, history::compose(&text, &kept), "it makes the change on the PR, and the card stays for the merge", cx);
            return;
        }
        // What auto-merge covers: only its buttons switch it, so words leave the card where it is.
        let whole = history::compose(&text, &kept);
        if self.decisions(cx).iter().any(|d| d.id == id && words_leave_it(d, &whole)) {
            self.asks.forget_typed(id);
            self.send_pr_words(id, whole, "nothing is switched until you press one of the card's buttons", cx);
            return;
        }
        // Words with files are for this once, and what may be a question is no rule; plain words can be one.
        let answer = if kept.is_empty() && !crate::asked_back::may_ask(&text) { text.trim().to_string() } else { String::new() };
        if !look::before() {
            let rule = self.decisions(cx).iter().find(|d| d.id == id).and_then(|d| model::rule_offer(d, &answer));
            let body = json!({ "other": history::compose(&text, &kept), "by": "mac" });
            self.leave(id, format!("“{said}”"), rule, model::Send::Answer { target: id.to_string(), body }, cx);
            return;
        }
        self.answer_decision(id, json!({ "other": history::compose(&text, &kept) }), &format!("“{said}”"), &answer, cx);
    }

    /// Sends words typed on merge card `id` to its PRs' sessions (the
    /// daemon's `Act::PrNote`): the card stays open, and shows them as sent.
    /// `then`: what comes of it, for the line that says it went.
    fn send_pr_words(&mut self, id: &str, words: String, then: &'static str, cx: &mut Context<Self>) {
        let short: String = words.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
        self.status = Some((true, format!("Sending: “{short}”")));
        let task = cx.background_executor().spawn({
            let id = id.to_string();
            async move { crate::answers::answer(&id, json!({ "other": words, "by": "mac" }), true) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match result {
                    // It may ask something: the card says so in a moment, or its session has it.
                    Ok(v) if v["reading"] == true => (true, format!("Reading “{short}”: a question goes to the tower and stays on the card, a change goes to the PR's session")),
                    Ok(v) => {
                        let to: Vec<&str> = v["to"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        (true, format!("Sent to {}: {then}", if to.is_empty() { "its session".to_string() } else { to.join(", ") }))
                    }
                    Err(e) => (false, format!("Not sent: {e:#}")),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Sends a decision's answer through the daemon; `said` is what its
    /// receipt names, `answer` the answer in words (what a rule would say).
    fn answer_decision(&mut self, id: &str, body: Value, said: &str, answer: &str, cx: &mut Context<Self>) {
        let body = self.signed(body);
        if !self.act(cx, |a| a.sent.insert(id.to_string())) {
            return;
        }
        let text = model::receipt_text(said);
        // "Make it a rule", where the answer may become one.
        let rule = self.decisions(cx).iter().find(|d| d.id == id).and_then(|d| model::rule_offer(d, answer));
        self.tower.update(cx, |t, cx| {
            t.deck.answered_with(id, text, rule);
            cx.notify();
        });
        let id = id.to_string();
        let task = cx.background_executor().spawn({
            let id = id.clone();
            async move { crate::answers::answer(&id, body, true) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.act(cx, |a| a.sent.remove(&id));
                if let Err(e) = result {
                    this.tower.update(cx, |t, _| t.deck.retract(&id));
                    this.status = Some((false, format!("{e:#}")));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A number key on the open card (`n`: 0 for key 1). False when the
    /// card has no such answer: the key is typed as any other.
    pub(super) fn press_number(&mut self, n: usize, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.shown_open.clone() else { return false };
        let all = self.decisions(cx);
        let Some(d) = all.iter().find(|d| d.id == id && d.yours()) else { return false };
        if !look::before() {
            let Some(a) = self.card_answers(d, cx).into_iter().nth(n) else { return false };
            // Out of view, or not what is drawn any more: nobody read it there. The key does nothing.
            if self.in_view.borrow().contains(&n) {
                self.press_answer(d, n, a.press, cx);
            }
            return true;
        }
        if d.kind == Kind::Merge && !d.prs.is_empty() {
            let Some((_, _, act)) = self.merge_acts(d, cx).into_iter().nth(n) else { return false };
            self.merge_act(d, act, cx);
            return true;
        }
        if let Some(set) = self.set_of(d, cx) {
            let Some(key) = self.ask_keys(&set).into_iter().nth(n) else { return false };
            self.ask_key(&set, key, cx);
            return true;
        }
        // Blocked on what the tower can't read: 1 shows it in Herdr, as its button does.
        if d.kind == Kind::Blocked {
            let Some(a) = blocked_address(d) else { return false };
            if n != 0 {
                return false;
            }
            self.show_in_herdr(&a, cx);
            return true;
        }
        let Some(o) = d.options.get(n) else { return false };
        self.answer_plain(&d.id, n, &o.label, cx);
        true
    }

    /// `HERDER_TOWER_ORB_KEYS` (see `crate::orb`): the card's field for its
    /// own words, opened as a click on it does, with the keyboard.
    /// `hold-<id>`: its Hold's field instead, as a click on Hold opens it.
    pub(crate) fn keys_open(&mut self, id: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        // `input`: the message field itself, as a click in it gives it the keyboard.
        if id == "input" {
            self.text.update(cx, |s, cx| s.focus(window, cx));
            eprintln!("[orb] HERDER_TOWER_ORB_KEYS: input: the message field is open");
            return;
        }
        if let Some(held) = id.strip_prefix("hold-") {
            self.keys_hold(held, window, cx);
            return;
        }
        if !self.decisions(cx).iter().any(|d| d.id == id) && !self.open_sets(cx).iter().any(|s| s.id == id) {
            eprintln!("[orb] HERDER_TOWER_ORB_KEYS: no open card {id}");
            return;
        }
        // A merge card's field asks for more on its PR (its words go to the PR's session).
        let merge = self.decisions(cx).iter().any(|d| d.id == id && d.kind == Kind::Merge);
        self.open_other(id, 0, if merge { "What more for this PR? Enter sends it to its session" } else { "Your answer: type it, or talk (Control)" }, window, cx);
        eprintln!("[orb] HERDER_TOWER_ORB_KEYS: {id}: its field is open");
    }

    /// `HERDER_TOWER_ORB_KEYS`: what the card's field holds now, and whether its answer went.
    pub(crate) fn keys_report(&mut self, id: &str, after: &str, cx: &mut Context<Self>) {
        if id == "input" {
            let scope = self.tower.read(cx).nav.scope.clone();
            eprintln!("[orb] HERDER_TOWER_ORB_KEYS: input after {after}: field {:?}, the window shows {scope:?}", self.text.read(cx).value().to_string());
            return;
        }
        if let Some(held) = id.strip_prefix("hold-") {
            let (field, on_hold) = self.hold_report(held, cx);
            eprintln!("[orb] HERDER_TOWER_ORB_KEYS: {id} after {after}: field {:?}, on hold: {on_hold}", field.as_deref().unwrap_or("(closed)"));
            return;
        }
        let field = self.asks.other_of_card(id).map(|f| f.read(cx).value().to_string());
        let sent = self.tower.read(cx).acts.sent.contains(id);
        eprintln!("[orb] HERDER_TOWER_ORB_KEYS: {id} after {after}: field {:?}, answer sent: {sent}", field.as_deref().unwrap_or("(closed)"));
    }

    /// `HERDER_TOWER_ORB_ANSWER` (see `crate::orb`): answers the card `id`
    /// with its option `choice` as a click on it does; `rule`: then takes its
    /// receipt's "Make it a rule", two seconds after.
    pub(crate) fn answer_from_start(&mut self, id: &str, choice: usize, rule: bool, cx: &mut Context<Self>) {
        let Some(d) = self.decisions(cx).into_iter().find(|d| d.id == id && d.yours()) else {
            eprintln!("[orb] HERDER_TOWER_ORB_ANSWER: no open card {id}");
            return;
        };
        // A merge card: its button `choice` (the first asks about a PR; nothing merges before Confirm).
        if d.kind == Kind::Merge && !d.prs.is_empty() {
            match self.merge_acts(&d, cx).into_iter().nth(choice) {
                Some((_, _, act)) => self.merge_act(&d, act, cx),
                None => eprintln!("[orb] HERDER_TOWER_ORB_ANSWER: {id} has no button {choice}"),
            }
            return;
        }
        // A blocked card: its one button, Show in Herdr.
        if d.kind == Kind::Blocked {
            match blocked_address(&d).filter(|_| choice == 0) {
                Some(a) => self.show_in_herdr(&a, cx),
                None => eprintln!("[orb] HERDER_TOWER_ORB_ANSWER: {id} has no button {choice}"),
            }
            return;
        }
        let Some(o) = d.options.get(choice) else {
            eprintln!("[orb] HERDER_TOWER_ORB_ANSWER: {id} has no option {choice}");
            return;
        };
        self.answer_plain(&d.id, choice, &o.label.clone(), cx);
        if rule {
            let id = d.id.clone();
            cx.spawn(async move |this, cx| {
                // Its receipt shows once the answer has landed.
                for _ in 0..20 {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    let taken = this.update(cx, |this, cx| {
                        let offer = this.tower.read(cx).deck.receipts(history::now_ms()).into_iter().find(|r| r.id == id).and_then(|r| r.rule.clone());
                        match offer {
                            Some(offer) => {
                                this.make_rule(&id, offer, cx);
                                true
                            }
                            None => false,
                        }
                    });
                    if taken.unwrap_or(true) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// "Make it a rule" on a receipt: asks the tower of that space, as a
    /// typed request would, to make the answer a standing rule. The tower's
    /// own behavior flow does the rest (it shows what changed, and can be undone).
    pub(super) fn make_rule(&mut self, id: &str, offer: model::RuleOffer, cx: &mut Context<Self>) {
        let now = history::now_ms();
        self.tower.update(cx, |t, cx| {
            t.deck.rule_asked(id, now);
            cx.notify();
        });
        let task = cx.background_executor().spawn(async move { super::cli::ask(offer.space.as_deref(), &offer.text) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.status = Some((false, e));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Undo on a reply's receipt (`tower undo <id>`; `force`: though work
    /// would be lost). A refusal shows why, with "Undo anyway".
    fn undo_act(&mut self, id: &str, force: bool, cx: &mut Context<Self>) {
        if self.undoing.is_some() {
            return;
        }
        self.undoing = Some(id.to_string());
        self.undo_note = None;
        let act = id.to_string();
        let task = cx.background_executor().spawn({
            let act = act.clone();
            async move {
                let mut args = vec!["undo", act.as_str(), "--json"];
                if force {
                    args.push("--force");
                }
                super::cli::tower(&args)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.undoing = None;
                if let Err(e) = result {
                    this.undo_note = Some((act, undo_refusal(&e)));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// While a receipt shows: draw again soon, so it goes on time.
    pub(super) fn tick_receipts(&mut self, cx: &mut Context<Self>) {
        if self.receipt_tick.is_some() {
            return;
        }
        self.receipt_tick = Some(cx.spawn(async move |this, cx: &mut AsyncApp| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let _ = this.update(cx, |this, cx| {
                this.receipt_tick = None;
                cx.notify();
            });
        }));
    }
}

// ---------------------------------------------------------------------------
// Drawing it.

impl Panel {
    /// How things stand, in a line: what is the user's (in amber) and how
    /// many spaces work; or that the tower is off, starting or listening.
    pub(super) fn status_el(&self, all: &[Decision], missions: &Missions, cx: &App) -> AnyElement {
        let t = self.tower.read(cx);
        let phase = if t.starting.is_some() { "starting" } else { t.phase() };
        match phase {
            "off" => div().child("Off").into_any_element(),
            "starting" => div().child("Starting…").into_any_element(),
            "listening" | "armed" => div().child("Listening…").into_any_element(),
            _ => {
                let (mine, rest) = model::status_line(model::yours(&model::main_queue(all, &missions.muted())), missions.working());
                h_flex()
                    .gap(px(5.0))
                    .children(mine.map(|n| div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(AMBER)).child(n)))
                    .child(div().min_w_0().truncate().child(rest))
                    .into_any_element()
            }
        }
    }

    /// "Tower", Mute and Full window, and the status line.
    pub(super) fn home_header(&mut self, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> AnyElement {
        if !look::before() {
            return self.home_head(all, missions, cx);
        }
        let g = glass();
        let status = self.status_el(all, missions, cx);
        let t = self.tower.read(cx);
        let phase = if t.starting.is_some() { "starting" } else { t.phase() };
        // What hovering the orb said, without what the status line says already.
        let mut glance = t.glance();
        if matches!(phase, "off" | "starting" | "listening" | "armed" | "idle") && !glance.is_empty() {
            glance.remove(0);
        }
        if let Some(waits) = self.waits_words(cx) {
            glance.insert(0, waits);
        }
        let t = self.tower.read(cx);
        let (alive, muted, open) = (t.alive, t.muted(), t.full.is_some() && !t.full_hidden);
        v_flex()
            .px(px(20.0))
            .pt(px(20.0))
            .pb(px(10.0))
            .gap(px(3.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().text_size(px(20.0)).font_weight(FontWeight::SEMIBOLD).child("Tower"))
                    // The tower-wide mute (`tower mute`): nothing is said, on the Mac or a phone.
                    .when(alive, |el| {
                        el.child(tg("mute", if muted { "Muted" } else { "Mute" }, muted).on_click(cx.listener(|_, _, _, cx| crate::orb::toggle_mute(cx))))
                    })
                    .child(tg("full-window", "Full window", open).on_click(cx.listener(|this, _, window, cx| {
                        let beside = crate::orb::mac::Win::of(window).map(|w| w.frame());
                        crate::orb::toggle_full(&this.tower.clone(), beside, cx);
                    }))),
            )
            .child(div().text_sm().text_color(g.muted).child(status))
            // (Its line is always there: what comes and goes on it moves no card.)
            .child(div().h(px(16.0)).text_size(px(12.0)).line_height(px(16.0)).text_color(g.faint).truncate().child(glance.join(" · ")))
            .children(self.phone_hint(cx))
            .into_any_element()
    }

    /// The floating panel's head in two lines that never change their height:
    /// how many need you, Mute and the full window; under it what was just
    /// answered (with Undo), or what else goes on.
    fn home_head(&mut self, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let t = self.tower.read(cx);
        let (alive, muted, open) = (t.alive, t.muted(), t.full.is_some() && !t.full_hidden);
        let (title, line) = self.head_words(all, missions, cx);
        let round = |id: &'static str, icon: Icon, on: bool, tip: &'static str| {
            div()
                .id(id)
                .reach()
                .size(px(30.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .text_color(if on { g.text } else { g.muted })
                .when(on, |el| el.bg(rgba(CARD)))
                .hover(|s| s.bg(rgba(SOFT)).text_color(glass().text))
                .child(icon.small())
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
        };
        v_flex()
            .px(px(20.0))
            .pt(px(14.0))
            .pb(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(title.flex_1())
                    // The tower-wide mute (`tower mute`): nothing is said, on the Mac or a phone.
                    .when(alive, |el| {
                        let (icon, tip) = if muted { (Icon::default().data(SPEAKER_OFF), "Muted: it says nothing. Click to let it speak") } else { (Icon::default().data(SPEAKER), "Mute: it says nothing, here or on the phone") };
                        el.child(round("mute", icon, muted, tip).on_click(cx.listener(|_, _, _, cx| crate::orb::toggle_mute(cx))))
                    })
                    .child(round("full-window", Icon::new(IconName::Maximize), open, "Full window").on_click(cx.listener(|this, _, window, cx| {
                        let beside = crate::orb::mac::Win::of(window).map(|w| w.frame());
                        crate::orb::toggle_full(&this.tower.clone(), beside, cx);
                    }))),
            )
            .child(line)
            .children(self.phone_hint(cx))
            .into_any_element()
    }

    /// The first screen's two lines, the panel's and All spaces': how many
    /// need you; under it what was just answered (with Undo), or what else
    /// goes on. They never change their height.
    pub(super) fn head_words(&mut self, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> (gpui::Div, AnyElement) {
        let phase = {
            let t = self.tower.read(cx);
            if t.starting.is_some() { "starting".to_string() } else { t.phase().to_string() }
        };
        let queue = model::main_queue(all, &missions.muted());
        let (n, _) = model::status_line(model::yours(&queue), 0);
        let (title, amber) = match (phase.as_str(), n) {
            ("off", _) => ("The tower is off".to_string(), false),
            ("starting", _) => ("Starting…".into(), false),
            ("listening" | "armed", _) => ("Listening…".into(), false),
            (_, Some(n)) => (n, true),
            (_, None) => ("Nothing needs you".into(), false),
        };
        let line = match self.answered_line(cx) {
            Some(line) => line,
            None if phase == "off" => div().truncate().child("Your sessions keep running").into_any_element(),
            None => match self.urgent_line(&queue, cx) {
                Some(line) => line,
                None => self.glance(missions, cx),
            },
        };
        (
            div().text_size(px(20.0)).line_height(px(28.0)).font_weight(FontWeight::SEMIBOLD).when(amber, |el| el.text_color(rgb(AMBER))).child(title),
            div().h(px(22.0)).text_size(px(13.0)).line_height(px(20.0)).text_color(glass().muted).child(line).into_any_element(),
        )
    }

    /// The label over `queue`; in its place, while it shows, what was just
    /// answered, or that something more urgent than the open card came in.
    pub(super) fn queue_label(&mut self, label: &str, queue: &[Decision], cx: &mut Context<Self>) -> AnyElement {
        if look::before() {
            return bay_label(label).into_any_element();
        }
        let line = self.answered_line(cx).or_else(|| self.urgent_line(queue, cx));
        div().h(px(22.0)).px(px(4.0)).child(match line {
            Some(line) => line,
            None => div().text_size(px(13.0)).line_height(px(20.0)).text_color(glass().muted).child(label.to_string()).into_any_element(),
        })
        .into_any_element()
    }

    /// A queue as its cards: the open card (tagged `Next` or `Picked` when
    /// `tagged`), what was just answered (for a moment), the answers on their
    /// way into a session, and the rest as rows under `rest_label`. Whatever
    /// comes and goes stands under the open card: nothing pushes it.
    /// `empty` is said when there is nothing. The open card is the one the
    /// number keys answer.
    pub(super) fn queue_items(
        &mut self,
        queue: &[Decision],
        tagged: bool,
        rest_label: &dyn Fn(usize) -> String,
        empty: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !look::before() {
            return self.cards(queue, !tagged, empty, cx);
        }
        let g = glass();
        let now = history::now_ms();
        let over = self.just_over(queue, cx);
        let (focus, picked, receipts): (Option<String>, Option<String>, Vec<model::Receipt>) = {
            let deck = &self.tower.read(cx).deck;
            (deck.at(queue), deck.focus.clone(), deck.receipts(now).into_iter().cloned().collect())
        };
        let open = model::open_card(queue, focus.as_deref()).filter(|_| over.is_none()).cloned();
        if let Some(d) = &open {
            // It stays until it is answered or left, whatever comes in.
            self.tower.update(cx, |t, _| t.deck.shows(&d.id));
        }
        let open = self.holds(open, cx);
        self.shown_open = open.as_ref().map(|d| d.id.clone());
        self.shown_queue = queue.iter().filter(|d| d.yours()).map(|d| d.id.clone()).collect();
        // Since when it shows just these answers (see `settled`, `meant`).
        let now_face = open.as_ref().map(|d| self.offer_of(d, cx));
        if self.shown_face.as_ref().map(|(f, _)| f) != now_face.as_ref() {
            self.shown_face = now_face.map(|f| (f, std::time::Instant::now()));
        }
        // The same for what a merge card asks: another card, another step or another set of PRs is a new question.
        let asks = open.as_ref().filter(|d| d.kind == Kind::Merge && !d.prs.is_empty()).and_then(|d| Some(format!("{}|{:?}", d.id, self.merge_acts(d, cx).first()?.2)));
        if self.merge_face.as_ref().map(|(f, _)| f) != asks.as_ref() {
            self.merge_face = asks.map(|f| (f, std::time::Instant::now()));
        }
        let mut items: Vec<AnyElement> = vec![];
        if let Some(d) = &open {
            let tag = if !tagged { "" } else if picked.as_deref() == Some(d.id.as_str()) { model::tag(queue, d) } else { "Next" };
            let card = self.decision_card(d, tag, now, cx);
            items.push(self.spot(card));
        }
        let place = open.is_some() || over.is_some();
        items.extend(over.map(|el| self.spot(el)));
        if !receipts.is_empty() {
            self.tick_receipts(cx);
        }
        // What was just answered, for a moment; with "Make it a rule" where the answer may become one.
        for r in receipts {
            let rule = r.rule.clone().map(|offer| {
                let id = r.id.clone();
                let el = div()
                    .id(SharedString::from(format!("rule-{}", r.id)))
                    .debug_selector(|| format!("rule-{}", r.id))
                    .flex_none()
                    .px(px(10.0))
                    .py(px(2.0))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba(LINE))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(g.text)
                    .hover(|s| s.bg(rgba(CARD)))
                    .child("Make it a rule");
                self.stands_for(super::still::Takes::Beside, el, format!("rule-{}", r.id), None, "Make it a rule", cx, move |this, cx| this.make_rule(&id, offer.clone(), cx))
            });
            items.push(
                h_flex()
                    .w_full()
                    .gap(px(10.0))
                    .items_center()
                    .px(px(14.0))
                    .py(px(11.0))
                    .rounded(px(18.0))
                    .bg(rgba(SOFT))
                    .border_1()
                    .border_color(rgba(LINE))
                    .text_size(px(13.0))
                    .text_color(g.muted)
                    .child(div().flex_none().font_weight(FontWeight::BOLD).text_color(rgb(DONE)).child("✓"))
                    .child(div().flex_1().min_w_0().child(r.text.clone()))
                    .children(rule)
                    .into_any_element(),
            );
        }
        // Answers on their way into a session. (One that waits for a turn to end has its own line: `answers_waiting`.)
        let waiting = model::waiting_answers(self.tower.read(cx).state.as_ref().unwrap_or(&serde_json::Value::Null), None);
        for d in queue.iter().filter(|d| d.state == Stage::Answering && !waiting.iter().any(|w| w.target() == d.id)) {
            items.push(self.sending_card(d, cx));
        }
        if place {
            let rest: Vec<&Decision> = queue.iter().filter(|x| x.yours() && open.as_ref().is_none_or(|d| x.id != d.id)).collect();
            if !rest.is_empty() {
                items.push(bay_label(&rest_label(rest.len())).pt(px(6.0)).into_any_element());
            }
            // Grouped by space (in the queue's order within each), with a count, when they are from more than one.
            let groups = by_space(&rest);
            let grouped = groups.len() > 1;
            for (space, group) in groups {
                if grouped {
                    let label = if space.is_empty() { "No space".to_string() } else { space.clone() };
                    items.push(
                        h_flex()
                            .gap(px(6.0))
                            .px(px(6.0))
                            .pt(px(4.0))
                            .text_size(px(12.0))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(g.muted).child(label))
                            .child(div().text_color(g.faint).child(format!("{}", group.len())))
                            .into_any_element(),
                    );
                }
            for r in group {
                let id = r.id.clone();
                let mut sub = vec![];
                if !r.space.is_empty() && !grouped {
                    sub.push(r.space.clone());
                }
                if r.count > 1 {
                    sub.push(format!("asked {}×", r.count));
                }
                sub.push(r.stake().to_lowercase());
                sub.push(r.waited(now));
                // Its answer stopped half way: it is the user's again.
                if self.set_of(r, cx).is_some_and(|s| s.status == "failed") {
                    sub.push("stopped".into());
                }
                items.push(
                    v_flex()
                        .id(SharedString::from(format!("queue-{id}")))
                        .debug_selector(|| format!("queue-{id}"))
                        .reach()
                        .w_full()
                        .gap(px(2.0))
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(14.0))
                        .bg(rgba(SOFT))
                        .border_1()
                        .border_color(rgba(LINE))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(CARD)))
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).map(look::lines(2)).child(r.title.clone()))
                        .child(div().text_size(px(13.0)).text_color(g.muted).child(sub.join(" · ")))
                        .on_press(cx.listener(move |this, _, _, cx| this.pick(&id, cx)))
                        .into_any_element(),
                );
            }
            }
        } else if items.is_empty() {
            items.push(empty_box(empty));
        }
        items
    }

    /// Where the queue would be while the tower is off: that it is, and a
    /// way to start it. `None` while it runs.
    pub(super) fn off_items(&mut self, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let (alive, starting) = {
            let t = self.tower.read(cx);
            (t.alive, t.starting.is_some())
        };
        if alive {
            return None;
        }
        (self.shown_open, self.shown_face, self.held, self.over) = (None, None, None, None);
        self.shown_queue.clear();
        // Nothing is asked, and nothing is lost.
        let mut items = vec![empty_box(if starting { "The tower is starting…" } else { "The tower is off. Your sessions keep running." })];
        if !starting {
            items.push(
                acts_row()
                    .child(mbtn("start-tower", "Start the tower", true, None).on_click(cx.listener(|this, _, _, cx| Tower::start(&this.tower, cx))))
                    .into_any_element(),
            );
        }
        Some(items)
    }

    /// The queue and the spaces.
    pub(super) fn home_view(&mut self, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> AnyElement {
        let queue = model::main_queue(all, &missions.muted());
        let items = match self.off_items(cx) {
            Some(off) => off,
            None => {
                let mut items = self.queue_items(&queue, true, &|n| format!("{n} more waiting"), if look::before() { "Nothing needs you." } else { "" }, cx);
                items.extend(self.answers_waiting(None, cx));
                items
            }
        };
        if !look::before() {
            // What needs you, what is moving, what got finished, and the spaces that rest.
            let alive = self.tower.read(cx).alive;
            let mut parts: Vec<AnyElement> = vec![];
            if !items.is_empty() {
                parts.push(v_flex().w_full().gap(px(10.0)).children(items).into_any_element());
            }
            parts.extend(self.standing_bay(missions, cx).filter(|_| alive));
            parts.extend(self.moving_bay(missions, cx).filter(|_| alive));
            parts.extend(self.finished_bay(cx));
            parts.extend(self.space_chips(missions, cx));
            return div()
                .id("home")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.day.scroll)
                .child(self.stays(v_flex().w_full().px(px(16.0)).pb(px(8.0)).gap(px(18.0)).children(parts), &self.day.scroll, cx))
                .into_any_element();
        }
        let spaces = self.space_chips(missions, cx);
        div()
            .id("home")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.day.scroll)
            .child(self.stays(v_flex().w_full().px(px(16.0)).pb(px(8.0)).gap(px(16.0)).child(v_flex().gap(px(10.0)).children(items)).children(spaces), &self.day.scroll, cx))
            .into_any_element()
    }

    /// The open spaces, each with how it stands; a chip opens its space in
    /// the full window.
    fn space_chips(&mut self, missions: &Missions, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = glass();
        // Those at work have their own rows (`moving_bay`), and what needs you is the queue;
        // but a muted space's cards aren't in it: such a space is named here, first.
        let chips: Vec<(&model::Mission, Chip)> = missions.chips().into_iter().filter(|(_, c)| look::before() || chip_shows(*c)).collect();
        if (chips.is_empty() || missions.open.is_empty()) && missions.quiet.is_empty() {
            return None;
        }
        let label = match () {
            _ if look::before() => "Spaces",
            _ if chips.iter().any(|(_, c)| matches!(c, Chip::Muted(_))) => "Muted with a card for you, and resting",
            _ => "Resting",
        };
        let mut row = h_flex().flex_wrap().gap(px(6.0)).items_center();
        for (i, (m, chip)) in chips.into_iter().enumerate() {
            let name = m.name.clone();
            row = row.child(
                h_flex()
                    .id(("space-chip", i))
                    .reach()
                    .max_w_full()
                    .gap(px(6.0))
                    .items_center()
                    .pl(px(5.0))
                    .pr(px(11.0))
                    .py(px(3.0))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba(LINE))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SOFT)))
                    .text_size(px(12.5))
                    .child(sign(chip, 18.0, format!("space-pulse-{i}")))
                    .child(div().min_w_0().truncate().child(m.name.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| this.show_full(Scope::Space(name.clone()), window, cx))),
            );
        }
        if !missions.quiet.is_empty() {
            row = row.child(
                div()
                    .id("quiet-spaces")
                    .reach()
                    .pl(px(4.0))
                    .text_size(px(12.5))
                    .text_color(g.faint)
                    .cursor_pointer()
                    .hover(|s| s.text_color(g.muted))
                    .child(format!("+ {} quiet", missions.quiet.len()))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.tower.update(cx, |t, _| t.nav.quiet_open = true);
                        this.show_full(Scope::All, window, cx);
                    })),
            );
        }
        Some(v_flex().gap(px(10.0)).child(bay_label(label)).child(row).into_any_element())
    }

    /// Above the input: the reply of the tower that was last asked (the
    /// main one, or `space`'s own), the line of what the tower is doing
    /// about it, and a message that didn't go. The whole reply is in the
    /// record: a click on it leads there.
    pub(super) fn foot_items(&mut self, space: Option<&str>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let now = history::now_ms();
        let mut items: Vec<AnyElement> = vec![];
        let (closed, acts) = {
            let t = self.tower.read(cx);
            (t.deck.reply_closed, t.state.as_ref().and_then(|s| s["acts"].as_array().cloned()).unwrap_or_default())
        };
        if let Some(r) = last_reply_with(&self.entries, now, space, &acts).filter(|r| r.at != closed) {
            let at = r.at;
            let receipt = r.act.clone().map(|a| self.act_items(&a, cx));
            // A receipt is the reply; the tower's own words follow it, smaller.
            let (has_act, undone) = (r.act.is_some(), r.act.as_ref().is_some_and(|a| a.undone));
            let to = match space {
                Some(s) if self.space_tower_of(s, cx) => format!("You, to the {s} tower: {}", r.asked),
                Some(s) => format!("You, about {s}: {}", r.asked),
                None => format!("You, to the main tower: {}", r.asked),
            };
            items.push(
                v_flex()
                    .w_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .gap(px(7.0))
                    .rounded(px(16.0))
                    .bg(rgba(0xffffff2b))
                    .border_1()
                    .border_color(rgba(LINE))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(div().flex_1().min_w_0().text_size(px(12.0)).text_color(g.faint).map(look::lines(2)).child(to))
                            .child(dismiss_mark("reply-close").on_click(cx.listener(move |this, _, _, cx| {
                                this.tower.update(cx, |t, cx| {
                                    t.deck.reply_closed = at;
                                    cx.notify();
                                });
                                cx.notify();
                            }))),
                    )
                    .children(receipt.into_iter().flatten())
                    .children(r.reply.filter(|_| !undone).map(|text| {
                        div()
                            .id("reply-text")
                            .when(!has_act, |el| el.text_sm().line_height(px(20.0)).map(look::lines(6)))
                            .when(has_act, |el| el.text_size(px(12.5)).line_height(px(18.0)).map(look::lines(3)).text_color(g.muted))
                            .cursor_pointer()
                            .child(text)
                            .on_click(cx.listener(|this, _, window, cx| this.show_full(Scope::Record, window, cx)))
                    }))
                    .into_any_element(),
            );
        }
        // While the brain works: one line of what it is doing, until its answer is in.
        if let Some(w) = self.tower.read(cx).work.clone().filter(|_| space.is_none()) {
            let answered = self.entries.iter().rev().take(20).any(|e| e.kind == "answer" && e.at >= w.since_ms);
            if !answered && now.saturating_sub(w.since_ms) < 30 * 60 * 1000 {
                let (word, detail, elapsed) = working_words(&w, now);
                let line = if detail.is_empty() {
                    format!("{word}… · {}", span(elapsed))
                } else {
                    format!("{word} {detail} · {}", span(elapsed))
                };
                items.push(div().px(px(4.0)).child(cstat_busy(line)).into_any_element());
            }
        }
        if self.sending {
            items.push(div().px(px(4.0)).child(cstat("Sending…", false)).into_any_element());
        }
        if let Some((ok, msg)) = self.status.clone() {
            items.push(div().px(px(4.0)).child(cstat(msg, !ok)).into_any_element());
        }
        items
    }

    /// A reply's receipt: what the tower opened, what it assumed as chips,
    /// and Undo while that is still possible; once undone, how it closed.
    pub(super) fn act_items(&mut self, a: &ActShown, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if a.undone {
            let (head, rest) = closing_parts(a.closing.as_deref().unwrap_or("Closed it."));
            return vec![
                h_flex()
                    .flex_wrap()
                    .gap_x(px(5.0))
                    .text_sm()
                    .line_height(px(20.0))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(head))
                    .when(!rest.is_empty(), |el| el.child(div().min_w_0().child(rest)))
                    .into_any_element(),
            ];
        }
        let mut items = vec![div().text_sm().line_height(px(20.0)).font_weight(FontWeight::SEMIBOLD).child(a.line.clone()).into_any_element()];
        items.extend(self.act_undo(a, cx));
        items
    }

    /// Undo for what a launch from the full window opened, under what the
    /// tower said of it there: what was assumed and Undo, as a reply's
    /// receipt has them; once undone, how it closed.
    pub(super) fn receipt_undo(&mut self, a: &ActShown, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if a.undone {
            return vec![cstat(a.closing.clone().unwrap_or_else(|| "Closed it.".into()), false)];
        }
        self.act_undo(a, cx)
    }

    /// What an act assumed as chips, with Undo ("Undo anyway" and why, where work would be lost).
    fn act_undo(&mut self, a: &ActShown, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let mut items = vec![];
        let busy = self.undoing.as_deref() == Some(a.id.as_str());
        let refused = self.undo_note.as_ref().filter(|(id, _)| id == &a.id).map(|(_, why)| why.clone());
        // Work would be lost: said before the tap, or by the refusal after it.
        let held = refused.clone().or_else(|| a.why.clone().filter(|_| !a.can_undo));
        let mut row = h_flex().flex_wrap().gap(px(6.0)).items_center();
        for (i, (value, why)) in a.chips.iter().enumerate() {
            row = row.child(
                div()
                    .id(("assumed", i))
                    .flex_none()
                    .max_w_full()
                    .px(px(9.0))
                    .py(px(2.0))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba(LINE))
                    .text_size(px(12.0))
                    .text_color(g.muted)
                    .truncate()
                    .child(value.clone())
                    .when(!why.is_empty(), |el| {
                        let why = why.clone();
                        el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                    }),
            );
        }
        let id = a.id.clone();
        row = row.child(if busy {
            cstat_busy("Undoing…")
        } else if held.is_some() {
            mbtn(format!("undo-{id}"), "Undo anyway", false, None)
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .on_press(cx.listener(move |this, _, _, cx| this.undo_act(&id, true, cx)))
                .into_any_element()
        } else {
            mbtn(format!("undo-{id}"), "Undo", false, None)
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .on_press(cx.listener(move |this, _, _, cx| this.undo_act(&id, false, cx)))
                .into_any_element()
        });
        items.push(row.into_any_element());
        if let Some(why) = held {
            items.push(cstat(why, refused.is_some()));
        }
        items
    }

    /// The same, as the floating panel has it above its input.
    pub(super) fn home_foot(&mut self, space: Option<&str>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let items = self.foot_items(space, cx);
        (!items.is_empty()).then(|| v_flex().px(px(16.0)).pt(px(8.0)).gap(px(8.0)).children(items).into_any_element())
    }

    /// The open card, by what the decision is.
    /// Back from hold: why, above it; its Hold open: the field under it.
    fn decision_card(&mut self, d: &Decision, tag: &str, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let card = if d.kind == Kind::Merge && !d.prs.is_empty() {
            self.merge_card(d, tag, now, cx)
        } else {
            match self.set_of(d, cx) {
                Some(set) => self.ask_card(d, &set, tag, now, cx),
                None => self.plain_card(d, tag, now, cx),
            }
        };
        let back = Panel::back_line(d, true);
        let strip = self.hold_strip(d, cx);
        // Its links (an Artifact a session made), each opened in its account's browser.
        let words = [d.title.as_str(), d.detail.as_str(), d.why.as_str()].join("\n");
        let links = super::talk::link_chips(&format!("card-{}", d.id), &words, d.sessions.first().map(|s| s.address.as_str())).map(|c| div().px(px(4.0)).child(c));
        if back.is_none() && strip.is_none() && links.is_none() {
            return card;
        }
        v_flex().w_full().gap(px(8.0)).children(back.map(|b| div().px(px(4.0)).child(b))).child(card).children(links).children(strip).into_any_element()
    }

    /// A decision with no dialog behind it (raised by the tower, a task that
    /// failed twice): its line, who it is about, its answers as buttons, and
    /// "Other" for the user's own words (the only answer when it offers none).
    fn plain_card(&mut self, d: &Decision, tag: &str, now: u64, cx: &mut Context<Self>) -> AnyElement {
        if d.kind == Kind::Blocked {
            return self.blocked_card(d, tag, now, cx);
        }
        let g = glass();
        let id = d.id.clone();
        // What was typed for it before (a restart, a window closed since).
        self.hydrate_card(&id);
        let kept = self.other_kept(&id);
        let mut acts = acts_row();
        for (i, o) in d.options.iter().enumerate() {
            let (id2, label) = (d.id.clone(), o.label.clone());
            let (bid, key) = (format!("act-{id}-{i}"), (i < 9).then_some(i));
            acts = acts.child(self.stands(mbtn(bid.clone(), &o.label, o.pick, key), bid, key, &o.label, cx, move |this, cx| this.answer_plain(&id2, i, &label, cx)));
        }
        // Who it is about: its sessions, those that wait first.
        let mut who: Vec<&str> = d.sessions.iter().filter(|s| s.waiting).map(|s| s.label()).collect();
        who.extend(d.sessions.iter().filter(|s| !s.waiting).map(|s| s.label()));
        // Your own words.
        let other: AnyElement = match self.asks.other_of_card(&id) {
            None => {
                let id2 = id.clone();
                div()
                    .id(SharedString::from(format!("other-{id}")))
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(12.0))
                    .bg(g.pill).map(look::edged)
                    .cursor_pointer()
                    .text_size(px(13.0))
                    .text_color(if kept.is_some() { g.pill_text } else { g.pill_muted })
                    .truncate()
                    // Words typed and not sent: they show, and come back into the field.
                    .child(match kept.clone() {
                        Some(words) => words,
                        None if d.options.is_empty() => "Answer in your own words…".to_string(),
                        None => "Other… in your own words".to_string(),
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.open_other(&id2, 0, "Your answer: type it, or talk (Control)", window, cx)))
                    .into_any_element()
            }
            Some(field) => {
                let id2 = id.clone();
                v_flex()
                    .gap(px(8.0))
                    .child(
                        div().px_2().py_1().rounded(px(12.0)).bg(g.pill).map(look::edged).text_color(g.pill_text).child(
                            gpui_kit::component::input::Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(14.0)).text_color(g.pill_text),
                        ),
                    )
                    .child(acts_row().child(self.sends_words(mbtn(format!("send-{id}"), "Answer", true, None), format!("send-{id}"), cx, move |this, cx| this.answer_words(&id2, cx))))
                    .into_any_element()
            }
        };
        let d2 = d.clone();
        // What it is about, as a question's card shows it: in a sentence or two, all of it on request.
        let mut words: Vec<AnyElement> = vec![card_title(d.headline())];
        words.extend(self.about(d, &d.detail, 8, cx));
        if !who.is_empty() {
            words.push(div().text_size(px(12.0)).text_color(g.faint).truncate().child(who.join(", ")).into_any_element());
        }
        words.extend(d.reason().map(|why| cstat(why, false)));
        words.extend(d.scores.as_ref().map(scores_stat));
        words.extend(d.options.iter().find(|o| o.pick && !o.why.is_empty()).map(|o| cstat(format!("The tower would pick {}: {}", o.label, o.why), false)));
        card_box(true)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(self.meta(tag, d, format!("{} · {}", d.stake(), d.waited(now)), cx))
                    .child(self.hold_mark(d, cx))
                    .child(self.stands(dismiss_mark(format!("dismiss-{id}")), format!("dismiss-{id}"), None, "Dismiss", cx, move |this, cx| this.dismiss_card(&d2, cx))),
            )
            .child(self.room("words", 10.0, words, cx))
            .when(!d.options.is_empty(), |el| el.child(acts))
            .child(other)
            .into_any_element()
    }

    /// What a card is about, under its headline. A question's: its summary,
    /// whole, and the whole message on request. A command's: what it will
    /// do, and the command on request. A plan's or an edit's, and a
    /// command's until it is read (`verbatim`, the text as it is): its first
    /// `lines` lines, the rest on request.
    pub(super) fn about(&mut self, d: &Decision, text: &str, lines: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let key = format!("text:{}", d.id);
        let open = self.acts(cx).bodies.contains(&key);
        let mut out = vec![];
        if !d.summary.trim().is_empty() || d.unshown().is_some_and(|_| d.detail.trim().is_empty()) {
            if !d.summary.trim().is_empty() {
                out.push(summary_line(d.summary.trim()));
            }
            if d.kind == Kind::Permission {
                out.push(self.read_more(&key, open, "Show the command", cx));
                if open {
                    out.push(verbatim(if d.full.trim().is_empty() { text } else { &d.full }.trim().to_string()));
                }
            } else if let Some((asked, full)) = d.unshown() {
                out.push(self.read_more(&key, open, "Full message", cx));
                if open {
                    let text = [asked, full].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n\n");
                    out.push(markdown(&key, &text));
                }
            }
            return out;
        }
        // The whole of it, when what came with the card is cut.
        let whole = if d.full.chars().count() > text.chars().count() { d.full.as_str() } else { text };
        // Nothing but the question itself: the headline says it.
        if whole.trim().is_empty() || crate::decisions::normalise(whole) == crate::decisions::normalise(&d.title_full) {
            return out;
        }
        let (first, all) = first_lines(whole, lines);
        out.push(verbatim(if open { whole.trim().to_string() } else { first }));
        if !all {
            out.push(self.read_more(&key, open, "Show all of it", cx));
        }
        out
    }

    /// The line that opens what a card has more of (`Acts::bodies`), and folds it again.
    pub(super) fn read_more(&mut self, key: &str, open: bool, what: &str, cx: &mut Context<Self>) -> AnyElement {
        let k = key.to_string();
        div()
            .id(SharedString::from(format!("more-{key}")))
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(CYAN))
            .cursor_pointer()
            .child(if open { "Hide it ▴".to_string() } else { format!("{what} ▾") })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                let k = k.clone();
                this.act(cx, |a| if !a.bodies.remove(&k) { a.bodies.insert(k); });
            }))
            .into_any_element()
    }

    /// A session blocked on what the tower can't read: what its terminal
    /// says, who it is, and Herdr one tap away (nothing typed here can reach
    /// it). The card goes by itself once the session goes on.
    fn blocked_card(&mut self, d: &Decision, tag: &str, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let id = d.id.clone();
        let who: Vec<&str> = d.sessions.iter().map(|s| s.label()).collect();
        let address = blocked_address(d);
        let note = address.as_deref().and_then(|a| self.show_note(a));
        let mut acts = acts_row();
        if let Some(a) = address {
            acts = acts.child(self.stands(mbtn(format!("show-{id}"), "Show in Herdr", true, Some(0)), format!("show-{id}"), Some(0), "Show in Herdr", cx, move |this, cx| this.show_in_herdr(&a, cx)));
        }
        let d2 = d.clone();
        card_box(true)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(self.meta(tag, d, format!("{} · {}", d.stake(), d.waited(now)), cx))
                    .child(self.hold_mark(d, cx))
                    .child(self.stands(dismiss_mark(format!("dismiss-{id}")), format!("dismiss-{id}"), None, "Dismiss", cx, move |this, cx| this.dismiss_card(&d2, cx))),
            )
            .child(card_title(&d.title))
            .when(!who.is_empty(), |el| el.child(div().text_size(px(12.0)).text_color(g.faint).truncate().child(who.join(", "))))
            .child(cstat(crate::decisions::blocked_hint(&d.title), false))
            .child(acts)
            .children(note)
            .into_any_element()
    }

    /// An answer on its way into a session (C4): what is being sent, and where.
    fn sending_card(&mut self, d: &Decision, cx: &mut Context<Self>) -> AnyElement {
        let set = self.set_of(d, cx);
        let n = set.as_ref().map(|s| s.tabs.len()).unwrap_or(1);
        let title = match n {
            0 | 1 => "Sending your answer".to_string(),
            n => format!("Sending your {n} answers"),
        };
        let place = whereabouts(d);
        let line = if set.as_ref().is_some_and(|s| s.status == "queued") {
            "Waiting for the session to stop; then it goes in.".to_string()
        } else if place.is_empty() {
            "Typing it into the session…".to_string()
        } else {
            format!("Typing it into {place}…")
        };
        let id = format!("sending-{}", d.id);
        card_box(false)
            .debug_selector(move || id)
            .child(meta_row(None, &d.space, &d.badge(), "answering".into()))
            .child(card_title(&title))
            .child(cstat_busy(line))
            .into_any_element()
    }
}

/// "Closed it." and the rest of an undo's closing line.
fn closing_parts(closing: &str) -> (String, String) {
    match closing.split_once(". ") {
        Some((head, rest)) => (format!("{head}."), rest.trim().to_string()),
        None => (closing.trim().to_string(), String::new()),
    }
}

/// Why `tower undo` refused, without the command's name in front and
/// without how to force it (the button says that).
fn undo_refusal(error: &str) -> String {
    let e = error.strip_prefix("tower undo: ").unwrap_or(error);
    let e = e.split(" Undo it anyway with --force").next().unwrap_or(e).trim();
    let e = e.strip_prefix("not undone: ").unwrap_or(e);
    let mut c = e.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// "Nothing needs you.": a dashed box where the queue would be.
pub(super) fn empty_box(text: &str) -> AnyElement {
    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(18.0))
        .border_1()
        .border_dashed()
        .border_color(rgba(LINE))
        .text_sm()
        .text_color(glass().muted)
        .child(text.to_string())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The panel says "nothing is switched" of the words the daemon switches nothing on, and of no others.
    #[test]
    fn words_on_the_auto_merge_card_leave_it_as_the_daemon_does() {
        let card = crate::decisions::auto_merge_card(true);
        let shown = Decision { why: crate::decisions::AUTO_MERGE_WHY.into(), options: card.options.iter().map(|(label, ..)| model::Opt { label: label.clone(), ..Default::default() }).collect(), ..Default::default() };
        let kept = crate::decisions::Decision {
            why: crate::decisions::AUTO_MERGE_WHY.into(),
            kind: crate::decisions::Kind::Choice,
            options: card.options.iter().map(|(label, why, text, pick)| crate::decisions::Opt { label: label.clone(), why: why.clone(), text: text.clone(), pick: *pick, ..Default::default() }).collect(),
            ..Default::default()
        };
        for (words, leaves) in [("Turn it on", false), ("turn it off.", false), ("ok, later", true), ("on Monday", true), ("Turn it on\n\n/a/shot.png", true)] {
            let act = crate::decisions::act(&kept, &json!({ "other": words, "by": "mac" }), true).unwrap();
            assert_eq!(matches!(act, crate::decisions::Act::PrNote { .. }), leaves, "the daemon, {words}");
            assert_eq!(words_leave_it(&shown, words), leaves, "the card, {words}");
        }
        assert!(!words_leave_it(&Decision { why: "design".into(), ..shown }, "ok, later"), "another card is answered by words");
    }

    #[test]
    fn a_cards_risk_is_words_without_the_confidence_or_the_reason_again() {
        let scores = crate::scoring::Scores {
            risk: crate::scoring::Risk::Medium,
            risk_why: "it reaches a remote service".into(),
            confidence: 0.5,
            brain_confidence: Some(0.5),
            decided: "escalate".into(),
            decided_why: "medium risk, and the tower isn't sure enough".into(),
            ..Default::default()
        };
        assert_eq!(scores_text(&scores), "Risk medium (it reaches a remote service)");
        assert_eq!(scores_text(&crate::scoring::Scores { risk_why: String::new(), ..scores }), "Risk medium");
    }
    use crate::orb::model::SessionRef;

    #[test]
    fn a_long_command_shows_its_first_lines_and_says_there_is_more() {
        assert_eq!(first_lines("npm run build\nnpm test", 4), ("npm run build\nnpm test".to_string(), true));
        let many = (1..=9).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(first_lines(&many, 4), ("line 1\nline 2\nline 3\nline 4".to_string(), false));
        // One line that wraps counts as the rows it takes.
        let long = format!("short\n{}", "word ".repeat(60));
        assert_eq!(first_lines(&long, 4), ("short".to_string(), false));
        let (one, all) = first_lines(&"word ".repeat(100), 4);
        assert!(!all && one.ends_with("word…") && one.chars().count() <= 224, "{one}");
    }

    #[test]
    fn a_description_reads_without_githubs_hidden_parts() {
        assert_eq!(readable("<!-- fill this in -->\nAdds x.\n\n![shot](https://a.b/c.png) ![](https://a.b/d.png)\n<!-- open"), "Adds x.\n\n[shot](https://a.b/c.png) [picture](https://a.b/d.png)");
        assert_eq!((columns("| | a | b |\n|---|:-:|---|\n| 1 | 2 | 3 |"), columns("a | b\n--- | ---"), columns("no table, a | b\n---")), (3, 2, 0));
    }

    #[test]
    fn a_bare_digit_answers_the_open_card() {
        assert_eq!(answer_key("1", false, true, false), Some(0));
        assert_eq!(answer_key("9", false, true, false), Some(8));
        assert_eq!((answer_key("۲", false, true, false), answer_key("٣", false, true, false)), (Some(1), Some(2)));
        // Nothing to answer with: zero, letters, keys with names.
        for key in ["0", "a", "enter", "escape", "10", ""] {
            assert_eq!(answer_key(key, false, true, false), None, "{key:?}");
        }
        // A digit with a modifier is a shortcut or another character.
        assert_eq!(answer_key("1", true, true, false), None);
        // A message under way, or a typed answer: the digit is text.
        assert_eq!(answer_key("2", false, false, false), None);
        assert_eq!(answer_key("2", false, true, true), None);
    }

    #[test]
    fn a_number_is_for_the_card_that_has_been_showing() {
        use crate::orb::model::Opt;
        let card = |id: &str, set: &str, labels: &[&str]| Decision {
            id: id.into(),
            question_id: Some(set.into()),
            options: labels.iter().map(|l| Opt { label: l.to_string(), ..Default::default() }).collect(),
            ..Default::default()
        };
        let a = card("d1", "qa", &["Keep the table", "Drop the table"]);
        // The same card drawn again is the same face: a redraw doesn't hold the keys back.
        assert_eq!(face(&a), face(&a.clone()));
        // Another card in its place, the same decision showing another session's question, or its
        // answers in another order: what "1" means has changed, and the keys wait for the eye.
        assert_ne!(face(&a), face(&card("d2", "qa", &["Keep the table", "Drop the table"])));
        assert_ne!(face(&a), face(&card("d1", "qb", &["Keep the table", "Drop the table"])));
        assert_ne!(face(&a), face(&card("d1", "qa", &["Drop the table", "Keep the table"])));
        // A key that comes right behind the change is for what was there before; half a second on, it counts.
        assert!(!settled(0) && !settled(super::super::still::STOOD_MS - 1) && settled(super::super::still::STOOD_MS) && settled(5_000));
    }

    fn entry(kind: &str, text: &str, at: u64) -> Entry {
        Entry { kind: kind.into(), text: text.into(), at, ..Default::default() }
    }

    #[test]
    fn the_reply_to_what_you_last_asked_shows_while_it_is_news() {
        let min = 60_000;
        let entries = vec![
            entry("request", "what was that?", 1 * min),
            entry("answer", "An old answer.", 2 * min),
            entry("request", " what’s left? ", 20 * min),
            entry("watch", "t3 finished its turn", 21 * min),
            entry("answer", "3 need you, 2 working.", 22 * min),
            entry("answer", "Later news the tower told by itself.", 25 * min),
        ];
        let r = last_reply(&entries, 23 * min, None).expect("fresh");
        assert_eq!((r.asked.as_str(), r.reply.as_deref(), r.at), ("what’s left?", Some("3 need you, 2 working."), 20 * min));
        // Ten minutes after the reply it is the record's, not the panel's.
        assert!(last_reply(&entries, 31 * min, None).is_some());
        assert!(last_reply(&entries, 32 * min, None).is_none());
        // Asked, not answered yet: the question shows, the working line says the rest.
        let asked = vec![entry("answer", "Before.", min), entry("request", "open a session", 5 * min)];
        assert_eq!(last_reply(&asked, 6 * min, None), Some(Reply { asked: "open a session".into(), reply: None, at: 5 * min, act: None }));
        // News held for another space is not what you asked.
        let held = vec![Entry { held: true, ..entry("request", "held", min) }];
        assert!(last_reply(&held, min, None).is_none());
        assert!(last_reply(&[], 0, None).is_none());
        // What was asked of a space's tower shows in that space, and there only.
        let both = vec![
            entry("request", "what's left?", 1 * min),
            Entry { space: Some("isa".into()), ..entry("request", "what's left here?", 2 * min) },
            entry("answer", "3 need you.", 3 * min),
            Entry { space: Some("isa".into()), ..entry("answer", "1 needs you here.", 4 * min) },
        ];
        let main = last_reply(&both, 5 * min, None).unwrap();
        assert_eq!((main.asked.as_str(), main.reply.as_deref()), ("what's left?", Some("3 need you.")));
        let isa = last_reply(&both, 5 * min, Some("isa")).unwrap();
        assert_eq!((isa.asked.as_str(), isa.reply.as_deref()), ("what's left here?", Some("1 needs you here.")));
        assert!(last_reply(&both, 5 * min, Some("sandbox")).is_none());
        // Only files: said so.
        let files = vec![Entry { attachments: vec!["/a/b.png".into()], ..entry("request", "", min) }];
        assert_eq!(last_reply(&files, min, None).unwrap().asked, "(files)");
    }

    #[test]
    fn what_was_only_written_down_is_not_a_reply() {
        let min = 60_000;
        // A quiet tower: the brain's note and a receipt kept for the record sit between the request and its answer.
        let entries = vec![
            entry("request", "fix the login redirect", min),
            Entry { record: true, ..entry("note", "The api session finished the login fix.", 2 * min) },
            Entry { record: true, ..entry("receipt", "The docs are updated.", 3 * min) },
            Entry { record: true, ..entry("answer", "kept", 3 * min) },
            Entry { space: Some("isa".into()), agenda: Some("a3".into()), ..entry("receipt", "The login fix is merged into dev.", 4 * min) },
        ];
        let r = last_reply(&entries, 5 * min, None).unwrap();
        assert_eq!(r.reply.as_deref(), Some("The login fix is merged into dev."), "the receipt the user was told, though it names a space");
        assert_eq!(last_reply(&entries[..4], 5 * min, None).unwrap().reply, None, "nothing told yet");
        // Typed in a space's view while spaces have no tower of their own: asked of the main one, the space named in front.
        let typed = vec![
            entry("request", "what's left?", min),
            entry("answer", "Nothing.", 2 * min),
            entry("request", "In sandbox: what did mediaroom answer?", 3 * min),
            entry("answer", "It answered on stale writes.", 4 * min),
        ];
        let here = last_reply(&typed, 5 * min, Some("sandbox")).unwrap();
        assert_eq!((here.asked.as_str(), here.reply.as_deref()), ("what did mediaroom answer?", Some("It answered on stale writes.")));
        assert!(last_reply(&typed, 5 * min, Some("isa")).is_none());
        assert_eq!(last_reply(&typed, 5 * min, None).unwrap().asked, "In sandbox: what did mediaroom answer?", "the main tower was asked it");
    }

    #[test]
    fn a_commands_reply_is_its_receipt_with_what_was_assumed() {
        use crate::acts::{Act, Asked, Assumed, Opened};
        let min = 60_000;
        let act = Act {
            id: "r0123456789ab".into(),
            kind: "start".into(),
            at_ms: 2 * min,
            by: "tower".into(),
            space: Some("M5 Pro".into()),
            sessions: vec![Opened { address: "t9".into(), name: "fix-login".into(), ..Default::default() }],
            assumed: vec![
                Assumed { what: "account".into(), value: "orca".into(), why: "what \"second\" names".into() },
                Assumed { what: "model".into(), value: "default model".into(), why: "none was asked for".into() },
                Assumed { what: "folder".into(), value: "herder-tower".into(), why: "the best match".into() },
            ],
            request: Some(Asked { at: min, text: "open a session in M5 Pro on my second account".into(), space: None }),
            state: "done".into(),
            ..Default::default()
        };
        let at = |mut e: Entry, at: u64| {
            e.at = at;
            e
        };
        let mut entries = vec![entry("request", "open a session in M5 Pro on my second account", min), at(act.entry(), 2 * min)];
        // The act is there before the tower's words: the receipt shows at once, with Undo.
        let r = last_reply_with(&entries, 2 * min, None, &[act.view()]).unwrap();
        assert_eq!(r.reply, None);
        let a = r.act.unwrap();
        assert_eq!((a.line.as_str(), a.can_undo, a.undone, a.why.clone()), ("Opened fix login in M5 Pro.", true, false, None));
        assert_eq!(a.chips.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["orca", "default model", "herder-tower"]);
        assert_eq!(a.chips[0].1, "what \"second\" names");
        // With the tower's words; fresh for ten minutes after the last of the two.
        entries.push(entry("answer", "Opened it on orca.", 3 * min));
        let r = last_reply_with(&entries, 4 * min, None, &[act.view()]).unwrap();
        assert_eq!((r.reply.as_deref(), r.act.as_ref().map(|a| a.id.as_str())), (Some("Opened it on orca."), Some("r0123456789ab")));
        // Its session was given more work: no plain Undo, and why.
        let mut held = act.clone();
        held.sessions[0].more = Some("also fix the logout redirect".into());
        let a = last_reply_with(&entries, 4 * min, None, &[held.view()]).unwrap().act.unwrap();
        assert_eq!((a.can_undo, a.why.as_deref()), (false, Some("fix-login was given more work since (\"also fix the logout redirect\")")));
        // Undone: the closing line, and nothing more to undo.
        let mut undone = act.clone();
        (undone.state, undone.closing) = ("undone".into(), Some("Closed it. Nothing else changed.".into()));
        entries.push(at(undone.entry(), 5 * min));
        let a = last_reply_with(&entries, 6 * min, None, &[undone.view()]).unwrap().act.unwrap();
        assert_eq!((a.undone, a.can_undo, a.closing.as_deref()), (true, false, Some("Closed it. Nothing else changed.")));
        assert_eq!(closing_parts("Closed it. Nothing else changed."), ("Closed it.".to_string(), "Nothing else changed.".to_string()));
        // The tower no longer holds it (an older state): what its entries say, and no Undo.
        let a = last_reply(&entries[..3], 4 * min, None).unwrap().act.unwrap();
        assert_eq!((a.line.as_str(), a.can_undo, a.undone, a.chips.len()), ("Opened fix login in M5 Pro.", false, false, 3));
        let a = last_reply(&entries, 6 * min, None).unwrap().act.unwrap();
        assert_eq!((a.undone, a.closing.as_deref(), a.line.as_str()), (true, Some("Closed it. Nothing else changed."), "Opened fix login in M5 Pro."));
        // Another request's act, and one that answered none, are not this reply's.
        let other = vec![entry("request", "what's left?", 7 * min), at(Act { request: None, ..act.clone() }.entry(), 8 * min), entry("answer", "Nothing.", 9 * min)];
        assert_eq!(last_reply_with(&other, 9 * min, None, &[act.view()]).unwrap().act, None);
        // A refusal as the reply shows it.
        assert_eq!(
            undo_refusal("tower undo: not undone: fix-login (t9) was given more work since (\"also fix it\"). Undo it anyway with --force (the sessions are ended; a worktree with changes is kept)."),
            "Fix-login (t9) was given more work since (\"also fix it\")."
        );
    }

    #[test]
    fn a_card_says_where_its_answer_goes() {
        let mut d = Decision {
            space: "isa".into(),
            sessions: vec![SessionRef::new("t3", "mediaroom")],
            ..Default::default()
        };
        assert_eq!(whereabouts(&d), "isa › mediaroom");
        // Of several, the one that waits on it.
        d.sessions.insert(0, SessionRef { waiting: false, ..SessionRef::new("t1", "eyzflow") });
        assert_eq!(whereabouts(&d), "isa › mediaroom");
        d.sessions.remove(0);
        d.sessions[0].name.clear();
        assert_eq!(whereabouts(&d), "isa › t3");
        d.space.clear();
        assert_eq!(whereabouts(&d), "t3");
        d.sessions.clear();
        assert_eq!(whereabouts(&d), "");
    }

    /// Its card is in no queue: without its chip the panel would say that
    /// nothing needs the user, and not name it anywhere.
    #[test]
    fn a_muted_space_with_a_card_is_named_in_the_panel() {
        let m = |name: &str, needs, mute, at_work| model::Mission { name: name.into(), needs, mute, at_work, ..Default::default() };
        let all = Missions { open: vec![m("rests", 0, false, false), m("works", 0, false, true), m("asks", 1, false, false), m("muted", 1, true, false)], ..Default::default() };
        let shown: Vec<&str> = all.chips().into_iter().filter(|(_, c)| chip_shows(*c)).map(|(m, _)| m.name.as_str()).collect();
        assert_eq!(shown, ["muted", "rests"]);
    }
}


/// The queue's other cards by space, each space where its first card is,
/// the cards in the queue's order within it.
pub(super) fn by_space<'a>(rest: &[&'a Decision]) -> Vec<(String, Vec<&'a Decision>)> {
    let mut out: Vec<(String, Vec<&'a Decision>)> = vec![];
    for d in rest {
        match out.iter_mut().find(|(s, _)| s.eq_ignore_ascii_case(&d.space)) {
            Some((_, g)) => g.push(d),
            None => out.push((d.space.clone(), vec![*d])),
        }
    }
    out
}

#[cfg(test)]
mod queue_groups {
    use super::*;

    #[test]
    fn the_rest_of_the_queue_is_grouped_by_space_in_its_order() {
        let d = |id: &str, space: &str| Decision { id: id.into(), space: space.into(), ..Default::default() };
        let (a, b, c, e) = (d("d1", "support"), d("d2", "notification-settings"), d("d3", "Support"), d("d4", ""));
        let g = by_space(&[&a, &b, &c, &e]);
        let shape: Vec<(String, Vec<String>)> = g.iter().map(|(s, l)| (s.clone(), l.iter().map(|x| x.id.clone()).collect())).collect();
        assert_eq!(shape, [("support".to_string(), vec!["d1".to_string(), "d3".to_string()]), ("notification-settings".into(), vec!["d2".into()]), ("".into(), vec!["d4".into()])]);
    }
}
