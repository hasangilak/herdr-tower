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

use gpui::{AnyElement, App, Context, Div, FontWeight, SharedString, div, prelude::*, px};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use serde_json::json;

use super::home::Once as _;
use super::home::{CARD, LINE, SOFT, cstat, cstat_busy, dismiss_mark, kbd, markdown, mbtn, verbatim};
use super::keys::Reach as _;
use super::prchip::{Line, MergeAct, Step};
use super::questions::{Choice, Key, NOT_ALL, answered_there_line, only_in_session, sentence, there, unread};
use super::still::{No, Takes};
use super::words::{Text, for_good};
use super::{AMBER, DONE, NAVY, PALE, Panel, ROSE, glass};
use crate::history;
use crate::orb::look::{self, fill, rgb, rgba};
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
/// the small line. From why it is the user's (`Decision::why`, in the words
/// of `crate::questions::reason_of`); a permission's command that migrates a
/// database, which those rules let through; else that its risk is high.
pub(super) fn stake_word(d: &Decision) -> Option<&'static str> {
    let why = d.why.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| why.contains(w));
    let command = || [d.title_full.as_str(), d.title.as_str(), d.detail.as_str(), d.full.as_str()].join("\n");
    match () {
        _ if d.kind == Kind::Merge => None,
        _ if has(&["delete", "overwrite", "destroy", "removes"]) => Some("deletes"),
        _ if has(&["dangerous removal", "rule out an rm"]) => Some("may delete files"),
        _ if has(&["shared branch"]) => Some("changes a shared branch"),
        _ if has(&["git history"]) => Some("rewrites git history"),
        _ if has(&["as root"]) => Some(if command().split_whitespace().any(|w| matches!(w, "sudo" | "doas")) { "runs as root" } else { "changes permissions" }),
        _ if has(&["kills processes"]) => Some("kills processes"),
        _ if has(&["skips the checks"]) => Some("skips the checks"),
        _ if has(&["infrastructure"]) => Some("touches infrastructure"),
        _ if has(&["claude session may do"]) => Some("changes what sessions may do"),
        _ if has(&["deploy", "release"]) => Some("deploys"),
        _ if has(&["money", "billing", "costs"]) => Some("costs money"),
        _ if has(&["secret", "credential"]) => Some("touches secrets"),
        _ if has(&["production"]) => Some("changes production"),
        _ if d.kind == Kind::Permission && migrates(&command()) => Some("migrates a database"),
        _ if d.scores.as_ref().is_some_and(|s| s.risk == crate::scoring::Risk::High) => Some("high risk"),
        _ => None,
    }
}

/// Whether a command changes a database's tables by its migrations: `npm
/// run db:migrate`, `manage.py migrate`, `alembic upgrade head`, `prisma
/// migrate deploy`. Not one that only looks, or writes a migration's file.
fn migrates(command: &str) -> bool {
    command.to_lowercase().split(['\n', ';', '&', '|']).any(|part| {
        let words: Vec<&str> = part.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric())).filter(|w| !w.is_empty()).collect();
        // Words about one, not one that runs.
        if words.iter().find(|w| !matches!(**w, "allow" | "bash" | "run")).is_some_and(|w| matches!(*w, "git" | "gh" | "grep" | "rg" | "echo" | "cat" | "ls")) {
            return false;
        }
        words.iter().enumerate().any(|(i, w)| {
            let next = words.get(i + 1).copied().unwrap_or("");
            let looks = |w: &str| ["status", "diff", "make", "new", "create", "generate", "list", "help"].iter().any(|x| w.contains(x));
            match *w {
                "alembic" => words[i + 1..].iter().any(|w| matches!(*w, "upgrade" | "downgrade")),
                "goose" | "dbmate" => matches!(next, "up" | "down" | "migrate"),
                "push" => i > 0 && matches!(words[i - 1], "db" | "drizzle-kit"),
                "migrate" => !looks(next),
                w => w.split(':').any(|x| x == "migrate") && !looks(w),
            }
        })
    })
}

/// What the open card offers, in one string: `home::face`, the question of
/// several that shows, the commits its PRs show, and each answer with what a
/// press on it does (not what is ticked: ticks go on one after the other).
/// While it stays the same, the same place and the same number mean the same.
pub(super) fn offer_face(d: &Decision, step: usize, lines: &[Line], answers: &[Answer]) -> String {
    let heads: Vec<&str> = lines.iter().map(|l| l.pr.head_sha.as_str()).collect();
    let offers: Vec<String> = answers.iter().map(|a| format!("{}\u{1e}{:?}", a.label, a.press)).collect();
    // And what it asks: the same "Yes" under another question is another answer.
    format!("{}|{step}|{}|{}|{}|{}", super::home::face(d), heads.join("\u{1f}"), offers.join("\u{1f}"), d.headline(), d.summary)
}

/// The open card's answers that are in view, by their place (`marks_view`).
pub(super) type InView = std::rc::Rc<std::cell::RefCell<std::collections::HashSet<usize>>>;

/// Laid over answer `i`: notes, each time it is laid out, whether at least
/// half of it is in view (a scrolled view shows only a part of what it holds).
pub(super) fn marks_view(i: usize, seen: &InView) -> AnyElement {
    let seen = seen.clone();
    gpui::canvas(
        move |bounds, window, _| {
            let shown = bounds.intersect(&window.content_mask().bounds);
            if shown.size.width > px(0.0) && shown.size.height * 2.0 >= bounds.size.height {
                seen.borrow_mut().insert(i);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

/// What a confirmed merge sends. One PR: at the commit its card shows, as
/// the cards before did. Several: the tower's chain, which merges them in order.
fn merge_send(card: &str, lines: &[Line], keys: Vec<String>, anyway: bool) -> model::Send {
    match (keys.as_slice(), keys.first().and_then(|k| lines.iter().find(|l| l.key == *k))) {
        ([_], Some(l)) => model::Send::MergeOne { key: l.key.clone(), repo: l.pr.repo.clone(), number: l.pr.number, sha: l.pr.head_sha.clone(), base: l.pr.base.clone(), anyway },
        _ => model::Send::Merge { card: card.to_string(), prs: keys, shown: super::prchip::shown(lines) },
    }
}

/// How many of a merge card's PRs show whole: a few; of many the first (the
/// rest under Details), so the buttons stay in view. `all`: Details are open,
/// or it can't be taken back, and nothing it merges is left out.
fn shown_lines(lines: &[Line], all: bool) -> usize {
    if all || lines.len() <= 4 { lines.len() } else { 3 }
}

/// Of the PRs a merge card folds away, those its button merges with
/// something to mind: they are said over the button all the same.
fn folded_minds(lines: &[Line], show: usize) -> Vec<&Line> {
    lines[show.min(lines.len())..].iter().filter(|l| l.clean() && !pr_facts(l).1.is_empty()).collect()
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

/// A card's question as it is shown: without the tower's own numbers, unless
/// an answer does something for good. Of what is said word for word then:
/// "Delete the tables (f20, f31)?".
fn title_of(d: &Decision) -> String {
    if d.for_good() { d.headline().to_string() } else { plain(d.headline()) }
}

/// The question as it was asked, where the card doesn't show it so: its headline
/// is shorter, or leaves the tower's own numbers out. For its Details, over `whole`.
fn as_it_came<'a>(d: &'a Decision, whole: &str) -> Option<&'a str> {
    let asked = [d.title_full.trim(), d.headline().trim()].into_iter().find(|t| !t.is_empty())?;
    (asked != title_of(d).trim() && asked != d.asked && !whole.contains(asked)).then_some(asked)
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
    // One press where it can be put right again: into a dev branch (not
    // production, nor one the tower can't tell), and nothing red. What to mind is on the card, over the button that says so.
    let easy = !clean.is_empty() && clean.iter().all(|l| crate::prscore::is_dev(&l.pr.base) && pr_facts(l).1.iter().all(|(t, _)| *t != Tone::Bad));
    let mind = clean.iter().any(|l| !pr_facts(l).1.is_empty());
    let mut bases: Vec<&str> = clean.iter().map(|l| l.pr.base.as_str()).collect();
    bases.dedup();
    let into = bases.join(", then ");
    let merge_into = |base: &str| if base.is_empty() { "Yes, merge it".to_string() } else { format!("Yes, merge into {base}") };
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
                Answer::new(if base.is_empty() { "Merge it anyway…".to_string() } else { format!("Merge into {base} anyway…") }, Press::Merge(act))
            }
            MergeAct::Override(k) | MergeAct::Go(k, true) => {
                let base = lines.iter().find(|l| l.key == k).map_or("", |l| l.pr.base.as_str());
                Answer::new(merge_into(base), Press::Merge(MergeAct::Go(k, true)))
            }
            MergeAct::Go(ref k, false) => {
                let base = lines.iter().find(|l| l.key == *k).map_or(into.as_str(), |l| l.pr.base.as_str());
                Answer::new(merge_into(base), Press::Merge(act)).pick(primary)
            }
            act => Answer::new(label, Press::Merge(act)).pick(primary),
        })
        .collect();
    // Conflicts or a failed check nobody works on: its session can. That comes before merging
    // although a check fails, which stands below it and is never the one suggested.
    let past = out.iter().position(|a| match &a.press {
        Press::Merge(MergeAct::Go(_, true)) => true,
        Press::Merge(MergeAct::Ask(k)) => primary_after_failure(lines, k),
        _ => false,
    });
    let mut at = past.unwrap_or(out.len());
    for l in lines {
        if let Some(label) = crate::fixes::button(&l.pr) {
            let label = if lines.len() > 1 { format!("{label} in #{}", l.pr.number) } else { label.to_string() };
            let pick = past.is_some() && crate::failed::real(&l.pr) && !out.iter().any(|a| a.pick);
            out.insert(at, Answer::new(label, Press::Resolve(l.pr.key())).pick(pick));
            at += 1;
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
    // Neither production by its name nor a dev branch: said, so it is no surprise.
    let mut other: Vec<&str> = lines.iter().map(|l| l.pr.base.as_str()).filter(|b| !crate::prs::is_prod(b) && !crate::prscore::is_dev(b)).collect();
    other.dedup();
    if bases.is_empty() && !other.is_empty() {
        let named: Vec<&str> = other.into_iter().filter(|b| !b.is_empty()).collect();
        let what = if named.is_empty() { "The tower doesn't know which branch this goes into".to_string() } else { format!("This goes into {}, not into a dev branch", named.join(", ")) };
        return if red { format!("{what}, with something red above. Merge it anyway?") } else { format!("{what}. Merge it?") };
    }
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
                // One of them never really ran: which, and why.
                _ if crate::failed::words(pr).is_some() => sentence(&pr.checks_line()),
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
        // (Into production each is named: that can't be taken back.)
        let each = |what: &[&str]| what.iter().map(|w| w.trim_end_matches('.')).collect::<Vec<_>>().join("; ");
        let whole = crate::prs::is_prod(&pr.base);
        if v.all_passed() {
            good.push((Tone::Good, "tested as planned".into()));
        }
        if let Some(first) = failed.first() {
            mind.push((Tone::Bad, if whole && failed.len() > 1 { format!("{} planned tests failed: {}", failed.len(), each(&failed)) } else { format!("A planned test failed: {first}") }));
        }
        if let Some(first) = open.first().filter(|_| whole || failed.is_empty()) {
            let rest = if whole { each(&open) } else { format!("{first}, …") };
            mind.push((Tone::Mind, if open.len() == 1 { format!("Not tested yet: {first}") } else { format!("{} of {of} planned tests aren't done: {rest}", open.len()) }));
        }
    }
    mind.extend(crate::fixes::line(pr).map(|line| (Tone::Bad, line)));
    (good, mind)
}

/// A row of the queue behind the open card: what it is, in the words the card would use.
pub(super) fn row_title(d: &Decision, lines: &[Line]) -> String {
    match lines {
        _ if d.kind != Kind::Merge => title_of(d),
        [] => d.title.clone(),
        [one] => format!("Merge: {}", pr_title(&one.pr.title)),
        many => merge_headline(many),
    }
}

// ---------------------------------------------------------------------------
// Drawing it.

/// The headline: whole, as everything the card asks (`words`).
fn headline(text: &str) -> Div {
    div().text_size(px(17.0)).line_height(px(22.0)).font_weight(FontWeight::SEMIBOLD).child(text.to_string())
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

pub(super) fn tone(t: Tone) -> gpui::Hsla {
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
    out.extend(mind_lines(mind));
    out
}

fn mind_lines(mind: Vec<(Tone, String)>) -> impl Iterator<Item = AnyElement> {
    mind.into_iter().map(|(t, line)| div().text_size(px(13.0)).line_height(px(18.0)).text_color(tone(t)).child(line).into_any_element())
}

/// Only what to mind about a PR, a line each.
fn minds_of(l: &Line) -> Vec<AnyElement> {
    mind_lines(pr_facts(l).1).collect()
}

/// What a card has round its words and answers, and the list under it.
const ROUND: f32 = 2.0 * 16.0 + 2.0 + 8.0;
/// Room for how long a card waits, or for the word that there is news, beside its space's name.
const SINCE: f32 = 86.0;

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
        // The text it is about, and what belongs to a press on it: that is never out of view.
        let (text, said) = match (&set, d.kind) {
            _ if !lines.is_empty() => self.merge_words(d, &lines, open, cx),
            (Some(set), _) => self.ask_words(d, set, step.unwrap_or(0), cx),
            _ => (self.plain_words(d), vec![]),
        };
        // (Another commit is another change to merge, whatever is written about it.)
        let which = format!("{} {step:?} {:?}", d.id, lines.iter().map(|l| (&l.key, &l.pr.head_sha)).collect::<Vec<_>>());
        body.extend(self.words_box(which, text, open && !lines.is_empty(), for_good(d), cx));
        if !said.is_empty() {
            body.push(v_flex().debug_selector(|| "said".into()).w_full().flex_none().gap(px(10.0)).children(said).into_any_element());
        }
        if let Some(why) = self.tower.read(cx).deck.trouble(&d.id) {
            let id = format!("trouble-{}", d.id);
            body.push(div().debug_selector(move || id).child(cstat(sentence(why), true)).into_any_element());
        } else if let Some(word) = self.word_on(d, cx) {
            let id = format!("word-{}", d.id);
            body.push(div().debug_selector(move || id).child(cstat(word.to_string(), false)).into_any_element());
        }
        if !answers.is_empty() {
            body.push(self.answers_el(d, &answers, cx));
        }
        body.extend(self.card_foot(d, set.as_ref().zip(step), &answers, open, cx));
        // What is asked and its answers fit in the window together; what Details shows comes after.
        let main = v_flex().w_full().gap(px(10.0)).when_some(self.words_limit(), |el, high| el.max_h(px(high - ROUND))).children(body);
        let more = if open { self.card_details(d, set.as_ref(), &lines, cx) } else { vec![] };
        v_flex().w_full().p(px(16.0)).gap(px(10.0)).rounded(px(18.0)).bg(rgba(CARD)).border_1().border_color(rgba(LINE)).child(main).children(more).into_any_element()
    }

    /// The small line (two when the name is long): which question of how many, the space, how long it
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
        let of = set.filter(|(s, _)| s.tabs.len() > 1 && !crate::questions::only_there(s)).map(|(s, t)| if t >= s.tabs.len() { "Review".to_string() } else { format!("{} of {}", t + 1, s.tabs.len()) });
        let d2 = d.clone();
        // How long it waits, or in its place that there is news, in a room of its own: what comes and
        // goes there never decides how many lines the head has, so the answers below stay put.
        let since = match self.news_word(cx) {
            Some(news) => news,
            None => div().min_w_0().truncate().child(small.join(" · ")).into_any_element(),
        };
        let stake = format!("stake-{}", d.id);
        let about = h_flex()
            .flex_grow(1.0)
            .max_w_full()
            .flex_wrap()
            .gap_x(px(8.0))
            .children(stake_word(d).map(|w| div().debug_selector(move || stake).flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(ROSE)).child(w)))
            .child(div().relative().flex_grow(1.0).min_w(px(SINCE)).h(px(18.0)).child(h_flex().absolute().inset_0().child(since)));
        h_flex()
            .w_full()
            .items_start()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(g.muted)
            .child(
                // The space's name is always whole: what doesn't fit beside it goes on the next line.
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .gap_x(px(8.0))
                    .line_height(px(18.0))
                    .py(px(3.0))
                    .children(of.map(|t| div().flex_none().px(px(8.0)).rounded_full().bg(fill(PALE)).text_color(rgb(NAVY)).text_size(px(11.5)).font_weight(FontWeight::BOLD).child(t)))
                    .when(!here && !d.space.is_empty(), |el| {
                        let id = format!("whose-{}", d.id);
                        el.child(div().debug_selector(move || id).max_w_full().font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(d.space.clone()))
                    })
                    .child(about),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.hold_mark(d, cx))
                    .when(d.kind != Kind::Merge, |el| el.child(self.stands_for(Takes::Away, dismiss_mark(format!("dismiss-{}", d.id)), format!("dismiss-{}", d.id), None, "Dismiss", cx, move |this, cx| this.dismiss_card(&d2, cx)))),
            )
            .into_any_element()
    }

    /// A decision with no dialog and no PR: its question, and what it is about.
    fn plain_words(&self, d: &Decision) -> Text {
        let mut out = Text::default();
        out.says(&title_of(d), headline);
        if d.kind == Kind::Blocked {
            out.says(&crate::decisions::blocked_hint(&d.title), about);
        } else {
            says_about(&mut out, d, None, &d.detail);
        }
        if let Some(who) = d.goes_to() {
            out.minds([who.clone()]);
            out.besides(cstat(who, false));
        }
        out
    }

    /// A question set's: the question showing, or the review of them all; and what is said to a press on it.
    fn ask_words(&mut self, d: &Decision, set: &QuestionSet, t: usize, cx: &mut Context<Self>) -> (Text, Vec<AnyElement>) {
        let n = set.tabs.len();
        let (sending, error, note) = self.card_notes(&set.id);
        let mut out = Text::default();
        if set.status == "failed" && !self.again(&set.id) {
            let why = error.or_else(|| set.error.clone()).unwrap_or_else(|| "It stopped.".into());
            out.says("Your answer didn't go in", headline);
            out.says(&format!("{} Nothing more was typed.", sentence(&why)), about);
            return (out, vec![]);
        }
        if crate::questions::only_there(set) {
            let all: Vec<_> = set.tabs.iter().map(|t| (&t.question, t.options.iter().map(|o| (&o.label, &o.description)).collect::<Vec<_>>())).collect();
            let title = plain(&set.title);
            out.says(&format!("{title} {all:?}"), |_| v_flex().gap(px(10.0)).children(super::questions::only_there_words(set, headline(&title).into_any_element())));
            return (out, vec![]);
        }
        if t >= n {
            out.says("Send these answers?", headline);
            let (words, rows) = self.review_rows(set, cx);
            out.says(&words, |_| rows);
        } else if there(set, t) {
            let tab = &set.tabs[t];
            out.says(&plain(if tab.question.is_empty() { &tab.title } else { &tab.question }), headline);
            out.says(&answered_there_line(tab), about);
        } else if unread(set, t) && n > 1 {
            out.says(&plain(&set.tabs[t].title), headline);
            out.says("The tower hasn't read this question yet. It shows here in a moment; or answer it in the session.", about);
        } else {
            let tab = &set.tabs[t];
            let question = if tab.question.is_empty() { set.title.clone() } else { tab.question.clone() };
            // One question: the decision's own short words for it (a permission's says what it would allow).
            let own = n == 1 && !d.headline().trim().is_empty();
            let words = match own {
                true => title_of(d),
                false if d.for_good() => question,
                false => plain(&question),
            };
            out.says(&words, headline);
            // (The first question's are in the summary.)
            if t > 0 && !tab.was.is_empty() {
                out.says(&format!("{}{}", crate::gist::ASKED, tab.was), about);
            }
            if t > 0 && !tab.also.is_empty() {
                out.says(&format!("{}{}", crate::codes::ALSO, tab.also), about);
            }
            if t == 0 {
                says_about(&mut out, d, Some(set), if set.detail.trim().is_empty() { &d.detail } else { &set.detail });
            }
            if set.recommendations.is_none() && crate::questions::is_wait(&set.reason) {
                out.says("It waits for you to do this. Reply when it's done.", about);
            } else if tab.multi {
                out.besides(cstat("Tick what applies, then send.", false));
            }
        }
        let said = if sending {
            Some(cstat_busy("Sending…"))
        } else {
            error.map(|e| cstat(sentence(&e), true)).or(note.map(|n| cstat(n, false)))
        };
        (out, said.into_iter().collect())
    }

    /// A merge card's: what its PRs do and how each stands; and where its merge does, with what is asked once more.
    fn merge_words(&mut self, d: &Decision, lines: &[Line], open: bool, cx: &mut Context<Self>) -> (Text, Vec<AnyElement>) {
        let mut out = Text::default();
        let into = |l: &Line| format!("#{} into {}", l.pr.number, l.pr.base);
        let minds = |l: &Line| pr_facts(l).1.into_iter().map(|(_, w)| format!("#{} {w}", l.pr.number)).collect::<Vec<_>>();
        let does = |l: &Line| match crate::describe::about(&l.pr) {
            crate::describe::About::Summary(s) | crate::describe::About::Opening(s) if !s.trim().is_empty() => Some(s),
            crate::describe::About::Missing { asked: true } => Some("It has no description on GitHub. The tower asked its session to write one.".into()),
            crate::describe::About::Missing { asked: false } => Some("It has no description on GitHub.".into()),
            _ => None,
        };
        if let [l] = lines {
            out.says(&pr_title(&l.pr.title), headline);
            if let Some(s) = does(l) {
                out.says(&s, about);
            }
            out.says(&into(l), |_| v_flex().gap(px(3.0)).children(facts(l)));
            out.minds(minds(l));
        } else {
            // (How many are ready changes with their checks.)
            let head = merge_headline(lines);
            out.besides(headline(&head).into_any_element());
            out.minds([head]);
            let (always, show) = (shown_lines(lines, for_good(d)), shown_lines(lines, open || for_good(d)));
            let some_go = lines.iter().any(Line::clean);
            for (i, l) in lines[..show].iter().enumerate() {
                let title = pr_title(&l.pr.title);
                let does = does(l).filter(|_| lines.len() == 2 || open);
                let out_of = l.held_back().filter(|_| some_go).map(|why| format!("Not in this merge: {why}."));
                let el = v_flex()
                    .gap(px(3.0))
                    .pl(px(10.0))
                    .border_l_2()
                    .border_color(rgba(LINE))
                    .child(div().text_size(px(14.0)).line_height(px(19.0)).font_weight(FontWeight::MEDIUM).child(title.clone()))
                    .children(does.clone().map(|s| div().text_size(px(13.0)).line_height(px(18.0)).text_color(glass().muted).child(s)))
                    .children(facts(l))
                    .children(out_of.clone().map(|why| cstat(why, false)));
                if i < always {
                    // (What only Details add isn't asked for.)
                    let does = does.filter(|_| lines.len() == 2).unwrap_or_default();
                    out.says(&format!("{title}\n{does}\n{}", into(l)), |_| el);
                    out.minds(minds(l).into_iter().chain(out_of.map(|why| format!("#{} {why}", l.pr.number))));
                } else {
                    out.besides(el.into_any_element());
                }
            }
            // (None are folded away where it can't be taken back.)
            let folded = folded_minds(lines, show);
            for l in &folded {
                out.besides(
                    v_flex()
                        .gap(px(2.0))
                        .pl(px(10.0))
                        .border_l_2()
                        .border_color(rgba(LINE))
                        .child(div().text_size(px(13.0)).line_height(px(18.0)).truncate().child(format!("#{} {}", l.pr.number, pr_title(&l.pr.title))))
                        .children(minds_of(l))
                        .into_any_element(),
                );
            }
            match lines.len() - show - folded.len() {
                0 => {}
                n => out.besides(cstat(format!("and {n} more, under Details"), false)),
            }
        }
        for n in d.notes.iter().rev().take(2).rev() {
            let to = if n.to.is_empty() { String::new() } else { format!(", sent to {}", n.to.join(", ")) };
            out.besides(cstat(format!("You asked: “{}”{to}", n.text.split_whitespace().collect::<Vec<_>>().join(" ")), false));
        }
        // Where its merge stands: under way, stopped, or asked once more. Right over the buttons, whatever the text is scrolled to.
        let mut said: Vec<AnyElement> = vec![];
        let run = self.run_of(d, cx);
        let running = run.as_ref().filter(|r| !r.over);
        let active = lines.iter().find(|l| l.step != Step::Idle).filter(|_| running.is_none());
        if let Some(r) = running {
            let now = r.links.iter().find(|(_, l)| l != "merged" && !l.starts_with("passed over")).or(r.links.last());
            said.push(cstat_busy(now.map(|(k, l)| format!("#{}: {l}", k.rsplit('#').next().unwrap_or(""))).unwrap_or_else(|| "Merging…".into())));
        } else if let Some(why) = run.as_ref().and_then(|r| r.back.clone()).filter(|_| active.is_none()) {
            said.push(cstat(format!("Merging stopped: {why}."), true));
        }
        match active.map(|l| (l, &l.step)) {
            Some((l, Step::Merging)) => said.push(cstat_busy(format!("Merging #{}…", l.pr.number))),
            Some((_, Step::Failed(e))) => said.push(cstat(super::prchip::not_merged(e), true)),
            Some((l, _)) => {
                let asked = again(if self.acts(cx).chain.contains(&d.id) { lines.iter().filter(|l| l.clean()).collect() } else { vec![l] });
                said.push(div().text_size(px(14.0)).line_height(px(20.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(AMBER)).child(asked).into_any_element());
            }
            None => {}
        }
        (out, said)
    }

    /// The answers the card offers as it stands, key 1 first.
    pub(super) fn card_answers(&mut self, d: &Decision, cx: &mut Context<Self>) -> Vec<Answer> {
        if d.kind == Kind::Merge && !d.prs.is_empty() {
            let lines = self.card_lines(d, cx);
            return merge_answers(&lines, self.merge_acts(d, cx));
        }
        if let Some(set) = self.set_of(d, cx) {
            return self.set_answers(&set, cx);
        }
        if d.kind == Kind::Blocked {
            return super::home::blocked_address(d).map(|a| Answer::new("Show it in Herdr", Press::Show(a)).pick(true)).into_iter().collect();
        }
        if not_whole(d, None) {
            return super::home::blocked_address(d).map(|a| Answer::new("Open the session", Press::Show(a)).pick(true)).into_iter().collect();
        }
        let mut order = shown_order(d);
        // (Where they stood when the card came up, whichever the tower would pick by now.)
        order.sort_by_key(|i| self.held_place(d, *i).unwrap_or(usize::MAX));
        order.into_iter().map(|i| Answer::new(&d.options[i].label, Press::Option(i)).pick(d.options[i].pick).why(&d.options[i].why)).collect()
    }

    /// A question set's answers on the question showing: the tower's three
    /// (its pick first) and the dialog's own that they don't cover; the
    /// dialog's own alone while the tower still works on its three.
    pub(super) fn set_answers(&mut self, set: &QuestionSet, cx: &gpui::App) -> Vec<Answer> {
        let t = self.step_of(set);
        let keys = self.ask_keys(set);
        let recs = set.recommendations.as_ref().and_then(|r| r.iter().find(|r| r.tab == t)).filter(|r| !r.options.is_empty() && only_in_session(set).is_none());
        let chosen = self.chosen(&set.id, t);
        let Some(tab) = set.tabs.get(t) else {
            // The review, or a set of one that is over.
            return keys.into_iter().map(|k| Answer::new(if k == Key::Submit { "Send" } else { "Change" }, Press::Ask(k.clone())).pick(k == Key::Submit)).collect();
        };
        let late = self.late_pick(set, t, cx);
        let own = |i: usize| {
            let (label, why) = crate::questions::own_button(set, tab, i);
            Answer { pick: late.as_ref().is_some_and(|l| l.trim().eq_ignore_ascii_case(label.trim())), tick: tab.multi.then(|| matches!(&chosen, Choice::Opts(v) if v.contains(&i))), ..Answer::new(&label, Press::Ask(Key::Opt(i))).why(&why) }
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
            let (d2, press, ticks) = (d.clone(), a.press.clone(), a.tick.is_some());
            let row = !a.why.is_empty() || a.tick.is_some() || (a.pick && answers.len() > 1 && answers.iter().any(|x| !x.why.is_empty()));
            let el = v_flex()
                .id(SharedString::from(format!("answer-{}-{i}", d.id)))
                .debug_selector(|| format!("answer-{}-{i}", d.id))
                .relative()
                .child(marks_view(i, &self.in_view))
                .reach_filled(a.pick && !ticked)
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
                        .child(
                            // "tower's pick" beside a short answer, above a long one, which has the whole width.
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .flex_wrap_reverse()
                                .gap_x(px(8.0))
                                .child(div().flex_grow(1.0).max_w_full().font_weight(FontWeight::SEMIBOLD).child(a.label.clone()))
                                .when(a.pick && row && matches!(a.press, Press::Option(_) | Press::Ask(Key::Rec(_))), |el| el.child(div().flex_none().text_size(px(11.5)).child("tower’s pick"))),
                        ),
                )
                // Why, whole: it is what one goes by.
                .when(!a.why.is_empty(), |el| el.child(div().text_size(px(12.5)).line_height(px(17.0)).when(!a.pick || ticked, |el| el.text_color(g.muted)).child(a.why.clone())))
                ;
            // Never the second click of a double one, however late it is handled (macOS counts them by when they were made); ticks take each.
            let what = format!("{}\u{1e}{:?}", a.label, a.press);
            // Of a merge only the first click of a series: the second half of a double one never merges, though its first came too early.
            // (Only what gives the answer waits for the reading: never the way back, nor what asks once more.)
            let takes = match a.press {
                Press::Show(_) | Press::Ask(Key::Show | Key::Change | Key::Again) => Takes::Away,
                _ if ticks => Takes::Each,
                Press::Merge(MergeAct::GoAll(_) | MergeAct::Go(..)) => Takes::First,
                Press::Merge(_) => Takes::Asks,
                _ => Takes::Once,
            };
            let el = self.stands_for(takes, el, format!("answer-{}-{i}", d.id), (i < 9).then_some(i), what, cx, move |this, cx| this.press_answer(&d2, i, press.clone(), cx));
            if row {
                col = col.child(el.w_full());
            } else {
                shorts += 1;
                // (A long one wraps: it is never wider than the card.)
                short = short.child(el.flex_auto().max_w_full());
            }
        }
        col.when(shorts > 0, |c| c.child(short)).into_any_element()
    }

    /// Answer `i` of `d` was pressed, and the press counts (`still`): it is
    /// done, unless the card isn't what is drawn any more.
    pub(super) fn press_answer(&mut self, d: &Decision, i: usize, press: Press, cx: &mut Context<Self>) {
        if self.as_drawn(&d.id, cx) {
            self.do_press(d, press, cx);
        } else {
            self.not_sent(&format!("answer-{}-{i}", d.id).into(), No::Changed, cx);
        }
    }

    /// The open card `id` still offers what was drawn of it.
    pub(super) fn as_drawn(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(d) = self.decisions(cx).into_iter().find(|d| d.id == id && d.yours()) else { return false };
        let Some((d, news)) = self.as_held(&d, cx) else { return false };
        if news == super::held::News::Changed {
            return false;
        }
        let now = self.offer_of(&d, cx);
        self.shown_face.as_ref().is_some_and(|(drawn, _)| *drawn == now)
    }

    /// The open card as it is drawn.
    #[cfg(test)]
    pub(super) fn drawn_card(&mut self, cx: &mut Context<Self>) -> Option<Decision> {
        let id = self.shown_open.clone()?;
        let live = self.decisions(cx).into_iter().find(|d| d.id == id)?;
        Some(self.as_held(&live, cx).map_or(live, |(d, _)| d))
    }

    /// `offer_face` of `d` as it is now.
    pub(super) fn offer_of(&mut self, d: &Decision, cx: &mut Context<Self>) -> String {
        let set = if d.kind == Kind::Merge { None } else { self.set_of(d, cx) };
        let (step, asks) = set.map_or((0, String::new()), |s| {
            let step = self.step_of(&s);
            (step, s.tabs.get(step).map(|t| t.question.clone()).unwrap_or_default())
        });
        let lines = if d.kind == Kind::Merge { self.card_lines(d, cx) } else { vec![] };
        let answers = self.card_answers(d, cx);
        format!("{}|{asks}", offer_face(d, step, &lines, &answers))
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
                let body = self.signed(json!({ "choice": o.place.unwrap_or(i), "label": label }));
                self.leave(&d.id, label, rule, model::Send::Answer { target: d.id.clone(), body }, cx);
            }
            Press::Ask(key) => {
                if let Some(set) = self.set_of(d, cx) {
                    self.ask_key(&set, key, cx);
                }
            }
            Press::Merge(MergeAct::GoAll(keys)) => self.leave_merge(d, keys, false, cx),
            Press::Merge(MergeAct::Go(key, anyway)) => self.leave_merge(d, vec![key], anyway, cx),
            Press::Merge(act) => self.merge_act(d, act, cx),
            Press::Resolve(key) => self.resolve_conflicts(&key, cx),
            Press::Show(a) => self.show_in_herdr(&a, cx),
        }
    }

    fn leave_merge(&mut self, d: &Decision, keys: Vec<String>, anyway: bool, cx: &mut Context<Self>) {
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
        let send = merge_send(&d.id, &self.card_lines(d, cx), keys, anyway);
        self.leave(&d.id, said, None, send, cx);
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
        let there_only = set.map_or(not_whole(d, None), |(s, _)| only_in_session(s).is_some());
        let (id, tab) = match set {
            Some((s, t)) => (s.id.clone(), t),
            None => (d.id.clone(), 0),
        };
        let merge = d.kind == Kind::Merge;
        // Where words can be typed at all.
        let words = match set {
            Some((s, t)) => s.status != "failed" && !there_only && t < s.tabs.len() && !there(s, t) && !(unread(s, t) && s.tabs.len() > 1) && (s.tabs[t].allows_other || s.tabs[t].options.is_empty()),
            None => d.kind != Kind::Blocked && !there_only,
        };
        let field = self.asks.other_open(&id, tab).filter(|_| words);
        let mut out: Vec<AnyElement> = vec![];
        let more = {
            let key = format!("text:{}", d.id);
            div()
                .id(SharedString::from(format!("details-{}", d.id)))
                .debug_selector(|| format!("details-{}", d.id))
                .reach()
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
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_body(&key, cx)))
        };
        if let Some(field) = field {
            let (id2, d2, s2) = (id.clone(), d.clone(), set.map(|(s, t)| (s.clone(), t)));
            let shows = self.comes_into_view(format!("words-{id}-{tab}"), cx);
            out.push(
                v_flex()
                    .relative()
                    .gap(px(8.0))
                    .child(shows)
                    .child(
                        h_flex().items_end().pl_2().pr_1().py_1().rounded(px(12.0)).bg(g.pill).map(look::edged).text_color(g.pill_text).child(
                            div().flex_1().min_w_0().child(Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(14.0)).text_color(g.pill_text)),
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
                        ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(6.0))
                            .items_center()
                            .child(self.sends_words(mbtn(format!("send-{id}"), if merge { "Ask for it" } else { "Send" }, false, None), format!("send-{id}"), cx, move |this, cx| match &s2 {
                                _ if !this.as_drawn(&d2.id, cx) => this.not_sent(&format!("send-{}", d2.id).into(), No::Changed, cx),
                                Some((set, t)) => this.commit_words(set, *t, cx),
                                None => this.answer_words(&d2.id, cx),
                            }))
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
        if let Some((s, t)) = set.filter(|(s, t)| s.tabs.len() > 1 && *t > 0 && !there_only) {
            let id2 = s.id.clone();
            row = row.child(mbtn(format!("back-{id}"), "Back", false, None).on_click(cx.listener(move |this, _, _, cx| this.turn_to(&id2, t - 1, cx))));
        }
        if let Some((s, t)) = set.filter(|(s, t)| s.tabs.len() > 1 && *t < s.tabs.len() && there(s, *t) && !there_only) {
            let s = s.clone();
            row = row.child(self.stands(mbtn(format!("next-{id}"), "Next", false, None), format!("next-{id}"), None, "Next", cx, move |this, cx| this.commit(&s, t, cx)));
        }
        // Ticks go together, once there are some.
        if let Some((s, t)) = set.filter(|_| answers.iter().any(|a| a.tick == Some(true))) {
            let (n, last) = (answers.iter().filter(|a| a.tick == Some(true)).count(), t + 1 >= s.tabs.len());
            let (s, d2) = (s.clone(), d.clone());
            let what = format!("{} {n} ticked", if last { "Send" } else { "Next, with" });
            let el = div()
                    .id(SharedString::from(format!("ticks-{id}")))
                    .debug_selector(|| format!("ticks-{id}"))
                    .reach_filled(true)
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
                    .child(what);
            out.push(
                self.stands(el, format!("ticks-{id}"), None, if last { "Send" } else { "Next" }, cx, move |this, cx| {
                    if this.as_drawn(&d2.id, cx) {
                        this.commit(&s, t, cx);
                    } else {
                        this.not_sent(&format!("ticks-{}", d2.id).into(), No::Changed, cx);
                    }
                })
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
                    .debug_selector(|| format!("other-{id}"))
                    .reach_filled(true)
                    .flex_1()
                    .min_w(px(120.0))
                    .h(px(34.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .rounded(px(12.0))
                    .bg(g.pill)
                    .map(look::edged)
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
        if d.kind == Kind::Permission {
            out.extend(command_of(d, set).into_iter().map(|(words, how)| how.draw(&words)));
            return out;
        }
        let whole = whole_of(d, set.map(|s| s.detail.as_str()).filter(|t| !t.trim().is_empty()).unwrap_or(&d.detail)).to_string();
        let text = as_it_came(d, &whole).into_iter().chain(Some(whole.as_str()).filter(|t| !t.is_empty())).collect::<Vec<_>>().join("\n\n");
        if !text.is_empty() {
            out.push(markdown(&format!("text:{}", d.id), &text));
        }
        out
    }

    /// Every answer of a set, each one tap from changing it; and that in words.
    fn review_rows(&mut self, set: &QuestionSet, cx: &mut Context<Self>) -> (String, AnyElement) {
        let g = glass();
        let mut words = String::new();
        let mut rows = v_flex().gap(px(6.0));
        for (t, tab) in set.tabs.iter().enumerate() {
            let answer = if there(set, t) { Some(answered_there_line(tab)) } else { self.answer_summary(set, t, cx) };
            let asked = plain(if tab.question.is_empty() { &tab.title } else { &tab.question });
            words.push_str(&format!("{asked}\n{answer:?}\n"));
            let id = set.id.clone();
            rows = rows.child(
                v_flex()
                    .id(SharedString::from(format!("answer-{}-{t}", set.id)))
                    .reach()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(12.0))
                    .bg(rgba(SOFT))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(LINE)))
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .child(div().text_color(g.muted).child(asked))
                    .child(match answer {
                        Some(a) => div().font_weight(FontWeight::SEMIBOLD).child(a),
                        None => div().font_weight(FontWeight::SEMIBOLD).text_color(rgb(ROSE)).child("Not answered yet"),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.turn_to(&id, t, cx))),
            );
        }
        (words, rows.into_any_element())
    }

    /// The queue: the card showing, and the rest a line each. `here`: the
    /// view is the space's own, which needs no naming on each.
    pub(super) fn cards(&mut self, queue: &[Decision], here: bool, empty: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = glass();
        let now = history::now_ms();
        let over = self.just_over(queue, cx);
        let focus = self.tower.read(cx).deck.at(queue);
        let open = model::open_card(queue, focus.as_deref()).filter(|_| over.is_none()).cloned();
        if let Some(d) = &open {
            // It stays until it is answered or left, whatever comes in.
            self.tower.update(cx, |t, _| t.deck.shows(&d.id));
        }
        let open = self.holds(open, cx);
        self.shown_open = open.as_ref().map(|d| d.id.clone());
        self.shown_in = self.still.frame();
        self.shown_queue = queue.iter().filter(|d| d.yours()).map(|d| d.id.clone()).collect();
        let face = open.as_ref().map(|d| self.offer_of(d, cx));
        self.in_view.borrow_mut().clear();
        if self.shown_face.as_ref().map(|(f, _)| f) != face.as_ref() {
            self.shown_face = face.map(|f| (f, std::time::Instant::now()));
        }
        let card = match (&open, over) {
            (_, Some(over)) => over,
            (Some(d), None) => self.decision_card_new(d, here, now, cx),
            _ if queue.iter().any(|d| d.state == Stage::Answering) => return self.on_its_way(queue, cx),
            _ if empty.is_empty() => return vec![],
            _ => return vec![super::home::empty_box(empty)],
        };
        // (Nothing that can come or go stands above it: `urgent_line` is in the line over the queue.)
        let mut items: Vec<AnyElement> = vec![self.spot(card)];
        items.extend(self.on_its_way(queue, cx));
        let rest: Vec<Decision> = queue.iter().filter(|x| x.yours() && open.as_ref().is_none_or(|d| x.id != d.id)).cloned().collect();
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
                        .debug_selector(|| format!("queue-{id}"))
                        .reach()
                        .w_full()
                        .px(px(14.0))
                        .py(px(8.0))
                        .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                        .when(i == 0, |el| el.rounded_t(px(14.0)))
                        .when(i + 1 == show, |el| el.rounded_b(px(14.0)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(CARD)))
                        .child(div().text_size(px(14.0)).line_height(px(19.0)).map(look::lines(2)).child(title))
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(g.muted)
                                .child(div().min_w_0().truncate().child(sub.join(" · ")))
                                .children(stake_word(r).map(|w| div().flex_none().text_color(rgb(ROSE)).child(w))),
                        )
                        .on_press(cx.listener(move |this, _, _, cx| this.pick_card(&id, cx))),
                );
            }
            items.push(rows.into_any_element());
            if rest.len() > 4 {
                items.push(self.more_line("queue:all", all, format!("Show all {}", rest.len()), cx));
            }
        }
        items
    }

    /// Something more urgent than the open card came into `queue`: said on
    /// the line that is always there, not put in the card's place, and no
    /// row of its own that would push the card down.
    pub(super) fn urgent_line(&self, queue: &[Decision], cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = history::now_ms();
        let open = model::open_card(queue, self.tower.read(cx).deck.at(queue).as_deref())?;
        // An answer of the user's that didn't go: its card is back behind this one.
        let failed = queue.iter().find(|x| x.yours() && x.id != open.id && self.tower.read(cx).deck.trouble(&x.id).is_some());
        let (word, colour) = if failed.is_some() { ("Didn’t go through", ROSE) } else { ("More urgent", AMBER) };
        let urgent = || queue.iter().find(|x| x.yours()).filter(|f| f.id != open.id && f.weight(now) > open.weight(now) && f.first_ms > open.first_ms);
        let first = failed.or_else(urgent)?;
        let (id, title) = (first.id.clone(), row_title(first, &self.card_lines(first, cx)));
        Some(
            h_flex()
                .id("more-urgent")
                .debug_selector(|| "more-urgent".into())
                .reach()
                .w_full()
                .gap(px(7.0))
                .cursor_pointer()
                .text_size(px(13.0))
                .line_height(px(20.0))
                .hover(|s| s.opacity(0.8))
                .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(colour)).child(word))
                .child(div().flex_1().min_w_0().truncate().text_color(glass().text).child(title))
                .on_click(cx.listener(move |this, _, _, cx| this.pick_card(&id, cx)))
                .into_any_element(),
        )
    }

    /// The card with what belongs around it: why it is back from hold, its links, and Hold's field.
    fn decision_card_new(&mut self, d: &Decision, here: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let card = self.card(d, here, now, cx);
        let back = Panel::back_line(d, self.acts(cx).bodies.contains(&format!("text:{}", d.id)));
        let strip = self.hold_strip(d, cx);
        let words = [d.title.as_str(), d.detail.as_str(), d.why.as_str()].join("\n");
        let links = super::talk::link_chips(&format!("card-{}", d.id), &words, d.sessions.first().map(|s| s.address.as_str())).map(|c| div().px(px(4.0)).child(c));
        v_flex().w_full().gap(px(8.0)).children(back.map(|b| div().px(px(4.0)).child(b))).child(card).children(links).children(strip).into_any_element()
    }

    /// Shows the rest of a card, or less of it (`Acts::bodies`).
    pub(super) fn toggle_body(&mut self, key: &str, cx: &mut Context<Self>) {
        self.act(cx, |a| if !a.bodies.remove(key) { a.bodies.insert(key.to_string()); });
        cx.notify();
    }

    /// The same for the card showing. False: there is none.
    pub(super) fn toggle_details(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.shown_open.clone() else { return false };
        self.toggle_body(&format!("text:{id}"), cx);
        true
    }

    /// Picked from the rest: it is the card showing, at once.
    pub(super) fn pick_card(&mut self, id: &str, cx: &mut Context<Self>) {
        self.day.to_top();
        self.pick(id, cx);
    }

    /// The user's answers that wait for their session's turn to end, without
    /// those being taken back. `space`: that one's only.
    pub(super) fn waits_for_turn(&self, space: Option<&str>, cx: &App) -> Vec<model::WaitingAnswer> {
        let t = self.tower.read(cx);
        let leaving = t.deck.leaving_ids();
        let mut all = model::waiting_answers(t.state.as_ref().unwrap_or(&serde_json::Value::Null), space);
        all.retain(|w| !leaving.contains(w.target()) && self.taking_back.get(w.target()) != Some(&w.at_ms));
        all
    }

    /// "1 answer waits": said where it always shows (`Panel::glance`), as
    /// their lines are under the queue.
    pub(super) fn waits_words(&self, cx: &App) -> Option<String> {
        match self.waits_for_turn(None, cx).len() {
            0 => None,
            1 => Some("1 answer waits".into()),
            n => Some(format!("{n} answers wait")),
        }
    }

    /// The user's answers that wait for their session's turn to end: a line
    /// each with Undo, for as long as they wait. `space`: that one's only.
    /// (Below the queue: they come and go by themselves, and above it that
    /// would move the cards under a tap. No spinner: it may be an hour, and
    /// one that turns draws the whole window again and again.)
    pub(super) fn answers_waiting(&mut self, space: Option<&str>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let waits = self.waits_for_turn(space, cx);
        if waits.is_empty() {
            return None;
        }
        let mut lines = v_flex().id("answers-waiting").w_full().gap(px(8.0)).when(space.is_none(), |el| el.anchor_scroll(Some(self.day.answers.clone())));
        for w in waits {
            let (id, at, line) = (w.target().to_string(), w.at_ms, w.line());
            let whole = line.clone();
            let undo = format!("undo-{id}");
            // One may go in, or be taken back, and the next one's Undo stands there: that press isn't for it.
            let button = self.stands_for(Takes::Beside, mbtn(undo.clone(), "Undo", false, None), undo, None, "Undo", cx, move |this, cx| this.pull_answer(&id, at, cx));
            lines = lines.child(
                h_flex()
                    .w_full()
                    .px(px(4.0))
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!("waits-{}", w.target())))
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.0))
                            .line_height(px(18.0))
                            .text_color(glass().muted)
                            .map(look::lines(2))
                            .text_ellipsis()
                            .child(line)
                            .tooltip(move |window, cx| {
                                // (Its plain text is one line, which the window's edge cuts.)
                                let whole = whole.clone();
                                gpui_kit::component::tooltip::Tooltip::element(move |_, _| div().max_w(px(300.0)).py(px(3.0)).child(whole.clone())).build(window, cx)
                            }),
                    )
                    .child(button),
            );
        }
        Some(lines.into_any_element())
    }

    /// Answers that still go in (their session is busy): a line each, no
    /// card. (One that waits for a turn to end has its own: `answers_waiting`.)
    fn on_its_way(&mut self, queue: &[Decision], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.tower.read(cx);
        let leaving = t.deck.leaving_ids();
        let waiting = model::waiting_answers(t.state.as_ref().unwrap_or(&serde_json::Value::Null), None);
        let list: Vec<&Decision> = queue.iter().filter(|d| d.state == Stage::Answering && !leaving.contains(&d.id) && !waiting.iter().any(|w| w.target() == d.id)).collect();
        list.into_iter()
            .map(|d| {
                // The tower merges it: how far it is, and a way to stop it.
                if let Some(r) = self.run_of(d, cx).filter(|r| !r.over) {
                    let now = r.links.iter().find(|(_, l)| l != "merged" && !l.starts_with("passed over")).or(r.links.last());
                    let line = now.map(|(k, l)| format!("Merging #{}: {l}", k.rsplit('#').next().unwrap_or(""))).unwrap_or_else(|| "Merging…".into());
                    let (d2, id, stop) = (d.clone(), r.id.clone(), SharedString::from(format!("stop-{}", r.id)));
                    return h_flex()
                        .w_full()
                        .px(px(4.0))
                        .gap(px(8.0))
                        .items_center()
                        .child(div().flex_1().min_w_0().child(cstat_busy(line)))
                        .child(self.stands_for(Takes::Beside, mbtn(stop.clone(), "Stop", false, None), stop, None, "Stop", cx, move |this, cx| this.merge_act(&d2, MergeAct::Stop(id.clone()), cx)))
                        .into_any_element();
                }
                if d.kind == Kind::Merge {
                    return div().px(px(4.0)).child(cstat_busy(format!("Merging: {}…", row_title(d, &self.card_lines(d, cx)).trim_start_matches("Merge: ")))).into_any_element();
                }
                let to = super::home::whereabouts(d);
                div().px(px(4.0)).child(cstat_busy(format!("Your answer goes in{}: {}", if to.is_empty() { String::new() } else { format!(" ({to})") }, plain(d.headline())))).into_any_element()
            })
            .collect()
    }

    /// Undo on an answer that waits for its session: the daemon takes it
    /// back, and its card is open again, the one showing (as after Undo on
    /// the last answer). A refusal (it went in) says so above the input.
    pub(super) fn pull_answer(&mut self, id: &str, at_ms: u64, cx: &mut Context<Self>) {
        if self.taking_back.insert(id.to_string(), at_ms) == Some(at_ms) {
            return;
        }
        self.tower.update(cx, |t, _| t.deck.opens(id));
        let (id, id2) = (id.to_string(), id.to_string());
        let task = cx.background_executor().spawn(async move { crate::protocol::send(&crate::protocol::Request::TakeBack { id: id2, said: String::new(), why: String::new(), by: "mac".into(), from: None }) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                let why = match r {
                    Ok(r) if r.ok => {
                        // (They may be at another card by now: that one stays, and the view with it.)
                        let opens = this.tower.update(cx, |t, cx| {
                            cx.notify();
                            t.deck.taken_back(&id, history::now_ms())
                        });
                        if opens {
                            this.day.to_top();
                        }
                        return;
                    }
                    Ok(r) => r.error.unwrap_or_else(|| "It couldn't be taken back.".into()),
                    Err(e) => format!("It couldn't be taken back: {e:#}"),
                };
                this.taking_back.remove(&id);
                this.tower.update(cx, |t, _| t.deck.not_back(&id));
                this.status = Some((false, why));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
                .id(SharedString::from(id.clone()))
                .debug_selector(|| id.clone())
                .reach()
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
                .when(l.open(now), |el| el.child(small(format!("take-back-{id}"), "Undo").on_press(cx.listener(move |this, _, _, cx| this.undo_answer(&id, cx)))))
                .children(l.rule.clone().map(|offer| {
                    small(format!("rule-{id2}"), "Always")
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Make this answer a rule: the tower gives it by itself from now on").build(window, cx))
                        .on_press(cx.listener(move |this, _, _, cx| this.make_rule(&id2, offer.clone(), cx)))
                }))
                .into_any_element(),
        )
    }

    /// Undo on the last answer: nothing is sent, and its card is back.
    pub(super) fn undo_answer(&mut self, id: &str, cx: &mut Context<Self>) {
        // (Its card comes at once, whatever is being said in the place.)
        self.over = None;
        self.tower.update(cx, |t, cx| {
            if t.deck.take_back(id) {
                t.acts.sent.remove(id);
            }
            cx.notify();
        });
        cx.notify();
    }
}

/// What a card is about when nothing else says it: its summary; a text's
/// opening while there is none (all of it is under Details); nothing when
/// that is only the question again.
/// What can't be taken back is shown whole then: the command, not its first line.
fn summary_of(d: &Decision, text: &str) -> Option<String> {
    if !d.summary.trim().is_empty() {
        // (With what was asked first in it, the tower's words for that, or an answer's first words: word for word.)
        let first = !d.asked.is_empty() || !d.also.is_empty() || d.options.iter().any(|o| o.why.starts_with(crate::codes::WAS));
        return Some(if first { d.summary.trim().to_string() } else { plain(&d.summary) });
    }
    if for_good(d) {
        let whole = whole_of(d, text);
        // (Its headline can be shorter than what was asked.)
        let said = whole.is_empty() || crate::decisions::normalise(whole) == crate::decisions::normalise(&title_of(d));
        return (!said).then(|| if d.kind == Kind::Permission { whole.to_string() } else { whole.lines().map(crate::describe::plain).collect::<Vec<_>>().join("\n") });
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

/// The whole of what `d` is about: its message or command, `text` when that has no more of it.
fn whole_of<'a>(d: &'a Decision, text: &'a str) -> &'a str {
    let (full, text) = (d.full.trim(), text.trim());
    if full.chars().count() > text.chars().count() { full } else { text }
}

/// How a part of what a session wants to run is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    /// As it is typed.
    Command,
    /// What its prompt says besides.
    Words,
    /// That it isn't all there.
    Gap,
}

impl Part {
    fn draw(self, words: &str) -> AnyElement {
        match self {
            Part::Command => verbatim(words.to_string()),
            Part::Words => about(words),
            Part::Gap => cstat(words.to_string(), true),
        }
    }
}

/// Not all of what `d`'s session wants to run is known here: it is answered there, with nothing to press on the card.
fn not_whole(d: &Decision, set: Option<&QuestionSet>) -> bool {
    // (Without its question set there is the tower's text of it, which ends somewhere.)
    let ends = |t: &str| t.ends_with('…') && t.chars().count() + 40 > crate::decisions::READ;
    d.kind == Kind::Permission && set.map_or_else(|| d.why == crate::questions::UNREAD || ends(whole_of(d, &d.detail)), |s| only_in_session(s).is_some())
}

/// What a session wants to run, for its card and its Details: the whole command, as the session's transcript has it, and
/// what its prompt says besides. The prompt's screen may have its end only; when nothing else is known, that is said.
fn command_of(d: &Decision, set: Option<&QuestionSet>) -> Vec<(String, Part)> {
    let (mut out, part) = (vec![], not_whole(d, set));
    if let Some(set) = set.filter(|s| !part && !s.command.trim().is_empty()) {
        out.push((set.command.trim_end().to_string(), Part::Command));
        out.push((crate::calls::beside(&set.detail, &set.command), Part::Words));
    } else {
        let whole = whole_of(d, set.map(|s| s.detail.as_str()).filter(|t| !t.trim().is_empty()).unwrap_or(&d.detail));
        out.push((whole.to_string(), Part::Command));
        if part {
            out.push((NOT_ALL.into(), Part::Gap));
        }
    }
    out.retain(|(words, _)| !words.trim().is_empty());
    out
}

/// Puts into `out` what `d` is about, `text` when nothing says it shorter. A command that can't be taken back is always
/// there itself, as it is typed: under its summary, or alone while it has none. So is one of which only a part is known.
fn says_about(out: &mut Text, d: &Decision, set: Option<&QuestionSet>, text: &str) {
    let command = d.kind == Kind::Permission && (for_good(d) || not_whole(d, set));
    let text = set.map(|s| s.command.as_str()).filter(|c| !c.trim().is_empty()).unwrap_or(text);
    if let Some(words) = summary_of(d, text).filter(|_| !command || !d.summary.trim().is_empty()) {
        out.says(&words, about);
    }
    if command {
        for (words, how) in command_of(d, set).into_iter().filter(|(words, _)| words.trim() != title_of(d).trim()) {
            out.says(&words, |w| how.draw(w));
        }
    }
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

    /// What a yes would delete is on the card with its numbers, and so is what was asked first.
    #[test]
    fn first_words_and_a_delete_are_shown_as_they_are() {
        let d = |v: serde_json::Value| serde_json::from_value::<Decision>(v).unwrap();
        let ask = serde_json::json!({ "kind": "question", "title": "Delete the tables (f20, f31)?", "does": ["delete"], "summary": "Nobody reads them (f20)." });
        assert_eq!((title_of(&d(ask.clone())), summary_of(&d(ask), "")), ("Delete the tables (f20, f31)?".into(), Some("Nobody reads them.".into())));
        // An older tower says nothing of it, and `unsure` is no delete.
        for does in [serde_json::json!(null), serde_json::json!(["unsure"])] {
            assert_eq!(title_of(&d(serde_json::json!({ "kind": "question", "title": "Ship the ranker (s5 p2)?", "does": does }))), "Ship the ranker?");
        }
        let first = serde_json::json!({ "kind": "question", "title": "Put the lists aside?", "asked": "Put it aside (f20, f31)?", "summary": "As asked: Put it aside (f20, f31)?\nNobody reads them." });
        assert_eq!(summary_of(&d(first), "").unwrap(), "As asked: Put it aside (f20, f31)?\nNobody reads them.");
        let towers = serde_json::json!({ "kind": "question", "title": "Delete (d) now?", "also": "Delete the old lists (f20, f31)?", "does": ["delete"], "summary": "In the tower's words: Delete the old lists (f20, f31)?\nNobody reads them." });
        assert_eq!((title_of(&d(towers.clone())), summary_of(&d(towers), "").unwrap()), ("Delete (d) now?".into(), "In the tower's words: Delete the old lists (f20, f31)?\nNobody reads them.".into()));
        let answer = serde_json::json!({ "kind": "question", "title": "Which?", "summary": "\"The lists\" was first called: Take (f20)", "options": [{ "label": "The lists", "why": "First called: Take (f20)", "pick": true }] });
        assert_eq!(summary_of(&d(answer), "").unwrap(), "\"The lists\" was first called: Take (f20)");
        // Cut, with the whole right under it: the headline stays short. Without, it is the whole.
        let cut = serde_json::json!({ "kind": "question", "title": "Shall I delete the old…", "title_full": "Shall I delete the old lists?", "asked": "Shall I delete the old lists?", "full": "All of it." });
        assert_eq!((d(cut.clone()).headline(), d(cut).unshown()), ("Shall I delete the old…", Some(("", "All of it."))));
        assert_eq!(d(serde_json::json!({ "kind": "question", "title": "Shall I delete the old…", "title_full": "Shall I delete the old lists?" })).headline(), "Shall I delete the old lists?");
    }

    /// A command comes from the session's transcript, not from the screen of its prompt; when only that is known and it
    /// isn't all there, its card says so.
    #[test]
    fn a_command_is_whole_or_says_that_it_isnt() {
        let d = |full: &str, unread: bool| serde_json::from_value::<Decision>(serde_json::json!({ "kind": "permission", "title": "Clear the lists?", "why": if unread { crate::questions::UNREAD } else { "it deletes data for good" }, "detail": "│ rm -rf 2021", "full": full, "cut": true })).unwrap();
        let set = |command: &str, cut: bool| serde_json::from_value::<QuestionSet>(serde_json::json!({ "id": "q1", "session": "t5", "kind": "claude-permission", "detail": "│ rm -rf 2021 2022 2023 2024\n⚠ This removes folders for good", "command": command, "cut": cut })).unwrap();
        let of = |d: &Decision, s: Option<&QuestionSet>| command_of(d, s).into_iter().map(|(w, how)| (how, w)).collect::<Vec<_>>();
        let command = "cd lists\nrm -rf 2019 2020\nrm -rf 2021 2022 2023 2024";
        let known = [(Part::Command, command.to_string()), (Part::Words, "⚠ This removes folders for good".to_string())];
        assert_eq!(of(&d("", false), Some(&set(command, true))), known);
        // Only the screen is known, and its start is gone.
        let screen = set("", true);
        assert_eq!(of(&d("", true), Some(&screen)), [(Part::Command, screen.detail.clone()), (Part::Gap, NOT_ALL.to_string())]);
        assert_eq!(of(&d("", false), Some(&set("", false))), [(Part::Command, screen.detail.clone())]);
        // The transcript has another command: what the screen shows counts.
        let other = QuestionSet { reason: crate::questions::UNREAD.into(), ..set("rm -rf photos", true) };
        assert_eq!(of(&d("", true), Some(&other)), [(Part::Command, screen.detail.clone()), (Part::Gap, NOT_ALL.to_string())]);
        assert_eq!(of(&d("", true), None), [(Part::Command, "│ rm -rf 2021".to_string()), (Part::Gap, NOT_ALL.to_string())]);
        // No set of its own: all the tower keeps of a longer one.
        let long = format!("{}…", "rm -rf lists; ".repeat(500).chars().take(crate::decisions::READ - 1).collect::<String>());
        assert_eq!(of(&d(&long, false), None), [(Part::Command, long.clone()), (Part::Gap, NOT_ALL.to_string())]);
        assert_eq!(of(&d("rm -rf lists and all that is in them…", false), None), [(Part::Command, "rm -rf lists and all that is in them…".to_string())]);
    }

    /// Without a summary a command that can't be taken back is there whole, and each planned test of a merge into production.
    #[test]
    fn what_cant_be_taken_back_is_shown_whole() {
        let command = "cd lists\nrm -rf 2019 2020\nrm -rf 2021 # the last of them, which nobody has opened since the shop moved to its new address in the spring of that year";
        let d = |why: &str| serde_json::from_value::<Decision>(serde_json::json!({ "kind": "permission", "title": "Clear the lists?", "why": why, "detail": command })).unwrap();
        assert_eq!(summary_of(&d("it deletes data for good"), command).as_deref(), Some(command));
        assert_eq!(summary_of(&d("design"), command).as_deref(), Some("cd lists"));
        // All of it, when the card itself has only a part.
        let mut part = d("it deletes data for good");
        (part.full, part.detail) = (command.into(), "cd lists".into());
        assert_eq!(summary_of(&part, "cd lists").as_deref(), Some(command));
        let check = |what: &str, status: &str| crate::prscore::Check { what: what.into(), status: status.into(), ..Default::default() };
        let minds = |base: &str, status: &str| {
            let mut l = line(57, base, "passing", Step::Idle);
            l.pr.validation = Some(crate::prscore::Validation { checks: vec![check("The page opens.", status), check("The list is empty", status)], ..Default::default() });
            pr_facts(&l).1.into_iter().map(|(_, w)| w).collect::<Vec<_>>()
        };
        assert_eq!(minds("main", "planned"), ["2 of 2 planned tests aren't done: The page opens; The list is empty"]);
        assert_eq!(minds("main", crate::prscore::FAILED), ["2 planned tests failed: The page opens; The list is empty"]);
        assert_eq!(minds("dev", "planned"), ["2 of 2 planned tests aren't done: The page opens., …"]);
        // One failed, and others are open: both are said there.
        let both = |base: &str| {
            let mut l = line(57, base, "passing", Step::Idle);
            l.pr.validation = Some(crate::prscore::Validation { checks: vec![check("The page opens", crate::prscore::FAILED), check("The list is empty", "planned"), check("The old page stays.", "planned")], ..Default::default() });
            pr_facts(&l).1.into_iter().map(|(_, w)| w).collect::<Vec<_>>()
        };
        assert_eq!(both("main"), ["A planned test failed: The page opens", "2 of 3 planned tests aren't done: The list is empty; The old page stays"]);
        assert_eq!(both("dev"), ["A planned test failed: The page opens"]);
    }

    /// What the headline leaves out of a question is said under Details.
    #[test]
    fn a_number_left_out_of_a_question_is_under_details() {
        let of = |more: serde_json::Value| {
            let mut d = serde_json::json!({ "kind": "question", "title": "Reset the counters (f20)?" });
            d.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            serde_json::from_value::<Decision>(d).unwrap()
        };
        let short = of(serde_json::json!({}));
        assert_eq!((title_of(&short), as_it_came(&short, "They count since May.")), ("Reset the counters?".into(), Some("Reset the counters (f20)?")));
        // Not twice, and not where the headline has all of it.
        assert_eq!(as_it_came(&short, "Reset the counters (f20)? They count since May."), None);
        assert_eq!(as_it_came(&of(serde_json::json!({ "does": ["delete"] })), ""), None);
        assert_eq!(as_it_came(&of(serde_json::json!({ "title": "Reset the counters?" })), ""), None);
        let long = of(serde_json::json!({ "title": "Reset them?", "title_full": "Shall I reset the counters?" }));
        assert_eq!((as_it_came(&long, ""), as_it_came(&Decision { asked: long.title_full.clone(), ..long.clone() }, "")), (Some("Shall I reset the counters?"), None));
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
        Line { key: pr.key(), gate: crate::prs::gate(&pr), pr, step, since: false }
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

    /// `line` whose check is read: it really failed.
    fn broken(number: u64, step: Step) -> Line {
        use crate::failed::{Came, Failed, tests::run};
        let mut l = line(number, "dev", "failing", step);
        l.pr.head_sha = "a1".into();
        l.pr.failed = Some(Failed { sha: "a1".into(), runs: Some(vec![run("lint", Came::Failed, "Run lint")]), ..Default::default() });
        l
    }

    #[test]
    fn a_failed_check_is_repaired_first_and_merging_past_it_is_never_suggested() {
        let all = |lines: &[Line]| offered(lines, false).iter().map(|a| (a.label.clone(), a.pick)).collect::<Vec<_>>();
        let told = |of: &[(&str, bool)]| of.iter().map(|(l, p)| (l.to_string(), *p)).collect::<Vec<_>>();
        assert_eq!(all(&[broken(1, Step::Idle)]), told(&[("Have it repaired", true), ("Merge into dev anyway…", false)]));
        // Pressed: the repair stays where it is, and the merge is still not what is suggested.
        assert_eq!(all(&[broken(1, Step::Confirm)]), told(&[("Have it repaired", true), ("Yes, merge into dev", false), ("Cancel", false)]));
        assert_eq!(all(&[broken(1, Step::Override)]), told(&[("Have it repaired", true), ("Yes, merge into dev", false), ("Cancel", false)]));
        // Two of them: each by its number, both before the merge.
        assert_eq!(all(&[broken(1, Step::Idle), broken(2, Step::Idle)]), told(&[("Have it repaired in #1", true), ("Have it repaired in #2", false), ("Merge into dev anyway…", false)]));
        // One that is ready comes first, and there is nothing to merge past.
        assert_eq!(all(&[line(1, "dev", "passing", Step::Idle), broken(2, Step::Idle)]), told(&[("Merge #1 into dev", true), ("Have it repaired in #2", false)]));
        // Not read yet, or it never ran: nothing to repair, and nothing is suggested.
        assert_eq!(all(&[line(1, "dev", "failing", Step::Confirm)]), told(&[("Yes, merge into dev", false), ("Cancel", false)]));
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

    /// Each reason the tower's rules give (`crate::questions::reason_of`) for a
    /// real command has a word on the card, Details closed.
    #[test]
    fn every_high_risk_reason_has_a_word_on_the_card() {
        for (command, word) in [
            ("git push --force origin main", "changes a shared branch"),
            ("git rebase -i main", "rewrites git history"),
            ("sudo launchctl list", "runs as root"),
            ("chown -R build out", "changes permissions"),
            ("pkill node", "kills processes"),
            ("git commit --no-verify -m wip", "skips the checks"),
            ("terraform apply", "touches infrastructure"),
            ("rm -rf build", "deletes"),
        ] {
            let why = crate::questions::reason_of(command, Some(command)).unwrap_or_else(|| panic!("{command}: no reason"));
            let d = Decision { kind: Kind::Permission, why: why.into(), title_full: format!("Allow Bash: {command}?"), detail: command.into(), ..Default::default() };
            assert_eq!(stake_word(&d), Some(word), "{command}: {why}");
        }
        assert_eq!(stake_word(&Decision { kind: Kind::Permission, why: crate::questions::RM_WARNED.into(), ..Default::default() }), Some("may delete files"));
        // Scored high for another reason: said too.
        let high = crate::scoring::Scores { risk: crate::scoring::Risk::High, ..Default::default() };
        assert_eq!(stake_word(&Decision { why: "it changes how the shop bills".into(), scores: Some(high), ..Default::default() }), Some("high risk"));
    }

    #[test]
    fn a_command_that_migrates_a_database_says_so() {
        let d = |command: &str| Decision { kind: Kind::Permission, why: "medium risk, confidence 0.60 is under 0.75".into(), title_full: format!("Allow Bash: {command}?"), detail: command.into(), ..Default::default() };
        for command in ["npm run db:migrate", "python manage.py migrate", "alembic upgrade head", "cd api && npx prisma migrate deploy", "bin/rails db:migrate", "npx knex migrate:latest", "supabase db push"] {
            assert_eq!(stake_word(&d(command)), Some("migrates a database"), "{command}");
        }
        for command in ["npx prisma migrate status", "npx knex migrate:make add_carts", "alembic history", "git commit -m 'migrate the cart'", "grep -rn migrate src", "npm test"] {
            assert_eq!(stake_word(&d(command)), None, "{command}");
        }
    }

    #[test]
    fn only_a_dev_branch_is_merged_into_at_one_press() {
        for base in ["dev", "develop", "development"] {
            let first = offered(&[line(1, base, "passing", Step::Idle)], false);
            assert!(matches!(first[0].press, Press::Merge(MergeAct::GoAll(_))), "{base}: {:?}", first[0].press);
        }
        for base in ["trunk", "stable", "release/1.4", "staging", "Main", ""] {
            let idle = [line(1, base, "passing", Step::Idle)];
            let first = offered(&idle, false);
            assert!(matches!(first[0].press, Press::Merge(MergeAct::Start(_))), "{base:?} merges at one press: {:?}", first[0].press);
            assert!(first[0].label.ends_with('…'));
        }
        // Asked, it says where to; the button never ends in "into".
        assert_eq!(again(vec![&line(1, "trunk", "passing", Step::Confirm)]), "This goes into trunk, not into a dev branch. Merge it?");
        assert_eq!(again(vec![&line(1, "", "passing", Step::Confirm)]), "The tower doesn't know which branch this goes into. Merge it?");
        assert_eq!(offered(&[line(1, "", "passing", Step::Confirm)], false)[0].label, "Yes, merge it");
    }

    fn at(mut l: Line, sha: &str) -> Line {
        l.pr.head_sha = sha.into();
        l
    }

    /// What `prs::merge` refuses another commit by ("It has new commits since you confirmed").
    #[test]
    fn one_pr_is_merged_at_the_commit_its_card_showed() {
        let lines = [at(line(1, "main", "passing", Step::Confirm), "a1"), at(line(2, "main", "failing", Step::Idle), "b1")];
        let one = |key: &str, sha: &str, number, anyway| model::Send::MergeOne { key: key.into(), repo: "acme/shop".into(), number, sha: sha.into(), base: "main".into(), anyway };
        assert_eq!(merge_send("d1", &lines, vec!["acme/shop#1".into()], false), one("acme/shop#1", "a1", 1, false));
        assert_eq!(merge_send("d1", &lines, vec!["acme/shop#2".into()], true), one("acme/shop#2", "b1", 2, true));
        // Several go in order, as they did.
        let both = vec!["acme/shop#1".to_string(), "acme/shop#2".to_string()];
        // With what the card showed of each of its PRs, one that isn't merged with them too.
        let lines = [lines[0].clone(), lines[1].clone(), at(line(3, "dev", "failing", Step::Idle), "c1")];
        let shown = [(1, "a1", "main"), (2, "b1", "main"), (3, "c1", "dev")].map(|(n, head, base)| (format!("acme/shop#{n}"), crate::merges::As { head: head.into(), base: base.into() })).into();
        assert_eq!(merge_send("d1", &lines, both.clone(), false), model::Send::Merge { card: "d1".into(), prs: both, shown });
        // A commit the tower doesn't know is not merged at all.
        let e = merge_send("d1", &[line(3, "dev", "passing", Step::Idle)], vec!["acme/shop#3".into()], false).go().unwrap_err();
        assert!(e.to_string().contains("hasn't looked at this pull request"), "{e}");
    }

    /// What a double click's second half is held against (`Panel::takes_click`).
    #[test]
    fn a_card_that_went_on_to_its_next_step_is_another_offer() {
        let d = Decision { id: "d1".into(), kind: Kind::Question, question_id: Some("q".into()), ..Default::default() };
        let yes_no = |tick: Option<bool>| -> Vec<Answer> { ["Yes", "No"].iter().enumerate().map(|(i, l)| Answer { tick, ..Answer::new(*l, Press::Ask(Key::Opt(i))) }).collect() };
        // The next of two questions, with the same answers in the same places.
        assert_ne!(offer_face(&d, 0, &[], &yes_no(None)), offer_face(&d, 1, &[], &yes_no(None)));
        // Ticks go on one after the other.
        assert_eq!(offer_face(&d, 0, &[], &yes_no(Some(false))), offer_face(&d, 0, &[], &yes_no(Some(true))));
        // A merge: asked once more, and a push meanwhile.
        let m = Decision { id: "d2".into(), kind: Kind::Merge, ..Default::default() };
        let face = |l: Line| offer_face(&m, 0, std::slice::from_ref(&l), &offered(std::slice::from_ref(&l), false));
        assert_ne!(face(line(1, "main", "passing", Step::Idle)), face(line(1, "main", "passing", Step::Confirm)));
        assert_ne!(face(line(1, "dev", "failing", Step::Idle)), face(line(1, "dev", "failing", Step::Confirm)));
        assert_ne!(face(at(line(1, "dev", "passing", Step::Idle), "a1")), face(at(line(1, "dev", "passing", Step::Idle), "a2")));
        assert_eq!(face(at(line(1, "dev", "passing", Step::Idle), "a1")), face(at(line(1, "dev", "passing", Step::Idle), "a1")));
    }

    #[test]
    fn what_to_mind_in_a_pr_folded_away_is_said_over_the_button() {
        let mut lines: Vec<Line> = (1..=5).map(|n| line(n, "dev", "passing", Step::Idle)).collect();
        assert!(folded_minds(&lines, shown_lines(&lines, false)).is_empty());
        lines[4].pr.score = Some(crate::prscore::Score { needs_review: true, line: "Needs review: a database migration (db/0042_orders.sql).".into(), flags: vec!["migration".into()], ..Default::default() });
        let minds = folded_minds(&lines, shown_lines(&lines, false));
        assert_eq!(minds.iter().map(|l| l.pr.number).collect::<Vec<_>>(), [5]);
        assert!(pr_facts(minds[0]).1[0].1.contains("migration"));
        // One the button leaves out isn't merged: under Details it is enough.
        lines[3].pr.draft = true;
        lines[3].gate = crate::prs::gate(&lines[3].pr);
        assert_eq!(folded_minds(&lines, 3).len(), 1);
        assert!(folded_minds(&lines, shown_lines(&lines, true)).is_empty(), "Details open: all of them show");
    }

    /// A scrolled view with two answers in it, as the panel's.
    struct Scrolled {
        ui: super::super::day::DayUi,
        seen: InView,
    }

    impl gpui::Render for Scrolled {
        fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
            self.seen.borrow_mut().clear();
            let answer = |i| div().relative().flex_none().w_full().h(px(40.0)).child(marks_view(i, &self.seen));
            div().size_full().child(
                div().id("scrolled").h(px(200.0)).w(px(300.0)).overflow_y_scroll().track_scroll(&self.ui.scroll).child(
                    v_flex().w_full().child(answer(0)).child(div().flex_none().h(px(145.0))).child(answer(1)).child(div().flex_none().h(px(1000.0))),
                ),
            )
        }
    }

    #[gpui::test]
    fn a_number_key_answers_only_what_is_in_view(cx: &mut gpui::TestAppContext) {
        let (root, cx) = cx.add_window_view(|_, _| Scrolled { ui: Default::default(), seen: Default::default() });
        let look = |cx: &mut gpui::VisualTestContext| {
            root.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| drop(window.draw(cx)));
            let mut seen: Vec<usize> = root.read_with(cx, |r, _| r.seen.borrow().iter().copied().collect());
            seen.sort();
            seen
        };
        assert_eq!(look(cx), [0], "the second has only 15 of its 40 points in view");
        root.read_with(cx, |r, _| r.ui.scroll.set_offset(gpui::point(px(0.0), px(-30.0))));
        assert_eq!(look(cx), [1], "a little down: the first is nearly gone");
        root.read_with(cx, |r, _| r.ui.scroll.set_offset(gpui::point(px(0.0), px(-600.0))));
        assert!(look(cx).is_empty(), "scrolled away: no key answers");
        // A card picked from the list is scrolled to.
        root.read_with(cx, |r, _| r.ui.to_top());
        assert_eq!(look(cx), [0]);
    }
}
