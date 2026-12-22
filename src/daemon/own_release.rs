//! `tower releases would <pr>`: whether a release could go to prod by itself
//! (`crate::own_release`), from GitHub, the tower's record and prod as they
//! are at that moment.
//!
//! It only reads. Of GitHub it asks nothing but lists and views (a test
//! keeps it so), it writes no file, and the two commands it runs are the
//! ones the user wrote into config.toml to read prod with.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::releases::Github;
use crate::own_release::{self, Facts, Health, Prod, Reads};
use crate::prs::Pr;
use crate::releases::Git;
use crate::to_prod::{self, GoesOut};

/// How long a command that reads prod may take.
const READ_FOR: Duration = Duration::from_secs(30);

/// Prod as the commands in config.toml read it.
pub struct Commands {
    pub reads: Reads,
    pub wait: Duration,
}

impl Commands {
    pub fn new(reads: Reads) -> Commands {
        Commands { reads, wait: READ_FOR }
    }

    /// What `command` prints, one word; None: there is none, it failed, or it took too long.
    fn word(&self, command: &str, flag: &str) -> Option<String> {
        if command.trim().is_empty() {
            return None;
        }
        // (Its own group: what it started ends with it.)
        use std::os::unix::process::CommandExt;
        let mut child = Command::new("sh").arg("-c").arg(command).env("FLAG", flag).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0).spawn().ok()?;
        let group = child.id() as i32;
        let mut out = child.stdout.take()?;
        // Read beside the wait: a command that says a lot doesn't stand still on a full pipe.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut said = String::new();
            let ok = out.by_ref().take(10_000).read_to_string(&mut said).is_ok();
            let _ = tx.send(ok.then_some(said));
        });
        let until = Instant::now() + self.wait;
        let said = rx.recv_timeout(self.wait).ok().flatten();
        let done = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if said.is_some() && Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => break false,
            }
        };
        if !done {
            unsafe { libc::kill(-group, libc::SIGKILL) };
            let _ = child.wait();
            return None;
        }
        let said = said?;
        let mut words = said.split_whitespace();
        // One word and nothing else: a page of an error isn't an answer.
        words.next().filter(|_| words.next().is_none()).map(String::from)
    }
}

impl Prod for Commands {
    fn errors(&self) -> Option<u64> {
        self.word(&self.reads.errors, "")?.parse().ok()
    }

    fn flag(&self, name: &str) -> Option<bool> {
        match self.word(&self.reads.flags, name)?.as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        }
    }
}

/// How dev is at the commit `head`: its own checks, all of them, as GitHub shows them.
fn health(seen: Result<crate::dev_health::Seen>, held: Option<String>, head: &str) -> Health {
    if let Some(why) = held {
        return Health::Broken(why);
    }
    let Ok(seen) = seen else { return Health::Unknown };
    let failing = seen.failing(&[]);
    if !failing.is_empty() {
        return Health::Broken(failing.iter().map(|f| format!("{} fails", f.check)).collect::<Vec<_>>().join(", "));
    }
    if seen.verdicts.iter().any(|v| v.ok && v.sha == head) { Health::Works } else { Health::Unknown }
}

/// The answer on the release `text` names, `all` being the tower's record.
/// `held`: why its dev is held, by what broke it. `wait`: the user's word to
/// wait with deploys that covers a space or that repo.
pub fn would(github: &Github, all: &[Pr], text: &str, prod: &dyn Fn(&str) -> Commands, held: &dyn Fn(&str, &str) -> Option<String>, wait: &dyn Fn(Option<&str>, &str) -> Option<String>, now: u64) -> Result<Value> {
    let known = to_prod::named(all, text)?;
    // As GitHub has it now: what the record says of its checks and its head may be minutes old.
    let mut pr = known.clone();
    match crate::prs::fetch(github.gh(), &pr.repo, pr.number) {
        Ok(v) => crate::prs::apply_gh(&mut pr, &v),
        Err(e) => bail!("GitHub couldn't say how {} stands now: {e:#}", pr.key()),
    }
    let (repo, dev) = (pr.repo.clone(), pr.head.clone());
    // (First: which commits dev pointed at is in its answer.)
    let ships = github.ships(&repo, &dev, &pr.base);
    let out = github.goes_out(&pr, all, now);
    let on_dev = github.deployed(&repo, &dev).and_then(|d| github.contains(&repo, &pr.head_sha, &d.sha));
    let dev_is = health(super::dev_watch::look(github.gh(), &repo, &dev), held(&repo, &dev), &pr.head_sha);
    // Said of the release's space, of a space with a change in it, or of the repo.
    let none = GoesOut::default();
    let of = out.as_ref().unwrap_or(&none);
    let spaces = of.changes.iter().filter_map(|c| all.iter().find(|p| p.repo == repo && c.number > 0 && p.number == c.number)?.space.as_deref());
    let wait = std::iter::once(pr.space.as_deref()).chain(spaces.map(Some)).find_map(|s| wait(s, &repo));
    let prod = prod(&repo);
    let a = own_release::answer(&Facts { pr: &pr, out: out.clone(), all, ships: ships.clone(), on_dev, dev: dev_is, wait, prod: &prod });
    Ok(json!({
        "pr": pr.key(),
        "title": pr.title,
        "head": pr.head_sha,
        "would_go": a.goes(),
        "answer": a.words(),
        "more": a.more(),
        "yours": a.yours,
        "waits": a.waits,
        "ships": ships.ok(),
        "to_say": own_release::how(&pr, of),
        "note": NOTE,
    }))
}

/// Under every answer.
pub const NOTE: &str = "Nothing is released by itself: this only says what the tower would do. The merge is yours, on its card.";

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::releases::tests::{answer, deploys_gh};
    use super::*;
    use crate::own_release::tests::{changes, release};
    use crate::to_prod::tests::page;

    const API: &str = "repos/o/shop";

    fn reads(errors: &str, flags: &str) -> Commands {
        Commands { reads: Reads { errors: errors.into(), flags: flags.into() }, wait: Duration::from_secs(5) }
    }

    /// GitHub with an open release (#9, dev into main, with the merges of #1
    /// and #2), the release before it (#8) that a workflow took to prod, and
    /// a dev that runs the head and works.
    fn github(name: &str) -> PathBuf {
        let gh = deploys_gh(name, Path::new("/nonexistent"));
        let view = json!({ "number": 9, "title": "release", "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "baseRefName": "main", "headRefName": "dev", "headRefOid": "m2",
                           "statusCheckRollup": [{ "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS" }] });
        std::fs::write(gh.with_file_name("view-9.json"), view.to_string()).unwrap();
        let last = json!([{ "number": 8, "title": "release", "headRefName": "dev", "baseRefName": "main", "headRefOid": "m0", "state": "MERGED", "mergedAt": "2026-12-20T10:00:00Z", "mergeCommit": { "oid": "p8" } }]);
        std::fs::write(gh.with_file_name("list-o_shop.json"), last.to_string()).unwrap();
        // What goes out: the merges of #1 and #2.
        answer(&gh, &format!("{API}/compare/main...m2?per_page=100&page=1"), page(2, &[("m1", &["prod0"], "one (#1)", "me"), ("m2", &["m1"], "two (#2)", "me")]));
        for n in [1, 2] {
            answer(&gh, &format!("{API}/commits/m{n}/pulls?per_page=100"), json!([{ "number": n, "merged_at": "2026-12-21T10:00:00Z", "merge_commit_sha": format!("m{n}"), "title": format!("change {n}"), "user": { "login": "me" }, "base": { "ref": "dev" } }]));
        }
        answer(&gh, "user", json!({ "login": "me" }));
        // How the last one got to prod: a push to main started a workflow whose deploy job ran.
        answer(&gh, &format!("{API}/deployments?sha=p8&per_page=20"), "[]");
        answer(&gh, &format!("{API}/actions/runs?head_sha=p8&branch=main&event=push&per_page=50"), json!({ "workflow_runs": [run()] }));
        answer(&gh, &format!("{API}/actions/runs/70/jobs?per_page=100"), json!({ "jobs": [{ "name": "deploy", "conclusion": "success" }] }));
        // Dev: a deployment of the head, and its own run there passed.
        answer(&gh, &format!("{API}/deployments?per_page=50"), json!([{ "id": 7, "sha": "m2", "ref": "dev", "environment": "dev" }]));
        answer(&gh, &format!("{API}/deployments/7/statuses?per_page=1"), json!([{ "state": "success", "created_at": "2026-12-21T10:10:00Z" }]));
        answer(&gh, &format!("{API}/actions/workflows?per_page=100"), json!({ "workflows": [] }));
        answer(&gh, "graphql", json!({ "data": { "repository": { "ref": { "target": { "history": { "nodes": [{ "oid": "m2", "parents": { "nodes": [] }, "statusCheckRollup": null }] } } } } } }));
        dev_run(&gh, "success");
        gh
    }

    /// The run that took #8 to prod.
    fn run() -> Value {
        json!({ "id": 70, "name": "Deploy", "path": ".github/workflows/deploy.yml", "event": "push", "head_branch": "main", "head_sha": "p8", "status": "completed", "conclusion": "success", "created_at": "2026-12-20T10:01:00Z" })
    }

    fn dev_run(gh: &Path, conclusion: &str) {
        answer(gh, &format!("{API}/actions/runs?per_page=60&branch=dev&exclude_pull_requests=true"), json!({ "workflow_runs": [
            { "name": "Nightly tests", "path": ".github/workflows/tests.yml", "event": "push", "head_branch": "dev", "head_sha": "m2", "status": "completed", "conclusion": conclusion, "updated_at": "2026-12-21T10:20:00Z", "html_url": "u" }
        ] }));
        answer(gh, &format!("{API}/actions/workflows/0/runs?status=success&per_page=1&branch=dev&exclude_pull_requests=true"), json!({ "workflow_runs": [] }));
    }

    fn all() -> Vec<Pr> {
        // (The record is older than GitHub's word: a check that still ran.)
        let mut r = release();
        (r.checks, r.mergeable) = (crate::prs::Checks { state: "pending".into(), ..Default::default() }, "unknown".into());
        [changes(), vec![r]].concat()
    }

    fn ask(gh: &Path, all: &[Pr], held: Option<&str>, wait: Option<(&str, &str)>) -> Result<Value> {
        let prod = |repo: &str| if repo == "o/shop" { reads("echo 3", "test \"$FLAG\" = new_cart && echo off") } else { reads("", "") };
        would(&Github::new(gh.into(), None), all, "o/shop#9", &prod, &|_, _| held.map(String::from), &|space, repo| wait.filter(|(s, _)| space == Some(*s) || repo == *s).map(|(_, w)| w.to_string()), 1)
    }

    /// Everything read from GitHub, the record and prod: it would go. And reading is all that was done.
    #[test]
    fn a_release_is_judged_and_nothing_is_done() {
        let gh = github("own-would");
        let there = |gh: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(gh.parent().unwrap()).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n != "calls.log").collect();
            names.sort();
            names
        };
        let before = there(&gh);
        let v = ask(&gh, &all(), None, None).unwrap();
        assert_eq!((v["would_go"].as_bool(), v["answer"].as_str()), (Some(true), Some("It would go by itself.")), "{v:#}");
        assert_eq!((v["ships"].as_str(), v["to_say"].as_str(), v["note"].as_str()), (Some("Deploy deployed the merge of #8"), Some(""), Some(NOTE)));
        let calls = crate::prs::tests::calls(&gh);
        assert!(calls.lines().count() > 8, "{calls}");
        for call in calls.lines() {
            let words: Vec<&str> = call.split_whitespace().collect();
            let list = matches!(words[..2], ["pr", "view" | "list"]);
            // (A path asked for with nothing sent is a GET; the one query is no mutation.)
            let sends = words.iter().any(|w| ["-X", "--method", "-F", "--field", "--raw-field", "--input"].iter().any(|s| w.starts_with(s)));
            let path = words[0] == "api" && !sends && if words[1] == "graphql" { call.contains("query=query(") && !call.contains("mutation") } else { !words.contains(&"-f") };
            assert!(list || path, "only lists and views: {call}");
        }
        assert_eq!(there(&gh), before, "no file is written");
    }

    /// What `would` reads for the rules (`own_release::answer`), one thing changed at a time.
    #[test]
    fn what_github_the_record_and_prod_say_reaches_the_answer() {
        let first = |gh: &Path, all: &[Pr], held: Option<&str>, wait: Option<(&str, &str)>| ask(gh, all, held, wait).unwrap()["answer"].as_str().unwrap().to_string();
        let gh = github("own-reads");
        // The user's word on the repo, on the release's space, and on the space of a change in it.
        let mut spaces = all();
        (spaces[0].space, spaces[2].space) = (Some("cart".into()), Some("shipping".into()));
        for on in ["o/shop", "cart", "shipping"] {
            assert_eq!(first(&gh, &spaces, None, Some((on, "you said to wait with deploys"))), "It stays yours, because you said to wait with deploys.", "{on}");
        }
        assert_eq!(first(&gh, &spaces, None, Some(("another", "wait"))), "It would go by itself.");
        assert_eq!(first(&gh, &all(), Some("dev has been held since #7 went in"), None), "It would go by itself once dev works again (dev has been held since #7 went in).");
        // Dev's own run at the head: it fails, or there is none.
        dev_run(&gh, "failure");
        assert_eq!(first(&gh, &all(), None, None), "It would go by itself once dev works again (Nightly tests fails).");
        dev_run(&gh, "cancelled");
        assert!(first(&gh, &all(), None, None).contains("saw no check of dev's own"));
        // It passed at the commit before.
        let path = format!("{API}/actions/runs?per_page=60&branch=dev&exclude_pull_requests=true");
        answer(&gh, &path, json!({ "workflow_runs": [{ "name": "Tests", "path": "t.yml", "event": "push", "head_branch": "dev", "head_sha": "m1", "status": "completed", "conclusion": "success", "updated_at": "2026-12-21T10:20:00Z" }] }));
        assert!(first(&gh, &all(), None, None).contains("saw no check of dev's own"));
        std::fs::remove_file(gh.with_file_name("api").join("graphql")).unwrap();
        assert!(first(&gh, &all(), None, None).contains("saw no check of dev's own"), "GitHub doesn't answer");
        // Dev runs an older commit, then nothing can be seen of its deploys.
        let gh = github("own-reads-dev");
        answer(&gh, &format!("{API}/deployments?per_page=50"), json!([{ "id": 7, "sha": "m1", "ref": "dev", "environment": "dev" }]));
        answer(&gh, &format!("{API}/compare/m2...m1"), json!({ "status": "behind" }));
        assert_eq!(first(&gh, &all(), None, None), "It would go by itself once dev runs this very commit.");
        answer(&gh, &format!("{API}/deployments?per_page=50"), "[]");
        assert!(first(&gh, &all(), None, None).contains("can't see whether dev runs this very commit"));
        // A push since the record was read: what was said of the older commit counts for nothing.
        let gh = github("own-reads-push");
        let view = std::fs::read_to_string(gh.with_file_name("view-9.json")).unwrap().replace("\"m2\"", "\"m3\"");
        std::fs::write(gh.with_file_name("view-9.json"), view).unwrap();
        assert!(first(&gh, &all(), None, None).starts_with("It stays yours, because what goes out with it couldn't be read"));
        // GitHub says nothing of the release itself: there is no answer at all.
        std::fs::remove_file(gh.with_file_name("view-9.json")).unwrap();
        assert!(ask(&gh, &all(), None, None).unwrap_err().to_string().contains("GitHub couldn't say how o/shop#9 stands now"));
        // How prod is read is said by repo, the other one's isn't taken.
        let gh = github("own-reads-prod");
        let none = would(&Github::new(gh.clone(), None), &all(), "o/shop#9", &|_| reads("", ""), &|_, _| None, &|_, _| None, 1).unwrap();
        assert!(none["answer"].as_str().unwrap().contains("behind the flag new_cart, and the tower can't read whether that is off on prod"), "{none:#}");
        assert!(none["more"][0].as_str().unwrap().contains("can't read prod's errors"), "{none:#}");
    }

    /// How a repo gets to prod is taken from its last release, as GitHub shows it.
    #[test]
    fn only_a_release_that_was_deployed_by_its_merge_shows_the_way() {
        let gh = github("own-ships");
        let ships = || Github::new(gh.clone(), None).ships("o/shop", "dev", "main");
        assert_eq!(ships().as_deref(), Ok("Deploy deployed the merge of #8"));
        let none = Err("GitHub shows no deploy that the merge of the last release (#8) started".to_string());
        let runs = |r: Value| answer(&gh, &format!("{API}/actions/runs?head_sha=p8&branch=main&event=push&per_page=50"), json!({ "workflow_runs": [r] }));
        for (key, other) in [("conclusion", "failure"), ("event", "workflow_dispatch"), ("head_branch", "dev"), ("head_sha", "p7"), ("name", "Tests"), ("created_at", "2026-12-20T12:00:00Z"), ("created_at", "2026-12-20T09:00:00Z")] {
            let mut r = run();
            r[key] = json!(other);
            if key == "name" {
                r["path"] = json!(".github/workflows/tests.yml");
            }
            runs(r);
            assert_eq!(ships(), none, "{key}: {other}");
        }
        runs(run());
        let jobs = |list: &[(&str, &str)]| answer(&gh, &format!("{API}/actions/runs/70/jobs?per_page=100"), json!({ "jobs": list.iter().map(|(n, c)| json!({ "name": n, "conclusion": c })).collect::<Vec<_>>() }));
        for list in [&[("deploy", "skipped")][..], &[("deploy", "failure")], &[("test", "success"), ("Deploy to prod", "skipped")], &[("test", "success"), ("images", "skipped")], &[("images", "failure")], &[]] {
            jobs(list);
            assert_eq!(ships(), none, "{list:?}");
        }
        // No job of the deploy workflow is called so, and all of them passed; or its deploy did, whatever else was skipped.
        for list in [&[("Build and push images", "success")][..], &[("deploy", "success"), ("notify", "skipped")]] {
            jobs(list);
            assert_eq!(ships().as_deref(), Ok("Deploy deployed the merge of #8"), "{list:?}");
        }
        jobs(&[("deploy", "skipped")]);
        // Its host's own deployment of that commit to production.
        let deployed = |env: &str, at: &str, state: &str| {
            answer(&gh, &format!("{API}/deployments?sha=p8&per_page=20"), json!([{ "id": 5, "sha": "p8", "environment": env, "created_at": at }]));
            answer(&gh, &format!("{API}/deployments/5/statuses?per_page=1"), json!([{ "state": state }]));
        };
        for (env, at, state) in [("Production", "2026-12-20T10:01:00Z", "failure"), ("Preview", "2026-12-20T10:01:00Z", "success"), ("Production", "2026-12-20T14:00:00Z", "success")] {
            deployed(env, at, state);
            assert_eq!(ships(), none, "{env} {at} {state}");
        }
        deployed("Production", "2026-12-20T10:01:00Z", "success");
        assert_eq!(ships().as_deref(), Ok("the merge of #8 was deployed to Production"));
        // No release before this one, or one of other branches, or one that was closed.
        let one = |head: &str, base: &str, state: &str| json!([{ "number": 8, "title": "x", "headRefName": head, "baseRefName": base, "headRefOid": "m0", "state": state, "mergedAt": "2026-12-20T10:00:00Z", "mergeCommit": { "oid": "p8" } }]);
        let list = |name: &str, v: Value| std::fs::write(gh.with_file_name(name), v.to_string()).unwrap();
        for v in [json!([]), one("hotfix", "main", "MERGED"), one("develop", "main", "MERGED"), one("dev", "production", "MERGED"), one("dev", "main", "CLOSED")] {
            list("list-o_shop.json", v.clone());
            assert_eq!(ships(), Err("GitHub shows no earlier release from dev into main".into()), "{v}");
        }
        // It is older than the repo's latest PRs: asked for by its branches.
        list("merged-o_shop.json", one("dev", "main", "MERGED"));
        std::fs::write(gh.with_file_name("view-8.json"), json!({ "mergeCommit": { "oid": "p8" }, "mergedAt": "2026-12-20T10:00:00Z" }).to_string()).unwrap();
        assert_eq!(ships().as_deref(), Ok("the merge of #8 was deployed to Production"));
    }

    /// What GitHub shows of real repos; only looked at. `HERDER_TOWER_LIVE_SHIPS="owner/repo|<dev>|<prod> …"`.
    #[test]
    #[ignore = "asks GitHub, about repos given at run time"]
    fn how_real_repos_get_to_prod() {
        for one in std::env::var("HERDER_TOWER_LIVE_SHIPS").expect("give HERDER_TOWER_LIVE_SHIPS").split_whitespace() {
            let [repo, dev, prod] = one.split('|').collect::<Vec<_>>()[..] else { panic!("{one}") };
            println!("SHIPS {repo}: {:?}", Github::new("gh".into(), None).ships(repo, dev, prod));
        }
    }

    /// The commands of config.toml say one word, or nothing can be read.
    #[test]
    fn prod_is_read_only_from_a_command_that_answers_in_one_word() {
        for (command, errors) in [("echo 3", Some(3)), ("printf 0", Some(0)), ("", None), ("  ", None), ("echo none", None), ("echo -1", None), ("echo 3 errors", None), ("echo 3; exit 1", None), ("echo 3 >&2", None), ("no-such-program-here", None)] {
            assert_eq!(reads(command, "").errors(), errors, "{command:?}");
        }
        for (command, on) in [("echo on", Some(true)), ("echo off", Some(false)), ("echo On", None), ("echo true", None), ("", None), ("test \"$FLAG\" = new_cart && echo off || echo on", Some(false))] {
            assert_eq!(reads("", command).flag("new_cart"), on, "{command:?}");
        }
        // A name is handed over as it is, never as a part of the command.
        assert_eq!(reads("", "test \"$FLAG\" = 'x; echo on' && echo off").flag("x; echo on"), Some(false));
        // A lot of output doesn't hang it, and one that hangs is ended, with what it started.
        assert_eq!(reads("yes | head -c 300000", "").errors(), None);
        let mark = std::env::temp_dir().join(format!("tower-own-release-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let started = Instant::now();
        let slow = Commands { reads: Reads { errors: format!("(sleep 1; touch '{}') & sleep 30; echo 3", mark.display()), ..Default::default() }, wait: Duration::from_millis(300) };
        assert_eq!(slow.errors(), None);
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1_200));
        assert!(!mark.exists(), "what it started went on");
    }
}
