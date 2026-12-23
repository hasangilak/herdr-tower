//! Who opened a PR, of the sessions here (`crate::prs::opener`): each
//! Claude session's transcript is read for the PRs it opened (`gh pr
//! create`, GitHub's API) and the branches it pushed (only what it grew by
//! since the last look), and its repo and branch. So are those of the helper
//! agents it started, which write their own. And the PRs sessions
//! opened that no turn's end showed (`Sweep`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use crate::hc;
use crate::prs::{Claimant, Creates, Pr, Prs};

#[derive(Default)]
pub struct Owners {
    /// Each transcript read so far: up to where, and what it opened.
    read: Mutex<HashMap<PathBuf, (u64, Creates)>>,
    /// Each checkout's GitHub repo (`owner/name`), once read.
    repos: Mutex<HashMap<String, Option<String>>>,
}

impl Owners {
    /// The GitHub repo of the checkout at `dir` (its `origin`), read once.
    pub fn repo_of(&self, dir: &str) -> Option<String> {
        let mut m = self.repos.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(dir.to_string()).or_insert_with(|| crate::prs::repo_at(Path::new(dir))).clone()
    }

    /// What the transcript at `path` opened and pushed, reading only what it grew by.
    fn created(&self, path: &Path) -> Option<Creates> {
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let (at, c) = read.entry(path.to_path_buf()).or_default();
        let mut f = std::fs::File::open(path).ok()?;
        if f.metadata().ok()?.len() < *at {
            (*at, *c) = (0, Creates::default());
        }
        f.seek(SeekFrom::Start(*at)).ok()?;
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = r.read_until(b'\n', &mut buf).ok()?;
            // A line still being written is read next time.
            if n == 0 || buf.last() != Some(&b'\n') {
                break;
            }
            *at += n as u64;
            c.line(&String::from_utf8_lossy(&buf));
        }
        Some(c.clone())
    }

    /// What the session whose transcript is at `path` opened and pushed: in
    /// it, or in those of the helper agents it started lately. 18 Dec: four
    /// PRs opened by a session's subagents were in no transcript the tower
    /// read, and had no chip, review or merge card for three days.
    fn opened(&self, path: &Path) -> Option<Creates> {
        let mut all = self.created(path)?;
        for helper in crate::calls::helpers(path, HELPERS_WITHIN) {
            if let Some(c) = self.created(&helper) {
                all.add(c);
            }
        }
        Some(all)
    }

    fn claimant(&self, address: &str, t: &Value, name: String, space: Option<String>) -> Claimant {
        let local_claude = hc::agent_app(t).as_deref() == Some("claude-code") && !address.contains('/');
        let created = if local_claude {
            t["foreground"]["pid"].as_u64().and_then(|p| crate::questions::transcript_path_of(p as u32)).and_then(|p| self.opened(&p))
        } else {
            None
        };
        let cwd = t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str()).unwrap_or("");
        let branch = (!cwd.is_empty() && !address.contains('/'))
            .then(|| std::process::Command::new("git").args(["-C", cwd, "branch", "--show-current"]).output().ok())
            .flatten()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|b| !b.is_empty());
        let repo = super::reviews::repo_of_terminal(t).map(|p| p.display().to_string());
        let working = matches!(hc::status(t), hc::SessionStatus::Working | hc::SessionStatus::Blocked);
        let (created, created_ms, pushed) = match created {
            Some(c) => (Some(c.made), c.made_ms, c.pushed),
            None => (None, BTreeMap::new(), BTreeMap::new()),
        };
        Claimant { address: address.into(), name, space, repo, branch, created, created_ms, pushed, working }
    }

    /// Who opened `pr`; `mentions`: the session that names it (empty: none).
    /// `only_it`: just whether that one's own `gh pr create` opened it.
    pub fn opener(&self, pr: &Pr, mentions: &str, only_it: bool) -> Option<Claimant> {
        let me = (pr.repo.clone(), pr.number);
        let first = (!mentions.is_empty())
            .then(|| hc::get(mentions))
            .flatten()
            .map(|t| self.claimant(mentions, &t, hc::spoken_name(&t), crate::spaces::space_of(&t)));
        if let Some(c) = &first
            && c.created.as_ref().is_some_and(|m| m.contains(&me))
        {
            return first;
        }
        if only_it {
            return None;
        }
        let others: Vec<Claimant> = self.everyone().into_iter().filter(|c| c.address != mentions).collect();
        crate::prs::opener(pr, first.as_ref(), &others).cloned()
    }

    /// Every session here, as far as who opened a PR goes.
    pub fn everyone(&self) -> Vec<Claimant> {
        crate::missions::scan(&|a| hc::get(a), &|_| None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| {
                let t = hc::get(&s.address)?;
                let space = Some(s.space.trim().to_string()).filter(|x| !x.is_empty());
                Some(self.claimant(&s.address, &t, s.name, space))
            })
            .collect()
    }
}

/// How often the sweep looks.
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Helper agents that wrote nothing for longer aren't read: a session may have hundreds.
const HELPERS_WITHIN: std::time::Duration = std::time::Duration::from_secs(3 * 24 * 60 * 60);

/// How far back a transcript's PRs and pushes count for the sweep.
const WITHIN_MS: u64 = 24 * 60 * 60_000;

/// PRs sessions in spaces opened that no turn's end showed the tower: those
/// their transcripts opened (GitHub's API while the turn goes on, an answer
/// no turn's end printed) and the open PRs of branches they pushed (opened
/// any other way: a web page, a tool the tower doesn't know). Each becomes
/// its session's, as one found at a turn's end does (its chip, its review,
/// its release line); one found while its session is in a turn is that
/// turn's to end on (`Prs::opened_mid_turn`).
#[derive(Default)]
pub struct Sweep {
    /// PRs looked at that GitHub didn't have open: not asked again.
    looked: HashSet<String>,
    /// When each repo's open PRs were last listed (unix ms).
    listed: HashMap<String, u64>,
}

impl Sweep {
    /// One look over the sessions here now (reviewers aside): the keys of the PRs it found.
    pub fn run(&mut self, owners: &Owners, prs: &Prs) -> Vec<String> {
        let sessions: Vec<Claimant> = owners.everyone().into_iter().filter(|c| !super::reviews::is_reviewer(&c.address)).collect();
        self.find(&sessions, prs, crate::history::now_ms(), &|dir| owners.repo_of(dir))
    }

    /// One look over `sessions`; `repo_of`: a checkout's GitHub repo.
    /// (While no new PR is taken in, none: looked at now, one would count as looked at.)
    pub fn find(&mut self, sessions: &[Claimant], prs: &Prs, now: u64, repo_of: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
        if prs.shut().is_some() {
            return vec![];
        }
        let all = prs.list();
        let known: HashSet<String> = all.iter().map(Pr::key).collect();
        let recent = |at: u64| at > 0 && now.saturating_sub(at) <= WITHIN_MS;
        let mut found: Vec<((String, u64), &Claimant)> = vec![];
        fn add<'a>(found: &mut Vec<((String, u64), &'a Claimant)>, pr: (String, u64), c: &'a Claimant) {
            if !found.iter().any(|(p, _)| *p == pr) {
                found.push((pr, c));
            }
        }
        // Branches pushed lately that no PR the tower knows came from, by repo: (branch, when, who).
        let mut wanted: BTreeMap<String, Vec<(&str, u64, &Claimant)>> = BTreeMap::new();
        for c in sessions.iter().filter(|c| c.space.as_deref().is_some_and(|s| !s.trim().is_empty())) {
            for (repo, n) in c.created.iter().flatten() {
                let k = crate::prs::key(repo, *n);
                if !known.contains(&k) && !self.looked.contains(&k) && recent(c.created_ms.get(&k).copied().unwrap_or(0)) {
                    add(&mut found, (repo.clone(), *n), c);
                }
            }
            let pushed: Vec<(&String, u64)> = c.pushed.iter().map(|(b, at)| (b, *at)).filter(|(b, at)| recent(*at) && !crate::prs::is_base_branch(b)).collect();
            if pushed.is_empty() {
                continue;
            }
            let Some(repo) = c.repo.as_deref().and_then(repo_of) else { continue };
            for (b, at) in pushed {
                // A PR the tower knows came from it: open, or found since that push.
                let covered = all.iter().any(|p| p.repo.eq_ignore_ascii_case(&repo) && p.head == *b && (p.open() || p.found_ms + 10 * 60_000 >= at));
                if !covered {
                    wanted.entry(repo.clone()).or_default().push((b.as_str(), at, c));
                }
            }
        }
        for (repo, branches) in &wanted {
            // Pushed within the hour: listed every two minutes; else every quarter of an hour.
            let newest = branches.iter().map(|(_, at, _)| *at).max().unwrap_or(0);
            let every = if now.saturating_sub(newest) < 60 * 60_000 { 2 * 60_000 } else { 15 * 60_000 };
            if self.listed.get(repo).is_some_and(|t| now.saturating_sub(*t) < every) {
                continue;
            }
            self.listed.insert(repo.clone(), now);
            let heads = match crate::prs::open_heads(prs.gh(), repo) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("[prs] {repo}: its open PRs couldn't be listed ({e:#})");
                    continue;
                }
            };
            for (n, head) in heads {
                // The one that pushed it last.
                if let Some((_, _, c)) = branches.iter().filter(|(b, _, _)| *b == head).max_by_key(|(_, at, _)| *at)
                    && !known.contains(&crate::prs::key(repo, n))
                {
                    add(&mut found, (repo.clone(), n), c);
                }
            }
        }
        let mut keys = vec![];
        for ((repo, n), c) in found {
            let k = crate::prs::key(&repo, n);
            // Its turn ended already: on it, as a turn's end that named it would be.
            if prs.found(&[(repo.clone(), n)], &c.address, &c.name, c.space.as_deref(), !c.working).is_empty() {
                self.looked.insert(k);
                continue;
            }
            if c.working {
                prs.opened_mid_turn(&c.address, &[(repo, n)]);
            }
            eprintln!("[prs] {k}: opened by {} ({}) where no turn's end showed it; found by the sweep", c.address, c.name);
            keys.push(k);
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::Sweep;
    use crate::prs::tests::{calls, fake_gh};
    use crate::prs::{Claimant, Prs};

    const MIN: u64 = 60_000;

    /// `gh pr view N` answers an open PR (or `state`) of `o/app` from `head` into dev.
    fn serve(gh: &std::path::Path, n: u64, head: &str, state: &str) {
        let v = json!({
            "number": n, "title": format!("PR {n}"), "url": format!("https://github.com/o/app/pull/{n}"), "state": state, "isDraft": false,
            "mergeable": "MERGEABLE", "baseRefName": "dev", "headRefName": head, "headRefOid": format!("sha{n}"), "statusCheckRollup": [],
        });
        std::fs::write(gh.with_file_name(format!("pr-{n}.json")), v.to_string()).unwrap();
    }

    /// 11 Dec: a backend session's `gh pr create` timed out, so it opened
    /// its two PRs through GitHub's REST API, mid-turn, from two branches it
    /// had just pushed; the tower never saw them (no chip, no review, no
    /// release line). The sweep finds both: the one its transcript opened,
    /// and the one from a branch it pushed (as a PR opened on a web page
    /// would be), each its session's, in its space; its turn's end is on
    /// them. Not a fork's PR, nor one from a branch nobody here pushed, nor
    /// a session in no space; a merged one its transcript opened is asked
    /// of GitHub once; a repo's PRs are listed again only after a while.
    #[test]
    fn the_sweep_finds_prs_a_session_opened_where_no_turns_end_showed_them() {
        let gh = fake_gh("sweep");
        serve(&gh, 41, "feat/titles", "OPEN");
        serve(&gh, 42, "feat/note", "OPEN");
        serve(&gh, 47, "feat/old", "MERGED");
        let list = json!([
            {"number": 41, "headRefName": "feat/titles", "isCrossRepository": false},
            {"number": 42, "headRefName": "feat/note", "isCrossRepository": false},
            {"number": 45, "headRefName": "someone/else", "isCrossRepository": false},
            {"number": 46, "headRefName": "feat/note", "isCrossRepository": true},
        ]);
        std::fs::write(gh.with_file_name("list.json"), list.to_string()).unwrap();
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let now = 10_000 * MIN;
        let pushed = |b: &[(&str, u64)]| b.iter().map(|(b, at)| (b.to_string(), *at)).collect::<BTreeMap<_, _>>();
        let backend = Claimant {
            address: "t3".into(),
            name: "api".into(),
            space: Some("ctx".into()),
            repo: Some("/w/app".into()),
            branch: Some("ctx/app".into()),
            created: Some(vec![("o/app".into(), 41), ("o/app".into(), 47)]),
            created_ms: [("o/app#41".to_string(), now - 5 * MIN), ("o/app#47".to_string(), now - 50 * MIN)].into(),
            pushed: pushed(&[("feat/titles", now - 6 * MIN), ("feat/note", now - 6 * MIN), ("feat/gone", now - 3 * 24 * 60 * MIN), ("dev", now - MIN)]),
            working: true,
        };
        let loose = Claimant { address: "t8".into(), repo: Some("/w/app".into()), created: Some(vec![]), pushed: pushed(&[("someone/else", now - MIN)]), ..Default::default() };
        let mut sweep = Sweep::default();
        let found = sweep.find(&[backend.clone(), loose.clone()], &prs, now, &|_| Some("o/app".into()));
        assert_eq!(found, ["o/app#41", "o/app#42"]);
        for k in &found {
            let p = prs.get(k).unwrap();
            assert_eq!((p.session.as_str(), p.name.as_str(), p.space.as_deref(), p.waiting), ("t3", "api", Some("ctx"), false), "{k}: its turn goes on");
        }
        assert!(prs.get("o/app#45").is_none() && prs.get("o/app#46").is_none() && prs.get("o/app#47").is_none());
        assert_eq!(prs.take_mid_turn("t3"), [("o/app".to_string(), 41), ("o/app".to_string(), 42)], "its turn's end is on them");
        // Again a minute on: nothing new, no list asked, the merged one not asked again.
        let before = calls(&gh);
        assert!(sweep.find(&[backend.clone(), loose.clone()], &prs, now + MIN, &|_| Some("o/app".into())).is_empty());
        assert_eq!(calls(&gh), before, "nothing asked of GitHub");
        assert_eq!(calls(&gh).matches("pr list").count(), 1);
        assert_eq!(calls(&gh).matches("pr view 47").count(), 1);
        // A session whose turn had ended when its PR was found: waiting for the user's merge, as at that end.
        serve(&gh, 48, "feat/later", "OPEN");
        std::fs::write(gh.with_file_name("list.json"), json!([{"number": 48, "headRefName": "feat/later"}]).to_string()).unwrap();
        let idle = Claimant { pushed: pushed(&[("feat/later", now + 2 * MIN)]), created: Some(vec![]), created_ms: BTreeMap::new(), working: false, ..backend };
        assert_eq!(sweep.find(&[idle], &prs, now + 3 * MIN, &|_| Some("o/app".into())), ["o/app#48"]);
        assert!(prs.get("o/app#48").unwrap().waiting);
        assert!(prs.take_mid_turn("t3").is_empty());
    }

    /// 18 Dec: a session had its subagents open four PRs. Their transcripts
    /// are their own, beside the session's, and nobody read them.
    #[test]
    fn a_pr_a_sessions_helper_agent_opened_is_the_sessions() {
        let dir = std::env::temp_dir().join(format!("tower-owners-helper-{}", std::process::id()));
        let deep = dir.join("s1/subagents/workflows/w1");
        std::fs::create_dir_all(&deep).unwrap();
        let ran = |id: &str, cmd: &str, out: &str, at: &str| {
            let call = json!({"type": "assistant", "timestamp": at, "message": {"content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": cmd}}]}});
            let got = json!({"type": "user", "timestamp": at, "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": out}]}});
            format!("{call}\n{got}\n")
        };
        let own = dir.join("s1.jsonl");
        std::fs::write(&own, ran("a1", "gh pr create --base dev --title One", "https://github.com/o/app/pull/61", "2026-12-18T10:00:00.000Z")).unwrap();
        let helper = dir.join("s1/subagents/agent-1.jsonl");
        std::fs::write(&helper, ran("b1", "git push -u origin feat/two && gh pr create --base dev --title Two", "https://github.com/o/app/pull/62", "2026-12-18T10:05:00.000Z")).unwrap();
        std::fs::write(deep.join("agent-2.jsonl"), ran("c1", "gh pr create --base dev --title Three", "https://github.com/o/app/pull/63", "2026-12-18T10:06:00.000Z")).unwrap();
        // Another session's helper: not this one's.
        std::fs::create_dir_all(dir.join("s2/subagents")).unwrap();
        std::fs::write(dir.join("s2/subagents/agent-3.jsonl"), ran("d1", "gh pr create --title Four", "https://github.com/o/app/pull/64", "2026-12-18T10:07:00.000Z")).unwrap();
        let o = super::Owners::default();
        let numbers = |c: &crate::prs::Creates| {
            let mut n: Vec<u64> = c.made.iter().map(|(_, n)| *n).collect();
            n.sort();
            n
        };
        let c = o.opened(&own).unwrap();
        assert_eq!(numbers(&c), [61, 62, 63]);
        assert!(c.made_ms["o/app#62"] > c.made_ms["o/app#61"] && c.pushed.contains_key("feat/two"), "{c:?}");
        // One it opens later is found by the next look, the others once.
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&helper).unwrap().write_all(ran("b2", "gh pr create --title Five", "https://github.com/o/app/pull/65", "2026-12-18T11:00:00.000Z").as_bytes()).unwrap();
        assert_eq!(numbers(&o.opened(&own).unwrap()), [61, 62, 63, 65]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `tower pr track`: the session given (else the caller), its name and
    /// space (unless one is given), the PR's review as it begins.
    #[test]
    fn a_pr_tracked_by_hand_is_said_with_its_session_space_and_review() {
        let gh = fake_gh("track-request");
        serve(&gh, 41, "feat/titles", "OPEN");
        let prs = Prs::at(gh.with_file_name("prs.json"), gh.clone());
        let terminal = |a: &str| (a == "t3").then(|| json!({"address": "t3", "name": "ctx-api", "labels": {"where": "ctx / ctx-api"}}));
        let opening = |_: &crate::prs::Pr| Some(("reviewing".to_string(), String::new(), String::new()));
        let v = super::super::track_request(&prs, "o/app#41", Some("t3"), None, None, &terminal, &opening).unwrap();
        assert_eq!((v["how"].as_str(), v["session"].as_str(), v["space"].as_str(), v["waiting"].as_bool()), (Some("tracked"), Some("t3"), Some("ctx"), Some(true)));
        let line = v["line"].as_str().unwrap();
        assert!(line.contains("in ctx") && line.contains("its reviewer is opening") && line.contains("merge card follows"), "{line}");
        // The caller's when no session is given; refused with none, or an unknown one.
        let v = super::super::track_request(&prs, "https://github.com/o/app/pull/41", None, Some("other"), Some("t3"), &terminal, &opening).unwrap();
        assert_eq!((v["how"].as_str(), v["space"].as_str()), (Some("moved"), Some("other")));
        let e = super::super::track_request(&prs, "o/app#41", None, None, None, &terminal, &opening).unwrap_err().to_string();
        assert!(e.contains("--session"), "{e}");
        let e = super::super::track_request(&prs, "o/app#41", Some("t99"), None, None, &terminal, &opening).unwrap_err().to_string();
        assert!(e.contains("no session t99"), "{e}");
        // One its session merged before the tower saw it: on the release track, no review.
        serve(&gh, 47, "feat/old", "MERGED");
        let v = super::super::track_request(&prs, "o/app#47", Some("t3"), None, None, &terminal, &|_| None).unwrap();
        let line = v["line"].as_str().unwrap();
        assert_eq!(v["how"].as_str(), Some("recorded"));
        assert!(line.contains("release track only") && line.contains("no review: it is merged") && !line.contains("merge card"), "{line}");
    }

    /// What a real transcript opened and pushed, read as the daemon reads it (read only):
    /// `HERDER_TOWER_TRANSCRIPT=<path.jsonl> cargo test creates_on_a_live_transcript -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn creates_on_a_live_transcript() {
        let Some(path) = std::env::var_os("HERDER_TOWER_TRANSCRIPT") else { return };
        let c = super::Owners::default().opened(std::path::Path::new(&path)).unwrap();
        for (repo, n) in &c.made {
            println!("opened {repo}#{n} at {:?}", c.made_ms.get(&crate::prs::key(repo, *n)));
        }
        for (b, at) in &c.pushed {
            println!("pushed {b} at {at}");
        }
    }

    /// What the sweep would find now, on a copy of the real `prs.json` and
    /// the sessions here (it asks GitHub, and writes only the copy):
    /// `HERDER_TOWER_GH=$(which gh) HERDER_TOWER_PRS_COPY=<copy> cargo test sweep_on_a_live_copy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn sweep_on_a_live_copy() {
        let Some(copy) = std::env::var_os("HERDER_TOWER_PRS_COPY") else { return };
        let prs = Prs::at(copy.into(), crate::prs::gh_bin());
        let owners = super::Owners::default();
        let sessions = owners.everyone();
        let now = crate::history::now_ms();
        for k in Sweep::default().find(&sessions, &prs, now, &|d| owners.repo_of(d)) {
            let p = prs.get(&k).unwrap();
            println!("found {k}: {} ({}) in {:?}, waiting {}, from {}", p.session, p.name, p.space, p.waiting, p.head);
        }
    }

    /// Which known PRs the daemon's start would move, on a copy of the real
    /// `prs.json` and the sessions here now (read only):
    /// `HERDER_TOWER_PRS_COPY=<copy> cargo test owners_on_a_live_copy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn owners_on_a_live_copy() {
        let Some(copy) = std::env::var_os("HERDER_TOWER_PRS_COPY") else { return };
        let prs = crate::prs::Prs::at(copy.into(), "/nonexistent/gh".into());
        let all = super::Owners::default().everyone();
        for c in &all {
            println!("{} ({}) {:?} {:?} opened {:?}", c.address, c.name, c.repo, c.branch, c.created.as_ref().map(|m| m.len()));
        }
        for k in prs.reown(&all) {
            let p = prs.get(&k).unwrap();
            println!("moved {k} ({}) to {} ({})", p.state, p.session, p.name);
        }
    }

    /// While no new PR is taken in, the sweep leaves them for its next look: none counts as looked at.
    #[test]
    fn the_sweep_waits_while_no_pr_is_taken_in() {
        let gh = fake_gh("sweep-shut");
        serve(&gh, 41, "feat/titles", "OPEN");
        let now = 10_000 * MIN;
        let c = Claimant { address: "t3".into(), name: "api".into(), space: Some("ctx".into()), created: Some(vec![("o/app".into(), 41)]), created_ms: [("o/app#41".to_string(), now - MIN)].into(), ..Default::default() };
        let file = gh.with_file_name("prs.json");
        std::fs::write(&file, "{\"prs\": [").unwrap();
        let prs = Prs::at(file.clone(), gh.clone());
        let mut sweep = Sweep::default();
        assert!(sweep.find(std::slice::from_ref(&c), &prs, now, &|_| None).is_empty());
        assert!(calls(&gh).is_empty() && sweep.looked.is_empty());
        std::fs::write(&file, "{}").unwrap();
        assert!(prs.read_again());
        assert_eq!(sweep.find(&[c], &prs, now + MIN, &|_| None), ["o/app#41"]);
    }
}
