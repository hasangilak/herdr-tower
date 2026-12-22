//! The release tracks in the daemon (see `crate::releases`): every 90
//! seconds, for each space that has PRs the tower tracks (found in the last
//! two weeks), each repo's track is worked out from GitHub and shown in
//! `state.json` as `releases` (by space), which the windows and the phones
//! read (`GET /v1/releases`).
//!
//! What it asks GitHub (`gh`), as little as it can:
//!
//! - **one list per repo** (`gh pr list --state all --limit 100 --json …`):
//!   its release PRs (from a dev branch into a prod one), and the merge
//!   commit and time of every recent PR, so a PR the tower found before it
//!   kept them needs no call of its own (`gh pr view` only for one older
//!   than the list);
//! - whether a commit is in a release's head (`gh api
//!   repos/<repo>/compare/<commit>...<tip>`: `ahead` or `identical`), never
//!   for a release that landed before the PR merged (`crate::releases::track`);
//! - the last successful deploy of dev (`Github::deployed`), the newest of
//!   two kinds, whatever started it:
//!   - a GitHub deployment (`gh api repos/<repo>/deployments`, then its
//!     statuses): its ref the dev branch or its environment dev,
//!     development or staging; or, in any environment but production (a
//!     host's "Preview"), a deployment of a commit dev pointed at (the merge
//!     commit of a PR into dev, or dev's head);
//!   - a successful run on dev of a deploy workflow (one whose name or file
//!     says deploy and whose file deploys dev, `deploys::workflow_deploys`;
//!     the list of them kept an hour), started by a push, by hand
//!     (`workflow_dispatch`), on a schedule or by another workflow (a label's).
//!     A `pull_request` run is a PR's check, never dev's deploy; nor a run
//!     whose job that says deploy was skipped or failed (`deploy_ran`).
//!
//! For each open release PR, what goes out with it (`crate::to_prod`, on its
//! merge card): the commits between prod and its head (`gh api
//! repos/<repo>/compare/<prod>...<head>`, page by page, once per pair of
//! commits) and the PR each commit on dev's own line is the merge of (`gh
//! api repos/<repo>/commits/<sha>/pulls`, once; one that has none is asked
//! about again after ten minutes).
//!
//! What can't change (a commit in another's history, a merged PR's merge
//! commit) is kept in `releases-cache.json` in the state folder, so a
//! restart starts warm: its first refresh asks only what is new.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::state::Shared;
use crate::prs::{Pr, Prs};
use crate::releases::{self, Deployed, Git, ReleasePr};
use crate::to_prod::{self, GoesOut, Merge as MergeOf, Range};

/// How often the tracks are worked out again.
const EVERY: Duration = Duration::from_secs(90);
/// A space's PRs are followed this long after they were found.
const FOLLOW_MS: u64 = 14 * 24 * 3_600_000;
/// How many answers the cache file keeps, of each kind (the newest).
const KEEP: usize = 5_000;
/// A repo's deploy workflows are looked for again after this long.
const FLOWS_MS: u64 = 3_600_000;
/// A commit GitHub knew no merged PR for is asked about again after this long.
const NO_PR_MS: u64 = 10 * 60_000;
/// How many pages of a hundred commits a release is read for.
const PAGES: usize = 30;

/// What is kept across restarts: answers that can't change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    /// (repo, commit, tip, the tip contains the commit).
    pub contains: Vec<(String, String, String, bool)>,
    /// (repo, number, merge commit, merged at).
    pub merges: Vec<(String, u64, String, Option<u64>)>,
}

/// The facts of one PR's merge: its merge commit and when.
type Merge = (String, Option<u64>);

/// GitHub, through `gh`, with what can't change kept (in memory, and in its cache file).
pub struct Github {
    gh: PathBuf,
    /// Where the cache is kept (none: in memory only).
    file: Option<PathBuf>,
    contains: Mutex<HashMap<(String, String, String), bool>>,
    merges: Mutex<HashMap<(String, u64), Merge>>,
    /// (repo, base): the merge commits of the PRs merged into it, from the repo's list (what dev pointed at).
    tips: Mutex<HashMap<(String, String), Vec<String>>>,
    /// repo: when its deploy workflows were looked for, and them (id, name).
    flows: Mutex<HashMap<String, (u64, Vec<(u64, String)>)>>,
    /// (repo, run): its deploy ran (`deploy_ran`), once its jobs were read.
    ran: Mutex<HashMap<(String, u64), bool>>,
    /// (repo, prod's commit, a release's head): the commits between them.
    ranges: Mutex<HashMap<(String, String, String), Arc<Range>>>,
    /// (repo, commit): the PR it is the merge of, and when that was asked.
    origins: Mutex<HashMap<(String, String), (Option<MergeOf>, u64)>>,
    /// The account `gh` is signed in with.
    me: Mutex<String>,
    /// Something new to write.
    dirty: Mutex<bool>,
}

fn gh_json(bin: &Path, args: &[&str]) -> Option<Value> {
    serde_json::from_str(&gh_text(bin, args)?).ok()
}

fn gh_text(bin: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    crate::prs::answered(bin);
    String::from_utf8(out.stdout).ok()
}

/// A workflow that deploys dev: its name or file says deploy, and its file
/// (`text`, as dev has it) deploys and not only to production
/// (`deploys::workflow_deploys`). The name is asked too: a smoke or a test
/// run on dev often talks of what was deployed.
pub fn deploys_dev(name: &str, path: &str, text: &str) -> bool {
    says_deploy(name, path) && crate::deploys::workflow_deploys(text)
}

fn says_deploy(name: &str, path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    format!("{name} {file}").to_lowercase().contains("deploy")
}

/// The successful runs of a deploy workflow on `dev` that may be its
/// deploy, newest first, from `actions/workflows/<id>/runs`: whatever started
/// them, but a `pull_request` run, which checks a PR whose head is dev and
/// deploys nothing.
pub fn dev_runs<'a>(runs: &'a Value, dev: &str) -> Vec<&'a Value> {
    runs["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["head_branch"].as_str() == Some(dev) && r["status"] == "completed" && r["conclusion"] == "success" && !r["event"].as_str().unwrap_or("").starts_with("pull_request"))
        .filter(|r| r["head_sha"].as_str().is_some_and(|s| !s.is_empty()))
        .collect()
}

/// Its deploy ran, by its jobs (`actions/runs/<id>/jobs`): none that says
/// deploy was skipped or failed. A workflow that tests on every push and
/// deploys only from one branch succeeds with its deploy job skipped.
pub fn deploy_ran(jobs: &Value) -> bool {
    jobs["jobs"].as_array().is_some_and(|js| js.iter().filter(|j| j["name"].as_str().unwrap_or("").to_lowercase().contains("deploy")).all(|j| j["conclusion"] == "success"))
}

/// Dev's deploy by a run of the workflow `name`. When it finished: its last update.
fn deploy_by(r: &Value, dev: &str, name: &str) -> Option<Deployed> {
    Some(Deployed {
        sha: r["head_sha"].as_str().filter(|s| !s.is_empty())?.to_string(),
        at_ms: r["updated_at"].as_str().and_then(releases::ms_of_iso).unwrap_or(0),
        environment: dev.to_string(),
        via: format!("{name}, run {} ({})", r["id"].as_u64().unwrap_or(0), r["event"].as_str().unwrap_or("")),
    })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Github {
    /// `file`: the cache to start from and keep (none: in memory only).
    pub fn new(gh: PathBuf, file: Option<PathBuf>) -> Github {
        let cache: Cache = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Github {
            gh,
            file,
            contains: Mutex::new(cache.contains.into_iter().map(|(r, c, t, b)| ((r, c, t), b)).collect()),
            merges: Mutex::new(cache.merges.into_iter().map(|(r, n, c, at)| ((r, n), (c, at))).collect()),
            tips: Mutex::new(HashMap::new()),
            flows: Mutex::new(HashMap::new()),
            ran: Mutex::new(HashMap::new()),
            ranges: Mutex::new(HashMap::new()),
            origins: Mutex::new(HashMap::new()),
            me: Mutex::new(String::new()),
            dirty: Mutex::new(false),
        }
    }

    /// The cache file written again, when something new was learned.
    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        let mut dirty = lock(&self.dirty);
        if !*dirty {
            return;
        }
        let mut contains: Vec<(String, String, String, bool)> = lock(&self.contains).iter().map(|((r, c, t), b)| (r.clone(), c.clone(), t.clone(), *b)).collect();
        let mut merges: Vec<(String, u64, String, Option<u64>)> = lock(&self.merges).iter().map(|((r, n), (c, at))| (r.clone(), *n, c.clone(), *at)).collect();
        contains.sort();
        merges.sort_by_key(|m| std::cmp::Reverse(m.3));
        let skip = contains.len().saturating_sub(KEEP);
        contains.drain(..skip);
        merges.truncate(KEEP);
        let text = serde_json::to_vec(&Cache { contains, merges }).unwrap_or_default();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, file).is_ok() {
            *dirty = false;
        }
    }

    fn learned(&self) {
        *lock(&self.dirty) = true;
    }

    /// One list of the repo's recent PRs: its release PRs (dev into prod,
    /// the latest 30), and every merged one's merge commit and time (kept).
    pub fn repo_prs(&self, repo: &str) -> Vec<ReleasePr> {
        let v = gh_json(&self.gh, &["pr", "list", "--repo", repo, "--state", "all", "--limit", "100", "--json", "number,title,url,headRefName,baseRefName,headRefOid,state,mergedAt,mergeCommit"]);
        let list: Vec<Value> = v.as_ref().and_then(Value::as_array).cloned().unwrap_or_default();
        {
            // What each base pointed at: the merge commits of the PRs merged into it.
            let mut tips: HashMap<String, Vec<String>> = HashMap::new();
            for x in &list {
                if let (Some(base), Some(c)) = (x["baseRefName"].as_str(), x["mergeCommit"]["oid"].as_str().filter(|c| !c.is_empty())) {
                    tips.entry(base.to_string()).or_default().push(c.to_string());
                }
            }
            let mut known = lock(&self.tips);
            known.retain(|(r, _), _| r != repo);
            known.extend(tips.into_iter().map(|(base, cs)| ((repo.to_string(), base), cs)));
        }
        {
            let mut merges = lock(&self.merges);
            for x in &list {
                let (Some(n), Some(c)) = (x["number"].as_u64(), x["mergeCommit"]["oid"].as_str().filter(|c| !c.is_empty())) else { continue };
                let k = (repo.to_string(), n);
                if !merges.contains_key(&k) {
                    merges.insert(k, (c.to_string(), x["mergedAt"].as_str().and_then(releases::ms_of_iso)));
                    *lock(&self.dirty) = true;
                }
            }
        }
        let mut out: Vec<ReleasePr> = list.iter().filter_map(|x| ReleasePr::from_gh(repo, x)).collect();
        out.truncate(30);
        out
    }

    /// The last successful deploy of `dev`: the newest of its GitHub
    /// deployments (`deployment`) and its deploy workflows' runs (`deploy_run`).
    /// `repo_prs` first: the commits dev pointed at come from its list.
    pub fn deployed(&self, repo: &str, dev: &str) -> Option<Deployed> {
        [self.deployment(repo, dev), self.deploy_run(repo, dev)].into_iter().flatten().max_by_key(|d| d.at_ms)
    }

    /// The last successful GitHub deployment of `dev`: its branch, or an
    /// environment called dev, development or staging; or a deployment in
    /// any environment but production of a commit dev pointed at (a host
    /// deploying dev as a "Preview": the merge commit of a PR into dev, or
    /// dev's head). A preview of a PR's branch is none of those: it would
    /// count what that branch holds as deployed.
    fn deployment(&self, repo: &str, dev: &str) -> Option<Deployed> {
        let list = gh_json(&self.gh, &["api", &format!("repos/{repo}/deployments?per_page=50")])?;
        let tips: Vec<String> = lock(&self.tips).get(&(repo.to_string(), dev.to_string())).cloned().unwrap_or_default();
        // Dev's head, asked once and only when needed.
        let mut head: Option<Option<String>> = None;
        let mut of_dev = |d: &Value| {
            let env = d["environment"].as_str().unwrap_or("").to_lowercase();
            let prod = env.contains("prod") || d["production_environment"] == true;
            let named = d["ref"].as_str() == Some(dev) || (!prod && ["dev", "development", "develop", "staging"].iter().any(|e| env == *e || env.starts_with(&format!("{e}-")) || env.ends_with(&format!("-{e}"))));
            let sha = d["sha"].as_str().unwrap_or("");
            named || (!prod && !sha.is_empty() && (tips.iter().any(|t| t == sha) || head.get_or_insert_with(|| self.head_of(repo, dev)).as_deref() == Some(sha)))
        };
        for d in list.as_array().into_iter().flatten().filter(|d| of_dev(d)).take(3) {
            let id = d["id"].as_u64()?;
            let st = gh_json(&self.gh, &["api", &format!("repos/{repo}/deployments/{id}/statuses?per_page=1")]);
            let first = st.as_ref().and_then(|s| s.as_array()).and_then(|a| a.first().cloned());
            if let Some(s) = first.filter(|s| s["state"] == "success") {
                let env = d["environment"].as_str().unwrap_or("").to_string();
                return Some(Deployed {
                    sha: d["sha"].as_str().unwrap_or("").to_string(),
                    at_ms: s["created_at"].as_str().and_then(releases::ms_of_iso).unwrap_or(0),
                    via: format!("{env} deployment"),
                    environment: env,
                });
            }
        }
        None
    }

    /// Dev's head now (`branches/<dev>`).
    fn head_of(&self, repo: &str, dev: &str) -> Option<String> {
        let v = gh_json(&self.gh, &["api", &format!("repos/{repo}/branches/{dev}")])?;
        v["commit"]["sha"].as_str().filter(|s| !s.is_empty()).map(String::from)
    }

    /// The newest successful run on `dev` of the repo's deploy workflows
    /// (`dev_runs`) whose deploy ran (`ran`).
    fn deploy_run(&self, repo: &str, dev: &str) -> Option<Deployed> {
        self.deploy_flows(repo, dev)
            .iter()
            .filter_map(|(id, name)| {
                let runs = gh_json(&self.gh, &["api", &format!("repos/{repo}/actions/workflows/{id}/runs?branch={dev}&status=success&per_page=10&exclude_pull_requests=true")])?;
                dev_runs(&runs, dev).into_iter().take(3).find(|r| r["id"].as_u64().is_some_and(|run| self.ran(repo, run))).and_then(|r| deploy_by(r, dev, name))
            })
            .max_by_key(|d| d.at_ms)
    }

    /// A run's deploy ran (`deploy_ran`), its jobs read once. Not when they
    /// can't be read: asked again at the next refresh.
    fn ran(&self, repo: &str, run: u64) -> bool {
        let k = (repo.to_string(), run);
        if let Some(b) = lock(&self.ran).get(&k) {
            return *b;
        }
        let Some(jobs) = gh_json(&self.gh, &["api", &format!("repos/{repo}/actions/runs/{run}/jobs?per_page=100")]) else { return false };
        let b = deploy_ran(&jobs);
        lock(&self.ran).insert(k, b);
        b
    }

    /// The repo's active workflows that deploy dev (`deploys_dev`, each file
    /// read as dev has it), looked for once an hour. Not kept when GitHub
    /// can't be asked: asked again at the next refresh.
    fn deploy_flows(&self, repo: &str, dev: &str) -> Vec<(u64, String)> {
        let now = crate::history::now_ms();
        if let Some((at, flows)) = lock(&self.flows).get(repo) {
            if now.saturating_sub(*at) < FLOWS_MS {
                return flows.clone();
            }
        }
        let Some(v) = gh_json(&self.gh, &["api", &format!("repos/{repo}/actions/workflows?per_page=100")]) else { return vec![] };
        let mut flows = vec![];
        for w in v["workflows"].as_array().into_iter().flatten().filter(|w| w["state"] == "active") {
            let (Some(id), Some(name), Some(path)) = (w["id"].as_u64(), w["name"].as_str(), w["path"].as_str()) else { continue };
            // Only a file whose name says deploy is read.
            if !says_deploy(name, path) {
                continue;
            }
            let text = gh_text(&self.gh, &["api", &format!("repos/{repo}/contents/{path}?ref={dev}"), "-H", "Accept: application/vnd.github.raw"]);
            if text.is_some_and(|t| deploys_dev(name, path, &t)) {
                flows.push((id, name.to_string()));
            }
        }
        lock(&self.flows).insert(repo.to_string(), (now, flows.clone()));
        flows
    }

    /// A merged PR's merge commit and when it merged: from the repo's list
    /// or the cache; else GitHub asked for that one PR (kept).
    pub fn merge_of(&self, repo: &str, number: u64) -> Option<Merge> {
        let k = (repo.to_string(), number);
        if let Some(m) = lock(&self.merges).get(&k) {
            return Some(m.clone());
        }
        let v = gh_json(&self.gh, &["pr", "view", &number.to_string(), "--repo", repo, "--json", "mergeCommit,mergedAt"])?;
        let m = (v["mergeCommit"]["oid"].as_str().unwrap_or("").to_string(), v["mergedAt"].as_str().and_then(releases::ms_of_iso));
        if !m.0.is_empty() {
            lock(&self.merges).insert(k, m.clone());
            self.learned();
        }
        Some(m)
    }
}

impl Github {
    /// Asks GitHub about these (repo, commit, tip) at once, a few at a time,
    /// those not known yet: the track then finds them known.
    pub fn prefetch(&self, pairs: &[(String, String, String)], at_once: usize) {
        let todo: Vec<&(String, String, String)> = {
            let known = lock(&self.contains);
            let mut v: Vec<&(String, String, String)> = pairs.iter().filter(|k| k.1 != k.2 && !known.contains_key(*k)).collect();
            v.sort();
            v.dedup();
            v
        };
        if todo.is_empty() {
            return;
        }
        let at_once = at_once.max(1);
        std::thread::scope(|s| {
            for part in todo.chunks(todo.len().div_ceil(at_once)) {
                s.spawn(move || {
                    for (repo, commit, tip) in part {
                        self.contains(repo, commit, tip);
                    }
                });
            }
        });
    }
}

impl Github {
    /// The commits between `repo`'s branch `prod` and `head`, all of them.
    fn range(&self, repo: &str, prod: &str, head: &str) -> Result<Arc<Range>, String> {
        let page = |n: usize| gh_json(&self.gh, &["api", &format!("repos/{repo}/compare/{prod}...{head}?per_page=100&page={n}")]).ok_or("GitHub didn't answer");
        let mut r = Range { head: head.into(), ..Default::default() };
        // The first page says where prod is now: read before against that, it is known.
        let mut got = r.add(&page(1)?).ok_or("GitHub's answer has no commits")?;
        let k = (repo.to_string(), r.prod.clone(), head.to_string());
        if let Some(r) = lock(&self.ranges).get(&k) {
            return Ok(r.clone());
        }
        let mut n = 1;
        while got == 100 && !r.whole() && n < PAGES {
            n += 1;
            got = r.add(&page(n)?).ok_or("prod moved while it was read")?;
        }
        let r = Arc::new(r);
        if r.whole() {
            let mut kept = lock(&self.ranges);
            // Each push and each release makes another: only the last few are asked for again.
            if kept.len() >= 50 {
                kept.clear();
            }
            kept.insert(k, r.clone());
        }
        Ok(r)
    }

    /// The PR that `sha` is the merge commit of. Err: GitHub didn't say.
    fn merge_at(&self, repo: &str, sha: &str, now: u64) -> Result<Option<MergeOf>, String> {
        let k = (repo.to_string(), sha.to_string());
        if let Some((m, _)) = lock(&self.origins).get(&k).filter(|(m, at)| m.is_some() || now.saturating_sub(*at) < NO_PR_MS) {
            return Ok(m.clone());
        }
        let v = gh_json(&self.gh, &["api", &format!("repos/{repo}/commits/{sha}/pulls?per_page=100")]).filter(Value::is_array);
        let m = MergeOf::from_gh(&v.ok_or_else(|| format!("GitHub didn't say which PR {} is from", sha.chars().take(7).collect::<String>()))?, sha);
        lock(&self.origins).insert(k, (m.clone(), now));
        Ok(m)
    }

    pub fn gh(&self) -> &Path {
        &self.gh
    }

    /// How the last release of `repo` from `dev` into `prod` got to prod, as
    /// GitHub shows it: its merge started a deploy, within the hour, that
    /// went through. Err: why nothing shows that the merge alone does it.
    pub fn ships(&self, repo: &str, dev: &str, prod: &str) -> Result<String, String> {
        let newest = |list: Vec<ReleasePr>| list.into_iter().filter(|r| r.state == "merged" && r.head == dev && r.base == prod).max_by_key(|r| r.merged_ms);
        // (Among the latest PRs of the repo there may be none.)
        let its = || {
            let v = gh_json(&self.gh, &["pr", "list", "--repo", repo, "--state", "merged", "--head", dev, "--base", prod, "--limit", "10", "--json", "number,title,url,headRefName,baseRefName,headRefOid,state,mergedAt"]);
            newest(v.iter().filter_map(Value::as_array).flatten().filter_map(|x| ReleasePr::from_gh(repo, x)).collect())
        };
        let last = newest(self.repo_prs(repo)).or_else(its);
        let last = last.ok_or_else(|| format!("GitHub shows no earlier release from {dev} into {prod}"))?;
        let n = last.number;
        let (Some(at), Some((sha, _))) = (last.merged_ms, self.merge_of(repo, n).filter(|(sha, _)| !sha.is_empty())) else { return Err(format!("GitHub doesn't say which commit the last release (#{n}) made")) };
        let soon = |v: &Value| v["created_at"].as_str().and_then(releases::ms_of_iso).is_some_and(|ms| ms >= at.saturating_sub(60_000) && ms < at + 60 * 60_000);
        // Its host's own word: a deployment to production of that very commit.
        let host = gh_json(&self.gh, &["api", &format!("repos/{repo}/deployments?sha={sha}&per_page=20")]);
        for d in host.iter().filter_map(Value::as_array).flatten().filter(|d| soon(d)) {
            let env = d["environment"].as_str().unwrap_or("");
            let Some(id) = d["id"].as_u64().filter(|_| env.to_lowercase().contains("prod") || d["production_environment"] == true) else { continue };
            let status = gh_json(&self.gh, &["api", &format!("repos/{repo}/deployments/{id}/statuses?per_page=1")]);
            if status.is_some_and(|s| s[0]["state"] == "success") {
                return Ok(format!("the merge of #{n} was deployed to {env}"));
            }
        }
        // Or a deploy workflow the push to prod started, whose deploy ran.
        let runs = gh_json(&self.gh, &["api", &format!("repos/{repo}/actions/runs?head_sha={sha}&branch={prod}&event=push&per_page=50")]);
        for r in runs.iter().flat_map(|v| v["workflow_runs"].as_array()).flatten() {
            let (name, path) = (r["name"].as_str().unwrap_or(""), r["path"].as_str().unwrap_or(""));
            let its = r["head_sha"] == sha.as_str() && r["head_branch"] == prod && r["event"] == "push" && r["conclusion"] == "success" && soon(r) && says_deploy(name, path);
            let Some(id) = r["id"].as_u64().filter(|_| its) else { continue };
            let jobs = gh_json(&self.gh, &["api", &format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100")]);
            // (None of its jobs may be called so: then each has to have passed, a skipped one may be the deploy.)
            let shows = |v: &Value| {
                let js: Vec<&Value> = v["jobs"].as_array().into_iter().flatten().collect();
                js.iter().any(|j| j["name"].as_str().unwrap_or("").to_lowercase().contains("deploy")) || !js.is_empty() && js.iter().all(|j| j["conclusion"] == "success")
            };
            if jobs.is_some_and(|v| shows(&v) && deploy_ran(&v)) {
                return Ok(format!("{name} deployed the merge of #{n}"));
            }
        }
        Err(format!("GitHub shows no deploy that the merge of the last release (#{n}) started"))
    }

    /// The account `gh` is signed in with; "": it couldn't be told.
    fn me(&self) -> String {
        let mut me = lock(&self.me);
        if me.is_empty() {
            *me = gh_json(&self.gh, &["api", "user"]).and_then(|v| v["login"].as_str().map(String::from)).unwrap_or_default();
        }
        me.clone()
    }

    /// What goes out with the release PR `p`, `all` being the PRs the tower has. Err: why it can't be told.
    pub fn goes_out(&self, p: &Pr, all: &[Pr], now: u64) -> Result<GoesOut, String> {
        let range = self.range(&p.repo, &p.base, &p.head_sha)?;
        // Dev's own line, a few at a time; the rest finds them known.
        let line: Vec<&str> = range.line().iter().map(|c| c.sha.as_str()).collect();
        if !line.is_empty() {
            thread::scope(|s| {
                for part in line.chunks(line.len().div_ceil(8)) {
                    s.spawn(move || part.iter().for_each(|sha| drop(self.merge_at(&p.repo, sha, now))));
                }
            });
        }
        let changes = range.changes(&|sha| self.merge_at(&p.repo, sha, now))?;
        Ok(to_prod::goes_out(&p.repo, &p.head, &range, &changes, all, &self.me()))
    }
}

impl Git for Github {
    fn contains(&self, repo: &str, commit: &str, tip: &str) -> Option<bool> {
        if commit == tip {
            return Some(true);
        }
        let k = (repo.to_string(), commit.to_string(), tip.to_string());
        if let Some(b) = lock(&self.contains).get(&k) {
            return Some(*b);
        }
        let v = gh_json(&self.gh, &["api", &format!("repos/{repo}/compare/{commit}...{tip}")])?;
        // `ahead`: the tip is ahead of the commit, which is in its history.
        let b = matches!(v["status"].as_str()?, "ahead" | "identical");
        lock(&self.contains).insert(k, b);
        self.learned();
        Some(b)
    }
}

#[derive(Clone)]
pub struct Releases {
    prs: Prs,
    shared: Shared,
    github: Arc<Github>,
    held: Arc<Held>,
    /// Asks the sessions for what the release cards lack.
    ask: Option<super::prod_ask::ProdAsk>,
}

/// Since when the dev of a repo is held, and why (`dev_health::Hold`): (repo, its dev).
type Held = dyn Fn(&str, &str) -> Option<crate::dev_health::Hold> + Send + Sync;

/// Where the daemon keeps what GitHub said that can't change.
pub fn cache_path() -> PathBuf {
    crate::config::state_dir().join("releases-cache.json")
}

impl Releases {
    /// `cache`: the file what can't change is kept in (none: in memory only).
    pub fn new(prs: Prs, shared: Shared, gh: PathBuf, cache: Option<PathBuf>) -> Releases {
        Releases { prs, shared, github: Arc::new(Github::new(gh, cache)), held: Arc::new(|_, _| None), ask: None }
    }

    pub fn with_ask(mut self, ask: super::prod_ask::ProdAsk) -> Releases {
        self.ask = Some(ask);
        self
    }

    pub fn with_held(mut self, held: impl Fn(&str, &str) -> Option<crate::dev_health::Hold> + Send + Sync + 'static) -> Releases {
        self.held = Arc::new(held);
        self
    }

    /// Works the tracks out again from now on, every 90 seconds.
    pub fn start(&self) {
        let me = self.clone();
        let _ = thread::Builder::new().name("releases".into()).spawn(move || {
            loop {
                me.refresh();
                if let Some(a) = &me.ask {
                    a.look(crate::history::now_ms());
                }
                me.say_what_goes_out(crate::history::now_ms());
                thread::sleep(EVERY);
            }
        });
    }

    /// What goes out with each open release PR, worked out now and kept on it.
    pub fn say_what_goes_out(&self, now: u64) {
        let all = self.prs.list();
        for p in all.iter().filter(|p| p.open() && !p.head_sha.is_empty() && ReleasePr::is_release(&p.head, &p.base)) {
            let out = match self.github.goes_out(p, &all, now) {
                Ok(o) => o,
                // GitHub not answering once doesn't undo what it said of this very head.
                Err(_) if p.goes_out.as_ref().is_some_and(|o| o.sha == p.head_sha && o.unread.is_empty()) => continue,
                Err(why) => GoesOut::unread(&p.head_sha, &why),
            };
            // Switched off, the card says nothing of asking.
            let out = match self.ask.as_ref().filter(|a| a.on()) {
                Some(a) => out.with_asked(&all, &p.repo, &|pr| a.ended(pr), &|pr| a.closed(pr)),
                None => out,
            };
            self.prs.set_goes_out(&p.key(), out);
        }
    }

    /// Every space's track, worked out now and shown in the state.
    pub fn refresh(&self) -> BTreeMap<String, Value> {
        let now = crate::history::now_ms();
        let started = std::time::Instant::now();
        let mut prs: Vec<Pr> = self
            .prs
            .list()
            .into_iter()
            .filter(|p| p.space.as_deref().is_some_and(|s| !s.trim().is_empty()) && now.saturating_sub(p.found_ms) < FOLLOW_MS)
            .collect();
        let mut repos: Vec<String> = prs.iter().map(|p| p.repo.clone()).collect();
        repos.sort();
        repos.dedup();
        // One list per repo: its releases, and its PRs' merge commits.
        let mut rels: Vec<ReleasePr> = vec![];
        let mut deployed: BTreeMap<String, Deployed> = BTreeMap::new();
        for r in &repos {
            rels.extend(self.github.repo_prs(r));
            let dev = prs.iter().filter(|p| &p.repo == r).map(|p| p.base.as_str()).find(|b| crate::prscore::is_dev(b)).unwrap_or("dev").to_string();
            if let Some(d) = self.github.deployed(r, &dev) {
                deployed.insert(r.clone(), d);
            }
        }
        // A merged PR found before the tower kept its merge commit: from the list (or GitHub, once).
        for p in prs.iter_mut().filter(|p| p.state == "merged" && (p.merge_commit.is_empty() || p.merged_ms.is_none())) {
            if let Some((c, at)) = self.github.merge_of(&p.repo, p.number) {
                if p.merge_commit.is_empty() {
                    p.merge_commit = c;
                }
                p.merged_ms = p.merged_ms.or(at).or(p.closed_ms);
            }
        }
        // The compare each merged change most likely needs (the first release that
        // landed after it merged, and dev's deployment), asked a few at a time.
        let mut pairs: Vec<(String, String, String)> = vec![];
        for p in prs.iter().filter(|p| p.state == "merged" && crate::prscore::is_dev(&p.base)) {
            let commit = if p.merge_commit.is_empty() { &p.head_sha } else { &p.merge_commit };
            if commit.is_empty() {
                continue;
            }
            let next = rels
                .iter()
                .filter(|r| r.repo == p.repo && r.state == "merged" && r.merged_ms.zip(p.merged_ms).is_none_or(|(rm, pm)| rm >= pm))
                .min_by_key(|r| r.merged_ms.unwrap_or(u64::MAX));
            match (next, deployed.get(&p.repo)) {
                (Some(r), _) => pairs.push((p.repo.clone(), commit.clone(), r.head_sha.clone())),
                // Nothing released since it merged: whether dev's deployment has it.
                (None, Some(d)) => pairs.push((p.repo.clone(), commit.clone(), d.sha.clone())),
                (None, None) => {}
            }
        }
        self.github.prefetch(&pairs, 8);
        let mut spaces: Vec<String> = prs.iter().filter_map(|p| p.space.clone()).collect();
        spaces.sort_by_key(|s| s.to_lowercase());
        spaces.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        let track = |s: &String| {
            let mut t = releases::track(s, &prs, &rels, &deployed, &*self.github, now);
            t.repos.iter_mut().for_each(|r| r.held = (self.held)(&r.repo, &r.dev));
            t.view(now)
        };
        let out: BTreeMap<String, Value> = spaces.iter().map(|s| (s.clone(), track(s))).collect();
        self.github.save();
        let v = serde_json::to_value(&out).unwrap_or_default();
        self.shared.update(|s| s.releases = v.clone());
        // Since when dev has each merged change, and whether a look there came before that.
        self.prs.change_each(|p| p.state == "merged" && super::prod_ask::on_dev_since(&v, p, now));
        eprintln!("[releases] {} space(s), {} repo(s) in {} ms", out.len(), repos.len(), started.elapsed().as_millis());
        out
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::daemon::state::State;
    use crate::prs::tests::fake_gh;

    /// The fake `gh` answers what the tracks ask: `pr list` from `list.json`,
    /// `api …/compare/A...B` from git in the scratch checkout, deployments from `deployments.json`.
    fn with_github(gh: &Path, scratch: &Path) {
        let script = std::fs::read_to_string(gh).unwrap().replace(
            "  \"pr diff\")",
            &format!(
                "  \"pr list\") cat \"$D/list.json\" ;;\n  \"api repos/eyzhub/shop-api/deployments?per_page=50\") cat \"$D/deployments.json\" 2>/dev/null || echo '[]' ;;\n  \"api repos/eyzhub/shop-api/deployments/7/statuses?per_page=1\") echo '[{{\"state\":\"success\",\"created_at\":\"2026-11-13T13:40:00Z\"}}]' ;;\n  \"api repos/eyzhub/shop-api/compare/\"*) r=\"${{2##*/}}\"; a=\"${{r%%...*}}\"; b=\"${{r##*...}}\"; if git -C '{}' merge-base --is-ancestor \"$a\" \"$b\"; then echo '{{\"status\":\"ahead\"}}'; else echo '{{\"status\":\"diverged\"}}'; fi ;;\n  \"pr diff\")",
                scratch.display()
            ),
        );
        std::fs::write(gh, script).unwrap();
    }

    #[test]
    fn a_spaces_track_is_worked_out_from_github_and_shown_in_the_state() {
        let (scratch, [m829, r1, m830, _r2]) = crate::releases::tests::scratch();
        let gh = fake_gh("releases");
        with_github(&gh, &scratch);
        // Two changes merged into dev; one release landed, carrying the first.
        let list = serde_json::json!([
            { "number": 840, "title": "release: dev into main", "url": "u840", "headRefName": "dev", "baseRefName": "main", "headRefOid": r1, "state": "MERGED", "mergedAt": "2026-11-13T13:20:00Z" },
            { "number": 829, "title": "a feature", "headRefName": "feat-829", "baseRefName": "dev", "headRefOid": "x", "state": "MERGED" },
        ]);
        std::fs::write(gh.with_file_name("list.json"), list.to_string()).unwrap();
        std::fs::write(gh.with_file_name("deployments.json"), serde_json::json!([{ "id": 7, "sha": m830, "ref": "dev", "environment": "dev" }]).to_string()).unwrap();
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let now = crate::history::now_ms();
        // #829 merged before the release landed (13:20 UTC); #830 after it.
        let landed = crate::releases::ms_of_iso("2026-11-13T13:20:00Z").unwrap();
        for p in [crate::releases::tests::pr(829, "dev", "merged", &m829, Some(landed - 30 * 60_000)), crate::releases::tests::pr(830, "dev", "merged", &m830, Some(landed + 30 * 60_000))] {
            prs.insert_for_test(Pr { found_ms: now, ..p });
        }
        let shared = Shared::new(State::new("off", "test", "test"));
        let r = Releases::new(prs, shared.clone(), gh.clone(), None);
        let out = r.refresh();
        let t = &out["checkout"]["repos"][0];
        assert_eq!(t["changes"][0]["stage"], "released");
        assert_eq!(t["changes"][0]["release"], 840);
        assert_eq!(t["changes"][1]["stage"], "deployed", "on dev, deployed there: {t}");
        assert_eq!(t["on_dev_not_prod"], serde_json::json!([830]));
        let lines: Vec<&str> = t["lines"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(lines[0].starts_with("On main since ") && lines[0].ends_with(": #829"), "{lines:?}");
        assert_eq!(lines[1], "On dev, not on main: #830");
        assert_eq!(shared.get().releases["checkout"]["repos"][0]["changes"][1]["stage"], "deployed", "in the state");
        // The answers that can't change are kept: compare isn't asked twice for the same commits.
        let asked = crate::prs::tests::calls(&gh).matches("compare/").count();
        r.refresh();
        assert_eq!(crate::prs::tests::calls(&gh).matches("compare/").count(), asked);
    }

    /// "2026-11-13T<h>:<m>:00Z", minutes past 08:00.
    fn iso(minutes: u64) -> String {
        format!("2026-11-13T{:02}:{:02}:00Z", 8 + minutes / 60, minutes % 60)
    }

    #[test]
    fn the_first_refresh_asks_github_one_list_per_repo_and_a_restart_asks_nothing_known() {
        use crate::releases::tests::{feature, git, release};
        // 14 changes into dev; a release after every 4 (3 releases); the last 2 not released.
        let scratch = std::env::temp_dir().join(format!("tower-releases-fast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        git(&scratch, &["init", "-q", "-b", "main"]);
        std::fs::write(scratch.join("README"), "shop").unwrap();
        git(&scratch, &["add", "-A"]);
        git(&scratch, &["commit", "-q", "-m", "init"]);
        git(&scratch, &["branch", "dev"]);
        let mut list: Vec<Value> = vec![];
        let mut minute = 0;
        for i in 0..14u64 {
            let n = 900 + i;
            let mc = feature(&scratch, &format!("f{n}"));
            minute += 10;
            list.push(serde_json::json!({ "number": n, "title": format!("change {n}"), "headRefName": format!("feat-{n}"), "baseRefName": "dev", "headRefOid": "x", "state": "MERGED", "mergedAt": iso(minute), "mergeCommit": { "oid": mc } }));
            if i % 4 == 3 && i < 12 {
                let head = release(&scratch);
                minute += 5;
                list.push(serde_json::json!({ "number": 800 + i, "title": "release", "headRefName": "dev", "baseRefName": "main", "headRefOid": head, "state": "MERGED", "mergedAt": iso(minute) }));
            }
        }
        let gh = fake_gh("releases-fast");
        with_github(&gh, &scratch);
        std::fs::write(gh.with_file_name("list.json"), Value::Array(list.clone()).to_string()).unwrap();
        // The tower's PRs, found before it kept merge commits: none has one.
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let now = crate::history::now_ms();
        for x in list.iter().filter(|x| x["baseRefName"] == "dev") {
            let n = x["number"].as_u64().unwrap();
            prs.insert_for_test(Pr { found_ms: now, ..crate::releases::tests::pr(n, "dev", "merged", "", None) });
        }
        let cache = gh.with_file_name("releases-cache.json");
        let count = |what: &str| crate::prs::tests::calls(&gh).lines().filter(|l| l.contains(what)).count();
        // The first refresh: one list per repo, no PR asked for on its own, one compare per released change at most.
        let t0 = std::time::Instant::now();
        let first = Releases::new(prs.clone(), Shared::new(State::new("off", "test", "test")), gh.clone(), Some(cache.clone())).refresh();
        let took = t0.elapsed();
        let r = &first["checkout"]["repos"][0];
        let stages: Vec<&str> = r["changes"].as_array().unwrap().iter().map(|c| c["stage"].as_str().unwrap()).collect();
        assert_eq!(stages.iter().filter(|s| **s == "released").count(), 12, "{stages:?}");
        assert_eq!(r["on_dev_not_prod"], serde_json::json!([912, 913]));
        assert_eq!(r["changes"][4]["release"], 807, "the second release carried 904");
        assert_eq!((count("pr list"), count("pr view")), (1, 0), "one list, no PR on its own:\n{}", crate::prs::tests::calls(&gh));
        let compares = count("compare/");
        assert!(compares <= 12, "{compares} compares: one per released change at most (a release that landed before a change merged is never asked)");
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert!(cache.exists(), "what can't change is kept");
        // A restart (a new daemon, the same cache file): nothing it knew is asked again.
        let again = Releases::new(prs, Shared::new(State::new("off", "test", "test")), gh.clone(), Some(cache)).refresh();
        assert_eq!(again["checkout"]["repos"][0]["changes"], first["checkout"]["repos"][0]["changes"]);
        assert_eq!((count("compare/"), count("pr view")), (compares, 0), "no compare, no PR asked again after the restart");
    }

    /// A fake `gh` for the deploy tests: `pr list --repo <r>` from `list-<r>.json`,
    /// (`merged-<r>.json` when only the merged are asked for), `pr view <n>` from `view-<n>.json`, `api <path>` from `api/<path, its marks made _>`, compares from git in `scratch`.
    pub fn deploys_gh(name: &str, scratch: &Path) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tower-deploys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("api")).unwrap();
        let gh = dir.join("gh");
        let script = format!(
            r#"#!/bin/bash
D="$(cd "$(dirname "$0")" && pwd)"
echo "$*" >> "$D/calls.log"
mark() {{ printf %s "$1" | LC_ALL=C tr -c 'A-Za-z0-9._-' '_'; }}
if [ "$1 $2" = "pr list" ]; then all="$*"; r="${{all##*--repo }}"; f="$D/list-$(mark "${{r%% *}}").json"; [ "$6" = merged ] && f="$D/merged-$(mark "${{r%% *}}").json"; [ -f "$f" ] && cat "$f" || echo '[]'; exit 0; fi
if [ "$1 $2" = "pr view" ] && [ -f "$D/view-$3.json" ]; then cat "$D/view-$3.json"; exit 0; fi
if [ "$1" = api ]; then
  case "$2" in
    */compare/*) f="$D/api/$(mark "$2")"; [ -f "$f" ] && {{ cat "$f"; exit 0; }}; r="${{2##*/}}"; a="${{r%%...*}}"; b="${{r##*...}}"; if git -C '{}' merge-base --is-ancestor "$a" "$b"; then echo '{{"status":"ahead"}}'; else echo '{{"status":"diverged"}}'; fi; exit 0 ;;
    *) f="$D/api/$(mark "$2")"; [ -f "$f" ] && {{ cat "$f"; exit 0; }} ;;
  esac
fi
echo "fake gh: $*" >&2; exit 1
"#,
            scratch.display()
        );
        std::fs::write(&gh, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        gh
    }

    /// What the fake `gh` answers to `api <path>`.
    pub fn answer(gh: &Path, path: &str, body: impl ToString) {
        let file: String = path.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
        std::fs::write(gh.with_file_name("api").join(file), body.to_string()).unwrap();
    }

    /// What goes out with an open release PR, from GitHub's answers to its card.
    #[test]
    fn a_release_prs_card_says_whose_work_goes_out_with_it() {
        use crate::to_prod::tests::{followed, page};
        let gh = deploys_gh("goes-out", Path::new("/nonexistent"));
        let api = "repos/o/shop";
        let compare = |head: &str, n: usize| format!("{api}/compare/main...{head}?per_page=100&page={n}");
        // 101 commits, on two pages: #1 of a session here with the 98 commits it brought, #2 of teammate-a, and a push.
        let names: Vec<String> = (0..98).map(|i| format!("b{i}")).collect();
        let parents: Vec<[&str; 1]> = (0..98).map(|i| [if i == 0 { "prod0" } else { names[i - 1].as_str() }]).collect();
        let mut list: Vec<(&str, &[&str], &str, &str)> = names.iter().zip(&parents).map(|(n, p)| (n.as_str(), p.as_slice(), "work", "me")).collect();
        list.extend([("m1", &["prod0", "b97"][..], "Merge pull request #1", "me"), ("m2", &["m1"][..], "two (#2)", "teammate-a"), ("m3", &["m2"][..], "quick fix (#1)", "me")]);
        answer(&gh, &compare("m3", 1), page(101, &list[..100]));
        answer(&gh, &compare("m3", 2), page(101, &list[100..]));
        let pulls = |n: u64, sha: &str, who: &str| serde_json::json!([{ "number": n, "merged_at": "2026-12-20T10:00:00Z", "merge_commit_sha": sha, "title": format!("change {n}"), "user": { "login": who }, "base": { "ref": "dev" } }]);
        let of = |sha: &str| format!("{api}/commits/{sha}/pulls?per_page=100");
        answer(&gh, &of("m1"), pulls(1, "m1", "me"));
        answer(&gh, &of("m2"), pulls(2, "m2", "teammate-a"));
        answer(&gh, &of("m3"), "[]");
        answer(&gh, "user", serde_json::json!({ "login": "me" }));
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let release = Pr { repo: "o/shop".into(), number: 9, title: "release".into(), head: "dev".into(), base: "main".into(), head_sha: "m3".into(), state: "open".into(), mergeable: "mergeable".into(), ..Default::default() };
        // A PR into dev is no release: nothing is asked about it.
        let feature = Pr { number: 10, head: "feat".into(), base: "dev".into(), head_sha: "f1".into(), ..release.clone() };
        for p in [followed(1, "m1"), release.clone(), feature.clone()] {
            prs.insert_for_test(p);
        }
        let r = Releases::new(prs.clone(), Shared::new(State::new("off", "test", "test")), gh.clone(), None);
        let now = 100 * NO_PR_MS;
        assert!(crate::prs::gate(&prs.get(&release.key()).unwrap()).warnings.iter().any(|w| w.contains("still reading")), "before the first look");
        r.say_what_goes_out(now);
        let warnings = || crate::prs::gate(&prs.get(&release.key()).unwrap()).warnings;
        let said = warnings();
        let at = |what: &str| said.iter().position(|w| w.contains(what)).unwrap_or_else(|| panic!("{what}: {said:?}"));
        assert!(at("ships to production") < at("Somebody else's change goes out with it: #2") && at("#2") < at("no PR explains: m3"), "{said:?}");
        let details = crate::prs::gate(&prs.get(&release.key()).unwrap()).view()["details"].clone();
        assert!(details.as_array().is_some_and(|d| d.len() == 3 && d[2] == "#1 \u{201c}change 1\u{201d}: in place."), "{details}");
        assert!(at("Everything else in it is in place") > at("no PR explains"), "{said:?}");
        assert!(!said.iter().any(|w| w.contains("b97")), "what #1 brought is #1's: {said:?}");
        assert!(prs.get(&feature.key()).unwrap().goes_out.is_none());
        // The next look asks only where prod is; a commit without a PR again after ten minutes.
        let asked = |what: &str| crate::prs::tests::calls(&gh).matches(what).count();
        let (pages, froms) = (asked("/compare/"), asked("/pulls"));
        r.say_what_goes_out(now + 1);
        assert_eq!((asked("/compare/"), asked("/pulls")), (pages + 1, froms));
        r.say_what_goes_out(now + NO_PR_MS);
        assert_eq!(asked("/pulls"), froms + 1);
        // GitHub stops answering: what it said of this head stays.
        let was = prs.get(&release.key()).unwrap().goes_out;
        std::fs::remove_dir_all(gh.with_file_name("api")).unwrap();
        r.say_what_goes_out(now + 2);
        assert_eq!(prs.get(&release.key()).unwrap().goes_out, was);
        // A push it can't be asked about: no list of before stands in for it.
        prs.change(&release.key(), |p| {
            p.head_sha = "m4".into();
            true
        });
        assert!(warnings().iter().any(|w| w.contains("still reading")), "{:?}", warnings());
        r.say_what_goes_out(now + 3);
        let said = warnings();
        assert!(said.iter().any(|w| w.contains("couldn't read everything")) && !said.iter().any(|w| w.contains("in place")), "{said:?}");
    }

    /// What became of asking stands on the release's card; switched off, the card is as without it.
    #[test]
    fn a_release_prs_card_says_what_its_sessions_were_asked() {
        use crate::to_prod::tests::page;
        let gh = deploys_gh("asked-for-prod", Path::new("/nonexistent"));
        answer(&gh, "repos/o/shop/compare/main...m1?per_page=100&page=1", page(1, &[("m1", &["prod0"], "one", "me")]));
        answer(&gh, "repos/o/shop/commits/m1/pulls?per_page=100", serde_json::json!([{ "number": 1, "merged_at": "2026-12-20T10:00:00Z", "merge_commit_sha": "m1", "title": "change 1", "user": { "login": "me" }, "base": { "ref": "dev" } }]));
        answer(&gh, "user", serde_json::json!({ "login": "me" }));
        let (ask, hands, _) = crate::daemon::prod_ask::tests::shop("card", &[]);
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let release = Pr { repo: "o/shop".into(), number: 9, head: "dev".into(), base: "main".into(), head_sha: "m1".into(), state: "open".into(), ..Default::default() };
        prs.insert_for_test(crate::prod_ask::tests::unseen(1));
        prs.insert_for_test(release.clone());
        let r = Releases::new(prs.clone(), Shared::new(State::new("off", "test", "test")), gh.clone(), None);
        let without = r.clone();
        let r = r.with_ask(ask);
        let lines = |r: &Releases, now: u64| {
            r.say_what_goes_out(now);
            prs.get(&release.key()).unwrap().goes_out.unwrap().lines("m1")
        };
        let bare = lines(&without, NO_PR_MS);
        assert_eq!(bare, ["1 change: nothing checked on dev after the merge."]);
        assert_eq!(lines(&r, NO_PR_MS), bare, "nobody was asked yet");
        hands.gone.lock().unwrap().push("t1".into());
        assert_eq!(lines(&r, NO_PR_MS)[1], "Nobody left to ask: #1.");
        hands.shut.lock().unwrap().push(1);
        assert_eq!(lines(&r, NO_PR_MS)[1], "Not asked, space closed: #1.");
        prs.report_check("o/shop#1", "dev", "not-run", "no test account there", "t1").unwrap();
        assert_eq!(lines(&r, NO_PR_MS)[1], "#1 says \u{201c}no test account there\u{201d}.");
        *hands.on.lock().unwrap() = false;
        assert_eq!(lines(&r, NO_PR_MS), bare);
        // Evidence counts, whoever asked for it.
        prs.report_check("o/shop#1", "dev", "passed", "the list shows 3 rows", "t1").unwrap();
        assert!(lines(&r, NO_PR_MS)[0].starts_with("Everything in it is in place: 1 change"));
    }

    /// What GitHub itself says of real ranges; only looked at. Each is
    /// `owner/repo|<prod: a branch or commit>|<dev branch>|<head commit>`:
    /// `HERDER_TOWER_REPLAY=<a copy of prs.json> HERDER_TOWER_LIVE_RANGES="…" cargo test what_goes_out_as_github_says -- --ignored --nocapture`.
    #[test]
    #[ignore = "asks GitHub, about repos given at run time"]
    fn what_goes_out_as_github_says() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("give {k}"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(var("HERDER_TOWER_REPLAY")).unwrap()).unwrap();
        let prs: Vec<Pr> = v["prs"].as_array().unwrap().iter().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect();
        let gh = Github::new(PathBuf::from("gh"), None);
        for one in var("HERDER_TOWER_LIVE_RANGES").split_whitespace() {
            let [repo, prod, dev, head] = one.split('|').collect::<Vec<_>>()[..] else { panic!("{one}") };
            let p = Pr { repo: repo.into(), base: prod.into(), head: dev.into(), head_sha: head.into(), state: "open".into(), ..Default::default() };
            let started = std::time::Instant::now();
            let g = gh.goes_out(&p, &prs, crate::history::now_ms()).unwrap();
            println!("RANGE {}", serde_json::json!({ "repo": repo, "head": head, "ms": started.elapsed().as_millis() as u64, "goes_out": g }));
            g.lines(head).iter().for_each(|l| println!("  {l}"));
        }
    }

    fn run(id: u64, event: &str, branch: &str, sha: &str, at: &str) -> Value {
        serde_json::json!({ "id": id, "event": event, "head_branch": branch, "head_sha": sha, "status": "completed", "conclusion": "success", "updated_at": at })
    }

    /// The bug: dev deploys started by hand, or by a host deploying dev as a
    /// "Preview", left every change "merged into dev, not deployed yet".
    #[test]
    fn a_dev_deploy_counts_whatever_started_it_a_workflow_run_on_dev_or_a_preview_of_a_commit_dev_pointed_at() {
        use crate::releases::tests::{feature, git, pr};
        let scratch = std::env::temp_dir().join(format!("tower-deploys-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        git(&scratch, &["init", "-q", "-b", "main"]);
        std::fs::write(scratch.join("README"), "shop").unwrap();
        git(&scratch, &["add", "-A"]);
        git(&scratch, &["commit", "-q", "-m", "init"]);
        git(&scratch, &["branch", "dev"]);
        // The API: #1, #2 and #3 merged into dev; the web: #11 and #12.
        let [m1, m2, m3, m11, m12] = ["f1", "f2", "f3", "f11", "f12"].map(|f| feature(&scratch, f));
        // A PR's branch off dev after #12, with a preview of its own: it holds #12, and is no deploy of dev.
        git(&scratch, &["checkout", "-q", "-b", "f13", "dev"]);
        std::fs::write(scratch.join("f13.txt"), "f13").unwrap();
        git(&scratch, &["add", "-A"]);
        git(&scratch, &["commit", "-q", "-m", "f13"]);
        let h13 = git(&scratch, &["rev-parse", "HEAD"]);
        git(&scratch, &["checkout", "-q", "dev"]);
        let gh = deploys_gh("any-trigger", &scratch);
        let now = crate::history::now_ms();
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let mut lists: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (repo, n, m, minute) in [("acme/shop-api", 1, &m1, 10), ("acme/shop-api", 2, &m2, 20), ("acme/shop-api", 3, &m3, 40), ("acme/shop-web", 11, &m11, 50), ("acme/shop-web", 12, &m12, 70)] {
            prs.insert_for_test(Pr { repo: repo.into(), url: format!("https://github.com/{repo}/pull/{n}"), found_ms: now, ..pr(n, "dev", "merged", m, crate::releases::ms_of_iso(&iso(minute))) });
            lists.entry(repo).or_default().push(serde_json::json!({ "number": n, "title": format!("change {n}"), "headRefName": format!("f{n}"), "baseRefName": "dev", "headRefOid": "x", "state": "MERGED", "mergedAt": iso(minute), "mergeCommit": { "oid": m } }));
        }
        for (repo, list) in &lists {
            std::fs::write(gh.with_file_name(format!("list-{}.json", repo.replace('/', "_"))), Value::Array(list.clone()).to_string()).unwrap();
        }
        // The API deploys dev with a workflow started by hand (or by a label's
        // workflow, or the nightly): GitHub lists no deployments for it.
        let api = "repos/acme/shop-api";
        answer(&gh, &format!("{api}/actions/workflows?per_page=100"), serde_json::json!({ "workflows": [
            { "id": 11, "name": "Deploy dev", "path": ".github/workflows/ship.yml", "state": "active" },
            { "id": 12, "name": "Smoke", "path": ".github/workflows/smoke.yml", "state": "active" },
            { "id": 13, "name": "Deploy when tagged", "path": ".github/workflows/tagged.yml", "state": "active" },
            { "id": 14, "name": "Deploy prod", "path": ".github/workflows/prod.yml", "state": "active" },
            { "id": 15, "name": "Deploy old", "path": ".github/workflows/old.yml", "state": "disabled_manually" },
        ] }));
        let file = |name: &str| format!("{api}/contents/.github/workflows/{name}?ref=dev");
        answer(&gh, &file("ship.yml"), "on:\n  push:\n    branches: [main]\n  workflow_dispatch:\njobs:\n  deploy:\n    if: github.ref == 'refs/heads/dev'\n    steps:\n      - run: ./deploy.sh\n");
        answer(&gh, &file("smoke.yml"), "on:\n  schedule:\njobs:\n  smoke:\n    steps:\n      - run: ./check.sh the deployed dev stack\n");
        answer(&gh, &file("tagged.yml"), "on:\n  pull_request:\n    types: [labeled]\n    branches: [dev]\njobs:\n  start:\n    steps:\n      - run: gh workflow run ship.yml --ref dev\n");
        answer(&gh, &file("prod.yml"), "on:\n  workflow_dispatch:\n    inputs:\n      stage:\n        default: prod\njobs:\n  deploy:\n    steps:\n      - run: ./deploy.sh $STAGE\n");
        let runs = |id: u64| format!("{api}/actions/workflows/{id}/runs?branch=dev&status=success&per_page=10&exclude_pull_requests=true");
        // Newest first: a push whose deploy job was skipped, a check of a PR whose head is dev (no deploy),
        // the deploy started by hand, one by a push.
        answer(&gh, &runs(11), serde_json::json!({ "workflow_runs": [run(106, "push", "dev", &m3, &iso(46)), run(105, "pull_request", "dev", &m3, &iso(45)), run(104, "workflow_dispatch", "dev", &m2, &iso(30)), run(103, "push", "dev", &m1, &iso(15))] }));
        let jobs = |run: u64, list: Value| answer(&gh, &format!("{api}/actions/runs/{run}/jobs?per_page=100"), serde_json::json!({ "jobs": list }));
        jobs(106, serde_json::json!([{ "name": "test", "conclusion": "success" }, { "name": "deploy", "conclusion": "skipped" }]));
        jobs(104, serde_json::json!([{ "name": "test", "conclusion": "success" }, { "name": "deploy", "conclusion": "success" }]));
        jobs(103, serde_json::json!([{ "name": "deploy", "conclusion": "success" }]));
        // What would count #3 wrongly: a smoke on dev, a label's run, a deploy to prod.
        answer(&gh, &runs(12), serde_json::json!({ "workflow_runs": [run(205, "schedule", "dev", &m3, &iso(46))] }));
        answer(&gh, &runs(13), serde_json::json!({ "workflow_runs": [run(305, "pull_request", "dev", &m3, &iso(47))] }));
        answer(&gh, &runs(14), serde_json::json!({ "workflow_runs": [run(405, "workflow_dispatch", "dev", &m3, &iso(48))] }));
        // The web's host deploys dev as a "Preview" of the commit dev points at, and previews each PR's branch too.
        let web = "repos/acme/shop-web";
        answer(&gh, &format!("{web}/actions/workflows?per_page=100"), serde_json::json!({ "workflows": [] }));
        answer(&gh, &format!("{web}/branches/dev"), serde_json::json!({ "commit": { "sha": m12 } }));
        let deployments = |list: Value| answer(&gh, &format!("{web}/deployments?per_page=50"), list);
        let status = |id: u64, state: &str, minute: u64| answer(&gh, &format!("{web}/deployments/{id}/statuses?per_page=1"), serde_json::json!([{ "state": state, "created_at": iso(minute) }]));
        deployments(serde_json::json!([
            { "id": 23, "sha": h13, "ref": h13, "environment": "Preview" },
            { "id": 22, "sha": m12, "ref": m12, "environment": "Production", "production_environment": true },
            { "id": 21, "sha": m11, "ref": m11, "environment": "Preview" },
        ]));
        for (id, minute) in [(23, 75), (22, 72), (21, 55)] {
            status(id, "success", minute);
        }
        let r = Releases::new(prs.clone(), Shared::new(State::new("off", "test", "test")), gh.clone(), None);
        let stages = |out: &BTreeMap<String, Value>, repo: usize| -> Vec<(u64, String, Option<u64>)> {
            out["checkout"]["repos"][repo]["changes"].as_array().unwrap().iter().map(|c| (c["number"].as_u64().unwrap(), c["stage"].as_str().unwrap().to_string(), c["deployed_ms"].as_u64())).collect()
        };
        let at = |minute: u64| crate::releases::ms_of_iso(&iso(minute));
        let out = r.refresh();
        assert_eq!(out["checkout"]["repos"][0]["repo"], "acme/shop-api");
        // The run started by hand deployed #2's merge: #1 and #2 are on dev since it finished; #3 merged after.
        assert_eq!(stages(&out, 0), [(1, "deployed".into(), at(30)), (2, "deployed".into(), at(30)), (3, "merged".into(), None)], "{}", out["checkout"]);
        assert_eq!(out["checkout"]["repos"][0]["deployed"]["via"], "Deploy dev, run 104 (workflow_dispatch)");
        let calls = crate::prs::tests::calls(&gh);
        for never in ["workflows/12/runs", "workflows/14/runs", "workflows/15/runs", "smoke.yml", "old.yml"] {
            assert!(!calls.contains(never), "{never} asked:\n{calls}");
        }
        let absent = |out: &BTreeMap<String, Value>, repo: usize| out["checkout"]["repos"][repo]["changes"].as_array().unwrap().iter().map(|c| c["not_on_dev"] == true).collect::<Vec<_>>();
        assert_eq!((absent(&out, 0), absent(&out, 1)), (vec![false, false, true], vec![false, true]));
        // The preview of dev at #11's merge counts; the newer preview of a PR's branch (it holds #12) doesn't, nor production (of #12's merge).
        assert_eq!(stages(&out, 1), [(11, "deployed".into(), at(55)), (12, "merged".into(), None)], "{}", out["checkout"]);
        assert!(!calls.contains("deployments/23/statuses") && !calls.contains("deployments/22/statuses"), "{calls}");

        // A push straight to dev, deployed as a preview of dev's head: #12 is in it.
        git(&scratch, &["checkout", "-q", "dev"]);
        std::fs::write(scratch.join("f14.txt"), "f14").unwrap();
        git(&scratch, &["add", "-A"]);
        git(&scratch, &["commit", "-q", "-m", "straight onto dev"]);
        let d14 = git(&scratch, &["rev-parse", "HEAD"]);
        answer(&gh, &format!("{web}/branches/dev"), serde_json::json!({ "commit": { "sha": d14 } }));
        deployments(serde_json::json!([{ "id": 24, "sha": d14, "ref": d14, "environment": "Preview" }, { "id": 21, "sha": m11, "ref": m11, "environment": "Preview" }]));
        status(24, "success", 80);
        assert_eq!(stages(&r.refresh(), 1), [(11, "deployed".into(), at(80)), (12, "deployed".into(), at(80))]);
        // Since when dev has each: the first deploy seen with it, not the latest.
        let since = |n: u64| prs.get(&format!("acme/shop-web#{n}")).and_then(|p| p.for_prod).map(|f| f.dev_ms);
        assert_eq!((since(11), since(12)), (at(55), at(80)));
        // That deploy failed: the last one that went through counts.
        status(24, "failure", 80);
        assert_eq!(stages(&r.refresh(), 1), [(11, "deployed".into(), at(55)), (12, "merged".into(), None)]);
    }

    #[test]
    fn a_dev_deploy_is_a_successful_run_on_dev_never_a_prs_check_and_never_a_workflow_that_does_not_deploy_dev() {
        let runs = |event: &str, branch: &str, conclusion: &str| serde_json::json!({ "workflow_runs": [{ "id": 7, "event": event, "head_branch": branch, "head_sha": "abc", "status": "completed", "conclusion": conclusion, "updated_at": iso(5) }] });
        for event in ["push", "workflow_dispatch", "schedule", "workflow_run", "repository_dispatch"] {
            assert_eq!(dev_runs(&runs(event, "dev", "success"), "dev").len(), 1, "{event}");
        }
        for (event, branch, conclusion) in [("pull_request", "dev", "success"), ("pull_request_target", "dev", "success"), ("push", "main", "success"), ("push", "dev", "failure"), ("workflow_dispatch", "dev", "cancelled")] {
            assert!(dev_runs(&runs(event, branch, conclusion), "dev").is_empty(), "{event} on {branch}, {conclusion}");
        }
        let running = serde_json::json!({ "workflow_runs": [{ "event": "push", "head_branch": "dev", "head_sha": "abc", "status": "in_progress", "conclusion": null }] });
        assert!(dev_runs(&running, "dev").is_empty());
        // Its deploy ran: no job that says deploy was skipped or failed; a deploy job named otherwise is not asked.
        let jobs = |list: Value| serde_json::json!({ "jobs": list });
        assert!(deploy_ran(&jobs(serde_json::json!([{ "name": "deploy", "conclusion": "success" }]))));
        assert!(deploy_ran(&jobs(serde_json::json!([{ "name": "Build and push images", "conclusion": "success" }]))));
        assert!(!deploy_ran(&jobs(serde_json::json!([{ "name": "test", "conclusion": "success" }, { "name": "Deploy to dev", "conclusion": "skipped" }]))));
        assert!(!deploy_ran(&jobs(serde_json::json!([{ "name": "deploy", "conclusion": "failure" }]))));
        assert!(!deploy_ran(&serde_json::json!({ "message": "Not Found" })), "jobs that can't be read");
        let ships = "on:\n  workflow_dispatch:\njobs:\n  deploy:\n    steps:\n      - run: ./deploy.sh dev\n";
        assert!(deploys_dev("Ship to dev", ".github/workflows/deploy.yml", ships), "its file is named deploy");
        assert!(deploys_dev("Deploy images", ".github/workflows/push-images.yml", ships), "its name says deploy");
        assert!(!deploys_dev("Overnight checks", ".github/workflows/overnight.yml", ships), "a smoke or a test that talks of deploys is none");
        assert!(!deploys_dev("Deploy", ".github/workflows/deploy.yml", "on:\n  workflow_dispatch:\n    inputs:\n      stage:\n        default: production\njobs:\n  deploy:\n    steps:\n      - run: ./deploy.sh\n"), "production when no input is given");
        assert!(!deploys_dev("Deploy", ".github/workflows/deploy.yml", "on:\n  push:\n    branches: [main]\njobs:\n  deploy:\n    steps:\n      - run: ./deploy.sh\n"), "main only");
    }
}
