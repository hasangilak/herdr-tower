//! What sessions ask (see `crate::questions`), in the queue: the card of a
//! question set the tower leaves to the user (`decision: escalate`), as
//! `ask_card` draws it (C1 to C4 in the design). A set's questions go one at
//! a time (Back, Next, a review, Submit, as the terminal dialog does); each
//! shows the tower's three recommendations as one-tap answers (the first
//! its pick, with its reason; placeholders while they come, never in the
//! way), the dialog's own options, and "Other": your own answer, typed,
//! spoken (Control, as anywhere in the window) or with files. A tap on an
//! answer of a single question sends it; with several questions it goes on
//! to the next, and the last step reviews them all before Submit. The number
//! keys do what the taps do (`keys`). Answers go through the daemon
//! (`crate::answers`), which types them into the session. The policy (how
//! much the tower answers by itself) is in Settings.

use std::collections::{HashMap, HashSet};

use gpui::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use crate::orb::look::{self, fill, rgb, rgba};
use gpui_kit::component::input::{InputContent, InputEvent, Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use serde_json::{Value, json};

use super::keys::Reach as _;
use super::home::{LINE, SOFT, acts_row, card_box, card_title, cstat, dismiss_mark, kbd, mbtn, verbatim};
use super::still::{No, Takes};
use super::{AMBER, NAVY, PALE, Panel, ROSE, glass, message_parts};
use crate::orb::model::{self, Decision};
use crate::questions::{QuestionSet, Tab, TabRecs};

/// What the user chose on one question.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) enum Choice {
    /// Nothing yet (the first recommendation, once there are some).
    #[default]
    None,
    /// A recommendation, by its place.
    Rec(usize),
    /// Options of the dialog, by index (one on a single-choice question; on
    /// a multi-choice one, with the typed answer if there is one).
    Opts(Vec<usize>),
    /// Only the typed answer.
    Other,
}

/// The choice that counts: nothing chosen means the first recommendation.
pub(super) fn effective(choice: &Choice, recs: Option<&TabRecs>) -> Choice {
    match choice {
        Choice::None if recs.is_some_and(|r| !r.options.is_empty()) => Choice::Rec(0),
        c => c.clone(),
    }
}

/// The recommendations for question `t`.
fn recs_of(set: &QuestionSet, t: usize) -> Option<&TabRecs> {
    set.recommendations.as_ref()?.iter().find(|r| r.tab == t)
}

/// `choice` as the recommendations stand now. The one that was taken (it said
/// `taken`) may have another place by now; `None`: it isn't among them any more.
fn still_said(choice: &Choice, taken: Option<&String>, recs: Option<&TabRecs>) -> Option<Choice> {
    match (choice, taken) {
        (Choice::Rec(i), Some(label)) => {
            let offered = &recs?.options;
            let same = |i: &usize| offered.get(*i).is_some_and(|r| r.label == *label);
            Some(*i).filter(same).or_else(|| (0..offered.len()).find(same)).map(Choice::Rec)
        }
        (choice, _) => Some(choice.clone()),
    }
}

/// The answer for tab `t` as the daemon takes it (`{tab, choice,
/// attachments?}`), or `None` if it has none yet. `other`: the typed
/// answer's text, `files`: the files with it.
pub(super) fn answer_of(t: usize, tab: &Tab, recs: Option<&TabRecs>, choice: &Choice, other: &str, files: &[String]) -> Option<Value> {
    let other = other.trim();
    let typed = |mut a: Value| {
        if !files.is_empty() {
            a["attachments"] = json!(files);
        }
        Some(a)
    };
    match effective(choice, recs) {
        Choice::Rec(i) => recs?.options.get(i).map(|r| json!({ "tab": t, "choice": r.choice })),
        Choice::Opts(v) if tab.multi && !other.is_empty() => typed(json!({ "tab": t, "choice": { "options": v, "other": other } })),
        Choice::Opts(v) if tab.multi && !v.is_empty() => Some(json!({ "tab": t, "choice": { "options": v } })),
        Choice::Opts(v) if !v.is_empty() => Some(json!({ "tab": t, "choice": v[0] })),
        Choice::Other if !other.is_empty() => typed(json!({ "tab": t, "choice": { "other": other } })),
        _ => None,
    }
}

/// The answer in a few words, for the review: `Postgres`, `Tests, Exports`, `“A staging app first” + 1 file`.
pub(super) fn summary(tab: &Tab, recs: Option<&TabRecs>, choice: &Choice, other: &str, files: usize) -> Option<String> {
    let other = other.trim();
    let quoted = || {
        let mut s = format!("“{}”", other.lines().next().unwrap_or(""));
        if files > 0 {
            s += &format!(" + {files} file{}", if files == 1 { "" } else { "s" });
        }
        s
    };
    match effective(choice, recs) {
        Choice::Rec(i) => recs?.options.get(i).map(|r| r.label.clone()),
        Choice::Opts(v) if !v.is_empty() || (tab.multi && !other.is_empty()) => {
            let mut parts: Vec<String> = v.iter().filter_map(|i| tab.options.get(*i).map(|o| o.label.clone())).collect();
            if tab.multi && !other.is_empty() {
                parts.push(quoted());
            }
            Some(parts.join(", "))
        }
        Choice::Other if !other.is_empty() => Some(quoted()),
        _ => None,
    }
}

/// Clicking an option: on a single-choice question it is the answer; on a
/// multi-choice one it is ticked or unticked (keeping a typed answer).
pub(super) fn toggle(choice: &Choice, multi: bool, option: usize) -> Choice {
    if !multi {
        return Choice::Opts(vec![option]);
    }
    let mut v = match choice {
        Choice::Opts(v) => v.clone(),
        _ => vec![],
    };
    if let Some(at) = v.iter().position(|o| *o == option) {
        v.remove(at);
    } else {
        v.push(option);
        v.sort();
    }
    Choice::Opts(v)
}

/// The sets the user decides, newest last.
pub(super) fn escalated(state: &Value, dismissed: &HashSet<String>) -> Vec<QuestionSet> {
    let mut sets: Vec<QuestionSet> = state["questions"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| serde_json::from_value::<QuestionSet>(v.clone()).ok()).collect())
        .unwrap_or_default();
    sets.retain(|s| s.decision.as_deref() == Some("escalate") && !dismissed.contains(&s.id) && !s.tabs.is_empty());
    sets.sort_by_key(|s| s.at_ms);
    sets
}

/// The sessions (by address) whose open question the tower answers itself, or
/// still reads: they go on without the user.
pub(super) fn answered_by_tower(state: &Value) -> HashSet<String> {
    let sets = state["questions"].as_array().into_iter().flatten();
    sets.filter(|s| s["decision"] != "escalate" && matches!(s["status"].as_str(), Some("open" | "answering")))
        .filter_map(|s| s["session"].as_str().map(String::from))
        .collect()
}

/// A card's state, kept while its set is open.
#[derive(Default)]
pub(super) struct Card {
    /// The question showing (`tabs.len()`: the review).
    step: usize,
    /// The one the user's own hand went to. (Its dialog can move the card, too.)
    went: Option<usize>,
    choices: Vec<Choice>,
    /// What the recommendation taken for a question said (`Choice::Rec` is only its place).
    taken: HashMap<usize, String>,
    /// The typed answer per question (text and file tokens).
    others: Vec<Option<InputContent>>,
    sending: bool,
    error: Option<String>,
    /// Said under the card, not an error ("read again: check this one").
    note: Option<String>,
    /// The questions as the card last showed them, to tell what changed
    /// when the set is read again under a new id.
    tabs: Vec<Tab>,
    /// The dialog's own options are showing (folded away while there are
    /// recommendations, so the card fits).
    options_open: bool,
    /// It stopped and the user wants another go: the questions show again.
    again: bool,
    /// What was typed in its "Other" fields before (`crate::unsent`) was read back.
    hydrated: bool,
    /// Where the dialog was (its tab, and which tabs were answered there)
    /// when the card last followed it.
    followed: Option<(usize, Vec<bool>)>,
}

impl Card {
    /// To question `step`, not by the user's hand.
    fn moves(&mut self, step: usize) {
        if self.step != step {
            (self.step, self.went) = (step, None);
        }
    }

    /// To question `step`, by what the user pressed.
    fn goes(&mut self, step: usize) {
        (self.step, self.went) = (step, Some(step));
    }
}

impl Asks {
    /// The question that card `id` shows is the one the user went to.
    pub(super) fn by_hand(&self, id: &str) -> bool {
        self.cards.get(id).is_some_and(|c| c.went == Some(c.step))
    }

    /// What is chosen for question `t`, as its recommendations stand now.
    fn chosen(&self, set: &QuestionSet, t: usize) -> Choice {
        let Some(card) = self.cards.get(&set.id) else { return Choice::None };
        card.choices.get(t).and_then(|c| still_said(c, card.taken.get(&t), recs_of(set, t))).unwrap_or_default()
    }
}

#[cfg(test)]
impl Asks {
    /// Of set `id`'s card: the question showing, whether its answers were sent off (or tried to), and what is chosen.
    pub(super) fn seen(&self, id: &str) -> (usize, bool, String) {
        self.cards.get(id).map(|c| (c.step, c.sending || c.error.is_some(), format!("{:?}", c.choices))).unwrap_or_default()
    }
}

/// A tab of a set's dialog the user answered in the session's terminal:
/// it stands, and the card asks it no more.
pub(super) fn there(set: &QuestionSet, t: usize) -> bool {
    set.kind == "claude-ask" && set.tabs.len() > 1 && set.tabs.get(t).is_some_and(|tab| tab.answered)
}

/// Every question of the set was answered in the terminal: only Submit is left.
pub(super) fn all_there(set: &QuestionSet) -> bool {
    (0..set.tabs.len()).all(|t| there(set, t))
}

/// The first question still open after `t` (the review: `tabs.len()`).
pub(super) fn next_open(set: &QuestionSet, t: usize) -> usize {
    (t + 1..set.tabs.len()).find(|i| !there(set, *i)).unwrap_or(set.tabs.len())
}

/// The card follows its dialog: when the dialog shows another tab, or other
/// tabs answered (the user answering it in the terminal), the card goes to
/// where the dialog is (its review to the card's). A card the user moves on
/// the Mac stays where they put it while the dialog stays put.
pub(super) fn follow_dialog(card: &mut Card, set: &QuestionSet) {
    let n = set.tabs.len();
    let now = (set.current_tab, set.tabs.iter().map(|t| t.answered).collect::<Vec<bool>>());
    if n < 2 || card.sending || card.followed.as_ref() == Some(&now) {
        return;
    }
    card.followed = Some(now);
    card.moves(set.current_tab.min(n));
}

/// What a number key, or the tap it stands for, does on a set's card.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Key {
    /// A recommendation, by its place.
    Rec(usize),
    /// An option of the dialog, by its place.
    Opt(usize),
    Submit,
    /// Back to the first question.
    Change,
    /// Show the session in Herdr.
    Show,
    /// Answer it again.
    Again,
}

/// The keys of a set's card as it shows, key 1 first. On a question: the
/// tower's recommendations, or the dialog's own options while those are
/// still coming. On the review: Submit, then Change. On a card that
/// stopped: the session, then another go. None while an answer goes in.
pub(super) fn keys(set: &QuestionSet, step: usize, busy: bool, again: bool) -> Vec<Key> {
    if busy {
        return vec![];
    }
    if set.status == "failed" && !again {
        return vec![Key::Show, Key::Again];
    }
    if only_in_session(set).is_some() {
        return vec![Key::Show];
    }
    let n = set.tabs.len();
    if n > 1 && step >= n {
        return if all_there(set) { vec![Key::Submit] } else { vec![Key::Submit, Key::Change] };
    }
    if there(set, step) {
        return vec![];
    }
    let Some(tab) = set.tabs.get(step) else { return vec![] };
    if unread(set, step) && n > 1 {
        return vec![];
    }
    match set.recommendations.as_ref().and_then(|r| r.iter().find(|r| r.tab == step)) {
        Some(r) if !r.options.is_empty() => (0..r.options.len().min(3)).map(Key::Rec).collect(),
        _ => (0..tab.options.len().min(9)).map(Key::Opt).collect(),
    }
}

/// What a card says when not all of a command is known.
pub(super) const NOT_ALL: &str = "This isn't all of it: the tower can read only a part of what it would run. Answer it in the session.";

/// Why `set` takes its answer in its session only, so that its card has nothing to press but the way there: the tower
/// doesn't know the dialog, or can't read all of what it would run. (Its reason says so too when the transcript has
/// another command than the screen: a window isn't told more of that.)
pub(super) fn only_in_session(set: &QuestionSet) -> Option<&'static str> {
    use crate::questions::{ONLY_THERE, UNREAD, only_there, unread};
    if only_there(set) { Some(ONLY_THERE) } else { (unread(set) || set.reason == UNREAD).then_some(NOT_ALL) }
}

/// Such a one's words: why, and every question with its options, to read; or as much of the command as is known.
pub(super) fn only_there_words(set: &QuestionSet, headline: AnyElement) -> Vec<AnyElement> {
    let g = glass();
    let one = set.tabs.len() == 1;
    if !crate::questions::only_there(set) {
        return vec![headline, verbatim(set.detail.trim_end().to_string()), cstat(NOT_ALL, true)];
    }
    let mut out = vec![headline, cstat(sentence(crate::questions::ONLY_THERE), false)];
    for (t, tab) in set.tabs.iter().enumerate() {
        let id = format!("there-{}-{t}", set.id);
        let options = tab.options.iter().map(|o| {
            let about = o.description.trim();
            h_flex().items_start().gap(px(8.0)).child(div().flex_none().child("·")).child(
                v_flex().flex_1().min_w_0().child(div().text_color(g.text).child(o.label.clone())).when(!about.is_empty(), |el| el.child(div().child(about.to_string()))),
            )
        });
        out.push(
            v_flex()
                .debug_selector(move || id)
                .gap(px(3.0))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(g.muted)
                .when(!one, |el| el.child(div().font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(tab.question.clone())))
                .children(options)
                .into_any_element(),
        );
    }
    out
}

/// A tab of a Claude dialog whose question wasn't read yet (only the
/// screen's tab was, before the session's transcript had the rest).
pub(super) fn unread(set: &QuestionSet, t: usize) -> bool {
    set.kind == "claude-ask" && set.tabs.get(t).is_some_and(|tab| tab.question.trim().is_empty() || tab.options.is_empty())
}

/// A card carried over to its set read again (`new.replaces` it): what was
/// chosen stays for the questions that didn't change; the others start
/// over, the card shows the first of them, and says so. (One that wasn't
/// read before is no change: the card stays where it is.)
pub(super) fn carry_card(mut card: Card, new: &QuestionSet) -> Card {
    let n = new.tabs.len();
    let changed: Vec<usize> = (0..n).filter(|t| !card.tabs.get(*t).is_some_and(|old| crate::questions::same_tab(old, &new.tabs[*t]))).collect();
    card.choices.resize(n, Choice::None);
    card.others.resize(n, None);
    for t in &changed {
        card.choices[*t] = Choice::None;
        card.others[*t] = None;
    }
    card.error = None;
    card.sending = false;
    let was_read = |t: &usize| new.kind != "claude-ask" || card.tabs.get(*t).is_some_and(|old| !old.question.trim().is_empty() && !old.options.is_empty());
    card.note = changed.into_iter().find(was_read).map(|t| {
        card.moves(t);
        let title = &new.tabs[t].title;
        if title.is_empty() { "The session's questions were read again: check this one, then submit.".to_string() } else { format!("The session's questions were read again: check “{title}”, then submit.") }
    });
    card.tabs = new.tabs.clone();
    card
}

/// The panel's question cards.
#[derive(Default)]
pub(super) struct Asks {
    cards: HashMap<String, Card>,
    /// The "Other" field, and the question it is open on (set id, tab).
    other: Option<(String, usize, Entity<TextareaState>)>,
    /// The policy just chosen, until the daemon says it too.
    pub policy: Option<String>,
}

impl Asks {
    /// The "Other" field is open, on whichever card.
    pub(super) fn field_open(&self) -> bool {
        self.other.is_some()
    }

    /// The "Other" field, if it is open and has the keyboard: dictation and
    /// files go there.
    pub(super) fn other_focused(&self, window: &Window, cx: &App) -> Option<Entity<TextareaState>> {
        let (_, _, field) = self.other.as_ref()?;
        gpui::Focusable::focus_handle(field.read(cx), cx).is_focused(window).then(|| field.clone())
    }

    /// The "Other" field open on the card `id` (a decision's, or a question set's).
    pub(super) fn other_of_card(&self, id: &str) -> Option<Entity<TextareaState>> {
        self.other.as_ref().filter(|(oid, _, _)| oid == id).map(|(_, _, f)| f.clone())
    }

    /// The same, when it is open on that question.
    pub(super) fn other_open(&self, id: &str, tab: usize) -> Option<Entity<TextareaState>> {
        self.other.as_ref().filter(|(oid, ot, _)| oid == id && *ot == tab).map(|(_, _, f)| f.clone())
    }

    /// Lets the open "Other" field go (what it held was sent).
    pub(super) fn close_other(&mut self) {
        self.other = None;
    }

    /// What card `id` kept typed goes (sent, or let go).
    pub(super) fn forget_typed(&mut self, id: &str) {
        if let Some(c) = self.cards.get_mut(id) {
            c.others.clear();
            c.choices.clear();
        }
    }

}

impl Panel {
    pub(super) fn open_sets(&self, cx: &App) -> Vec<QuestionSet> {
        let t = self.tower.read(cx);
        escalated(t.state.as_ref().unwrap_or(&Value::Null), &t.acts.dismissed)
    }

    /// Looks at the open sets again: a card whose set is gone goes, and one
    /// whose set was read again under a new id carries on.
    pub(super) fn watch_sets(&mut self, cx: &mut Context<Self>) {
        let sets = self.open_sets(cx);
        let mut open: HashSet<String> = sets.iter().map(|s| s.id.clone()).collect();
        // A set read again under a new id: its card carries on (what was chosen, the open field).
        for set in &sets {
            let Some(old) = set.replaces.as_ref().filter(|old| !open.contains(*old)) else { continue };
            if let Some(card) = self.asks.cards.remove(old) {
                self.asks.cards.insert(set.id.clone(), carry_card(card, set));
            }
            if let Some((oid, _, _)) = self.asks.other.as_mut().filter(|(oid, _, _)| oid == old) {
                *oid = set.id.clone();
            }
        }
        // Each card follows its dialog (answered tab by tab in the terminal, it moves on).
        for set in &sets {
            if let Some(card) = self.asks.cards.get_mut(&set.id) {
                follow_dialog(card, set);
            }
        }
        // A decision with no dialog behind it has a card too (its "Other" field).
        open.extend(self.decisions(cx).into_iter().filter(|d| d.live()).map(|d| d.id));
        self.asks.cards.retain(|id, _| open.contains(id));
        if self.asks.other.as_ref().is_some_and(|(id, _, _)| !open.contains(id)) {
            self.asks.other = None;
        }
    }

    /// The set's typed answer for a tab: the open field's, else the one kept.
    pub(super) fn other_of(&self, id: &str, tab: usize, cx: &App) -> InputContent {
        if let Some((oid, ot, field)) = &self.asks.other
            && oid == id
            && *ot == tab
        {
            return field.read(cx).content();
        }
        self.asks.cards.get(id).and_then(|c| c.others.get(tab).cloned().flatten()).unwrap_or_else(|| InputContent::new(""))
    }

    /// The question of `set` its card shows (`tabs.len()`: the review).
    pub(super) fn step_of(&mut self, set: &QuestionSet) -> usize {
        let kept = self.step_kept(&set.id);
        let n = set.tabs.len();
        let c = self.asks.cards.entry(set.id.clone()).or_default();
        // (Also while its step is kept: a set asked anew goes by what this one asked. And more of it may be read by now.)
        if c.tabs.is_empty() || (c.tabs.len() == n && (0..n).any(|t| c.tabs[t].question.trim().is_empty() && !unread(set, t))) {
            c.tabs = set.tabs.clone();
        }
        if let Some(step) = kept {
            return step.min(n);
        }
        follow_dialog(c, set);
        c.step = c.step.min(if n > 1 { n } else { 0 });
        if set.status != "failed" {
            c.again = false;
        }
        c.step
    }

    /// It stopped, and the user wants another go.
    pub(super) fn again(&self, id: &str) -> bool {
        self.asks.cards.get(id).is_some_and(|c| c.again)
    }

    /// What was chosen on question `t`.
    pub(super) fn chosen(&self, id: &str, t: usize) -> Choice {
        self.asks.cards.get(id).and_then(|c| c.choices.get(t)).cloned().unwrap_or_default()
    }

    /// (Its answer goes in, why it didn't, what to say of it.)
    pub(super) fn card_notes(&self, id: &str) -> (bool, Option<String>, Option<String>) {
        // (What is said of the questions read again comes with them.)
        let note = |c: &Card| c.note.clone().filter(|_| self.step_kept(id).is_none());
        self.asks.cards.get(id).map(|c| (c.sending, c.error.clone(), note(c))).unwrap_or_default()
    }

    /// Opens "Other" on a question, or on a decision's card (`tab` 0),
    /// keeping what was typed on another.
    pub(super) fn open_other(&mut self, id: &str, tab: usize, hint: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_other(cx);
        self.hydrate_card(id);
        let content = self.asks.cards.get(id).and_then(|c| c.others.get(tab).cloned().flatten()).unwrap_or_else(|| InputContent::new(""));
        // Enter answers, as the card's own button does; Shift+Enter is a new line.
        let field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5).submit_on_enter(true).placeholder(hint));
        field.update(cx, |s, cx| s.focus(window, cx));
        // What it held (kept, or from before a restart), the caret at its end: what is typed next goes on from there.
        let end = content.text().len();
        self.set_content(&field, content, end, window, cx);
        cx.subscribe_in(&field, window, move |this, field, ev: &InputEvent, _, cx| {
            // Only while it is the open field (an answer that went closed it, and its words with it),
            // and for what it is open on now: a dialog read again has another id.
            let Some((id, tab)) = this.asks.other.as_ref().filter(|(_, _, f)| f == field).map(|(id, tab, _)| (id.clone(), *tab)) else { return };
            match ev {
                InputEvent::PressEnter { shift: false, .. } => this.other_entered(&id, tab, cx),
                // Kept as it stands: it comes back after a restart, or with the window opened again.
                InputEvent::Change => crate::unsent::put(&crate::unsent::Key::other(&id, tab), super::typed::draft_of(&field.read(cx).content())),
                _ => {}
            }
        })
        .detach();
        let card = self.asks.cards.entry(id.to_string()).or_default();
        card.choices.resize(card.choices.len().max(tab + 1), Choice::None);
        if !matches!(card.choices[tab], Choice::Opts(_)) {
            card.choices[tab] = Choice::Other;
        }
        self.asks.other = Some((id.to_string(), tab, field.clone()));
        self.words_count(cx);
        cx.subscribe(&field, |this, field, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && this.asks.other.as_ref().is_some_and(|(_, _, f)| *f == field) {
                this.words_count(cx);
            }
        })
        .detach();
        self.tower.update(cx, |t, _| t.deck.stays());
        cx.notify();
    }

    /// On a question that takes one answer, the words in its open field are that answer as soon as there are any, whatever was
    /// chosen before. (Where several can be ticked they go with the ticks.) Whether there are.
    fn words_count(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((id, tab, field)) = self.asks.other.clone() else { return false };
        if field.read(cx).content().text().trim().is_empty() {
            return false;
        }
        let ticks = self.open_sets(cx).iter().find(|s| s.id == id).and_then(|s| s.tabs.get(tab)).is_some_and(|t| t.multi);
        if !ticks && self.asks.cards.get(&id).and_then(|c| c.choices.get(tab)).is_some_and(|c| *c != Choice::Other) {
            self.choose(&id, tab, Choice::Other, cx);
        }
        true
    }

    /// Enter in the open field of question `t`, or the button by it: its words go out. With none typed nothing does, whatever was
    /// chosen before.
    pub(super) fn commit_words(&mut self, set: &QuestionSet, t: usize, cx: &mut Context<Self>) {
        let one = set.tabs.get(t).is_some_and(|tab| !tab.multi);
        // (As before, "Next" goes on to the next of several with nothing answered.)
        if !self.words_count(cx) && one && (set.tabs.len() == 1 || !look::before()) {
            self.asks.cards.entry(set.id.clone()).or_default().error = Some("Nothing is typed here yet.".into());
            return cx.notify();
        }
        self.commit(set, t, cx);
    }

    /// Enter in a card's typed answer: what the card's own button does.
    /// A question's: Answer (one question), else Next or Review, never
    /// while its answer goes in. A decision's own words: Answer.
    fn other_entered(&mut self, id: &str, tab: usize, cx: &mut Context<Self>) {
        // What the words answer isn't so any more: as for a press on Send, first what is. The words stay.
        if let Some(card) = self.stale_at(id, cx) {
            let button = self.still.one_of([format!("send-{card}"), format!("send-{id}"), format!("next-{id}")]).unwrap_or_else(|| format!("send-{card}").into());
            return self.not_sent(&button, No::Changed, cx);
        }
        // It can't be taken back, and there is more to read: that first. The words stay.
        if let Some((card, no)) = self.unread_at(id) {
            let button = self.still.one_of([format!("send-{card}"), format!("send-{id}"), format!("next-{id}")]).unwrap_or_else(|| format!("send-{card}").into());
            return self.not_sent(&button, no, cx);
        }
        if let Some(set) = self.open_sets(cx).into_iter().find(|s| s.id == id) {
            let sending = self.asks.cards.get(id).is_some_and(|c| c.sending);
            if !sending && !matches!(set.status.as_str(), "answering" | "queued") {
                self.commit_words(&set, tab, cx);
            }
            return;
        }
        self.answer_words(id, cx);
    }

    /// What was typed in a card's "Other" fields before (kept by
    /// `crate::unsent`: before a restart, in a window closed since) is the
    /// card's again, once: a question whose words were typed has "Other"
    /// chosen again.
    pub(super) fn hydrate_card(&mut self, id: &str) {
        let card = self.asks.cards.entry(id.to_string()).or_default();
        if card.hydrated {
            return;
        }
        card.hydrated = true;
        for (key, d) in crate::unsent::with_prefix(&crate::unsent::Key::others_of(id)) {
            let Some(tab) = key.rsplit(':').next().and_then(|t| t.parse::<usize>().ok()).filter(|t| *t < 64) else { continue };
            card.others.resize(card.others.len().max(tab + 1), None);
            if card.others[tab].is_none() {
                card.others[tab] = Some(super::typed::content_of(&d));
                card.choices.resize(card.choices.len().max(tab + 1), Choice::None);
                if matches!(card.choices[tab], Choice::None) {
                    card.choices[tab] = Choice::Other;
                }
            }
        }
    }

    /// What a decision's card keeps typed in its "Other" field, if anything (its closed pill shows it).
    pub(super) fn other_kept(&self, id: &str) -> Option<String> {
        let c = self.asks.cards.get(id)?.others.first()?.as_ref()?;
        let text = c.text().split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }

    /// Keeps the open field's answer with its question.
    fn keep_other(&mut self, cx: &App) {
        if let Some((id, tab, field)) = self.asks.other.take() {
            let content = field.read(cx).content();
            let card = self.asks.cards.entry(id).or_default();
            card.others.resize(card.others.len().max(tab + 1), None);
            card.others[tab] = Some(content);
        }
    }

    /// Files for the typed answer (the + by it, or dropped while it has the keyboard).
    pub(super) fn pick_other_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Attach".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some((_, _, field)) = this.asks.other.clone() {
                        this.attach_to(&field, paths, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn choose(&mut self, id: &str, tab: usize, choice: Choice, cx: &mut Context<Self>) {
        let card = self.asks.cards.entry(id.to_string()).or_default();
        card.choices.resize(card.choices.len().max(tab + 1), Choice::None);
        card.choices[tab] = choice;
        card.error = None;
        cx.notify();
    }

    pub(super) fn go(&mut self, id: &str, step: usize, cx: &mut Context<Self>) {
        self.keep_other(cx);
        self.asks.cards.entry(id.to_string()).or_default().goes(step);
        cx.notify();
    }

    /// The same by a press on Back, or on a question of the review: on a card that changed it shows that first.
    pub(super) fn turn_to(&mut self, id: &str, step: usize, cx: &mut Context<Self>) {
        match self.stale_at(id, cx) {
            Some(_) => self.show_news(cx),
            None => self.go(id, step, cx),
        }
    }

    /// The answers for every question, or the first one still unanswered.
    fn answers(&self, set: &QuestionSet, cx: &App) -> Result<Vec<Value>, usize> {
        let card = self.asks.cards.get(&set.id);
        let mut out = vec![];
        for (t, tab) in set.tabs.iter().enumerate() {
            // Answered in the terminal: it stands, and nothing is sent for it.
            if there(set, t) {
                continue;
            }
            if unread(set, t) {
                return Err(t);
            }
            let recs = recs_of(set, t);
            let choice = card.and_then(|c| c.choices.get(t)).cloned().unwrap_or_default();
            let choice = still_said(&choice, card.and_then(|c| c.taken.get(&t)), recs).ok_or(t)?;
            let (text, files) = message_parts(&self.other_of(&set.id, t, cx));
            let files: Vec<String> = files.iter().map(|p| crate::history::keep_attachment(p).display().to_string()).collect();
            out.push(answer_of(t, tab, recs, &choice, &text, &files).ok_or(t)?);
        }
        Ok(out)
    }

    fn submit(&mut self, set: &QuestionSet, cx: &mut Context<Self>) {
        self.keep_other(cx);
        let answers = match self.answers(set, cx) {
            Ok(a) => a,
            Err(t) => {
                let card = self.asks.cards.entry(set.id.clone()).or_default();
                let changed = card.choices.get(t).is_some_and(|c| still_said(c, card.taken.get(&t), recs_of(set, t)).is_none());
                if changed {
                    card.choices[t] = Choice::None;
                }
                card.goes(t);
                card.note = None;
                card.error = Some(if unread(set, t) {
                    "This question hasn't been read yet: it shows here in a moment, or answer it in the session.".into()
                } else if changed {
                    "The answer you chose here isn't offered any more. Look, then choose again.".into()
                } else {
                    "This one needs an answer first.".into()
                });
                cx.notify();
                return;
            }
        };
        // What the queue says once it has landed.
        let said = match (set.tabs.len(), answers.len()) {
            (1, _) => model::receipt_text(&self.answer_summary(set, 0, cx).unwrap_or_default()),
            (_, 0) => "Submitted the answers given in the terminal.".to_string(),
            (_, 1) => "Answered 1 question.".to_string(),
            (_, k) => format!("Answered {k} questions."),
        };
        // The decision this set stands for. The daemon's own (`d…`) is
        // answered by its id, so every session that asks the same gets the
        // answer; an older daemon's is the set itself.
        let asked = self
            .decisions(cx)
            .into_iter()
            .find(|d| d.question_id.as_deref() == Some(set.id.as_str()) || d.sessions.iter().any(|s| s.question_id.as_deref() == Some(set.id.as_str())));
        // One question, answered in words: "Make it a rule" is offered where its answer may become one.
        let rule = match (set.tabs.len(), &asked) {
            (1, Some(d)) => self.answer_summary(set, 0, cx).and_then(|answer| model::rule_offer(d, &answer)),
            _ => None,
        };
        let decision = asked.map(|d| d.id).unwrap_or_else(|| set.id.clone());
        if !look::before() {
            let target = if crate::decisions::is_id(&decision) { decision.clone() } else { set.id.clone() };
            let given = answers.len();
            let body = if crate::decisions::is_id(&target) { self.signed(json!({ "answers": answers, "shown": set.id })) } else { Value::Array(answers) };
            let said = match (set.tabs.len(), given) {
                (1, _) => self.answer_summary(set, 0, cx).unwrap_or_else(|| "Answered".into()),
                (_, 0) => "Sent as answered in the terminal".into(),
                (_, 1) => "1 answer".into(),
                (_, k) => format!("{k} answers"),
            };
            if let Some(card) = self.asks.cards.get_mut(&set.id) {
                (card.error, card.note, card.again) = (None, None, false);
            }
            return self.leave(&decision, said, rule, model::Send::Answer { target, body }, cx);
        }
        let target = if crate::decisions::is_id(&decision) { decision.clone() } else { set.id.clone() };
        self.tower.update(cx, |t, cx| {
            t.deck.answered_with(&decision, said, rule);
            // An answer on its way, in either window.
            t.acts.sent.insert(set.id.clone());
            cx.notify();
        });
        let card = self.asks.cards.entry(set.id.clone()).or_default();
        card.sending = true;
        card.again = false;
        card.error = None;
        card.note = None;
        let id = set.id.clone();
        // A decision's answer says which set's card it was given on: the tower types it only
        // where it means the same, and nowhere if that card is gone.
        let body = match crate::decisions::is_id(&target) {
            true => self.signed(json!({ "answers": answers, "shown": set.id })),
            false => Value::Array(answers),
        };
        let task = cx.background_executor().spawn(async move { crate::answers::answer(&target, body, true) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.tower.update(cx, |t, cx| {
                    t.acts.sent.remove(&id);
                    if result.is_err() {
                        t.deck.retract(&decision);
                    }
                    cx.notify();
                });
                if let Some(card) = this.asks.cards.get_mut(&id) {
                    card.sending = false;
                    match result {
                        Err(e) => card.error = Some(format!("{e:#}")),
                        // Its answers went: what was typed for them is not kept.
                        Ok(_) => crate::unsent::clear(&crate::unsent::Key::others_of(&id)),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes a card off the queue (`tower dismiss`): nothing is sent. The
    /// daemon's own decision goes by its id, and its sessions' question sets
    /// with it; an older daemon's is the set itself.
    pub(super) fn dismiss_card(&mut self, d: &Decision, cx: &mut Context<Self>) {
        let sets: Vec<String> = d.question_id.iter().cloned().chain(d.sessions.iter().filter_map(|s| s.question_id.clone())).collect();
        let asked: Vec<QuestionSet> = self.open_sets(cx).into_iter().filter(|s| sets.contains(&s.id)).collect();
        self.act(cx, |a| {
            a.dismissed.insert(d.id.clone());
            a.dismissed.extend(sets.iter().cloned());
            a.away.extend(asked.into_iter().map(|s| (s.id.clone(), s)));
        });
        let target = if crate::decisions::is_id(&d.id) { d.id.clone() } else { d.question_id.clone().unwrap_or_else(|| d.id.clone()) };
        let (card, asked) = (d.id.clone(), sets.clone());
        let sent = cx.background_executor().spawn(async move { crate::answers::dismiss_shown(&target, sets) });
        // It asks something else by now, and the tower left it open: it shows again.
        cx.spawn(async move |this, cx| {
            if matches!(sent.await, Ok(false)) {
                let _ = this.update(cx, |this, cx| this.act(cx, |a| a.dismissed.retain(|x| *x != card && !asked.contains(x))));
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn answer_summary(&self, set: &QuestionSet, t: usize, cx: &App) -> Option<String> {
        let recs = recs_of(set, t);
        let choice = self.asks.chosen(set, t);
        let (text, files) = message_parts(&self.other_of(&set.id, t, cx));
        summary(&set.tabs[t], recs, &choice, &text, files.len())
    }

}


// ---------------------------------------------------------------------------
// A set as the queue's card.

impl Panel {
    /// The question of `set` its card shows, as `step_of` has it.
    pub(super) fn step_at(&self, set: &QuestionSet) -> usize {
        let n = set.tabs.len();
        let own = || self.asks.cards.get(&set.id).map_or(0, |c| c.step);
        self.step_kept(&set.id).unwrap_or_else(own).min(if n > 1 { n } else { 0 })
    }

    /// The number keys of a set's card as it shows now.
    pub(super) fn ask_keys(&self, set: &QuestionSet) -> Vec<Key> {
        let card = self.asks.cards.get(&set.id);
        let step = self.step_at(set);
        let busy = card.is_some_and(|c| c.sending) || matches!(set.status.as_str(), "answering" | "queued");
        keys(set, step, busy, card.is_some_and(|c| c.again))
    }

    /// Does what a key of the card stands for.
    pub(super) fn ask_key(&mut self, set: &QuestionSet, key: Key, cx: &mut Context<Self>) {
        let step = self.step_at(set);
        match key {
            Key::Rec(i) => self.tap(set, step, Choice::Rec(i), cx),
            Key::Opt(i) => {
                let current = self.asks.cards.get(&set.id).and_then(|c| c.choices.get(step)).cloned().unwrap_or_default();
                let multi = set.tabs.get(step).is_some_and(|t| t.multi);
                self.tap(set, step, toggle(&current, multi, i), cx)
            }
            Key::Submit => self.submit(set, cx),
            Key::Change => self.go(&set.id, if there(set, 0) { next_open(set, 0) } else { 0 }, cx),
            Key::Show => self.show_in_herdr(&set.session, cx),
            Key::Again => {
                self.asks.cards.entry(set.id.clone()).or_default().again = true;
                cx.notify();
            }
        }
    }

    /// A tap on an answer: it is chosen, and unless it only ticks one of
    /// several it is the answer, sent (one question) or kept for the review.
    fn tap(&mut self, set: &QuestionSet, t: usize, choice: Choice, cx: &mut Context<Self>) {
        let ticks = set.tabs.get(t).is_some_and(|tab| tab.multi) && matches!(choice, Choice::Opts(_));
        if let Choice::Rec(i) = choice
            && let Some(label) = recs_of(set, t).and_then(|r| r.options.get(i)).map(|r| r.label.clone())
        {
            self.asks.cards.entry(set.id.clone()).or_default().taken.insert(t, label);
        }
        self.choose(&set.id, t, choice, cx);
        if !ticks {
            self.commit(set, t, cx);
        }
    }

    /// The question is answered: send it, or on to the next one.
    pub(super) fn commit(&mut self, set: &QuestionSet, t: usize, cx: &mut Context<Self>) {
        if !look::before() && set.tabs.len() > 1 {
            // On to the next one nothing was chosen for. After the last they
            // go together (Undo brings them back, to look at all of them):
            // unless some were answered in the terminal, which are shown first.
            let chosen = |c: Option<&Card>, i: usize| c.and_then(|c| c.choices.get(i)).is_some_and(|c| *c != Choice::None);
            let card = self.asks.cards.get(&set.id);
            let n = set.tabs.len();
            let next = (t + 1..n).chain(0..t).find(|i| !there(set, *i) && !chosen(card, *i));
            let any_there = (0..n).any(|i| there(set, i));
            if let Some(next) = next {
                return self.go(&set.id, next, cx);
            }
            self.go(&set.id, n, cx);
            if !any_there && t < n {
                self.submit(set, cx);
            }
            return;
        }
        if set.tabs.len() == 1 { self.submit(set, cx) } else { self.go(&set.id, next_open(set, t), cx) }
    }

    /// A question set as the queue's open card: who waits and why, then one
    /// question at a time, the review, or what stopped it.
    pub(super) fn ask_card(&mut self, d: &Decision, set: &QuestionSet, tag: &str, now_ms: u64, cx: &mut Context<Self>) -> AnyElement {
        let n = set.tabs.len();
        let id = set.id.clone();
        // What was typed for its questions before (a restart, a window closed since).
        self.hydrate_card(&id);
        // (Of its question, its keys and what a press answers there is one step: the card's.)
        let step = self.step_of(set);
        let ((sending, error, note), again) = (self.card_notes(&id), self.again(&id));
        let busy = sending || matches!(set.status.as_str(), "answering" | "queued");
        let stopped = set.status == "failed" && !again;
        let keys = keys(set, step, busy, again);
        let key_of = |k: Key| keys.iter().position(|x| *x == k);
        let (tag, rest) = if stopped {
            (tag.to_string(), "stopped".to_string())
        } else if only_in_session(set).is_some() {
            (tag.to_string(), format!("{} · {}", d.stake(), d.waited(now_ms)))
        } else if n > 1 && step >= n && all_there(set) {
            ("Review".to_string(), format!("{n} answered in the terminal"))
        } else if n > 1 && step >= n {
            ("Review".to_string(), format!("{n} answers"))
        } else if n > 1 {
            (format!("{} of {n}", step + 1), format!("{} · {}", d.stake(), d.waited(now_ms)))
        } else {
            (tag.to_string(), format!("{} · {}", d.stake(), d.waited(now_ms)))
        };
        let d2 = d.clone();
        let mut body: Vec<AnyElement> = vec![
            h_flex()
                .gap_2()
                .items_start()
                .child(self.meta(&tag, d, rest, cx))
                .child(self.hold_mark(d, cx))
                .child(self.stands(dismiss_mark(format!("dismiss-{id}")), format!("dismiss-{id}"), None, "Dismiss", cx, move |this, cx| this.dismiss_card(&d2, cx)))
                .into_any_element(),
        ];
        if stopped {
            // The answer stopped part-way: nothing more is typed until the user says.
            let why = error.clone().or_else(|| set.error.clone()).unwrap_or_else(|| "It stopped.".into());
            let (s1, s2) = (set.clone(), set.clone());
            body.push(card_title("It stopped"));
            body.push(cstat(format!("{} Nothing more was typed. Try again, or finish in the session.", sentence(&why)), true));
            body.push(
                acts_row()
                    .child(self.stands(mbtn(format!("show-{id}"), "Open the session", true, key_of(Key::Show)), format!("show-{id}"), key_of(Key::Show), "Open the session", cx, move |this, cx| this.ask_key(&s1, Key::Show, cx)))
                    .child(self.stands(mbtn(format!("again-{id}"), "Try again", false, key_of(Key::Again)), format!("again-{id}"), key_of(Key::Again), "Try again", cx, move |this, cx| this.ask_key(&s2, Key::Again, cx)))
                    .into_any_element(),
            );
            return card_box(true).children(body).into_any_element();
        }
        if only_in_session(set).is_some() {
            let s = set.clone();
            let words = only_there_words(set, card_title(&set.title));
            body.push(self.room("words", 10.0, words, cx));
            body.push(
                acts_row()
                    .child(self.stands(mbtn(format!("show-{id}"), "Open the session", true, key_of(Key::Show)), format!("show-{id}"), key_of(Key::Show), "Open the session", cx, move |this, cx| this.ask_key(&s, Key::Show, cx)))
                    .into_any_element(),
            );
            return card_box(true).children(body).into_any_element();
        }
        if step < n {
            body.extend(self.ask_step(d, set, step, busy, &keys, cx));
        } else {
            body.extend(self.ask_review(set, busy, &keys, cx));
        }
        if sending {
            body.push(working("Sending…"));
        } else if let Some(e) = error {
            body.push(cstat(sentence(&e), true));
        } else if let Some(n) = note {
            body.push(cstat(n, false));
        }
        card_box(true).children(body).into_any_element()
    }

    /// One question: the tower's answers as rows (the first its pick, with
    /// why), the dialog's own options as chips, and "Other".
    fn ask_step(&mut self, d: &Decision, set: &QuestionSet, t: usize, busy: bool, keys: &[Key], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let tab = &set.tabs[t];
        let (id, n) = (set.id.clone(), set.tabs.len());
        let recs = set.recommendations.as_ref().and_then(|r| r.iter().find(|r| r.tab == t)).cloned();
        let chosen = self.asks.chosen(set, t);
        let now = effective(&chosen, recs.as_ref());
        let key_of = |k: Key| keys.iter().position(|x| *x == k);
        let mut out: Vec<AnyElement> = vec![];
        if there(set, t) {
            out.push(card_title(if tab.question.is_empty() { &tab.title } else { &tab.question }));
            out.push(cstat(answered_there_line(tab), false));
            out.extend(self.ask_nav(set, t, false, busy, cx));
            return out;
        }
        if unread(set, t) && n > 1 {
            out.push(card_title(&tab.title));
            out.push(cstat("The tower hasn't read this question yet. It shows here in a moment; or answer it in the session.", false));
            out.extend(self.ask_nav(set, t, false, busy, cx));
            return out;
        }
        let question = if tab.question.is_empty() { set.title.clone() } else { tab.question.clone() };
        // A question too long for a headline has a short line made of it (`crate::gist`).
        let shorter = n == 1 && !d.summary.trim().is_empty() && d.title_full.trim() == question.trim();
        // A permission is a short card: its answers as buttons, as the dialog has them, and what
        // it would allow as its headline (the dialog only asks "Do you want to proceed?").
        let short = n == 1 && matches!(set.kind.as_str(), "claude-permission" | "codex-menu");
        out.push(card_title(if shorter || short && !d.headline().trim().is_empty() { d.headline() } else { &question }));
        if t == 0 {
            // What it is about: in a sentence or two (a question), or the command or plan itself.
            let text = if set.detail.trim().is_empty() { &d.detail } else { &set.detail };
            out.extend(self.about(d, text, if short { 4 } else { 8 }, cx));
            // Who asks (every session that asks the same), and about what.
            let who = asking(d, set);
            let line = if set.context.is_empty() { who } else { format!("{who} · {}", set.context) };
            out.push(div().text_size(px(12.0)).text_color(g.faint).truncate().child(line).into_any_element());
            // Why it came to the user, when that takes more than the card's word for it.
            out.extend(d.reason().map(|why| cstat(sentence(&why), false)));
            out.extend(set.scores.as_ref().or(d.scores.as_ref()).map(super::home::scores_stat));
        }
        let mut out: Vec<AnyElement> = vec![self.room("words", 10.0, out, cx)];
        // The dialog's own options a short card's buttons don't already stand
        // for: folded away until asked for (or one of them is chosen).
        let stood_for: Vec<usize> = match &recs {
            Some(r) if short => r.options.iter().take(3).filter_map(|rec| rec.choice.as_u64().map(|c| c as usize)).collect(),
            _ => vec![],
        };
        let own: Vec<usize> = (0..tab.options.len()).filter(|i| !stood_for.contains(i)).collect();
        let more_folded = short
            && recs.as_ref().is_some_and(|r| !r.options.is_empty())
            && !own.is_empty()
            && !matches!(&now, Choice::Opts(v) if !v.is_empty())
            && !self.asks.cards.get(&id).is_some_and(|c| c.options_open);
        // The tower's three.
        match &recs {
            // No answers are asked for: say what it waits on, and reply when it's done.
            None if crate::questions::is_wait(&set.reason) => {
                out.push(cstat("It waits for you to do this. Reply when it's done (\"merged, go on\").", false))
            }
            None => {
                out.push(v_flex().gap(px(6.0)).children((0..3).map(|_| div().h(px(40.0)).rounded(px(12.0)).bg(rgba(SOFT)))).into_any_element());
                out.push(cstat("The tower is working out its three answers.", false));
            }
            Some(r) if short => {
                let mut row = acts_row();
                for (i, rec) in r.options.iter().enumerate().take(3) {
                    let s = set.clone();
                    let mut b = mbtn(format!("pick-{id}-{t}-{i}"), &rec.label, now == Choice::Rec(i), key_of(Key::Rec(i)))
                        .when(!busy, |el| self.stands(el, format!("pick-{id}-{t}-{i}"), key_of(Key::Rec(i)), &rec.label, cx, move |this, cx| this.tap(&s, t, Choice::Rec(i), cx)));
                    if !rec.why.is_empty() {
                        let why = rec.why.clone();
                        b = b.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(why.clone()).build(window, cx));
                    }
                    row = row.child(b);
                }
                // The dialog's other options wait behind one word.
                if more_folded {
                    let id2 = id.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("more-{id}-{t}")))
                            .reach()
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded_full()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(g.muted)
                            .hover(|s| s.bg(rgba(SOFT)))
                            .child("More ›")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.asks.cards.entry(id2.clone()).or_default().options_open = true;
                                cx.notify();
                            })),
                    );
                }
                out.push(row.into_any_element());
            }
            Some(r) => {
                let mut rows = v_flex().gap(px(6.0));
                for (i, rec) in r.options.iter().enumerate().take(3) {
                    let on = now == Choice::Rec(i);
                    let s = set.clone();
                    rows = rows.child(
                        v_flex()
                            .id(SharedString::from(format!("pick-{id}-{t}-{i}")))
                            .debug_selector(|| format!("pick-{id}-{t}-{i}"))
                            .reach()
                            .px(px(12.0))
                            .py(px(8.0))
                            .gap(px(1.0))
                            .rounded(px(12.0))
                            .border_1()
                            .cursor_pointer()
                            .when(on, |el| el.bg(fill(AMBER)).border_color(fill(AMBER)).text_color(rgb(NAVY)))
                            .when(!on, |el| el.border_color(rgba(LINE)).hover(|s| s.bg(rgba(SOFT))))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .children(key_of(Key::Rec(i)).map(kbd))
                                    .child(div().flex_1().min_w_0().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child(rec.label.clone()))
                                    .when(i == 0, |el| el.child(div().flex_none().text_size(px(11.0)).font_weight(FontWeight::BOLD).child("tower’s pick"))),
                            )
                            .when(!rec.why.is_empty(), |el| el.child(div().text_size(px(12.0)).opacity(0.82).child(rec.why.clone())))
                            .when(!busy, |el| self.stands(el, format!("pick-{id}-{t}-{i}"), key_of(Key::Rec(i)), &rec.label, cx, move |this, cx| this.tap(&s, t, Choice::Rec(i), cx))),
                    );
                }
                out.push(rows.into_any_element());
            }
        }
        // The dialog's own options, as chips.
        if !own.is_empty() && !more_folded {
            let mut row = h_flex()
                .flex_wrap()
                .gap(px(6.0))
                .items_center()
                .text_size(px(12.0))
                .text_color(g.muted)
                .child(if tab.multi { "Tick any of the session’s options" } else { "The session’s own options" });
            for i in own.iter().copied() {
                let (label, about) = crate::questions::own_button(set, tab, i);
                let on = matches!(&now, Choice::Opts(v) if v.contains(&i));
                let (s, multi) = (set.clone(), tab.multi);
                let mut chip = h_flex()
                    .id(SharedString::from(format!("own-{id}-{t}-{i}")))
                    .debug_selector(|| format!("own-{id}-{t}-{i}"))
                    .reach()
                    .max_w_full()
                    .gap(px(5.0))
                    .items_center()
                    .px(px(9.0))
                    .py(px(2.0))
                    .rounded(px(11.0))
                    .border_1()
                    .cursor_pointer()
                    .when(on, |el| el.bg(fill(PALE)).border_color(fill(PALE)).text_color(rgb(NAVY)))
                    .when(!on, |el| el.border_color(rgba(LINE)).hover(|s| s.bg(rgba(SOFT))))
                    .children(key_of(Key::Opt(i)).map(kbd))
                    .child(div().min_w_0().child(label.clone()))
                    .when(!busy, |el| {
                        // Ticks go on one after the other, however quick.
                        self.stands_for(if multi { Takes::Each } else { Takes::Once }, el, format!("own-{id}-{t}-{i}"), key_of(Key::Opt(i)), &label, cx, move |this, cx| {
                            let current = this.asks.cards.get(&s.id).and_then(|c| c.choices.get(t)).cloned().unwrap_or_default();
                            this.tap(&s, t, toggle(&current, multi, i), cx);
                        })
                    });
                if !about.is_empty() {
                    chip = chip.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(about.clone()).build(window, cx));
                }
                row = row.child(chip);
            }
            out.push(row.into_any_element());
        }
        // Your own answer.
        let mut typing = false;
        if tab.allows_other || tab.options.is_empty() {
            let open = self.asks.other.as_ref().filter(|(oid, ot, _)| *oid == id && *ot == t).map(|(_, _, f)| f.clone());
            match open {
                None => {
                    let kept = self.other_of(&id, t, cx);
                    let kept = kept.text().trim().to_string();
                    typing = !kept.is_empty() && now == Choice::Other;
                    let id2 = id.clone();
                    out.push(
                        div()
                            .id(SharedString::from(format!("other-{id}-{t}")))
                            .reach()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(12.0))
                            .bg(g.pill).map(look::edged)
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .map(look::lines(2))
                            .text_color(if kept.is_empty() { g.pill_muted } else { g.pill_text })
                            .child(if kept.is_empty() { "Other… type it, hold Control and say it, or add files".to_string() } else { format!("Other: “{kept}”") })
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| this.open_other(&id2, t, "Your answer: type it, or talk (Control), or add files", window, cx)))
                            })
                            .into_any_element(),
                    );
                }
                Some(field) => {
                    typing = true;
                    out.push(
                        h_flex()
                            .gap_1()
                            .items_end()
                            .pl_2()
                            .pr_1()
                            .py_1()
                            .rounded(px(12.0))
                            .bg(g.pill).map(look::edged)
                            .text_color(g.pill_text)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(14.0)).text_color(g.pill_text),
                                ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("other-add-{id}")))
                                    .reach()
                                    .size(px(26.0))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .text_color(g.pill_muted)
                                    .hover(|s| s.bg(g.pill_hover))
                                    .child(Icon::new(IconName::Plus).small())
                                    .on_click(cx.listener(|this, _, window, cx| this.pick_other_files(window, cx))),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        // A typed answer and ticks are sent with a button; a tap needs none.
        out.extend(self.ask_nav(set, t, tab.multi || typing, busy, cx));
        out
    }

    /// Back, and Next (several questions) or Answer (ticks, a typed answer).
    fn ask_nav(&mut self, set: &QuestionSet, t: usize, send: bool, busy: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, n) = (set.id.clone(), set.tabs.len());
        let back = n > 1 && t > 0;
        let next = n > 1 || send;
        if !back && !next {
            return None;
        }
        let mut row = acts_row();
        if back {
            let id2 = id.clone();
            row = row.child(mbtn(format!("back-{id}"), "Back", false, None).on_click(cx.listener(move |this, _, _, cx| this.turn_to(&id2, t - 1, cx))));
        }
        if next {
            let label = if n == 1 { "Answer" } else if next_open(set, t) == n { "Review" } else { "Next" };
            let s = set.clone();
            let typed = self.asks.other.as_ref().is_some_and(|(oid, ot, _)| *oid == id && *ot == t);
            let takes = if typed { Takes::Typed } else { Takes::Once };
            row = row.child(
                mbtn(format!("next-{id}"), label, n == 1, None)
                    .when(busy, |el| el.opacity(0.5))
                    .when(!busy, |el| self.stands_for(takes, el, format!("next-{id}"), None, label, cx, move |this, cx| if typed { this.commit_words(&s, t, cx) } else { this.commit(&s, t, cx) })),
            );
        }
        Some(row.into_any_element())
    }

    /// The last step: every answer, each one tap from changing it, then Submit.
    fn ask_review(&mut self, set: &QuestionSet, busy: bool, keys: &[Key], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let key_of = |k: Key| keys.iter().position(|x| *x == k);
        let mut out: Vec<AnyElement> = vec![card_title("Review your answers")];
        let mut rows = v_flex().gap(px(6.0));
        for t in 0..set.tabs.len() {
            let answer = if there(set, t) { Some(answered_there_line(&set.tabs[t])) } else { self.answer_summary(set, t, cx) };
            let id2 = set.id.clone();
            let tab = &set.tabs[t];
            rows = rows.child(
                v_flex()
                    .id(SharedString::from(format!("answer-{}-{t}", set.id)))
                    .reach()
                    .px(px(10.0))
                    .py(px(7.0))
                    .gap(px(1.0))
                    .rounded(px(10.0))
                    .bg(rgba(SOFT))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(LINE)))
                    .text_size(px(13.0))
                    .child(div().font_weight(FontWeight::SEMIBOLD).map(look::lines(2)).child(if tab.question.is_empty() { tab.title.clone() } else { tab.question.clone() }))
                    .child(match answer {
                        Some(a) => div().text_color(rgb(AMBER)).child(a),
                        None => div().text_color(rgb(ROSE)).child("Not answered yet"),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.turn_to(&id2, t, cx))),
            );
        }
        out.push(rows.into_any_element());
        let (s1, s2) = (set.clone(), set.clone());
        // Everything answered in the terminal: only Submit is left to do.
        let change = !all_there(set);
        out.push(
            acts_row()
                .child(
                    mbtn(format!("submit-{}", set.id), "Submit", true, key_of(Key::Submit))
                        .when(busy, |el| el.opacity(0.5))
                        .when(!busy, |el| self.stands(el, format!("submit-{}", set.id), key_of(Key::Submit), "Submit", cx, move |this, cx| this.ask_key(&s1, Key::Submit, cx))),
                )
                .when(change, |row| {
                    row.child(self.stands(mbtn(format!("change-{}", set.id), "Change", false, key_of(Key::Change)), format!("change-{}", set.id), key_of(Key::Change), "Change", cx, move |this, cx| this.ask_key(&s2, Key::Change, cx)))
                })
                .into_any_element(),
        );
        out
    }
}

/// What a card says of a question answered in the session's terminal: with
/// its answer when the screen showed it.
pub(super) fn answered_there_line(tab: &Tab) -> String {
    if tab.answer.trim().is_empty() { "Answered in the terminal".to_string() } else { format!("Answered in the terminal: {}", tab.answer.trim()) }
}

/// Who asks a set's question: its session, and with it every other session
/// of its decision (`eyzflow, mediaroom and project ask the same`).
pub(super) fn asking(d: &Decision, set: &QuestionSet) -> String {
    let own = if set.name.is_empty() { set.session.clone() } else { set.name.clone() };
    let others: Vec<&str> = d.sessions.iter().filter(|s| s.address != set.session).map(|s| s.label()).collect();
    match others.as_slice() {
        [] => own,
        [one] => format!("{own} and {one} ask the same"),
        [rest @ .., last] => format!("{own}, {} and {last} ask the same", rest.join(", ")),
    }
}

/// `the dialog changed` as a sentence: `The dialog changed.`
pub(super) fn sentence(text: &str) -> String {
    let t = text.trim();
    let mut c = t.chars();
    let mut s = match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => return String::new(),
    };
    if !s.ends_with(['.', '!', '?']) {
        s.push('.');
    }
    s
}

fn working(text: &str) -> AnyElement {
    h_flex()
        .gap_2()
        .items_center()
        .text_xs()
        .text_color(glass().muted)
        .child(Spinner::new().xsmall().color(glass().busy))
        .child(text.to_string())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::questions::{Opt, Rec};

    #[test]
    fn a_card_carries_over_to_its_dialog_read_again() {
        let known = Tab { title: "Commit".into(), ..tab(false) };
        let unread_tab = Tab { title: "Unmute test".into(), allows_other: true, ..Default::default() };
        let read = Tab { title: "Unmute test".into(), question: "Run it on the real tower?".into(), ..tab(false) };
        let half = QuestionSet { id: "qhalf".into(), kind: "claude-ask".into(), tabs: vec![known.clone(), unread_tab], ..Default::default() };
        assert!(!unread(&half, 0) && unread(&half, 1));
        let whole = QuestionSet { id: "qwhole".into(), kind: "claude-ask".into(), tabs: vec![known, read], replaces: Some("qhalf".into()), ..Default::default() };
        let card = Card {
            step: 2,
            choices: vec![Choice::Opts(vec![1]), Choice::Rec(0)],
            error: Some("the questions changed since they were shown".into()),
            tabs: half.tabs.clone(),
            ..Default::default()
        };
        let c = carry_card(card, &whole);
        assert_eq!(c.choices, [Choice::Opts(vec![1]), Choice::None], "tab 0's answer stays; tab 1 starts over");
        // One that wasn't read before is no change: nothing moves by itself.
        assert_eq!((c.step, c.note.is_none(), c.error.is_none()), (2, true, true));
        assert!(!unread(&whole, 1));
        // One that was read and is another now: the card shows it, and says so.
        let mut other = whole.clone();
        other.tabs[1].question = "Run it on the live tower?".into();
        let c = carry_card(Card { step: 2, went: Some(2), choices: vec![Choice::Opts(vec![1]), Choice::Rec(0)], tabs: whole.tabs.clone(), ..Default::default() }, &other);
        assert_eq!((c.step, c.went, c.choices.last()), (1, None, Some(&Choice::None)), "it shows the question that is new");
        assert!(c.note.as_deref().is_some_and(|n| n.contains("Unmute test")), "{:?}", c.note);
        // Nothing changed: all kept, no note.
        let same = carry_card(Card { step: 2, choices: vec![Choice::Opts(vec![0]), Choice::Opts(vec![2])], tabs: whole.tabs.clone(), ..Default::default() }, &whole);
        assert_eq!((same.step, same.note.is_none(), same.choices.len()), (2, true, 2));
    }

    fn asked(tabs: usize, recs: Option<usize>, status: &str) -> QuestionSet {
        let one = Tab { title: "DB".into(), question: "Which database?".into(), options: vec![Opt::default(), Opt::default(), Opt::default(), Opt::default()], multi: false, allows_other: true, answered: false, answer: String::new(), ..Default::default() };
        QuestionSet {
            id: "q".into(),
            kind: "claude-ask".into(),
            tabs: vec![one; tabs],
            recommendations: recs.map(|n| (0..tabs).map(|tab| TabRecs { tab, options: vec![Rec::default(); n] }).collect()),
            status: status.into(),
            ..Default::default()
        }
    }

    /// The tower writes its answers anew after one was chosen: what was chosen goes by its words, never by its place.
    #[test]
    fn a_chosen_answer_is_the_one_it_said() {
        let recs = |labels: &[&str]| TabRecs { tab: 0, options: labels.iter().map(|l| Rec { label: l.to_string(), ..Default::default() }).collect() };
        let took = "Postgres".to_string();
        let now = |labels: &[&str]| still_said(&Choice::Rec(1), Some(&took), Some(&recs(labels)));
        assert_eq!(now(&["SQLite", "Postgres"]), Some(Choice::Rec(1)));
        assert_eq!(now(&["Postgres", "SQLite"]), Some(Choice::Rec(0)));
        assert_eq!(now(&["SQLite", "Drop the table"]), None);
        assert_eq!(now(&["SQLite"]), None);
        assert_eq!(still_said(&Choice::Rec(1), Some(&took), None), None);
        // The dialog's own options, and nothing chosen: as they are.
        for c in [Choice::Opts(vec![1]), Choice::None, Choice::Other] {
            assert_eq!(still_said(&c, Some(&took), Some(&recs(&["SQLite"]))), Some(c.clone()));
        }
    }

    #[test]
    fn the_number_keys_reach_what_the_card_shows() {
        // The tower's three, the first its pick.
        assert_eq!(keys(&asked(1, Some(3), "open"), 0, false, false), [Key::Rec(0), Key::Rec(1), Key::Rec(2)]);
        // More than three are never shown.
        assert_eq!(keys(&asked(1, Some(5), "open"), 0, false, false).len(), 3);
        // Still coming (or none came): the dialog's own options answer.
        assert_eq!(keys(&asked(1, None, "open"), 0, false, false), [Key::Opt(0), Key::Opt(1), Key::Opt(2), Key::Opt(3)]);
        assert_eq!(keys(&asked(1, Some(0), "open"), 0, false, false).len(), 4);
        // Several questions: each step its own, then the review.
        let several = asked(3, Some(2), "open");
        assert_eq!(keys(&several, 1, false, false), [Key::Rec(0), Key::Rec(1)]);
        assert_eq!(keys(&several, 3, false, false), [Key::Submit, Key::Change]);
        // A question the tower hasn't read yet has nothing to press.
        let mut half = asked(2, None, "open");
        half.tabs[1].question.clear();
        assert!(keys(&half, 1, false, false).is_empty());
        // While the answer goes in, no key does anything.
        assert!(keys(&asked(1, Some(3), "answering"), 0, true, false).is_empty());
        // It stopped: the session, or another go (which shows the answers again).
        assert_eq!(keys(&asked(1, Some(3), "failed"), 0, false, false), [Key::Show, Key::Again]);
        assert_eq!(keys(&asked(1, Some(3), "failed"), 0, false, true), [Key::Rec(0), Key::Rec(1), Key::Rec(2)]);
        // A turn that waits for the user to act offers no answers.
        let waits = QuestionSet { tabs: vec![Tab { question: "Merge it, then say so.".into(), allows_other: true, ..Default::default() }], ..Default::default() };
        assert!(keys(&waits, 0, false, false).is_empty());
    }

    fn tab(multi: bool) -> Tab {
        let opt = |l: &str| Opt { label: l.into(), description: String::new(), key: String::new() };
        Tab { title: "DB".into(), question: "Which database?".into(), options: vec![opt("Postgres"), opt("SQLite"), opt("MySQL")], multi, allows_other: true, answered: false, answer: String::new(), ..Default::default() }
    }

    fn recs() -> TabRecs {
        TabRecs {
            tab: 0,
            options: vec![
                Rec { label: "SQLite".into(), why: "one file".into(), choice: json!(1), ..Default::default() },
                Rec { label: "Postgres".into(), why: String::new(), choice: json!(0), ..Default::default() },
            ],
        }
    }

    #[test]
    fn a_card_names_every_session_that_asks_the_same() {
        use crate::orb::model::SessionRef;
        let set = QuestionSet { id: "q1".into(), session: "t1".into(), name: "eyzflow".into(), ..Default::default() };
        let mut d = Decision { sessions: vec![SessionRef::new("t1", "eyzflow")], ..Default::default() };
        assert_eq!(asking(&d, &set), "eyzflow");
        d.sessions.push(SessionRef::new("t2", "mediaroom"));
        assert_eq!(asking(&d, &set), "eyzflow and mediaroom ask the same");
        d.sessions.push(SessionRef::new("t3", ""));
        assert_eq!(asking(&d, &set), "eyzflow, mediaroom and t3 ask the same");
        // A set with no name goes by its address.
        assert_eq!(asking(&Decision::default(), &QuestionSet { session: "t9".into(), ..Default::default() }), "t9");
    }

    #[test]
    fn a_failure_reads_as_a_sentence() {
        assert_eq!(sentence("stopped: the dialog changed"), "Stopped: the dialog changed.");
        assert_eq!(sentence("Already said."), "Already said.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn the_first_recommendation_is_the_default() {
        let r = recs();
        assert_eq!(answer_of(0, &tab(false), Some(&r), &Choice::None, "", &[]), Some(json!({ "tab": 0, "choice": 1 })));
        // While the brain thinks there is no default: nothing to send yet.
        assert_eq!(answer_of(0, &tab(false), None, &Choice::None, "", &[]), None);
        assert_eq!(summary(&tab(false), Some(&r), &Choice::None, "", 0).as_deref(), Some("SQLite"));
    }

    #[test]
    fn options_and_your_own_words_become_answers() {
        let t = tab(false);
        assert_eq!(answer_of(2, &t, None, &Choice::Opts(vec![2]), "", &[]), Some(json!({ "tab": 2, "choice": 2 })));
        let files = vec!["/a/sketch.png".to_string()];
        assert_eq!(
            answer_of(0, &t, None, &Choice::Other, " [Image #1] like this\n", &files),
            Some(json!({ "tab": 0, "choice": { "other": "[Image #1] like this" }, "attachments": ["/a/sketch.png"] }))
        );
        // A typed answer with nothing typed is no answer.
        assert_eq!(answer_of(0, &t, Some(&recs()), &Choice::Other, "  ", &[]), None);
        assert_eq!(summary(&t, None, &Choice::Other, "Railway, then\nmore", 1).as_deref(), Some("“Railway, then” + 1 file"));

        let m = tab(true);
        let ticked = toggle(&toggle(&Choice::None, true, 2), true, 0);
        assert_eq!(ticked, Choice::Opts(vec![0, 2]));
        assert_eq!(toggle(&ticked, true, 2), Choice::Opts(vec![0]));
        assert_eq!(answer_of(1, &m, None, &ticked, "", &[]), Some(json!({ "tab": 1, "choice": { "options": [0, 2] } })));
        assert_eq!(answer_of(1, &m, None, &ticked, "CSV", &[]), Some(json!({ "tab": 1, "choice": { "options": [0, 2], "other": "CSV" } })));
        assert_eq!(summary(&m, None, &ticked, "CSV", 0).as_deref(), Some("Postgres, MySQL, “CSV”"));
        // On a single-choice question a click replaces the choice.
        assert_eq!(toggle(&Choice::Opts(vec![0]), false, 1), Choice::Opts(vec![1]));
    }

    #[test]
    fn only_what_the_tower_leaves_to_you_gets_a_card() {
        let set = |id: &str, decision: Option<&str>, at: u64| {
            json!({ "id": id, "session": "t1", "kind": "claude-ask", "tabs": [{ "question": "Q?" }], "decision": decision, "at_ms": at })
        };
        let state = json!({ "questions": [set("b", Some("escalate"), 2), set("a", Some("escalate"), 1), set("c", Some("auto"), 3), set("d", None, 4)] });
        let ids: Vec<String> = escalated(&state, &HashSet::new()).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["a", "b"]);
        let gone: HashSet<String> = ["a".to_string()].into();
        assert_eq!(escalated(&state, &gone).len(), 1);
        assert!(escalated(&json!({}), &HashSet::new()).is_empty());
    }

    /// The dialog answered tab by tab in the terminal: the card goes where
    /// the dialog is, asks no more what was answered there, and with all of
    /// it answered offers Submit only. Moved on the Mac, it stays put while
    /// the dialog does.
    #[test]
    fn the_card_follows_its_dialog_answered_in_the_terminal() {
        let mut set = asked(4, Some(3), "open");
        let mut card = Card::default();
        follow_dialog(&mut card, &set);
        assert_eq!(card.step, 0);
        // On the Mac the user looks at the second question; the dialog hasn't moved.
        card.step = 1;
        follow_dialog(&mut card, &set);
        assert_eq!(card.step, 1, "stays where the user put it");
        // In the terminal: three answered, the dialog on the fourth.
        for t in 0..3 {
            set.tabs[t].answered = true;
        }
        set.tabs[1].answer = "Search".into();
        set.current_tab = 3;
        follow_dialog(&mut card, &set);
        assert_eq!(card.step, 3, "the card is where the dialog is: 4 of 4");
        assert!(there(&set, 0) && there(&set, 2) && !there(&set, 3));
        assert_eq!(keys(&set, 3, false, false), [Key::Rec(0), Key::Rec(1), Key::Rec(2)], "the open question's answers");
        assert!(keys(&set, 1, false, false).is_empty(), "nothing to pick on a question answered there");
        assert_eq!((next_open(&set, 0), next_open(&set, 3)), (3, 4), "Next skips what was answered there");
        assert_eq!(answered_there_line(&set.tabs[1]), "Answered in the terminal: Search");
        assert_eq!(answered_there_line(&set.tabs[0]), "Answered in the terminal");
        assert_eq!(keys(&set, 4, false, false), [Key::Submit, Key::Change]);
        // The fourth answered there too, the dialog on its review: Submit only.
        set.tabs[3].answered = true;
        set.current_tab = 4;
        follow_dialog(&mut card, &set);
        assert_eq!(card.step, 4);
        assert!(all_there(&set));
        assert_eq!(keys(&set, 4, false, false), [Key::Submit], "only Submit is left");
        // A single question has no tabs to follow.
        let one = asked(1, Some(3), "open");
        let mut c = Card { step: 0, ..Default::default() };
        follow_dialog(&mut c, &one);
        assert!(!there(&one, 0) && c.step == 0);
    }
}
