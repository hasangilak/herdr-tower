//! The pull requests that wait for the user's merge, in the queue
//! (`crate::prs`): the PRs of one repo and space are one card (`merge_card`;
//! C5 in the design), listed dev before main, each with how it stands
//! (checks, conflicts, a draft).
//!
//! Merging is the user's alone and takes two steps: the card's button asks
//! about a PR (what will happen: the base, the checks, warnings for main or
//! prod), then "Confirm" does it. Failing checks take a third, "Merge
//! anyway", for a failure the user knows is unrelated; conflicts or a draft
//! hold it back, saying why. It runs here, in the window's process
//! (`prs::merge`: GitHub asked again, pinned to the commit shown, never
//! `--admin`), then tells the daemon (`PrMerged`), which checks with GitHub
//! and tells the session and the brain.
//!
//! The card's one button begins with the PRs that can be merged cleanly.
//! For one, it asks and merges it here. For several ("Merge all 3"), the
//! one confirmation is for the whole chain: the daemon merges them in order
//! by itself (`crate::merges`), waiting for GitHub between them and having
//! a PR that fell behind or conflicts fixed by its session; each row says
//! where its PR stands, "Stop" ends it, and only what can't be fixed comes
//! back to the card, saying why. A PR whose checks fail is held back, and
//! merged only from its own row, with the extra step. Its number keys do
//! what its buttons do (`merge_acts`). Where each merge stands is kept with
//! the tower's state (`Acts`, and the daemon's `merges`), so both windows
//! show it.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use crate::orb::look::{self, rgb, rgba};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};

use super::keys::Reach as _;
use super::home::{LINE, SOFT, acts_row, card_box, card_title, cstat, cstat_busy, markdown, mbtn};
use super::still::Takes;
use super::{AMBER, CYAN, Panel, ROSE, glass};
use crate::orb::model::{self, Decision, PrRef};
use crate::describe::About;
use crate::prs::{Gate, Pr, gate};

/// Where a PR's merge stands.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) enum Step {
    #[default]
    Idle,
    /// Merge was clicked: what will happen, and a button to do it.
    Confirm,
    /// Checks fail: the user is asked once more.
    Override,
    Merging,
    /// It didn't go: why.
    Failed(String),
}

/// What a card says of a merge that came back with `why`: that nothing was
/// merged, once, and never of one the tower gave no answer to.
pub(super) fn not_merged(why: &str) -> String {
    if why == model::UNANSWERED || why.starts_with("Not merged:") { why.into() } else { format!("Not merged: {why}") }
}

impl Panel {
    /// Merges it as confirmed (in the background), then tells the daemon.
    pub(super) fn merge_pr(&mut self, key: &str, repo: &str, number: u64, sha: &str, base: &str, override_failing: bool, cx: &mut Context<Self>) {
        self.act(cx, |a| a.steps.insert(key.to_string(), Step::Merging));
        cx.notify();
        let (key, repo, sha, base) = (key.to_string(), repo.to_string(), sha.to_string(), base.to_string());
        let task = cx.background_executor().spawn({
            let (key, repo) = (key.clone(), repo.clone());
            async move {
                let r = crate::prs::merge(&crate::prs::gh_bin(), &repo, number, &sha, &base, override_failing);
                if r.is_ok() {
                    // The daemon asks GitHub too, then tells the session and the brain.
                    let _ = crate::protocol::send(&crate::protocol::Request::PrMerged { pr: key, by: "mac".into() });
                }
                r
            }
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        this.act(cx, |a| a.steps.remove(&key));
                        this.merged_here(&key, cx);
                    }
                    Err(e) => {
                        this.act(cx, |a| a.steps.insert(key.clone(), Step::Failed(e.message().to_string())));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

// ---------------------------------------------------------------------------
// The PRs of a merge decision, as one card in the queue.

/// How long a merge's next question takes no yes. Its button comes up where
/// the one before was, so the second click of a double click would answer
/// it unread ("Checks fail: continue…", then "Merge anyway").
const UNREAD: std::time::Duration = std::time::Duration::from_millis(600);

/// Whether `act` says yes to a question that came up only just now
/// (`asked`: how long ago), or stops the merges that began by the press
/// before. Cancel always goes.
fn too_soon(act: &MergeAct, asked: Option<std::time::Duration>) -> bool {
    matches!(act, MergeAct::Override(_) | MergeAct::Go(..) | MergeAct::GoAll(_) | MergeAct::Stop(_)) && asked.is_some_and(|ago| ago < UNREAD)
}

/// One PR of a merge card: where its merge stands and whether it may go.
#[derive(Debug, Clone)]
pub(super) struct Line {
    pub key: String,
    pub pr: Pr,
    pub step: Step,
    pub gate: Gate,
    /// The open card said that its button leaves it out, and it got ready since: in once that was seen (`held`).
    pub since: bool,
}

impl Line {
    /// It can be merged now with one confirmation: nothing blocks it and no check fails.
    pub(super) fn clean(&self) -> bool {
        self.ready() && !self.since
    }

    /// The same, whatever the open card said of it.
    pub(super) fn ready(&self) -> bool {
        self.gate.blocked.is_none() && self.gate.needs_override.is_none()
    }

    /// Why it stays out of the card's merge ("it's a draft"): what keeps it from being `clean`.
    pub(super) fn held_back(&self) -> Option<String> {
        if self.since && self.ready() {
            return Some("it got ready since".into());
        }
        crate::prs::held_back(self.gate.blocked.as_deref(), self.gate.needs_override.is_some())
    }

    /// Where its review stands, for its row (`crate::reviews::chip_line`)
    /// and in what colour: agreed is good news, the rest is to mind.
    pub(super) fn review(&self) -> Option<(String, u32)> {
        let r = self.pr.review.as_ref()?;
        // Agreed on an older commit than the PR's head: said so, in amber, never "agreed".
        let (line, good) = crate::reviews::chip_at(r, &self.pr.head_sha);
        let color = match r.status.as_str() {
            _ if good => CYAN,
            "ended" => 0xcdd6e6,
            _ => AMBER,
        };
        Some((line, color))
    }

    /// Whether it needs a human code review, for its row (`crate::prscore`):
    /// the score's line, amber when a person must read it.
    pub(super) fn score(&self) -> Option<(String, u32)> {
        let s = self.pr.score.as_ref()?;
        Some((s.line.clone(), if s.needs_review { AMBER } else { CYAN }))
    }

    /// Who outside depends on what it changes, for its row: a breaking
    /// change, what breaks and who uses it (rose, bad news first), or that
    /// nothing outside depends on it (quiet).
    pub(super) fn impact(&self) -> Option<(String, bool)> {
        let i = self.pr.impact.as_ref()?;
        Some((i.line(), i.breaks()))
    }

    /// What breaks, each on a line of its own (the warning box's).
    pub(super) fn breaking(&self) -> Vec<String> {
        self.pr.impact.as_ref().map(crate::impact::Impact::breaking).unwrap_or_default()
    }

    /// The score's line, unless the breaking-change warning already says all
    /// of it (its only reason is the break).
    pub(super) fn score_shown(&self) -> Option<(String, u32)> {
        let only_break = self.pr.score.as_ref().is_some_and(|s| s.flags == ["breaking"]);
        if only_break && !self.breaking().is_empty() {
            return None;
        }
        self.score()
    }

    /// Its plan's checks, for its row: all passed (cyan), or which are
    /// missing and how they stand (amber, or rose when one failed).
    pub(super) fn validation(&self) -> Option<(String, u32)> {
        let v = self.pr.validation.as_ref().filter(|v| !v.checks.is_empty())?;
        let color = match () {
            _ if v.all_passed() => CYAN,
            _ if v.checks.iter().any(|c| c.status == crate::prscore::FAILED) => ROSE,
            _ => AMBER,
        };
        Some((v.line(), color))
    }

    /// How it stands, for its row: the words and whether they are bad news.
    fn standing(&self) -> (String, u32) {
        let c = &self.pr.checks;
        match () {
            _ if self.pr.draft => ("a draft".into(), ROSE),
            _ if self.pr.mergeable == "conflicting" => ("conflicts".into(), ROSE),
            _ if c.state == "failing" => (if c.failing.len() <= 1 { "1 check fails".into() } else { format!("{} checks fail", c.failing.len()) }, ROSE),
            _ if c.state == "pending" => ("checks running".into(), AMBER),
            _ if c.state == "none" => ("no checks".into(), 0xcdd6e6),
            _ => ("checks pass".into(), CYAN),
        }
    }
}

/// Whether a merge card's `step` on a PR still holds now that `prs.json`
/// has it as `now` (it was `was`): a merge under way always does; any other
/// step only while the PR is as it was (`Pr::merge_print`). Else the card
/// is built again from the PR as it is: its checks passed meanwhile, a fix
/// came in, its review changed (20 Nov: #1621 kept "Merge anyway" after
/// its CI was fixed).
pub(super) fn keep_step(step: &Step, was: Option<&Pr>, now: Option<&Pr>) -> bool {
    *step == Step::Merging || (now.is_some() && was.map(Pr::merge_print) == now.map(Pr::merge_print))
}

/// What a merge card's button, or the number key on it, does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum MergeAct {
    /// The card's own button: ask about this PR, and after it the next.
    Start(String),
    /// Ask about one PR (its row, or another try).
    Ask(String),
    /// Checks fail: asked once more.
    Override(String),
    /// Merge it (`true`: although checks fail).
    Go(String, bool),
    /// Merge these, in order, by the tower (the whole chain, confirmed once).
    GoAll(Vec<String>),
    /// Stop the tower's chain (its id): nothing more is merged.
    Stop(String),
    Cancel(String),
}

/// What a merge card's lines show of its PRs: with "Merge all N" goes what the user saw.
pub(super) fn shown(lines: &[Line]) -> crate::merges::Shown {
    lines.iter().map(|l| (l.key.clone(), crate::merges::As { head: l.pr.head_sha.clone(), base: l.pr.base.clone() })).collect()
}

/// A "Merge all N" the daemon runs for a card (its `merges` in the state).
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Run {
    pub id: String,
    pub over: bool,
    /// Each PR's key and where it stands (`crate::merges::Step::line`).
    pub links: Vec<(String, String)>,
    /// It stopped at a PR that came back to the user: why.
    pub back: Option<String>,
}

impl Run {
    /// The card's chain as the daemon's state has it: the one running, else
    /// the last one that came back to the user.
    pub fn of(state: &serde_json::Value, card: &str) -> Option<Run> {
        let all: Vec<&serde_json::Value> = state["merges"].as_array().into_iter().flatten().filter(|c| c["card"] == card).collect();
        let pick = all.iter().rev().find(|c| c["over"] != true).or_else(|| all.iter().rev().find(|c| c["links"].as_array().is_some_and(|l| l.iter().any(|x| x["step"]["step"] == "back"))))?;
        let links: Vec<(String, String)> = pick["links"].as_array().into_iter().flatten().map(|l| (l["key"].as_str().unwrap_or("").to_string(), l["line"].as_str().unwrap_or("").to_string())).collect();
        let back = pick["links"].as_array().into_iter().flatten().find(|l| l["step"]["step"] == "back").map(|l| format!("#{} {}", l["number"], l["line"].as_str().unwrap_or("")));
        Some(Run { id: pick["id"].as_str().unwrap_or("").to_string(), over: pick["over"] == true, links, back })
    }

    fn line(&self, key: &str) -> Option<&str> {
        self.links.iter().find(|(k, _)| k == key).map(|(_, l)| l.as_str())
    }
}

/// A merge card's buttons as it stands, key 1 first: (label, the main one,
/// what it does). At rest it is one button, named for the PRs it will merge
/// ("Merge #839 and #842, dev first"): those that can go cleanly.
/// `chained`: the card's own button began it (several PRs: confirmed as a
/// whole chain); `run`: the tower's chain for this card, while it merges.
pub(super) fn merge_acts(lines: &[Line], chained: bool, run: Option<&Run>) -> Vec<(String, bool, MergeAct)> {
    let cancel = |k: &str| ("Cancel".to_string(), false, MergeAct::Cancel(k.to_string()));
    if let Some(r) = run.filter(|r| !r.over) {
        return vec![("Stop merging".into(), false, MergeAct::Stop(r.id.clone()))];
    }
    let clean: Vec<&Line> = lines.iter().filter(|l| l.clean()).collect();
    if let Some(l) = lines.iter().find(|l| l.step != Step::Idle) {
        let k = l.key.clone();
        if chained && l.step == Step::Confirm && clean.len() > 1 && l.clean() {
            let label = format!("Confirm: merge {} in order", crate::prs::merge_what(&numbers(&clean), lines.len()));
            return vec![(label, true, MergeAct::GoAll(clean.iter().map(|l| l.key.clone()).collect())), cancel(&l.key)];
        }
        return match (&l.step, &l.gate.needs_override) {
            (Step::Merging, _) => vec![],
            (Step::Failed(_), _) => vec![("Try again".into(), true, MergeAct::Ask(k)), cancel(&l.key)],
            // "Merge anyway" only while a check still fails (it may pass since).
            (Step::Override, Some(_)) => vec![("Merge anyway: the failure is unrelated".into(), true, MergeAct::Go(k, true)), cancel(&l.key)],
            (_, Some(_)) => vec![("Checks fail: continue…".into(), true, MergeAct::Override(k)), cancel(&l.key)],
            (_, None) => vec![(format!("Confirm: merge #{}", l.pr.number), true, MergeAct::Go(k, false)), cancel(&l.key)],
        };
    }
    if let Some(l) = clean.first() {
        let refs: Vec<PrRef> = clean.iter().map(|l| PrRef { repo: l.pr.repo.clone(), number: l.pr.number, base: l.pr.base.clone(), ..Default::default() }).collect();
        return vec![(model::merge_label(&refs, lines.len()), true, MergeAct::Start(l.key.clone()))];
    }
    // Nothing merges cleanly: the first that can at all, with its extra step.
    match lines.iter().find(|l| l.gate.blocked.is_none()) {
        Some(l) => vec![(format!("Review #{}: its checks fail", l.pr.number), false, MergeAct::Ask(l.key.clone()))],
        None => vec![],
    }
}

fn numbers(lines: &[&Line]) -> Vec<u64> {
    lines.iter().map(|l| l.pr.number).collect()
}

/// The card's title from its PRs as they stand now (the decision's was
/// written when the tower last looked): what its button merges, and only
/// that, as the tower words it (`decisions::merge_title`). None: no PRs.
pub(super) fn merge_heading(lines: &[Line]) -> Option<String> {
    let repo = &lines.first()?.pr.repo;
    let short = |l: &Line| format!("PR #{} into {}", l.pr.number, l.pr.base);
    let ready: Vec<String> = lines.iter().filter(|l| l.clean()).map(short).collect();
    Some(if ready.is_empty() {
        format!("Not ready to merge: {} ({repo})", lines.iter().map(short).collect::<Vec<_>>().join(", "))
    } else {
        format!("Merge {} ({repo})", ready.join(", then "))
    })
}

/// What the other PRs of the card do while `this` one is asked about:
/// "#1277 waits for its checks."
fn others_line(this: &Line, lines: &[Line]) -> Option<String> {
    let parts: Vec<String> = lines
        .iter()
        .filter(|l| l.key != this.key)
        .map(|l| {
            let n = l.pr.number;
            match () {
                _ if l.gate.blocked.is_some() => format!("#{n} isn't in this merge: {}.", l.held_back().unwrap_or_default()),
                _ if l.gate.needs_override.is_some() => format!("#{n} is held back: its checks fail."),
                _ if l.pr.checks.state == "pending" => format!("#{n} waits for its checks."),
                _ => format!("#{n} is next."),
            }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Of a merge card's PRs those it is about (`Panel::card_lines`).
pub(super) fn asked_of(mut lines: Vec<Line>) -> Vec<Line> {
    lines.retain(|l| l.pr.open());
    if lines.iter().any(|l| l.pr.ready_for_user()) {
        lines.retain(|l| l.pr.ready_for_user());
    }
    lines
}

impl Panel {
    /// The PRs of a merge decision as `prs.json` has them now (one the tower
    /// doesn't know yet, as the decision describes it).
    pub(super) fn merge_lines(&self, d: &Decision, cx: &gpui::App) -> Vec<Line> {
        // A draft, or one still under review, isn't the user's yet (as the daemon leaves it out).
        self.pr_lines(d, cx).into_iter().filter(|l| l.pr.open() && l.pr.ready_for_user()).collect()
    }

    /// The same for the card's own words: when none is the user's yet (a
    /// review began again a moment ago), what they are is still said.
    pub(super) fn card_lines(&self, d: &Decision, cx: &gpui::App) -> Vec<Line> {
        asked_of(self.pr_lines(d, cx))
    }

    /// The open card's as that shows them (`held`).
    fn pr_lines(&self, d: &Decision, cx: &gpui::App) -> Vec<Line> {
        self.held_lines(d, self.live_lines(d, cx))
    }

    /// The same as the tower has them now.
    pub(super) fn live_lines(&self, d: &Decision, cx: &gpui::App) -> Vec<Line> {
        let t = self.tower.read(cx);
        d.prs
            .iter()
            .map(|r| {
                let key = r.key();
                // `prs.json` knows it best (its commit, its checks by name); else the decision's own word.
                let (pr, gate) = match t.prs.get(&key) {
                    Some(pr) => (pr.clone(), gate(pr)),
                    None => {
                        let pr = described(r);
                        let gate = gate_of(r).unwrap_or_else(|| gate(&pr));
                        (pr, gate)
                    }
                };
                Line { step: t.acts.steps.get(&key).cloned().unwrap_or_default(), gate, pr, key, since: false }
            })
            .collect()
    }

    /// The card's buttons as it stands (the number keys follow them).
    pub(super) fn merge_acts(&self, d: &Decision, cx: &gpui::App) -> Vec<(String, bool, MergeAct)> {
        let (chained, run) = (self.acts(cx).chain.contains(&d.id), self.run_of(d, cx));
        merge_acts(&self.merge_lines(d, cx), chained, run.as_ref())
    }

    pub(super) fn merge_act(&mut self, d: &Decision, act: MergeAct, cx: &mut Context<Self>) {
        let shown = self.merge_face.as_ref().map(|(_, at)| at.elapsed());
        if too_soon(&act, self.acts(cx).asked.map(|at| at.elapsed())) || too_soon(&act, shown) {
            return;
        }
        if matches!(act, MergeAct::Start(_) | MergeAct::Ask(_) | MergeAct::Override(_)) {
            self.act(cx, |a| a.asked = Some(std::time::Instant::now()));
        }
        let card = d.id.clone();
        match act {
            MergeAct::Start(k) => self.act(cx, |a| {
                a.chain.insert(card);
                a.steps.insert(k, Step::Confirm);
            }),
            MergeAct::Ask(k) => self.act(cx, |a| drop(a.steps.insert(k, Step::Confirm))),
            MergeAct::Override(k) => self.act(cx, |a| drop(a.steps.insert(k, Step::Override))),
            MergeAct::Cancel(k) => self.act(cx, |a| {
                a.steps.remove(&k);
                a.chain.remove(&card);
            }),
            MergeAct::GoAll(keys) => {
                let shown = self::shown(&self.merge_lines(d, cx));
                self.merge_chain(&card, keys, shown, cx)
            }
            MergeAct::Stop(id) => {
                let req = crate::protocol::Request::MergeChain { action: "stop".into(), id, card: card.clone(), prs: vec![], shown: Default::default(), by: String::new() };
                cx.background_executor().spawn(async move { drop(crate::protocol::send(&req)) }).detach();
            }
            MergeAct::Go(k, anyway) => match self.tower.read(cx).prs.get(&k).cloned() {
                // (By its line: at the commit and into the base that the card shows, whatever came since.)
                Some(pr) => {
                    let pr = self.card_lines(d, cx).into_iter().find(|l| l.key == k).map_or(pr, |l| l.pr);
                    self.merge_pr(&k, &pr.repo, pr.number, &pr.head_sha, &pr.base, anyway, cx)
                }
                None => self.act(cx, |a| drop(a.steps.insert(k, Step::Failed("the tower hasn't looked at this pull request yet".into())))),
            },
        }
        cx.notify();
    }

    /// Words went from merge card `d` to its PRs' sessions: its steps
    /// (Confirm, Merge anyway, a failure) are over, not a merge under way;
    /// the card shows its PRs as they stand until the change lands.
    pub(super) fn forget_merge_steps(&mut self, d: &Decision, cx: &mut Context<Self>) {
        let keys: Vec<String> = d.prs.iter().map(|p| p.key()).collect();
        let card = d.id.clone();
        self.act(cx, |a| {
            a.steps.retain(|k, s| *s == Step::Merging || !keys.contains(k));
            a.chain.remove(&card);
        });
    }

    /// The tower's chain for this card, as the daemon's state has it.
    pub(super) fn run_of(&self, d: &Decision, cx: &gpui::App) -> Option<Run> {
        self.tower.read(cx).state.as_ref().and_then(|s| Run::of(s, &d.id))
    }

    /// "Merge all N", confirmed: the daemon merges them in order from now on.
    fn merge_chain(&mut self, card: &str, keys: Vec<String>, shown: crate::merges::Shown, cx: &mut Context<Self>) {
        let first = keys.first().cloned().unwrap_or_default();
        self.act(cx, |a| {
            for k in &keys {
                a.steps.remove(k);
            }
            a.steps.insert(first.clone(), Step::Merging);
        });
        let req = crate::protocol::Request::MergeChain { action: "start".into(), id: String::new(), card: card.to_string(), prs: keys.clone(), shown, by: "mac".into() };
        let task = cx.background_executor().spawn(async move { crate::protocol::send(&req) });
        let card = card.to_string();
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                let failed = match r {
                    Ok(r) if r.ok => {
                        let says = r.says();
                        if !says.is_empty() {
                            this.tower.update(cx, |t, _| t.deck.note(&card, says, crate::history::now_ms()));
                        }
                        None
                    }
                    Ok(r) => Some(r.error.unwrap_or_else(|| "the tower said no".into())),
                    Err(e) if crate::protocol::unanswered(&e) => Some(model::UNANSWERED.into()),
                    Err(e) => Some(format!("the tower isn't running ({e:#})")),
                };
                this.act(cx, |a| {
                    a.chain.remove(&card);
                    match failed {
                        Some(e) => drop(a.steps.insert(first.clone(), Step::Failed(e))),
                        None => drop(a.steps.remove(&first)),
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// A PR was merged from here: its receipt, and if the card's own button
    /// began it, the next PR of the card asks.
    fn merged_here(&mut self, key: &str, cx: &mut Context<Self>) {
        let all = self.decisions(cx);
        let card = all.iter().find(|d| d.prs.iter().any(|p| p.key() == key)).cloned();
        self.act(cx, |a| a.merged.insert(key.to_string()));
        let said = match self.tower.read(cx).prs.get(key) {
            Some(pr) => format!("Merged #{} into {}.", pr.number, pr.base),
            None => "Merged.".to_string(),
        };
        self.tower.update(cx, |t, cx| {
            t.deck.note(key, said, crate::history::now_ms());
            cx.notify();
        });
        let Some(d) = card.filter(|d| self.acts(cx).chain.contains(&d.id)) else { return };
        let next = self.merge_lines(&d, cx).into_iter().find(|l| l.key != key && l.clean());
        self.act(cx, |a| match next {
            Some(l) => {
                a.asked = Some(std::time::Instant::now());
                a.steps.insert(l.key, Step::Confirm);
            }
            None => drop(a.chain.remove(&d.id)),
        });
    }

    /// "Resolve conflicts" on a merge card's PR: its session (else one in
    /// its worktree) is asked to merge the latest base in, resolve, re-run
    /// its checks and push (`tower pr resolve`, the daemon's `fixes::resolve`).
    /// The card comes back as the PR merges cleanly again.
    pub(super) fn resolve_conflicts(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.act(cx, |a| a.resolving.insert(key.to_string())) {
            return;
        }
        let k = key.to_string();
        let task = cx.background_executor().spawn(async move {
            let r = crate::protocol::send(&crate::protocol::Request::ResolvePr { pr: k, by: "mac".into() });
            match r {
                Ok(r) if r.ok => Ok(r.state.unwrap_or_default()),
                Ok(r) => Err(r.error.unwrap_or_default()),
                Err(e) => Err(format!("{e:#}")),
            }
        });
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.act(cx, |a| drop(a.resolving.remove(&key)));
                this.status = Some(match result {
                    Ok(v) => (true, v["line"].as_str().map(String::from).unwrap_or_else(|| if v["asked"] == true { "Its session was asked to resolve the conflicts.".into() } else { "Its session is on it already.".into() })),
                    Err(e) => (false, format!("Not asked: {e}")),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A merge decision as the queue's open card: its PRs in order, and the
    /// two steps of merging one.
    pub(super) fn merge_card(&mut self, d: &Decision, tag: &str, now_ms: u64, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let lines = self.merge_lines(d, cx);
        let run = self.run_of(d, cx);
        let acts = merge_acts(&lines, self.acts(cx).chain.contains(&d.id), run.as_ref());
        let auto_on = self.tower.read(cx).s("auto_merge").as_bool().unwrap_or(false);
        let running = run.as_ref().filter(|r| !r.over);
        let active = lines.iter().find(|l| l.step != Step::Idle).filter(|_| running.is_none());
        let mut rows = v_flex().gap(px(6.0));
        // A PR the merge leaves out is marked so, and why; dimmed. (With none
        // that can go, there is no merge to leave it out of: the card says why below.)
        let some_go = lines.iter().any(Line::clean);
        let bodies = self.acts(cx).bodies.clone();
        for l in &lines {
            let (word, color) = l.standing();
            let left_out = l.held_back().filter(|_| some_go);
            let (d2, key) = (d.clone(), l.key.clone());
            let can_ask = l.gate.blocked.is_none() && active.is_none();
            rows = rows.child(
                v_flex()
                    .id(SharedString::from(format!("merge-row-{}", l.key)))
                    .px(px(10.0))
                    .py(px(7.0))
                    .gap(px(1.0))
                    .rounded(px(10.0))
                    .bg(rgba(SOFT))
                    .text_size(px(13.0))
                    .when(left_out.is_some(), |el| el.opacity(0.62))
                    .children(left_out.map(|why| {
                        div()
                            .id(SharedString::from(format!("merge-out-{}", l.key)))
                            .mb(px(2.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ROSE))
                            .child(if crate::orb::look::before() { format!("NOT IN THIS MERGE · {}", why.to_uppercase()) } else { format!("Not in this merge: {why}") })
                    }))
                    .child(
                        h_flex()
                            .gap(px(10.0))
                            .items_center()
                            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(format!("#{}", l.pr.number)))
                            .child(div().flex_1().min_w_0().truncate().text_color(g.muted).child(format!("into {}", l.pr.base)))
                            .child(div().flex_none().text_color(rgb(color)).child(word)),
                    )
                    .when(!l.pr.title.is_empty(), |el| el.child(div().text_size(px(12.0)).line_height(px(16.0)).text_color(g.faint).child(l.pr.title.clone())))
                    // What it does: its description in a sentence or two, the whole of it on request.
                    .children(about_line(&l.pr))
                    .when(l.pr.body.as_deref().is_some_and(|b| !b.trim().is_empty()), |el| {
                        let (open, key) = (bodies.contains(&l.key), l.key.clone());
                        el.child(
                            div()
                                .id(SharedString::from(format!("merge-body-{}", l.key)))
                                .reach()
                                .mt(px(2.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(CYAN))
                                .cursor_pointer()
                                .child(if open { "Hide description ▴" } else { "Full description ▾" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let key = key.clone();
                                    this.act(cx, |a| if !a.bodies.remove(&key) { a.bodies.insert(key); });
                                })),
                        )
                        .when(open, |el| el.child(div().mt(px(4.0)).child(markdown(&l.key, l.pr.body.as_deref().unwrap_or("")))))
                    })
                    .children(l.review().map(|(line, color)| div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(color)).child(line)))
                    .when(!l.breaking().is_empty(), |el| {
                        el.child(
                            v_flex()
                                .mt(px(3.0))
                                .px(px(9.0))
                                .py(px(6.0))
                                .gap(px(3.0))
                                .rounded(px(8.0))
                                .bg(rgba(0xff8f8f26))
                                .border_1()
                                .border_color(rgba(0xff8f8f66))
                                .child(div().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(ROSE)).child("⚠ Breaking change: needs your review"))
                                .children(l.breaking().into_iter().map(|b| div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(ROSE)).child(format!("• {b}")))),
                        )
                    })
                    .children(l.score_shown().map(|(line, color)| div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(color)).child(crate::prscore::short(&line))))
                    .children(l.validation().map(|(line, color)| div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(color)).child(line)))
                    .children(l.impact().filter(|(_, breaks)| !*breaks).map(|(line, _)| div().text_size(px(12.0)).line_height(px(16.0)).text_color(g.faint).child(line)))
                    // Its conflicts came back to the user: why (its session couldn't, or nobody could be asked).
                    .children(crate::fixes::line(&l.pr).map(|line| div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(ROSE)).child(line)))
                    // Conflicts (or behind its base), nobody on them: the user has its session resolve them.
                    .children(resolve_label(&l.pr).map(|label| {
                        let key = l.pr.key();
                        let sending = self.acts(cx).resolving.contains(&key);
                        div().mt(px(4.0)).child(
                            mbtn(format!("resolve-{}", l.key), if sending { "Asking its session…" } else { label }, false, None)
                                .when(sending, |el| el.opacity(0.6))
                                .when(!sending, |el| self.stands(el.on_click(|_, _, cx| cx.stop_propagation()), format!("resolve-{}", l.key), None, label, cx, move |this, cx| this.resolve_conflicts(&key, cx))),
                        )
                    }))
                    .children(crate::prscore::auto_line(&l.pr, auto_on).map(|line| div().text_size(px(12.0)).line_height(px(16.0)).text_color(g.faint).child(line)))
                    // Where the tower's chain has it.
                    .children(running.and_then(|r| r.line(&l.key)).map(|line| {
                        let color = if line.starts_with("back to you") { ROSE } else if line == "merged" { CYAN } else { AMBER };
                        div().text_size(px(12.0)).text_color(rgb(color)).child(line.to_string())
                    }))
                    .when(can_ask, |el| {
                        el.cursor_pointer().hover(|s| s.bg(rgba(LINE))).on_click(cx.listener(move |this, _, _, cx| this.merge_act(&d2, MergeAct::Ask(key.clone()), cx)))
                    }),
            );
        }
        // The second step: what merging this one does, and what the others do meanwhile.
        let mut said: Vec<AnyElement> = vec![];
        if let Some(r) = running {
            let now = r.links.iter().find(|(k, l)| l != "merged" && !l.starts_with("passed over") && lines.iter().any(|x| &x.key == k)).or(r.links.last());
            let words = now.map(|(k, l)| format!("Merging in order: #{}: {l}.", k.rsplit('#').next().unwrap_or(""))).unwrap_or_else(|| "Merging in order…".into());
            said.push(cstat_busy(words));
        } else if let Some(why) = run.as_ref().and_then(|r| r.back.clone()).filter(|_| active.is_none()) {
            said.push(cstat(format!("Merging in order stopped: {why}."), true));
        }
        if let Some(l) = active {
            match &l.step {
                Step::Merging => said.push(cstat_busy(format!("Merging #{}…", l.pr.number))),
                Step::Failed(e) => said.push(cstat(not_merged(e), true)),
                _ => {
                    let mut line = format!("Merging #{} puts it into {} ({}).", l.pr.number, l.pr.base, l.pr.checks_line());
                    if let Some(rest) = others_line(l, &lines) {
                        line = format!("{line} {rest}");
                    }
                    said.push(cstat(line, false));
                    for w in l.gate.warnings.iter().chain(&l.gate.needs_override) {
                        said.push(div().text_size(px(12.0)).line_height(px(16.0)).text_color(rgb(AMBER)).child(w.clone()).into_any_element());
                    }
                }
            }
        } else if acts.is_empty() {
            // None of them can be merged: say why.
            said.extend(lines.iter().filter_map(|l| l.gate.blocked.clone()).take(1).map(|why| cstat(why, false)));
        }
        let mut buttons = acts_row();
        for (i, (label, primary, act)) in acts.iter().enumerate() {
            let (d2, act) = (d.clone(), act.clone());
            let (bid, what) = (format!("merge-{}-{i}", d.id), format!("{label}\u{1e}{act:?}"));
            let el = mbtn(bid.clone(), label, *primary, Some(i));
            // Cancel always goes: it sends nothing.
            buttons = buttons.child(if too_soon(&act, Some(std::time::Duration::ZERO)) || matches!(act, MergeAct::Start(_) | MergeAct::Ask(_)) {
                self.stands_for(Takes::First, el, bid, Some(i), what, cx, move |this, cx| this.merge_act(&d2, act.clone(), cx))
            } else {
                el.on_click(cx.listener(move |this, _, _, cx| this.merge_act(&d2, act.clone(), cx)))
            });
        }
        let mut words: Vec<AnyElement> = vec![card_title(&merge_heading(&lines).unwrap_or_else(|| d.title.clone())), rows.into_any_element()];
        words.extend(said);
        card_box(true)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(self.meta(tag, d, format!("{} · {}", d.stake(), d.waited(now_ms)), cx))
                    .child(self.hold_mark(d, cx)),
            )
            .child(self.room("words", 10.0, words, cx))
            .when(!acts.is_empty(), |el| el.child(buttons))
            .child(self.pr_words(d, now_ms, cx))
            .into_any_element()
    }

    /// A merge card's own words for its PRs: what was asked already (sent
    /// to their sessions), and a field to ask for more ("also add X"). What
    /// is typed goes to the PR's session as a change to make on it; the
    /// card stays for the merge.
    fn pr_words(&mut self, d: &Decision, now_ms: u64, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let id = d.id.clone();
        let many = d.prs.len() > 1;
        let mut out = v_flex().gap(px(6.0));
        for n in d.notes.iter().rev().take(3).rev() {
            let when = super::ago(n.at_ms.min(now_ms.max(n.at_ms)));
            let to = if n.to.is_empty() { String::new() } else { format!(" · sent to {}", n.to.join(", ")) };
            let which = if many { format!(" ({})", n.prs.iter().map(|k| format!("#{}", k.rsplit('#').next().unwrap_or(""))).collect::<Vec<_>>().join(", ")) } else { String::new() };
            out = out.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .text_color(rgb(CYAN))
                    .map(look::lines(3))
                    .child(format!("You asked{which}: “{}” · {when}{to}", n.text.split_whitespace().collect::<Vec<_>>().join(" "))),
            );
        }
        match self.asks.other_of_card(&id) {
            Some(field) => {
                let (id2, id3) = (id.clone(), id.clone());
                out = out.child(
                    h_flex()
                        .gap_1()
                        .items_end()
                        .pl_2()
                        .pr_1()
                        .py_1()
                        .rounded(px(12.0))
                        .bg(g.pill).map(look::edged)
                        .text_color(g.pill_text)
                        .child(div().flex_1().min_w_0().child(Textarea::new(&field).appearance(false).bordered(false).small().w_full().text_size(px(14.0)).text_color(g.pill_text)))
                        .child(
                            div()
                                .id(SharedString::from(format!("pr-words-add-{id}")))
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
                );
                let mut row = acts_row();
                row = row.child(self.sends_words(mbtn(format!("pr-words-send-{id}"), "Send to its session", false, None), format!("pr-words-send-{id}"), cx, move |this, cx| this.answer_words(&id2, cx)));
                row = row.child(mbtn(format!("pr-words-cancel-{id}"), "Cancel", false, None).on_click(cx.listener(move |this, _, _, cx| this.close_pr_words(&id3, cx))));
                out = out.child(row);
            }
            None => {
                let kept = self.other_kept(&id);
                let hint: &'static str = if many { "What more for its PRs? Name one as #number, or it goes to each. Enter sends it" } else { "What more for this PR? Enter sends it to its session" };
                out = out.child(
                    div()
                        .id(SharedString::from(format!("pr-words-{id}")))
                        .reach()
                        .px(px(12.0))
                        .py(px(9.0))
                        .rounded(px(12.0))
                        .bg(g.pill).map(look::edged)
                        .cursor_pointer()
                        .text_size(px(13.0))
                        .map(look::lines(2))
                        .text_color(if kept.is_some() { g.pill_text } else { g.pill_muted })
                        .child(match kept {
                            Some(k) => format!("More for the PR: “{k}”"),
                            None => format!("Want something more in {}? Type it here…", if many { "these PRs" } else { "this PR" }),
                        })
                        .on_click(cx.listener(move |this, _, window, cx| this.open_other(&id, 0, hint, window, cx))),
                );
            }
        }
        out.into_any_element()
    }

    /// Closes a merge card's field, keeping nothing of it.
    pub(super) fn close_pr_words(&mut self, id: &str, cx: &mut Context<Self>) {
        self.asks.close_other();
        crate::unsent::clear(&crate::unsent::Key::others_of(id));
        self.asks.forget_typed(id);
        cx.notify();
    }
}

/// The line under a PR's title that says what it does (`crate::describe::about`).
fn about_line(pr: &Pr) -> Option<AnyElement> {
    let g = glass();
    let el = div().text_size(px(13.0)).line_height(px(18.0));
    Some(
        match crate::describe::about(pr) {
            // At most two sentences (`describe::parse` cuts one that ran on): shown whole.
            About::Summary(s) => el.text_color(g.text).child(s),
            About::Opening(s) => el.text_color(g.muted).child(s),
            About::Missing { asked: true } => el.text_color(rgb(AMBER)).child("No description on GitHub. The tower asked its session to write one."),
            About::Missing { asked: false } => el.text_color(rgb(AMBER)).child("No description on GitHub."),
            About::Unknown => return None,
        }
        .into_any_element(),
    )
}

/// A PR known only from its decision: enough to show its row.
fn described(r: &PrRef) -> Pr {
    Pr {
        repo: r.repo.clone(),
        number: r.number,
        base: r.base.clone(),
        title: r.title.clone(),
        url: r.url.clone(),
        session: r.session.clone(),
        state: "open".into(),
        mergeable: "mergeable".into(),
        checks: crate::prs::Checks {
            state: match r.checks.as_str() {
                "fail" => "failing",
                "pending" => "pending",
                "none" => "none",
                _ => "passing",
            }
            .into(),
            ..Default::default()
        },
        review: r.review.clone(),
        score: r.score.clone(),
        validation: r.validation.clone(),
        impact: r.impact.clone(),
        body: r.body.clone(),
        described: r.body.as_deref().filter(|_| !r.summary.is_empty()).map(|b| crate::describe::Described { summary: r.summary.clone(), of: crate::describe::hash(b) }),
        asked_body: r.asked_body,
        ..Default::default()
    }
}

/// Whether it can be merged, as its decision says (a daemon that doesn't say: None).
fn gate_of(r: &PrRef) -> Option<Gate> {
    let m = r.merge.as_ref()?;
    let blocked = m.blocked.clone().or_else(|| (!m.can).then(|| "It can't be merged yet.".to_string()));
    Some(Gate { blocked, needs_override: m.needs_override.clone(), warnings: m.warnings.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(number: u64, base: &str, checks: &str, step: Step) -> Line {
        let pr = Pr {
            repo: "acme/shop".into(),
            number,
            base: base.into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            checks: crate::prs::Checks { state: checks.into(), failing: if checks == "failing" { vec!["lint".into()] } else { vec![] }, ..Default::default() },
            ..Default::default()
        };
        Line { key: pr.key(), gate: gate(&pr), pr, step, since: false }
    }

    fn labels(acts: &[(String, bool, MergeAct)]) -> Vec<&str> {
        acts.iter().map(|a| a.0.as_str()).collect()
    }

    /// A card asked once more because its checks failed ("Merge anyway")
    /// is built again when the PR changes: its CI was fixed (20 Nov: #1621
    /// kept "Merge anyway / Cancel" after "checks pass"), and back again
    /// when it fails once more. A merge under way is never dropped.
    #[test]
    fn a_merge_cards_buttons_follow_its_pr_when_its_checks_change() {
        let failing = line(1621, "dev", "failing", Step::Override);
        assert_eq!(labels(&merge_acts(std::slice::from_ref(&failing), false, None)), ["Merge anyway: the failure is unrelated", "Cancel"]);
        // Its session pushed the fix: the PR's checks pass, on a new commit.
        let mut fixed = line(1621, "dev", "passing", Step::Override);
        fixed.pr.head_sha = "d8dcb591".into();
        assert!(!keep_step(&Step::Override, Some(&failing.pr), Some(&fixed.pr)), "the PR changed: the step is over");
        let mut acts = super::super::Acts::default();
        acts.steps.insert(failing.key.clone(), Step::Override);
        let was = std::collections::BTreeMap::from([(failing.key.clone(), failing.pr.clone())]);
        let now = std::collections::BTreeMap::from([(fixed.key.clone(), fixed.pr.clone())]);
        acts.prs_changed(&was, &now);
        let step = acts.steps.get(&fixed.key).cloned().unwrap_or_default();
        assert_eq!(step, Step::Idle);
        let rebuilt = Line { step, ..fixed.clone() };
        assert_eq!(labels(&merge_acts(&[rebuilt], false, None)), ["Merge #1621"], "the normal merge button");
        // Even a step that stayed: "Merge anyway" only while a check fails.
        assert_eq!(labels(&merge_acts(&[fixed.clone()], false, None)), ["Confirm: merge #1621", "Cancel"]);
        // Unchanged: the step holds. A merge under way holds whatever changed.
        assert!(keep_step(&Step::Confirm, Some(&fixed.pr), Some(&fixed.pr)));
        assert!(keep_step(&Step::Merging, Some(&failing.pr), Some(&fixed.pr)));
        // It fails again (a new push): asked as a failing PR again, from the start.
        let again = line(1621, "dev", "failing", Step::Idle);
        assert!(!keep_step(&Step::Confirm, Some(&fixed.pr), Some(&again.pr)));
        assert_eq!(labels(&merge_acts(&[again], false, None)), ["Review #1621: its checks fail"]);
        // A new review, or a draft: over too.
        let mut reviewed = fixed.pr.clone();
        reviewed.review = Some(crate::reviews::Brief { status: "changes".into(), ..Default::default() });
        assert!(!keep_step(&Step::Confirm, Some(&fixed.pr), Some(&reviewed)));
        assert!(!keep_step(&Step::Confirm, Some(&fixed.pr), None), "gone from prs.json");
    }

    #[test]
    fn a_merge_card_asks_once_more_before_it_merges() {
        let both = "Merge #1273 and #1277, dev first";
        // At rest: the one button, named for what it merges; it begins with the first clean PR.
        let idle = [line(1273, "dev", "passing", Step::Idle), line(1277, "main", "passing", Step::Idle)];
        assert_eq!(merge_acts(&idle, false, None), [(both.to_string(), true, MergeAct::Start("acme/shop#1273".into()))]);
        // Asked: the second step names the PR; Cancel is key 2.
        let asked = [line(1273, "dev", "passing", Step::Confirm), line(1277, "main", "passing", Step::Idle)];
        let acts = merge_acts(&asked, false, None);
        assert_eq!(labels(&acts), ["Confirm: merge #1273", "Cancel"]);
        assert_eq!(acts[0].2, MergeAct::Go("acme/shop#1273".into(), false));
        assert_eq!(acts[1].2, MergeAct::Cancel("acme/shop#1273".into()));
        assert_eq!(others_line(&asked[0], &asked).as_deref(), Some("#1277 is next."));
        // While it merges there is nothing to press.
        assert!(merge_acts(&[line(1273, "dev", "passing", Step::Merging)], false, None).is_empty());
        // It didn't go: another try, or leave it.
        let failed = [line(1273, "dev", "passing", Step::Failed("a review is required".into()))];
        assert_eq!(labels(&merge_acts(&failed, false, None)), ["Try again", "Cancel"]);
        assert_eq!(not_merged("a review is required"), "Not merged: a review is required");
        assert_eq!(not_merged("Not merged: #57 has a new commit."), "Not merged: #57 has a new commit.");
        assert_eq!(not_merged(model::UNANSWERED), model::UNANSWERED, "whether it merges them isn't known");
    }

    /// "Merge all 3" is confirmed once, for the whole chain, which the tower
    /// then merges in order; while it does, the card can only stop it, and
    /// each row says where its PR stands.
    #[test]
    fn a_double_click_doesnt_answer_the_question_it_brought_up() {
        let ms = std::time::Duration::from_millis;
        let key = || "acme/shop#57".to_string();
        for act in [MergeAct::Override(key()), MergeAct::Go(key(), true), MergeAct::Go(key(), false), MergeAct::GoAll(vec![key()]), MergeAct::Stop("m1".into())] {
            assert!(too_soon(&act, Some(ms(10))) && too_soon(&act, Some(ms(500))), "{act:?}");
            assert!(!too_soon(&act, Some(ms(600))) && !too_soon(&act, None), "{act:?}");
        }
        for act in [MergeAct::Start(key()), MergeAct::Ask(key()), MergeAct::Cancel(key())] {
            assert!(!too_soon(&act, Some(ms(10))), "{act:?}");
        }
    }

    #[test]
    fn merge_all_is_confirmed_once_and_the_tower_merges_the_chain() {
        let k = |n: u64| format!("acme/shop#{n}");
        let idle = [line(1374, "dev", "none", Step::Idle), line(1375, "dev", "none", Step::Idle), line(1376, "dev", "passing", Step::Idle)];
        assert_eq!(merge_acts(&idle, false, None), [("Merge all 3".to_string(), true, MergeAct::Start(k(1374)))]);
        let asked = [line(1374, "dev", "none", Step::Confirm), line(1375, "dev", "none", Step::Idle), line(1376, "dev", "passing", Step::Idle)];
        let acts = merge_acts(&asked, true, None);
        assert_eq!(labels(&acts), ["Confirm: merge all 3 in order", "Cancel"]);
        assert_eq!(acts[0].2, MergeAct::GoAll(vec![k(1374), k(1375), k(1376)]));
        // One that fails its checks isn't in the chain (it stays for its own row).
        let mixed = [line(1374, "dev", "none", Step::Confirm), line(1375, "dev", "failing", Step::Idle), line(1376, "dev", "passing", Step::Idle)];
        assert_eq!(merge_acts(&mixed, true, None)[0], ("Confirm: merge #1374 and #1376 in order".to_string(), true, MergeAct::GoAll(vec![k(1374), k(1376)])));
        // A single PR keeps its own confirmation, merged here.
        assert_eq!(labels(&merge_acts(&[line(1374, "dev", "none", Step::Confirm)], true, None)), ["Confirm: merge #1374", "Cancel"]);

        // The daemon's chain, as the state carries it.
        let state = serde_json::json!({ "merges": [
            { "id": "m1", "card": "d9", "over": false, "links": [
                { "key": k(1374), "number": 1374, "step": { "step": "merged" }, "line": "merged" },
                { "key": k(1375), "number": 1375, "step": { "step": "waiting", "why": "GitHub is working out whether it merges cleanly" }, "line": "GitHub is working out whether it merges cleanly" },
                { "key": k(1376), "number": 1376, "step": { "step": "queued" }, "line": "next" } ] },
            { "id": "m0", "card": "d8", "over": true, "links": [
                { "key": k(9), "number": 9, "step": { "step": "back", "why": "its checks fail" }, "line": "back to you: 1 check failing: test after its session's fix" } ] } ] });
        let run = Run::of(&state, "d9").unwrap();
        assert_eq!((run.id.as_str(), run.over, run.line(&k(1375))), ("m1", false, Some("GitHub is working out whether it merges cleanly")));
        assert_eq!(merge_acts(&idle[1..], false, Some(&run)), [("Stop merging".to_string(), false, MergeAct::Stop("m1".into()))]);
        // One that came back: said on its card, whose button is the usual one again.
        let back = Run::of(&state, "d8").unwrap();
        assert_eq!(back.back.as_deref(), Some("#9 back to you: 1 check failing: test after its session's fix"));
        assert_eq!(labels(&merge_acts(&[line(9, "dev", "passing", Step::Idle)], false, Some(&back))), ["Merge #9"]);
        assert!(Run::of(&state, "d7").is_none());
    }

    /// 14 Nov: four PRs on eyzflow's card, #840 and #841 drafts, under
    /// "Merge PR #839 into dev, then PR #840 …, then PR #842", and a button
    /// that said "Merge both". Now the title, the button and its second step
    /// name the same two, the chain gets exactly those, and each draft's row
    /// says it isn't in this merge, and why.
    #[test]
    fn a_merge_card_with_drafts_names_the_two_it_merges() {
        let k = |n: u64| format!("acme/shop#{n}");
        let draft = |n: u64, step: Step| {
            let mut l = line(n, "dev", "pending", step);
            l.pr.draft = true;
            l.gate = gate(&l.pr);
            l
        };
        let card = |first: Step| [line(839, "dev", "passing", first), draft(840, Step::Idle), draft(841, Step::Idle), line(842, "dev", "passing", Step::Idle)];
        let idle = card(Step::Idle);
        assert_eq!(merge_acts(&idle, false, None), [("Merge #839 and #842".to_string(), true, MergeAct::Start(k(839)))]);
        assert_eq!(merge_heading(&idle).as_deref(), Some("Merge PR #839 into dev, then PR #842 into dev (acme/shop)"));
        assert_eq!(idle.iter().map(Line::held_back).collect::<Vec<_>>(), [None, Some("it's a draft".into()), Some("it's a draft".into()), None]);
        // Its second step names them again, and the tower's chain is given those two, no more.
        let acts = merge_acts(&card(Step::Confirm), true, None);
        assert_eq!(labels(&acts), ["Confirm: merge #839 and #842 in order", "Cancel"]);
        assert_eq!(acts[0].2, MergeAct::GoAll(vec![k(839), k(842)]));
        // Every one ready: "all 4"; none: the title says they aren't ready.
        let ready = [839, 840, 841, 842].map(|n| line(n, "dev", "passing", Step::Idle));
        assert_eq!(merge_acts(&ready, false, None)[0].0, "Merge all 4");
        assert_eq!(merge_heading(&ready[..2]).as_deref(), Some("Merge PR #839 into dev, then PR #840 into dev (acme/shop)"));
        let drafts = [draft(840, Step::Idle), draft(841, Step::Idle)];
        assert!(merge_acts(&drafts, false, None).is_empty());
        assert_eq!(merge_heading(&drafts).as_deref(), Some("Not ready to merge: PR #840 into dev, PR #841 into dev (acme/shop)"));
    }

    #[test]
    fn a_failing_check_holds_its_pull_request_back() {
        // The button skips the failing one (and is named for the other alone); it says so while the other is asked about.
        let mixed = [line(1273, "dev", "failing", Step::Idle), line(1277, "main", "passing", Step::Idle)];
        assert_eq!(merge_acts(&mixed, false, None), [("Merge #1277".to_string(), true, MergeAct::Start("acme/shop#1277".into()))]);
        let asked = [line(1273, "dev", "passing", Step::Confirm), line(1277, "main", "failing", Step::Idle), line(1280, "main", "pending", Step::Idle)];
        assert_eq!(others_line(&asked[0], &asked).as_deref(), Some("#1277 is held back: its checks fail. #1280 waits for its checks."));
        // From its own row it takes two more steps, the second explicit.
        let own = [line(1277, "main", "failing", Step::Confirm)];
        let acts = merge_acts(&own, false, None);
        assert_eq!((labels(&acts), &acts[0].2), (vec!["Checks fail: continue…", "Cancel"], &MergeAct::Override("acme/shop#1277".into())));
        let sure = [line(1277, "main", "failing", Step::Override)];
        assert_eq!(merge_acts(&sure, false, None)[0].2, MergeAct::Go("acme/shop#1277".into(), true));
        // Only failing ones left: no one-button merge, a way to look at the first.
        let only = [line(1277, "main", "failing", Step::Idle)];
        assert_eq!(merge_acts(&only, false, None), [("Review #1277: its checks fail".to_string(), false, MergeAct::Ask("acme/shop#1277".into()))]);
        assert_eq!(only[0].standing(), ("1 check fails".to_string(), ROSE));
        // A draft or a conflict can't be merged at all.
        let mut draft = line(9, "dev", "passing", Step::Idle);
        draft.pr.draft = true;
        draft.gate = gate(&draft.pr);
        assert!(merge_acts(&[draft.clone()], false, None).is_empty());
        assert_eq!(draft.standing().0, "a draft");
        assert_eq!(others_line(&only[0], &[only[0].clone(), draft]).as_deref(), Some("#9 isn't in this merge: it's a draft."));
    }

    #[test]
    fn a_merge_cards_row_says_where_its_review_stands_and_merging_stays_the_users() {
        let brief = |status: &str, rounds: u32, critical: u32| {
            let mut b = crate::reviews::Brief { status: status.into(), rounds, critical, ..Default::default() };
            b.line = crate::reviews::chip_line(&b);
            b
        };
        let with = |b: Option<crate::reviews::Brief>| {
            let mut l = line(12, "dev", "passing", Step::Idle);
            l.pr.review = b;
            l.gate = gate(&l.pr);
            l
        };
        assert_eq!(with(None).review(), None, "no review: no line");
        assert_eq!(with(Some(brief("reviewing", 0, 0))).review(), Some(("Reviewing…".into(), AMBER)));
        assert_eq!(with(Some(brief("changes", 2, 2))).review(), Some(("Review: 2 critical, round 2".into(), AMBER)));
        assert_eq!(with(Some(brief("agreed", 2, 0))).review(), Some(("Review: agreed".into(), CYAN)));
        // Not agreed: said plainly when it is asked about, and still the user's to merge.
        let open = [with(Some(brief("changes", 2, 2)))];
        assert!(open[0].gate.warnings.iter().any(|w| w == "The review isn't agreed: 2 critical issues open, round 2."));
        assert_eq!(merge_acts(&open, false, None), [("Merge #12".to_string(), true, MergeAct::Start("acme/shop#12".into()))]);
        let agreed = with(Some(brief("agreed", 2, 0)));
        assert!(agreed.gate.warnings.iter().all(|w| !w.contains("review")));
        // One the window knows only from its decision keeps its review.
        let r = PrRef { repo: "acme/shop".into(), number: 7, review: Some(brief("stuck", 3, 1)), ..Default::default() };
        assert_eq!(described(&r).review.unwrap().line, "Review: stuck after 3 rounds, yours to decide");
    }

    #[test]
    fn a_merge_cards_row_warns_of_a_breaking_change_naming_what_breaks_and_who_uses_it() {
        use crate::impact::{Dependent, Impact, Thing};
        let mut l = line(61, "dev", "passing", Step::Idle);
        l.pr.impact = Some(Impact {
            things: vec![Thing { kind: "function".into(), name: "formatTotal".into(), change: "renamed".into(), renamed_to: Some("formatAmount".into()), file: "src/money.ts".into() }],
            dependents: vec![Dependent { repo: "shop-web".into(), file: "src/cart/Total.tsx".into(), line: 4, uses: "formatTotal".into(), within: "renderTotal".into(), text: "formatTotal(cents)".into() }],
            searched: vec!["shop-api".into(), "shop-web".into()],
            ..Default::default()
        });
        l.gate = gate(&l.pr);
        let (line_text, breaks) = l.impact().unwrap();
        assert!(breaks);
        assert_eq!(l.breaking(), ["renames formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:4 in renderTotal"]);
        // Its score says no more than the warning: not shown twice; one with other reasons is.
        l.pr.score = Some(crate::prscore::union(&crate::prscore::Score::default(), &l.pr.impact.as_ref().unwrap().score()));
        assert_eq!(l.score_shown(), None);
        let mut both = l.pr.score.clone().unwrap();
        both = crate::prscore::union(&both, &crate::prscore::score(&crate::prscore::Evidence { files: vec!["db/migrations/1.sql".into()], ..Default::default() }));
        l.pr.score = Some(both);
        assert!(l.score_shown().is_some());
        assert_eq!(line_text, "Breaking change: renames formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:4 in renderTotal");
        assert!(l.gate.warnings.contains(&"Breaking change: renames formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:4 in renderTotal.".to_string()), "{:?}", l.gate.warnings);
        // Nothing outside depends on it: said quietly, no warning.
        let mut quiet = line(62, "dev", "passing", Step::Idle);
        quiet.pr.impact = Some(Impact { searched: vec!["shop-api".into(), "shop-web".into()], ..Default::default() });
        quiet.gate = gate(&quiet.pr);
        assert_eq!(quiet.impact(), Some(("Nothing outside depends on what it changes (no name others can use changes; searched 2 repos)".into(), false)));
        assert!(quiet.gate.warnings.iter().all(|w| !w.contains("Breaking")));
        // One the window knows only from its decision keeps it.
        let r = PrRef { repo: "acme/shop".into(), number: 61, impact: l.pr.impact.clone(), ..Default::default() };
        assert!(described(&r).impact.unwrap().breaks());
    }

    #[test]
    fn a_merge_cards_row_says_which_planned_checks_are_missing() {
        use crate::prscore::{Check, EdgeCase, Validation};
        let check = |id: &str, status: &str| Check { id: id.into(), what: format!("Check {id}"), how: "npm test".into(), evidence: "test output".into(), status: status.into(), ..Default::default() };
        let with = |checks: Vec<Check>| {
            let mut l = line(12, "dev", "passing", Step::Idle);
            l.pr.validation = Some(Validation { checks, edge_cases: vec![EdgeCase { case: "empty".into(), checks: vec!["c1".into()] }] });
            l.gate = gate(&l.pr);
            l
        };
        let all = with(vec![check("c1", "passed"), check("c2", "passed")]);
        assert_eq!(all.validation(), Some(("Both planned checks passed".into(), CYAN)));
        assert!(all.gate.warnings.iter().all(|w| !w.contains("Planned checks")));
        let missing = with(vec![check("c1", "passed"), check("c2", "not_run")]);
        assert_eq!(missing.validation(), Some(("Checks missing: c2 Check c2 (not run) (1 of 2 passed)".into(), AMBER)));
        assert!(missing.gate.warnings.contains(&"Planned checks not all passed: c2 Check c2 (not run).".to_string()));
        assert_eq!(with(vec![check("c1", "failed")]).validation().unwrap().1, ROSE, "a failed check is bad news");
        assert_eq!(line(12, "dev", "passing", Step::Idle).validation(), None, "no plan: no line");
        // One the window knows only from its decision keeps its checks.
        let r = PrRef { repo: "acme/shop".into(), number: 7, validation: missing.pr.validation.clone(), ..Default::default() };
        assert_eq!(described(&r).validation.unwrap().missing().len(), 1);
    }

    #[test]
    fn a_merge_cards_row_says_whether_the_pr_needs_a_human_review() {
        let ev = |files: &[&str]| crate::prscore::Evidence { title: "x".into(), files: files.iter().map(|f| f.to_string()).collect(), ..Default::default() };
        let with = |files: &[&str]| {
            let mut l = line(12, "dev", "passing", Step::Idle);
            l.pr.score = Some(crate::prscore::score(&ev(files)));
            l.gate = gate(&l.pr);
            l
        };
        let m = with(&["db/migrations/0042_orders.sql"]);
        assert_eq!(m.score(), Some(("Needs review: a database migration (db/migrations/0042_orders.sql)".into(), AMBER)));
        assert!(m.gate.warnings.contains(&"Needs review: a database migration (db/migrations/0042_orders.sql).".to_string()), "said before the merge too");
        let ui = with(&["src/Cart.tsx"]);
        assert_eq!(ui.score(), Some((crate::prscore::LOW_LINE.into(), CYAN)));
        assert!(ui.gate.warnings.iter().all(|w| !w.contains("review")));
        assert_eq!(line(12, "dev", "passing", Step::Idle).score(), None, "no score: no line");
        // One the window knows only from its decision keeps its score.
        let r = PrRef { repo: "acme/shop".into(), number: 7, score: m.pr.score.clone(), ..Default::default() };
        assert!(described(&r).score.unwrap().needs_review);
    }

    #[test]
    fn a_pull_request_the_tower_has_not_seen_shows_as_its_decision_says() {
        let r = PrRef { repo: "acme/shop".into(), number: 7, base: "dev".into(), title: "Fix the cart".into(), checks: "fail".into(), ..Default::default() };
        let pr = described(&r);
        assert_eq!((pr.key().as_str(), pr.open(), pr.checks.state.as_str(), pr.title.as_str()), ("acme/shop#7", true, "failing", "Fix the cart"));
        assert!(gate(&pr).needs_override.is_some());
        assert!(gate_of(&r).is_none(), "a daemon that doesn't say: worked out from its checks");
        // No checks ran: said so, not "checks pass".
        assert_eq!(described(&PrRef { checks: "none".into(), ..r.clone() }).checks.state, "none");
        // The daemon's own word on whether it merges (`prs[].merge`) is taken as it is.
        let held = PrRef {
            merge: Some(crate::orb::model::MergeGate { can: false, blocked: Some("It's a draft: mark it ready for review first.".into()), needs_override: None, warnings: vec!["It merges into main: that ships to production.".into()] }),
            ..r.clone()
        };
        let g = gate_of(&held).unwrap();
        assert_eq!((g.blocked.as_deref(), g.warnings.len()), (Some("It's a draft: mark it ready for review first."), 1));
        let anyway = PrRef { merge: Some(crate::orb::model::MergeGate { can: true, needs_override: Some("1 check failing: lint.".into()), ..Default::default() }), ..r };
        let g = gate_of(&anyway).unwrap();
        assert!(g.blocked.is_none() && g.needs_override.is_some());
    }

    /// A check that really failed has its own words, never those of a branch
    /// behind; one that never ran has nothing to repair, and says so.
    #[test]
    fn r24_a_failed_check_can_be_repaired_one_that_never_ran_says_so() {
        use crate::failed::{Came, Failed, tests::{pr, run}};
        let with = |came: Came, why: &str| Pr { failed: Some(Failed { sha: "a1".into(), runs: Some(vec![run("CI / test", came, why)]), ..Default::default() }), ..pr("a1", "failing") };
        let mind = |pr: &Pr| super::super::card::pr_facts(&Line { key: pr.key(), gate: crate::prs::gate(pr), pr: pr.clone(), step: Step::Idle, since: false }).1.first().map(|(_, s)| s.clone());
        let failed = with(Came::Failed, "Run npm test");
        assert_eq!((resolve_label(&failed), mind(&failed).as_deref()), (Some("Have it repaired"), Some("A check fails: CI / test")));
        let never = with(Came::Never, "it was cancelled");
        assert_eq!((resolve_label(&never), mind(&never).as_deref()), (None, Some("CI / test never ran: it was cancelled.")));
        assert_eq!(resolve_label(&pr("a1", "failing")), None, "not read yet");
        let asked = crate::fixes::Fix { what: crate::failed::CHECKS.into(), to: "t5".into(), ..Default::default() };
        assert_eq!(resolve_label(&Pr { fix: Some(asked), ..failed }), None, "its session is on it");
        assert_eq!(resolve_label(&Pr { merge_state: "behind".into(), ..pr("a1", "passing") }), Some("Bring up to date"));
    }
}

/// The button a merge card's PR gets for its conflicts: "Resolve conflicts"
/// (or "Bring up to date", only behind its base; "Have it repaired" for a
/// check that really failed) while nobody is on them; None when it merges
/// cleanly or its session is fixing it.
pub(super) fn resolve_label(pr: &Pr) -> Option<&'static str> {
    let what = crate::fixes::for_press(pr)?;
    // (Or somebody is being asked right now.)
    if pr.fix.as_ref().is_some_and(|f| f.taken()) {
        return None;
    }
    Some(match what {
        "conflicts" => "Resolve conflicts",
        crate::failed::CHECKS => "Have it repaired",
        _ => "Bring up to date",
    })
}
