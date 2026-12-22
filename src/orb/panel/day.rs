//! What the first screen says besides the decisions: what is moving (each
//! space at work, and what it does now) and what got finished in the last
//! day (the receipts, what was merged, the spaces that closed). In the
//! panel and in the full window's All spaces, under the queue.
//!
//! The two are counted in the line under the header ("3 moving · 5
//! finished"): a click there scrolls to them.

use std::collections::BTreeMap;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, FontWeight, SharedString, Window, div, px};

use super::home::{CARD, LINE, SOFT, sign};
use super::keys::Reach as _;
use super::{AMBER, CYAN, DONE, Panel, card, clock, day_label};
use crate::history::{self, Entry};
use crate::orb::look::{self, fill, glass, rgb, rgba, track};
use crate::orb::model::{self, Chip, Mission, Missions};
use crate::orb::nav::Scope;
use crate::prs::Pr;

/// How far back "finished" looks.
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Where the sections are, to scroll to them.
pub(super) struct DayUi {
    pub scroll: gpui::ScrollHandle,
    /// The space showing in the full window, and how far its view is scrolled.
    space: (String, gpui::ScrollHandle),
    pub answers: gpui::ScrollAnchor,
    pub moving: gpui::ScrollAnchor,
    pub finished: gpui::ScrollAnchor,
}

impl Default for DayUi {
    fn default() -> Self {
        let scroll = gpui::ScrollHandle::new();
        let anchor = || gpui::ScrollAnchor::for_handle(scroll.clone());
        Self { answers: anchor(), moving: anchor(), finished: anchor(), scroll, space: Default::default() }
    }
}

impl DayUi {
    /// The space view's own scrolling: a space opened anew starts at its top.
    pub fn space_scroll(&mut self, name: Option<&str>) -> Option<gpui::ScrollHandle> {
        let name = name.unwrap_or("");
        if self.space.0 != name {
            self.space = (name.to_string(), gpui::ScrollHandle::new());
        }
        (!name.is_empty()).then(|| self.space.1.clone())
    }

    /// To the top, where the open card is.
    pub fn to_top(&self) {
        for s in [&self.scroll, &self.space.1] {
            s.set_offset(gpui::point(px(0.0), px(0.0)));
        }
    }
}

/// Something that got finished.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Finished {
    pub at: u64,
    pub space: String,
    pub what: What,
    /// It is known to have gone well: merged, or a space whose goal was met.
    /// (A receipt, or a closing report, may tell of a failure.)
    pub met: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum What {
    /// A request's receipt, or a closed space's report.
    Said(String),
    /// Pull requests of a space merged into `base`, newest first: (number, title, url).
    Merged { base: String, prs: Vec<(u64, String, String)> },
}

impl Finished {
    /// How many things that got finished it stands for (a space closed
    /// without a word on its goal is none).
    pub fn count(&self) -> usize {
        match &self.what {
            What::Said(text) if text == NO_REPORT => 0,
            What::Said(_) => 1,
            What::Merged { prs, .. } => prs.len(),
        }
    }

    /// What it was: a receipt's words, or what the merged changes do.
    pub fn words(&self) -> String {
        match &self.what {
            What::Said(text) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            What::Merged { prs, .. } => match prs.as_slice() {
                [] => String::new(),
                [one] => one.1.clone(),
                [a, b] => format!("{}, and {}", a.1, lower_first(&b.1)),
                [a, b, rest @ ..] => format!("{}, {}, and {} more", a.1, lower_first(&b.1), rest.len()),
            },
        }
    }

    fn key(&self) -> String {
        format!("done:{}:{}", self.at, self.space)
    }
}

/// `Refresh a card` in the middle of a sentence; `API keys` stays.
fn lower_first(text: &str) -> String {
    let mut c = text.chars();
    match (c.next(), c.clone().next()) {
        (Some(f), Some(n)) if f.is_uppercase() && !n.is_uppercase() => f.to_lowercase().collect::<String>() + c.as_str(),
        _ => text.to_string(),
    }
}

/// A space that was closed, and nothing says that its goal was met.
const NO_REPORT: &str = "Closed without a closing report";

/// A closed space's line in the record says that its goal was met
/// (`crate::missions::closed_text`): only the user's word for it does.
fn goal_met(text: &str) -> bool {
    text.split_once(", and it is closed.").is_some_and(|(head, _)| head.contains(" is resolved"))
}

/// What a closed space leaves behind: its report; without one, the goal it met.
fn closed_words(text: &str) -> String {
    let Some((head, report)) = text.split_once("it is closed.").or_else(|| text.split_once("is closed.")) else { return text.trim().to_string() };
    match report.trim() {
        "" | "No closing report." => match head.split_once("its goal is achieved (").and_then(|(_, g)| g.rsplit_once("),")) {
            Some((goal, _)) => format!("Closed, its goal met: {}", goal.trim()),
            None if goal_met(text) => "Closed, its goal met".into(),
            None => NO_REPORT.into(),
        },
        report => format!("Closed: {report}"),
    }
}

/// What got finished in the day before `now`, newest first.
pub(super) fn finished(entries: &[Entry], prs: &BTreeMap<String, Pr>, now: u64) -> Vec<Finished> {
    let since = now.saturating_sub(DAY_MS);
    let mut out: Vec<Finished> = vec![];
    // (The record is in the order things were written, a little late at most.)
    for e in entries.iter().rev().take_while(|e| e.at + 60 * 60 * 1000 >= since).filter(|e| e.at >= since) {
        let closed = e.kind == "space" && e.status.as_deref() == Some("closed");
        if (e.kind != "receipt" && !closed) || e.text.trim().is_empty() {
            continue;
        }
        let one = Finished { at: e.at, met: closed && goal_met(&e.text), space: e.space.clone().unwrap_or_default(), what: What::Said(if closed { closed_words(&e.text) } else { e.text.trim().to_string() }) };
        if !out.iter().any(|f| f.what == one.what && f.space == one.space) {
            out.push(one);
        }
    }
    let mut merged: BTreeMap<(String, String), Vec<&Pr>> = BTreeMap::new();
    for pr in prs.values().filter(|p| p.merged_ms.is_some_and(|at| at >= since)) {
        let place = pr.space.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| pr.repo.rsplit('/').next().unwrap_or("").to_string());
        merged.entry((place, pr.base.clone())).or_default().push(pr);
    }
    for ((space, base), mut list) in merged {
        list.sort_by_key(|p| std::cmp::Reverse(p.merged_ms));
        let at = list[0].merged_ms.unwrap_or(0);
        out.push(Finished { at, space, met: true, what: What::Merged { base, prs: list.iter().map(|p| (p.number, card::pr_title(&p.title), p.url.clone())).collect() } });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.at));
    out
}

/// What a session does now, in its own words: the item of its task list, its
/// job, what it said last in this turn, else its brief's "now".
pub(super) fn doing_of(s: &model::Member) -> Option<String> {
    (s.progress.as_ref())
        .and_then(|p| p.item.clone().or_else(|| p.job.clone()).or_else(|| p.said.clone()))
        .or_else(|| s.brief.as_ref().map(|b| b.now.clone()))
        .filter(|w| !w.trim().is_empty())
}

/// "step 3 of 5", and a bar of it.
pub(super) fn step_bar(at: u32, of: u32) -> AnyElement {
    h_flex()
        .flex_none()
        .gap(px(7.0))
        .items_center()
        .text_size(px(12.5))
        .text_color(glass().muted)
        .child(format!("step {at} of {of}"))
        .child(div().w(px(40.0)).h(px(4.0)).rounded_full().bg(track()).child(div().h_full().rounded_full().bg(fill(CYAN)).w(gpui::relative(at as f32 / of as f32))))
        .into_any_element()
}

/// What a space does now: the words of its session that wrote last, and that session's step.
pub(super) fn doing(m: &Mission) -> (String, Option<(u32, u32)>) {
    let mut at_work: Vec<&model::Member> = m.workers().into_iter().filter(|s| s.status == "working" || s.runs_job()).collect();
    at_work.sort_by_key(|s| std::cmp::Reverse(s.progress.as_ref().map_or(0, |p| p.last_ms)));
    let lead = at_work.first();
    let progress = lead.and_then(|s| s.progress.as_ref());
    let steps = progress.and_then(|p| p.step.zip(p.steps)).filter(|(_, of)| *of > 1);
    let words = lead
        .and_then(|s| doing_of(s))
        .or_else(|| m.current().map(|r| r.title.clone()))
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| m.goal.clone());
    (card::plain(words.trim().trim_matches('"')), steps)
}

/// Who stands still, and why.
fn stands_words(s: &model::Stands) -> String {
    if s.held { format!("{} waits: its card is on hold", s.name) } else { format!("{} waits on its own screen, and no card asks you about it", s.name) }
}

/// Amber: it is the user's. On hold it is too, but they said "later".
fn stands_color(s: &model::Stands) -> gpui::Hsla {
    if s.held { glass().muted } else { rgb(AMBER).into() }
}

/// A space where a session waits and none works: it has a row of its own,
/// with a card open for another session or not (`moving_bay` has the rest).
fn stands_alone(m: &Mission) -> bool {
    !m.stands.is_empty() && !m.at_work
}

/// The jobs of a space at work that may be stuck.
fn stuck_jobs(m: &Mission) -> impl Iterator<Item = String> {
    m.workers().into_iter().filter(|s| s.job.as_ref().is_some_and(|j| j.stuck)).map(|s| format!("{}: its job may be stuck", s.name))
}

/// "1 stands still": the spaces with a session that can't go on and no card
/// about it. Not those the user put on hold.
fn still_words(missions: &Missions) -> Option<String> {
    match missions.open.iter().filter(|m| m.stands.iter().any(|s| !s.held)).count() {
        0 => None,
        1 => Some("1 stands still".into()),
        n => Some(format!("{n} stand still")),
    }
}

fn when(at: u64) -> String {
    match day_label(at).as_str() {
        "Today" => clock(at),
        // (In the last day: only yesterday.)
        day => day.to_lowercase(),
    }
}

fn label(text: String) -> gpui::Div {
    div().px(px(4.0)).text_size(px(13.0)).line_height(px(18.0)).font_weight(FontWeight::SEMIBOLD).text_color(glass().muted).child(text)
}

impl Panel {
    pub(super) fn finished_now(&self, cx: &App) -> Vec<Finished> {
        finished(&self.entries, &self.tower.read(cx).prs, history::now_ms())
    }

    /// "3 moving · 1 answer waits · 5 finished": what else goes on, each a way to it.
    pub(super) fn glance(&mut self, missions: &Missions, cx: &mut Context<Self>) -> AnyElement {
        let moving = missions.working();
        let done: usize = self.finished_now(cx).iter().map(Finished::count).sum();
        let word = |id: &'static str, text: String| {
            div().id(id).reach().flex_none().cursor_pointer().rounded(px(6.0)).hover(|s| s.text_color(glass().text)).child(text)
        };
        let mut row = h_flex().gap(px(6.0)).items_center();
        row = match moving {
            0 => row.child("Nothing is moving"),
            n => row.child(word("to-moving", format!("{n} moving")).on_click(cx.listener(|this, _, window, cx| {
                this.day.moving.scroll_to(window, cx);
                cx.notify();
            }))),
        };
        // What can't go on by itself is said before what got finished, in amber.
        if let Some(text) = still_words(missions) {
            row = row.child("·").child(div().flex_none().text_color(rgb(AMBER)).child(text));
        }
        if let Some(text) = self.waits_words(cx) {
            row = row.child("·").child(word("to-answers", text).debug_selector(|| "to-answers".into()).on_click(cx.listener(|this, _, window, cx| {
                this.day.answers.scroll_to(window, cx);
                cx.notify();
            })));
        }
        if done > 0 {
            row = row.child("·").child(word("to-finished", format!("{done} finished")).on_click(cx.listener(|this, _, window, cx| {
                this.day.finished.scroll_to(window, cx);
                cx.notify();
            })));
        }
        row.into_any_element()
    }

    /// The spaces where nothing moves and a session waits for an answer no
    /// open card asks for: a row each, with who waits and why.
    pub(super) fn standing_bay(&mut self, missions: &Missions, cx: &mut Context<Self>) -> Option<AnyElement> {
        let still: Vec<&Mission> = missions.open.iter().filter(|m| stands_alone(m)).collect();
        if still.is_empty() {
            return None;
        }
        let mut rows = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT));
        for (i, m) in still.into_iter().enumerate() {
            let name = m.name.clone();
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(format!("still-{}", m.name)))
                    .w_full()
                    .gap(px(9.0))
                    .items_start()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(14.0))
                    .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(CARD)))
                    .child(sign(Chip::Stands, 18.0, format!("still-dot-{}", m.name)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(div().truncate().text_size(px(14.0)).line_height(px(19.0)).font_weight(FontWeight::SEMIBOLD).child(m.name.clone()))
                            .children(m.stands.iter().map(|s| div().text_size(px(13.5)).line_height(px(18.0)).text_color(stands_color(s)).child(stands_words(s)))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.show_space(name.clone(), window, cx))),
            );
        }
        Some(v_flex().w_full().gap(px(8.0)).child(label("Standing still".into())).child(rows).into_any_element())
    }

    /// The spaces at work, a row each: what it does now, how far it is.
    pub(super) fn moving_bay(&mut self, missions: &Missions, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = glass();
        let now = history::now_ms();
        let at_work: Vec<&Mission> = missions.open.iter().filter(|m| m.at_work).collect();
        if at_work.is_empty() {
            return None;
        }
        let n = at_work.len();
        let mut rows = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT));
        for (i, m) in at_work.into_iter().enumerate() {
            let (words, steps) = doing(m);
            let mut sub = vec![m.active.as_ref().and_then(|a| a.side_word(now)).unwrap_or_else(|| "at work".into())];
            let k = m.sessions.iter().filter(|s| s.status == "working" && !model::is_tower(&s.name)).count();
            if k > 1 {
                sub.push(format!("{k} sessions"));
            }
            let name = m.name.clone();
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(format!("moving-{}", m.name)))
                    .reach()
                    .w_full()
                    .gap(px(9.0))
                    .items_start()
                    .px(px(12.0))
                    .py(px(9.0))
                    .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                    .when(i == 0, |el| el.rounded_t(px(14.0)))
                    .when(i + 1 == n, |el| el.rounded_b(px(14.0)))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(CARD)))
                    .child(sign(Chip::Working, 18.0, format!("moving-pulse-{}", m.name)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(div().flex_1().min_w_0().truncate().text_size(px(14.0)).line_height(px(19.0)).font_weight(FontWeight::SEMIBOLD).child(m.name.clone()))
                                    .children(steps.map(|(at, of)| step_bar(at, of))),
                            )
                            .when(!words.is_empty(), |el| el.child(div().text_size(px(13.5)).line_height(px(18.0)).map(look::lines(2)).child(words)))
                            .child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(g.muted).child(sub.join(" · ")))
                            .children(m.stands.iter().map(|s| (stands_words(s), stands_color(s))).chain(stuck_jobs(m).map(|t| (t, rgb(AMBER).into()))).map(|(t, color)| div().text_size(px(12.5)).line_height(px(17.0)).text_color(color).child(t))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.show_space(name.clone(), window, cx))),
            );
        }
        Some(v_flex().w_full().gap(px(8.0)).id("moving").anchor_scroll(Some(self.day.moving.clone())).child(label("Moving".into())).child(rows).into_any_element())
    }

    /// What got finished in the last day, newest first; a click shows all of a row.
    pub(super) fn finished_bay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        const FIRST: usize = 5;
        let g = glass();
        let list = self.finished_now(cx);
        if list.is_empty() {
            return None;
        }
        let all = self.acts(cx).bodies.contains("done:all");
        let show = if all || list.len() <= FIRST + 1 { list.len() } else { FIRST };
        let mut rows = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT));
        for (i, f) in list[..show].iter().enumerate() {
            let key = f.key();
            let open = self.acts(cx).bodies.contains(&key);
            let mut sub = vec![];
            if let What::Merged { base, prs } = &f.what {
                sub.push(if prs.len() == 1 { format!("#{} merged into {base}", prs[0].0) } else { format!("{} merged into {base}", prs.len()) });
            }
            if !f.space.is_empty() {
                sub.push(f.space.clone());
            }
            sub.push(when(f.at));
            let changes = match &f.what {
                What::Merged { prs, .. } if open => prs.clone(),
                _ => vec![],
            };
            let last = i + 1 == show;
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(key.clone()))
                    .reach()
                    .w_full()
                    .gap(px(9.0))
                    .items_start()
                    .px(px(12.0))
                    .py(px(8.0))
                    .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                    .when(i == 0, |el| el.rounded_t(px(14.0)))
                    .when(last, |el| el.rounded_b(px(14.0)))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(CARD)))
                    .child(
                        div()
                            .w(px(18.0))
                            .flex_none()
                            .text_center()
                            .text_size(px(12.0))
                            .line_height(px(19.0))
                            .font_weight(FontWeight::BOLD)
                            // A tick only for what is known to have gone well.
                            .map(|el| if f.met { el.text_color(rgb(DONE)).child("✓") } else { el.text_color(g.muted).child("·") }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .when(changes.is_empty(), |el| el.child(div().text_size(px(14.0)).line_height(px(19.0)).when(!open, look::lines(2)).child(f.words())))
                            .children(changes.into_iter().map(|(n, title, url)| {
                                h_flex()
                                    .id(SharedString::from(format!("{key}-{n}")))
                                    .reach()
                                    .w_full()
                                    .gap(px(7.0))
                                    .items_start()
                                    .text_size(px(14.0))
                                    .line_height(px(20.0))
                                    .hover(|s| s.text_color(rgb(CYAN)))
                                    .child(div().flex_none().text_color(g.muted).child(format!("#{n}")))
                                    .child(div().flex_1().min_w_0().child(title))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        super::talk::open_web_link(url.clone(), None, None, cx);
                                    }))
                            }))
                            .child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(g.muted).child(sub.join(" · "))),
                    )
                    .on_click(cx.listener({
                        let key = key.clone();
                        move |this, _, _, cx| {
                            let k = key.clone();
                            this.act(cx, |a| if !a.bodies.remove(&k) { a.bodies.insert(k); });
                        }
                    })),
            );
        }
        let more = (list.len() > FIRST + 1).then(|| self.more_line("done:all", all, format!("{} more", list.len() - show), cx));
        Some(v_flex().w_full().gap(px(8.0)).id("finished").anchor_scroll(Some(self.day.finished.clone())).child(label("Finished in the last day".into())).child(rows).children(more).into_any_element())
    }

    /// "6 more" under a list that shows its first ones, and "Fewer" once it shows all.
    pub(super) fn more_line(&mut self, key: &'static str, all: bool, more: String, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(key)
            .reach()
            .px(px(12.0))
            .py(px(4.0))
            .rounded(px(10.0))
            .cursor_pointer()
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(glass().muted)
            .hover(|s| s.bg(rgba(SOFT)).text_color(glass().text))
            .child(if all { "Fewer".to_string() } else { more })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.act(cx, |a| if !a.bodies.remove(key) { a.bodies.insert(key.to_string()); });
            }))
            .into_any_element()
    }

    /// Something of the tower's own, in a line that opens it.
    /// (`super::worst` has the words and their colour.)
    pub(super) fn folded(&mut self, key: &'static str, line: super::worst::Said, inside: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let open = self.acts(cx).bodies.contains(key);
        let (tone, line) = line;
        let color = if tone == card::Tone::Plain { glass().muted } else { card::tone(tone) };
        v_flex()
            .w_full()
            .gap(px(6.0))
            .child(
                h_flex()
                    .id(key)
                    .reach()
                    .gap(px(6.0))
                    .px(px(4.0))
                    .py(px(3.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .text_size(px(13.0))
                    .text_color(color)
                    .hover(|s| s.text_color(glass().text))
                    .child(div().flex_none().w(px(13.0)).text_size(px(17.0)).child(if open { "▾" } else { "▸" }))
                    .child(div().min_w_0().child(line))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.act(cx, |a| if !a.bodies.remove(key) { a.bodies.insert(key.to_string()); });
                    })),
            )
            .when(open, |el| el.child(inside))
            .into_any_element()
    }

    /// To a space's view: in this window, or in the full one from the panel.
    fn show_space(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.full.is_some() {
            self.nav_to(Scope::Space(name), cx);
        } else {
            self.show_full(Scope::Space(name), window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 60 * 60 * 1000;

    fn entry(at: u64, kind: &str, text: &str, space: &str) -> Entry {
        Entry { at, kind: kind.into(), text: text.into(), space: Some(space.into()), ..Default::default() }
    }

    fn merged(number: u64, title: &str, at: u64) -> (String, Pr) {
        let pr = Pr { repo: "acme/shop".into(), number, title: title.into(), base: "dev".into(), space: Some("cart".into()), merged_ms: Some(at), state: "merged".into(), ..Default::default() };
        (pr.key(), pr)
    }

    #[test]
    fn finished_is_the_last_days_receipts_merges_and_closed_spaces_newest_first() {
        let now = 100 * H;
        let mut closed = entry(98 * H, "space", "docs is resolved: its goal is achieved (Docs people find), and it is closed. The pages are live.", "docs");
        closed.status = Some("closed".into());
        let mut quiet = entry(97 * H, "space", "cart is quiet", "cart");
        quiet.status = Some("quiet".into());
        let entries = [
            entry(70 * H, "receipt", "Older than a day.", "cart"),
            entry(90 * H, "receipt", "The cart keeps its items.", "cart"),
            entry(91 * H, "answer", "Not a receipt.", "cart"),
            quiet,
            closed,
        ];
        let prs = BTreeMap::from([merged(1, "feat(cart): keep the cart", 95 * H), merged(2, "SHOP-9 Show the total", 99 * H), merged(3, "fix: old one", 60 * H)]);
        let list = finished(&entries, &prs, now);
        assert_eq!(list.iter().map(|f| f.words()).collect::<Vec<_>>(), ["Show the total, and keep the cart", "Closed: The pages are live.", "The cart keeps its items."]);
        assert_eq!(list.iter().map(Finished::count).sum::<usize>(), 4);
        // Ticked: what was merged and the goal that was met; a receipt doesn't say how it went.
        assert_eq!(list.iter().map(|f| f.met).collect::<Vec<_>>(), [true, true, false]);
    }

    /// Closed by force, or with a report that tells of a failure: no tick,
    /// and without any report it doesn't count as finished.
    #[test]
    fn only_what_went_well_gets_a_tick() {
        let closed = |at: u64, text: &str, space: &str| Entry { status: Some("closed".into()), ..entry(at, "space", text, space) };
        let entries = [
            closed(H, &crate::missions::closed_text("pay", None, ""), "pay"),
            closed(2 * H, &crate::missions::closed_text("bank", None, "Stopped half way: the bank refused the test account."), "bank"),
            closed(3 * H, &crate::missions::closed_text("docs", Some("Docs people find"), "The pages are live."), "docs"),
            closed(4 * H, &crate::missions::closed_text("tidy", Some(" "), ""), "tidy"),
            entry(5 * H, "receipt", "The load test could not run.", "cart"),
        ];
        let list = finished(&entries, &BTreeMap::new(), 6 * H);
        assert_eq!(
            list.iter().map(|f| (f.words(), f.met, f.count())).collect::<Vec<_>>(),
            [
                ("The load test could not run.".into(), false, 1),
                ("Closed, its goal met".into(), true, 1),
                ("Closed: The pages are live.".into(), true, 1),
                ("Closed: Stopped half way: the bank refused the test account.".into(), false, 1),
                ("Closed without a closing report".to_string(), false, 0),
            ]
        );
    }

    #[test]
    fn a_session_that_waits_is_named_and_not_counted_as_moving() {
        let stands = |held| model::Stands { name: "api".into(), held };
        let m = |stands: Vec<model::Stands>| Mission { name: "cart".into(), stands, ..Default::default() };
        let words = |list: Vec<Mission>| still_words(&Missions { open: list, ..Default::default() });
        assert_eq!(words(vec![m(vec![])]), None);
        assert_eq!(words(vec![m(vec![stands(false)]), m(vec![stands(true)])]).as_deref(), Some("1 stands still"), "one on hold is the user's own doing");
        assert_eq!(stands_words(&stands(false)), "api waits on its own screen, and no card asks you about it");
        assert_eq!(stands_words(&stands(true)), "api waits: its card is on hold");
        // What the line counts has a row, with a card open in the same space too.
        assert!(stands_alone(&Mission { needs: 1, ..m(vec![stands(false)]) }));
        assert!(!stands_alone(&Mission { at_work: true, ..m(vec![stands(false)]) }), "it is under what moves then");
    }

    #[test]
    fn a_closed_space_without_a_report_says_the_goal_it_met() {
        assert_eq!(closed_words("docs is resolved: its goal is achieved (Docs people find (fast)), and it is closed. No closing report."), "Closed, its goal met: Docs people find (fast)");
        assert_eq!(closed_words("docs is closed. No closing report."), NO_REPORT);
    }

    #[test]
    fn a_receipt_written_twice_is_one_line() {
        let entries = [entry(H, "receipt", "Done.", "a"), entry(2 * H, "receipt", "Done.", "a"), entry(2 * H, "receipt", "Done.", "b")];
        assert_eq!(finished(&entries, &BTreeMap::new(), 3 * H).len(), 2);
    }

    #[test]
    fn a_moving_space_says_what_its_last_active_session_does() {
        let member = |name: &str, at: u64, item: Option<&str>| model::Member {
            name: name.into(),
            status: "working".into(),
            progress: Some(crate::progress::Progress { step: item.map(|_| 2), steps: item.map(|_| 5), item: item.map(String::from), last_ms: at, ..Default::default() }),
            ..Default::default()
        };
        let m = Mission { name: "cart".into(), goal: "A cart that lasts".into(), sessions: vec![member("a", 1, Some("Writing the tests")), member("b", 9, Some("Running the tests"))], ..Default::default() };
        assert_eq!(doing(&m), ("Running the tests".into(), Some((2, 5))));
        // One that says nothing yet: what the space is for.
        let quiet = Mission { sessions: vec![member("a", 1, None)], ..m };
        assert_eq!(doing(&quiet), ("A cart that lasts".into(), None));
    }
}
