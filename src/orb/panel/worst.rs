//! A line that stands for several things takes the words and the colour of
//! the worst of them: what waits for the user or can't go on by itself is
//! never behind a grey line that sounds as if all were well.
//!
//! The first screen's and a space's folded lines are made here, each from
//! what it folds away. The worst comes first, in its colour, then the rest.

use std::collections::BTreeMap;

use super::card::Tone;
use super::talk::Pending;
use crate::orb::model::{BugLine, PlanView, Request};
use crate::prs::Pr;

/// Words, and how they stand.
pub(super) type Said = (Tone, String);

fn bad(text: String) -> Said {
    (Tone::Bad, text)
}

fn mind(text: String) -> Said {
    (Tone::Mind, text)
}

fn plain(text: String) -> Said {
    (Tone::Plain, text)
}

/// `1 bug`, `3 bugs`.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `parts` in one line under the name `what` (may be empty): the worst
/// first, the others in their order; the line has the worst one's tone.
pub(super) fn line(what: &str, mut parts: Vec<Said>) -> Said {
    parts.sort_by_key(|(t, _)| match t {
        Tone::Bad => 0,
        Tone::Mind => 1,
        Tone::Good | Tone::Plain => 2,
    });
    let tone = parts.first().map_or(Tone::Plain, |(t, _)| if *t == Tone::Good { Tone::Plain } else { *t });
    let words: Vec<&str> = Some(what).into_iter().filter(|w| !w.is_empty()).chain(parts.iter().map(|(_, w)| w.as_str())).collect();
    (tone, words.join(" · "))
}

/// What waits to go to a session. One that is parked never goes by itself.
pub(super) fn sends(pending: &[Pending]) -> Said {
    let parked = pending.iter().filter(|p| p.parked).count();
    let held = pending.iter().filter(|p| p.warn && !p.parked).count();
    let rest = pending.len() - parked - held;
    let mut parts = vec![];
    if parked > 0 {
        parts.push(mind(count(parked, "message won't go on its own", "messages won't go on their own")));
    }
    if held > 0 {
        parts.push(mind(format!("{} held back", count(held, "message is", "messages are"))));
    }
    if rest > 0 {
        parts.push(plain(match (parts.is_empty(), rest) {
            (true, 1) => "1 message waits for a busy session".into(),
            (true, n) => format!("{n} messages wait for busy sessions"),
            (false, 1) => "1 more waits for a busy session".into(),
            (false, n) => format!("{n} more wait for busy sessions"),
        }));
    }
    line("", parts)
}

/// The bugs in line for a space. One whose space didn't open too many times
/// is skipped until the user presses First.
pub(super) fn bugs(l: &BugLine) -> Said {
    let stuck = l.queued.iter().filter(|q| q.stuck).count();
    let rest = l.queued.len() - stuck;
    let mut parts = vec![];
    if stuck > 0 {
        parts.push(mind(if stuck == 1 { "1 bug waits for you: its space didn't open".into() } else { format!("{stuck} bugs wait for you: their spaces didn't open") }));
    }
    match (l.paused, rest) {
        (true, 0) => parts.push(plain("the bug queue is paused".into())),
        (true, n) => parts.push(plain(format!("{} in line, paused", if stuck > 0 { format!("{n} more") } else { count(n, "bug", "bugs") }))),
        (false, 0) => {}
        (false, 1) => parts.push(plain(if stuck > 0 { "1 more waits for a space of its own" } else { "1 bug waits for a space of its own" }.into())),
        (false, n) => parts.push(plain(format!("{n} {} for spaces of their own", if stuck > 0 { "more wait" } else { "bugs wait" }))),
    }
    let (tone, words) = line("", parts);
    (tone, words.strip_prefix("the bug queue").map(|r| format!("The bug queue{r}")).unwrap_or(words))
}

/// The plan a space was launched with, while it is live.
pub(super) fn plan(p: &PlanView) -> Said {
    let mut parts = vec![];
    let failing: Vec<String> = p.stages.iter().enumerate().filter(|(_, s)| s.state == "failing").map(|(i, _)| (i + 1).to_string()).collect();
    match failing.as_slice() {
        [] => {}
        [one] => parts.push(bad(format!("stage {one} is failing"))),
        many => parts.push(bad(format!("stages {} are failing", many.join(", ")))),
    }
    for r in p.revisions.iter().filter(|r| r.status == "proposed") {
        parts.push(mind(format!("revision {} waits for your word", r.n)));
    }
    let found = p.findings.iter().filter(|f| f.revision.is_none()).count();
    if found > 0 {
        parts.push(mind(format!("{} for the plan's revision", count(found, "finding waits", "findings wait"))));
    }
    parts.push(plain(super::launch::stages_head(p)));
    line("Plan", parts)
}

/// The open pull requests of `space` (all of them, reviewed or not), and
/// `track`: where its changes stand is under the line too.
pub(super) fn prs(space: &str, prs: &BTreeMap<String, Pr>, track: bool) -> Said {
    let open: Vec<&Pr> = of_space(space, prs);
    let n = |f: &dyn Fn(&Pr) -> bool| open.iter().filter(|p| f(p)).count();
    let review = |p: &Pr, status: &str| p.review.as_ref().is_some_and(|r| r.status == status);
    let back = |p: &Pr| crate::fixes::trouble(p).is_some() && p.fix.as_ref().is_some_and(|f| f.back.is_some());
    let fixing = |p: &Pr| crate::fixes::trouble(p).is_some() && p.fix.as_ref().is_some_and(|f| f.back.is_none());
    let mut parts = vec![];
    let mut say = |n: usize, tone: Tone, one: &str, many: &str| {
        if n > 0 {
            parts.push((tone, count(n, one, many)));
        }
    };
    say(n(&|p| review(p, "stuck")), Tone::Bad, "review stuck, yours to decide", "reviews stuck, yours to decide");
    say(n(&back), Tone::Bad, "not fixed by its session, yours to look at", "not fixed by their sessions, yours to look at");
    say(n(&|p| p.checks.state == "failing"), Tone::Bad, "with failing checks", "with failing checks");
    say(n(&|p| review(p, "ended")), Tone::Mind, "review ended without agreement", "reviews ended without agreement");
    say(n(&|p| p.mergeable == "conflicting" && p.fix.is_none()), Tone::Mind, "with conflicts", "with conflicts");
    say(n(&fixing), Tone::Plain, "being fixed by its session", "being fixed by their sessions");
    if !open.is_empty() {
        parts.push(plain(format!("{} open", open.len())));
    }
    if track {
        parts.push(plain("what is on dev and prod".into()));
    }
    line("Pull requests", parts)
}

fn of_space<'a>(space: &str, prs: &'a BTreeMap<String, Pr>) -> Vec<&'a Pr> {
    let mut open: Vec<&Pr> = prs.values().filter(|p| p.open() && p.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space))).collect();
    open.sort_by_key(|p| (p.repo.clone(), p.number));
    open
}

/// The open pull requests of `space` that have no review, a line each (the
/// others have their review's: `space::review_lines`).
pub(super) fn unreviewed(space: &str, prs: &BTreeMap<String, Pr>) -> Vec<Said> {
    of_space(space, prs)
        .into_iter()
        .filter(|p| p.review.is_none())
        .map(|p| {
            let failing = p.checks.state == "failing";
            let checks = if failing { p.checks_line() } else { "no review".into() };
            (if failing { Tone::Bad } else { Tone::Plain }, format!("PR #{} ({}) · {checks} · {}", p.number, p.repo.rsplit('/').next().unwrap_or(&p.repo), super::card::pr_title(&p.title)))
        })
        .collect()
}

/// The user's requests to a space: what was dropped isn't done.
pub(super) fn requests(list: &[Request]) -> Said {
    let dropped = list.iter().filter(|r| r.dropped()).count();
    let done = list.iter().filter(|r| r.finished() && !r.dropped()).count();
    let mut parts = vec![plain(format!("{done} of {} done", list.len()))];
    if dropped > 0 {
        parts.push(plain(format!("{dropped} dropped")));
    }
    line("Requests", parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orb::model::{PlanProgress, PlanStage, Waiting};

    #[test]
    fn a_line_has_the_words_and_the_colour_of_the_worst_in_it() {
        let parts = || vec![plain("3 open".into()), mind("1 ended".into()), bad("1 stuck".into()), plain("on dev".into())];
        assert_eq!(line("PRs", parts()), (Tone::Bad, "PRs · 1 stuck · 1 ended · 3 open · on dev".into()));
        assert_eq!(line("PRs", parts()[..2].to_vec()).0, Tone::Mind);
        assert_eq!(line("", vec![(Tone::Good, "all well".into())]), (Tone::Plain, "all well".into()));
    }

    #[test]
    fn a_message_that_wont_go_by_itself_is_named_in_the_line() {
        let said = |waiting: serde_json::Value| sends(&super::super::talk::pending_of("t7", "api", None, waiting.as_array().unwrap()));
        let (goes, parked, held) = (serde_json::json!({ "id": 1, "text": "a" }), serde_json::json!({ "id": 2, "text": "b", "parked": "gone" }), serde_json::json!({ "id": 3, "text": "c", "checking": true }));
        assert_eq!(said(serde_json::json!([goes])), (Tone::Plain, "1 message waits for a busy session".into()));
        assert_eq!(said(serde_json::json!([goes, goes])), (Tone::Plain, "2 messages wait for busy sessions".into()));
        assert_eq!(said(serde_json::json!([parked])), (Tone::Mind, "1 message won't go on its own".into()));
        assert_eq!(said(serde_json::json!([goes, parked, parked, held])), (Tone::Mind, "2 messages won't go on their own · 1 message is held back · 1 more waits for a busy session".into()));
    }

    #[test]
    fn a_bug_whose_space_did_not_open_waits_for_you() {
        let bug = |stuck: bool| Waiting { stuck, ..Default::default() };
        let said = |paused: bool, queued: Vec<Waiting>| bugs(&BugLine { paused, queued, ..Default::default() });
        assert_eq!(said(false, vec![bug(false)]), (Tone::Plain, "1 bug waits for a space of its own".into()));
        assert_eq!(said(false, vec![bug(true)]), (Tone::Mind, "1 bug waits for you: its space didn't open".into()));
        assert_eq!(said(false, vec![bug(false), bug(true), bug(false)]), (Tone::Mind, "1 bug waits for you: its space didn't open · 2 more wait for spaces of their own".into()));
        assert_eq!(said(true, vec![]), (Tone::Plain, "The bug queue is paused".into()));
        assert_eq!(said(true, vec![bug(false), bug(false)]), (Tone::Plain, "2 bugs in line, paused".into()));
        assert_eq!(said(true, vec![bug(true)]), (Tone::Mind, "1 bug waits for you: its space didn't open · the bug queue is paused".into()));
    }

    #[test]
    fn a_failing_stage_is_in_the_plans_line() {
        let stage = |state: &str| PlanStage { state: state.into(), ..Default::default() };
        let mut p = PlanView { stages: vec![stage("done"), stage("active"), stage("waiting")], progress: PlanProgress { stages: 3, done: 1, at: Some(2) }, ..Default::default() };
        assert_eq!(plan(&p), (Tone::Plain, "Plan · Stage 2 of 3 · 1 done".into()));
        p.findings = vec![Default::default()];
        p.revisions = vec![crate::plans::Revision { n: 2, status: "proposed".into(), ..Default::default() }, crate::plans::Revision { n: 1, status: "applied".into(), ..Default::default() }];
        assert_eq!(plan(&p), (Tone::Mind, "Plan · revision 2 waits for your word · 1 finding waits for the plan's revision · Stage 2 of 3 · 1 done".into()));
        p.stages[1].state = "failing".into();
        let (tone, words) = plan(&p);
        assert!(tone == Tone::Bad && words.starts_with("Plan · stage 2 is failing · revision 2"), "{words}");
    }

    #[test]
    fn the_pull_requests_line_counts_them_all_and_names_the_stuck_one() {
        let pr = |number: u64, review: &str| Pr {
            repo: "acme/shop".into(),
            number,
            base: "dev".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            space: Some("cart".into()),
            review: (!review.is_empty()).then(|| crate::reviews::Brief { status: review.into(), ..Default::default() }),
            ..Default::default()
        };
        let map = |list: Vec<Pr>| -> BTreeMap<String, Pr> { list.into_iter().map(|p| (p.key(), p)).collect() };
        assert_eq!(prs("cart", &map(vec![pr(1, "agreed"), pr(2, "")]), true), (Tone::Plain, "Pull requests · 2 open · what is on dev and prod".into()));
        // As in the review: one stuck, one whose conflict came back, one with failing checks and no review.
        let mut back = pr(3, "reviewing");
        (back.mergeable, back.merge_state) = ("conflicting".into(), "dirty".into());
        back.fix = Some(crate::fixes::Fix { what: "conflicts".into(), back: Some("its session tried twice".into()), ..Default::default() });
        let mut red = pr(4, "");
        red.checks.state = "failing".into();
        let mut merged = pr(5, "stuck");
        merged.state = "merged".into();
        let all = map(vec![pr(1, "stuck"), pr(2, "ended"), back, red, merged]);
        assert_eq!(
            prs("cart", &all, false),
            (Tone::Bad, "Pull requests · 1 review stuck, yours to decide · 1 not fixed by its session, yours to look at · 1 with failing checks · 1 review ended without agreement · 4 open".into())
        );
        // The one without a review is under the line too, with what is wrong.
        let lines = unreviewed("cart", &all);
        assert!(lines.len() == 1 && lines[0].0 == Tone::Bad && lines[0].1.starts_with("PR #4 (shop) · "), "{lines:?}");
    }

    #[test]
    fn a_dropped_request_is_not_done() {
        let r = |state: &str| Request { state: state.into(), ..Default::default() };
        assert_eq!(requests(&[r("done"), r("abandoned"), r("abandoned")]).1, "Requests · 1 of 3 done · 2 dropped");
        assert_eq!(requests(&[r("done"), r("open")]).1, "Requests · 1 of 2 done");
    }
}
