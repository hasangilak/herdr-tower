//! What stands in the place of a card that somebody else has just settled.
//!
//! After an answer of the user's own the next card stands there at once: they
//! know what they just did, and the line over the queue says it, with Undo.
//! But a card that goes while they read it (answered on the phone, not needed
//! any more) isn't simply another one from one moment to the next: its place
//! says what became of it first, as high as it was. Either way the next one
//! can be read from its first moment, and takes a press once its answers have
//! stood for a while; they are paler until then (`still`).
//!
//! A card the user picks, another view and Undo don't wait for it.

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, div, px};
use gpui_kit::component::{h_flex, v_flex};
use serde_json::Value;

use super::card::plain;
use super::held::{AWAY, Held};
use super::home::{CARD, LINE};
use super::{DONE, Panel, glass};
use crate::orb::look::{self, rgb, rgba};
use crate::orb::model::{self, Decision, Kind, Stage};

/// How long it says so.
pub(super) const SAYS: Duration = Duration::from_millis(1_500);

/// The same for a new window. (A test that isn't about it has the next card at once.)
pub(super) fn says() -> Duration {
    if cfg!(test) { Duration::ZERO } else { SAYS }
}

pub(super) struct Over {
    pub id: String,
    scope: String,
    line: String,
    title: String,
    high: f32,
    since: Instant,
    long: Duration,
    /// The card as it was held: it goes on as that when it is back meanwhile
    /// (a dialog that is read again can be gone for a moment).
    was: Option<Held>,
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
            by if by.starts_with("phone") => with("Answered on your phone"),
            by if by.starts_with("tower") => with("The tower answered"),
            _ => with("Answered"),
        },
    }
}

impl Panel {
    /// As if `by` more had gone by: a test's clock.
    #[cfg(test)]
    pub(super) fn age(&mut self, by: Duration) {
        self.still.age(by);
        let old = |at: &mut Instant| *at = at.checked_sub(by).unwrap();
        self.shown_face.iter_mut().for_each(|(_, at)| old(at));
        self.merge_face.iter_mut().for_each(|(_, at)| old(at));
        [&mut self.emptied, &mut self.keyed].into_iter().flatten().for_each(old);
        self.held.iter_mut().for_each(|h| h.age(by));
        if let Some(o) = &mut self.over {
            old(&mut o.since);
            o.was.iter_mut().for_each(|h| h.age(by));
        }
    }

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

    /// The card that was open has left `queue`, and not by the user's hand:
    /// what stands in its place for a moment. `None`: the next card may come.
    pub(super) fn just_over(&mut self, queue: &[Decision], cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = |id: &str| queue.iter().any(|d| d.id == id && d.yours());
        let scope = self.scope_key(cx);
        // (One picked and answered is no pick any more.)
        let picked = self.tower.read(cx).deck.focus.as_deref().is_some_and(open);
        // (Undo ends it itself: `undo_answer`.)
        let ends = self.over.take_if(|o| picked || o.scope != scope || o.since.elapsed() >= o.long || open(&o.id));
        if let Some(o) = ends.filter(|o| o.scope == scope && open(&o.id)) {
            self.held = o.was;
        }
        if self.over.is_none() {
            let gone = self.held.as_ref().filter(|h| !picked && h.scope == scope && !open(&h.d.id)).map(|h| h.d.clone())?;
            // (With nobody at the window it is no news: whoever comes back sees the next card.)
            let long = self.says;
            if long.is_zero() || !self.still.touched(AWAY) {
                return None;
            }
            let line = self.what_became(&gone, queue, cx)?;
            self.over = Some(Over { id: gone.id.clone(), scope, line, title: plain(gone.headline()), high: self.kept.high(), since: Instant::now(), long, was: self.held.take() });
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

    /// What became of `d` without the user. `None`: they did it here, just now.
    fn what_became(&self, d: &Decision, queue: &[Decision], cx: &App) -> Option<String> {
        let t = self.tower.read(cx);
        let state = t.state.as_ref().unwrap_or(&Value::Null);
        let all = |is: &dyn Fn(&str) -> bool| !d.prs.is_empty() && d.prs.iter().all(|p| is(&p.key()));
        let how = queue.iter().find(|x| x.id == d.id).cloned().or_else(|| model::over(state, &d.id));
        let here = t.deck.said_of(&d.id).is_some()
            || t.acts.dismissed.contains(&d.id)
            || d.question_id.as_ref().is_some_and(|q| t.acts.dismissed.contains(q))
            || self.hold.holding(&d.id)
            || t.acts.held_here(&d.id)
            || all(&|key| t.acts.merged.contains(key))
            || how.as_ref().is_some_and(|h| h.by == "mac");
        if here {
            return None;
        }
        if model::held(state).iter().any(|h| h.id == d.id) {
            return Some("On hold".into());
        }
        // It is open, and only gone from this list.
        if let Some(there) = self.decisions(cx).into_iter().find(|x| x.id == d.id && x.yours()) {
            return Some(if there.muted { "Its space is muted now" } else { "Not in this list any more" }.into());
        }
        let merged = all(&|key| t.prs.get(key).is_some_and(|pr| pr.state == "merged"));
        Some(became(d, how.as_ref(), merged))
    }
}
