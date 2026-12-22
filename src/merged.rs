//! A finding's bug space, closed by the tower once its fix is in dev
//! (`[findings] close_when_merged`, on by default): its sessions, its
//! reviewer and its own tower end, and its clean worktrees go, as `tower
//! space close` does it (never forced: worktrees with work in them stay).
//!
//! Only a bug space: the space a finding was spun out to (`crate::findings`,
//! the book is the authority), never a standing one, never one closed,
//! archived or closing. It closes when every PR of it (made there, or by one
//! of its sessions) is merged into dev, there is at least one, and none is
//! open; and nothing of it is at work or waiting on the user: no session
//! working, blocked or starting, no job left running, no instruction
//! waiting to be sent, no card open for the user (held ones too), no task
//! in flight, and its own tower not in a turn (the close ends it unasked).
//!
//! A PR closed without a merge holds it (the fix may not be in), as one
//! merged elsewhere than dev does. The daemon looks at every bug space each
//! look, and at once after a merge (`daemon::missions::merged`); a space
//! closes once it has stayed so for `CLOSE_AFTER_MS` (a session told of the
//! merge reads idle for a moment before its turn starts). `tower finding
//! merged` shows each bug space's verdict without closing anything.

use std::collections::BTreeMap;
use std::io::IsTerminal;

use anyhow::Result;
use serde_json::{Value, json};

use crate::findings::Book;
use crate::hc::SessionStatus;
use crate::missions::State;
use crate::prs::Pr;
use crate::spaces::Spaces;

/// A bug space closes once it has been ready to close this long, look
/// after look.
pub const CLOSE_AFTER_MS: u64 = 60_000;

/// One live session (or terminal of an agent) in a bug space.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Here {
    pub address: String,
    pub name: String,
    pub status: String,
    /// A job it left running (`crate::running`): its turn may be over, its work isn't.
    pub job: Option<String>,
    /// Instructions waiting for it in the send queue.
    pub queued: usize,
}

/// What one look knows.
pub struct Look<'a> {
    pub book: &'a Book,
    pub spaces: &'a Spaces,
    /// Every PR the tower knows, whatever its state.
    pub prs: &'a [Pr],
    /// The live sessions of each space, by the space's name.
    pub here: &'a BTreeMap<String, Vec<Here>>,
    /// The cards open for the user (the state's decisions, held ones too).
    pub decisions: &'a [Value],
    /// Tasks still in flight in a space, with its sessions (`Ledger::in_flight`).
    pub tasks: &'a dyn Fn(&str, &[&str]) -> usize,
    /// Each space's own tower (`daemon::brains::towers`: `{"status": "working", …}`):
    /// not among its sessions, and the close ends it without asking.
    pub towers: &'a BTreeMap<String, Value>,
    /// Whether the session of a PR in dev is asked for a look at it there, or
    /// was and may still answer (`daemon::prod_ask::settling`). Nobody's is
    /// while another bug waits for the place its space holds.
    pub asked: &'a dyn Fn(&Pr) -> bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Its fix is in dev and nothing of it works or waits: close it. Its PRs.
    Close(Vec<String>),
    /// It stays open, and why.
    Hold(String),
}

/// The bug spaces the tower may close: those findings were spun out to,
/// their missions neither standing, closed, archived nor closing. With
/// the findings spun out to each.
pub fn bug_spaces(book: &Book, spaces: &Spaces) -> Vec<(String, Vec<String>)> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in book.findings.iter().filter(|f| f.state == "spun-out" && !f.spun_to.trim().is_empty()) {
        let Some((name, m)) = crate::missions::of(spaces, f.spun_to.trim()) else { continue };
        if m.standing || m.state == State::Closed || m.archived_ms.is_some() || m.closing_ms.is_some() {
            continue;
        }
        out.entry(name.clone()).or_default().push(f.id.clone());
    }
    out.into_iter().collect()
}

/// Whether `space`'s fix is in dev and nothing of it works or waits.
pub fn verdict(look: &Look, space: &str) -> Verdict {
    // Its own sessions: by the exact name (a bug space found in it carries its name and more).
    let here: &[Here] = look.here.iter().find(|(k, _)| k.eq_ignore_ascii_case(space)).map(|(_, v)| v.as_slice()).unwrap_or(&[]);
    let addresses: Vec<&str> = here.iter().map(|h| h.address.as_str()).collect();
    let mut prs: Vec<&Pr> = look
        .prs
        .iter()
        .filter(|p| p.space.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case(space)) || (!p.session.is_empty() && addresses.contains(&p.session.as_str())))
        .collect();
    prs.sort_by_key(|p| p.key());
    let keys = |list: &[&&Pr]| list.iter().map(|p| p.key()).collect::<Vec<_>>().join(", ");
    if prs.is_empty() {
        return Verdict::Hold("no PR of it yet".into());
    }
    let open: Vec<&&Pr> = prs.iter().filter(|p| p.open()).collect();
    if !open.is_empty() {
        return Verdict::Hold(format!("{} {} still open", keys(&open), if open.len() == 1 { "is" } else { "are" }));
    }
    let unmerged: Vec<&&Pr> = prs.iter().filter(|p| p.state != "merged").collect();
    if !unmerged.is_empty() {
        return Verdict::Hold(format!("{} {} closed without a merge", keys(&unmerged), if unmerged.len() == 1 { "was" } else { "were" }));
    }
    if let Some(p) = prs.iter().find(|p| !crate::prscore::is_dev(&p.base)) {
        return Verdict::Hold(format!("{} was merged into {}, not dev", p.key(), if p.base.is_empty() { "another branch" } else { &p.base }));
    }
    // What it left for dev has no result there yet.
    if let Some(p) = prs.iter().find(|p| crate::into_dev::owing(p)) {
        return Verdict::Hold(format!("{} has checks to run on dev", p.key()));
    }
    // For a while its session is still wanted: only it can say what it saw there.
    if let Some(p) = prs.iter().find(|p| addresses.contains(&p.session.as_str()) && (look.asked)(p)) {
        return Verdict::Hold(format!("{} is looked at on dev first", p.key()));
    }
    for h in here {
        let who = if h.name.is_empty() || h.name == h.address { h.address.clone() } else { format!("{} ({})", h.name, h.address) };
        match SessionStatus::parse(&h.status) {
            SessionStatus::Working => return Verdict::Hold(format!("{who} is working")),
            SessionStatus::Blocked => return Verdict::Hold(format!("{who} waits on the user")),
            // No status yet: it may be starting a turn (a session moved to another account, say).
            SessionStatus::Starting => return Verdict::Hold(format!("{who} is starting")),
            _ => {}
        }
        if let Some(job) = &h.job {
            return Verdict::Hold(format!("{who} runs a job: {job}"));
        }
        if h.queued > 0 {
            return Verdict::Hold(format!("{} instruction{} wait{} to be sent to {who}", h.queued, if h.queued == 1 { "" } else { "s" }, if h.queued == 1 { "s" } else { "" }));
        }
    }
    // Its own tower in a turn (told of the merge, say): the close would cut it off.
    if let Some(t) = look.towers.iter().find(|(k, _)| k.eq_ignore_ascii_case(space)).map(|(_, t)| t)
        && let Some(st @ ("working" | "starting")) = t["status"].as_str()
    {
        return Verdict::Hold(format!("its own tower is {st}"));
    }
    let of_here = |d: &Value| d["sessions"].as_array().into_iter().flatten().any(|w| w["address"].as_str().is_some_and(|a| addresses.contains(&a)));
    if let Some(d) = look.decisions.iter().find(|d| !settled(d) && (d["space"].as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case(space)) || of_here(d))) {
        let title = d["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or("a question");
        return Verdict::Hold(format!("a card waits for the user there: {}", title.trim()));
    }
    match (look.tasks)(space, &addresses) {
        0 => {}
        n => return Verdict::Hold(format!("{n} task{} still in flight there", if n == 1 { " is" } else { "s are" })),
    }
    Verdict::Close(prs.iter().map(|p| p.key()).collect())
}

/// A card that is over (the state carries open ones; a stray settled one doesn't hold).
fn settled(d: &Value) -> bool {
    matches!(d["state"].as_str(), Some("closed" | "answered" | "settled" | "done" | "dropped"))
}

/// What the record says of a bug space the tower closed (`close` is what
/// `missions::close_named` returned): "Closed by the tower: its fix is
/// merged into dev (o/app#12). Ended 2 sessions and its tower; removed 1
/// worktree; kept 1 (fix-x: 1 commit on fix-x not pushed or merged)."
pub fn closed_line(prs: &[String], close: &Value) -> String {
    let list = |k: &str| close[k].as_array().cloned().unwrap_or_default();
    let ended = list("sessions_ended").len();
    let mut parts = vec![format!(
        "Ended {} session{}{}",
        ended,
        if ended == 1 { "" } else { "s" },
        if close["tower_ended"].as_array().is_some_and(|t| !t.is_empty()) { " and its tower" } else { "" }
    )];
    let removed = list("worktrees_removed").len();
    if removed > 0 {
        parts.push(format!("removed {removed} worktree{}", if removed == 1 { "" } else { "s" }));
    }
    let kept: Vec<String> = list("kept_worktrees")
        .iter()
        .map(|w| {
            let what = w["branch"].as_str().filter(|b| !b.is_empty()).or(w["path"].as_str()).unwrap_or("");
            format!("{what}: {}", w["why"].as_str().unwrap_or("it has work in it").trim_end_matches('.'))
        })
        .collect();
    if !kept.is_empty() {
        parts.push(format!("kept {} worktree{} ({})", kept.len(), if kept.len() == 1 { "" } else { "s" }, kept.join("; ")));
    }
    let left = list("sessions_left");
    if !left.is_empty() {
        parts.push(format!("left {} ({})", left.len(), left.iter().map(|t| t["why"].as_str().unwrap_or("")).collect::<Vec<_>>().join("; ")));
    }
    format!("Closed by the tower: its fix is merged into dev ({}). {}.", prs.join(", "), parts.join("; "))
}

/// The sessions Herdr lists now, by space, for `tower finding merged`
/// (with the daemon's view of their jobs and queued instructions, when it runs).
fn here_now() -> Option<BTreeMap<String, Vec<Here>>> {
    let rows = crate::hc::list_on(None).ok()?;
    let state: Value = std::fs::read_to_string(crate::config::ui_dir().join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let agent = |a: &str| state["agents"].as_array().into_iter().flatten().find(|x| x["address"].as_str() == Some(a)).cloned().unwrap_or_default();
    let mut out: BTreeMap<String, Vec<Here>> = BTreeMap::new();
    for row in &rows {
        let Some(x) = crate::missions::seen_of(row, None, None) else { continue };
        let a = agent(&x.address);
        let job = a["jobs"].as_array().and_then(|j| j.first()).and_then(|j| j["what"].as_str()).map(String::from);
        out.entry(x.space.clone()).or_default().push(Here { address: x.address, name: x.name, status: x.status, job, queued: a["queued"].as_u64().unwrap_or(0) as usize });
    }
    Some(out)
}

/// `tower finding merged`: each bug space, and whether the tower closes it
/// now its fix is merged (or why it stays open). Closes nothing.
pub fn view() -> Result<Value> {
    let book = crate::findings::load_from(&crate::findings::path());
    let spaces = crate::spaces::load_from(&crate::config::ui_dir());
    let prs: Vec<Pr> = crate::prs::load_from(&crate::config::ui_dir()).into_values().collect();
    let here = here_now().ok_or_else(|| anyhow::anyhow!("Herdr couldn't be asked for its sessions"))?;
    let state: Value = std::fs::read_to_string(crate::config::ui_dir().join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let decisions: Vec<Value> = state["decisions"].as_array().cloned().unwrap_or_default();
    let ledger = crate::agenda::Ledger::load_from(&crate::agenda::path());
    let tasks = |space: &str, here: &[&str]| ledger.in_flight(space, here);
    let towers: BTreeMap<String, Value> = state["missions"]["spaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["name"].as_str()?.to_string(), m.get("tower").filter(|t| t.is_object())?.clone())))
        .collect();
    let (cfg, now) = (crate::config::Config::live(), crate::history::now_ms());
    let asked = |p: &Pr| crate::daemon::prod_ask::settling(cfg.prs.asks_for_prod(), &state["missions"]["findings"], &state["releases"], p, now);
    let look = Look { book: &book, spaces: &spaces, prs: &prs, here: &here, decisions: &decisions, tasks: &tasks, towers: &towers, asked: &asked };
    let on = cfg.findings.close_when_merged;
    let list: Vec<Value> = bug_spaces(&book, &spaces)
        .into_iter()
        .map(|(space, findings)| match verdict(&look, &space) {
            Verdict::Close(prs) => json!({ "space": space, "findings": findings, "closes": true, "prs": prs }),
            Verdict::Hold(why) => json!({ "space": space, "findings": findings, "closes": false, "why": why }),
        })
        .collect();
    Ok(json!({ "on": on, "after_s": CLOSE_AFTER_MS / 1000, "spaces": list }))
}

/// `view`, in a few lines.
pub fn print(v: &Value) {
    let on = v["on"].as_bool().unwrap_or(false);
    println!(
        "{}",
        if on {
            format!("The tower closes a bug space by itself once every PR of it is merged into dev and nothing there has worked or waited on you for {} s.", v["after_s"])
        } else {
            "Off: the tower closes no bug space by itself ([findings] close_when_merged = false).".into()
        }
    );
    for s in v["spaces"].as_array().into_iter().flatten() {
        let ids = s["findings"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        let name = s["space"].as_str().unwrap_or("");
        if s["closes"] == true {
            let prs = s["prs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            println!("  {ids:6} {name}: {} (its fix is merged: {prs})", if on { "closes" } else { "would close" });
        } else {
            println!("  {ids:6} {name}: stays open, {}", s["why"].as_str().unwrap_or(""));
        }
    }
}

pub fn cmd(json_out: bool) -> Result<()> {
    let v = view()?;
    if json_out || !std::io::stdout().is_terminal() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print(&v);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::findings::Finding;
    use crate::missions::Mission;

    fn book(spun: &[(&str, &str)]) -> Book {
        Book { findings: spun.iter().map(|(id, to)| Finding { id: id.to_string(), state: "spun-out".into(), spun_to: to.to_string(), ..Default::default() }).collect(), ..Default::default() }
    }

    fn spaces(list: &[(&str, State)]) -> Spaces {
        let mut s = Spaces::default();
        for (name, state) in list {
            s.missions.insert(name.to_string(), Mission { state: *state, ..Mission::born(1) });
        }
        s
    }

    fn pr(n: u64, space: &str, state: &str, base: &str) -> Pr {
        Pr { repo: "o/app".into(), number: n, space: Some(space.into()), state: state.into(), base: base.into(), ..Default::default() }
    }

    fn idle(address: &str) -> Here {
        Here { address: address.into(), name: address.into(), status: "idle".into(), ..Default::default() }
    }

    fn at(list: &[(&str, Vec<Here>)]) -> BTreeMap<String, Vec<Here>> {
        list.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    const BUG: &str = "shop › bug-cart";

    #[test]
    fn a_bug_space_closes_once_every_pr_of_it_is_merged_into_dev_and_nothing_there_works_or_waits() {
        let (b, s) = (book(&[("f1", BUG)]), spaces(&[(BUG, State::Ready)]));
        let no_tasks = |_: &str, _: &[&str]| 0;
        let no_towers = BTreeMap::new();
        let nobody = |_: &Pr| false;
        let check = |prs: &[Pr], here: &BTreeMap<String, Vec<Here>>, decisions: &[Value]| verdict(&Look { book: &b, spaces: &s, prs, here, decisions, tasks: &no_tasks, towers: &no_towers, asked: &nobody }, BUG);
        let quiet = at(&[(BUG, vec![idle("t1"), idle("t2")])]);
        // Every PR merged into dev: it closes.
        assert_eq!(check(&[pr(12, BUG, "merged", "dev"), pr(14, BUG, "merged", "develop")], &quiet, &[]), Verdict::Close(vec!["o/app#12".into(), "o/app#14".into()]));
        // No PR yet, one still open, one closed without a merge, one merged elsewhere: it stays.
        assert_eq!(check(&[], &quiet, &[]), Verdict::Hold("no PR of it yet".into()));
        assert_eq!(check(&[pr(12, BUG, "merged", "dev"), pr(13, BUG, "open", "dev")], &quiet, &[]), Verdict::Hold("o/app#13 is still open".into()));
        assert_eq!(check(&[pr(12, BUG, "merged", "dev"), pr(13, BUG, "closed", "dev")], &quiet, &[]), Verdict::Hold("o/app#13 was closed without a merge".into()));
        assert_eq!(check(&[pr(12, BUG, "merged", "main")], &quiet, &[]), Verdict::Hold("o/app#12 was merged into main, not dev".into()));
        // An open PR made by one of its sessions, whatever space it was filed under, holds it too.
        let by_session = Pr { session: "t2".into(), space: None, ..pr(15, "", "open", "dev") };
        assert_eq!(check(&[pr(12, BUG, "merged", "dev"), by_session], &quiet, &[]), Verdict::Hold("o/app#15 is still open".into()));
        // Merged with a check left for dev: it stays until that has a result there.
        let left = crate::prscore::Check { id: "c1".into(), status: crate::prscore::AFTER.into(), when: crate::prscore::AFTER.into(), ..Default::default() };
        let mut owing = Pr { validation: Some(crate::prscore::Validation { checks: vec![left], ..Default::default() }), ..pr(12, BUG, "merged", "dev") };
        assert_eq!(check(&[owing.clone()], &quiet, &[]), Verdict::Hold("o/app#12 has checks to run on dev".into()));
        owing.follow = Some(crate::into_dev::Follow { state: "done".into(), ..Default::default() });
        assert!(matches!(check(&[owing], &quiet, &[]), Verdict::Close(_)));
        // Its session is asked for a look at it on dev: it stays for that, while it is there to answer.
        let of_one = |session: &str| {
            let (prs, both) = ([Pr { session: session.into(), ..pr(12, BUG, "merged", "dev") }], |p: &Pr| p.number == 12);
            verdict(&Look { book: &b, spaces: &s, prs: &prs, here: &quiet, decisions: &[], tasks: &no_tasks, towers: &no_towers, asked: &both }, BUG)
        };
        assert_eq!(of_one("t1"), Verdict::Hold("o/app#12 is looked at on dev first".into()));
        assert!(matches!(of_one("t77"), Verdict::Close(_)), "its session has ended: nobody is left to look");
        // Something of it at work, or waiting on the user: it stays.
        let merged = [pr(12, BUG, "merged", "dev")];
        let with = |h: Here| at(&[(BUG, vec![idle("t1"), h])]);
        assert_eq!(check(&merged, &with(Here { status: "working".into(), ..idle("t2") }), &[]), Verdict::Hold("t2 is working".into()));
        assert_eq!(check(&merged, &with(Here { status: "blocked".into(), name: "fixer".into(), ..idle("t2") }), &[]), Verdict::Hold("fixer (t2) waits on the user".into()));
        assert_eq!(check(&merged, &with(Here { job: Some("the e2e suite".into()), ..idle("t2") }), &[]), Verdict::Hold("t2 runs a job: the e2e suite".into()));
        assert_eq!(check(&merged, &with(Here { queued: 1, ..idle("t2") }), &[]), Verdict::Hold("1 instruction waits to be sent to t2".into()));
        assert_eq!(check(&merged, &with(Here { status: String::new(), ..idle("t2") }), &[]), Verdict::Hold("t2 is starting".into()));
        // Its own tower in a turn (it isn't among its sessions): it stays; ready or blocked, it doesn't hold.
        let tower = |st: &str| [(BUG.to_string(), json!({ "name": "tower-x", "status": st, "address": "t9" }))].into_iter().collect::<BTreeMap<_, _>>();
        let with_tower = |st: &str| verdict(&Look { book: &b, spaces: &s, prs: &merged, here: &quiet, decisions: &[], tasks: &no_tasks, towers: &tower(st), asked: &nobody }, BUG);
        assert_eq!(with_tower("working"), Verdict::Hold("its own tower is working".into()));
        assert_eq!(with_tower("starting"), Verdict::Hold("its own tower is starting".into()));
        assert_eq!(with_tower("ready"), Verdict::Close(vec!["o/app#12".into()]));
        // A card for the user there (by the space's name, or one of its sessions'), held or not.
        let card = json!({ "state": "open", "space": BUG, "title": "Deploy it to dev?" });
        assert_eq!(check(&merged, &quiet, &[card]), Verdict::Hold("a card waits for the user there: Deploy it to dev?".into()));
        let held = json!({ "state": "open", "hold": { "until": 9 }, "title": "Which fixture?", "sessions": [{ "address": "t1" }] });
        assert_eq!(check(&merged, &quiet, &[held]), Verdict::Hold("a card waits for the user there: Which fixture?".into()));
        // A task still in flight there.
        let one_task = |sp: &str, here: &[&str]| usize::from(sp == BUG && here.contains(&"t1"));
        assert_eq!(verdict(&Look { book: &b, spaces: &s, prs: &merged, here: &quiet, decisions: &[], tasks: &one_task, towers: &no_towers, asked: &nobody }, BUG), Verdict::Hold("1 task is still in flight there".into()));
        // Nothing live there at all (quiet): it closes, its worktrees with it.
        assert_eq!(check(&merged, &BTreeMap::new(), &[]), Verdict::Close(vec!["o/app#12".into()]));
    }

    #[test]
    fn only_a_findings_bug_space_by_its_exact_name_never_a_standing_or_other_one() {
        let nested = format!("{BUG} › bug-coupon");
        let b = book(&[("f1", BUG), ("f2", &nested), ("f3", "Gone › bug-old")]);
        let mut s = spaces(&[(BUG, State::Ready), (&nested, State::Open), ("Gone › bug-old", State::Closed), ("Shop", State::Ready), ("Docs › bug-like", State::Ready)]);
        // A space named like a bug space, but no finding was spun out to it: never the tower's to close.
        assert_eq!(bug_spaces(&b, &s), vec![(BUG.to_string(), vec!["f1".to_string()]), (nested.clone(), vec!["f2".to_string()])]);
        s.missions.get_mut(BUG).unwrap().standing = true;
        s.missions.get_mut(&nested).unwrap().closing_ms = Some(5);
        assert!(bug_spaces(&b, &s).is_empty(), "standing, or closing already");
        s.missions.get_mut(BUG).unwrap().standing = false;
        s.missions.get_mut(BUG).unwrap().archived_ms = Some(9);
        assert!(bug_spaces(&b, &s).is_empty(), "archived");
        // The nested bug space's sessions and PRs aren't its parent's (exact names, not prefixes).
        let s = spaces(&[(BUG, State::Ready), (&nested, State::Open)]);
        let here = at(&[(BUG, vec![idle("t1")]), (&nested, vec![Here { status: "working".into(), ..idle("t9") }])]);
        let prs = [pr(12, BUG, "merged", "dev"), pr(20, &nested, "open", "dev")];
        let no_tasks = |_: &str, _: &[&str]| 0;
        let no_towers = BTreeMap::new();
        let nobody = |_: &Pr| false;
        let look = Look { book: &b, spaces: &s, prs: &prs, here: &here, decisions: &[], tasks: &no_tasks, towers: &no_towers, asked: &nobody };
        assert_eq!(verdict(&look, BUG), Verdict::Close(vec!["o/app#12".into()]));
        assert_eq!(verdict(&look, &nested), Verdict::Hold("o/app#20 is still open".into()));
    }

    #[test]
    fn the_record_says_what_the_close_ended_removed_and_kept() {
        let close = json!({
            "sessions_ended": [{ "address": "t1" }, { "address": "t2" }],
            "tower_ended": ["t3"],
            "worktrees_removed": ["/w/a"],
            "kept_worktrees": [{ "path": "/w/b", "branch": "fix-b", "why": "1 commit on fix-b not pushed or merged" }],
        });
        assert_eq!(
            closed_line(&["o/app#12".into()], &close),
            "Closed by the tower: its fix is merged into dev (o/app#12). Ended 2 sessions and its tower; removed 1 worktree; kept 1 worktree (fix-b: 1 commit on fix-b not pushed or merged)."
        );
        assert_eq!(closed_line(&["o/app#3".into()], &json!({})), "Closed by the tower: its fix is merged into dev (o/app#3). Ended 0 sessions.");
    }
}
