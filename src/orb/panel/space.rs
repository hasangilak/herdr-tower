//! One space in the full window (`docs/quiet-tower.md`, "Step 5 and 8"; W5 to
//! W8 in the design): a mission with its own tower.
//!
//! - **The head**: its name, its sessions and that it has a tower of its own;
//!   its goal and what counts as done, or that it is a standing space; and
//!   its switches. **Follow**: its results reach the user as they land.
//!   **Mute**: its decisions stay here, off the orb's count and out of the
//!   main queue. Each says what it does, in a line, while it is on.
//! - **The goal** can be changed here (the goal, done when, standing). A
//!   space with no goal is the user's own: it has no end, and its sessions
//!   get no worktrees.
//! - **The closing report**, when its goal is met, with "Close this space"
//!   (and when it closes by itself). A close the tower refuses, because a
//!   session there still works, says so and offers "Close anyway".
//! - **Resolve**, in the head of a space with a goal: the user's word that
//!   the goal is achieved. It asks first, listing what it would end (`tower
//!   space resolve --dry-run`): every session and open terminal there, the
//!   worktrees it removes and those it keeps (work not committed or pushed),
//!   whether Herdr's space goes. A session at work or waiting for the user,
//!   or a task still in flight there (the one it was launched with, until
//!   it is verified), is named, and the button is "Close anyway". Then `tower space resolve`:
//!   the goal is marked achieved and the space closed as a close closes it.
//! - **Needs you**: its own queue, the open card answered by the number keys.
//! - **Requests**, each with how far it is; **Sessions**, each with its
//!   status, its last words, its worktree, branch and port, a click away
//!   from its own view; the thread **between its sessions**.
//! - The input below goes to this space's tower when it has one that runs
//!   (`cli::ask` with the space: `tower ask --space`), else to the main
//!   tower with the space named.
//!
//! What it sets goes through `tower space …` (`window::run`): a switch shows
//! at once and goes back, with the command's error, if the tower refuses it.

use gpui::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use crate::orb::look::{self, rgb, rgba};
use gpui_kit::component::input::{InputEvent, RopeExt as _, TextareaState};
use gpui_kit::component::{h_flex, v_flex};

use super::home::Once as _;
use super::home::{CARD, LINE, SOFT, acts_row, bay_label, cstat, empty_box, mbtn, sign, tg};
use super::keys::Reach as _;
use super::launch::field;
use super::session::last_words;
use super::window::{bay, eff, lrow, mark_box, nm, pg, whead};
use super::{AMBER, CYAN, Panel, glass, worst};
use crate::usage::Seat;
use crate::orb::model::{self, Chip, Decision, GoalStep, Member, Mission, Missions};
use crate::orb::nav::Scope;

/// How many of the thread's messages a space's view shows (the latest).
const THREAD_ROWS: usize = 5;

/// A Resolve the user asked for, waiting for their word: the space, and
/// what resolving it would end (`tower space resolve --dry-run`; None while
/// it is being read).
pub(super) struct ResolveAsk {
    space: String,
    preview: Option<serde_json::Value>,
}

/// What a preview (`missions::preview`) says, as the confirmation's lines:
/// each terminal it ends, each that stays, each worktree, Herdr's space; and
/// who holds it open (at work or waiting for the user), if anyone.
pub(super) fn resolve_lines(v: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let name_of = |t: &serde_json::Value| {
        let (n, a) = (t["name"].as_str().unwrap_or(""), t["address"].as_str().unwrap_or(""));
        if n.is_empty() || n == a { a.to_string() } else { format!("{n} ({a})") }
    };
    let mut lines = vec![];
    if v["tower"].is_object() {
        lines.push(format!("Ends its own tower, {}.", name_of(&v["tower"])));
    }
    for t in list("ends") {
        let how = match (t["agent"] == true, t["status"].as_str().unwrap_or("")) {
            (false, _) => "an open terminal".to_string(),
            (true, "working") => "a session at work".to_string(),
            (true, "blocked") => "a session waiting for you".to_string(),
            (true, s) => format!("a session, {}", status_word(s)),
        };
        lines.push(format!("Ends {}: {how}.", name_of(&t)));
    }
    if list("ends").is_empty() {
        lines.push("No session or terminal is open there.".to_string());
    }
    for t in list("stays") {
        lines.push(format!("{} stays: it is the tower’s own.", name_of(&t)));
    }
    for w in list("worktrees") {
        let what = w["branch"].as_str().filter(|b| !b.is_empty()).or(w["path"].as_str()).unwrap_or("");
        if w["removed"] == true {
            lines.push(format!("Removes the worktree {what} (its branch stays)."));
        } else {
            lines.push(format!("Keeps the worktree {what}: {}.", w["why"].as_str().unwrap_or("it has work in it").trim_end_matches('.')));
        }
    }
    match v["herdr_space"].as_str() {
        Some("closed") => lines.push("Herdr’s space closes.".to_string()),
        Some("kept") => lines.push("Herdr’s space stays: it holds the tower’s own terminal.".to_string()),
        _ => {}
    }
    let mut held: Vec<String> = list("busy")
        .iter()
        .map(|t| {
            let doing = if t["status"] == "blocked" { "waits for you" } else { "is still working" };
            format!("{} {doing}", name_of(t))
        })
        .collect();
    // Its tasks in flight (the one it was launched with, until it is verified) hold it too: Close anyway.
    held.extend(list("tasks").iter().filter_map(|t| t["why"].as_str().map(String::from)));
    (lines, held)
}

/// A space's goal while it is being changed.
pub(super) struct GoalEdit {
    space: String,
    /// The space as it was when the editor opened (what Save compares with).
    was: Mission,
    goal: Entity<TextareaState>,
    done_when: Entity<TextareaState>,
    standing: bool,
}

/// A session's mark in its row: a pulse at work, amber while it waits, a tick at rest.
pub(super) fn session_mark(status: &str, key: String) -> AnyElement {
    match status {
        "working" => sign(Chip::Working, 22.0, key),
        "blocked" => mark_box(Some(div().size(px(9.0)).rounded_full().bg(rgb(AMBER)).into_any_element())).into_any_element(),
        _ => sign(Chip::Done, 22.0, key),
    }
}

/// A session's status as its row says it.
pub(super) fn status_word(status: &str) -> &str {
    match status {
        "" => "idle",
        "blocked" => "waits",
        other => other,
    }
}

/// `Closing stops its 2 sessions and removes their worktrees…`, and when
/// it closes by itself (`closes`: `in 5 h`), if it does.
fn closing_line(sessions: usize, closes: Option<&str>) -> String {
    let stops = match sessions {
        0 => "Closing archives it".to_string(),
        1 => "Closing stops its session and removes its worktree".to_string(),
        n => format!("Closing stops its {n} sessions and removes their worktrees"),
    };
    let alone = match closes {
        Some(when) => format!(" Left alone, it closes by itself {when}."),
        None => String::new(),
    };
    format!("{stops} (one with work that isn’t committed or pushed is kept).{alone}")
}

/// `1 session`, `3 worktrees`.
fn counted(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// What `tower space close` printed (its receipt, as JSON) in a few
/// sentences: what ended, what was removed, what was kept and why.
pub(super) fn closed_line(name: &str, out: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(out).unwrap_or_default();
    if !v.is_object() {
        // Not the receipt: what it said, as it said it.
        let said = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        return if said.is_empty() { format!("{name} is closed.") } else { said };
    }
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let closed = v["closed"].as_str().unwrap_or(name);
    let mut parts = vec![if v["resolved"] == true { format!("{closed} is resolved: its goal is achieved, and it is closed.") } else { format!("{closed} is closed.") }];
    match list("sessions_ended").len() {
        0 => {}
        n => parts.push(format!("{} ended.", counted(n, "session"))),
    }
    for t in list("sessions_left") {
        let who = t["name"].as_str().filter(|n| !n.is_empty()).or(t["address"].as_str()).unwrap_or("A session");
        parts.push(format!("{who} still runs: {}.", t["why"].as_str().unwrap_or("it couldn’t be ended").trim_end_matches('.')));
    }
    match list("worktrees_removed").len() {
        0 => {}
        n => parts.push(format!("{} removed (the branches stay).", counted(n, "worktree"))),
    }
    for w in list("kept_worktrees") {
        let what = w["branch"].as_str().filter(|b| !b.is_empty()).or(w["path"].as_str()).unwrap_or("one");
        parts.push(format!("The worktree {what} is kept: {}.", w["why"].as_str().unwrap_or("it has work in it").trim_end_matches('.')));
    }
    parts.push(if v["report"].as_str().is_some_and(|r| !r.trim().is_empty()) { "Its closing report is in Record.".into() } else { "It had no closing report.".to_string() });
    parts.join(" ")
}

/// A space's open PRs whose conflicts (or update) their sessions fix, a
/// line each (`crate::fixes::line`): "PR #841 (eyzflow) · Being fixed by
/// eyzflow: resolving its conflicts with dev."
pub(super) fn fix_lines(space: &str, prs: &std::collections::BTreeMap<String, crate::prs::Pr>) -> Vec<String> {
    let mut list: Vec<&crate::prs::Pr> = prs.values().filter(|p| p.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space))).collect();
    list.sort_by_key(|p| (p.repo.clone(), p.number));
    list.iter().filter_map(|p| Some(format!("PR #{} ({}) · {}", p.number, crate::prscore::folder_name(&p.repo), crate::fixes::line(p)?))).collect()
}

/// The line under a space's name: "2 sessions · at work 2h 10m · followed".
fn stands(m: &Mission, now: u64) -> String {
    let n = m.workers().len();
    let mut parts = vec![match n {
        0 => "No session is open".to_string(),
        1 => "1 session".into(),
        n => format!("{n} sessions"),
    }];
    if m.ready() {
        parts.push("ready to close".into());
    }
    parts.extend(m.active.as_ref().and_then(|a| a.side_word(now)));
    if m.follow {
        parts.push("followed".into());
    }
    if m.mute {
        parts.push("muted".into());
    }
    if m.standing {
        parts.push("never closes".into());
    }
    if !m.review {
        parts.push("PR review is off: you review its PRs yourself".into());
    }
    parts.join(" · ")
}

/// What keeps a space's own tower from going on: it is asked something on
/// its own screen, or waits for an account with usage.
fn tower_trouble(m: &Mission, seat: Option<&Seat>, now: u64) -> Option<String> {
    if m.own_tower() && m.tower.as_ref().is_some_and(|t| t.status == "blocked") {
        return Some("Its own tower waits on its own screen".into());
    }
    let (note, color) = super::accounts::seat_note(seat?, now)?;
    (color == AMBER).then(|| format!("Its own tower: {note}"))
}

/// What is wrong with a session, all of it: it waits for an account with
/// usage (or was moved to another), its job, its silence, its browser. With
/// the colour of each.
fn session_troubles(s: &Member, seat: Option<&Seat>, now: u64) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = vec![];
    let note = seat.and_then(|x| super::accounts::seat_note(x, now));
    out.extend(note.clone().filter(|(_, color)| *color == AMBER));
    if s.job.as_ref().is_some_and(|j| j.stuck) {
        out.push(("its job may be stuck".into(), AMBER));
    }
    if let Some(p) = s.progress.as_ref().filter(|p| s.status == "working" && p.last_ms > 0 && now.saturating_sub(p.last_ms) >= QUIET_PROGRESS_MS) {
        out.push((format!("quiet for {}", crate::active::short(now.saturating_sub(p.last_ms))), AMBER));
    }
    if s.browser.as_ref().is_some_and(|b| !b.shared_with.is_empty()) {
        out.push(("shares your browser".into(), AMBER));
    }
    // Moved to another account and going on: said last, no trouble.
    out.extend(note.filter(|(_, color)| *color != AMBER));
    out
}

/// Its sessions run on more than one account: then a row says which.
fn accounts_differ(workers: &[Member]) -> bool {
    workers.iter().any(|w| w.account != workers[0].account)
}

/// The reviews of a space's open PRs, a line each: "PR #12 · Review: 2
/// critical, round 2 · fix-login-review-app-12 · Needs review" (its score's
/// word, when it has one).
pub(super) fn review_lines(space: &str, prs: &std::collections::BTreeMap<String, crate::prs::Pr>) -> Vec<String> {
    let mut list: Vec<&crate::prs::Pr> = prs.values().filter(|p| p.open() && p.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space)) && p.review.is_some()).collect();
    list.sort_by_key(|p| (p.repo.clone(), p.number));
    list.iter()
        .filter_map(|p| {
            let r = p.review.as_ref()?;
            // Agreed on an older commit than the head: says what isn't reviewed, never "agreed".
            let (line, _) = crate::reviews::chip_at(r, &p.head_sha);
            let who = if r.reviewer_name.is_empty() { String::new() } else { format!(" · {}", r.reviewer_name) };
            // Whether a person must read it (`crate::prscore`), when it was scored.
            let score = p.score.as_ref().map(|s| format!(" · {}", s.word())).unwrap_or_default();
            Some(format!("PR #{} ({}) · {line}{who}{score}", p.number, p.repo.rsplit('/').next().unwrap_or(&p.repo)))
        })
        .collect()
}

/// The colour of a change's stage: on prod (cyan), on dev (amber), open or closed (quiet).
fn stage_color(stage: &str) -> Option<u32> {
    match stage {
        "released" => Some(CYAN),
        "merged" | "deployed" => Some(AMBER),
        _ => None,
    }
}

/// A change's stage in a word or two, for its chip.
fn stage_word(stage: &str, dev: &str, prod: &str) -> String {
    match stage {
        "open" => "open".into(),
        "merged" => format!("merged into {dev}"),
        "deployed" => format!("on {dev}"),
        "released" => format!("on {prod}"),
        _ => "closed".into(),
    }
}

/// A space's release track (`crate::releases`): per repo, what is on prod
/// and since when, what is on dev and not on prod, each change with its
/// stage, and each release to prod with what it carried.
fn release_card(t: &crate::releases::Track, now: u64) -> AnyElement {
    let g = glass();
    let mut card = v_flex().w_full().p(px(14.0)).gap(px(12.0)).rounded(px(18.0)).bg(rgba(CARD)).border_1().border_color(rgba(LINE)).child(
        h_flex()
            .gap(px(8.0))
            .items_center()
            .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).child("Release track"))
            .child(div().text_size(px(12.0)).text_color(g.faint).child(format!("from GitHub, {}", crate::releases::when(t.checked_ms, now)))),
    );
    for r in &t.repos {
        let mut repo = v_flex().gap(px(6.0)).child(
            h_flex()
                .gap(px(8.0))
                .items_center()
                .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child(r.repo.clone()))
                .child(div().text_size(px(12.0)).text_color(g.faint).child(format!("{} → {}", r.dev, r.prod))),
        );
        // What is where, plainly: on prod (cyan), on dev only (amber), the rest quiet; a skip of dev in rose.
        for l in r.lines(now) {
            let color = match () {
                _ if l.starts_with(&format!("On {} since", r.prod)) => rgb(CYAN),
                _ if l.starts_with(&format!("On {},", r.dev)) => rgb(AMBER),
                _ if l.contains("against the dev-then-prod rule") => rgb(0xff8f8f),
                _ => g.muted.into(),
            };
            repo = repo.child(div().text_size(px(14.0)).line_height(px(19.0)).font_weight(FontWeight::MEDIUM).text_color(color).child(l));
        }
        // Each change, newest stage first: its number, title, and stage with when.
        let mut changes = v_flex().gap(px(3.0)).pt(px(2.0));
        for c in &r.changes {
            let chip_color = stage_color(&c.stage).map(rgb).unwrap_or(g.faint.into());
            changes = changes.child(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(10.0))
                    .bg(rgba(SOFT))
                    .text_size(px(13.0))
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(format!("#{}", c.number)))
                    .child(div().flex_1().min_w_0().truncate().text_color(g.muted).child(c.title.clone()))
                    .child(div().flex_none().px(px(8.0)).py(px(1.0)).rounded_full().border_1().border_color(chip_color).text_size(px(12.0)).text_color(chip_color).child(stage_word(&c.stage, &r.dev, &r.prod)))
                    .child(div().flex_none().w(px(210.0)).text_size(px(12.0)).text_color(g.faint).truncate().child(c.detail(now))),
            );
        }
        repo = repo.child(changes);
        // Each release to prod: the release PR, when it landed, what it carried.
        if !r.releases.is_empty() {
            repo = repo.child(div().pt(px(4.0)).text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(g.faint).child("RELEASES"));
            for rel in &r.releases {
                let carried = if rel.carried.is_empty() { "nothing of this space yet".to_string() } else { rel.carried.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ") };
                let landed = match (rel.state.as_str(), rel.merged_ms) {
                    ("merged", Some(at)) => format!("landed on {} {}", rel.base, crate::releases::when(at, now)),
                    ("merged", None) => format!("landed on {}", rel.base),
                    _ => "under way".to_string(),
                };
                repo = repo.child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .text_size(px(13.0))
                        .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(format!("Release #{}", rel.number)))
                        .child(div().flex_none().text_color(g.faint).child(format!("{} → {}", rel.head, rel.base)))
                        .child(div().flex_none().text_color(if rel.state == "merged" { rgb(CYAN) } else { rgb(AMBER) }).child(landed))
                        .child(div().min_w_0().truncate().text_color(g.muted).child(format!("carried {carried}"))),
                );
            }
        }
        card = card.child(repo);
    }
    card.into_any_element()
}

/// The tower refused to close a space because a session there still works
/// or waits (`--force` would close it anyway).
pub(super) fn refused_close(error: &str) -> bool {
    error.contains("--force")
}

impl Panel {
    /// A field of the goal's editor has the keyboard: digits are text there.
    pub(super) fn editing_goal(&self, window: &Window, cx: &App) -> bool {
        let Some(edit) = self.full.as_ref().and_then(|f| f.edit.as_ref()) else { return false };
        [&edit.goal, &edit.done_when].iter().any(|f| gpui::Focusable::focus_handle(f.read(cx), cx).is_focused(window))
    }

    /// Opens the goal's editor on a space, or closes it.
    fn toggle_goal(&mut self, m: &Mission, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = self.full.as_mut() else { return };
        if full.edit.take().is_some_and(|e| e.space == m.name) {
            return cx.notify();
        }
        let mut make = |text: &str, hint: &'static str| {
            // A long goal (a pasted ticket) is all there to read and change: up to 14 lines, then it scrolls.
            // Enter saves, as Save does; Shift+Enter is a new line.
            let f = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 14).submit_on_enter(true).placeholder(hint));
            let text = text.to_string();
            f.update(cx, |s, cx| {
                // What is there, with the caret after it.
                s.set_value(text, window, cx);
                let end = s.text().offset_to_position(s.text().len());
                s.set_cursor_position(end, window, cx);
            });
            cx.subscribe_in(&f, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev {
                    this.goal_entered(cx);
                }
            })
            .detach();
            f
        };
        let goal = make(&m.goal, "What it should get done");
        let done_when = make(&m.done_when, "What counts as done");
        goal.update(cx, |s, cx| s.focus(window, cx));
        if let Some(full) = self.full.as_mut() {
            full.notes.remove(&format!("space:{}", m.name));
            full.edit = Some(GoalEdit { space: m.name.clone(), was: m.clone(), goal, done_when, standing: m.standing });
        }
        cx.notify();
    }

    /// Enter in the goal's editor: Save, unless a save is under way.
    fn goal_entered(&mut self, cx: &mut Context<Self>) {
        let Some(was) = self.full.as_ref().and_then(|f| f.edit.as_ref()).map(|e| e.was.clone()) else { return };
        if !self.running(&format!("space:{}", was.name)) {
            self.save_goal(&was, cx);
        }
    }

    /// Saves what the editor holds: `tower space goal`, then `tower space
    /// standing` if that changed. The editor closes once both went.
    fn save_goal(&mut self, was: &Mission, cx: &mut Context<Self>) {
        let Some(edit) = self.full.as_ref().and_then(|f| f.edit.as_ref()) else { return };
        let (space, standing) = (edit.space.clone(), edit.standing);
        let goal = edit.goal.read(cx).value().trim().to_string();
        let done_when = edit.done_when.read(cx).value().trim().to_string();
        let place = format!("space:{space}");
        let mut commands: Vec<Vec<String>> = vec![];
        if goal != was.goal.trim() || done_when != was.done_when.trim() {
            // By hand: it wins over what the tower would make of a request meanwhile.
            let mut args = vec!["space".to_string(), "goal".into(), space.clone(), goal, "--by".into(), "you".into()];
            // (Given whenever it changed: an empty one clears what was there.)
            if done_when != was.done_when.trim() {
                args.extend(["--done-when".to_string(), done_when]);
            }
            commands.push(args);
        }
        if standing != was.standing {
            commands.push(vec!["space".into(), "standing".into(), space.clone(), if standing { "on" } else { "off" }.into()]);
        }
        self.run_all(place, commands, cx);
    }

    /// Runs the commands one after another for `place`; the first that fails
    /// stops them (its error shows there), and when all went the editor closes.
    fn run_all(&mut self, place: String, mut commands: Vec<Vec<String>>, cx: &mut Context<Self>) {
        if commands.is_empty() {
            if let Some(full) = self.full.as_mut() {
                full.edit = None;
            }
            return cx.notify();
        }
        let first = commands.remove(0);
        let again = place.clone();
        self.run(&place, first, cx, move |this, result, cx| {
            if result.is_ok() {
                this.run_all(again, commands, cx);
            }
        });
    }

    /// Follow or mute a space, or stop: shown at once, and taken back with
    /// the command's error if the tower refuses.
    pub(super) fn set_switch(&mut self, space: &str, follow: bool, on: bool, cx: &mut Context<Self>) {
        let place = format!("space:{space}");
        if self.running(&place) {
            return;
        }
        let verb = match (follow, on) {
            (true, true) => "follow",
            (true, false) => "unfollow",
            (false, true) => "mute",
            (false, false) => "unmute",
        };
        let name = space.to_string();
        self.tower.update(cx, |t, cx| {
            t.set_mark(&name, |m| if follow { m.follow = Some(on) } else { m.mute = Some(on) });
            cx.notify();
        });
        self.run(&place, vec!["space".into(), verb.into(), space.to_string()], cx, move |this, result, cx| {
            if result.is_err() {
                this.tower.update(cx, |t, cx| {
                    t.set_mark(&name, |m| if follow { m.follow = None } else { m.mute = None });
                    cx.notify();
                });
            }
        });
    }

    /// Review its PRs, or stop: `tower space review <space> on|off`, shown at
    /// once and taken back with the command's error if the tower refuses.
    pub(super) fn set_review(&mut self, space: &str, on: bool, cx: &mut Context<Self>) {
        let place = format!("space:{space}");
        if self.running(&place) {
            return;
        }
        let name = space.to_string();
        self.tower.update(cx, |t, cx| {
            t.set_mark(&name, |m| m.review = Some(on));
            cx.notify();
        });
        self.run(&place, vec!["space".into(), "review".into(), space.to_string(), if on { "on" } else { "off" }.into()], cx, move |this, result, cx| {
            if result.is_err() {
                this.tower.update(cx, |t, cx| {
                    t.set_mark(&name, |m| m.review = None);
                    cx.notify();
                });
            }
        });
    }

    /// "Close this space": `tower space close` (`force`: though a session
    /// there still works), then back to every space with what it did.
    fn close_space(&mut self, space: &str, force: bool, cx: &mut Context<Self>) {
        let name = space.to_string();
        let mut args: Vec<String> = vec!["space".into(), "close".into(), space.to_string()];
        if force {
            args.push("--force".into());
        }
        // (Said in the orb's log, with the time: who closed a space is then on record.)
        eprintln!("[orb] {} Close pressed for \"{space}\"{}", crate::daemon::timing::wall(), if force { " (Close anyway)" } else { "" });
        // (Where it was pressed: the window goes to every space only if it is still there.)
        let from = self.tower.read(cx).nav.scope.clone();
        self.run(&format!("space:{space}"), args, cx, move |this, result, cx| {
            let Ok(out) = result else { return };
            let text = closed_line(&name, out);
            this.tower.update(cx, |t, cx| {
                t.nav.said_from(&from, Scope::All, text);
                cx.notify();
            });
        });
    }

    /// Resolve was pressed: what it would end is read, and asked about.
    fn ask_resolve(&mut self, space: &str, cx: &mut Context<Self>) {
        let Some(full) = self.full.as_mut() else { return };
        if full.resolve.as_ref().is_some_and(|r| r.space == space) {
            // Pressed again: put away.
            full.resolve = None;
            return cx.notify();
        }
        full.resolve = Some(ResolveAsk { space: space.to_string(), preview: None });
        let name = space.to_string();
        self.run(&format!("resolve:{space}"), vec!["space".into(), "resolve".into(), space.to_string(), "--dry-run".into()], cx, move |this, result, cx| {
            let Ok(out) = result else { return };
            let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap_or_default();
            if let Some(r) = this.full.as_mut().and_then(|f| f.resolve.as_mut()).filter(|r| r.space == name) {
                r.preview = Some(v);
            }
            cx.notify();
        });
    }

    /// "Resolve …?" as it stands above a space's cards, with what it would end once that is known.
    #[cfg(test)]
    pub(super) fn asks_to_resolve(&mut self, space: &str, preview: Option<serde_json::Value>, cx: &mut Context<Self>) {
        self.full.as_mut().unwrap().resolve = Some(ResolveAsk { space: space.to_string(), preview });
        cx.notify();
    }

    /// The user's word: `tower space resolve` (`force`: though a session
    /// there works or waits), then back to every space with what it did.
    fn resolve_space(&mut self, space: &str, force: bool, cx: &mut Context<Self>) {
        let name = space.to_string();
        let mut args: Vec<String> = vec!["space".into(), "resolve".into(), space.to_string()];
        if force {
            args.push("--force".into());
        }
        eprintln!("[orb] {} Resolve pressed for \"{space}\"{}", crate::daemon::timing::wall(), if force { " (Close anyway)" } else { "" });
        let from = self.tower.read(cx).nav.scope.clone();
        if let Some(full) = self.full.as_mut() {
            full.notes.remove(&format!("resolve:{space}"));
        }
        self.run(&format!("space:{space}"), args, cx, move |this, result, cx| {
            let Ok(out) = result else {
                // Said in its box, and only there; with the box put away meanwhile, in the space.
                if let Some(full) = this.full.as_mut().filter(|f| f.resolve.as_ref().is_some_and(|r| r.space == name))
                    && let Some(why) = full.notes.remove(&format!("space:{name}"))
                {
                    full.notes.insert(format!("resolve:{name}"), why);
                }
                return;
            };
            if let Some(full) = this.full.as_mut() {
                full.resolve = None;
            }
            let text = closed_line(&name, out);
            this.tower.update(cx, |t, cx| {
                t.nav.said_from(&from, Scope::All, text);
                cx.notify();
            });
        });
    }

    /// `HERDER_TOWER_ORB_RESOLVE=<space>` (see `crate::orb`): Resolve is
    /// pressed for `space` as a click would.
    pub(crate) fn resolve_from_start(&mut self, space: &str, cx: &mut Context<Self>) {
        self.ask_resolve(space, cx);
    }

    /// `HERDER_TOWER_ORB_RESOLVE=<space>:go`: then its card's button, as a
    /// click would (Close anyway when someone there works or waits).
    pub(crate) fn resolve_go_from_start(&mut self, space: &str, cx: &mut Context<Self>) {
        let Some(preview) = self.full.as_ref().and_then(|f| f.resolve.as_ref()).filter(|r| r.space == space).and_then(|r| r.preview.clone()) else {
            eprintln!("[orb] HERDER_TOWER_ORB_RESOLVE: what resolving {space} would end isn't read yet");
            return;
        };
        let (_, held) = resolve_lines(&preview);
        eprintln!("[orb] test: resolving {space}{}", if held.is_empty() { "" } else { " (Close anyway)" });
        self.resolve_space(space, !held.is_empty(), cx);
    }

    /// The confirmation of a Resolve for `name`, if one is asked.
    fn resolve_card(&mut self, name: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = glass();
        let preview = self.full.as_ref()?.resolve.as_ref().filter(|r| r.space == name)?.preview.clone();
        let place = format!("space:{name}");
        let busy = self.running(&place);
        // The tower refused (something started there since it was read): say so, and offer it anyway.
        let refused = self.full.as_ref().and_then(|f| f.notes.get(&format!("resolve:{name}"))).is_some_and(|(ok, text)| !ok && refused_close(text));
        let (lines, held) = preview.as_ref().map(resolve_lines).unwrap_or_default();
        let force = refused || !held.is_empty();
        let (n1, n2) = (name.to_string(), name.to_string());
        let bullet = |text: String| {
            h_flex()
                .w_full()
                .items_start()
                .gap(px(8.0))
                .child(div().flex_none().mt(px(8.0)).size(px(4.0)).rounded_full().bg(g.faint))
                .child(div().flex_1().min_w_0().text_size(px(13.0)).line_height(px(19.0)).text_color(g.text).child(text))
        };
        Some(
            v_flex()
                .debug_selector(|| "resolve-asks".into())
                .w_full()
                .p(px(16.0))
                .gap(px(10.0))
                .rounded(px(18.0))
                .bg(rgba(CARD))
                .border_1()
                .border_color(rgb(AMBER))
                .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).child(format!("Resolve {name}?")))
                .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).child(
                    "Its goal is marked achieved and the space is closed: what is open there ends, its clean worktrees are removed, its report goes into Record, and it is archived.",
                ))
                .when(preview.is_none(), |el| el.child(cstat("Looking at what it would end…", false)))
                .when(preview.is_some(), |el| el.child(v_flex().gap(px(4.0)).children(lines.into_iter().map(bullet))))
                .when(!held.is_empty(), |el| {
                    el.child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(rgb(AMBER)).child(format!(
                        "{}. Closing now cuts that work off.",
                        held.join("; ")
                    )))
                })
                .children(self.said(&format!("resolve:{name}")).map(|why| div().debug_selector(|| "resolve-said".into()).child(why)))
                .child(
                    acts_row()
                        .child(
                            mbtn("resolve-go", if busy { "Resolving…" } else if force { "Close anyway" } else { "Resolve and close" }, true, None)
                                .when(busy || preview.is_none(), |el| el.opacity(0.5))
                                .when(!busy && preview.is_some(), |el| el.on_press(cx.listener(move |this, _, _, cx| this.resolve_space(&n1, force, cx)))),
                        )
                        .child(mbtn("resolve-cancel", "Cancel", false, None).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(full) = this.full.as_mut() {
                                full.resolve = None;
                                full.notes.remove(&format!("resolve:{n2}"));
                            }
                            cx.notify();
                        }))),
                )
                .into_any_element(),
        )
    }

    /// A space's head and body.
    pub(super) fn space_view(&mut self, name: &str, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> (AnyElement, Vec<AnyElement>) {
        let g = glass();
        let place = format!("space:{name}");
        let Some(m) = missions.open.iter().find(|m| m.name == name).cloned() else {
            // Just launched: Herdr doesn't list it yet.
            return (whead(name, vec![], None), vec![cstat("Starting: its sessions show here once they are open.", false)]);
        };
        let editing = self.full.as_ref().and_then(|f| f.edit.as_ref()).is_some_and(|e| e.space == name);
        let busy = self.running(&place);

        // The head.
        // Its sessions, and its own tower when it has one (the daemon says so).
        let mut sub = vec![div().child(match m.tower_line() { Some(line) => format!("{} · {line}", m.sub()), None => m.sub() }).into_any_element()];
        // How long its sessions have been at work: this stretch, today, since it opened.
        if let Some(a) = &m.active {
            let now = crate::history::now_ms();
            if let Some(line) = a.head_line(now) {
                let color = if a.at(now).now { rgb(CYAN).into() } else { glass().muted };
                sub.push(div().text_color(color).child(line).into_any_element());
            }
        }
        if m.standing {
            sub.push(div().child("A standing space: the tower never closes it and opens no worktrees here.").into_any_element());
        } else if m.goal.trim().is_empty() {
            sub.push(div().child("No goal: it has no end, and the tower opens no worktrees here.").into_any_element());
        } else if let Some(line) = chat_line(&m) {
            sub.push(div().child(line).into_any_element());
        }
        // The goal and what counts as done: a block of their own under the head (not while it is being changed).
        let (m1, n1, n2, n3, n4) = (m.clone(), name.to_string(), name.to_string(), name.to_string(), name.to_string());
        let (follow, mute, review) = (m.follow, m.mute, m.review);
        // A space with a goal can be resolved: its goal achieved, the space closed.
        let resolvable = !m.standing && !m.goal.trim().is_empty();
        let asking = self.full.as_ref().and_then(|f| f.resolve.as_ref()).is_some_and(|r| r.space == name);
        let toggles = h_flex()
            .gap(px(6.0))
            .child(tg("space-goal", if m.goal.trim().is_empty() && !m.standing { "Set a goal" } else { "Goal" }, editing).on_click(cx.listener(move |this, _, window, cx| this.toggle_goal(&m1, window, cx))))
            .child(tg("space-follow", "Follow", follow).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n1, true, !follow, cx))))
            .child(tg("space-mute", "Mute", mute).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n2, false, !mute, cx))))
            .child(tg("space-review", "Review PRs", review).on_click(cx.listener(move |this, _, _, cx| this.set_review(&n3, !review, cx))))
            .when(resolvable, |el| el.child(tg("space-resolve", "✓ Resolve", asking).on_click(cx.listener(move |this, _, _, cx| this.ask_resolve(&n4, cx)))))
            .into_any_element();
        let before = crate::orb::look::before();
        let options_key = format!("space:options:{name}");
        let options = self.acts(cx).bodies.contains(&options_key) || editing;
        let mut items: Vec<AnyElement> = vec![];
        let head = if before {
            whead(name, sub, Some(toggles))
        } else {
            // A line (and in amber what keeps its own tower from going on) and
            // one button: the counters and the switches are behind it.
            if options {
                items.push(v_flex().w_full().p(px(14.0)).gap(px(10.0)).rounded(px(14.0)).bg(rgba(CARD)).child(toggles).child(v_flex().gap(px(2.0)).text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).children(sub)).into_any_element());
            }
            let button = mbtn("space-options", if options { "Close options" } else { "Options" }, false, None).on_click(cx.listener(move |this, _, _, cx| {
                this.act(cx, |a| if !a.bodies.remove(&options_key) { a.bodies.insert(options_key.clone()); });
            }));
            let now = crate::history::now_ms();
            let (_, groups) = self.usage_now(cx);
            let seat = groups.iter().find(|g| g.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(name))).and_then(|g| g.seats.iter().find(|s| s.tower));
            let mut lines = vec![div().child(stands(&m, now)).into_any_element()];
            lines.extend(tower_trouble(&m, seat, now).map(|t| div().text_color(rgb(AMBER)).child(t).into_any_element()));
            whead(name, lines, Some(button.into_any_element()))
        };
        let switches = std::mem::take(&mut items);
        // Resolve asks first, above everything else here.
        items.extend(self.resolve_card(name, cx));
        let asks = std::mem::take(&mut items);
        // Where it is at, in a few lines (`crate::briefs`), and how it read before.
        if let Some(b) = &m.brief {
            // What "Needs you" below shows (its cards, and those on hold): the brief doesn't say it again.
            let mut below: Vec<String> = all.iter().filter(|d| d.live() && d.in_space(name)).map(|d| d.title.clone()).collect();
            below.extend(self.held_decisions(cx).into_iter().filter(|d| d.in_space(name)).map(|d| d.title));
            items.push(self.brief_card(name, b, &below, cx));
        }
        let brief = std::mem::take(&mut items);
        let editing_goal = self.full.as_ref().and_then(|f| f.edit.as_ref()).is_some_and(|e| e.space == name);
        if !m.standing && !m.goal.trim().is_empty() && !editing_goal {
            if let Some(d) = &m.drive {
                items.push(self.drive_card(&m.name, d, busy, cx));
            }
            items.push(self.goal_card(&m, cx));
        }
        let goal = std::mem::take(&mut items);
        let mut plan_line = worst::line("Plan", vec![]);
        // The plan it was launched with, while it is live: how far its stages are, and what changed.
        if let Some(p) = self.tower.read(cx).state.as_ref().and_then(|s| model::live_plan(s, name)) {
            plan_line = worst::plan(&p);
            items.push(self.live_plan_card(&p, cx));
        }
        let plan = std::mem::take(&mut items);
        // The goal, being changed.
        if let Some(edit) = self.full.as_ref().and_then(|f| f.edit.as_ref()).filter(|e| e.space == name) {
            let standing = edit.standing;
            let was = m.clone();
            let label = |text: &str| bay_label(text).px(px(0.0));
            items.push(
                v_flex()
                    .w_full()
                    .p(px(14.0))
                    .gap(px(12.0))
                    .rounded(px(18.0))
                    .bg(rgba(CARD))
                    .border_1()
                    .border_color(rgba(LINE))
                    .child(v_flex().gap(px(7.0)).child(label("Goal")).child(field(&edit.goal)))
                    .child(v_flex().gap(px(7.0)).child(label("Done when")).child(field(&edit.done_when)))
                    .child(
                        h_flex()
                            .gap(px(10.0))
                            .items_center()
                            .child(tg("goal-standing", "Standing", standing).on_click(cx.listener(|this, _, _, cx| {
                                if let Some(edit) = this.full.as_mut().and_then(|f| f.edit.as_mut()) {
                                    edit.standing = !edit.standing;
                                }
                                cx.notify();
                            })))
                            .child(div().min_w_0().text_size(px(13.0)).text_color(g.muted).child("A standing space is yours to keep: the tower never closes it.")),
                    )
                    .child(div().text_size(px(12.0)).line_height(px(17.0)).text_color(g.faint).child(
                        "With a goal a space is a mission: sessions the tower opens here work in their own worktrees, and it is ready to close once its requests are done.",
                    ))
                    .child(
                        acts_row()
                            .child(mbtn("goal-save", if busy { "Saving…" } else { "Save" }, true, None).when(busy, |el| el.opacity(0.5)).when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| this.save_goal(&was, cx)))
                            }))
                            .child(mbtn("goal-cancel", "Cancel", false, None).on_click(cx.listener(|this, _, _, cx| {
                                if let Some(full) = this.full.as_mut() {
                                    full.edit = None;
                                }
                                cx.notify();
                            }))),
                    )
                    .into_any_element(),
            );
        }
        let goal_form = std::mem::take(&mut items);
        // What the last command for this space said, if it failed (by its drive button, when it has one).
        if m.drive.is_none() || m.standing || m.goal.trim().is_empty() || editing_goal {
            items.extend(self.said(&place));
        }
        let said = std::mem::take(&mut items);
        if m.follow {
            items.push(eff("Following. This space’s results reach you as they land."));
        }
        if m.mute {
            items.push(eff("Muted. Its decisions stay here and leave the orb’s count and the main queue."));
        }
        let switched = std::mem::take(&mut items);
        // Its PRs' reviews: where each stands; or that its PRs get none.
        let mut switched = switched;
        if !m.review {
            let off = eff("PR review is off. A PR a session opens here gets no reviewer: you review it yourself.");
            if before { items.push(off) } else { switched.push(off) }
        } else {
            let lines = review_lines(name, &self.tower.read(cx).prs);
            items.extend(lines.into_iter().map(eff));
        }
        // The open ones without a review: the line over them counts them, so they are under it.
        if !before {
            let rest = worst::unreviewed(name, &self.tower.read(cx).prs);
            items.extend(rest.into_iter().map(|(t, line)| if t == super::card::Tone::Bad { div().text_color(super::card::tone(t)).child(eff(line)).into_any_element() } else { eff(line) }));
        }
        // Its PRs with conflicts that their sessions are fixing (not in the queue meanwhile), or that came back.
        let fixes = fix_lines(name, &self.tower.read(cx).prs);
        items.extend(fixes.into_iter().map(eff));
        // Where its changes stand, repo by repo: on prod, on dev, open; and its releases.
        let track = self.tower.read(cx).state.as_ref().and_then(|s| model::release_track(s, name));
        let prs_line = worst::prs(name, &self.tower.read(cx).prs, track.is_some());
        if let Some(t) = track {
            items.push(release_card(&t, crate::history::now_ms()));
        }
        let prs = std::mem::take(&mut items);
        // Its goal is met: the closing report, and the way to close it.
        if m.ready() {
            let (n, n2) = (name.to_string(), name.to_string());
            let report = m.report.trim();
            let closes = m.closes_in(crate::history::now_ms());
            // The tower refused: a session there still works or waits.
            let refused = self.full.as_ref().and_then(|f| f.notes.get(&place)).is_some_and(|(ok, text)| !ok && refused_close(text));
            items.push(
                v_flex()
                    .w_full()
                    .p(px(14.0))
                    .gap(px(10.0))
                    .rounded(px(18.0))
                    .bg(rgba(CARD))
                    .border_1()
                    .border_color(rgba(LINE))
                    .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).child("Closing report"))
                    .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).child(super::talk::words("closing-report", if report.is_empty() { "Its goal is met. Its tower hasn’t written the report yet.".to_string() } else { report.to_string() })))
                    .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).child(closing_line(m.workers().len(), closes.as_deref())))
                    .child(
                        acts_row()
                            .child(super::home::asking("space-close", if busy { "Closing…" } else { "Close this space" }).when(busy, |el| el.opacity(0.5)).when(!busy, |el| {
                                el.on_press(cx.listener(move |this, _, _, cx| this.close_space(&n, false, cx)))
                            }))
                            .when(refused && !busy, |el| {
                                el.child(mbtn("space-close-anyway", "Close anyway", false, None).on_press(cx.listener(move |this, _, _, cx| this.close_space(&n2, true, cx))))
                            }),
                    )
                    .into_any_element(),
            );
        }

        let closing = std::mem::take(&mut items);
        // What needs the user here (a muted space's decisions show only here).
        let queue: Vec<Decision> = all.iter().filter(|d| d.live() && d.in_space(name)).cloned().collect();
        let cards = self.queue_items(&queue, false, &|n| format!("{n} more waiting here"), "Nothing needs you here.", cx);
        let waits = self.answers_waiting(Some(name), cx);
        // (Only an answer that waits: nothing needs them.)
        let only_waits = !before && waits.is_some() && self.over.is_none() && !queue.iter().any(Decision::yours);
        let cards = if only_waits { vec![] } else { cards };
        let label = self.queue_label(if only_waits { "Your answers" } else { "Needs you" }, &queue, cx);
        if before || !queue.is_empty() || waits.is_some() || self.over.is_some() {
            items.push(v_flex().w_full().gap(px(10.0)).child(label).children(cards).children(waits).into_any_element());
        }
        // What the user put on hold here: listed, not counted.
        let held: Vec<Decision> = self.held_decisions(cx).into_iter().filter(|d| d.in_space(name)).collect();
        if !held.is_empty() {
            let cards = self.held_items(&held, cx);
            items.push(bay(&format!("On hold · {}", held.len()), cards));
        }
        let yours = std::mem::take(&mut items);
        // What waits to go to its sessions (their turn to end): here, not in the conversation.
        let pending = self.waiting_to_send(Some(name), cx);
        items.extend(self.waiting_bay(&pending, false, cx));

        let sends = std::mem::take(&mut items);
        if !m.requests.is_empty() {
            let rows = m.requests.iter().enumerate().map(|(i, r)| {
                let mark = match () {
                    // Dropped: over, and not done.
                    _ if !before && r.dropped() => mark_box(Some(div().text_color(g.muted).child("–").into_any_element())).into_any_element(),
                    _ => sign(if r.finished() { Chip::Done } else { Chip::Working }, 22.0, format!("request-{i}")),
                };
                lrow(mark, nm(&r.title).into_any_element(), Some(pg(&r.progress(), false)), vec![])
            });
            let rows = v_flex().gap(px(2.0)).children(rows).into_any_element();
            // (Folded, the line over it says what it is.)
            items.push(if before { bay("Requests", vec![rows]) } else { rows });
        }

        let requests = std::mem::take(&mut items);
        let workers: Vec<Member> = m.workers().into_iter().cloned().collect();
        // Each one's Claude account, and what the account failover did with it (`accounts`).
        let (board, groups) = self.usage_now(cx);
        let now = crate::history::now_ms();
        let here = groups.into_iter().find(|g| g.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(name)));
        let seat = |addr: &str| here.as_ref().and_then(|g| g.seats.iter().find(|s| s.address == addr));
        // Its own tower first, with its account.
        let tower_row = here.as_ref().and_then(|g| g.seats.iter().find(|s| s.tower)).map(|t| {
            let label = if t.name.is_empty() { t.address.clone() } else { t.name.clone() };
            lrow(
                super::accounts::tower_mark(&g),
                nm(&label).truncate().into_any_element(),
                Some(pg("this space's tower", false)),
                vec![super::accounts::seat_line(t, board.as_ref(), now)],
            )
            .into_any_element()
        });
        if workers.is_empty() {
            let mut list = vec![];
            list.extend(tower_row);
            list.push(empty_box("No session is open here."));
            items.push(bay("Sessions", list));
        } else {
            let mut rows: Vec<AnyElement> = vec![];
            let mut tower_row = tower_row;
            if before {
                rows.extend(tower_row.take());
            }
            for (i, s) in workers.iter().enumerate() {
                if !before {
                    rows.push(self.session_row(name, s, seat(&s.address), accounts_differ(&workers), now, cx));
                    continue;
                }
                let label = if s.name.is_empty() { s.address.clone() } else { s.name.clone() };
                let mut under: Vec<AnyElement> = vec![];
                // Its brief: its "now" always, the whole on "Brief ▾" (`crate::briefs`).
                if let Some(b) = &s.brief {
                    under.push(self.session_brief(&s.address, b, cx));
                }
                // Its last words: as its hooks heard them, else from the history (its brief says them when it has one).
                if s.brief.is_none()
                    && let Some(words) = s.last_words().or_else(|| last_words(&self.entries, &s.address))
                {
                    under.push(div().text_size(px(13.0)).line_height(px(18.0)).text_color(g.muted).map(look::lines(2)).child(words).into_any_element());
                }
                // How its turn goes while it works (amber once quiet a while).
                if let Some(p) = s.progress.as_ref().filter(|_| s.status == "working") {
                    under.push(progress_line(p, now));
                }
                // Its task list, working or not: a line, a click opens it whole.
                if let Some(t) = s.tasks.clone() {
                    under.push(self.tasks_block(&s.address, &t, cx));
                }
                // A browser it uses now (amber when another session shares the user's).
                if let Some(b) = &s.browser {
                    let colour = if b.shared_with.is_empty() { CYAN } else { AMBER };
                    under.push(div().text_size(px(12.5)).line_height(px(17.0)).text_color(rgb(colour)).map(look::lines(2)).child(b.line.clone()).into_any_element());
                }
                // A job it left running: what, since when, its last progress (amber when quiet).
                if let Some(j) = s.job.as_ref().filter(|j| !s.brief.as_ref().is_some_and(|b| b.now.starts_with(j.line.trim_end_matches('.')))) {
                    let colour = if j.stuck { AMBER } else { CYAN };
                    under.push(div().text_size(px(12.5)).line_height(px(17.0)).text_color(rgb(colour)).map(look::lines(2)).child(j.line.clone()).into_any_element());
                }
                let place = s.place();
                if !place.is_empty() {
                    under.push(div().font_family("Menlo").text_size(px(11.5)).line_height(px(17.0)).text_color(g.faint).child(place).into_any_element());
                }
                if let Some(seat) = seat(&s.address) {
                    under.push(super::accounts::seat_line(seat, board.as_ref(), now));
                }
                let to = Scope::Session { space: name.to_string(), addr: s.address.clone() };
                rows.push(
                    lrow(
                        session_mark(if s.runs_job() { "working" } else { &s.status }, format!("session-pulse-{i}")),
                        nm(&label).truncate().into_any_element(),
                        Some(pg(status_word(s.status_shown()), false)),
                        under,
                    )
                        .id(SharedString::from(format!("session-{}", s.address)))
                        .reach()
                        .cursor_pointer()
                        .hover(|st| st.bg(rgba(SOFT)))
                        .on_click(cx.listener(move |this, _, _, cx| this.nav_to(to.clone(), cx)))
                        .into_any_element(),
                );
            }
            if before {
                items.push(bay("Sessions", vec![v_flex().gap(px(2.0)).children(rows).into_any_element()]));
            } else {
                let lines = rows.into_iter().enumerate().map(|(i, r)| div().w_full().when(i > 0, |el| el.border_t_1().border_color(rgba(LINE))).child(r));
                items.push(bay("Sessions", vec![v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT)).children(lines).into_any_element()]));
                // Its own tower runs beside them: named under the list, not in it.
                let its = here.as_ref().and_then(|g| g.seats.iter().find(|s| s.tower));
                let trouble = tower_trouble(&m, its, now);
                // (What keeps it from going on is said under the space's name.)
                items.extend(its.filter(|_| trouble.is_none()).map(|t| {
                    let on = t.account.as_deref().map(|a| format!(" on {a}")).unwrap_or_default();
                    div().px(px(4.0)).text_size(px(12.5)).text_color(g.muted).child(format!("It has its own tower{on}.")).into_any_element()
                }));
            }
        }

        let sessions = std::mem::take(&mut items);
        // What its sessions wrote to each other: the latest of it, each message whole a click away.
        let thread = model::thread(self.tower.read(cx).state.as_ref().unwrap_or(&serde_json::Value::Null), name);
        if !thread.is_empty() {
            let count = thread.len().max(m.thread_count);
            items.push(self.thread_view(name, &thread, count, cx));
        }
        let thread_part = std::mem::take(&mut items);
        if before {
            return (head, [asks, brief, goal, plan, goal_form, said, switched, prs, closing, yours, sends, requests, sessions, thread_part].into_iter().flatten().collect());
        }
        // What needs you, then what goes on, then the rest, a line each until it is opened.
        let block = |parts: Vec<AnyElement>| v_flex().w_full().gap(px(10.0)).children(parts).into_any_element();
        let mut top: Vec<AnyElement> = [switches].into_iter().flatten().collect();
        if options {
            top.extend(switched);
        }
        // (What comes by itself stands under the cards, so it doesn't push them.)
        top.extend([asks, goal_form].into_iter().flatten());
        let mut rest: Vec<AnyElement> = vec![];
        if !plan.is_empty() {
            rest.push(self.folded("space:plan", plan_line, block(plan), cx));
        }
        if !prs.is_empty() {
            rest.push(self.folded("space:prs", prs_line, block(prs), cx));
        }
        if !requests.is_empty() {
            rest.push(self.folded("space:requests", worst::requests(&m.requests), block(requests), cx));
        }
        if !sends.is_empty() {
            rest.push(self.folded("space:sends", worst::sends(&pending), block(sends), cx));
        }
        if !thread_part.is_empty() {
            rest.push(self.folded("space:thread", (super::card::Tone::Plain, format!("{} between its sessions", if m.thread_count.max(thread.len()) == 1 { "1 message".into() } else { format!("{} messages", m.thread_count.max(thread.len())) })), block(thread_part), cx));
        }
        let rest = (!rest.is_empty()).then(|| v_flex().w_full().gap(px(4.0)).children(rest).into_any_element());
        // Side by side when both have room, as All spaces has it.
        if self.full.as_ref().map(|f| f.pane_w).unwrap_or(900.0) >= super::window::TWO_COLUMNS {
            let col = |parts: Vec<AnyElement>| v_flex().flex_1().min_w_0().gap(px(20.0)).children(parts);
            let left = [yours, said, closing, sessions].into_iter().flatten().collect();
            let right = [brief, goal].into_iter().flatten().chain(rest).collect();
            top.push(h_flex().w_full().gap(px(22.0)).items_start().child(col(left)).child(col(right)).into_any_element());
        } else {
            top.extend([yours, said, closing, sessions, brief, goal].into_iter().flatten().chain(rest));
        }
        (head, top)
    }
}

impl Panel {
    /// "Where we are": a space's brief, a line per part (waits in amber,
    /// risks in rose), when it last changed, and its earlier versions on request.
    fn brief_card(&mut self, space: &str, b: &crate::briefs::SpaceBrief, below: &[String], cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let key = format!("space:{space}");
        let open = self.full.as_ref().is_some_and(|f| f.briefs_open.contains(&key));
        let mut col = v_flex().gap(px(5.0)).w_full();
        for (label, text) in crate::briefs::space_lines_above(b, below) {
            // Its goal is in the goal card just below: here its stage.
            let (label, text) = if label == "Goal" { ("Stage", b.stage.clone()) } else { (label, text) };
            let colour = match label {
                "Waiting for you" => rgb(AMBER).into(),
                "Risks" => rgb(0xff8f8f).into(),
                _ => g.text,
            };
            col = col.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.0))
                    .text_size(px(13.5))
                    .line_height(px(19.0))
                    .child(div().flex_none().w(px(112.0)).font_weight(FontWeight::SEMIBOLD).text_color(g.muted).child(label))
                    .child(div().flex_1().min_w_0().text_color(colour).child(text)),
            );
        }
        let earlier = b.history.len().saturating_sub(1);
        let changed = if b.changed_ms > 0 { format!("changed {}", crate::phone::ago(b.changed_ms)) } else { String::new() };
        let k = key.clone();
        let foot = h_flex()
            .gap(px(10.0))
            .text_size(px(12.0))
            .text_color(g.faint)
            .child(changed)
            .when(earlier > 0, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("brief-history-{space}")))
                        .reach()
                        .cursor_pointer()
                        .text_color(rgb(CYAN))
                        .child(if open { "Hide earlier ▴".to_string() } else { format!("{earlier} earlier ▾") })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(f) = this.full.as_mut()
                                && !f.briefs_open.remove(&k)
                            {
                                f.briefs_open.insert(k.clone());
                            }
                            cx.notify();
                        })),
                )
            });
        let mut body = vec![col.into_any_element(), foot.into_any_element()];
        if open {
            for v in b.history.iter().skip(1) {
                body.push(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(17.0))
                        .text_color(g.muted)
                        .child(format!("{}: {}", crate::phone::ago(v.at_ms), v.text))
                        .into_any_element(),
                );
            }
        }
        bay("Where we are", vec![v_flex().gap(px(6.0)).w_full().px(px(4.0)).children(body).into_any_element()])
    }

    /// Under a session's row: its brief's "now" (what it is doing), and the
    /// whole of it on "Brief ▾" (asked, done, next, stuck).
    /// A session's task list (Claude Code's own): one line collapsed ("3 of
    /// 6 done · now: Running the training"), a click opens it whole: each
    /// task done (✓), at work (◼, in its own words) or open (◻).
    pub(super) fn tasks_block(&mut self, address: &str, t: &crate::progress::TaskList, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let open = self.full.as_ref().is_some_and(|f| f.tasks_open.contains(address));
        let a = address.to_string();
        let head = div()
            .id(SharedString::from(format!("tasks-{address}")))
            .reach()
            .cursor_pointer()
            .text_size(px(12.5))
            .line_height(px(17.0))
            .text_color(rgb(CYAN))
            .map(look::lines(2))
            .child(format!("{} Tasks: {}", if open { "▾" } else { "▸" }, t.line))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if let Some(f) = this.full.as_mut()
                    && !f.tasks_open.remove(&a)
                {
                    f.tasks_open.insert(a.clone());
                }
                cx.notify();
            }));
        if !open {
            return head.into_any_element();
        }
        let rows = t.items.iter().map(|i| {
            let (mark, colour, words) = match i.status.as_str() {
                "completed" => ("✓", g.faint, i.subject.clone()),
                "in_progress" => ("◼", rgb(CYAN).into(), if i.active.trim().is_empty() { i.subject.clone() } else { i.active.clone() }),
                _ => ("◻", g.muted, i.subject.clone()),
            };
            h_flex()
                .gap(px(8.0))
                .items_start()
                .text_size(px(12.5))
                .line_height(px(17.0))
                .text_color(colour)
                .child(div().flex_none().w(px(14.0)).child(mark))
                .child(div().flex_1().min_w_0().map(look::lines(2)).child(words))
                .into_any_element()
        });
        v_flex().gap(px(2.0)).child(head).child(v_flex().pl(px(4.0)).gap(px(2.0)).children(rows)).into_any_element()
    }

    /// A session in its space (the new look): what it does now and its step.
    /// All else about it is in its own view, a click away.
    fn session_row(&mut self, space: &str, s: &Member, seat: Option<&Seat>, differ: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let label = if s.name.is_empty() { s.address.clone() } else { s.name.clone() };
        let progress = s.progress.as_ref().filter(|_| s.status == "working");
        let words = super::day::doing_of(s).or_else(|| s.last_words()).or_else(|| last_words(&self.entries, &s.address)).map(|w| super::card::plain(w.trim().trim_matches('"')));
        let say_account = differ && seat.is_some_and(|x| x.account.is_some());
        let mut meta: Vec<String> = vec![status_word(s.status_shown()).to_string()];
        if say_account {
            meta.extend(s.account.as_ref().map(|a| format!("on {a}")));
        }
        let troubles = session_troubles(s, seat, now);
        let steps = progress.and_then(|p| p.step.zip(p.steps)).filter(|(_, of)| *of > 1);
        let to = Scope::Session { space: space.to_string(), addr: s.address.clone() };
        h_flex()
            .id(SharedString::from(format!("session-{}", s.address)))
            .reach()
            .w_full()
            .gap(px(9.0))
            .px(px(12.0))
            .py(px(9.0))
            .items_start()
            .rounded(px(12.0))
            .cursor_pointer()
            .hover(|st| st.bg(rgba(SOFT)))
            .child(match s.status.as_str() {
                "working" | "blocked" => session_mark(&s.status, format!("session-dot-{}", s.address)),
                _ if s.runs_job() => session_mark("working", format!("session-dot-{}", s.address)),
                _ => mark_box(Some(div().size(px(8.0)).rounded_full().border_1().border_color(g.faint).into_any_element())).into_any_element(),
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(div().flex_1().min_w_0().truncate().text_size(px(14.0)).line_height(px(20.0)).font_weight(FontWeight::SEMIBOLD).child(label))
                            .children(steps.map(|(at, of)| super::day::step_bar(at, of))),
                    )
                    .children(words.filter(|w| !w.is_empty()).map(|w| div().text_size(px(13.0)).line_height(px(18.0)).map(look::lines(2)).child(w)))
                    .child(
                        h_flex()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .line_height(px(17.0))
                            .text_color(g.muted)
                            .child(meta.join(" · "))
                            .flex_wrap()
                            .children(troubles.into_iter().map(|(t, color)| div().text_color(rgb(color)).child(format!("· {t}")))),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.nav_to(to.clone(), cx)))
            .into_any_element()
    }

    fn session_brief(&mut self, address: &str, b: &crate::briefs::SessionBrief, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let open = self.full.as_ref().is_some_and(|f| f.briefs_open.contains(address));
        let lines = crate::briefs::session_lines(b);
        let a = address.to_string();
        let toggle = div()
            .id(SharedString::from(format!("brief-{address}")))
            .reach()
            .flex_none()
            .cursor_pointer()
            .text_size(px(12.0))
            .text_color(rgb(CYAN))
            .child(if open { "Brief ▴" } else { "Brief ▾" })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if let Some(f) = this.full.as_mut()
                    && !f.briefs_open.remove(&a)
                {
                    f.briefs_open.insert(a.clone());
                }
                cx.notify();
            }));
        let now = lines.iter().find(|(l, _)| *l == "Now").map(|(_, t)| t.clone()).unwrap_or_default();
        let mut col = v_flex().gap(px(2.0)).w_full().child(
            h_flex()
                .gap(px(8.0))
                .items_start()
                .child(div().flex_1().min_w_0().text_size(px(13.0)).line_height(px(18.0)).text_color(g.text).map(look::lines(2)).child(now))
                .child(toggle),
        );
        if open {
            for (label, text) in lines.into_iter().filter(|(l, _)| *l != "Now") {
                let colour = if label == "Stuck" { rgb(AMBER).into() } else { g.muted };
                col = col.child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(colour).child(format!("{label}: {text}.")));
            }
        }
        col.into_any_element()
    }

    /// "Between sessions": the latest messages, newest last, each with who
    /// wrote it to whom and when. A long one shows its first lines; a click
    /// (or "Show all") shows it whole, with a way to copy it. "Earlier"
    /// shows the rest the state holds; Record has all of it.
    fn thread_view(&mut self, space: &str, thread: &[model::Message], count: usize, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let (earlier, open, copied, text_w) = match self.full.as_ref() {
            Some(f) => (f.thread_earlier.contains(space), f.thread_open.clone(), f.copied.clone(), f.text_w),
            None => (false, Default::default(), None, 600.0),
        };
        let from = if earlier { 0 } else { thread.len().saturating_sub(THREAD_ROWS) };
        let label = if count == 1 { "Between sessions · 1 message".to_string() } else { format!("Between sessions · {count} messages") };
        let link = |id: SharedString, text: String| {
            div().id(id).px(px(4.0)).text_size(px(12.0)).text_color(g.faint).cursor_pointer().hover(|s| s.text_color(rgb(CYAN))).child(text)
        };
        let sp = space.to_string();
        let head = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(bay_label(&label).flex_1().min_w(px(200.0)))
            .when(from > 0, |el| {
                el.child(link("thread-earlier".into(), format!("{from} earlier")).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(f) = this.full.as_mut() {
                        f.thread_earlier.insert(sp.clone());
                    }
                    cx.notify();
                })))
            })
            .child(link("thread-record".into(), "All of it in Record ›".into()).on_click(cx.listener(|this, _, _, cx| this.nav_to(Scope::Record, cx))));
        let rows = thread[from..].iter().map(|msg| {
            let key = thread_key(msg);
            let long = msg_is_long(&said_text(&msg.text), text_w);
            // `HERDER_TOWER_ORB_THREAD=open`: every message whole, to look at it with test data.
            let whole = !long || open.contains(&key) || std::env::var("HERDER_TOWER_ORB_THREAD").is_ok_and(|v| v == "open");
            let (who_from, who_to) = msg.names_in(space);
            let k_open = key.clone();
            let toggle = cx.listener(move |this, _, _, cx| {
                if let Some(f) = this.full.as_mut()
                    && !f.thread_open.remove(&k_open)
                {
                    f.thread_open.insert(k_open.clone());
                }
                cx.notify();
            });
            let body = div()
                .id(SharedString::from(format!("thread-body-{key}")))
                .reach()
                .w_full()
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(if msg.delivered { g.text } else { g.muted })
                .when(!whole, |el| el.line_clamp(4).text_ellipsis())
                .when(long, |el| el.cursor_pointer())
                .child(said_text(&msg.text));
            let body = if long { body.on_click(toggle).into_any_element() } else { body.into_any_element() };
            let (k_copy, text) = (key.clone(), said_text(&msg.text));
            let k_more = key.clone();
            h_flex()
                .w_full()
                .items_start()
                .gap(px(10.0))
                .p(px(12.0))
                .rounded(px(14.0))
                .bg(rgba(SOFT))
                .border_1()
                .border_color(rgba(if whole && long { LINE } else { 0xffffff0d }))
                // Who wrote it, in that session's colour (the same in every message).
                .child(div().w(px(3.0)).flex_none().self_stretch().rounded_full().bg(rgb(sender_colour(&msg.from))))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.0))
                        .child(
                            h_flex()
                                .w_full()
                                .items_start()
                                .gap(px(10.0))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_x(px(6.0))
                                        .text_size(px(13.0))
                                        .line_height(px(18.0))
                                        .child(div().font_weight(FontWeight::SEMIBOLD).child(who_from))
                                        .child(div().text_color(g.faint).child("→"))
                                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(g.muted).child(who_to)),
                                )
                                .when(!msg.delivered, |el| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .px(px(8.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(rgb(AMBER))
                                            .text_size(px(11.0))
                                            .text_color(rgb(AMBER))
                                            .child("Not delivered"),
                                    )
                                })
                                .child(div().flex_none().text_size(px(12.0)).line_height(px(18.0)).text_color(g.faint).child(when_said(msg.at))),
                        )
                        .child(body)
                        .when(long, |el| {
                            el.child(
                                h_flex()
                                    .gap(px(4.0))
                                    .ml(px(-4.0))
                                    .child(link(SharedString::from(format!("thread-more-{k_more}")), if whole { "Show less".into() } else { "Show all".into() }).on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if let Some(f) = this.full.as_mut()
                                                && !f.thread_open.remove(&k_more)
                                            {
                                                f.thread_open.insert(k_more.clone());
                                            }
                                            cx.notify();
                                        },
                                    )))
                                    .when(whole, |el| {
                                        let said = copied.as_deref() == Some(k_copy.as_str());
                                        el.child(link(SharedString::from(format!("thread-copy-{k_copy}")), if said { "Copied".into() } else { "Copy".into() }).on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                                                if let Some(f) = this.full.as_mut() {
                                                    f.copied = Some(k_copy.clone());
                                                }
                                                cx.notify();
                                            },
                                        )))
                                    }),
                            )
                        }),
                )
                .into_any_element()
        });
        v_flex().w_full().gap(px(10.0)).child(head).child(v_flex().w_full().gap(px(8.0)).children(rows)).into_any_element()
    }
}

/// A message's own key in the view (what is open, what was copied).
fn thread_key(m: &model::Message) -> String {
    format!("{}-{}-{}", m.at, m.from, m.to)
}

/// What a message says, without the "From t7r (Android). " it opens with:
/// the row names who wrote it already. Only an opening the tower reads as
/// a session's signature (`peers::sender_in`) goes: "From t7h: …", "From
/// t2. …", "From t7r (Android). …", "From Shop › web (t7h): …".
fn said_text(text: &str) -> String {
    let t = text.trim();
    if crate::peers::sender_in(t).is_none() {
        return t.to_string();
    }
    let head: String = t.lines().next().unwrap_or("").chars().take(200).collect();
    // Where the signature ends: its first ": " or ". ", or past the brackets that come before it.
    let Some(stop) = [": ", ". "].iter().filter_map(|p| head.find(p)).min() else { return t.to_string() };
    let rest = match head[..stop].find('(') {
        Some(open) => match head[open..].find(')') {
            Some(close) => t[open + close + 1..].trim_start_matches([':', '.']),
            None => return t.to_string(),
        },
        None => &t[stop + 2..],
    };
    let rest = rest.trim();
    if rest.is_empty() { t.to_string() } else { rest.to_string() }
}

/// Longer than the four lines a message shows, at `width` points across:
/// its lines as they wrap, at a little more than the 13-point text's
/// average letter, so a message that might be cut is always offered whole.
fn msg_is_long(text: &str, width: f32) -> bool {
    let per_line = ((width / 7.0) as usize).max(30);
    let lines: usize = text.trim().lines().map(|l| l.chars().count().div_ceil(per_line).max(1)).sum();
    lines > 4
}

/// "7:50 PM · 12m ago" today, else the day and the time.
pub(super) fn when_said(at: u64) -> String {
    if at == 0 {
        return String::new();
    }
    let day = super::day_label(at);
    if day == "Today" { format!("{} · {}", super::clock(at), super::ago(at)) } else { format!("{day}, {}", super::clock(at)) }
}

/// A session's colour in the thread, the same for it in every message.
fn sender_colour(address: &str) -> u32 {
    const COLOURS: [u32; 5] = [CYAN, AMBER, 0xb9a7ff, 0x8fe3b0, 0xff9fb2];
    let n = address.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    COLOURS[n as usize % COLOURS.len()]
}

/// How the goal now came to be, and the versions before it (newest first):
/// the history's last version is the goal now when it says the same.
pub(super) fn goal_versions<'a>(goal: &str, done_when: &str, history: &'a [GoalStep]) -> (Option<&'a GoalStep>, Vec<&'a GoalStep>) {
    match history.split_last() {
        Some((last, before)) if last.goal.trim() == goal.trim() && last.done_when.trim() == done_when.trim() => (Some(last), before.iter().rev().collect()),
        _ => (None, history.iter().rev().collect()),
    }
}

/// `HERDER_TOWER_ORB_GOALS=open` (looking at it with test data): every Goal
/// card shows its earlier versions.
fn goals_open_from_start() -> bool {
    std::env::var("HERDER_TOWER_ORB_GOALS").is_ok_and(|v| v.trim() == "open")
}

/// The head of the Goal card: "updated by your request at 3:55 PM" (none
/// when how it was set isn't known; `first`: it is the goal the space began
/// with).
pub(super) fn goal_said(now: Option<&GoalStep>, first: bool) -> Option<String> {
    let s = now.filter(|s| s.at_ms > 0)?;
    Some(format!("{} at {}", s.words(first), super::talk::when(s.at_ms)))
}

/// What a goal does to a space opened by a chat (`Mission::chat`), under
/// its name: none for any other space.
pub(super) fn chat_line(m: &Mission) -> Option<&'static str> {
    if !m.chat || m.standing || m.goal.trim().is_empty() {
        return None;
    }
    Some(match m.goal_set_by_user() {
        false => "Goal written from your requests. Sessions keep working in the checkout, and it won't close on this goal until you set one.",
        true => "Sessions here keep working in the checkout.",
    })
}

impl Panel {
    /// How the tower drives the space: what it does now, the latest step it
    /// handed out, and the user's stop or go.
    fn drive_card(&self, space: &str, d: &model::Driving, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let color = match d.state.as_str() {
            "yours" => rgb(AMBER).into(),
            "driving" | "finished" => rgb(CYAN).into(),
            _ => g.muted,
        };
        let now = crate::history::now_ms();
        let (label, waits, asking) = self.full.as_ref().map_or(("", true, false), |f| {
            let mut all = f.drive_buttons.borrow_mut();
            let b = all.entry(space.to_string()).or_default();
            (b.show(d.button(), now), b.waits(), b.asking)
        });
        let off = busy || waits;
        let place = format!("space:{space}");
        let press = |yes: bool| {
            let name = space.to_string();
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut Context<Self>| {
                let done = this.full.as_ref().and_then(|f| f.drive_buttons.borrow_mut().get_mut(&name).map(|b| b.press(yes, crate::history::now_ms())));
                if let Some(model::DrivePress::Run(verb)) = done {
                    let n = name.clone();
                    this.run(&format!("space:{name}"), vec!["drive".into(), verb.into(), name.clone()], cx, move |this, result, _| {
                        if result.is_err()
                            && let Some(b) = this.full.as_ref().map(|f| f.drive_buttons.borrow_mut()).as_mut().and_then(|all| all.get_mut(&n))
                        {
                            b.failed();
                        }
                    });
                }
                cx.notify();
            })
        };
        let step = d.next.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let to = [d.next_to.clone().filter(|s| !s.is_empty()).map(|s| format!("to {s}")), d.next_ms.map(crate::phone::ago)].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        v_flex()
            .w_full()
            .px(px(16.0))
            .py(px(14.0))
            .gap(px(8.0))
            .rounded(px(18.0))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_none().size(px(7.0)).rounded_full().bg(color))
                    .child(div().flex_1().min_w_0().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(d.title()))
                    .when(!asking, |el| el.child(mbtn("drive-switch", label, false, None).when(off, |el| el.opacity(0.5)).when(!off, |el| el.on_click(press(false))))),
            )
            // Refused: said by the button.
            .children(self.said(&place))
            .when(asking, |el| {
                let no = space.to_string();
                el.child(div().text_size(px(13.5)).line_height(px(20.0)).text_color(g.text).child("Work on it again? What was shown as done is checked anew.")).child(
                    acts_row().child(mbtn("drive-again", "Work on it again", false, None).on_click(press(true))).child(mbtn("drive-leave", "Leave it", false, None).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(b) = this.full.as_ref().map(|f| f.drive_buttons.borrow_mut()).as_mut().and_then(|all| all.get_mut(&no)) {
                            b.asking = false;
                        }
                        cx.notify();
                    }))),
                )
            })
            .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).child(d.words.clone().filter(|w| !w.trim().is_empty()).unwrap_or_else(|| d.line.clone())))
            .children(step.map(|s| {
                v_flex()
                    .pt(px(2.0))
                    .gap(px(3.0))
                    .child(h_flex().flex_wrap().items_center().gap(px(6.0)).child(bay_label("Next step").px(px(0.0))).child(div().text_size(px(12.0)).text_color(g.faint).child(to.clone())))
                    .child(div().text_size(px(13.5)).line_height(px(20.0)).text_color(g.text).child(crate::launch::clip_words(s, 320)))
            }))
            .into_any_element()
    }

    /// A space's Goal card: who last set the goal and when ("updated by
    /// your request at 3:55 PM"), the goal, what counts as done as a list,
    /// the request that changed it; and its earlier versions, folded.
    fn goal_card(&self, m: &Mission, cx: &mut Context<Self>) -> AnyElement {
        let flat = !crate::orb::look::before();
        let g = glass();
        let (now, earlier) = goal_versions(&m.goal, &m.done_when, &m.goal_history);
        let open = self.full.as_ref().is_some_and(|f| f.goals_open.contains(&m.name)) || goals_open_from_start();
        let name = m.name.clone();
        let quote = |text: &str| format!("“{}”", crate::launch::clip_words(text.trim(), 220));
        let version = |s: &GoalStep| {
            v_flex()
                .gap(px(3.0))
                .pl(px(12.0))
                .border_l_2()
                .border_color(rgba(LINE))
                .child(div().text_size(px(12.0)).text_color(g.faint).child(format!("{} · {}", super::talk::when(s.at_ms), s.words(m.goal_history.first().is_some_and(|f| std::ptr::eq(f, s))))))
                .child(div().text_size(px(13.5)).line_height(px(19.0)).text_color(g.muted).child(s.goal.clone()))
                .when(!s.done_when.trim().is_empty(), |el| el.child(div().text_size(px(12.0)).line_height(px(17.0)).text_color(g.faint).child(format!("Done when: {}", s.done_when.trim()))))
                .when(s.by == "request" && !s.request.trim().is_empty(), |el| {
                    el.child(div().text_size(px(12.0)).line_height(px(17.0)).text_color(g.faint).child(format!("Your request: {}", quote(&s.request))))
                })
        };
        // Each done-when, ticked with what shows it once it is met.
        let shown = m.drive.as_ref().map(|d| d.items.as_slice()).unwrap_or_default();
        let done: Vec<(String, Option<String>)> = crate::drive::done_items(m.done_when.trim())
            .into_iter()
            .map(|t| {
                let by = shown.iter().find(|i| i.met && i.text == t).map(|i| i.evidence.clone().unwrap_or_default());
                (t, by)
            })
            .collect();
        let n = earlier.len();
        v_flex()
            .w_full()
            .px(px(16.0))
            .py(px(14.0))
            .gap(px(10.0))
            .rounded(px(if flat { 14.0 } else { 18.0 }))
            .bg(rgba(if flat { SOFT } else { CARD }))
            // (Only what asks for an answer has a card's edge.)
            .when(!flat, |el| el.border_1().border_color(rgba(LINE)))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(bay_label("Goal").px(px(0.0)))
                    .children(goal_said(now, earlier.is_empty()).map(|said| div().text_size(px(12.0)).text_color(g.faint).child(said))),
            )
            .child(div().text_size(px(if flat { 14.0 } else { 16.0 })).line_height(px(if flat { 20.0 } else { 23.0 })).font_weight(FontWeight::SEMIBOLD).text_color(g.text).child(m.goal.trim().to_string()))
            .children(now.filter(|s| s.by == "request" && !s.request.trim().is_empty()).map(|s| {
                let why = if s.why.trim().is_empty() { String::new() } else { format!(" ({})", s.why.trim().trim_end_matches('.')) };
                div().text_size(px(12.5)).line_height(px(18.0)).text_color(g.muted).child(format!("Your request: {}{why}", quote(&s.request)))
            }))
            .when(!done.is_empty(), |el| {
                el.child(div().pt(px(4.0)).child(bay_label("Done when").px(px(0.0)))).child(v_flex().gap(px(8.0)).children(done.into_iter().map(|(d, by)| {
                    h_flex()
                        .items_start()
                        .gap(px(10.0))
                        .text_size(px(13.5))
                        .line_height(px(20.0))
                        .child(match by {
                            Some(_) => div().flex_none().text_color(rgb(CYAN)).child("✓"),
                            None => div().flex_none().text_color(g.faint).child("•"),
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_color(g.text).child(d))
                                .children(by.filter(|b| !b.trim().is_empty()).map(|b| div().text_size(px(12.0)).line_height(px(17.0)).text_color(g.faint).child(crate::launch::clip_words(b.trim(), 220)))),
                        )
                })))
            })
            .when(n > 0, |el| {
                el.child(
                    h_flex().pt(px(2.0)).child(
                        tg("goal-earlier", &format!("{} earlier version{}", n, if n == 1 { "" } else { "s" }), open).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(full) = this.full.as_mut()
                                && !full.goals_open.remove(&name)
                            {
                                full.goals_open.insert(name.clone());
                            }
                            cx.notify();
                        })),
                    ),
                )
                .when(open, |el| el.child(v_flex().gap(px(10.0)).children(earlier.into_iter().map(version))))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_goal_card_says_how_the_goal_came_to_be_and_folds_the_versions_before() {
        let step = |goal: &str, by: &str, at_ms: u64| GoalStep { goal: goal.into(), by: by.into(), at_ms, ..Default::default() };
        let h = vec![step("Export cases as PDF", "launch", 1), step("Export cases as PDF and CSV", "request", 2)];
        let (now, earlier) = goal_versions("Export cases as PDF and CSV", "", &h);
        assert_eq!(now.map(|s| s.by.as_str()), Some("request"));
        assert_eq!(earlier.iter().map(|s| s.goal.as_str()).collect::<Vec<_>>(), ["Export cases as PDF"]);
        assert!(goal_said(now, false).unwrap().starts_with("updated by your request at "));
        // A goal the history doesn't end with (set by an older tower): every version is an earlier one.
        let (now, earlier) = goal_versions("Something else", "", &h);
        assert!(now.is_none() && earlier.len() == 2 && goal_said(now, false).is_none());
        assert_eq!(step("x", "you", 1).by_words(), "set by you");
    }

    #[test]
    fn a_message_is_long_when_it_wraps_past_four_lines_at_the_window_width() {
        let text = "word ".repeat(74); // 370 letters
        assert!(!msg_is_long(&text, 800.0), "about 3 lines in a wide window");
        assert!(msg_is_long(&text, 500.0), "about 6 lines in a narrow one");
        assert!(msg_is_long("a\nb\nc\nd\ne", 800.0), "five short lines");
        assert!(!msg_is_long("a\nb\nc\nd", 800.0));
    }

    #[test]
    fn a_message_says_what_it_says_without_who_wrote_it() {
        assert_eq!(said_text("From t7r (Android). Checked against the real tower."), "Checked against the real tower.");
        assert_eq!(said_text("From t7p (Mac tower): installed."), "installed.");
        assert_eq!(said_text("From t2. The build is green"), "The build is green");
        // Not an opening of that shape: as it is.
        assert_eq!(said_text("From now on, run the tests first."), "From now on, run the tests first.");
        assert_eq!(said_text("From t7r (Android)."), "From t7r (Android).");
        assert_eq!(said_text("  The api is on 3001 "), "The api is on 3001");
        assert_eq!(said_text("From Shop › web (t7h): the build is green"), "the build is green");
        assert_eq!(said_text("From t7h: fixed (see PR 12). Next is the editor."), "fixed (see PR 12). Next is the editor.");
        assert_eq!(said_text("From the orb session: hello"), "From the orb session: hello", "not a session's signature");
    }

    #[test]
    fn the_drive_card_says_what_the_tower_does_and_offers_the_other_word() {
        let of = |state: &str| model::Driving { state: state.into(), ..Default::default() };
        assert_eq!((of("driving").title(), of("driving").can_stop()), ("The tower is driving", true));
        assert_eq!((of("yours").title(), of("yours").can_stop()), ("The tower waits for you", true));
        assert_eq!((of("stopped").title(), of("stopped").can_stop()), ("Not driven: you stopped it", false));
        assert!(!of("finished").can_stop());
    }

    /// A second press never undoes the first, however fast the state follows.
    #[test]
    fn a_double_press_on_the_drive_button_stops_and_does_not_start_again() {
        use model::{DriveButton, DrivePress, DriveWord};
        const T: u64 = 1_000_000;
        // The state follows at once: 60, 250 and 450 ms after the press the button's word is too new.
        for gap in [60, 250, 450] {
            let mut b = DriveButton::default();
            assert_eq!(b.show(DriveWord::Stop, T), "Stop driving");
            assert_eq!(b.press(false, T + 10), DrivePress::Run("stop"));
            assert_eq!(b.show(DriveWord::Go, T + 20), "Drive it again");
            assert_eq!(b.press(false, T + 10 + gap), DrivePress::Nothing, "{gap} ms");
            assert_eq!(b.press(false, T + 20 + model::UNREAD_MS), DrivePress::Run("go"), "read, and pressed");
        }
        // It follows a second late: "Stopping…" until then, and no press counts.
        let mut b = DriveButton::default();
        b.show(DriveWord::Stop, T);
        b.press(false, T);
        assert_eq!((b.show(DriveWord::Stop, T + 900), b.press(false, T + 1_200)), ("Stopping…", DrivePress::Nothing));
        assert_eq!(b.show(DriveWord::Go, T + 1_300), "Drive it again");
        // Refused: it can be pressed again.
        let mut b = DriveButton::default();
        b.show(DriveWord::Stop, T);
        b.press(false, T);
        b.failed();
        assert_eq!((b.show(DriveWord::Stop, T + 50), b.press(false, T + 700)), ("Stop driving", DrivePress::Run("stop")));
        // A met goal is asked about first, and the answer isn't the second half of a double click.
        let mut b = DriveButton::default();
        b.show(DriveWord::Again, T);
        assert_eq!((b.press(false, T + 1_000), b.asking), (DrivePress::Ask, true));
        assert_eq!(b.press(true, T + 1_300), DrivePress::Nothing);
        assert_eq!(b.press(true, T + 2_000), DrivePress::Run("go"));
    }

    #[test]
    fn done_when_is_a_list_a_condition_each() {
        use crate::drive::done_items;
        assert_eq!(
            done_items("Incoming support messages have a Translate Message option; the user's message language is detected automatically;  "),
            ["Incoming support messages have a Translate Message option", "The user's message language is detected automatically"]
        );
        assert_eq!(done_items("- one\n- two"), ["One", "Two"]);
        assert_eq!(done_items("python3 greet.py prints Hallo; `npm test` passes"), ["python3 greet.py prints Hallo", "`npm test` passes"]);
        assert!(done_items("").is_empty());
    }

    #[test]
    fn the_line_under_a_spaces_name_says_how_it_stands() {
        let member = |name: &str| Member { address: name.into(), name: name.into(), ..Default::default() };
        let m = Mission { name: "shop".into(), sessions: vec![member("api"), member("web")], follow: true, review: true, ..Default::default() };
        assert_eq!(stands(&m, 0), "2 sessions · followed");
        let m = Mission { name: "shop".into(), mute: true, standing: true, review: true, ..Default::default() };
        assert_eq!(stands(&m, 0), "No session is open · muted · never closes");
        // With review off its PRs are the user's to read: said here, not only behind Options.
        let m = Mission { review: false, ..m };
        assert_eq!(stands(&m, 0), "No session is open · muted · never closes · PR review is off: you review its PRs yourself");
    }

    #[test]
    fn a_session_row_says_everything_that_is_wrong() {
        let now = 100 * 60_000;
        let seat = |waiting, moving| Seat { waiting, moving, ..Default::default() };
        let said = |s: &Member, seat: Option<&Seat>| session_troubles(s, seat, now).into_iter().map(|(t, _)| t).collect::<Vec<_>>();
        let mut s = Member { status: "working".into(), ..Default::default() };
        assert!(said(&s, Some(&seat(false, false))).is_empty());
        // Quiet, and its job stuck: both.
        s.progress = Some(crate::progress::Progress { last_ms: now - 26 * 60_000, ..Default::default() });
        s.job = Some(crate::running::Shown { stuck: true, ..Default::default() });
        assert_eq!(said(&s, None), ["its job may be stuck", "quiet for 26m"]);
        // It can't go on before an account has usage again, whatever its status says.
        let done = Member { status: "done".into(), ..Default::default() };
        assert_eq!(session_troubles(&done, Some(&seat(true, false)), now), [("waits for an account with usage".to_string(), AMBER)]);
        assert_eq!(said(&s, Some(&seat(true, false))).len(), 3);
        // Moved, and going on: said, in the quiet colour.
        let moved = Seat { moved: Some(crate::failover::Moved { how: "moved".into(), ..Default::default() }), ..Default::default() };
        assert_eq!(session_troubles(&done, Some(&moved), now).iter().map(|(_, c)| *c).collect::<Vec<_>>(), [CYAN]);
    }

    #[test]
    fn a_spaces_own_tower_that_cant_go_on_is_said() {
        let own = |status: &str| Mission { name: "cart".into(), tower: Some(model::OwnTower { name: "tower-cart".into(), status: status.into() }), ..Default::default() };
        assert_eq!(tower_trouble(&own("ready"), None, 0), None);
        assert_eq!(tower_trouble(&own("blocked"), None, 0).as_deref(), Some("Its own tower waits on its own screen"));
        assert_eq!(tower_trouble(&own("ready"), Some(&Seat { waiting: true, tower: true, ..Default::default() }), 0).as_deref(), Some("Its own tower: waits for an account with usage"));
        assert_eq!(tower_trouble(&Mission::default(), Some(&Seat::default()), 0), None);
    }

    #[test]
    fn a_session_row_says_how_it_stands() {
        assert_eq!((status_word("working"), status_word("blocked"), status_word("done"), status_word("")), ("working", "waits", "done", "idle"));
        assert!(closing_line(2, None).starts_with("Closing stops its 2 sessions and removes their worktrees"));
        assert!(closing_line(1, None).starts_with("Closing stops its session and removes its worktree"));
        assert!(closing_line(0, None).starts_with("Closing archives it"));
        // It closes by itself only when the tower says when.
        assert!(closing_line(2, Some("in 5 h")).ends_with("Left alone, it closes by itself in 5 h."));
        assert!(!closing_line(2, None).contains("by itself"));
    }

    #[test]
    fn a_close_says_what_it_did() {
        // The receipt `tower space close` prints when piped.
        let out = r#"{
          "closed": "fix-login",
          "sessions_ended": [{ "address": "t4", "name": "fix-login-eyzflow" }, { "address": "t5", "name": "fix-login-mediaroom" }],
          "sessions_left": [],
          "herdr_space": "closed",
          "worktrees_removed": ["/w/.tower-worktrees/fix-login/eyzflow"],
          "kept_worktrees": [{ "path": "/w/.tower-worktrees/fix-login/mediaroom", "branch": "fix-login/mediaroom", "repo": "/w/mediaroom", "why": "it has uncommitted changes" }],
          "requests_closed": ["a7"],
          "report": "The redirect is fixed and merged into dev."
        }"#;
        assert_eq!(
            closed_line("fix-login", out),
            "fix-login is closed. 2 sessions ended. 1 worktree removed (the branches stay). The worktree fix-login/mediaroom is kept: it has uncommitted changes. Its closing report is in Record."
        );
        let left = r#"{ "closed": "isa", "sessions_ended": [], "sessions_left": [{ "address": "t9", "name": "clips", "why": "hc kill: no such terminal." }], "worktrees_removed": [], "kept_worktrees": [], "report": "" }"#;
        assert_eq!(closed_line("isa", left), "isa is closed. clips still runs: hc kill: no such terminal. It had no closing report.");
        // Words, not a receipt (a terminal's output): as they are.
        assert_eq!(closed_line("isa", "Closed \"isa\".\nEnded: clips (t9).\n"), "Closed \"isa\". Ended: clips (t9).");
        assert_eq!(closed_line("isa", ""), "isa is closed.");
        let resolved = r#"{"closed":"isa","resolved":true,"sessions_ended":[{"address":"t9","name":"clips"},{"address":"t10","name":"shell"}],"sessions_left":[],"worktrees_removed":[],"kept_worktrees":[],"report":"Clips are live."}"#;
        assert_eq!(closed_line("isa", resolved), "isa is resolved: its goal is achieved, and it is closed. 2 sessions ended. Its closing report is in Record.");
    }

    #[test]
    fn resolve_asks_with_everything_it_would_end() {
        let v = serde_json::json!({
            "space": "isa",
            "ends": [
                { "address": "t9", "name": "clips", "status": "working", "agent": true, "busy": true },
                { "address": "t10", "name": "shell", "status": "", "agent": false, "busy": false },
                { "address": "t11", "name": "docs", "status": "blocked", "agent": true, "busy": true },
                { "address": "t12", "name": "t12", "status": "done", "agent": true, "busy": false }
            ],
            "tower": { "address": "t13", "name": "tower-isa" },
            "stays": [{ "address": "t1", "name": "tower" }],
            "busy": [{ "address": "t9", "name": "clips", "status": "working" }, { "address": "t11", "name": "docs", "status": "blocked" }],
            "worktrees": [
                { "path": "/w/.tower-worktrees/isa/app", "branch": "isa/app", "removed": true },
                { "path": "/w/.tower-worktrees/isa/api", "branch": "isa/api", "removed": false, "why": "2 files not committed." }
            ],
            "herdr_space": "kept"
        });
        let (lines, held) = resolve_lines(&v);
        assert_eq!(
            lines,
            [
                "Ends its own tower, tower-isa (t13).",
                "Ends clips (t9): a session at work.",
                "Ends shell (t10): an open terminal.",
                "Ends docs (t11): a session waiting for you.",
                "Ends t12: a session, done.",
                "tower (t1) stays: it is the tower’s own.",
                "Removes the worktree isa/app (its branch stays).",
                "Keeps the worktree isa/api: 2 files not committed.",
                "Herdr’s space stays: it holds the tower’s own terminal.",
            ]
        );
        assert_eq!(held, ["clips (t9) is still working", "docs (t11) waits for you"]);
        let (lines, held) = resolve_lines(&serde_json::json!({ "ends": [], "herdr_space": "closed" }));
        assert_eq!((lines, held), (vec!["No session or terminal is open there.".to_string(), "Herdr’s space closes.".to_string()], vec![]));
        // A task in flight there (the one it was launched with) holds it as a session at work does,
        // whatever Herdr reads its session as: the card says why, and it is Close anyway.
        let launched = serde_json::json!({
            "ends": [{ "address": "t9", "name": "app", "status": "", "agent": false, "busy": false }],
            "busy": [],
            "tasks": [{ "task": "a1.1", "title": "Fix: the smoke suite fails on the rate limit", "state": "running", "session": "t9", "why": "Task a1.1 (Fix: the smoke suite fails on the rate limit) is still running" }],
            "herdr_space": "closed"
        });
        let (_, held) = resolve_lines(&launched);
        assert_eq!(held, ["Task a1.1 (Fix: the smoke suite fails on the rate limit) is still running"]);
        // A refusal names the way round it.
        assert!(refused_close("tower space: \"isa\" isn't closed: clips (t9) is working. Wait for them, or close it anyway with --force (their work in progress is cut off)."));
        assert!(!refused_close("tower space: no space called \"isa\""));
    }
}

/// A session's progress, as of `now`: "step 3 of 7: running the test suite ·
/// 14 min in · last update 1 min ago" (amber once its transcript has been
/// quiet `QUIET_PROGRESS_MS`).
pub fn progress_line(p: &crate::progress::Progress, now: u64) -> AnyElement {
    let quiet = p.last_ms > 0 && now.saturating_sub(p.last_ms) >= QUIET_PROGRESS_MS;
    div()
        .text_size(px(12.5))
        .line_height(px(17.0))
        .text_color(rgb(if quiet { AMBER } else { CYAN }))
        .map(look::lines(2))
        .child(crate::progress::line(p, now))
        .into_any_element()
}

/// A working session whose transcript is quiet this long shows its progress in amber.
pub const QUIET_PROGRESS_MS: u64 = 10 * 60_000;
