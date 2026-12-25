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

use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::decisions::Decisions;
use super::fixes::Hands;
use super::sendq::SendQueue;
use super::state::{Shared, lock};
use crate::fixes::Fix;
use crate::impact::{self, FileDiff, Impact};
use crate::merges::{self, Brings, Chain, Shown, Tick};
use crate::prs::{Merging, Pr, Prs, Refusal};
use crate::prscore;

/// Chains that ended stay in the state this long (the card says how it ended).
const KEEP_OVER_MS: u64 = 10 * 60_000;

#[derive(Clone)]
pub struct Merges {
    chains: Arc<Mutex<Vec<Chain>>>,
    shared: Shared,
    prs: Prs,
    sendq: SendQueue,
    decisions: Decisions,
    /// How long a press may take to be answered (`PRESS`).
    answers: Duration,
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
    pub fn new(shared: Shared, prs: Prs, sendq: SendQueue, decisions: Decisions) -> Merges {
        Merges { chains: Arc::default(), shared, prs, sendq, decisions, answers: PRESS }
    }

    pub fn start(&self) {
        self.follow_holds();
        let _ = RUNNING.set(self.clone());
    }

    /// From now on a merge card put on hold holds its merges.
    pub(super) fn follow_holds(&self) {
        let (me, prs) = (self.clone(), self.prs.clone());
        let stand = move |d: &crate::decisions::Decision| {
            if let Some(e) = prs.unread() {
                bail!("the tower's file of its PRs can't be read ({e})");
            }
            // (Whether it is out is asked first: once it isn't, the PR says what came of it.)
            let keys: Vec<String> = match d.kind {
                crate::decisions::Kind::Merge => d.prs.iter().map(|r| r.key.clone()).collect(),
                _ => {
                    let all = prs.list();
                    d.merges_meant(&all).into_iter().chain(d.merge_made(&all)).map(Pr::key).collect()
                }
            };
            Ok(keys.iter().filter_map(|k| Some((prs.is_out(k), prs.get(k)?))).collect())
        };
        self.decisions.on_hold(move |d| me.held(d), stand);
    }

    /// The user put the merge card `d` on hold, or dismissed it: nothing of it is merged until they press for it, by the
    /// tower itself or by a "Merge all" under way. (Let go, it waits for that press: only `begin` lifts it.)
    fn held(&self, d: &crate::decisions::Decision) {
        let Some(h) = &d.hold else { return };
        let keys: Vec<String> = match d.kind {
            crate::decisions::Kind::Merge => d.prs.iter().map(|p| p.key.clone()).collect(),
            // What a session asks, "merge #61, please": those it asks for wait as a card's own do.
            _ => self.decisions.look_up_held(&d.id, &self.prs.list()),
        };
        if keys.is_empty() {
            return;
        }
        // (On the PRs first, as `stop` does.)
        self.prs.hold_as(&keys, h.since_ms, h.wiped);
        if !self.prs.saved() {
            self.decisions.owe_marks(&keys, h.since_ms, h.wiped);
        }
        let running = {
            let mut l = lock(&self.chains);
            let has = |c: &Chain| c.card == d.id || c.links.iter().any(|x| !x.step.done() && keys.contains(&x.key));
            l.iter_mut().filter(|c| !c.over() && has(c)).map(|c| c.stopped = true).count()
        };
        if running > 0 {
            self.publish();
        }
        eprintln!("[merges] {}: {}, so {} wait for the user", d.id, if h.wiped { "dismissed" } else { "on hold" }, keys.join(", "));
    }

    /// `start` (what `press` names of the merge card `card`, as `by`
    /// confirmed it), `stop` (`id`: nothing more is merged), `list`.
    pub fn request(&self, action: &str, id: &str, card: &str, press: &Press, by: &str) -> Result<Value> {
        match action {
            "start" => self.begin(card, press, by),
            "stop" => {
                let named = |c: &Chain| c.id == id || (!card.is_empty() && c.card == card && !c.over());
                let Some(left) = lock(&self.chains).iter().find(|c| named(c)).map(|c| c.links.iter().filter(|l| !l.step.done()).map(|l| l.key.clone()).collect::<Vec<_>>()) else {
                    bail!("no merge chain {id}")
                };
                // On the PRs first: once the chain is over the tower's own merges would take them, and
                // the chain itself asks them last. (Not under the chains' lock: who hears of it asks for them.)
                self.prs.stop_merging(&left);
                let mut l = lock(&self.chains);
                let Some(c) = l.iter_mut().find(|c| named(c)) else { bail!("no merge chain {id}") };
                c.stopped = true;
                let mut v = view(c);
                drop(l);
                // (In the PRs' file alone: a tower that stops before it can be written wouldn't know it at its next start.)
                if !left.is_empty() && !self.prs.saved() {
                    v["says"] = format!("Stopped: the rest waits for your press. {}", super::decisions::NOWHERE).into();
                }
                self.publish();
                eprintln!("[merges] {id}: stopped by the user; {} stay theirs until the next press", if left.is_empty() { "none".into() } else { left.join(", ") });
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

    /// The PRs running chains still have to merge.
    pub fn holding(&self) -> Vec<String> {
        lock(&self.chains).iter().filter(|c| !c.over()).flat_map(|c| c.links.iter().filter(|l| !l.step.done()).map(|l| l.key.clone())).collect()
    }

    fn world(&self) -> Real {
        Real { prs: self.prs.clone(), sendq: self.sendq.clone(), chains: self.chains.clone(), decisions: self.decisions.clone(), chain: String::new(), out: Mutex::default() }
    }

    fn begin(&self, card: &str, press: &Press, by: &str) -> Result<Value> {
        let keys = press.prs;
        if keys.is_empty() {
            bail!("no pull requests to merge");
        }
        let (pressed, until) = (crate::history::now_ms(), Instant::now() + self.answers);
        let mut prs = vec![];
        for k in keys {
            let pr = self.prs.known(k).map_err(|e| anyhow::anyhow!("Not merged: {e:#}"))?;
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
        for ((k, pr), known) in keys.iter().zip(self.look_at(keys, until)).zip(&mut prs) {
            let pr = pr.map_err(|e| {
                eprintln!("[merges] {card}: not started, {k} couldn't be looked at: {e:#}");
                anyhow::anyhow!("Not merged: GitHub couldn't be asked about {} just now. Press once more in a moment.", number(k))
            })?;
            known.head = pr.head.clone();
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
            // (Whoever pressed may have been told by now that nothing came of it.)
            if Instant::now() > until {
                bail!("Not merged: it took too long until GitHub had said what is there now. Press once more in a moment.");
            }
            l.retain(|c| !c.over() || now.saturating_sub(c.started_ms) < KEEP_OVER_MS * 6);
            let id = format!("m{:x}", now & 0xffff_ffff);
            let mut chain = Chain::new(&id, card, prs[0].space.clone(), by, &prs, now);
            for (l, u) in chain.links.iter_mut().zip(&unseen) {
                l.unseen = u.clone();
                l.base = press.shown[&l.key].base.clone();
                l.seen = press.shown[&l.key].head.clone();
                l.agreed = prs.iter().any(|p| p.key() == l.key && p.review.as_ref().is_some_and(|r| r.agreed_at(&l.seen)));
            }
            l.push(chain.clone());
            chain
        };
        // Put on hold while GitHub was asked: that is the newer word. (Asked with the chain there: a hold from here on stops it.)
        if let Some(k) = keys.iter().find(|k| self.prs.get(k).is_some_and(|p| p.held_ms.is_some_and(|at| at > pressed))) {
            lock(&self.chains).retain(|c| c.id != chain.id);
            let how = if self.prs.get(k).is_some_and(|p| p.held_as == crate::prs::HeldAs::Dismissed) { "'s card was dismissed" } else { " was put on hold" };
            bail!("Not merged: {}{how} meanwhile. Press once more when it is to go in.", number(k));
        }
        // This press is the newer word than a stop before it, not than one since the chain is there. (After the chain has them: the tower's own merges leave them to it.)
        keys.iter().for_each(|k| self.prs.press_again(k, pressed));
        // And than a hold before it: the card is on hold no longer.
        self.decisions.pressed(keys, pressed);
        keys.iter().for_each(|k| self.prs.let_go(k, pressed));
        eprintln!("[merges] {}: merging {} in order, as {by} confirmed", chain.id, keys.join(", "));
        self.publish();
        let (me, id) = (self.clone(), chain.id.clone());
        thread::Builder::new().name(format!("merge {id}")).spawn(move || me.run(&id)).context("starting the merge chain")?;
        let mut v = view(&chain);
        v["says"] = says(press, &unseen).into();
        Ok(v)
    }

    /// These PRs as GitHub has them now, a few asked at once, each on a
    /// thread of its own: one look is several questions to GitHub, and what
    /// has no answer by `until` isn't waited for.
    fn look_at(&self, keys: &[String], until: Instant) -> Vec<Result<Pr>> {
        let mut out = vec![];
        for some in keys.chunks(6) {
            let mut got: Vec<Result<Pr>> = some.iter().map(|_| Err(anyhow::anyhow!("GitHub answers too slowly"))).collect();
            let (tell, told) = mpsc::channel();
            for (i, k) in some.iter().cloned().enumerate().filter(|_| Instant::now() < until) {
                let (world, tell) = (self.world(), tell.clone());
                thread::spawn(move || drop(tell.send((i, merges::World::look(&world, &k)))));
            }
            // (Theirs are left: with all of them done, there is nothing more to wait for.)
            drop(tell);
            while let Ok((i, pr)) = told.recv_timeout(until.saturating_duration_since(Instant::now())) {
                got[i] = pr;
            }
            out.extend(got);
        }
        out
    }

    /// Runs chain `id` to its end. Each look is made on a copy, so the
    /// state stays readable while GitHub is asked.
    fn run(&self, id: &str) {
        let world = Real { chain: id.to_string(), ..self.world() };
        loop {
            let Some(mut chain) = lock(&self.chains).iter().find(|c| c.id == id).cloned() else { return };
            let tick = merges::tick(&mut chain, &world, crate::history::now_ms());
            // On the PRs first: once the chain is over the tower's own merges would take what came after.
            if let Some((back, after)) = chain.behind().filter(|(_, after)| !after.is_empty()) {
                self.prs.stop_behind(&after, &format!("#{}", back.number));
                eprintln!("[merges] {id}: {} came back; {} after it stay the user's until the next press", back.key, after.join(", "));
            }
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

/// A press has its answer after this long, whatever GitHub does, and no chain
/// starts later: well before the window stops waiting for it
/// (`protocol::wait_for`), or it would say that nothing came of the press.
const PRESS: Duration = Duration::from_secs(60);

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

/// What merging `pr` changes `now` that it didn't when it was `seen`: files
/// of a guarded kind (where they are and where they were) and breaks, in the words of a score. One nobody `asked`
/// for may not change a guarded file the card showed either. What the
/// `others` of its stack showed counts as shown too, but only just so.
fn brings(pr: &Pr, asked: bool, seen: Vec<FileDiff>, others: Vec<FileDiff>, now: &Merging, roots: &[std::path::PathBuf]) -> Brings {
    let just_so = |f: &FileDiff| seen.iter().chain(&others).any(|s| impact::same(s, f));
    if now.files.iter().all(just_so) && seen.iter().all(|s| now.files.iter().any(|f| f.path == s.path)) {
        return Brings::Same;
    }
    let known = |f: &FileDiff| just_so(f) || (asked && seen.iter().any(|s| s.path == f.path));
    // (One that moved: where it was, too, as `Merging::paths`.)
    let files: Vec<String> = now.files.iter().filter(|f| !known(f)).flat_map(|f| std::iter::once(&f.path).chain(&f.was)).cloned().collect();
    // (Checked by building what uses it, at this very commit: no break.)
    let clean = pr.impact.iter().flat_map(|i| &i.reports).any(|r| r.verdict == "clean" && r.sha == now.head);
    let mut breaks = if clean { Impact::default() } else { impact::of_pr(&pr.repo, now, roots) };
    if breaks.breaks() {
        let shown = seen.iter().chain(&others).cloned().collect();
        let before = impact::of_pr(&pr.repo, &Merging { files: shown, ..Default::default() }, roots);
        breaks.dependents.retain(|d| !before.dependents.iter().any(|b| (&b.repo, &b.uses) == (&d.repo, &d.uses)));
    }
    let new = prscore::union(&prscore::real_score("", &files), &breaks.score());
    if new.needs_review { Brings::New(new.reason().to_string()) } else { Brings::Changed }
}

/// GitHub and the tower, for real.
struct Real {
    prs: Prs,
    sendq: SendQueue,
    chains: Arc<Mutex<Vec<Chain>>>,
    decisions: Decisions,
    /// The chain it runs (""): none, a look alone.
    chain: String,
    /// Its merge that is out now, until its PR says what came of it.
    out: Mutex<Option<crate::prs::Out>>,
}

/// Whether the request `f` asks for just this: `what`, for the branch `pr` goes into now.
fn same_request(f: &Fix, pr: &Pr, what: &str) -> bool {
    f.what == what && f.base == pr.base
}

impl Real {
    /// Its own session is there to be asked. (As it is known now: who is at
    /// its address can have been noted in this very look.)
    fn its_own_there(&self, pr: &Pr, live: &dyn Fn(&str) -> bool) -> bool {
        let another = self.prs.get(&pr.key()).is_some_and(|p| p.strangers.contains(&pr.session));
        !another && !pr.session.is_empty() && live(&pr.session)
    }

    /// What its session was asked about `pr` before the user pressed, and hasn't read yet.
    fn unread(&self, pr: &Pr) -> Option<(Fix, u64)> {
        let f = self.prs.get(&pr.key())?.fix.filter(|f| f.to == pr.session)?;
        let id = f.queued.filter(|id| merges::World::waits(self, *id))?;
        Some((f, id))
    }

    /// Asked before the user pressed, and not read yet: once is enough, when it asks for `what`,
    /// names the branch the PR goes into now, and still goes in. Else it is taken back, and the right
    /// one is asked: not where another session is by now, which is noted first.
    fn asked_already(&self, pr: &Pr, what: &str) -> Option<u64> {
        let (f, id) = self.unread(pr)?;
        let parked = super::fixes::parked(&self.sendq, id);
        if !parked && same_request(&f, pr, what) {
            return Some(id);
        }
        let why = if parked { "nobody types it any more".to_string() } else { format!("it asked for something else ({}, into {})", f.what, if f.base.is_empty() { "?" } else { &f.base }) };
        merges::World::another_there(self, pr, &f.to, id);
        // (It began to go in this very moment: that one is waited for.)
        if !super::fixes::Hands::withdraw(&self.hands(), id) {
            return Some(id);
        }
        eprintln!("[merges] {}: #{id} is taken back unread: {why}", pr.key());
        self.prs.swap_fix(&pr.key(), &Some(f), None);
        None
    }

    /// `ask`, by who is `live`.
    fn ask_there(&self, pr: &Pr, what: &str, text: &str, live: &dyn Fn(&str) -> bool) -> Result<Option<u64>> {
        // (First: what waits there says whether another session is at its address.)
        let asked = self.asked_already(pr, what);
        if !self.its_own_there(pr, live) {
            bail!("its session isn't running");
        }
        if asked.is_some() {
            return Ok(asked);
        }
        let (added, ..) = self.sendq.add(&pr.session, text, &[])?;
        eprintln!("[merges] {}: its session ({}) is asked to fix it", pr.key(), pr.session);
        Ok(super::fixes::waiting(added))
    }

    /// The queue and the cards, as `daemon::fixes` asks them.
    fn hands(&self) -> super::fixes::Real {
        super::fixes::Real { sendq: self.sendq.clone(), gh: self.prs.gh().to_path_buf(), decisions: self.decisions.clone() }
    }

    /// What `link` changed as the card showed it: from the PR it is stacked on
    /// there, else from its own base (`base`: the commit that is now, when known).
    fn showed(&self, chain: &Chain, link: &merges::Link, repo: &str, base: Option<&str>) -> Result<Vec<FileDiff>> {
        let from = merges::below(chain, &link.base).map(|l| l.seen.as_str()).filter(|s| !s.is_empty()).or(base).unwrap_or(&link.base);
        crate::prs::fetch_changes(self.prs.gh(), repo, from, link.known())
    }
}

impl merges::World for Real {
    fn look(&self, key: &str) -> Result<Pr> {
        let mut pr = self.prs.get(key).with_context(|| format!("{key} is no longer known"))?;
        let v = crate::prs::fetch(self.prs.gh(), &pr.repo, pr.number)?;
        crate::prs::apply_gh(&mut pr, &v);
        Ok(pr)
    }

    fn brings(&self, chain: &Chain, link: &merges::Link, pr: &Pr) -> Result<Brings> {
        let now = crate::prs::fetch_merging(self.prs.gh(), &pr.repo, pr.number)?;
        if now.head != pr.head_sha {
            bail!("a new commit ({}) came meanwhile", now.head);
        }
        let seen = self.showed(chain, link, &pr.repo, Some(&now.base))?;
        // (Tests never search the user's checkouts.)
        let roots = if cfg!(test) { vec![] } else { impact::roots() };
        let of = |seen, others| brings(pr, link.fix.is_some(), seen, others, &now, &roots);
        let rest: Vec<&merges::Link> = merges::stack(chain, link).into_iter().filter(|l| !l.seen.is_empty()).collect();
        // (What the others showed is asked for only when it could matter.)
        match of(seen.clone(), vec![]) {
            Brings::Same => Ok(Brings::Same),
            Brings::Changed if pr.review.as_ref().is_none_or(|r| r.agreed_at(&pr.head_sha)) => Ok(Brings::Changed),
            alone if rest.is_empty() => Ok(alone),
            _ => {
                let mut others = vec![];
                for l in rest {
                    others.extend(self.showed(chain, l, &pr.repo, None)?);
                }
                Ok(of(seen, others))
            }
        }
    }

    fn parent(&self, pr: &Pr, sha: &str) -> Result<String> {
        crate::prs::parent(self.prs.gh(), &pr.repo, sha)
    }

    fn landed_in(&self, pr: &Pr, under: &merges::Link) -> Result<Option<String>> {
        crate::prs::landed(self.prs.gh(), &pr.repo, &pr.base, under.number, pr.merged_ms)
    }

    fn stopped(&self, chain: &Chain) -> bool {
        lock(&self.chains).iter().any(|c| c.id == chain.id && c.stopped)
    }

    fn merge(&self, pr: &Pr, sha: &str) -> Result<Pr, Refusal> {
        eprintln!("[merges] merging {} at {sha}", pr.key());
        // (Its chain's own stop too: the user may have pressed again since, and then it is the new chain's.)
        let last = || {
            let over = lock(&self.chains).iter().any(|c| c.id == self.chain && c.stopped);
            match over {
                true => Err("you stopped the merging".into()),
                false if self.decisions.holds_merge(pr) => Err("you put its merge on hold".into()),
                false => self.prs.sets_out(&pr.key()).map(|o| drop(lock(&self.out).replace(o))),
            }
        };
        let made = crate::prs::merge_unless_stopped(self.prs.gh(), &pr.repo, pr.number, sha, &pr.base, &last);
        // (Merged, it is out until its PR says so: `landed`.)
        if made.is_err() {
            lock(&self.out).take();
        }
        made
    }

    fn update_branch(&self, pr: &Pr) -> Result<()> {
        eprintln!("[merges] {}: bringing its branch up to date on GitHub", pr.key());
        crate::prs::update_branch(self.prs.gh(), &pr.repo, pr.number)
    }

    fn left_over(&self, id: u64) -> bool {
        super::fixes::left_over(&self.sendq, id)
    }

    fn another_there(&self, pr: &Pr, address: &str, id: u64) {
        if super::fixes::another_there(&self.sendq, id) {
            super::fixes::asked_there(&self.prs, &pr.key(), address);
        }
    }

    fn waits(&self, id: u64) -> bool {
        self.hands().waits(id)
    }

    fn going_in(&self, id: u64) -> bool {
        self.hands().going_in(id)
    }

    fn hand_over(&self, link: &merges::Link, pr: &Pr, now: u64) {
        let f = Fix {
            what: link.fix.clone().unwrap_or_default(),
            to: link.to.clone(),
            to_name: pr.name.clone(),
            head_asked: link.head_asked.clone(),
            base: pr.base.clone(),
            asked_ms: link.since_ms,
            tries: 1,
            queued: link.queued,
            ..Default::default()
        };
        super::fixes::hand_over(&self.prs, &self.hands(), &link.key, f, now);
    }

    fn withdraw(&self, id: u64) {
        // (One that was asked before the user pressed: nobody has that fix any more.)
        for p in self.prs.list().iter().filter(|p| p.fix.as_ref().is_some_and(|f| f.queued == Some(id))) {
            self.prs.swap_fix(&p.key(), &p.fix, None);
        }
        if self.sendq.cancel(id).is_ok() {
            eprintln!("[merges] #{id} is taken back: nobody had read it");
        }
    }

    fn ended(&self, pr: &Pr) -> bool {
        super::fixes::ended(&pr.session)
    }

    fn ask(&self, pr: &Pr, what: &str, text: &str) -> Result<Option<u64>> {
        self.ask_there(pr, what, text, &crate::hc::is_live)
    }

    fn asked_otherwise_now(&self, pr: &Pr, what: &str) -> bool {
        self.unread(pr).is_some_and(|(f, id)| !same_request(&f, pr, what) && merges::World::going_in(self, id))
    }

    fn landed(&self, pr: &Pr, by: &str) {
        eprintln!("[merges] {} landed", pr.key());
        if self.prs.report_merged(&pr.key(), by).is_none() {
            eprintln!("[merges] {}: GitHub doesn't say it's merged yet: the chip follows with the next look", pr.key());
        }
        lock(&self.out).take();
    }

    fn back(&self, chain: &Chain, pr: &Pr, why: &str) {
        let merged: Vec<String> = chain.links.iter().filter(|l| l.step == merges::Step::Merged).map(|l| format!("#{}", l.number)).collect();
        // (One somebody merged is no longer on it.)
        let left: Vec<String> = chain.links.iter().filter(|l| !l.step.done() && !(l.number == pr.number && pr.state == "merged")).map(|l| format!("#{}", l.number)).collect();
        let text = format!(
            "Merging in order stopped at #{}: {why}.{}{}",
            pr.number,
            if merged.is_empty() { String::new() } else { format!(" Merged before it: {}.", merged.join(", ")) },
            if left.is_empty() { String::new() } else { format!(" Left on the card for you: {}.", left.join(", ")) }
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

    fn shared() -> Shared {
        Shared::new(super::super::state::State::new("ptt", "test", "test"))
    }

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
# `hold`: "<the call's first words>|<which one of them>" waits (`asked` says it does) until that file is gone.
hold = os.path.join(d, "hold")
try: what, nth = open(hold).read().split("|")
except FileNotFoundError: what = None  # (Also when it goes as this looks: nothing waits any more.)
if what is not None:
    if " ".join(a).startswith(what) and sum(l.startswith(what) for l in open(os.path.join(d, "calls.log"))) == int(nth):
        open(os.path.join(d, "asked"), "w").close()
        while os.path.exists(hold): time.sleep(0.01)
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
if a[0] == "api":
    # What a head commit changes, by its name; the test merge is never there, so heads are compared with their base.
    branch = [x[7:] for x in a if x.startswith("branch=")]
    if branch:
        r = {"defaultBranchRef": {"name": "dev"}, "from": {"nodes": []}, "into": {"totalCount": 0}}
        r.update(sc.get("branches", {}).get(branch[0], {}))
        print(json.dumps({"data": {"repository": r}})); sys.exit(0)
    if "/commits/" in a[1] and a[1].split("/")[-1] in sc.get("parents", {}):
        print(sc["parents"][a[1].split("/")[-1]]); sys.exit(0)
    u = a[1].split("?")[0]
    def say(diff):
        # (Without a word on how, GitHub gives the names.)
        print(diff if any("vnd.github.diff" in x for x in a) else json.dumps({"files": [{"filename": l.split(" b/")[-1], "status": "modified"} for l in diff.splitlines() if l.startswith("diff --git ")]}))
        sys.exit(0)
    if u.split("/")[-1] in sc.get("changes", {}):
        say(sc["changes"][u.split("/")[-1]])
    if a[1] == "graphql":
        n = [x for x in a if x.startswith("number=")][0][7:]
        looks = sc[n]["looks"]; v = looks[min(max(st.get("seen-" + n, 1) - 1, 0), len(looks) - 1)]
        print(json.dumps({"data": {"repository": {"pullRequest": {"state": "OPEN", "mergeable": "MERGEABLE", "headRefOid": v["headRefOid"], "baseRef": {"target": {"oid": "tip"}}}}}})); sys.exit(0)
    head = u.split("...")[-1]
    if "/compare/tip..." in u and head in sc["changes"]:
        say(sc["changes"][head])
    print("fake gh: HTTP 404", file=sys.stderr); sys.exit(1)
n = a[2]
p = sc[n]
if a[:2] == ["pr", "view"]:
    if st.get("merged-" + n):
        v = dict(p["looks"][-1]); v["state"] = "MERGED"; v["mergeCommit"] = {"oid": "m" + n}; print(json.dumps(v)); sys.exit(0)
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
        let world = Real { prs: prs.clone(), sendq: SendQueue::at(dir.join("queue.json")), chains: Arc::default(), decisions: Decisions::new(shared()), chain: String::new(), out: Mutex::default() };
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
        let m = Merges::new(shared(), prs.clone(), SendQueue::at(dir.join("queue2.json")), Decisions::new(shared()));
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
        let mut known: Vec<Pr> = (1..=3)
            .map(|n| Pr { repo: "acme/api".into(), number: n, base: "dev".into(), head_sha: format!("seen{n}"), state: "open".into(), mergeable: "mergeable".into(), waiting: true, ..Default::default() })
            .collect();
        // (Only the last has a review, agreed at the commit the card shows.)
        known[2].review = Some(crate::reviews::Brief { status: "agreed".into(), sha: "seen3".into(), ..Default::default() });
        std::fs::write(dir.join("prs.json"), json!({ "prs": known }).to_string()).unwrap();
        let shown = known.iter().map(|p| (p.key(), merges::As { head: p.head_sha.clone(), base: p.base.clone() })).collect();
        let m = Merges::new(shared(), Prs::at(dir.join("prs.json"), gh), SendQueue::at(dir.join("queue.json")), Decisions::new(shared()));
        (dir, m, known.iter().map(Pr::key).collect(), shown)
    }

    /// What a chain takes back may have been asked before the user pressed: nobody has that fix any more.
    #[test]
    fn a_request_taken_back_is_nobodys_fix() {
        let (_, m, keys, _) = card_of_three("taken-back", [("a1", "CLEAN"), ("b1", "CLEAN"), ("c1", "CLEAN")]);
        let of = |id: u64| Some(Fix { what: "conflicts".into(), to: "t5".into(), queued: Some(id), ..Default::default() });
        assert!(m.prs.swap_fix(&keys[0], &None, of(7)) && m.prs.swap_fix(&keys[1], &None, of(8)));
        m.world().withdraw(7);
        assert_eq!([0, 1].map(|n| m.prs.get(&keys[n]).unwrap().fix), [None, of(8)]);
    }

    /// Asked before the press and not read yet: that stands when it asks for just this. Is it another repair,
    /// or does the PR go into another branch by now, it is taken back first: nobody has two that differ.
    #[test]
    fn an_unread_request_stands_only_for_the_same_repair_into_the_same_branch() {
        for (what, base, stands) in [("conflicts", "dev", true), ("checks", "dev", false), ("conflicts", "main", false), ("conflicts", "", false)] {
            let (dir, m, keys, _) = card_of_three(&format!("stands-{what}-{base}"), [("a1", "CLEAN"), ("b1", "CLEAN"), ("c1", "CLEAN")]);
            std::fs::write(dir.join("queue.json"), json!({ "next_id": 9, "items": [{ "id": 7, "session": "t5", "name": "shop", "text": "fix it", "at_ms": 1 }] }).to_string()).unwrap();
            let m = Merges { sendq: SendQueue::at(dir.join("queue.json")), ..m };
            let fix = Some(Fix { what: what.into(), base: base.into(), to: "t5".into(), queued: Some(7), ..Default::default() });
            assert!(m.prs.swap_fix(&keys[0], &None, fix.clone()));
            let pr = Pr { session: "t5".into(), base: "dev".into(), ..m.prs.get(&keys[0]).unwrap() };
            assert_eq!(m.world().asked_already(&pr, "conflicts"), stands.then_some(7), "{what} {base}");
            let left = (m.world().waits(7), m.prs.get(&keys[0]).unwrap().fix);
            assert_eq!(left, if stands { (true, fix) } else { (false, None) }, "{what} {base}");
            // Another session's isn't looked at.
            assert_eq!(m.world().asked_already(&Pr { session: "t6".into(), ..pr.clone() }, "conflicts"), None);
            // One that a chain asked and left with its session stands as well.
            let mut link = Chain::new("m1", "d1", None, "mac", std::slice::from_ref(&pr), 0).links.remove(0);
            (link.fix, link.to, link.queued) = (Some("conflicts".into()), "t5".into(), Some(7));
            m.world().hand_over(&link, &pr, 0);
            assert_eq!(m.world().asked_already(&pr, "conflicts"), stands.then_some(7), "{what} {base}: handed over");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// One that is parked goes in no more, so it doesn't stand, also when it asks for just this. Is another
    /// session at that address, that one isn't asked in its place.
    #[test]
    fn a_parked_request_never_stands_and_no_stranger_gets_the_next() {
        for (parked, what, strange) in [("replaced", "conflicts", true), ("replaced", "checks", true), ("not-taken", "conflicts", false), ("not-taken", "checks", false)] {
            let (dir, m, keys, _) = card_of_three(&format!("parked-{parked}-{what}"), [("a1", "CLEAN"), ("b1", "CLEAN"), ("c1", "CLEAN")]);
            let item = json!({ "id": 7, "session": "t5", "name": "shop", "text": "fix it", "at_ms": 1, "parked": parked, "parked_ms": 5 });
            std::fs::write(dir.join("queue.json"), json!({ "next_id": 9, "items": [item] }).to_string()).unwrap();
            let m = Merges { sendq: SendQueue::at(dir.join("queue.json")), ..m };
            let pr = Pr { session: "t5".into(), base: "dev".into(), ..m.prs.get(&keys[0]).unwrap() };
            assert!(m.prs.swap_fix(&keys[0], &None, Some(Fix { what: what.into(), base: "dev".into(), to: "t5".into(), queued: Some(7), ..Default::default() })));
            let w = m.world();
            let live = std::cell::Cell::new(false);
            let r = w.ask_there(&pr, "conflicts", "resolve it", &|_| {
                live.set(true);
                false
            });
            assert_eq!(r.unwrap_err().to_string(), "its session isn't running", "{parked} {what}");
            assert_eq!(live.get(), !strange, "{parked} {what}: only its own session is looked for there");
            let p = m.prs.get(&keys[0]).unwrap();
            assert_eq!((w.waits(7), p.fix, p.strangers.len()), (false, None, usize::from(strange)), "{parked} {what}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A request for something else that is being typed in can't be taken back: nothing is asked beside it.
    #[test]
    fn a_request_that_is_being_typed_is_waited_for() {
        for (what, typed, waits) in [("checks", true, true), ("checks", false, false), ("conflicts", true, false)] {
            let (dir, m, keys, _) = card_of_three(&format!("typed-{what}-{typed}"), [("a1", "CLEAN"), ("b1", "CLEAN"), ("c1", "CLEAN")]);
            let mut item = json!({ "id": 7, "session": "t5", "name": "shop", "text": "fix it", "at_ms": 1 });
            if typed {
                item["sending_ms"] = json!(crate::history::now_ms());
            }
            std::fs::write(dir.join("queue.json"), json!({ "next_id": 9, "items": [item] }).to_string()).unwrap();
            let m = Merges { sendq: SendQueue::at(dir.join("queue.json")), ..m };
            let pr = Pr { session: "t5".into(), base: "dev".into(), ..m.prs.get(&keys[0]).unwrap() };
            let fix = Some(Fix { what: what.into(), base: "dev".into(), to: "t5".into(), queued: Some(7), ..Default::default() });
            assert!(m.prs.swap_fix(&keys[0], &None, fix.clone()));
            let w = m.world();
            assert_eq!(w.asked_otherwise_now(&pr, "conflicts"), waits, "{what} {typed}");
            // Began just after that look: it is waited for as well, and the PR still knows it.
            if typed {
                assert_eq!((w.asked_already(&pr, "conflicts"), m.prs.get(&keys[0]).unwrap().fix), (Some(7), fix), "{what}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A chain's request is left in the queue, and another session is at its address: the PR knows it, once.
    #[test]
    fn a_chain_notes_that_another_session_is_there() {
        let (dir, m, keys, _) = card_of_three("another-there", [("a1", "CLEAN"), ("b1", "CLEAN"), ("c1", "CLEAN")]);
        let item = |id: u64, why: &str| json!({ "id": id, "session": "t5", "name": "shop", "text": "fix it", "at_ms": 1, "parked": why, "parked_ms": 5 });
        std::fs::write(dir.join("queue.json"), json!({ "next_id": 9, "items": [item(7, "replaced"), item(8, "gone")] }).to_string()).unwrap();
        let m = Merges { sendq: SendQueue::at(dir.join("queue.json")), ..m };
        let of = |n: usize| m.prs.get(&keys[n]).unwrap().strangers;
        for (n, id) in [(0, 7), (0, 7), (1, 8)] {
            m.world().another_there(&m.prs.get(&keys[n]).unwrap(), "t5", id);
        }
        assert_eq!((of(0), of(1)), (vec!["t5".to_string()], vec![]));
        // (The look the chain goes by is older than that.)
        let there = |n: usize, session: &str| m.world().its_own_there(&Pr { session: session.into(), strangers: vec![], ..m.prs.get(&keys[n]).unwrap() }, &|_| true);
        assert_eq!([there(0, "t5"), there(0, "t6"), there(1, "t5"), there(1, "")], [false, true, true, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every chain's thread has ended.
    fn ended(m: &Merges) {
        for _ in 0..1_000 {
            if Arc::strong_count(&m.chains) == 1 {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("a chain's thread goes on");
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
        let (dir, mut m, keys, shown) = card_of_three("no-answer", seen);
        let f = dir.join("scenario.json");
        let whole = std::fs::read_to_string(&f).unwrap();
        let mut v: Value = serde_json::from_str(&whole).unwrap();
        v["2"]["looks"] = json!([]);
        std::fs::write(&f, v.to_string()).unwrap();
        let start = |m: &Merges, keys: &[String]| m.request("start", "", "d1", &Press { prs: keys, shown: &shown, now: keys.to_vec() }, "mac").unwrap_err().to_string();
        assert_eq!(start(&m, &keys), "Not merged: GitHub couldn't be asked about #2 just now. Press once more in a moment.");
        // (The same three over and over: seven are more than are asked at once.)
        std::fs::write(&f, whole).unwrap();
        std::fs::write(dir.join("slow"), "").unwrap();
        let seven: Vec<String> = keys.iter().cycle().take(7).cloned().collect();
        m.answers = Duration::from_millis(300);
        let asked = || std::fs::read_to_string(dir.join("calls.log")).unwrap().lines().filter(|l| l.starts_with("pr view")).count();
        let before = asked();
        assert_eq!(start(&m, &seven), "Not merged: GitHub couldn't be asked about #1 just now. Press once more in a moment.");
        // (The seventh had its turn after that: GitHub isn't asked about it any more.)
        ended(&m);
        assert_eq!(asked() - before, 6);
        assert!(merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GitHub hangs in the middle of a look: the press has its answer in time all the same, and nothing
    /// begins once GitHub goes on. What the user had stopped before stays stopped: this press did nothing.
    #[test]
    fn a_press_github_is_slow_about_is_answered_in_time_and_begins_nothing_later() {
        let (dir, mut m, keys, shown) = card_of_three("slow-look", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let press = |m: &Merges| m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac");
        m.prs.stop_merging(&keys[1..2]);
        std::fs::write(dir.join("hold"), "pr view 2|1").unwrap();
        m.answers = Duration::from_millis(1_500);
        let from = Instant::now();
        let said = press(&m).unwrap_err().to_string();
        let took = from.elapsed();
        assert!(took >= m.answers && took < Duration::from_secs(20) && said.starts_with("Not merged: GitHub couldn't be asked about #"), "{took:?}: {said}");
        // GitHub goes on: the look comes to its end, and nobody waits for it.
        for _ in 0..1_000 {
            if dir.join("asked").exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(dir.join("asked").exists(), "this test shows nothing");
        std::fs::remove_file(dir.join("hold")).unwrap();
        ended(&m);
        assert!(merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        assert!(m.prs.stopped(&keys[1]).is_err(), "what was stopped is free");
        // GitHub answered in time, and the tower was too slow itself.
        let begun = {
            let chains = lock(&m.chains);
            let (m2, keys2, shown2) = (m.clone(), keys.clone(), shown.clone());
            let t = thread::spawn(move || m2.request("start", "", "d1", &Press { prs: &keys2, shown: &shown2, now: keys2.clone() }, "mac").is_ok());
            thread::sleep(m.answers + Duration::from_millis(200));
            drop(chains);
            t.join().unwrap()
        };
        ended(&m);
        assert!(!begun && merged(&dir, &m).is_empty() && lock(&m.chains).is_empty());
        // Pressed once more: all three.
        m.answers = PRESS;
        press(&m).unwrap();
        ended(&m);
        assert_eq!(merged(&dir, &m), ["1", "2", "3"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The window waits longer for its answer than the tower takes for it.
    #[test]
    fn a_press_is_answered_before_the_window_gives_up() {
        let press = crate::protocol::Request::MergeChain { action: "start".into(), id: String::new(), card: String::new(), prs: vec![], shown: Default::default(), by: String::new() };
        assert!(PRESS + Duration::from_secs(10) <= crate::protocol::wait_for(&press));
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

    /// A diff that adds one line to each of these files.
    fn adds(files: &[(&str, &str)]) -> String {
        files.iter().map(|(f, line)| format!("diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -1 +1,2 @@\n one\n+{line}\n")).collect()
    }

    /// #2 gets another commit while #1 is merged. What that changes is compared with what the commit on
    /// the card did: the same, or only more code, goes along; a migration, or one GitHub can't compare yet, doesn't.
    #[test]
    fn what_a_later_commit_changes_is_compared_with_what_the_card_showed() {
        const CART: (&str, &str) = ("src/cart.ts", "a");
        for (how, later, back) in [
            ("same", vec![CART], None),
            ("more code", vec![CART, ("src/total.ts", "b")], None),
            ("migration", vec![CART, ("db/migrations/0042_orders.sql", "drop table orders;")], Some("a commit pushed since the merge was confirmed brings something its card didn't show: a database migration (db/migrations/0042_orders.sql)")),
        ] {
            let (dir, m, keys, shown) = card_of_three(&format!("later-{}", how.replace(' ', "-")), [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
            let f = dir.join("scenario.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["2"]["looks"].as_array_mut().unwrap().push(look(2, "MERGEABLE", "CLEAN", "later"));
            v["changes"] = json!({ "seen2": adds(&[CART]), "later": adds(&later), "seen1": adds(&[("src/one.ts", "a")]), "seen3": adds(&[("src/three.ts", "a")]) });
            std::fs::write(&f, v.to_string()).unwrap();
            m.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
            let done = merged(&dir, &m);
            let links = lock(&m.chains)[0].links.clone();
            assert_eq!(links.iter().map(|l| (l.seen.as_str(), l.agreed)).collect::<Vec<_>>(), [("seen1", false), ("seen2", false), ("seen3", true)]);
            // A commit that came between the two questions: asked again, not weighed as the other.
            let e = m.world().brings(&Chain::default(), &links[1], &Pr { repo: "acme/api".into(), number: 2, head_sha: "earlier".into(), ..Default::default() }).unwrap_err();
            assert_eq!(e.to_string(), "a new commit (later) came meanwhile");
            let step = links[1].step.clone();
            match back {
                None => assert_eq!((done, step), (vec!["1".to_string(), "2".into(), "3".into()], Step::Merged), "{how}"),
                Some(why) => assert_eq!((done, step), (vec!["1".to_string()], Step::Back(why.into())), "{how}"),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_later_commit_brings_only_what_the_card_didnt_show() {
        const AUTH: &str = "src/auth/session.ts";
        let pr = Pr { repo: "acme/api".into(), number: 1, ..Default::default() };
        let of = |files: &[(&str, &str)]| impact::parse_diff(&adds(files));
        let now = |files: &[(&str, &str)]| Merging { files: of(files), head: "a2".into(), ..Default::default() };
        let seen = [("src/cart.ts", "a"), (AUTH, "a")];
        // (what it changes now, for a commit nobody asked for, for the chain's own fix)
        let new = |s: &str| Brings::New(s.into());
        for (files, unasked, fix) in [
            (seen.to_vec(), Brings::Same, Brings::Same),
            (vec![("src/cart.ts", "b"), (AUTH, "a")], Brings::Changed, Brings::Changed),
            (vec![("src/cart.ts", "a")], Brings::Changed, Brings::Changed),
            // The guarded file the card showed, changed again.
            (vec![("src/cart.ts", "a"), (AUTH, "b")], new("auth (src/auth/session.ts)"), Brings::Changed),
            (vec![("src/cart.ts", "a"), (AUTH, "a"), ("src/auth/clock.ts", "a")], new("auth (src/auth/clock.ts)"), new("auth (src/auth/clock.ts)")),
        ] {
            for (asked, want) in [(false, &unasked), (true, &fix)] {
                assert_eq!(&brings(&pr, asked, of(&seen), vec![], &now(&files), &[]), want, "{files:?}, asked: {asked}");
            }
        }
    }

    /// What another PR on the card showed counts as shown, just as that one showed it. The one it is stacked on
    /// went in squashed (real git), so against dev its migration would look like this one's own.
    #[test]
    fn what_another_pr_on_the_card_showed_counts_just_so() {
        let d = std::env::temp_dir().join(format!("tower-merges-stack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("db/migrations")).unwrap();
        let git = |a: &[&str]| {
            let o = std::process::Command::new("git").current_dir(&d).args(["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false"]).args(a).output().unwrap();
            assert!(o.status.success(), "{a:?} {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).to_string()
        };
        let commit = |files: &[(&str, &str)]| {
            files.iter().for_each(|(f, text)| std::fs::write(d.join(f), text).unwrap());
            git(&["add", "."]);
            git(&["commit", "-qm", "x"]);
        };
        let cart = |top: &str, end: &str| format!("{top}\n{}{end}", (0..20).map(|n| format!("line {n}\n")).collect::<String>());
        git(&["init", "-q", "-b", "dev"]);
        commit(&[("cart.ts", &cart("top", ""))]);
        git(&["checkout", "-qb", "part-1"]);
        commit(&[("db/migrations/0042.sql", "alter table orders add day date;\n")]);
        git(&["checkout", "-qb", "part-2"]);
        commit(&[("cart.ts", &cart("top", "two\n"))]);
        let of = |range: &str| impact::parse_diff(&git(&["diff", range]));
        let (one, two) = (of("dev...part-1"), of("part-1...part-2"));
        git(&["checkout", "-q", "dev"]);
        git(&["merge", "-q", "--squash", "part-1"]);
        commit(&[("cart.ts", &cart("another top", ""))]);
        git(&["checkout", "-q", "part-2"]);
        git(&["merge", "-q", "--no-edit", "dev"]);
        let pr = Pr { repo: "acme/api".into(), number: 2, ..Default::default() };
        let now = |range: &str| Merging { files: of(range), head: "b2".into(), ..Default::default() };
        let all = |others: &[FileDiff], n: &Merging| [false, true].map(|asked| brings(&pr, asked, two.clone(), others.to_vec(), n, &[]));
        // Dev merged in, though it changed the same file: just what #2 did.
        assert_eq!(all(&one, &now("dev..part-2")), [Brings::Same, Brings::Same]);
        // With #1's migration in it, as #1 showed it (dev from before #1): shown, if #1 was on the card.
        let new = || Brings::New("a database migration (db/migrations/0042.sql)".into());
        let first = git(&["rev-list", "--max-parents=0", "HEAD"]).trim().to_string();
        let as_shown = Merging { files: of(&format!("{first}...part-2")).into_iter().filter(|f| f.path != "cart.ts").chain(two.clone()).collect(), head: "b2".into(), ..Default::default() };
        assert_eq!((all(&one, &as_shown), all(&[], &as_shown)), ([Brings::Same, Brings::Same], [new(), new()]));
        // Changed by #2's fix: new, though #1 showed that file, and whoever asked for the fix.
        commit(&[("db/migrations/0042.sql", "drop table orders;\n")]);
        assert_eq!(all(&one, &now("dev..part-2")), [new(), new()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// #1 goes into main, #2 into #1's branch: #2 goes first and gives #1 a commit, the chain's own. Both edit the same file.
    #[test]
    fn a_stack_into_main_lands_whole_against_a_fake_github() {
        for (how, before, done) in [("its own", "seen1", vec!["2", "1"]), ("somebody else's below it", "other", vec!["2"])] {
            let (dir, m, keys, mut shown) = card_of_three(&format!("stack-{before}"), [("seen1", "main"), ("seen2", "b1"), ("seen3", "dev")]);
            for (k, base) in keys.iter().zip(["main", "b1", "dev"]) {
                shown.get_mut(k).unwrap().base = base.into();
            }
            let f = dir.join("scenario.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            let mut after = v["1"]["looks"][0].clone();
            after["headRefOid"] = "m2".into();
            v["1"]["looks"].as_array_mut().unwrap().push(after);
            v["parents"] = json!({ "m2": before });
            let sql = ("db/migrations/0042_orders.sql", "alter table orders add day date;");
            // Compared, it would look like something else: the same file, and #2's migration.
            v["changes"] = json!({ "seen1": adds(&[("src/cart.ts", "a")]), "seen1...seen2": adds(&[("src/cart.ts", "b"), sql]), "m2": adds(&[("src/cart.ts", "a\n+b"), sql, ("db/migrations/0043_other.sql", "drop table orders;")]) });
            std::fs::write(&f, v.to_string()).unwrap();
            let press = [keys[1].clone(), keys[0].clone()];
            m.request("start", "", "d1", &Press { prs: &press, shown: &shown, now: press.to_vec() }, "mac").unwrap();
            assert_eq!(merged(&dir, &m), done, "{how}");
            let link = lock(&m.chains)[0].links[1].clone();
            match how {
                "its own" => assert_eq!((link.known(), &link.step), ("m2", &Step::Merged)),
                // (What #2 showed isn't said to be new.)
                _ => assert_eq!(link.step, Step::Back("a commit pushed since the merge was confirmed brings something its card didn't show: a database migration (db/migrations/0043_other.sql)".into())),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// What the user confirmed into dev isn't confirmed into main: #2 goes there, and gets #1's migration after the
    /// press, just as #1 showed it. Stacked on each other the two go the same way, and it was shown.
    #[test]
    fn what_goes_into_dev_was_not_shown_for_main() {
        let (cart, sql) = (("src/cart.ts", "a"), ("db/migrations/0042_orders.sql", "alter table orders add day date;"));
        let new = || Step::Back("a commit pushed since the merge was confirmed brings something its card didn't show: a database migration (db/migrations/0042_orders.sql)".into());
        for (how, bases, order, step) in [("side by side", ["dev", "main"], [0, 1], new()), ("a stack", ["main", "b1"], [1, 0], Step::Merged)] {
            let (dir, m, keys, mut shown) = card_of_three(&format!("where-{}", bases[0]), [("seen1", bases[0]), ("seen2", bases[1]), ("seen3", "dev")]);
            for (k, base) in keys.iter().zip(bases) {
                shown.get_mut(k).unwrap().base = base.into();
            }
            let f = dir.join("scenario.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            let mut later = v["2"]["looks"][0].clone();
            later["headRefOid"] = "later".into();
            v["2"]["looks"].as_array_mut().unwrap().push(later);
            // (Against another base than its own, #1 would show what that one has besides.)
            let one = if how == "a stack" { "main...seen1" } else { "seen1" };
            v["changes"] = json!({ one: adds(&[sql]), "seen2": adds(&[cart]), "seen1...seen2": adds(&[cart]), "later": adds(&[cart, sql]) });
            std::fs::write(&f, v.to_string()).unwrap();
            let press: Vec<String> = order.iter().map(|i| keys[*i].clone()).collect();
            m.request("start", "", "d1", &Press { prs: &press, shown: &shown, now: press.clone() }, "mac").unwrap();
            merged(&dir, &m);
            assert_eq!(lock(&m.chains)[0].links.iter().find(|l| l.number == 2).unwrap().step, step, "{how}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// #2's merge rewrote its commits, so #3's new head can't be followed back: what it changes is just what the
    /// two showed, and #3's reviewer, who agreed to its part, isn't waited for.
    #[test]
    fn a_stack_whose_commits_were_rewritten_is_compared() {
        let (dir, m, keys, mut shown) = card_of_three("rewritten", [("seen1", "dev"), ("seen2", "b3"), ("seen3", "main")]);
        for (k, base) in keys.iter().zip(["dev", "b3", "main"]) {
            shown.get_mut(k).unwrap().base = base.into();
        }
        let f = dir.join("scenario.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let mut after = v["3"]["looks"][0].clone();
        after["headRefOid"] = "m2".into();
        v["3"]["looks"].as_array_mut().unwrap().push(after);
        v["parents"] = json!({ "m2": "rewritten" });
        let (cart, total) = (("src/cart.ts", "a"), ("src/total.ts", "b"));
        v["changes"] = json!({ "seen3": adds(&[cart]), "seen3...seen2": adds(&[total]), "m2": adds(&[cart, total]) });
        std::fs::write(&f, v.to_string()).unwrap();
        let press = [keys[1].clone(), keys[2].clone()];
        m.request("start", "", "d1", &Press { prs: &press, shown: &shown, now: press.to_vec() }, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["2", "3"], "{:?}", lock(&m.chains)[0].links);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1 is in, its branch stays, and GitHub never moves #2 on: the chain that merged #1 doesn't merge #2 there,
    /// also when somebody pushed to that branch since. Unless it is a branch that lives on, under a name of its own;
    /// and a press on #2 alone goes there as it says, without a question more.
    #[test]
    fn nothing_goes_into_the_branch_of_a_pr_that_is_in_against_a_fake_github() {
        for (how, tip, into) in [("as its PR left it", "seen1", 1), ("pushed to since", "pushed", 1), ("it lives on", "pushed", 10)] {
            let (dir, m, keys, shown) = card_of_three("landed", [("seen1", "dev"), ("seen2", "b1"), ("seen3", "dev")]);
            let f = dir.join("scenario.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            let one = json!({ "number": 1, "state": "MERGED", "baseRefName": "dev", "headRefOid": "seen1", "mergedAt": "2026-12-01T10:00:00Z", "isCrossRepository": false });
            v["branches"] = json!({ "b1": { "ref": { "target": { "oid": tip } }, "from": { "nodes": [one] }, "into": { "totalCount": into } } });
            std::fs::write(&f, v.to_string()).unwrap();
            let calls = || std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
            let mut two = m.prs.get(&keys[1]).unwrap();
            (two.base, two.head) = ("b1".into(), "b2".into());
            let one = Pr { head: "b1".into(), ..m.prs.get(&keys[0]).unwrap() };
            let mut chain = Chain::new("m1", "d1", None, "mac", &[one, two], 0);
            chain.links[0].step = Step::Merged;
            chain.links[1].seen = shown[&keys[1]].head.clone();
            let mut now = 0;
            while merges::tick(&mut chain, &m.world(), now) != Tick::Over {
                let step = &chain.links[1].step;
                assert!(*step == Step::Merged || *step == Step::Waiting("b1 is in: GitHub is moving it to dev".into()), "{how}: {step:?}");
                now += merges::POLL_MS;
            }
            assert!(calls().contains("branch=b1"), "{how}");
            if how == "it lives on" {
                assert!(chain.links[1].step == Step::Merged && calls().contains("pr merge 2"), "{how}: {:?}", chain.links[1].step);
            } else {
                assert_eq!(chain.links[1].step, Step::Back("b1 is in dev already, and GitHub hasn't moved it there: change its base to dev first".into()), "{how}");
                assert!(!calls().contains("pr merge"), "{how}");
                // On its own: nothing of its stack is on the card, and its branch may be one that lives on.
                std::fs::remove_file(dir.join("calls.log")).unwrap();
                assert_eq!(crate::prs::merge(m.prs.gh(), "acme/api", 2, "seen2", "b1", false).map(|p| p.state), Ok("merged".into()), "{how}");
                assert!(!calls().contains("branch=b1"), "{how}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A stop is there for the look that is under way too; and what a chain holds is what it still has to merge.
    #[test]
    fn a_chain_is_asked_for_its_stop_and_says_what_it_holds() {
        let (dir, m, keys, _) = card_of_three("stop", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let known: Vec<Pr> = keys.iter().filter_map(|k| m.prs.get(k)).collect();
        let mut chain = Chain::new("m1", "d1", None, "mac", &known, 0);
        chain.links[0].step = Step::Merged;
        lock(&m.chains).push(chain.clone());
        assert_eq!((m.holding(), m.world().stopped(&chain)), (keys[1..].to_vec(), false));
        m.request("stop", "m1", "", &Press { prs: &[], shown: &Shown::new(), now: vec![] }, "mac").unwrap();
        assert_eq!((m.holding(), m.world().stopped(&chain)), (vec![], true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stop that the PRs' file can't take (a full disk) says so: the next start wouldn't know it.
    #[test]
    fn a_stop_that_isnt_written_down_says_so() {
        for full in [false, true] {
            let (dir, m, keys, _) = card_of_three(&format!("stop-full-{full}"), [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
            let known: Vec<Pr> = keys.iter().filter_map(|k| m.prs.get(k)).collect();
            lock(&m.chains).push(Chain::new("m1", "d1", None, "mac", &known, 0));
            if full {
                std::fs::remove_file(m.prs.path()).unwrap();
                std::fs::create_dir(m.prs.path()).unwrap();
            }
            let v = m.request("stop", "m1", "", &Press { prs: &[], shown: &Shown::new(), now: vec![] }, "mac").unwrap();
            let says = format!("Stopped: the rest waits for your press. {}", super::super::decisions::NOWHERE);
            assert_eq!(v["says"].as_str(), Some(says.as_str()).filter(|_| full));
            assert!(keys.iter().all(|k| m.prs.get(k).unwrap().stopped_ms.is_some()));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A break is new when what it breaks wasn't broken by the commit the card showed; one checked clean at the new commit is none.
    /// A guarded file that moves to a plain folder is gone from where it was guarded.
    #[test]
    fn a_later_commit_that_moves_a_guarded_file_away_is_said() {
        let pr = Pr { repo: "acme/api".into(), number: 1, ..Default::default() };
        let moves = |from: &str, to: &str, lines: &str| {
            let hunk = if lines.is_empty() { String::new() } else { format!("index 1..2 100644\n--- a/{from}\n+++ b/{to}\n@@ -1,2 +1,1 @@\n{lines}") };
            impact::parse_diff(&format!("diff --git a/{from} b/{to}\nsimilarity index 90%\nrename from {from}\nrename to {to}\n{hunk}"))
        };
        let now = |files: Vec<FileDiff>| Merging { files, head: "a2".into(), ..Default::default() };
        const GUARD: (&str, &str) = ("src/auth/guard.ts", "src/lib/guard.ts");
        for lines in ["", "-  if (!user) throw denied();\n export {};\n"] {
            assert_eq!(brings(&pr, false, vec![], vec![], &now(moves(GUARD.0, GUARD.1, lines)), &[]), Brings::New("auth (src/auth/guard.ts)".into()), "{lines:?}");
            // As the card showed it, or between two plain folders: nobody is asked.
            assert_eq!(brings(&pr, false, moves(GUARD.0, GUARD.1, lines), vec![], &now(moves(GUARD.0, GUARD.1, lines)), &[]), Brings::Same, "{lines:?}");
            assert_eq!(brings(&pr, false, vec![], vec![], &now(moves("src/a/guard.ts", GUARD.1, lines)), &[]), Brings::Changed, "{lines:?}");
        }
    }

    #[test]
    fn a_later_commit_that_breaks_somebody_else_is_said() {
        let root = std::env::temp_dir().join(format!("tower-merges-breaks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        crate::impact::tests::repo(&root, "shop-web", &[("package.json", "{\"dependencies\": {\"shop-api\": \"1\"}}\n"), ("src/cart.ts", "import { total } from 'shop-api';\nshow(total(cart));\n"), ("src/item.ts", "import { price } from 'shop-api';\nshow(price(item));\n")]);
        let change = |name: &str| format!("diff --git a/src/{name}.ts b/src/{name}.ts\n--- a/src/{name}.ts\n+++ b/src/{name}.ts\n@@ -1 +1 @@\n-export function {name}(x: X) {{\n+export function {name}(x: X, day: Day) {{\n");
        let (one, both) = (change("total"), change("total") + &change("price"));
        let mut pr = Pr { repo: "acme/shop-api".into(), number: 1, ..Default::default() };
        let now = |text: &str| Merging { files: impact::parse_diff(text), head: "a2".into(), ..Default::default() };
        let roots = [root.clone()];
        let more = format!("{one}{}", adds(&[("src/banner.ts", "b")]));
        assert_eq!(brings(&pr, true, impact::parse_diff(&one), vec![], &now(&more), &roots), Brings::Changed, "it broke that before");
        let Brings::New(why) = brings(&pr, true, impact::parse_diff(&one), vec![], &now(&both), &roots) else { panic!("a new break isn't said") };
        assert!(why.starts_with("a breaking change (") && why.contains("price") && !why.contains("total"), "{why}");
        let report = |sha: &str| impact::Report { verdict: "clean".into(), sha: sha.into(), ..Default::default() };
        for (at, want) in [("a2", true), ("a1", false)] {
            pr.impact = Some(Impact { reports: vec![report(at)], ..Default::default() });
            assert_eq!(brings(&pr, true, impact::parse_diff(&one), vec![], &now(&both), &roots) == Brings::Changed, want, "checked clean at {at}");
        }
        let _ = std::fs::remove_dir_all(&root);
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

    /// "Stop merging" pressed while GitHub answers one of the calls right
    /// before the merge: that PR isn't merged, nor what comes after it, and
    /// each stays the user's in the store. The next press merges them.
    #[test]
    fn a_stop_pressed_while_github_answers_still_counts() {
        // (The press itself asks each `pr view` first. Then the chain's look does, the merge again, and that for the repo's method.)
        let moments = ["pr view 1|2", "pr view 1|3", "repo view|1"];
        for (n, (hold, at_once)) in moments.into_iter().flat_map(|m| [(m, false), (m, true)]).enumerate() {
            let (dir, m, keys, shown) = card_of_three(&format!("stop-{n}"), [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
            std::fs::write(dir.join("hold"), hold).unwrap();
            let press = Press { prs: &keys, shown: &shown, now: keys.clone() };
            m.request("start", "", "d1", &press, "mac").unwrap();
            for _ in 0..1000 {
                if dir.join("asked").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(dir.join("asked").exists(), "{hold}: never asked");
            let id = lock(&m.chains)[0].id.clone();
            m.request("stop", &id, "", &Press { prs: &[], shown: &Shown::new(), now: vec![] }, "mac").unwrap();
            if at_once {
                // Pressed again before GitHub answered: the new chain merges each, once; the stopped one none.
                m.request("start", "", "d1", &press, "mac").unwrap();
                std::fs::remove_file(dir.join("hold")).unwrap();
                ended(&m);
                assert_eq!(merged(&dir, &m), ["1", "2", "3"], "{hold}");
                let first = lock(&m.chains)[0].clone();
                assert!(first.stopped && first.links.iter().all(|l| l.step != Step::Merged), "{hold}: {:?}", first.links);
                let _ = std::fs::remove_dir_all(&dir);
                continue;
            }
            std::fs::remove_file(dir.join("hold")).unwrap();
            // (A stopped chain is over at once; what counts is what its thread did till its end.)
            ended(&m);
            assert_eq!(merged(&dir, &m), Vec::<String>::new(), "{hold}");
            let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap();
            // (The press asked for #2 once; its turn never came.)
            assert!(!calls.contains("pr merge") && calls.matches("pr view 2").count() == 1, "{hold}: {calls}");
            let c = lock(&m.chains)[0].clone();
            assert!(c.stopped && c.links.iter().all(|l| !matches!(l.step, Step::Merging | Step::Merged)), "{hold}: {:?}", c.links);
            // Theirs, over a restart too.
            let again = Prs::at(dir.join("prs.json"), m.prs.gh().to_path_buf());
            assert!(keys.iter().all(|k| again.get(k).unwrap().stopped_ms.is_some()), "{hold}");
            // A press that is refused lifts nothing; the next one merges them, and the stop is over.
            assert!(m.request("start", "", "d1", &Press { prs: &["acme/api#9".into()], shown: &shown, now: vec![] }, "mac").is_err());
            assert!(m.prs.get(&keys[0]).unwrap().stopped_ms.is_some());
            m.request("start", "", "d1", &press, "mac").unwrap();
            assert!(keys.iter().all(|k| m.prs.get(k).unwrap().stopped_ms.is_none()), "{hold}");
            assert_eq!(merged(&dir, &m), ["1", "2", "3"], "{hold}: {:?}", lock(&m.chains)[1].links);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The second of a "Merge all" comes back to the user. The order was theirs: what comes after it isn't merged
    /// past it by itself, over a restart too, and its card says why. The one that came back is as any other PR.
    /// The next press merges both.
    #[test]
    fn what_comes_after_a_pr_that_came_back_stays_the_users() {
        let (dir, m, keys, shown) = card_of_three("behind", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let f = dir.join("scenario.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let back = v["2"]["looks"][0].clone();
        let mut main = back.clone();
        main["baseRefName"] = "main".into();
        v["2"]["looks"].as_array_mut().unwrap().extend([main, back]);
        std::fs::write(&f, v.to_string()).unwrap();
        // (On the PR before the chain is over: from then on the tower's own merges look at it.)
        let (m2, at): (_, Arc<Mutex<Vec<bool>>>) = (m.clone(), Arc::default());
        let seen = at.clone();
        m.prs.on_change(Box::new(move |_, pr| {
            if pr.stopped_ms.is_some() {
                lock(&seen).push(m2.holds(&pr.key()));
            }
        }));
        let press = Press { prs: &keys, shown: &shown, now: keys.clone() };
        m.request("start", "", "d1", &press, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1"]);
        assert!(matches!(lock(&m.chains)[0].links[1].step, Step::Back(_)));
        assert_eq!(*lock(&at), [true], "once, while the chain still had it");
        let again = Prs::at(dir.join("prs.json"), m.prs.gh().to_path_buf());
        let of = |prs: &Prs, n: usize| prs.get(&keys[n]).map(|p| (p.stopped_ms.is_some(), p.stopped_behind)).unwrap();
        assert_eq!([0, 1, 2].map(|n| of(&again, n)), [(false, String::new()), (false, String::new()), (true, "#2".into())]);
        assert_eq!(crate::prscore::auto_path(&again.get(&keys[2]).unwrap(), true), crate::prscore::Path::Yours("it was to go in after #2, which came back to you".into()));
        assert_eq!(again.stopped(&keys[2]), Err("it was to go in after #2, which came back to you".into()));
        // Their own stop is the newer word, and no chain's end is newer than that.
        again.stop_merging(&keys[2..]);
        again.stop_behind(&keys[2..], "#2");
        assert_eq!(of(&again, 2), (true, String::new()));
        m.request("start", "", "d1", &Press { prs: &keys[1..], ..press }, "mac").unwrap();
        assert_eq!(of(&m.prs, 2), (false, String::new()));
        assert_eq!(merged(&dir, &m), ["1", "2", "3"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Stop merging" is on the PRs a moment before it is on their chain: that is enough.
    #[test]
    fn a_stop_on_the_pr_alone_holds_its_merge() {
        let (dir, m, keys, _) = card_of_three("stop-pr", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let known: Vec<Pr> = keys.iter().filter_map(|k| m.prs.get(k)).collect();
        lock(&m.chains).push(Chain::new("m1", "d1", None, "mac", &known, 0));
        m.prs.stop_merging(&keys[..1]);
        let world = Real { chain: "m1".into(), ..m.world() };
        assert_eq!(world.merge(&known[0], "seen1"), Err(crate::prs::Refusal::Changed("you stopped the merging".into())));
        assert!(!std::fs::read_to_string(dir.join("calls.log")).unwrap().contains("pr merge"));
        assert_eq!(world.merge(&known[1], "seen2").map(|p| p.state), Ok("merged".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A press while the PRs can't be read says so, and starts nothing.
    #[test]
    fn a_press_while_the_prs_cant_be_read_says_so() {
        let (dir, m, keys, shown) = card_of_three("blind", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        std::fs::write(dir.join("prs.json"), "{").unwrap();
        let blind = Merges::new(shared(), Prs::at(dir.join("prs.json"), m.prs.gh().to_path_buf()), SendQueue::at(dir.join("queue.json")), Decisions::new(shared()));
        let e = blind.request("start", "", "d1", &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap_err().to_string();
        assert!(e.starts_with("Not merged: ") && e.contains("file of its PRs can't be read"), "{e}");
        assert!(lock(&blind.chains).is_empty() && !dir.join("calls.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a chain has merged already isn't stopped any more; a chain nobody knows stops nothing.
    #[test]
    fn a_stop_holds_what_is_left_of_its_chain() {
        let (dir, m, keys, _) = card_of_three("stop-left", [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")]);
        let known: Vec<Pr> = keys[..2].iter().filter_map(|k| m.prs.get(k)).collect();
        let mut chain = Chain::new("m1", "d1", None, "mac", &known, 0);
        chain.links[0].step = Step::Merged;
        lock(&m.chains).push(chain);
        let stop = |id: &str, card: &str| m.request("stop", id, card, &Press { prs: &[], shown: &Shown::new(), now: vec![] }, "mac");
        assert!(stop("m9", "").is_err() && stop("", "d9").is_err());
        assert!(keys.iter().all(|k| m.prs.get(k).unwrap().stopped_ms.is_none()));
        stop("", "d1").unwrap();
        assert_eq!(keys.iter().map(|k| m.prs.get(k).unwrap().stopped_ms.is_some()).collect::<Vec<_>>(), [false, true, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const ON_HOLD: &str = "you put its merge on hold, so it waits for your press";
    const DISMISSED: &str = "you dismissed its merge card, so it waits for your press";

    /// Each change on a PR looks at the cards and the chains, as in the daemon.
    fn as_in_the_daemon(m: &Merges, also: impl Fn(&Pr) + Send + Sync + 'static) {
        m.follow_holds();
        let (me, all) = (m.clone(), m.prs.clone());
        m.prs.on_change(Box::new(move |_, pr| {
            also(pr);
            me.holding();
            super::super::sync_merges_as(&me.decisions, &all, true);
        }));
        super::super::sync_merges_as(&m.decisions, &m.prs, true);
    }

    fn of_three(tag: &str) -> (std::path::PathBuf, Merges, Vec<String>, Shown) {
        card_of_three(tag, [("seen1", "dev"), ("seen2", "dev"), ("seen3", "dev")])
    }

    fn lines(m: &Merges, keys: &[String]) -> Vec<String> {
        keys.iter().filter_map(|k| m.prs.get(k).unwrap().held_line()).collect()
    }

    /// "Not now" on the card while its press still asks GitHub, or while an older hold is lifted for the press: it is
    /// the newer word. Nothing is merged, and the card is on hold, until the next press. (So is a dismissal of the card.)
    #[test]
    fn a_hold_during_the_press_is_the_newer_word() {
        let asks = super::super::asks::Asks::new(shared(), Arc::new(super::super::lan::hub::Hub::default()), "normal");
        for when in ["asking", "lifting", "asking, dismissed"] {
            let wiped = when.ends_with("dismissed");
            let (dir, m, keys, shown) = of_three(&format!("press-{when}"));
            let press = Press { prs: &keys, shown: &shown, now: keys.clone() };
            let hold = {
                let (m, asks) = (m.clone(), asks.clone());
                move || match wiped {
                    true => drop(m.decisions.dismiss_with(&m.decisions.merge_card(), &asks).unwrap()),
                    false => drop(m.decisions.hold(&m.decisions.merge_card(), "after the boats are in", "mac").unwrap()),
                }
            };
            if when != "lifting" {
                as_in_the_daemon(&m, |_| ());
                std::fs::write(dir.join("hold"), "pr view 1|1").unwrap();
                let (asked, go) = (dir.join("asked"), dir.join("hold"));
                let other = thread::spawn(move || {
                    while !asked.exists() {
                        thread::sleep(Duration::from_millis(5));
                    }
                    hold();
                    std::fs::remove_file(go).unwrap();
                });
                let e = m.request("start", "", &m.decisions.merge_card(), &press, "mac").unwrap_err().to_string();
                other.join().unwrap();
                let how = if wiped { "'s card was dismissed" } else { " was put on hold" };
                assert!(e.starts_with(&format!("Not merged: #1{how} meanwhile.")) && lock(&m.chains).is_empty(), "{e}");
            } else {
                // (Once the first one's older hold is lifted, before the next one's.)
                let once = std::sync::atomic::AtomicBool::new(true);
                let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let on = armed.clone();
                let first = hold.clone();
                as_in_the_daemon(&m, move |pr| {
                    if on.load(std::sync::atomic::Ordering::SeqCst) && pr.number == 1 && pr.held_ms.is_none() && once.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        hold();
                    }
                });
                first();
                thread::sleep(Duration::from_millis(3));
                armed.store(true, std::sync::atomic::Ordering::SeqCst);
                // (GitHub is slow to say anything to the merging itself.)
                std::fs::write(dir.join("hold"), "pr view 1|2").unwrap();
                m.request("start", "", &m.decisions.merge_card(), &press, "mac").unwrap();
                assert!(lock(&m.chains)[0].stopped, "at once");
                std::fs::remove_file(dir.join("hold")).unwrap();
            }
            assert_eq!(merged(&dir, &m), Vec::<String>::new(), "{when}");
            let line = if wiped { DISMISSED } else { ON_HOLD };
            assert_eq!((lines(&m, &keys), m.decisions.held_merge_prs().len()), (vec![line.to_string(); 3], if wiped { 0 } else { 3 }), "{when}");
            thread::sleep(Duration::from_millis(3));
            m.request("start", "", "", &press, "mac").unwrap();
            assert_eq!((merged(&dir, &m), m.decisions.held_merge_prs().len()), (["1", "2", "3"].map(String::from).to_vec(), 0), "{when}: the next press");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// "Stop merging" while an older stop is lifted for the press: it is the newer word. Nothing is merged, and each PR
    /// stays the user's until the next press.
    #[test]
    fn a_stop_during_the_press_is_the_newer_word() {
        let (dir, m, keys, shown) = of_three("press-stop");
        let press = Press { prs: &keys, shown: &shown, now: keys.clone() };
        m.prs.stop_merging(&keys);
        thread::sleep(Duration::from_millis(3));
        // (Once the first one's older stop is lifted, before the next one's.)
        let (me, once) = (m.clone(), std::sync::atomic::AtomicBool::new(true));
        as_in_the_daemon(&m, move |pr| {
            if pr.number == 1 && pr.stopped_ms.is_none() && once.swap(false, std::sync::atomic::Ordering::SeqCst) {
                me.request("stop", "", &me.decisions.merge_card(), &Press { prs: &[], shown: &Shown::new(), now: vec![] }, "mac").unwrap();
            }
        });
        m.request("start", "", &m.decisions.merge_card(), &press, "mac").unwrap();
        assert_eq!(merged(&dir, &m), Vec::<String>::new());
        assert_eq!(keys.iter().map(|k| m.prs.stopped(k)).collect::<Vec<_>>(), vec![Err::<(), _>("you stopped the merging".to_string()); 3]);
        m.request("start", "", &m.decisions.merge_card(), &press, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1", "2", "3"], "the next press");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pressed for two of the three on a card on hold: those go in, the card is on hold no longer, and the third stays the user's.
    #[test]
    fn a_press_on_a_card_on_hold_ends_the_hold_for_what_it_names() {
        let (dir, m, keys, shown) = of_three("held-pressed");
        as_in_the_daemon(&m, |_| ());
        let card = m.decisions.merge_card();
        m.decisions.hold(&card, "after the boats are in", "mac").unwrap();
        assert_eq!(lines(&m, &keys).len(), 3);
        thread::sleep(Duration::from_millis(3));
        m.request("start", "", &card, &Press { prs: &keys[..2], shown: &shown, now: keys.clone() }, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1", "2"]);
        assert!(!m.decisions.get(&card).unwrap().held());
        assert_eq!(lines(&m, &keys), [ON_HOLD]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Let go, all three wait for the user, one they had stopped before as well: the next press is for all.
    #[test]
    fn letting_go_of_a_hold_leaves_all_to_the_next_press() {
        let (dir, m, keys, shown) = of_three("held-stopped");
        as_in_the_daemon(&m, |_| ());
        m.prs.stop_merging(&keys[..1]);
        let card = m.decisions.merge_card();
        for unhold in [false, true] {
            assert_eq!(m.decisions.hold_with(&card, "", unhold, "mac").unwrap()["says"], Value::Null, "nothing to say");
            assert!(keys.iter().all(|k| m.prs.stopped(k) == Err(ON_HOLD.into())), "{unhold}");
        }
        assert!(!m.decisions.get(&card).unwrap().held());
        m.request("start", "", &card, &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
        assert_eq!(merged(&dir, &m), ["1", "2", "3"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Not now" while the first of three goes in: that one can't be held back, and the answer says so. The others stay,
    /// and the card stays on hold with them: that the first went in is what they were just told.
    #[test]
    fn a_hold_while_one_goes_in_holds_the_others() {
        let (dir, m, keys, shown) = of_three("held-out");
        as_in_the_daemon(&m, |_| ());
        let card = m.decisions.merge_card();
        std::fs::write(dir.join("hold"), "pr merge 1|1").unwrap();
        m.request("start", "", &card, &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
        for _ in 0..1000 {
            if dir.join("asked").exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(keys.iter().map(|k| m.prs.is_out(k)).collect::<Vec<_>>(), [true, false, false]);
        let v = m.decisions.hold_with(&card, "after the boats are in", false, "mac").unwrap();
        assert_eq!(v["says"], "GitHub is merging PR #1 at this moment: the hold came too late for that. If it doesn't go in, it is on hold.");
        std::fs::remove_file(dir.join("hold")).unwrap();
        // (On hold, the chain is over at once: its merge is still on its way.)
        for _ in 0..1000 {
            if !m.prs.is_out(&keys[0]) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(merged(&dir, &m), ["1"]);
        let now = m.decisions.get(&card).unwrap();
        assert!(now.held() && now.prs.iter().map(|p| p.number).eq([2, 3]), "{now:?}");
        assert!(keys.iter().all(|k| !m.prs.is_out(k)));
        assert_eq!(lines(&m, &keys[1..]), [ON_HOLD; 2]);
        // Held once more, there is nothing of it to say: only what went in since the card was drawn.
        assert_eq!(m.decisions.hold_with(&card, "", false, "mac").unwrap()["says"], Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The card is dismissed (on the phone, in a shell) while the first of three goes in: that one can't be held back, and
    /// the answer says so. The others stay the user's, and there is no card of them. The next press merges them.
    #[test]
    fn a_card_dismissed_while_one_goes_in_stops_the_others() {
        let (dir, m, keys, shown) = of_three("wiped-out");
        as_in_the_daemon(&m, |_| ());
        let asks = super::super::asks::Asks::new(shared(), Arc::new(super::super::lan::hub::Hub::default()), "normal");
        let card = m.decisions.merge_card();
        std::fs::write(dir.join("hold"), "pr merge 1|1").unwrap();
        m.request("start", "", &card, &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
        for _ in 0..1000 {
            if dir.join("asked").exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let v = m.decisions.dismiss_with(&card, &asks).unwrap();
        assert_eq!(v, json!({ "id": card, "state": "dismissed", "says": "GitHub is merging #1 at this moment: that came too late for it." }));
        std::fs::remove_file(dir.join("hold")).unwrap();
        for _ in 0..1000 {
            if !m.prs.is_out(&keys[0]) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!((merged(&dir, &m), lines(&m, &keys[1..])), (vec!["1".to_string()], vec![DISMISSED.to_string(); 2]));
        assert!(m.decisions.list(None, false)["decisions"].as_array().unwrap().is_empty());
        thread::sleep(Duration::from_millis(3));
        m.request("start", "", "", &Press { prs: &keys[1..], shown: &shown, now: keys[1..].to_vec() }, "mac").unwrap();
        assert_eq!((merged(&dir, &m).len(), lines(&m, &keys[1..]).len()), (3, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Don't merge #2 yet" while #1 of three goes in: what GitHub does can't be held back, and is no part of what they
    /// said. #2 is on hold, #3 waits for them on its card. "Don't merge #1" at that moment came too late, and says so.
    #[test]
    fn one_of_a_merge_all_is_put_on_hold() {
        for n in [2usize, 1] {
            let (dir, m, keys, shown) = of_three(&format!("one-held-{n}"));
            as_in_the_daemon(&m, |_| ());
            std::fs::write(dir.join("hold"), "pr merge 1|1").unwrap();
            m.request("start", "", &m.decisions.merge_card(), &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
            for _ in 0..1000 {
                if dir.join("asked").exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let v = super::super::hold_pr(&m.decisions, &m.prs, &m.prs.get(&keys[n - 1]).unwrap(), "not yet", false, "tower", true).unwrap();
            let late = "GitHub is merging PR #1 at this moment: the hold came too late for that. If it doesn't go in, it is on hold.";
            assert_eq!(v["says"].as_str(), (n == 1).then_some(late));
            std::fs::remove_file(dir.join("hold")).unwrap();
            for _ in 0..1000 {
                if !m.prs.is_out(&keys[0]) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(merged(&dir, &m), ["1"]);
            let v = m.decisions.list(None, false);
            let on = |what: &str| v[what].as_array().unwrap().iter().flat_map(|d| d["prs"].as_array().unwrap()).map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>();
            assert_eq!((on("on_hold"), on("decisions")), if n == 2 { (vec![2], vec![3]) } else { (vec![], vec![2, 3]) }, "#{n}: {v}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The merge of a "Merge all" is out until its PR says it is merged; refused by GitHub, it is out no more.
    #[test]
    fn a_merge_of_a_chain_is_out_until_its_pr_says_so() {
        let (dir, m, keys, _) = of_three("chain-out");
        let gh = dir.join("gh");
        std::fs::write(&gh, std::fs::read_to_string(&gh).unwrap().replace("[\"pr\", \"merge\"]:\n", "[\"pr\", \"merge\"]:\n    if n == \"1\": sys.exit(\"the base wants a review\")\n")).unwrap();
        let world = m.world();
        let [one, two] = [0, 1].map(|n| m.prs.get(&keys[n]).unwrap());
        assert!(matches!(merges::World::merge(&world, &one, "seen1"), Err(Refusal::Failed(_))) && !m.prs.is_out(&keys[0]));
        assert_eq!(merges::World::merge(&world, &two, "seen2").unwrap().state, "merged");
        assert!(m.prs.is_out(&keys[1]) && m.prs.get(&keys[1]).unwrap().open());
        merges::World::landed(&world, &two, "mac");
        assert!(!m.prs.is_out(&keys[1]) && !m.prs.get(&keys[1]).unwrap().open());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The PRs can't be read: a hold on a card that went isn't promised.
    #[test]
    fn a_hold_on_a_card_that_went_isnt_promised_without_its_prs() {
        let (dir, m, keys, _) = of_three("held-unread");
        as_in_the_daemon(&m, |_| ());
        let card = m.decisions.merge_card();
        m.decisions.sync_prs(&[]);
        std::fs::write(dir.join("prs.json"), "{").unwrap();
        let (gh, d) = (dir.join("gh"), m.decisions.clone());
        let unread = Merges::new(shared(), Prs::at(dir.join("prs.json"), gh), SendQueue::at(dir.join("queue.json")), Decisions::new(shared()));
        unread.follow_holds();
        unread.decisions.sync_prs(&m.prs.list());
        let gone = unread.decisions.merge_card();
        unread.decisions.sync_prs(&[]);
        let e = unread.decisions.hold_with(&gone, "", false, "mac").unwrap_err().to_string();
        assert!(e.starts_with("Not put on hold: the tower's file of its PRs can't be read"), "{e}");
        // (With them, it is on hold.)
        assert!(!d.hold_with(&card, "", false, "mac").unwrap()["hold"].is_null() && lines(&m, &keys).len() == 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The card was on hold as an older tower ran, or a PR of it wasn't known for a while: its PRs are held all the same.
    #[test]
    fn what_a_card_on_hold_has_is_held_whenever_it_is_known() {
        let (dir, m, keys, _) = of_three("held-before");
        m.decisions.sync_prs(&m.prs.list());
        let card = m.decisions.merge_card();
        m.decisions.hold(&card, "after the boats are in", "mac").unwrap();
        assert!(lines(&m, &keys).is_empty(), "nobody hears of it yet");
        let some: Vec<Pr> = m.prs.list().into_iter().filter(|p| p.number != 2).collect();
        m.decisions.sync_prs(&some);
        assert_eq!(m.decisions.held_merge_prs().len(), 3);
        as_in_the_daemon(&m, |_| ());
        assert_eq!(lines(&m, &keys), [ON_HOLD; 3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Not now" on a card whose PRs are being merged stops that: nothing more of it goes in. So it does when the press
    /// named another card of these, or the card says it only a moment before the PRs do.
    #[test]
    fn a_hold_on_a_card_that_is_being_merged_stops_it() {
        for (n, how) in ["its card", "another card", "the card alone"].into_iter().enumerate() {
            let (dir, m, keys, shown) = of_three(&format!("held-running-{n}"));
            if how == "the card alone" {
                super::super::sync_merges_as(&m.decisions, &m.prs, true);
            } else {
                as_in_the_daemon(&m, |_| ());
            }
            let card = m.decisions.merge_card();
            // (The look right before the merge: the press asks first, then the chain does.)
            std::fs::write(dir.join("hold"), "pr view 1|3").unwrap();
            m.request("start", "", if how == "another card" { "d0" } else { &card }, &Press { prs: &keys, shown: &shown, now: keys.clone() }, "mac").unwrap();
            for _ in 0..1000 {
                if dir.join("asked").exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            m.decisions.hold(&card, "after the boats are in", "mac").unwrap();
            let stopped = lock(&m.chains)[0].stopped;
            std::fs::remove_file(dir.join("hold")).unwrap();
            if how == "the card alone" {
                thread::sleep(Duration::from_millis(300));
                lock(&m.chains).iter_mut().for_each(|c| c.stopped = true);
            } else {
                assert!(stopped, "{how}");
                assert_eq!(lines(&m, &keys), [ON_HOLD; 3], "{how}");
            }
            assert_eq!(merged(&dir, &m), Vec::<String>::new(), "{how}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The same by what a session asks, "merge #2, please", on hold while #2 is being merged with others: nothing more
    /// goes in. Said a moment before the PR knows of it, #2 stays out; and the user's next press is the newer word.
    #[test]
    fn a_hold_on_a_sessions_question_stops_the_merging_too() {
        for (n, how) in ["heard", "the question alone"].into_iter().enumerate() {
            let (dir, m, keys, shown) = of_three(&format!("held-asked-{n}"));
            if how == "heard" {
                as_in_the_daemon(&m, |_| ());
            } else {
                super::super::sync_merges_as(&m.decisions, &m.prs, true);
            }
            let who = Some(crate::decisions::Who::new("t7", "web"));
            let ask = crate::decisions::Raise { text: "Shall I merge https://github.com/acme/api/pull/2 now?".into(), why: "design".into(), who, ..Default::default() };
            let id = m.decisions.raise(ask).0.id;
            let press = Press { prs: &keys, shown: &shown, now: keys.clone() };
            std::fs::write(dir.join("hold"), "pr view 1|3").unwrap();
            m.request("start", "", &m.decisions.merge_card(), &press, "mac").unwrap();
            for _ in 0..1000 {
                if dir.join("asked").exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let held = m.decisions.hold_with(&id, "not before Jo has seen it", false, "mac").unwrap();
            let stopped = lock(&m.chains)[0].stopped;
            std::fs::remove_file(dir.join("hold")).unwrap();
            let went = merged(&dir, &m);
            if how == "heard" {
                assert!(stopped && went.is_empty(), "{went:?}");
                assert_eq!((held["hold"]["merges"].clone(), lines(&m, &keys)), (json!([keys[1]]), vec![ON_HOLD.to_string()]));
                thread::sleep(Duration::from_millis(3));
                m.request("start", "", "", &press, "mac").unwrap();
                assert_eq!(merged(&dir, &m), ["1", "2", "3"], "the next press");
                assert!(m.decisions.get(&id).unwrap().held() && m.decisions.held_merges().is_empty(), "it waits on, and holds nothing");
            } else {
                assert_eq!(went, ["1"]);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
