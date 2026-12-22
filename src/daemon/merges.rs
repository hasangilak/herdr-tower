//! The merge chains in the daemon (see `crate::merges`): "Merge all N",
//! confirmed on a merge card, runs here, each chain on a thread of its own
//! with a look every `POLL_MS`, so it outlives the window and waits as long
//! as GitHub and the PRs' sessions take. The state carries every chain
//! (`merges`), so the cards show where each PR stands.
//!
//! - GitHub: `prs::fetch` to look, `prs::merge` to merge (pinned to the
//!   head looked at, the repo's method, never `--admin`), `prs::update_branch`
//!   for a branch with no session left.
//! - A PR that landed is reported as any merge from the Mac (`Prs::report_merged`):
//!   its chip moves, its session and the brain are told.
//! - A PR's session is asked through the send queue, as an instruction.
//! - Back to the user: a line in the record and on the card; the merge
//!   decision stays open with the PRs that are left.

use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::sendq::SendQueue;
use super::state::{Shared, lock};
use crate::merges::{self, Chain, Shown, Tick};
use crate::prs::{Pr, Prs, Refusal};

/// Chains that ended stay in the state this long (the card says how it ended).
const KEEP_OVER_MS: u64 = 10 * 60_000;

#[derive(Clone)]
pub struct Merges {
    chains: Arc<Mutex<Vec<Chain>>>,
    shared: Shared,
    prs: Prs,
    sendq: SendQueue,
}

static RUNNING: OnceLock<Merges> = OnceLock::new();

pub fn get() -> Option<&'static Merges> {
    RUNNING.get()
}

/// What a "Merge all N" names.
pub struct Press<'a> {
    /// The PRs to merge, in order.
    pub prs: &'a [String],
    /// What the card showed of each of its PRs, these and any other.
    pub shown: &'a Shown,
    /// The PRs on the card by now.
    pub now: Vec<String>,
}

impl Merges {
    pub fn new(shared: Shared, prs: Prs, sendq: SendQueue) -> Merges {
        Merges { chains: Arc::default(), shared, prs, sendq }
    }

    pub fn start(&self) {
        let _ = RUNNING.set(self.clone());
    }

    /// `start` (what `press` names of the merge card `card`, as `by`
    /// confirmed it), `stop` (`id`: nothing more is merged), `list`.
    pub fn request(&self, action: &str, id: &str, card: &str, press: &Press, by: &str) -> Result<Value> {
        match action {
            "start" => self.begin(card, press, by),
            "stop" => {
                let mut l = lock(&self.chains);
                let Some(c) = l.iter_mut().find(|c| c.id == id || (!card.is_empty() && c.card == card && !c.over())) else { bail!("no merge chain {id}") };
                c.stopped = true;
                let v = view(c);
                drop(l);
                self.publish();
                eprintln!("[merges] {id}: stopped by the user");
                Ok(v)
            }
            "list" | "" => Ok(json!({ "merges": lock(&self.chains).iter().map(view).collect::<Vec<_>>() })),
            other => bail!("merge chain {other}: use start, stop or list"),
        }
    }

    /// A running chain has this PR still to merge: the tower's auto-merge
    /// leaves it alone (`daemon::automerge`).
    pub fn holds(&self, key: &str) -> bool {
        lock(&self.chains).iter().any(|c| !c.over() && c.links.iter().any(|l| l.key == key && !l.step.done()))
    }

    fn begin(&self, card: &str, press: &Press, by: &str) -> Result<Value> {
        let keys = press.prs;
        if keys.is_empty() {
            bail!("no pull requests to merge");
        }
        let mut prs = vec![];
        for k in keys {
            let pr = self.prs.get(k).with_context(|| format!("{k} isn't a pull request the tower knows"))?;
            if !pr.open() {
                bail!("{k} isn't open");
            }
            if !press.shown.contains_key(k) {
                bail!("Not merged: this press doesn't say which commits its card showed. Look at the card again, then press once more.");
            }
            prs.push(pr);
        }
        // Each as GitHub has it at the press, which the store may not know yet.
        let mut unseen = vec![];
        for (k, pr) in keys.iter().zip(self.look_at(keys)) {
            let pr = pr.map_err(|e| {
                eprintln!("[merges] {card}: not started, {k} couldn't be looked at: {e:#}");
                anyhow::anyhow!("Not merged: GitHub couldn't be asked about {} just now. Press once more in a moment.", number(k))
            })?;
            unseen.push(if pr.open() { merges::unseen(&press.shown[k], &pr).unwrap_or_default() } else { String::new() });
        }
        if !unseen[0].is_empty() {
            bail!("Not merged: {} {}. Look at the card again.", number(&keys[0]), unseen[0]);
        }
        let now = crate::history::now_ms();
        let chain = {
            let mut l = lock(&self.chains);
            if let Some(c) = l.iter().find(|c| !c.over() && (c.card == card || c.links.iter().any(|x| keys.contains(&x.key)))) {
                bail!("{} is merging them already", c.id);
            }
            l.retain(|c| !c.over() || now.saturating_sub(c.started_ms) < KEEP_OVER_MS * 6);
            let id = format!("m{:x}", now & 0xffff_ffff);
            let mut chain = Chain::new(&id, card, prs[0].space.clone(), by, &prs, now);
            for (l, u) in chain.links.iter_mut().zip(&unseen) {
                l.unseen = u.clone();
                l.base = press.shown[&l.key].base.clone();
            }
            l.push(chain.clone());
            chain
        };
        eprintln!("[merges] {}: merging {} in order, as {by} confirmed", chain.id, keys.join(", "));
        self.publish();
        let (me, id) = (self.clone(), chain.id.clone());
        thread::Builder::new().name(format!("merge {id}")).spawn(move || me.run(&id)).context("starting the merge chain")?;
        let mut v = view(&chain);
        v["says"] = says(press, &unseen).into();
        Ok(v)
    }

    /// These PRs as GitHub has them now, a few asked at once. All of it ends
    /// before the window stops waiting for its answer (`protocol::wait_for`):
    /// a chain never starts after it has said that nothing came of the press.
    fn look_at(&self, keys: &[String]) -> Vec<Result<Pr>> {
        let from = std::time::Instant::now();
        let ask = |k: &String| merges::World::look(&Real { prs: self.prs.clone(), sendq: self.sendq.clone() }, k);
        keys.chunks(6)
            .flat_map(|some| {
                if from.elapsed() > SLOW {
                    return some.iter().map(|_| Err(anyhow::anyhow!("GitHub answers too slowly"))).collect();
                }
                thread::scope(|s| {
                    let asked: Vec<_> = some.iter().map(|k| s.spawn(move || ask(k))).collect();
                    asked.into_iter().map(|a| a.join().unwrap_or_else(|_| bail!("the look at it broke off"))).collect::<Vec<_>>()
                })
            })
            .collect()
    }

    /// Runs chain `id` to its end. Each look is made on a copy, so the
    /// state stays readable while GitHub is asked.
    fn run(&self, id: &str) {
        let world = Real { prs: self.prs.clone(), sendq: self.sendq.clone() };
        loop {
            let Some(mut chain) = lock(&self.chains).iter().find(|c| c.id == id).cloned() else { return };
            let tick = merges::tick(&mut chain, &world, crate::history::now_ms());
            {
                let mut l = lock(&self.chains);
                if let Some(c) = l.iter_mut().find(|c| c.id == id) {
                    // Stopped meanwhile: kept so.
                    chain.stopped |= c.stopped;
                    *c = chain.clone();
                }
            }
            self.publish();
            match tick {
                Tick::Again => {}
                Tick::Later => thread::sleep(Duration::from_millis(merges::POLL_MS)),
                Tick::Over => {
                    let merged: Vec<String> = chain.links.iter().filter(|l| l.step == merges::Step::Merged).map(|l| format!("#{}", l.number)).collect();
                    eprintln!("[merges] {id}: over ({} merged{})", merged.len(), if chain.stopped { ", stopped" } else { "" });
                    return;
                }
            }
        }
    }

    fn publish(&self) {
        let now = crate::history::now_ms();
        let views: Vec<Value> = lock(&self.chains).iter().filter(|c| !c.over() || now.saturating_sub(c.started_ms) < KEEP_OVER_MS * 6).map(view).collect();
        self.shared.update(|s| s.merges = views);
    }
}

/// No more PRs are looked at for a press after this long; those under way take
/// `prs::ASK_LIMIT` at most. Both together stay under `protocol::wait_for`.
const SLOW: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(10) };

/// "#57", of `acme/shop#57`.
fn number(key: &str) -> String {
    format!("#{}", key.rsplit('#').next().unwrap_or(key))
}

/// What of a card a chain leaves on it, for the answer to its press: the first
/// PR the user hadn't seen so with what comes after it, and what came since.
fn says(press: &Press, unseen: &[String]) -> String {
    let and = |l: &[String]| l.iter().map(|k| number(k)).collect::<Vec<_>>().join(" and ");
    let mut out = vec![];
    if let Some(i) = unseen.iter().position(|u| !u.is_empty()) {
        let after = &press.prs[i + 1..];
        let with = if after.is_empty() { String::new() } else { format!(", and {} after it", and(after)) };
        out.push(format!("{} {}: it stays on the card for you{with}.", number(&press.prs[i]), unseen[i]));
    }
    let came: Vec<String> = press.now.iter().filter(|k| !press.shown.contains_key(*k)).cloned().collect();
    if !came.is_empty() {
        out.push(format!("{} came to the card since: {} there for you.", and(&came), if came.len() == 1 { "it waits" } else { "they wait" }));
    }
    out.join(" ")
}

fn view(c: &Chain) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    v["over"] = c.over().into();
    for (i, l) in c.links.iter().enumerate() {
        v["links"][i]["line"] = l.step.line().into();
    }
    v
}

/// GitHub and the tower, for real.
struct Real {
    prs: Prs,
    sendq: SendQueue,
}

impl merges::World for Real {
    fn look(&self, key: &str) -> Result<Pr> {
        let mut pr = self.prs.get(key).with_context(|| format!("{key} is no longer known"))?;
        let v = crate::prs::fetch(self.prs.gh(), &pr.repo, pr.number)?;
        crate::prs::apply_gh(&mut pr, &v);
        Ok(pr)
    }

    fn merge(&self, pr: &Pr, sha: &str) -> Result<Pr, Refusal> {
        eprintln!("[merges] merging {} at {sha}", pr.key());
        crate::prs::merge(self.prs.gh(), &pr.repo, pr.number, sha, &pr.base, false)
    }

    fn update_branch(&self, pr: &Pr) -> Result<()> {
        eprintln!("[merges] {}: bringing its branch up to date on GitHub", pr.key());
        crate::prs::update_branch(self.prs.gh(), &pr.repo, pr.number)
    }

    fn ask(&self, pr: &Pr, text: &str) -> Result<()> {
        if pr.session.is_empty() || !crate::hc::is_live(&pr.session) {
            bail!("its session isn't running");
        }
        self.sendq.add(&pr.session, text, &[])?;
        eprintln!("[merges] {}: its session ({}) is asked to fix it", pr.key(), pr.session);
        Ok(())
    }

    fn landed(&self, pr: &Pr, by: &str) {
        eprintln!("[merges] {} landed", pr.key());
        if self.prs.report_merged(&pr.key(), by).is_none() {
            eprintln!("[merges] {}: GitHub doesn't say it's merged yet: the chip follows with the next look", pr.key());
        }
    }

    fn back(&self, chain: &Chain, pr: &Pr, why: &str) {
        let merged: Vec<String> = chain.links.iter().filter(|l| l.step == merges::Step::Merged).map(|l| format!("#{}", l.number)).collect();
        let left: Vec<String> = chain.links.iter().filter(|l| !l.step.done()).map(|l| format!("#{}", l.number)).collect();
        let text = format!(
            "Merging in order stopped at #{}: {why}.{} Left on the card for you: {}.",
            pr.number,
            if merged.is_empty() { String::new() } else { format!(" Merged before it: {}.", merged.join(", ")) },
            left.join(", ")
        );
        eprintln!("[merges] {}: back to the user: {why}", chain.id);
        if !cfg!(test) {
            let entry = crate::history::Entry { kind: "merge".into(), status: Some("back".into()), space: chain.space.clone(), text, record: true, ..Default::default() };
            crate::history::later(move || crate::history::append(entry));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merges::{Step, World};

    /// A `gh` that plays a script: each `pr view` of a PR answers its next
    /// look (the last one stays); `pr merge` makes it merged; `pr
    /// update-branch` moves it on to its looks after the update.
    fn fake_gh(dir: &std::path::Path, scenario: Value) -> std::path::PathBuf {
        std::fs::write(dir.join("scenario.json"), scenario.to_string()).unwrap();
        let script = dir.join("gh");
        std::fs::write(
            &script,
            r#"#!/usr/bin/python3 -I
import fcntl, json, os, sys, time
d = os.path.dirname(os.path.abspath(__file__))
a = sys.argv[1:]
open(os.path.join(d, "calls.log"), "a").write(" ".join(a) + "\n")
sc = json.load(open(os.path.join(d, "scenario.json")))
stp = os.path.join(d, "state.json")
if os.path.exists(os.path.join(os.path.dirname(stp), "slow")): time.sleep(0.4)
# (Several are asked at once: one after the other from here, none forgets what another noted.)
turn = open(stp + ".lock", "w"); fcntl.flock(turn, fcntl.LOCK_EX)
st = json.load(open(stp)) if os.path.exists(stp) else {}
def save():
    with open(stp, "w") as f: json.dump(st, f)
if a[:2] == ["repo", "view"]:
    print('{"viewerDefaultMergeMethod":"MERGE"}'); sys.exit(0)
n = a[2]
p = sc[n]
if a[:2] == ["pr", "view"]:
    if st.get("merged-" + n):
        v = dict(p["looks"][-1]); v["state"] = "MERGED"; print(json.dumps(v)); sys.exit(0)
    looks = p["after_update"] if st.get("updated-" + n) else p["looks"]
    i = st.get("seen-" + n, 0); st["seen-" + n] = i + 1; save()
    print(json.dumps(looks[min(i, len(looks) - 1)])); sys.exit(0)
if a[:2] == ["pr", "merge"]:
    st["merged-" + n] = True; save(); sys.exit(0)
if a[:2] == ["pr", "update-branch"]:
    st["updated-" + n] = True; st["seen-" + n] = 0; save(); sys.exit(0)
print("fake gh: " + " ".join(a), file=sys.stderr); sys.exit(1)
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn look(n: u64, mergeable: &str, state: &str, sha: &str) -> Value {
        json!({
            "number": n, "title": format!("PR {n}"), "url": format!("https://github.com/acme/api/pull/{n}"), "state": "OPEN", "isDraft": false,
            "mergeable": mergeable, "mergeStateStatus": state, "baseRefName": "dev", "headRefName": format!("b{n}"), "headRefOid": sha,
            "statusCheckRollup": [{ "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-11-13T12:00:00Z" }],
        })
    }

    /// Against a fake GitHub (nothing real is merged): #1 merges at once; #2
    /// is UNKNOWN twice while GitHub works it out after #1 landed, then
    /// clean; #3 has fallen behind dev, and with no session to ask its
    /// branch is brought up to date on GitHub, then it merges at its new head.
    #[test]
    fn a_three_pr_chain_merges_in_order_against_a_fake_github() {
        let dir = std::env::temp_dir().join(format!("tower-merges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gh = fake_gh(
            &dir,
            json!({
                "1": { "looks": [look(1, "MERGEABLE", "CLEAN", "a1")] },
                "2": { "looks": [look(2, "UNKNOWN", "UNKNOWN", "b1"), look(2, "UNKNOWN", "UNKNOWN", "b1"), look(2, "MERGEABLE", "CLEAN", "b1")] },
                "3": { "looks": [look(3, "MERGEABLE", "BEHIND", "c1")], "after_update": [look(3, "UNKNOWN", "UNKNOWN", "c2"), look(3, "MERGEABLE", "CLEAN", "c2")] },
            }),
        );
        let known: Vec<Pr> = (1..=3)
            .map(|n| Pr { repo: "acme/api".into(), number: n, base: "dev".into(), state: "open".into(), mergeable: "mergeable".into(), space: Some("shop".into()), waiting: true, ..Default::default() })
            .collect();
        std::fs::write(dir.join("prs.json"), json!({ "prs": known }).to_string()).unwrap();
        let prs = Prs::at(dir.join("prs.json"), gh);
        let world = Real { prs: prs.clone(), sendq: SendQueue::at(dir.join("queue.json")) };
        let mut chain = Chain::new("m1", "d1", Some("shop".into()), "mac", &known, 0);
        let mut now = 0;
        for _ in 0..40 {
            match merges::tick(&mut chain, &world, now) {
                Tick::Again => {}
                Tick::Later => now += merges::POLL_MS,
                Tick::Over => break,
            }
        }
        assert!(chain.links.iter().all(|l| l.step == Step::Merged), "{chain:?}");
        let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap();
        let did: Vec<&str> = calls.lines().filter(|l| l.starts_with("pr merge") || l.starts_with("pr update-branch")).collect();
        assert_eq!(
            did,
            [
                "pr merge 1 --repo acme/api --merge --match-head-commit a1",
                "pr merge 2 --repo acme/api --merge --match-head-commit b1",
                "pr update-branch 3 --repo acme/api",
                "pr merge 3 --repo acme/api --merge --match-head-commit c2",
            ]
        );
        // Each landed as a merge from the Mac: the store has them merged.
        assert!((1..=3).all(|n| prs.get(&format!("acme/api#{n}")).is_some_and(|p| p.state == "merged")));
        assert_eq!(world.look("acme/api#2").unwrap().merge_state, "clean", "GitHub's merge state is read");
        // What a running chain still has to merge is its own: the tower's auto-merge leaves it alone.
        let m = Merges::new(Shared::new(super::super::state::State::new("ptt", "test", "test")), prs.clone(), SendQueue::at(dir.join("queue2.json")));
        let mut running = Chain::new("m2", "d2", None, "mac", &known, 0);
        running.links[0].step = Step::Merged;
        lock(&m.chains).push(running);
        assert!(!m.holds("acme/api#1") && m.holds("acme/api#2") && m.holds("acme/api#3"));
        lock(&m.chains)[0].stopped = true;
        assert!(!m.holds("acme/api#2"), "stopped: not its any more");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Three PRs of one card, as it showed them, and GitHub with `now` of them (number, head, base).
    fn card_of_three(tag: &str, now: [(&str, &str); 3]) -> (std::path::PathBuf, Merges, Vec<String>, Shown) {
        let dir = std::env::temp_dir().join(format!("tower-merges-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let looks: serde_json::Map<String, Value> = (1..=3u64)
            .zip(now)
            .map(|(n, (sha, base))| {
                let mut v = look(n, "MERGEABLE", "CLEAN", sha);
                v["baseRefName"] = base.into();
                (n.to_string(), json!({ "looks": [v] }))
            })
            .collect();
        let gh = fake_gh(&dir, looks.into());
        let known: Vec<Pr> = (1..=3)
            .map(|n| Pr { repo: "acme/api".into(), number: n, base: "dev".into(), head_sha: format!("seen{n}"), state: "open".into(), mergeable: "mergeable".into(), waiting: true, ..Default::default() })
            .collect();
        std::fs::write(dir.join("prs.json"), json!({ "prs": known }).to_string()).unwrap();
        let shown = known.iter().map(|p| (p.key(), merges::As { head: p.head_sha.clone(), base: p.base.clone() })).collect();
        let shared = Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let m = Merges::new(shared, Prs::at(dir.join("prs.json"), gh), SendQueue::at(dir.join("queue.json")));
        (dir, m, known.iter().map(Pr::key).collect(), shown)
    }

    /// The numbers merged once the chain is over, in order.
    fn merged(dir: &std::path::Path, m: &Merges) -> Vec<String> {
        for _ in 0..400 {
            if lock(&m.chains).iter().all(Chain::over) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
        calls.lines().filter_map(|l| l.strip_prefix("pr merge ")).map(|l| l.split(' ').next().unwrap().to_string()).collect()
    }

    /// The card showed three PRs. One got a commit the user never saw, or goes into another branch
    /// by now, and the tower may not know it yet: it isn't merged, nor what comes after it, and both
    /// the answer and the card's row name it.
    #[test]
    fn a_pr_that_changed_since_its_card_showed_it_stops_the_chain_there() {
        for (how, at, now, why) in [
            ("commit", 1, ("other", "dev"), "has a new commit since the card showed it"),
            ("base", 1, ("seen2", "main"), "merges into main now, not into dev as the card showed"),
            ("last", 2, ("other", "dev"), "has a new commit since the card showed it"),
        ] {
            let mut all = [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")];
            all[at] = now;
            let (dir, m, keys, shown) = card_of_three(&format!("changed-{how}"), all);
            let v = m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
            let before: Vec<String> = (1..=at).map(|n| n.to_string()).collect();
            assert_eq!(merged(&dir, &m), before, "{how}");
            let says = v["says"].as_str().unwrap_or("");
            let after = if at == 1 { ", and #3 after it" } else { "" };
            assert_eq!(says, format!("#{} {why}: it stays on the card for you{after}.", at + 1), "{how}");
            let c = lock(&m.chains)[0].clone();
            assert_eq!(c.links[at].step, Step::Back(format!("it {why}")), "{how}");
            assert!(c.links[at + 1..].iter().all(|l| l.step == Step::Queued));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Somebody merged it (after one more commit) or closed it before the press: there is nothing left to see, and the rest goes on.
    #[test]
    fn a_pr_that_is_merged_or_closed_already_stops_no_chain() {
        for state in ["MERGED", "CLOSED"] {
            let (dir, m, keys, shown) = card_of_three(&format!("over-{state}"), [("seen1", "dev"), ("other", "dev"), ("seen3", "dev")]);
            let f = dir.join("scenario.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["2"]["looks"][0]["state"] = state.into();
            std::fs::write(&f, v.to_string()).unwrap();
            let v = m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
            assert_eq!((merged(&dir, &m), v["says"].as_str()), (vec!["1".to_string(), "3".into()], Some("")), "{state}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// GitHub has no answer about one of them, or takes too long for all of them: nothing is merged, and the card says so in words.
    #[test]
    fn a_press_github_has_no_answer_to_merges_nothing() {
        let seen = [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")];
        let (dir, m, keys, shown) = card_of_three("no-answer", seen);
        let f = dir.join("scenario.json");
        let whole = std::fs::read_to_string(&f).unwrap();
        let mut v: Value = serde_json::from_str(&whole).unwrap();
        v["2"]["looks"] = json!([]);
        std::fs::write(&f, v.to_string()).unwrap();
        let start = |keys: &[String], shown: &Shown| m.request("start", "", "d1", &Press { prs: keys, shown, now: keys.to_vec() }, "mac").unwrap_err().to_string();
        assert_eq!(start(&keys, &shown), "Not merged: GitHub couldn't be asked about #2 just now. Press once more in a moment.");
        // (The same three over and over: seven are more than are asked at once.)
        std::fs::write(&f, whole).unwrap();
        std::fs::write(dir.join("slow"), "").unwrap();
        let seven: Vec<String> = keys.iter().cycle().take(7).cloned().collect();
        assert_eq!(start(&seven, &shown), "Not merged: GitHub couldn't be asked about #1 just now. Press once more in a moment.");
        assert!(merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The card and GitHub agree, and only the tower's own record is old: nothing to ask about.
    #[test]
    fn what_the_card_showed_counts_not_what_the_tower_had_noted() {
        let (dir, m, keys, mut shown) = card_of_three("noted", [("new1", "main"), ("new2", "main"), ("new3", "main")]);
        for (n, a) in (1..).zip(shown.values_mut()) {
            *a = merges::As { head: format!("new{n}"), base: "main".into() };
        }
        let v = m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
        assert_eq!((merged(&dir, &m), v["says"].as_str()), (vec!["1".to_string(), "2".into(), "3".into()], Some("")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Somebody sends it into another branch after the press, before its turn: not where the user sent it.
    #[test]
    fn a_pr_that_goes_elsewhere_after_the_press_is_back_to_the_user() {
        let (dir, m, keys, shown) = card_of_three("moved", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let f = dir.join("scenario.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let mut main = v["2"]["looks"][0].clone();
        main["baseRefName"] = "main".into();
        v["2"]["looks"].as_array_mut().unwrap().push(main);
        std::fs::write(&f, v.to_string()).unwrap();
        m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1"]);
        assert_eq!(lock(&m.chains)[0].links[1].step, Step::Back("it merges into main now, not into dev as the card showed".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first in turn has changed, or a press that doesn't say what its card showed (a window from
    /// before it did): nothing is merged, and one sentence says what to do.
    #[test]
    fn a_press_about_something_the_user_didnt_see_merges_nothing() {
        let all = [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")];
        let (dir, m, keys, shown) = card_of_three("first", [("other", "dev"), all[1], all[2]]);
        let start = |m: &Merges, keys: &[String], shown: &Shown| m.request("start", "", "d1", &Press { prs: keys, shown, now: keys.to_vec() }, "mac").map(|_| ()).map_err(|e| e.to_string());
        let e = start(&m, &keys, &shown).unwrap_err();
        assert_eq!(e, "Not merged: #1 has a new commit since the card showed it. Look at the card again.");
        assert!(merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, m, keys, shown) = card_of_three("unnamed", all);
        let without = |k: usize, f: fn(&mut merges::As)| {
            let mut s = shown.clone();
            f(s.get_mut(&keys[k]).unwrap());
            s
        };
        let mut gone = shown.clone();
        gone.remove(&keys[2]);
        for (how, s) in [("nothing", Shown::new()), ("one missing", gone)] {
            let e = start(&m, &keys, &s).unwrap_err();
            assert_eq!(e, "Not merged: this press doesn't say which commits its card showed. Look at the card again, then press once more.", "{how}");
        }
        // A card that didn't know them yet.
        for s in [without(0, |a| a.head.clear()), without(0, |a| a.base.clear())] {
            assert_eq!(start(&m, &keys, &s).unwrap_err(), "Not merged: #1 wasn't read yet when the card showed it. Look at the card again.");
        }
        assert!(merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        assert_eq!(start(&m, &keys, &shown), Ok(()));
        assert_eq!(merged(&dir, &m), ["1", "2", "3"], "as the card showed them: all of it, as before");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only two of the three were on the card when it was pressed: the third is on it by now, and stays.
    #[test]
    fn a_pr_that_came_to_the_card_since_is_not_merged_and_is_named() {
        let (dir, m, keys, mut shown) = card_of_three("came", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        shown.remove(&keys[2]);
        let v = m.request("start", "", "d1", &Press { prs: &keys[..2], shown: &shown, now: keys.clone() }, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1", "2"]);
        assert_eq!(v["says"], "#3 came to the card since: it waits there for you.");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
