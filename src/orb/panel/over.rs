//! What stands in the place of a card that has just left the queue.
//!
//! The next card doesn't slide under the finger: for a moment the place of
//! the one before says what became of it, as high as that card was. Then the
//! next one stands there. It can be read at once; a press on it counts once
//! its answers have stood for a while, and they are paler until then (`still`).
//!
//! A card the user picks, another view and Undo don't wait for it.

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, div, px};
use gpui_kit::component::{h_flex, v_flex};
use serde_json::Value;

use super::card::plain;
use super::held::AWAY;
use super::home::{CARD, LINE};
use super::{DONE, Panel, glass};
use crate::orb::look::{self, rgb, rgba};
use crate::orb::model::{self, Decision, Kind, Stage};

/// How long it says what the user just did here themselves, and what became
/// of a card without them.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pauses {
    pub here: Duration,
    pub elsewhere: Duration,
}

impl Pauses {
    pub(super) const REAL: Pauses = Pauses { here: Duration::from_millis(500), elsewhere: Duration::from_millis(1_500) };
    #[cfg(test)]
    pub(super) const NONE: Pauses = Pauses { here: Duration::ZERO, elsewhere: Duration::ZERO };
}

impl Default for Pauses {
    /// (A test that isn't about them has the next card at once.)
    #[cfg(test)]
    fn default() -> Self {
        Self::NONE
    }

    #[cfg(not(test))]
    fn default() -> Self {
        Self::REAL
    }
}

pub(super) struct Over {
    pub id: String,
    scope: String,
    line: String,
    title: String,
    high: f32,
    since: Instant,
    long: Duration,
}

/// What became of `d`, in a line.
fn became(d: &Decision, how: Option<&Decision>, merged: bool) -> String {
    if d.kind == Kind::Merge && merged {
        return "Merged".into();
    }
    let Some(how) = how else { return "Not open any more".into() };
    let answer = plain(how.answer.trim());
    let with = |who: &str| if answer.is_empty() { who.to_string() } else { format!("{who}: {answer}") };
    match how.state {
        Stage::Dismissed => "Put away".into(),
        Stage::Stopped if d.kind == Kind::Merge => "Not ready to merge any more".into(),
        Stage::Stopped | Stage::Open => "Not needed any more".into(),
        Stage::Answered | Stage::Answering => match how.by.as_str() {
            "mac" => with("You answered"),
            by if by.starts_with("phone") => with("Answered on your phone"),
            by if by.starts_with("tower") => with("The tower answered"),
            _ => with("Answered"),
        },
    }
}

impl Panel {
    fn scope_key(&self, cx: &App) -> String {
        format!("{:?}", self.tower.read(cx).nav.scope)
    }

    /// The card whose place it is, for `stay`: the open one, or the one just over.
    pub(super) fn in_place(&self) -> Option<&str> {
        self.over.as_ref().map(|o| o.id.as_str()).or(self.shown_open.as_deref())
    }

    /// The number keys belong to a card that is over: the next isn't there yet.
    /// (By the clock and the view: where no card is drawn, nothing takes `over` away.)
    pub(super) fn keeps_keys(&self, cx: &App) -> bool {
        self.over.as_ref().is_some_and(|o| o.since.elapsed() < o.long && o.scope == self.scope_key(cx))
    }

    /// The card that was open has left `queue`: what stands in its place for
    /// a moment. `None`: the next card may come.
    pub(super) fn just_over(&mut self, queue: &[Decision], cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = |id: &str| queue.iter().any(|d| d.id == id && d.yours());
        let scope = self.scope_key(cx);
        // (One picked and answered is no pick any more.)
        let picked = self.tower.read(cx).deck.focus.as_deref().is_some_and(open);
        self.over.take_if(|o| picked || o.scope != scope || o.since.elapsed() >= o.long || open(&o.id));
        if self.over.is_none() {
            let gone = self.held.as_ref().filter(|h| !picked && h.scope == scope && !open(&h.d.id)).map(|h| h.d.clone())?;
            let (line, long) = self.what_became(&gone, queue, cx);
            // (With nobody at the window it is no news: whoever comes back sees the next card.)
            if long.is_zero() || !self.still.touched(AWAY) {
                return None;
            }
            self.over = Some(Over { id: gone.id.clone(), scope, line, title: plain(gone.headline()), high: self.kept.high(), since: Instant::now(), long });
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(long + Duration::from_millis(10)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        (self.shown_open, self.shown_face, self.held) = (None, None, None);
        let (o, g) = (self.over.as_ref()?, glass());
        let el = v_flex()
            .debug_selector(|| "just-over".into())
            .w_full()
            .h(px(o.high))
            .overflow_hidden()
            .justify_center()
            .px(px(16.0))
            .gap(px(4.0))
            .rounded(px(18.0))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .child(
                h_flex()
                    .gap(px(8.0))
                    .items_start()
                    .text_size(px(15.0))
                    .line_height(px(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().flex_none().text_color(rgb(DONE)).child("✓"))
                    .child(div().min_w_0().map(look::lines(2)).child(o.line.clone())),
            )
            .child(div().pl(px(22.0)).text_size(px(13.0)).line_height(px(18.0)).text_color(g.muted).map(look::lines(1)).child(o.title.clone()));
        Some(el.into_any_element())
    }

    #[cfg(test)]
    pub(super) fn over_line(&self) -> Option<String> {
        self.over.as_ref().map(|o| o.line.clone())
    }

    /// What became of `d`, and how long that is said.
    fn what_became(&self, d: &Decision, queue: &[Decision], cx: &App) -> (String, Duration) {
        let Pauses { here, elsewhere } = self.pauses;
        let t = self.tower.read(cx);
        if let Some(said) = t.deck.said_of(&d.id) {
            // (An answer to a question is named as one; a merge says itself what it does.)
            let own = d.kind == Kind::Merge || said.starts_with("Answered");
            return (if own { said } else { format!("You answered: {said}") }, here);
        }
        if t.acts.dismissed.contains(&d.id) || d.question_id.as_ref().is_some_and(|q| t.acts.dismissed.contains(q)) {
            return ("Put away".into(), here);
        }
        let state = t.state.as_ref().unwrap_or(&Value::Null);
        if self.hold.holding(&d.id) || t.acts.held_here(&d.id) || model::held(state).iter().any(|h| h.id == d.id) {
            return ("On hold".into(), here);
        }
        let all = |is: &dyn Fn(&str) -> bool| !d.prs.is_empty() && d.prs.iter().all(|p| is(&p.key()));
        if all(&|key| t.acts.merged.contains(key)) {
            return ("Merged".into(), here);
        }
        let merged = all(&|key| t.prs.get(key).is_some_and(|pr| pr.state == "merged"));
        let how = queue.iter().find(|x| x.id == d.id).cloned().or_else(|| model::over(state, &d.id));
        // It is open, and only gone from this list.
        if let Some(there) = self.decisions(cx).into_iter().find(|x| x.id == d.id && x.yours()) {
            return (if there.muted { "Its space is muted now" } else { "Not in this list any more" }.into(), elsewhere);
        }
        let own = how.as_ref().is_some_and(|h| h.by == "mac");
        (became(d, how.as_ref(), merged), if own { here } else { elsewhere })
    }
}
