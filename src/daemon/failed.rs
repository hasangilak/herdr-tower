//! In the daemon: what GitHub shows of a PR's failed checks (the rules are
//! `crate::failed`'s). Only read, and only once for each commit: the PR's
//! checks, GitHub's own job behind each one that failed, and its log when a
//! session is about to be asked. When, is `daemon::fixes`' look.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::failed::{Run, came, entries, excerpt};
use crate::prs::Pr;

/// GitHub's answer to one question may take this long; a log, which can be long, twice that.
const PATIENCE: Duration = Duration::from_secs(20);

fn gh(bin: &Path, args: &[&str], patience: Duration) -> Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    let out = crate::hc::output_within(cmd, "gh", patience)?;
    if out.code != 0 {
        bail!("{}", out.stderr.trim());
    }
    Ok(out.stdout)
}

/// What each of `pr`'s failed checks did, at the head the tower knows. Err:
/// GitHub didn't answer, or it has moved on (the next look has it).
pub fn read(bin: &Path, pr: &Pr) -> Result<Vec<Run>> {
    let ask = |args: &[&str]| -> Result<Value> { serde_json::from_str(&gh(bin, args, PATIENCE)?).context("reading gh's answer") };
    let v = ask(&["pr", "view", &pr.number.to_string(), "--repo", &pr.repo, "--json", "headRefOid,statusCheckRollup"])?;
    if v["headRefOid"] != pr.head_sha.as_str() {
        bail!("its head has moved");
    }
    let Some(found) = entries(&v["statusCheckRollup"], &pr.checks.failing) else { bail!("its checks have moved") };
    let api = |what: String| ask(&["api", &format!("repos/{}/{what}", pr.repo)]);
    pr.checks.failing.iter().zip(found).map(|(name, e)| came(e, name, |id| api(format!("actions/jobs/{id}")), |id| api(format!("check-runs/{id}/annotations")))).collect()
}

/// The lines of its log that say what failed. None: the log can't be read (any more).
pub fn lines(bin: &Path, repo: &str, run: &Run) -> Option<String> {
    let path = format!("repos/{repo}/actions/jobs/{}/logs", run.job?);
    // A newer gh prints nothing of a log with colours in it unless told to; an older one doesn't know that flag.
    [&["api", "--allow-escape-sequences", &path][..], &["api", &path]].iter().find_map(|args| excerpt(&gh(bin, args, 2 * PATIENCE).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failed::{Came, tests::pr};
    use serde_json::json;
    use std::path::PathBuf;

    /// A `gh` that answers from files in its folder (the question's path, `/` as `-`), notes each
    /// question, and knows the flag for colours or not (`old`).
    fn fake(name: &str, old: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tower-failed-gh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let flag = if old { "echo 'unknown flag: --allow-escape-sequences' >&2; exit 1" } else { "shift; free=1" };
        let bin = dir.join("gh");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\ncd '{}'\necho \"$*\" >> asked\ncase \"$1\" in pr) cat view; exit;; api) shift;; *) exit 9;; esac\n[ \"$1\" = --allow-escape-sequences ] && {{ {flag}; }}\nf=$(echo \"$1\" | tr / -)\n[ -f \"$f\" ] || {{ echo 'HTTP 404' >&2; exit 1; }}\n{}cat \"$f\"\n",
                dir.display(),
                if old { "" } else { "case \"$f\" in *logs) [ -n \"$free\" ] || { echo 'pass --allow-escape-sequences' >&2; exit 0; };; esac\n" },
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn put(bin: &Path, name: &str, what: &str) {
        std::fs::write(bin.with_file_name(name), what).unwrap();
    }

    fn asked(bin: &Path) -> Vec<String> {
        std::fs::read_to_string(bin.with_file_name("asked")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn view(head: &str, conclusion: &str) -> String {
        json!({ "headRefOid": head, "statusCheckRollup": [{ "__typename": "CheckRun", "workflowName": "CI", "name": "test", "status": "COMPLETED", "conclusion": conclusion, "startedAt": "2026-01-01T10:00:00Z", "detailsUrl": "https://github.com/acme/shop/actions/runs/4/job/7" }] }).to_string()
    }

    #[test]
    fn r24_github_is_asked_for_the_job_behind_the_check_and_only_reads() {
        let bin = fake("read", false);
        let p = pr("a1", "failing");
        put(&bin, "view", &view("a1", "FAILURE"));
        // The job can't be read: no answer, not "never ran".
        assert!(read(&bin, &p).is_err());
        put(&bin, "repos-acme-shop-actions-jobs-7", &json!({ "runner_id": 3, "steps": [{ "number": 2, "name": "Run npm test", "conclusion": "failure" }] }).to_string());
        assert_eq!(read(&bin, &p).unwrap(), [Run { name: "CI / test".into(), came: Came::Failed, why: "Run npm test".into(), job: Some(7), ..Default::default() }]);
        put(&bin, "repos-acme-shop-actions-jobs-7", &json!({ "runner_id": 0, "steps": [] }).to_string());
        put(&bin, "repos-acme-shop-check-runs-7-annotations", &json!([{ "annotation_level": "failure", "message": "No minutes left." }]).to_string());
        assert_eq!(read(&bin, &p).unwrap()[0], Run { name: "CI / test".into(), came: Came::Never, why: "\u{201c}No minutes left\u{201d}".into(), ..Default::default() });
        // GitHub is further than the tower: another head, or it passes by now.
        for v in [view("a2", "FAILURE"), view("a1", "SUCCESS"), "not json".into()] {
            put(&bin, "view", &v);
            assert!(read(&bin, &p).is_err(), "{v}");
        }
        for q in asked(&bin) {
            assert!(q.starts_with("pr view 12 --repo acme/shop --json ") || q == "api repos/acme/shop/actions/jobs/7" || q == "api repos/acme/shop/check-runs/7/annotations", "{q}");
        }
        assert!(read(Path::new("/nonexistent/gh"), &p).is_err());
    }

    #[test]
    fn r24_a_log_is_read_with_the_gh_that_is_there() {
        let run = Run { name: "CI / test".into(), came: Came::Failed, why: "Run npm test".into(), job: Some(7), ..Default::default() };
        let log = "2026-01-01T10:00:00.1234567Z \u{1b}[31mFAIL \u{1b}[39m src/cart.spec.ts\n2026-01-01T10:00:00.1234567Z ##[error]Process completed with exit code 1.\n";
        for old in [false, true] {
            let bin = fake(if old { "old" } else { "new" }, old);
            assert_eq!(lines(&bin, "acme/shop", &run), None, "no log there");
            put(&bin, "repos-acme-shop-actions-jobs-7-logs", log);
            assert_eq!(lines(&bin, "acme/shop", &run).as_deref(), Some("FAIL  src/cart.spec.ts"), "old: {old}");
            put(&bin, "repos-acme-shop-actions-jobs-7-logs", "\u{feff}<?xml version=\"1.0\"?><Error><Code>BlobNotFound</Code></Error>");
            assert_eq!(lines(&bin, "acme/shop", &run), None);
            assert_eq!(lines(&bin, "acme/shop", &Run { job: None, ..run.clone() }), None);
        }
    }

    /// `HERDER_TOWER_LIVE_JOBS="owner/repo|job owner/repo|job …"`: what the real GitHub shows of these jobs.
    #[test]
    #[ignore = "asks GitHub, about jobs given at run time"]
    fn how_real_jobs_failed() {
        for (repo, id) in std::env::var("HERDER_TOWER_LIVE_JOBS").unwrap().split_whitespace().map(|j| j.split_once('|').unwrap()) {
            let ask = |what: String| -> Result<Value> { Ok(serde_json::from_str(&gh(Path::new("gh"), &["api", &format!("repos/{repo}/{what}")], PATIENCE)?)?) };
            let entry = json!({ "conclusion": "FAILURE", "detailsUrl": format!("https://github.com/{repo}/actions/runs/1/job/{id}") });
            let run = came(&entry, "check", |id| ask(format!("actions/jobs/{id}")), |id| ask(format!("check-runs/{id}/annotations"))).unwrap();
            println!("JOB {repo} {id}: {run:?}\n{}\n", lines(Path::new("gh"), repo, &run).unwrap_or_else(|| "(no lines)".into()));
        }
    }
}
