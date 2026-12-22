//! The card: every decision is drawn the same way, whatever it is (a
//! question, a permission, PRs to merge, a task that failed). Top to bottom:
//!
//! 1. a small line: its space, how long it has waited, and what it would
//!    destroy, spend or deploy, if anything;
//! 2. the headline, then what it is about in a sentence or two, never cut;
//! 3. the answers. The tower's pick comes first, is the only filled one, and
//!    has its reason under it. A tap answers;
//! 4. "Something else…" for your own words, and "Details": who asks, why it
//!    is yours, the risk, and the whole message, command or description.
//!
//! The headline, the summary and every answer fit the floating panel
//! (380×640) without scrolling. An answer leaves after a moment in which it
//! can be taken back (`Deck::leave`), and the card showing stays until it is
//! answered or left, whatever comes in meanwhile (`Deck::showing`).
//!
//! The cards as they were (`home::plain_card`, `questions::ask_card`,
//! `prchip::merge_card`) are still drawn under Settings › Look › As before.

use gpui::{AnyElement, App, Context, FontWeight, SharedString, div, prelude::*, px};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use serde_json::json;

use super::home::{CARD, LINE, SOFT, cstat, cstat_busy, dismiss_mark, kbd, markdown, mbtn, verbatim};
use super::prchip::{Line, MergeAct, Step};
use super::questions::{Choice, Key, answered_there_line, sentence, there, unread};
use super::{AMBER, DONE, NAVY, PALE, Panel, ROSE, glass};
use crate::history;
use crate::orb::look::{fill, rgb, rgba};
use crate::orb::model::{self, Decision, Kind, Stage};
use crate::questions::QuestionSet;

/// What a press on an answer does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Press {
    /// One of the decision's own options, by its place in `Decision::options`.
    Option(usize),
    /// A question set's.
    Ask(Key),
    /// A merge card's.
    Merge(MergeAct),
    /// PRs with conflicts: their session resolves them.
    Resolve(String),
    /// Its session in Herdr.
    Show(String),
}

/// One answer as the card offers it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Answer {
    pub label: String,
    /// Why, or what it means: under its label.
    pub why: String,
    /// The tower's pick.
    pub pick: bool,
    /// One of several to tick (and whether it is).
    pub tick: Option<bool>,
    pub press: Press,
}

impl Answer {
    fn new(label: impl Into<String>, press: Press) -> Answer {
        Answer { label: label.into(), why: String::new(), pick: false, tick: None, press }
    }

    fn pick(mut self, pick: bool) -> Answer {
        self.pick = pick;
        self
    }

    fn why(mut self, why: &str) -> Answer {
        self.why = why.trim().to_string();
        self
    }
}

/// How a fact stands: good (a green tick), to mind (amber), bad (red), or only said.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Tone {
    Good,
    Mind,
    Bad,
    Plain,
}

/// A decision's options in the order the card shows them, the tower's pick
/// first: the number keys follow it.
pub(super) fn shown_order(d: &Decision) -> Vec<usize> {
    let mut order: Vec<usize> = (0..d.options.len()).collect();
    order.sort_by_key(|i| !d.options[*i].pick);
    order
}

/// What answering it may do that can't be taken back, in a word or two for
/// the small line. From why it is the user's (`Decision::why`).
pub(super) fn stake_word(d: &Decision) -> Option<&'static str> {
    let why = d.why.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| why.contains(w));
    match () {
        _ if d.kind == Kind::Merge => None,
        _ if has(&["delete", "overwrite", "destroy", "removes"]) => Some("deletes"),
        _ if has(&["deploy", "release"]) => Some("deploys"),
        _ if has(&["money", "billing", "costs"]) => Some("costs money"),
        _ if has(&["secret", "credential"]) => Some("touches secrets"),
        _ if has(&["production"]) => Some("changes production"),
        _ => None,
    }
}

/// Why it came to the user, as a sentence they can read: the reason without
/// the scores' numbers ("medium risk, confidence 0.60 is under 0.75").
pub(super) fn why_yours(d: &Decision) -> Option<String> {
    let scored = d.scores.as_ref().filter(|s| s.decided == "escalate").map(|s| s.decided_why.trim()).filter(|w| !w.is_empty());
    let why = Some(d.why.trim()).filter(|w| w.chars().count() > 12).or(scored)?;
    Some(match why.split_once("confidence") {
        Some((risk, _)) if why.contains("under") => {
            let risk = risk.trim().trim_end_matches(',').trim();
            if risk.is_empty() { "The tower wasn't sure enough to answer it for you.".into() } else { format!("{} and the tower wasn't sure enough to answer it for you.", capital(risk)) }
        }
        _ => sentence(why),
    })
}

/// The risk in a sentence: `Medium: it reaches a remote service.`
pub(super) fn risk_line(s: &crate::scoring::Scores) -> String {
    match s.risk_why.trim() {
        "" => sentence(s.risk.word()),
        why => sentence(&format!("{}: {why}", capital(s.risk.word()))),
    }
}

fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Whether a word is a plan's or a finding's own number (`q14`, `f20`, `s5`, `p2`, `c1`).
fn coded(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    let mut c = word.chars();
    c.next().is_some_and(|f| "qfspct".contains(f)) && (2..=5).contains(&word.len()) && c.all(|x| x.is_ascii_digit())
}

/// A headline without the numbers only the tower uses: `q14: Which
/// database?` and `Ship the ranker (s5 p2)` as they read without them. One
/// in the middle of a sentence stays: taking it out would change what it says.
pub(super) fn plain(text: &str) -> String {
    let mut text = text.trim().to_string();
    // In brackets on their own.
    while let Some((a, b)) = text.match_indices('(').find_map(|(a, _)| {
        let b = a + text[a..].find(')')?;
        let inside = &text[a + 1..b];
        (!inside.trim().is_empty() && inside.split([' ', ',', '·']).filter(|w| !w.trim().is_empty()).all(coded)).then_some((a, b))
    }) {
        text = format!("{}{}", text[..a].trim_end(), &text[b + 1..]);
    }
    // Before a colon, a dash or a dot at its start.
    if let Some(at) = text.find([':', '·', '–', '—']) {
        let (head, rest) = text.split_at(at);
        let rest = rest.trim_start_matches([':', '·', '–', '—', ' ']);
        if !head.trim().is_empty() && !rest.is_empty() && head.split_whitespace().all(coded) {
            text = capital(rest);
        }
    }
    text
}

/// A PR's title as what it does: without the ticket and the commit's prefix
/// (`API-311 feat(cards): refresh a saved card` is `Refresh a saved card`).
pub(super) fn pr_title(title: &str) -> String {
    let mut t = title.trim();
    // `ABC-123`, with the brackets or colon people put around it.
    let word = t.split_whitespace().next().unwrap_or("");
    let bare = word.trim_matches(['[', ']', ':', '(', ')']);
    if let Some((team, n)) = bare.split_once('-')
        && (2..=10).contains(&team.len())
        && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !n.is_empty()
        && n.chars().all(|c| c.is_ascii_digit())
    {
        t = t[word.len()..].trim_start_matches([':', '-', '–', ' ']);
    }
    // `feat(cards)!:`
    if let Some((head, rest)) = t.split_once(':') {
        let kind = head.split(['(', '!']).next().unwrap_or("");
        const KINDS: [&str; 12] = ["feat", "fix", "chore", "docs", "refactor", "test", "tests", "perf", "ci", "build", "style", "revert"];
        if KINDS.contains(&kind) && !head.trim_end_matches('!').contains(' ') {
            t = rest;
        }
    }
    let t = t.trim();
    if t.is_empty() { title.trim().to_string() } else { capital(t) }
}

/// What a merge card's PRs are, together: its headline when there are several.
fn merge_headline(lines: &[Line]) -> String {
    let ready: Vec<&Line> = lines.iter().filter(|l| l.clean()).collect();
    let of: Vec<&Line> = if ready.is_empty() { lines.iter().collect() } else { ready.clone() };
    let mut bases: Vec<&str> = vec![];
    for l in &of {
        if !bases.contains(&l.pr.base.as_str()) {
            bases.push(&l.pr.base);
        }
    }
    let n = of.len();
    let things = if n == 1 { "change".to_string() } else { "changes".to_string() };
    match ready.is_empty() {
        true => format!("{n} {things} for {}, not ready to merge yet", bases.join(" and ")),
        false => format!("{n} {things} ready for {}", bases.join(", then ")),
    }
}

/// The card's own merge buttons. A clean merge into dev is one tap (it can
/// be taken back for a moment, and reverted later); into main or prod, with
/// something to mind, or with a failing check, it is asked once more, as before.
pub(super) fn merge_answers(lines: &[Line], acts: Vec<(String, bool, MergeAct)>) -> Vec<Answer> {
    let clean: Vec<&Line> = lines.iter().filter(|l| l.clean()).collect();
    // One press where it can be put right again: not into production, and
    // nothing red. What to mind is on the card, over the button that says so.
    let easy = !clean.is_empty() && clean.iter().all(|l| !crate::prs::is_prod(&l.pr.base) && pr_facts(l).1.iter().all(|(t, _)| *t != Tone::Bad));
    let mind = clean.iter().any(|l| !pr_facts(l).1.is_empty());
    let mut bases: Vec<&str> = clean.iter().map(|l| l.pr.base.as_str()).collect();
    bases.dedup();
    let into = bases.join(", then ");
    let mut out: Vec<Answer> = acts
        .into_iter()
        .map(|(label, primary, act)| match act {
            MergeAct::Start(_) if easy => {
                let keys: Vec<String> = clean.iter().map(|l| l.key.clone()).collect();
                let label = match (clean.len(), lines.len()) {
                    (1, 1) => format!("Merge into {into}"),
                    (1, _) => format!("Merge #{} into {into}", clean[0].pr.number),
                    (2, 2) => format!("Merge both into {into}"),
                    (n, all) if n == all => format!("Merge all {n} into {into}"),
                    (n, _) => format!("Merge the {n} that are ready"),
                };
                let label = if mind { format!("{label} anyway") } else { label };
                Answer::new(label, Press::Merge(MergeAct::GoAll(keys))).pick(true)
            }
            // Asked once more: it says where to.
            MergeAct::Start(_) => Answer::new(format!("{label}…"), Press::Merge(act)).pick(primary),
            // Asked: the card says what to mind, the button only what it does.
            MergeAct::GoAll(ref keys) => Answer::new(format!("Yes, merge {} into {into}", if keys.len() == 2 { "both".to_string() } else { format!("all {}", keys.len()) }), Press::Merge(act)).pick(primary),
            // Its checks fail: the card says which, one more press merges it all the same.
            MergeAct::Ask(ref k) if primary_after_failure(lines, k) => {
                let base = lines.iter().find(|l| l.key == *k).map_or("", |l| l.pr.base.as_str());
                Answer::new(format!("Merge into {base} anyway…"), Press::Merge(act))
            }
            MergeAct::Override(k) | MergeAct::Go(k, true) => {
                let base = lines.iter().find(|l| l.key == k).map_or("", |l| l.pr.base.as_str());
                Answer::new(format!("Yes, merge into {base}"), Press::Merge(MergeAct::Go(k, true))).pick(primary)
            }
            MergeAct::Go(ref k, false) => {
                let base = lines.iter().find(|l| l.key == *k).map_or(into.as_str(), |l| l.pr.base.as_str());
                Answer::new(format!("Yes, merge into {base}"), Press::Merge(act)).pick(primary)
            }
            act => Answer::new(label, Press::Merge(act)).pick(primary),
        })
        .collect();
    // Conflicts nobody works on: its session can.
    for l in lines {
        if let Some(label) = super::prchip::resolve_label(&l.pr) {
            let label = if lines.len() > 1 { format!("{label} in #{}", l.pr.number) } else { label.to_string() };
            out.push(Answer::new(label, Press::Resolve(l.pr.key())));
        }
    }
    out
}

/// Its planned checks, told without their numbers: "1 of 2 passed. Not yet: the preview takes a saved card."
fn tests_line(v: &crate::prscore::Validation) -> String {
    let of = v.checks.len();
    let list = |status: &dyn Fn(&str) -> bool| v.checks.iter().filter(|c| status(&c.status)).map(|c| c.what.trim_end_matches('.').to_string()).collect::<Vec<_>>();
    let (passed, failed) = (list(&|s| s == crate::prscore::PASSED), list(&|s| s == crate::prscore::FAILED));
    let open = list(&|s| s != crate::prscore::PASSED && s != crate::prscore::FAILED);
    let mut out = if passed.len() == of { format!("All {of} passed: {}.", passed.join("; ")) } else { format!("{} of {of} passed.", passed.len()) };
    if !failed.is_empty() {
        out.push_str(&format!(" Failed: {}.", failed.join("; ")));
    }
    if !open.is_empty() {
        out.push_str(&format!(" Not yet: {}.", open.join("; ")));
    }
    out
}

/// `key` can't go by itself because a check fails, and nothing was pressed yet.
fn primary_after_failure(lines: &[Line], key: &str) -> bool {
    lines.iter().any(|l| l.key == key && l.step == Step::Idle && l.gate.needs_override.is_some())
}

/// What is asked before a merge that isn't one press: what it does that
/// can't be undone, or that it goes on although something is red above.
fn again(lines: Vec<&Line>) -> String {
    let mut bases: Vec<&str> = lines.iter().map(|l| l.pr.base.as_str()).filter(|b| crate::prs::is_prod(b)).collect();
    bases.dedup();
    let red = lines.iter().any(|l| pr_facts(l).1.iter().any(|(t, _)| *t == Tone::Bad));
    match (bases.is_empty(), red) {
        (false, true) => format!("This ships to production ({}), with something red above. Merge it anyway?", bases.join(", ")),
        (false, false) => format!("This ships to production ({}). Go?", bases.join(", ")),
        (true, true) => "Merge it anyway?".into(),
        (true, false) => "Merge it?".into(),
    }
}

/// How a PR stands: what is good in a word each, then what to mind, a line each.
pub(super) fn pr_facts(l: &Line) -> (Vec<(Tone, String)>, Vec<(Tone, String)>) {
    let (mut good, mut mind) = (vec![], vec![]);
    let pr = &l.pr;
    match pr.checks.state.as_str() {
        _ if pr.draft => mind.push((Tone::Bad, "Still a draft".to_string())),
        _ if pr.mergeable == "conflicting" => mind.push((Tone::Bad, format!("It has conflicts with {}", pr.base))),
        "failing" => mind.push((
            Tone::Bad,
            match pr.checks.failing.as_slice() {
                [] => "A check fails".into(),
                [one] => format!("A check fails: {one}"),
                many => format!("{} checks fail: {}", many.len(), many.join(", ")),
            },
        )),
        "pending" => mind.push((Tone::Mind, "Checks are still running".into())),
        "none" => good.push((Tone::Plain, "no checks".into())),
        _ => good.push((Tone::Good, "checks".into())),
    }
    if let Some(r) = pr.review.as_ref() {
        match crate::reviews::chip_at(r, &pr.head_sha) {
            (_, true) => good.push((Tone::Good, "reviewed".into())),
            (line, false) => mind.push((Tone::Mind, line)),
        }
    }
    let breaking = l.breaking();
    if !breaking.is_empty() {
        mind.push((Tone::Bad, format!("It breaks something others use: {}", breaking.join("; "))));
    }
    if let Some(s) = pr.score.as_ref() {
        if !s.needs_review {
            good.push((Tone::Good, "low risk".into()));
        } else if l.score_shown().is_some() {
            mind.push((Tone::Mind, sentence(&crate::prscore::short(&s.line))));
        }
    }
    if let Some(v) = pr.validation.as_ref().filter(|v| !v.checks.is_empty()) {
        let of = v.checks.len();
        let failed: Vec<&str> = v.checks.iter().filter(|c| c.status == crate::prscore::FAILED).map(|c| c.what.as_str()).collect();
        let open: Vec<&str> = v.checks.iter().filter(|c| c.status != crate::prscore::FAILED && c.status != crate::prscore::PASSED).map(|c| c.what.as_str()).collect();
        if v.all_passed() {
            good.push((Tone::Good, "tested as planned".into()));
        } else if let Some(first) = failed.first() {
            mind.push((Tone::Bad, format!("A planned test failed: {first}")));
        } else if let Some(first) = open.first() {
            mind.push((Tone::Mind, if open.len() == 1 { format!("Not tested yet: {first}") } else { format!("{} of {of} planned tests aren't done: {first}, …", open.len()) }));
        }
    }
    mind.extend(crate::fixes::line(pr).map(|line| (Tone::Bad, line)));
    (good, mind)
}

/// A row of the queue behind the open card: what it is, in the words the card would use.
pub(super) fn row_title(d: &Decision, lines: &[Line]) -> String {
    match lines {
        _ if d.kind != Kind::Merge => plain(d.headline()),
        [] => d.title.clone(),
        [one] => format!("Merge: {}", pr_title(&one.pr.title)),
        many => merge_headline(many),
    }
}

// ---------------------------------------------------------------------------
// Drawing it.

/// The headline.
fn headline(text: &str) -> AnyElement {
    div().text_size(px(17.0)).line_height(px(22.0)).font_weight(FontWeight::SEMIBOLD).line_clamp(5).child(text.to_string()).into_any_element()
}

/// What it is about: whole, never cut.
fn about(text: &str) -> AnyElement {
    div().text_size(px(14.0)).line_height(px(20.0)).text_color(glass().muted).child(text.to_string()).into_any_element()
}

/// A line under "Details": what it is, and the words.
fn detail(label: &str, text: String) -> AnyElement {
    let g = glass();
    h_flex()
        .items_start()
        .gap(px(10.0))
        .text_size(px(13.0))
        .line_height(px(18.0))
        .child(div().flex_none().w(px(64.0)).text_color(g.faint).child(label.to_string()))
        .child(div().flex_1().min_w_0().text_color(g.muted).child(text))
        .into_any_element()
}

fn tone(t: Tone) -> gpui::Hsla {
    match t {
        Tone::Good => rgb(DONE).into(),
        Tone::Mind => rgb(AMBER).into(),
        Tone::Bad => rgb(ROSE).into(),
        Tone::Plain => glass().muted,
    }
}

/// How a PR stands, drawn: `#214 into dev  ✓ checks pass  ✓ reviewed`, then what to mind.
fn facts(l: &Line) -> Vec<AnyElement> {
    let g = glass();
    let (good, mind) = pr_facts(l);
    let mut row = h_flex()
        .flex_wrap()
        .gap_x(px(10.0))
        .gap_y(px(2.0))
        .text_size(px(12.5))
        .line_height(px(17.0))
        .text_color(g.muted)
        .child(format!("#{} into {}", l.pr.number, l.pr.base));
    for (t, word) in good {
        row = row.child(
            h_flex()
                .gap(px(4.0))
                .when(t == Tone::Good, |el| el.child(div().text_color(tone(t)).font_weight(FontWeight::BOLD).child("✓")))
                .child(word),
        );
    }
    let mut out = vec![row.into_any_element()];
    out.extend(mind.into_iter().map(|(t, line)| div().text_size(px(13.0)).line_height(px(18.0)).text_color(tone(t)).line_clamp(3).child(line).into_any_element()));
    out
}

impl Panel {
    /// The open card, drawn the one way.
    pub(super) fn card(&mut self, d: &Decision, here: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let set = if d.kind == Kind::Merge { None } else { self.set_of(d, cx) };
        // What the field, the choices and an error are kept under: the set's, or the decision's.
        let id = set.as_ref().map(|s| s.id.clone()).unwrap_or_else(|| d.id.clone());
        self.hydrate_card(&id);
        let key = format!("text:{}", d.id);
        let open = self.acts(cx).bodies.contains(&key);
        let lines = if d.kind == Kind::Merge { self.card_lines(d, cx) } else { vec![] };
        let step = set.as_ref().map(|s| self.step_of(s));
        let answers = self.card_answers(d, cx);

        let mut body: Vec<AnyElement> = vec![self.card_top(d, set.as_ref().zip(step), here, now, cx)];
        body.extend(match (&set, d.kind) {
            _ if !lines.is_empty() => self.merge_words(d, &lines, open, cx),
            (Some(set), _) => self.ask_words(d, set, step.unwrap_or(0), cx),
            _ => self.plain_words(d),
        });
        if let Some(why) = self.tower.read(cx).deck.trouble(&d.id) {
            body.push(cstat(sentence(why), true));
        }
        if !answers.is_empty() {
            body.push(self.answers_el(d, &answers, cx));
        }
        body.extend(self.card_foot(d, set.as_ref().zip(step), &answers, open, cx));
        if open {
            body.extend(self.card_details(d, set.as_ref(), &lines, cx));
        }
        v_flex().w_full().p(px(16.0)).gap(px(10.0)).rounded(px(18.0)).bg(rgba(CARD)).border_1().border_color(rgba(LINE)).children(body).into_any_element()
    }

    /// The small line: which question of how many, the space, how long it
    /// waits, what it would destroy; Hold and the x at its end.
    fn card_top(&mut self, d: &Decision, set: Option<(&QuestionSet, usize)>, here: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let mut small: Vec<String> = vec![d.waited(now)];
        if d.waiting > 1 {
            small.push(format!("{} sessions wait", d.waiting));
        }
        if d.count > 1 {
            small.push(format!("asked {} times", d.count));
        }
        let of = set.filter(|(s, _)| s.tabs.len() > 1).map(|(s, t)| if t >= s.tabs.len() { "Review".to_string() } else { format!("{} of {}", t + 1, s.tabs.len()) });
        let d2 = d.clone();
        h_flex()
            .w_full()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(g.muted)
            .children(of.map(|t| div().flex_none().px(px(8.0)).rounded_full().bg(fill(PALE)).text_color(rgb(NAVY)).text_size(px(11.5)).font_weight(FontWeight::BOLD).child(t)))
            .when(!here && !d.space.is_empty(), |el| el.child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(d.space.clone())))
            .child(div().flex_none().child(small.join(" · ")))
            .children(stake_word(d).map(|w| div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(ROSE)).child(w)))
            .child(div().flex_1())
            .child(self.hold_mark(d, cx))
            .when(d.kind != Kind::Merge, |el| el.child(dismiss_mark(format!("dismiss-{}", d.id)).on_click(cx.listener(move |this, _, _, cx| this.dismiss_card(&d2, cx)))))
            .into_any_element()
    }

    /// A decision with no dialog and no PR: its question, and what it is about.
    fn plain_words(&self, d: &Decision) -> Vec<AnyElement> {
        let mut out = vec![headline(&plain(d.headline()))];
        if d.kind == Kind::Blocked {
            out.push(about(&crate::decisions::blocked_hint(&d.title)));
        } else if let Some(text) = summary_of(d, &d.detail) {
            out.push(about(&text));
        }
        out
    }

    /// A question set's: the question showing, or the review of them all.
    fn ask_words(&mut self, d: &Decision, set: &QuestionSet, t: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let n = set.tabs.len();
        let (sending, error, note) = self.card_notes(&set.id);
        let mut out: Vec<AnyElement> = vec![];
        if set.status == "failed" && !self.again(&set.id) {
            let why = error.or_else(|| set.error.clone()).unwrap_or_else(|| "It stopped.".into());
            return vec![headline("Your answer didn't go in"), about(&format!("{} Nothing more was typed.", sentence(&why)))];
        }
        if t >= n {
            out.push(headline("Send these answers?"));
            out.push(self.review_rows(set, cx));
        } else if there(set, t) {
            let tab = &set.tabs[t];
            out.push(headline(&plain(if tab.question.is_empty() { &tab.title } else { &tab.question })));
            out.push(about(&answered_there_line(tab)));
        } else if unread(set, t) && n > 1 {
            out.push(headline(&plain(&set.tabs[t].title)));
            out.push(about("The tower hasn't read this question yet. It shows here in a moment; or answer it in the session."));
        } else {
            let tab = &set.tabs[t];
            let question = if tab.question.is_empty() { set.title.clone() } else { tab.question.clone() };
            // One question: the decision's own short words for it (a permission's says what it would allow).
            let own = n == 1 && !d.headline().trim().is_empty();
            out.push(headline(&plain(if own { d.headline() } else { &question })));
            if t == 0
                && let Some(text) = summary_of(d, if set.detail.trim().is_empty() { &d.detail } else { &set.detail })
            {
                out.push(about(&text));
            }
            if set.recommendations.is_none() && crate::questions::is_wait(&set.reason) {
                out.push(about("It waits for you to do this. Reply when it's done."));
            } else if tab.multi {
                out.push(cstat("Tick what applies, then send.", false));
            }
        }
        if sending {
            out.push(cstat_busy("Sending…"));
        } else if let Some(e) = error {
            out.push(cstat(sentence(&e), true));
        } else if let Some(n) = note {
            out.push(cstat(n, false));
        }
        out
    }

    /// A merge card's: what its PRs do and how each stands.
    fn merge_words(&mut self, d: &Decision, lines: &[Line], open: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![];
        let does = |l: &Line| match crate::describe::about(&l.pr) {
            crate::describe::About::Summary(s) | crate::describe::About::Opening(s) if !s.trim().is_empty() => Some(s),
            crate::describe::About::Missing { asked: true } => Some("It has no description on GitHub. The tower asked its session to write one.".into()),
            crate::describe::About::Missing { asked: false } => Some("It has no description on GitHub.".into()),
            _ => None,
        };
        if let [l] = lines {
            out.push(headline(&pr_title(&l.pr.title)));
            out.extend(does(l).map(|s| about(&s)));
            out.push(v_flex().gap(px(3.0)).children(facts(l)).into_any_element());
        } else {
            out.push(headline(&merge_headline(lines)));
            // A few whole; of many, the first (the rest under Details), so the buttons stay in view.
            let show = if open || lines.len() <= 4 { lines.len() } else { 3 };
            let some_go = lines.iter().any(Line::clean);
            for l in &lines[..show] {
                let out_of = l.held_back().filter(|_| some_go);
                out.push(
                    v_flex()
                        .gap(px(3.0))
                        .pl(px(10.0))
                        .border_l_2()
                        .border_color(rgba(LINE))
                        .child(div().text_size(px(14.0)).line_height(px(19.0)).font_weight(FontWeight::MEDIUM).when(!open, |el| el.line_clamp(2)).child(pr_title(&l.pr.title)))
                        .when(lines.len() == 2 || open, |el| el.children(does(l).map(|s| div().text_size(px(13.0)).line_height(px(18.0)).text_color(glass().muted).child(s))))
                        .children(facts(l))
                        .children(out_of.map(|why| cstat(format!("Not in this merge: {why}."), false)))
                        .into_any_element(),
                );
            }
            if show < lines.len() {
                out.push(cstat(format!("and {} more, under Details", lines.len() - show), false));
            }
        }
        // Where its merge stands: under way, stopped, or asked once more.
        let run = self.run_of(d, cx);
        let running = run.as_ref().filter(|r| !r.over);
        let active = lines.iter().find(|l| l.step != Step::Idle).filter(|_| running.is_none());
        if let Some(r) = running {
            let now = r.links.iter().find(|(_, l)| l != "merged" && !l.starts_with("passed over")).or(r.links.last());
            out.push(cstat_busy(now.map(|(k, l)| format!("#{}: {l}", k.rsplit('#').next().unwrap_or(""))).unwrap_or_else(|| "Merging…".into())));
        } else if let Some(why) = run.as_ref().and_then(|r| r.back.clone()).filter(|_| active.is_none()) {
            out.push(cstat(format!("Merging stopped: {why}."), true));
        }
        match active.map(|l| (l, &l.step)) {
            Some((l, Step::Merging)) => out.push(cstat_busy(format!("Merging #{}…", l.pr.number))),
            Some((_, Step::Failed(e))) => out.push(cstat(format!("Not merged: {e}"), true)),
            Some((l, _)) => {
                let asked = again(if self.acts(cx).chain.contains(&d.id) { lines.iter().filter(|l| l.clean()).collect() } else { vec![l] });
                out.push(div().text_size(px(14.0)).line_height(px(20.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(AMBER)).child(asked).into_any_element());
            }
            None => {}
        }
        for n in d.notes.iter().rev().take(2).rev() {
            let to = if n.to.is_empty() { String::new() } else { format!(", sent to {}", n.to.join(", ")) };
            out.push(cstat(format!("You asked: “{}”{to}", n.text.split_whitespace().collect::<Vec<_>>().join(" ")), false));
        }
        out
    }

    /// The answers the card offers as it stands, key 1 first.
    pub(super) fn card_answers(&mut self, d: &Decision, cx: &mut Context<Self>) -> Vec<Answer> {
        if d.kind == Kind::Merge && !d.prs.is_empty() {
            let lines = self.card_lines(d, cx);
            return merge_answers(&lines, self.merge_acts(d, cx));
        }
        if let Some(set) = self.set_of(d, cx) {
            return self.set_answers(&set);
        }
        if d.kind == Kind::Blocked {
            return super::home::blocked_address(d).map(|a| Answer::new("Show it in Herdr", Press::Show(a)).pick(true)).into_iter().collect();
        }
        shown_order(d).into_iter().map(|i| Answer::new(&d.options[i].label, Press::Option(i)).pick(d.options[i].pick).why(&d.options[i].why)).collect()
    }

    /// A question set's answers on the question showing: the tower's three
    /// (its pick first) and the dialog's own that they don't cover; the
    /// dialog's own alone while the tower still works on its three.
    fn set_answers(&mut self, set: &QuestionSet) -> Vec<Answer> {
        let t = self.step_of(set);
        let keys = self.ask_keys(set);
        let recs = set.recommendations.as_ref().and_then(|r| r.iter().find(|r| r.tab == t)).filter(|r| !r.options.is_empty());
        let chosen = self.chosen(&set.id, t);
        let Some(tab) = set.tabs.get(t) else {
            // The review, or a set of one that is over.
            return keys.into_iter().map(|k| Answer::new(if k == Key::Submit { "Send" } else { "Change" }, Press::Ask(k.clone())).pick(k == Key::Submit)).collect();
        };
        let own = |i: usize| {
            let o = &tab.options[i];
            Answer { tick: tab.multi.then(|| matches!(&chosen, Choice::Opts(v) if v.contains(&i))), ..Answer::new(&o.label, Press::Ask(Key::Opt(i))).why(&o.description) }
        };
        let mut out: Vec<Answer> = vec![];
        for k in keys {
            out.push(match k {
                Key::Rec(i) => match recs.and_then(|r| r.options.get(i)) {
                    Some(rec) => Answer::new(&rec.label, Press::Ask(Key::Rec(i))).pick(i == 0).why(&rec.why),
                    None => continue,
                },
                Key::Opt(i) => own(i),
                Key::Show => Answer::new("Open the session", Press::Ask(k)).pick(true),
                Key::Again => Answer::new("Try again", Press::Ask(k)),
                Key::Submit => Answer::new("Send", Press::Ask(k)).pick(true),
                Key::Change => Answer::new("Change", Press::Ask(k)),
            });
        }
        // The dialog's own that none of the tower's stands for.
        if let Some(r) = recs {
            let covered = |i: usize| r.options.iter().any(|rec| rec.choice.as_u64() == Some(i as u64) || rec.label.trim().eq_ignore_ascii_case(tab.options[i].label.trim()));
            out.extend((0..tab.options.len()).filter(|i| !covered(*i)).map(own));
        }
        out
    }

    /// The answers, drawn: the tower's pick across the card with its reason;
    /// the others with a reason as rows, without one side by side.
    fn answers_el(&mut self, d: &Decision, answers: &[Answer], cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let mut col = v_flex().w_full().gap(px(6.0));
        let mut short = h_flex().w_full().flex_wrap().gap(px(6.0));
        let mut shorts = 0;
        // One filled button on a card: once something is ticked, that is the one that sends the ticks.
        let ticked = answers.iter().any(|a| a.tick == Some(true));
        for (i, a) in answers.iter().enumerate() {
            let (d2, press) = (d.clone(), a.press.clone());
            let row = !a.why.is_empty() || a.tick.is_some() || (a.pick && answers.len() > 1 && answers.iter().any(|x| !x.why.is_empty()));
            let el = v_flex()
                .id(SharedString::from(format!("answer-{}-{i}", d.id)))
                .min_h(px(38.0))
                .justify_center()
                .px(px(12.0))
                .py(px(7.0))
                .gap(px(1.0))
                .rounded(px(12.0))
                .border_1()
                .cursor_pointer()
                .text_size(px(14.0))
                .line_height(px(19.0))
                .when(a.pick && !ticked, |el| el.bg(fill(AMBER)).border_color(fill(AMBER)).text_color(rgb(NAVY)).hover(|s| s.bg(fill(0xffd98a))))
                .when(!a.pick || ticked, |el| el.border_color(rgba(LINE)).hover(|s| s.bg(rgba(SOFT))))
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .children((i < 9).then(|| kbd(i)))
                        .children(a.tick.map(|on| div().flex_none().size(px(16.0)).rounded(px(4.0)).border_1().border_color(if on { fill(PALE) } else { rgba(LINE) }).when(on, |el| el.bg(fill(PALE)).text_color(rgb(NAVY)).child(Icon::new(IconName::Check).xsmall()))))
                        .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD).child(a.label.clone()))
                        .when(a.pick && row && matches!(a.press, Press::Option(_) | Press::Ask(Key::Rec(_))), |el| el.child(div().flex_none().text_size(px(11.5)).child("tower’s pick"))),
                )
                .when(!a.why.is_empty(), |el| {
                    let why = a.why.clone();
                    el.child(div().text_size(px(12.5)).line_height(px(17.0)).when(!a.pick || ticked, |el| el.text_color(g.muted)).line_clamp(2).child(a.why.clone()))
                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.press_answer(&d2, press.clone(), cx)));
            if row {
                col = col.child(el.w_full());
            } else {
                shorts += 1;
                short = short.child(el.flex_auto());
            }
        }
        col.when(shorts > 0, |c| c.child(short)).into_any_element()
    }

    /// A click on an answer. A card that only now took another's place takes
    /// none: the click was meant for the one before.
    fn press_answer(&mut self, d: &Decision, press: Press, cx: &mut Context<Self>) {
        let fresh = self.shown_face.as_ref().is_some_and(|(_, since)| !super::home::settled(since.elapsed().as_millis() as u64));
        if fresh && self.arrived {
            return;
        }
        self.do_press(d, press, cx);
    }

    /// What an answer does, by its button or its number key.
    pub(super) fn do_press(&mut self, d: &Decision, press: Press, cx: &mut Context<Self>) {
        self.tower.update(cx, |t, _| t.deck.settle(&d.id));
        match press {
            Press::Option(i) => {
                let Some(o) = d.options.get(i) else { return };
                let label = o.label.clone();
                let rule = model::rule_offer(d, &label);
                // With what the card showed at that number: the tower refuses it if that changed meanwhile.
                self.leave(&d.id, label.clone(), rule, model::Send::Answer { target: d.id.clone(), body: json!({ "choice": i, "label": label, "by": "mac" }) }, cx);
            }
            Press::Ask(key) => {
                if let Some(set) = self.set_of(d, cx) {
                    self.ask_key(&set, key, cx);
                }
            }
            Press::Merge(MergeAct::GoAll(keys)) => self.leave_merge(d, keys, cx),
            // One PR, confirmed: the tower merges it, as it does several.
            Press::Merge(MergeAct::Go(key, false)) => self.leave_merge(d, vec![key], cx),
            Press::Merge(act) => self.merge_act(d, act, cx),
            Press::Resolve(key) => self.resolve_conflicts(&key, cx),
            Press::Show(a) => self.show_in_herdr(&a, cx),
        }
    }

    fn leave_merge(&mut self, d: &Decision, keys: Vec<String>, cx: &mut Context<Self>) {
        let n: Vec<&str> = keys.iter().map(|k| k.rsplit('#').next().unwrap_or("")).collect();
        let said = match n.as_slice() {
            [one] => format!("Merging #{one}"),
            many => format!("Merging #{}", many.join(", #")),
        };
        self.act(cx, |a| {
            a.chain.remove(&d.id);
            for k in &keys {
                a.steps.remove(k);
            }
        });
        self.leave(&d.id, said, None, model::Send::Merge { card: d.id.clone(), prs: keys }, cx);
    }

    /// An answer given here: its card goes at once, and the answer itself
    /// after a moment in which Undo takes it back (`Deck::leave`). Kept with
    /// the tower, so it goes though this window closes.
    pub(super) fn leave(&mut self, id: &str, said: String, rule: Option<model::RuleOffer>, send: model::Send, cx: &mut Context<Self>) {
        crate::orb::leave(&self.tower, id, said, rule, send, cx);
        cx.notify();
    }

    /// Your own words, and Details.
    fn card_foot(&mut self, d: &Decision, set: Option<(&QuestionSet, usize)>, answers: &[Answer], open: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let (id, tab) = match set {
            Some((s, t)) => (s.id.clone(), t),
            None => (d.id.clone(), 0),
        };
        let merge = d.kind == Kind::Merge;
        // Where words can be typed at all.
        let words = match set {
            Some((s, t)) => s.status != "failed" && t < s.tabs.len() && !there(s, t) && !(unread(s, t) && s.tabs.len() > 1) && (s.tabs[t].allows_other || s.tabs[t].options.is_empty()),
            None => d.kind != Kind::Blocked,
        };
        let field = self.asks.other_open(&id, tab).filter(|_| words);
        let mut out: Vec<AnyElement> = vec![];
        let more = {
            let key = format!("text:{}", d.id);
            div()
                .id(SharedString::from(format!("details-{}", d.id)))
                .flex_none()
                .h(px(34.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded(px(12.0))
                .cursor_pointer()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(g.muted)
                .hover(|s| s.bg(rgba(SOFT)).text_color(glass().text))
                .child(if open { "Less" } else { "Details" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let k = key.clone();
                    this.act(cx, |a| if !a.bodies.remove(&k) { a.bodies.insert(k); });
                    cx.notify();
                }))
        };
        if let Some(field) = field {
            let (id2, d2, s2) = (id.clone(), d.clone(), set.map(|(s, t)| (s.clone(), t)));
            out.push(
                v_flex()
                    .gap(px(8.0))
                    .child(
                        h_flex().items_end().pl_2().pr_1().py_1().rounded(px(12.0)).bg(g.pill).border_1().border_color(g.pill_edge).text_color(g.pill_text).child(
                            div().flex_1().min_w_0().child(Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(14.0)).text_color(g.pill_text)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("other-add-{id}")))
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
                        ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(6.0))
                            .items_center()
                            .child(mbtn(format!("send-{id}"), if merge { "Ask for it" } else { "Send" }, false, None).on_click(cx.listener(move |this, _, _, cx| match &s2 {
                                Some((set, t)) => this.commit(set, *t, cx),
                                None => this.answer_words(&d2.id, cx),
                            })))
                            .child(mbtn(format!("words-cancel-{id}"), "Cancel", false, None).on_click(cx.listener(move |this, _, _, cx| this.close_pr_words(&id2, cx))))
                            .child(div().flex_1())
                            .child(more),
                    )
                    .into_any_element(),
            );
            return out;
        }
        let mut row = h_flex().w_full().gap(px(6.0)).items_center();
        // Back to the question before; ticks go with a button.
        if let Some((s, t)) = set.filter(|(s, t)| s.tabs.len() > 1 && *t > 0) {
            let id2 = s.id.clone();
            row = row.child(mbtn(format!("back-{id}"), "Back", false, None).on_click(cx.listener(move |this, _, _, cx| this.go(&id2, t - 1, cx))));
        }
        if let Some((s, t)) = set.filter(|(s, t)| s.tabs.len() > 1 && *t < s.tabs.len() && there(s, *t)) {
            let s = s.clone();
            row = row.child(mbtn(format!("next-{id}"), "Next", false, None).on_click(cx.listener(move |this, _, _, cx| this.commit(&s, t, cx))));
        }
        // Ticks go together, once there are some.
        if let Some((s, t)) = set.filter(|_| answers.iter().any(|a| a.tick == Some(true))) {
            let (n, last) = (answers.iter().filter(|a| a.tick == Some(true)).count(), t + 1 >= s.tabs.len());
            let s = s.clone();
            out.push(
                div()
                    .id(SharedString::from(format!("ticks-{id}")))
                    .w_full()
                    .h(px(38.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(12.0))
                    .bg(fill(AMBER))
                    .text_color(rgb(NAVY))
                    .hover(|s| s.bg(fill(0xffd98a)))
                    .cursor_pointer()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} {n} ticked", if last { "Send" } else { "Next, with" }))
                    .on_click(cx.listener(move |this, _, _, cx| this.commit(&s, t, cx)))
                    .into_any_element(),
            );
        }
        if words {
            let kept = self.kept_words(&id, tab, cx);
            let id2 = id.clone();
            let hint: &'static str = if merge { "What should its session change? Enter sends it" } else { "Your answer: type it, or hold Control and say it. Enter sends it" };
            row = row.child(
                div()
                    .id(SharedString::from(format!("other-{id}")))
                    .flex_1()
                    .min_w(px(120.0))
                    .h(px(34.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .rounded(px(12.0))
                    .bg(g.pill)
                    .border_1()
                    .border_color(g.pill_edge)
                    .cursor_pointer()
                    .text_size(px(13.0))
                    .text_color(if kept.is_some() { g.pill_text } else { g.pill_muted })
                    .child(div().min_w_0().truncate().child(kept.unwrap_or_else(|| {
                        match () {
                            _ if merge => "Ask for a change…",
                            _ if answers.is_empty() => "Answer in your own words…",
                            _ => "Something else…",
                        }
                        .to_string()
                    })))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_other(&id2, tab, hint, window, cx))),
            );
        } else {
            row = row.child(div().flex_1());
        }
        out.push(row.child(more).into_any_element());
        out
    }

    /// Under Details: who asks, why it is the user's, the risk, and the whole
    /// of what the summary was made from.
    fn card_details(&mut self, d: &Decision, set: Option<&QuestionSet>, lines: &[Line], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![div().h(px(1.0)).w_full().bg(rgba(LINE)).into_any_element()];
        let who = match set {
            Some(set) => {
                let who = super::questions::asking(d, set);
                if set.context.is_empty() { who } else { format!("{who}, on {}", set.context) }
            }
            None => d.sessions.iter().map(|s| s.label()).collect::<Vec<_>>().join(", "),
        };
        if !who.is_empty() {
            out.push(detail("Asked by", who));
        }
        if d.kind != Kind::Merge {
            out.extend(why_yours(d).map(|w| detail("Why you", w)));
        }
        if let Some(s) = set.and_then(|s| s.scores.as_ref()).or(d.scores.as_ref()) {
            out.push(detail("Risk", risk_line(s)));
        }
        // What each answer means, whole, where its row cut it.
        for a in self.card_answers(d, cx).into_iter().filter(|a| a.why.chars().count() > 90) {
            out.push(detail(if a.pick { "The pick" } else { "Or" }, format!("{}: {}", a.label, a.why)));
        }
        let auto_on = self.tower.read(cx).s("auto_merge").as_bool().unwrap_or(false);
        for l in lines {
            let many = lines.len() > 1;
            if many {
                out.push(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child(format!("#{} {}", l.pr.number, l.pr.title)).into_any_element());
            } else {
                out.push(detail("Title", l.pr.title.clone()));
            }
            out.extend(l.review().map(|(line, _)| detail("Review", sentence(&line))));
            out.extend(l.score().map(|(line, _)| detail("Risk", sentence(&crate::prscore::short(&line)))));
            out.extend(l.pr.validation.as_ref().filter(|v| !v.checks.is_empty()).map(|v| detail("Tests", tests_line(v))));
            out.extend(l.impact().map(|(line, _)| detail("Affects", sentence(&line))));
            out.extend(crate::prscore::auto_line(&l.pr, auto_on).map(|line| detail("Merging", sentence(&line))));
            if let Some(b) = l.pr.body.as_deref().filter(|b| !b.trim().is_empty()) {
                out.push(markdown(&l.key, b));
            }
        }
        if !lines.is_empty() {
            return out;
        }
        // The whole message, or the command.
        let text = match set {
            Some(set) if !set.detail.trim().is_empty() => set.detail.clone(),
            _ => d.detail.clone(),
        };
        let whole = if d.full.trim().chars().count() > text.trim().chars().count() { d.full.trim().to_string() } else { text.trim().to_string() };
        if d.kind == Kind::Permission {
            if !whole.is_empty() {
                out.push(verbatim(whole));
            }
            return out;
        }
        let asked = Some(d.title_full.trim()).filter(|t| !t.is_empty() && *t != d.headline().trim() && !whole.contains(*t));
        let text = asked.into_iter().chain(Some(whole.as_str()).filter(|t| !t.is_empty())).collect::<Vec<_>>().join("\n\n");
        if !text.is_empty() {
            out.push(markdown(&format!("text:{}", d.id), &text));
        }
        out
    }

    /// Every answer of a set, each one tap from changing it.
    fn review_rows(&mut self, set: &QuestionSet, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let mut rows = v_flex().gap(px(6.0));
        for (t, tab) in set.tabs.iter().enumerate() {
            let answer = if there(set, t) { Some(answered_there_line(tab)) } else { self.answer_summary(set, t, cx) };
            let id = set.id.clone();
            rows = rows.child(
                v_flex()
                    .id(SharedString::from(format!("answer-{}-{t}", set.id)))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(12.0))
                    .bg(rgba(SOFT))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(LINE)))
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .child(div().text_color(g.muted).line_clamp(2).child(plain(if tab.question.is_empty() { &tab.title } else { &tab.question })))
                    .child(match answer {
                        Some(a) => div().font_weight(FontWeight::SEMIBOLD).child(a),
                        None => div().font_weight(FontWeight::SEMIBOLD).text_color(rgb(ROSE)).child("Not answered yet"),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.go(&id, t, cx))),
            );
        }
        rows.into_any_element()
    }

    /// The queue: the card showing, and the rest a line each. `here`: the
    /// view is the space's own, which needs no naming on each.
    pub(super) fn cards(&mut self, queue: &[Decision], here: bool, empty: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let now = history::now_ms();
        let focus = self.tower.read(cx).deck.at(queue);
        let open = model::open_card(queue, focus.as_deref()).cloned();
        if let Some(d) = &open {
            // It stays until it is answered or left, whatever comes in.
            self.tower.update(cx, |t, _| t.deck.shows(&d.id));
        }
        self.shown_open = open.as_ref().map(|d| d.id.clone());
        let face = open.as_ref().map(super::home::face);
        if self.shown_face.as_ref().map(|(f, _)| f) != face.as_ref() {
            // It took another's place by itself, or was picked by the user.
            self.arrived = !std::mem::take(&mut self.picked);
            self.shown_face = face.map(|f| (f, std::time::Instant::now()));
        }
        let Some(d) = open else {
            return if queue.iter().any(|d| d.state == Stage::Answering) { self.on_its_way(queue, cx) } else if empty.is_empty() { vec![] } else { vec![super::home::empty_box(empty)] };
        };
        let mut items: Vec<AnyElement> = vec![];
        // Something more urgent came in: said, not put in its place.
        let first = queue.iter().find(|x| x.yours()).filter(|f| f.id != d.id && f.weight(now) > d.weight(now) && f.first_ms > d.first_ms).cloned();
        if let Some(f) = first {
            let (id, title) = (f.id.clone(), row_title(&f, &self.card_lines(&f, cx)));
            items.push(
                h_flex()
                    .id("more-urgent")
                    .w_full()
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(rgb(AMBER))
                    .cursor_pointer()
                    .text_size(px(13.0))
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(AMBER)).child("More urgent"))
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_card(&id, cx)))
                    .into_any_element(),
            );
        }
        items.push(self.decision_card_new(&d, here, now, cx));
        items.extend(self.on_its_way(queue, cx));
        let rest: Vec<Decision> = queue.iter().filter(|x| x.yours() && x.id != d.id).cloned().collect();
        if !rest.is_empty() {
            items.push(div().px(px(4.0)).pt(px(6.0)).text_size(px(12.5)).text_color(g.muted).child(if rest.len() == 1 { "1 more after this".to_string() } else { format!("{} more after this", rest.len()) }).into_any_element());
            let mut rows = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT)).overflow_hidden();
            // A few, so what is moving and what got finished aren't a long way down.
            let all = self.acts(cx).bodies.contains("queue:all");
            let show = if all || rest.len() <= 4 { rest.len() } else { 3 };
            for (i, r) in rest[..show].iter().enumerate() {
                let id = r.id.clone();
                let title = row_title(r, &self.card_lines(r, cx));
                let mut sub = vec![r.waited(now)];
                if !here && !r.space.is_empty() {
                    sub.insert(0, r.space.clone());
                }
                rows = rows.child(
                    v_flex()
                        .id(SharedString::from(format!("queue-{id}")))
                        .w_full()
                        .px(px(14.0))
                        .py(px(8.0))
                        .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                        .when(i == 0, |el| el.rounded_t(px(14.0)))
                        .when(i + 1 == show, |el| el.rounded_b(px(14.0)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(CARD)))
                        .child(div().text_size(px(14.0)).line_height(px(19.0)).line_clamp(2).child(title))
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(g.muted)
                                .child(div().min_w_0().truncate().child(sub.join(" · ")))
                                .children(stake_word(r).map(|w| div().flex_none().text_color(rgb(ROSE)).child(w))),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.pick_card(&id, cx))),
                );
            }
            items.push(rows.into_any_element());
            if rest.len() > 4 {
                items.push(self.more_line("queue:all", all, format!("Show all {}", rest.len()), cx));
            }
        }
        items
    }

    /// The card with what belongs around it: why it is back from hold, its links, and Hold's field.
    fn decision_card_new(&mut self, d: &Decision, here: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let card = self.card(d, here, now, cx);
        let back = Panel::back_line(d);
        let strip = self.hold_strip(d, cx);
        let words = [d.title.as_str(), d.detail.as_str(), d.why.as_str()].join("\n");
        let links = super::talk::link_chips(&format!("card-{}", d.id), &words, d.sessions.first().map(|s| s.address.as_str())).map(|c| div().px(px(4.0)).child(c));
        v_flex().w_full().gap(px(8.0)).children(back.map(|b| div().px(px(4.0)).child(b))).child(card).children(links).children(strip).into_any_element()
    }

    /// Picked from the rest: it is the card showing, at once.
    fn pick_card(&mut self, id: &str, cx: &mut Context<Self>) {
        self.picked = true;
        self.pick(id, cx);
    }

    /// Answers that still go in (their session is busy): a line each, no card.
    fn on_its_way(&mut self, queue: &[Decision], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let leaving = self.tower.read(cx).deck.leaving_ids();
        let list: Vec<&Decision> = queue.iter().filter(|d| d.state == Stage::Answering && !leaving.contains(&d.id)).collect();
        list.into_iter()
            .map(|d| {
                // The tower merges it: how far it is, and a way to stop it.
                if let Some(r) = self.run_of(d, cx).filter(|r| !r.over) {
                    let now = r.links.iter().find(|(_, l)| l != "merged" && !l.starts_with("passed over")).or(r.links.last());
                    let line = now.map(|(k, l)| format!("Merging #{}: {l}", k.rsplit('#').next().unwrap_or(""))).unwrap_or_else(|| "Merging…".into());
                    let (d2, id) = (d.clone(), r.id.clone());
                    return h_flex()
                        .w_full()
                        .px(px(4.0))
                        .gap(px(8.0))
                        .items_center()
                        .child(div().flex_1().min_w_0().child(cstat_busy(line)))
                        .child(mbtn(format!("stop-{}", r.id), "Stop", false, None).on_click(cx.listener(move |this, _, _, cx| this.merge_act(&d2, MergeAct::Stop(id.clone()), cx))))
                        .into_any_element();
                }
                let to = super::home::whereabouts(d);
                div().px(px(4.0)).child(cstat_busy(format!("Your answer goes in{}: {}", if to.is_empty() { String::new() } else { format!(" ({to})") }, plain(d.headline())))).into_any_element()
            })
            .collect()
    }

    /// What was just answered, on the line that is always there (so nothing
    /// moves): what it was, Undo while it can be taken back, and "Always"
    /// where the answer may become a rule. `None`: nothing was, just now.
    pub(super) fn answered_line(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = glass();
        let now = history::now_ms();
        let l = self.tower.read(cx).deck.last_left(now)?;
        self.tick_receipts(cx);
        let small = |id: String, text: &'static str| {
            div()
                .id(SharedString::from(id))
                .flex_none()
                .px(px(9.0))
                .rounded_full()
                .border_1()
                .border_color(rgba(LINE))
                .cursor_pointer()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(g.text)
                .hover(|s| s.bg(rgba(CARD)))
                .child(text)
        };
        let (id, id2) = (l.id.clone(), l.id.clone());
        Some(
            h_flex()
                .w_full()
                .gap(px(8.0))
                .items_center()
                .text_size(px(13.0))
                .line_height(px(20.0))
                .child(div().flex_none().font_weight(FontWeight::BOLD).text_color(rgb(DONE)).child("✓"))
                .child(div().flex_1().min_w_0().truncate().text_color(g.text).child(l.said.clone()))
                .when(l.open(now), |el| el.child(small(format!("take-back-{id}"), "Undo").on_click(cx.listener(move |this, _, _, cx| this.undo_answer(&id, cx)))))
                .children(l.rule.clone().map(|offer| {
                    small(format!("rule-{id2}"), "Always")
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Make this answer a rule: the tower gives it by itself from now on").build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.make_rule(&id2, offer.clone(), cx)))
                }))
                .into_any_element(),
        )
    }

    /// Undo on the last answer: nothing is sent, and its card is back.
    pub(super) fn undo_answer(&mut self, id: &str, cx: &mut Context<Self>) {
        let back = self.tower.update(cx, |t, cx| {
            let back = t.deck.take_back(id);
            if back {
                t.acts.sent.remove(id);
            }
            cx.notify();
            back
        });
        if back {
            self.picked = true;
        }
        cx.notify();
    }
}

/// What a card is about when nothing else says it: its summary; a text's
/// opening while there is none (all of it is under Details); nothing when
/// that is only the question again.
fn summary_of(d: &Decision, text: &str) -> Option<String> {
    if !d.summary.trim().is_empty() {
        return Some(plain(&d.summary));
    }
    // A command or a plan isn't prose: "Details" has it.
    if text.trim().is_empty() || crate::decisions::normalise(text) == crate::decisions::normalise(&d.title_full) {
        return None;
    }
    if d.kind == Kind::Permission {
        let first = text.trim().lines().next().unwrap_or("");
        return Some(crate::gist::cut_at_word(first, 120));
    }
    let opening = crate::describe::opening(text);
    Some(if opening.trim().is_empty() { crate::gist::cut_at_word(text.trim(), 200) } else { opening })
}

/// Whether what is typed for the question showing is kept, for its closed field.
impl Panel {
    fn kept_words(&self, id: &str, tab: usize, cx: &App) -> Option<String> {
        let text = self.other_of(id, tab, cx).text().split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orb::model::Opt;

    #[test]
    fn a_headline_reads_without_the_towers_own_numbers() {
        assert_eq!(plain("q14: which database keeps the log?"), "Which database keeps the log?");
        assert_eq!(plain("s5 p2 · Ship the ranker"), "Ship the ranker");
        assert_eq!(plain("Ship the ranker (s5 p2)?"), "Ship the ranker?");
        assert_eq!(plain("Fix both (f20, f31) today"), "Fix both today");
        // Words, sizes and numbers stay.
        for same in ["Delete the 3 old checkpoints (41 GB)?", "Use s3: it is cheaper than a disk", "Which plan: small or large?", "Merge what f20 found?"] {
            let expect = if same.starts_with("Use s3") { "Use s3: it is cheaper than a disk" } else { same };
            assert_eq!(plain(same), expect);
        }
    }

    #[test]
    fn a_prs_title_says_what_it_does() {
        assert_eq!(pr_title("API-311 feat(cards): refresh a saved card before it expires"), "Refresh a saved card before it expires");
        assert_eq!(pr_title("[SHOP-9] fix: the total is right again"), "The total is right again");
        assert_eq!(pr_title("feat!: drop the old API"), "Drop the old API");
        // A colon or a hyphen of its own stays.
        assert_eq!(pr_title("Release: week 51"), "Release: week 51");
        assert_eq!(pr_title("Two-step sign-in"), "Two-step sign-in");
        assert_eq!(pr_title("chore:"), "chore:");
    }

    #[test]
    fn the_towers_pick_is_key_one() {
        let o = |label: &str, pick| Opt { label: label.into(), pick, ..Default::default() };
        let d = Decision { options: vec![o("Yes", false), o("No", true), o("Later", false)], ..Default::default() };
        assert_eq!(shown_order(&d), [1, 0, 2]);
        let none = Decision { options: vec![o("A", false), o("B", false)], ..Default::default() };
        assert_eq!(shown_order(&none), [0, 1]);
    }

    fn line(number: u64, base: &str, checks: &str, step: Step) -> Line {
        let pr = crate::prs::Pr {
            repo: "acme/shop".into(),
            number,
            title: "feat(cart): keep the cart".into(),
            base: base.into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            checks: crate::prs::Checks { state: checks.into(), failing: if checks == "failing" { vec!["lint".into()] } else { vec![] }, ..Default::default() },
            ..Default::default()
        };
        Line { key: pr.key(), gate: crate::prs::gate(&pr), pr, step }
    }

    fn offered(lines: &[Line], chained: bool) -> Vec<Answer> {
        merge_answers(lines, super::super::prchip::merge_acts(lines, chained, None))
    }

    #[test]
    fn a_merge_into_dev_is_one_press_and_production_is_asked_twice() {
        let one = offered(&[line(1, "dev", "passing", Step::Idle)], false);
        assert_eq!(one[0].label, "Merge into dev");
        assert!(matches!(&one[0].press, Press::Merge(MergeAct::GoAll(k)) if k == &["acme/shop#1"]));
        let two = offered(&[line(1, "dev", "passing", Step::Idle), line(2, "dev", "passing", Step::Idle)], false);
        assert_eq!(two[0].label, "Merge both into dev");
        // Something to mind: one press still, and the button says so.
        assert_eq!(offered(&[line(1, "dev", "pending", Step::Idle)], false)[0].label, "Merge into dev anyway");
        // Production, alone or with others: nothing merges at the first press.
        for lines in [vec![line(1, "main", "passing", Step::Idle)], vec![line(1, "dev", "passing", Step::Idle), line(2, "main", "passing", Step::Idle)]] {
            let first = offered(&lines, false);
            assert!(first[0].label.ends_with('…'), "{}", first[0].label);
            assert!(matches!(first[0].press, Press::Merge(MergeAct::Start(_))), "{:?}", first[0].press);
            assert!(again(lines.iter().collect()).starts_with("This ships to production (main)"));
        }
        let asked = offered(&[line(1, "main", "passing", Step::Confirm)], true);
        assert_eq!(asked.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(), ["Yes, merge into main", "Cancel"]);
    }

    #[test]
    fn a_failing_check_is_merged_past_in_two_presses_never_one() {
        let first = offered(&[line(1, "dev", "failing", Step::Idle)], false);
        assert_eq!(first[0].label, "Merge into dev anyway…");
        assert!(!first[0].pick, "not what is suggested");
        assert!(matches!(first[0].press, Press::Merge(MergeAct::Ask(_))));
        let then = offered(&[line(1, "dev", "failing", Step::Confirm)], false);
        assert_eq!(then[0].label, "Yes, merge into dev");
        assert!(matches!(then[0].press, Press::Merge(MergeAct::Go(_, true))), "although a check fails: GitHub is told so");
        // Fixed meanwhile: an ordinary merge.
        assert!(matches!(offered(&[line(1, "dev", "passing", Step::Confirm)], false)[0].press, Press::Merge(MergeAct::Go(_, false))));
    }

    #[test]
    fn why_it_came_to_you_has_no_scores_in_it() {
        let d = |why: &str| Decision { why: why.into(), ..Default::default() };
        assert_eq!(why_yours(&d("medium risk, confidence 0.60 is under 0.75")).unwrap(), "Medium risk and the tower wasn't sure enough to answer it for you.");
        assert_eq!(why_yours(&d("it deletes or overwrites")).unwrap(), "It deletes or overwrites.");
        assert_eq!(why_yours(&d("design")), None, "a word isn't a reason");
        assert_eq!(stake_word(&d("it deletes or overwrites")), Some("deletes"));
        assert_eq!(stake_word(&d("it deploys or releases")), Some("deploys"));
        assert_eq!(stake_word(&d("design")), None);
    }
}
