//! The pull requests a plan predicts, and how much each one needs a human
//! code review (`docs/quiet-tower.md`, "Predicted PRs and their review
//! score").
//!
//! - **A predicted PR** (`Predicted`) is one entry of a plan: its repo, the
//!   branch it merges into (`dev` first, by the user's release rule), its
//!   title, what it changes, roughly which files, and what the planner says
//!   it does that a person must look at (`migration`, `breaking`,
//!   `escalate`). The planner hands them to the tower (`tower plan prs`);
//!   `check` reads them.
//! - **Its score** (`Score`, `score`): it **needs review** when it adds or
//!   changes a database migration, makes a breaking change (an API,
//!   contract or schema change; something public removed or renamed), or
//!   touches anything on the tower's escalate list (secrets, infrastructure,
//!   auth, deploys, deleting data, money, new dependencies, security). Else
//!   it is **low risk**. What the planner declares counts first; the tower
//!   also reads the files and the words (`hits`), so a migration or a
//!   Terraform file is found even when nobody said so. A word said with
//!   "no", "not" or "without" before it doesn't count ("no migration").
//! - **The real PR** carries the score once it opens: it is matched to its
//!   prediction (`best_match`: the plan launched as its space, the same
//!   repo, the closest title), and scored again on its own title and files
//!   at its head commit (`combine`): what the real PR shows that the plan
//!   didn't (a migration in a "UI" PR) makes it need review.
//! - **Its validation** (`Validation`): every predicted PR lists how its
//!   implementation is validated for sure (`Check`: what it shows, the
//!   exact test, command or live step, and the evidence it produces) and
//!   the edge cases to cover, each tied to the checks that cover it
//!   (`EdgeCase`). The real PR carries them; its session reports each check
//!   (`tower validate`: passed, failed or not run, with its evidence), and
//!   what it hasn't reported when it finishes its turn on the PR is marked
//!   not run (`Validation::finished`).
//! - **Auto-merge** (`auto_path`), behind `[prs] auto_merge` (off until the
//!   user says so): a PR into dev whose reviewer agreed at its head and
//!   whose CI checks pass is merged by the tower itself
//!   (`daemon::automerge`), unless something on the user's list holds it
//!   (`crate::into_dev`): a real migration, secrets, money, deleted data, a
//!   merge that reaches outside dev, a break nobody has adapted, a hold
//!   of theirs; or a check that failed or could have run and didn't. Every
//!   merge into main or prod stays the user's.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::prs::Pr;

/// A plan predicts this many PRs at most.
pub const MAX_PRS: usize = 30;

/// How a PR stands for review: whether a person must read it, and why.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Score {
    /// A person must review it: a migration, a breaking change, or
    /// something on the escalate list.
    pub needs_review: bool,
    /// What the card says: "Needs review: a database migration
    /// (db/migrations/0042_orders.sql)", "Low risk: no migration, breaking
    /// change, secrets, infrastructure or auth".
    pub line: String,
    /// Each reason found, in order of weight.
    pub reasons: Vec<String>,
    /// What kind each reason is: `migration`, `breaking`, `secrets`,
    /// `infrastructure`, `auth`, `deploy`, `data`, `money`, `dependencies`,
    /// `security`, `escalate`.
    pub flags: Vec<String>,
    /// The plan's prediction it carries (`p3#2`); none when no plan predicted it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned: Option<String>,
    /// The head commit whose files were read (empty: the prediction alone).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha: String,
    /// Its breaking reason is what the search for dependents found
    /// (`crate::impact`): dropped when a clean check at its head clears
    /// that, or a search by newer rules finds nothing (`without_impact`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub from_impact: bool,
    /// Where each kind's reason comes from: `word`, `path`, `search` or
    /// `plan` (`crate::into_dev`: which of them the reviewer may clear).
    /// None for a score from before that was kept.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub from: BTreeMap<String, String>,
    /// What its plan put on the escalate list, item by item, whatever kinds
    /// they count under: a merge further than dev asks about each again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub escalate: Vec<String>,
}

impl Score {
    /// The items of its plan's escalate list that are its reviewer's to
    /// judge: those in words the tower doesn't know.
    pub fn judged(&self) -> Vec<&str> {
        self.escalate.iter().map(String::as_str).filter(|x| declared_kinds(x).is_empty()).collect()
    }

    fn escalates(&mut self, items: &[String]) {
        for x in items.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
            if !self.escalate.iter().any(|i| i == x) {
                self.escalate.push(x.to_string());
            }
        }
    }

    /// "Needs review" or "Low risk", for a badge.
    pub fn word(&self) -> &'static str {
        if self.needs_review { "Needs review" } else { "Low risk" }
    }

    /// What follows the word on the card: the reasons, or why it is low risk.
    pub fn reason(&self) -> &str {
        self.line.split_once(": ").map(|(_, r)| r).unwrap_or(&self.line)
    }
}

/// One PR a plan says will be opened.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Predicted {
    /// Its number in the plan, from 1.
    pub n: u32,
    /// The repo's folder name (`eyz-customer-support`), as the draft has it.
    pub repo: String,
    /// The branch it merges into: `dev` unless the plan says otherwise.
    pub base: String,
    pub title: String,
    /// What it changes, in a sentence or two.
    pub changes: String,
    /// Roughly which files (paths in the repo, or globs).
    pub files: Vec<String>,
    /// The planner says it adds or changes a database migration.
    pub migration: bool,
    /// What it breaks (an API, contract or schema change; something public
    /// removed or renamed), in the planner's words; empty: nothing.
    pub breaking: String,
    /// Anything else on the escalate list it touches, in the planner's words.
    pub escalate: Vec<String>,
    /// The PRs of the plan (by `n`) it waits for.
    pub after: Vec<u32>,
    /// How its implementation is validated, for sure (at least one).
    pub checks: Vec<Check>,
    /// The edge cases to cover, each tied to the checks that cover it (at least one).
    pub edge_cases: Vec<EdgeCase>,
    /// What outside the changed code uses what it changes, and whether it still works.
    pub dependents: Vec<Uses>,
    /// How the planner checked who depends on it; when nothing does, that it doesn't.
    pub outside: String,
    /// The tower's score of it.
    pub score: Score,
    /// The real PR, once it opened (`owner/name#12`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
}

/// Something outside a planned PR that uses what it changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Uses {
    /// What the PR changes that it uses ("the response field translated_text").
    pub what: String,
    /// Who uses it: repo, file, function ("eyzflow-admin-dashboard src/inbox/api.ts loadMessages").
    pub used_by: String,
    /// The change breaks it.
    pub breaks: bool,
}

impl Uses {
    /// "the response field translated_text, used by eyzflow-admin-dashboard src/inbox/api.ts loadMessages".
    pub fn said(&self) -> String {
        format!("{}, used by {}", self.what, self.used_by)
    }
}

impl Predicted {
    /// What the real PR carries: its checks, none reported yet, and its edge cases.
    pub fn validation(&self) -> Validation {
        Validation { checks: self.checks.iter().map(|c| Check { status: PLANNED.into(), proof: String::new(), by: String::new(), at_ms: None, ..c.clone() }).collect(), edge_cases: self.edge_cases.clone() }
    }

    /// What it is scored on: everything the plan says of it.
    pub fn evidence(&self) -> Evidence {
        Evidence {
            title: self.title.clone(),
            changes: self.changes.clone(),
            files: self.files.clone(),
            migration: self.migration,
            breaking: self.breaking.clone(),
            escalate: self.escalate.clone(),
            breaks: self.dependents.iter().filter(|d| d.breaks).map(Uses::said).collect(),
        }
    }
}

/// What a score is made from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evidence {
    pub title: String,
    pub changes: String,
    pub files: Vec<String>,
    pub migration: bool,
    pub breaking: String,
    pub escalate: Vec<String>,
    /// What it breaks for others, and who uses it ("X, used by Y").
    pub breaks: Vec<String>,
}

// ---- how it is validated ----

/// A check not reported yet.
pub const PLANNED: &str = "planned";
pub const PASSED: &str = "passed";
pub const FAILED: &str = "failed";
pub const NOT_RUN: &str = "not_run";
/// Only dev can show it, once the PR is merged and deployed there: it
/// doesn't hold the merge, and the tower has it run then (`crate::into_dev`).
pub const AFTER: &str = "after_merge";
/// How the proof of a check begins whose reviewer said it can run before the merge.
pub const OVERRULED: &str = "its reviewer: it can run before the merge";

/// One planned check of a PR: how its implementation is validated, for sure.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Check {
    /// `c1`, `c2`, … within its PR.
    pub id: String,
    /// What it shows, concretely ("the migration creates the table and rolls back").
    pub what: String,
    /// How: the exact test to add or run, the command, or the live step
    /// ("cargo test translations::", "open /inbox on dev and toggle a message").
    pub how: String,
    /// The evidence it produces: test output, a screenshot, a log, the deployed state.
    pub evidence: String,
    /// `planned` (not reported yet), `passed`, `failed`, `not_run`, `after_merge` (`AFTER`).
    pub status: String,
    /// `after_merge`: it runs on dev after the merge, as its plan or its
    /// session said; it stays so once it was run there. Empty: before the merge.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub when: String,
    /// The PR's reviewer said it can run before the merge, and how: never
    /// left for dev again, whatever its session reports of it since.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overruled: String,
    /// The evidence given with the result: a path, a link, an excerpt of the output, why it wasn't run.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub proof: String,
    /// Who reported it (the session's address); empty when the tower marked it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
}

impl Check {
    pub fn passed(&self) -> bool {
        self.status == PASSED
    }

    /// It runs on dev after the merge.
    pub fn on_dev(&self) -> bool {
        self.when == AFTER
    }

    /// Its reviewer said it can run before the merge after all (`Prs::holds_after_all`): it isn't put off again.
    pub fn overruled(&self) -> bool {
        !self.overruled.is_empty()
    }

    /// It holds the merge: it failed, wasn't run or isn't reported, and
    /// isn't one that waits for dev.
    pub fn holds(&self) -> bool {
        match self.status.as_str() {
            PASSED | AFTER => false,
            // Not run before the merge is what one for dev is.
            PLANNED | NOT_RUN => !self.on_dev(),
            _ => true,
        }
    }

    /// Its status in words: "passed", "failed", "not run", "not reported yet".
    pub fn status_word(&self) -> &'static str {
        match self.status.as_str() {
            PASSED => "passed",
            FAILED => "failed",
            NOT_RUN => "not run",
            AFTER => "on dev after the merge",
            PLANNED if self.on_dev() => "on dev after the merge",
            _ => "not reported yet",
        }
    }

    /// "c2 Shows translated messages on dev", its words cut to a line. (A
    /// session's own check is named by its words: said once.)
    pub fn short(&self) -> String {
        let what: String = self.what.chars().take(60).collect();
        let cut = if self.what.chars().count() > 60 { "…" } else { "" };
        let id = if self.id.trim() == self.what.trim() { String::new() } else { format!("{} ", self.id) };
        format!("{id}{}{cut}", what.trim_end())
    }
}

/// An edge case to cover, and the checks that cover it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeCase {
    pub case: String,
    /// The ids of the checks that cover it.
    pub checks: Vec<String>,
}

/// A PR's planned validation, and where each check stands.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Validation {
    pub checks: Vec<Check>,
    pub edge_cases: Vec<EdgeCase>,
}

impl Validation {
    /// The checks that haven't passed (failed, not run, not reported yet),
    /// but those that wait for dev.
    pub fn missing(&self) -> Vec<&Check> {
        self.checks.iter().filter(|c| c.holds()).collect()
    }

    /// Every planned check passed, those on dev too (and there is one).
    pub fn all_passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(Check::passed)
    }

    /// A check failed or wasn't run (not only not reported yet).
    pub fn any_bad(&self) -> bool {
        self.checks.iter().any(|c| c.holds() && c.status != PLANNED)
    }

    /// The missing ones in a line: "c2 Shows it on dev (failed), c3 Rolls back (not run)".
    pub fn missing_line(&self) -> String {
        self.missing().iter().map(|c| format!("{} ({})", c.short(), c.status_word())).collect::<Vec<_>>().join(", ")
    }

    /// What its card says: "All 3 planned checks passed", or how many
    /// passed and which are missing, and why.
    pub fn line(&self) -> String {
        let owed = self.checks.iter().filter(|c| c.on_dev() && !c.passed() && !c.holds()).count();
        let n = self.checks.len() - owed;
        let passed = n - self.missing().len();
        let dev = match owed {
            0 => String::new(),
            1 => "1 check runs on dev after the merge".to_string(),
            k => format!("{k} checks run on dev after the merge"),
        };
        let line = match () {
            _ if self.checks.is_empty() => "No planned checks".to_string(),
            _ if n == 0 => return dev,
            _ if passed == n => format!("{}planned check{} passed", if n == 1 { "The " } else if n == 2 { "Both " } else { "All " }, if n == 1 { "" } else { "s" }),
            _ => format!("Checks missing: {} ({passed} of {n} passed)", self.missing_line()),
        };
        if dev.is_empty() { line } else { format!("{line}; {dev}") }
    }

    /// Its session reports a check (`status`: passed, failed, not-run).
    pub fn report(&mut self, id: &str, status: &str, proof: &str, by: &str, now: u64) -> Result<Check> {
        let (status, proof) = reported(status, proof)?;
        let ids: Vec<String> = self.checks.iter().map(|c| c.id.clone()).collect();
        let Some(c) = self.checks.iter_mut().find(|c| c.id.eq_ignore_ascii_case(id.trim())) else {
            bail!("no planned check {id:?}: its checks are {}", ids.join(", "));
        };
        if status == AFTER {
            if c.overruled() {
                bail!("{} holds the merge: {OVERRULED} ({}). Run it and report it passed or failed", c.short(), c.overruled);
            }
            crate::into_dev::claim(c, proof)?;
            c.when = AFTER.into();
        }
        c.status = status.to_string();
        c.proof = proof.chars().take(2_000).collect();
        c.by = by.to_string();
        c.at_ms = Some(now);
        Ok(c.clone())
    }

    /// A check of the session's own, on a PR no plan predicted (`tower
    /// validate <pr> <check> passed --evidence …`): reported as `report`
    /// does, added first when it isn't there.
    pub fn report_own(&mut self, id: &str, status: &str, proof: &str, by: &str, now: u64) -> Result<Check> {
        let id = id.trim();
        if id.is_empty() {
            bail!("name the check: what it shows (`tower validate <pr> \"the filter test\" passed --evidence …`)");
        }
        // Refused (no evidence, a status it doesn't know, a check that can't wait for dev): nothing added.
        let own = Check { id: id.into(), what: id.into(), how: "its session's own check".into(), status: PLANNED.into(), ..Default::default() };
        if reported(status, proof)?.0 == AFTER {
            crate::into_dev::claim(&own, proof)?;
        }
        if !self.checks.iter().any(|c| c.id.eq_ignore_ascii_case(id)) {
            self.checks.push(own);
        }
        self.report(id, status, proof, by, now)
    }

    /// Its session finished its turn on the PR: what it didn't report is
    /// not run (but what its plan leaves for dev: that waits for the merge).
    /// The checks it marked so.
    pub fn finished(&mut self, now: u64) -> Vec<Check> {
        let mut marked = vec![];
        for c in self.checks.iter_mut().filter(|c| c.status == PLANNED && !c.on_dev()) {
            c.status = NOT_RUN.into();
            c.proof = "not reported when its session finished its turn on the PR".into();
            c.at_ms = Some(now);
            marked.push(c.clone());
        }
        marked
    }
}

/// A check's report as given: its status (passed, failed, not run) and its evidence, which it must have.
pub(crate) fn reported<'a>(status: &str, proof: &'a str) -> Result<(&'static str, &'a str)> {
    let status = match status.trim().to_lowercase().replace('-', "_").as_str() {
        "passed" | "pass" | "ok" => PASSED,
        "failed" | "fail" => FAILED,
        "not_run" | "notrun" | "skipped" => NOT_RUN,
        "after_merge" | "aftermerge" | "on_dev" => AFTER,
        other => bail!("a check is passed, failed, not-run or after-merge (only dev can show it), not {other:?}"),
    };
    let proof = proof.trim();
    if proof.is_empty() {
        bail!("give its evidence: --evidence \"<the test output, a screenshot's path, a log, or why it wasn't run>\"");
    }
    Ok((status, proof))
}

/// What a session is told when its PR into dev, which no plan predicted, is
/// the tower's to merge and nothing says how it was validated (auto-merge on).
pub fn unvalidated_note(pr: &Pr, tower: &str) -> String {
    format!(
        "[tower] PR #{} ({}) into {} is the tower's to merge once its reviewer agrees and its CI passes. Report how you validated it: for each check you ran (a test, the type check, a look at it running), {tower} validate {} \"<what it checks>\" passed --evidence \"<the test output, a screenshot's path, a log>\" (or failed, with why). Report only what this PR needs: leave out a check there is nothing to run for. One that only dev can show, after the merge: after-merge, with what only dev has that it needs, and you run it there. One that failed, or that could have run and didn't, holds the merge.",
        pr.number,
        pr.repo,
        pr.base,
        pr.key()
    )
}

/// What a session is told when it finished its turn on a PR without
/// reporting some of its planned checks.
pub fn unreported_note(pr: &Pr, missing: &[Check], tower: &str) -> String {
    let each: Vec<String> = missing.iter().map(|c| format!("{} {} (how: {}; evidence: {})", c.id, c.what, c.how, c.evidence)).collect();
    format!(
        "[tower] PR #{} ({}) has planned checks you didn't report when your turn ended: {}. Run each, then report it: {tower} validate {} <check> passed --evidence \"<the test output, a screenshot's path, a log>\" (or failed / not-run, with why). One that only dev can show, once the PR is merged and deployed there: after-merge, with what only dev has that it needs; it doesn't hold the merge, and you run it on dev then. Any other holds the merge until it passed.{}",
        pr.number,
        pr.repo,
        each.join("; "),
        pr.key(),
        crate::into_dev::run_against_dev(missing.iter())
    )
}

// ---- the kinds of risk ----

/// Each kind, in order of weight, and how a reason of it begins.
const KINDS: &[(&str, &str)] = &[
    ("migration", "a database migration"),
    ("breaking", "a breaking change"),
    ("secrets", "secrets or credentials"),
    ("infrastructure", "infrastructure"),
    ("auth", "auth"),
    ("deploy", "a deploy or release"),
    ("data", "deletes or overwrites data"),
    ("money", "money or billing"),
    ("customers", "mails or messages to customers"),
    ("dependencies", "new dependencies"),
    ("security", "security"),
    ("escalate", "on the escalate list"),
];

pub(crate) fn kind_words(kind: &str) -> &'static str {
    KINDS.iter().find(|(k, _)| *k == kind).map(|(_, w)| *w).unwrap_or("on the escalate list")
}

/// The kinds a score knows, heaviest first.
pub(crate) fn kinds() -> impl Iterator<Item = &'static str> {
    KINDS.iter().map(|(k, _)| *k)
}

fn weight(kind: &str) -> usize {
    KINDS.iter().position(|(k, _)| *k == kind).unwrap_or(KINDS.len())
}

/// Words of a text, lower-cased, letters and digits only.
fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Said as not done: "no", "not", "without" within three words before it.
fn negated(ws: &[String], at: usize) -> bool {
    const NOT: &[&str] = &["no", "not", "without", "nor", "never", "zero", "none", "neither", "isn", "doesn", "don", "won"];
    ws[at.saturating_sub(3)..at].iter().any(|w| NOT.contains(&w.as_str()))
}

/// The first of `phrases` (words in a row) said in `ws`, and not as not done.
fn spoken<'a>(ws: &[String], phrases: &[&'a str]) -> Option<&'a str> {
    for p in phrases {
        let want: Vec<&str> = p.split(' ').collect();
        if want.len() > ws.len() {
            continue;
        }
        for i in 0..=ws.len() - want.len() {
            if want.iter().enumerate().all(|(j, w)| ws[i + j] == *w) && !negated(ws, i) {
                return Some(p);
            }
        }
    }
    None
}

/// Something public removed or renamed: a verb that takes it away, then
/// within four words a thing others use ("renames the total field",
/// "removes the v1 endpoint"). The two words, as found.
fn removes_public(ws: &[String]) -> Option<String> {
    const VERBS: &[&str] = &[
        "remove", "removes", "removed", "removing", "rename", "renames", "renamed", "renaming", "delete", "deletes", "deleted", "deleting", "drop", "drops", "dropped",
        "dropping", "deprecate", "deprecates", "deprecated", "replace", "replaces", "replaced",
    ];
    const PUBLIC: &[&str] = &[
        "api", "apis", "endpoint", "endpoints", "route", "routes", "field", "fields", "column", "columns", "param", "params", "parameter", "parameters", "flag", "flags",
        "export", "exports", "exported", "method", "methods", "function", "functions", "class", "classes", "interface", "interfaces", "type", "types", "event", "events",
        "property", "properties", "prop", "props", "argument", "arguments", "header", "headers", "env", "variable", "variables", "command", "commands", "webhook",
        "webhooks", "contract", "schema", "payload", "response", "request", "table", "tables", "topic", "queue", "url", "urls", "sdk",
    ];
    for (i, w) in ws.iter().enumerate() {
        if !VERBS.contains(&w.as_str()) || negated(ws, i) {
            continue;
        }
        if let Some(n) = ws[i + 1..ws.len().min(i + 5)].iter().find(|n| PUBLIC.contains(&n.as_str())) {
            return Some(format!("{w} … {n}"));
        }
    }
    None
}

/// What the words of a PR say it does that a person must look at: (kind, the words found).
fn word_hits(text: &str) -> Vec<(&'static str, String)> {
    let ws = tokens(text);
    let mut out: Vec<(&'static str, String)> = vec![];
    let mut add = |kind: &'static str, found: Option<String>| {
        if let Some(f) = found
            && !out.iter().any(|(k, _)| *k == kind)
        {
            out.push((kind, f));
        }
    };
    let quoted = |s: Option<&str>| s.map(|s| format!("\u{201c}{s}\u{201d}"));
    add(
        "migration",
        quoted(spoken(
            &ws,
            &[
                "migration", "migrations", "migrate", "migrates", "migrating", "alter table", "add column", "adds a column", "add a column", "new column", "drop column",
                "drop table", "create table", "new table", "rename column", "add index", "adds an index", "backfill", "backfills", "schema change",
            ],
        )),
    );
    add(
        "breaking",
        quoted(spoken(
            &ws,
            &[
                "breaking", "backwards incompatible", "backward incompatible", "incompatible", "api change", "changes the api", "contract change", "changes the contract",
                "changes the schema", "changes the response", "changes the payload", "response shape", "payload shape", "public api",
            ],
        ))
        .or_else(|| removes_public(&ws).map(|s| format!("\u{201c}{s}\u{201d}"))),
    );
    add(
        "secrets",
        quoted(spoken(
            &ws,
            &[
                "secret", "secrets", "credential", "credentials", "password", "passwords", "api key", "api keys", "private key", "access key", "access token", "api token",
                "auth token", "signing key", "encryption key", "client secret", "env file",
            ],
        )),
    );
    add(
        "infrastructure",
        quoted(spoken(
            &ws,
            &[
                "aws", "terraform", "infrastructure", "infra", "dns", "cloudformation", "kubernetes", "k8s", "helm", "dockerfile", "docker compose", "iam", "vpc", "ec2",
                "cloudfront", "route53", "load balancer", "github actions", "ci pipeline", "ci workflow", "cdk", "s3 bucket", "lambda", "serverless", "nginx",
            ],
        )),
    );
    add(
        "auth",
        quoted(spoken(
            &ws,
            &[
                "auth", "authentication", "authorization", "authorisation", "authorize", "login", "logout", "log in", "sign in", "signin", "sign up", "signup", "oauth", "sso",
                "saml", "jwt", "permission", "permissions", "rbac", "access control", "csrf", "cors", "2fa", "mfa", "session cookie",
            ],
        )),
    );
    // A release build or release notes aren't a release.
    let no_builds: Vec<String> = {
        let mut v = ws.clone();
        for i in 0..v.len().saturating_sub(1) {
            if v[i] == "release" && matches!(v[i + 1].as_str(), "notes" | "build" | "builds" | "mode" | "profile") {
                v[i] = String::new();
            }
        }
        v
    };
    add(
        "deploy",
        quoted(spoken(&no_builds, &["deploy", "deploys", "deploying", "deployment", "release", "releases", "releasing", "publish", "publishes", "production", "prod", "go live", "rollout"])),
    );
    add(
        "data",
        quoted(spoken(
            &ws,
            &[
                "delete data", "deletes data", "delete all", "deletes all", "hard delete", "bulk delete", "purge", "purges", "purging", "truncate", "truncates", "wipe",
                "wipes", "overwrite", "overwrites", "destroy", "destroys", "data fix",
            ],
        )),
    );
    add(
        "money",
        quoted(spoken(
            &ws,
            &["billing", "payment", "payments", "stripe", "invoice", "invoices", "pricing", "price change", "subscription", "subscriptions", "refund", "refunds", "paid plan", "paid service"],
        )),
    );
    add("dependencies", quoted(spoken(&ws, &["dependency", "dependencies", "new library", "new package", "new sdk"])));
    add(
        "security",
        quoted(spoken(&ws, &["security", "vulnerability", "vulnerabilities", "xss", "injection", "encryption", "encrypt", "decrypt", "cve", "sanitize", "sanitise"])),
    );
    out
}

/// A path's words: its folders and its name, split at `-`, `_`, `.` and
/// between a small letter and a capital (`AuthProvider` is `auth provider`).
fn path_words(path: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in path.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur).to_lowercase());
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur).to_lowercase());
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur.to_lowercase());
    }
    out
}

/// What kind of file a path is, when a person must look at a change to it.
/// A test file, by its name or its folder: `x.spec.ts`, `x.test.tsx`,
/// `x_test.go`, `test_x.py`, `x_spec.rb`, `XTest.java`, or anything under
/// `tests/`, `test/`, `__tests__/`, `spec/`, `e2e/`. `p`: lowercased.
pub fn is_test_file(p: &str) -> bool {
    let name = p.rsplit('/').next().unwrap_or(p);
    let stem = name.split('.').next().unwrap_or(name);
    let dirs: Vec<&str> = p.split('/').collect();
    dirs[..dirs.len().saturating_sub(1)].iter().any(|d| matches!(*d, "test" | "tests" | "__tests__" | "spec" | "specs" | "e2e" | "__mocks__"))
        || name.split('.').skip(1).any(|part| matches!(part, "spec" | "test" | "e2e-spec" | "cy"))
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || stem.starts_with("test_")
        || (stem.ends_with("test") && name.ends_with(".java"))
        || (stem.ends_with("tests") && name.ends_with(".kt"))
}

/// What a path names of money.
const MONEY: &[&str] = &["billing", "payment", "payments", "stripe", "invoice", "invoices", "pricing", "subscription", "subscriptions"];

/// The kind of a file: the heaviest it is of.
pub fn file_kind(path: &str) -> Option<&'static str> {
    file_kinds(path).into_iter().next()
}

/// Every kind a file is of, heaviest first: its reviewer may vouch for one
/// and not for the other (`terraform/billing/stripe.tf`, `infra/auth/pool.tf`).
fn file_kinds(path: &str) -> Vec<&'static str> {
    let p = path.trim().trim_start_matches("./").to_lowercase();
    if p.is_empty() {
        return vec![];
    }
    let name = p.rsplit('/').next().unwrap_or(&p).to_string();
    let dirs: Vec<&str> = p.split('/').collect();
    let dir = |d: &[&str]| dirs[..dirs.len().saturating_sub(1)].iter().any(|x| d.contains(x));
    let words = path_words(path);
    let word = |w: &[&str]| words.iter().any(|x| w.contains(&x.as_str()));
    let ends = |e: &[&str]| e.iter().any(|x| name.ends_with(x));
    // A test (`additive-migrations.spec.ts`, `tests/seed.sql`) changes
    // nothing that runs: never a migration, an API, auth or money by its
    // name. Only a real key or env file is still secrets wherever it is.
    if is_test_file(&p) {
        let key_file = (name.starts_with(".env") && !["example", "sample", "template", "dist"].iter().any(|x| name.contains(x)))
            || ends(&[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"])
            || name.starts_with("id_rsa");
        return key_file.then_some("secrets").into_iter().collect();
    }
    let mut out = vec![];
    // A database migration, or the schema it changes.
    if dir(&["migrations", "migration", "migrate", "alembic", "flyway", "liquibase"])
        || ends(&[".sql"])
        || name.contains("migration")
        || matches!(name.as_str(), "schema.prisma" | "schema.rb" | "structure.sql")
    {
        out.push("migration");
    }
    // An API's contract.
    if ends(&[".proto", ".graphql", ".gql", ".avsc"]) || name.starts_with("openapi") || name.starts_with("swagger") {
        out.push("breaking");
    }
    // Secrets.
    let example = ["example", "sample", "template", "dist"].iter().any(|x| name.contains(x));
    if (name.starts_with(".env") && !example)
        || ends(&[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"])
        || name.starts_with("id_rsa")
        || matches!(name.as_str(), ".npmrc" | ".netrc" | ".pypirc")
        || word(&["secret", "secrets", "credential", "credentials"])
    {
        out.push("secrets");
    }
    // Infrastructure, CI and deploys.
    if dir(&["terraform", "infra", "infrastructure", "cdk", "k8s", "kubernetes", "helm", "charts", "ansible", "pulumi", "deploy", "deployment", "deployments", "cloudformation", ".circleci"])
        || p.starts_with(".github/workflows/")
        || ends(&[".tf", ".tfvars", ".hcl"])
        || name.starts_with("dockerfile")
        || matches!(
            name.as_str(),
            "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" | "serverless.yml" | "serverless.yaml" | "serverless.ts" | "serverless.js"
                | "template.yaml" | "template.yml" | "samconfig.toml" | "vercel.json" | "netlify.toml" | "fly.toml" | "procfile" | "app.yaml" | "jenkinsfile"
                | ".gitlab-ci.yml" | "nginx.conf" | "cdk.json" | "amplify.yml" | "buildspec.yml" | "appspec.yml" | "wrangler.toml"
        )
    {
        out.push("infrastructure");
    }
    // Auth.
    let pairs = words.windows(2).any(|w| matches!((w[0].as_str(), w[1].as_str()), ("sign", "in") | ("sign", "up") | ("log", "in") | ("log", "out")));
    if pairs
        || word(&[
            "auth", "authn", "authz", "authentication", "authorization", "authorize", "login", "logout", "signin", "signup", "oauth", "oauth2", "sso", "saml", "jwt",
            "permission", "permissions", "rbac", "acl", "acls", "passport", "csrf",
        ])
    {
        out.push("auth");
    }
    // Money.
    if word(MONEY) {
        out.push("money");
    }
    // A dependency manifest (a lockfile alone is the same dependencies).
    if matches!(
        name.as_str(),
        "package.json" | "cargo.toml" | "go.mod" | "requirements.txt" | "pyproject.toml" | "pipfile" | "gemfile" | "composer.json" | "build.gradle"
            | "build.gradle.kts" | "pom.xml" | "package.swift" | "podfile" | "pubspec.yaml"
    ) {
        out.push("dependencies");
    }
    out
}

/// More words for an item of a plan's escalate list. In a title they would
/// say too much ("the price tag component"); here the planner has called for
/// a decision already, and a word too many only leaves it with the user.
const DECLARED: &[(&str, &[&str])] = &[
    (
        "money",
        &[
            "money", "price", "prices", "priced", "cost", "costs", "costing", "charge", "charges", "charged", "charging", "fee", "fees", "pay", "pays", "paid", "paying", "payout", "payouts",
            "spend", "spends", "spending", "discount", "discounts", "tax", "taxes", "vat", "live mode",
        ],
    ),
    (
        "data",
        // (Not "remove": plans remove switches and routes.)
        &["delete", "deletes", "deleted", "deleting", "deletion", "erase", "erases", "erased", "erasing"],
    ),
    // (Not "tokens": a model's output has them too.)
    ("secrets", &["certificate", "certificates"]),
    ("migration", &["schema"]),
];

/// Whether an item of that list is about a mail or a message that goes to
/// customers: a mail always (its address alone isn't one), another message
/// when the item also names who gets it and that it goes there. "One model
/// call per message" isn't one.
fn to_customers(ws: &[String]) -> bool {
    const MAIL: &[&str] = &["email", "emails", "emailed", "emailing", "mail", "mails", "mailed", "mailing", "mailings", "newsletter", "newsletters", "sms"];
    const MESSAGE: &[&str] = &[
        "message", "messages", "notification", "notifications", "notify", "notifies", "notified", "notifying", "notice", "notices", "reminder", "reminders", "remind", "reminds",
        "invitation", "invitations", "invite", "invites", "push", "pushes", "reply", "replies", "receipt", "receipts", "announcement", "announcements", "letter", "letters",
    ];
    const WHO: &[&str] = &[
        "customer", "customers", "client", "clients", "subscriber", "subscribers", "viewer", "viewers", "user", "users", "buyer", "buyers", "member", "members", "guest", "guests",
        "visitor", "visitors", "people", "everyone", "recipient", "recipients", "organisation", "organisations", "organization", "organizations", "partner", "partners", "tenant", "tenants",
    ];
    const GOES: &[&str] = &[
        "send", "sends", "sent", "sending", "resend", "resends", "get", "gets", "getting", "receive", "receives", "received", "receiving", "reach", "reaches", "reached", "notify", "notifies",
        "notified", "notifying", "remind", "reminds", "invite", "invites", "to",
    ];
    let says = |list: &[&str]| ws.iter().enumerate().any(|(i, w)| list.contains(&w.as_str()) && !negated(ws, i));
    let mail = ws.iter().enumerate().any(|(i, w)| {
        let data = ws.get(i + 1).is_some_and(|n| matches!(n.as_str(), "address" | "addresses" | "field" | "fields" | "column" | "columns" | "domain" | "domains"));
        MAIL.contains(&w.as_str()) && !data && !negated(ws, i)
    });
    mail || says(MESSAGE) && says(WHO) && says(GOES)
}

/// The kinds an item of a plan's escalate list names; none: words the tower doesn't know.
fn declared_kinds(item: &str) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = word_hits(item).into_iter().map(|(k, _)| k).collect();
    let ws = tokens(item);
    for (k, words) in DECLARED {
        if !kinds.contains(k) && spoken(&ws, words).is_some() {
            kinds.push(k);
        }
    }
    if to_customers(&ws) {
        kinds.push("customers");
    }
    kinds
}

/// Everything found in `e`, one reason per kind (the planner's own word
/// first, then the files, then the words), heaviest first: (kind, reason,
/// where it comes from: `crate::into_dev::source_of`).
pub fn hits(e: &Evidence) -> Vec<(&'static str, String, &'static str)> {
    use crate::into_dev::{PATH, PLAN, WORD};
    let mut out: Vec<(&'static str, Vec<String>, &'static str)> = vec![];
    // One place says a kind; what the plan declares is said whole.
    let mut add = |kind: &'static str, what: String, from: &'static str| match out.iter_mut().find(|(k, ..)| *k == kind) {
        Some((_, said, _)) if from == PLAN && !said.contains(&what) => said.push(what),
        Some(_) => {}
        None => out.push((kind, vec![what], from)),
    };
    // The files of each kind: the first, and how many more.
    let mut by_kind: Vec<(&'static str, Vec<&str>)> = vec![];
    for f in e.files.iter().map(|f| f.trim()).filter(|f| !f.is_empty()) {
        for k in file_kinds(f) {
            match by_kind.iter_mut().find(|(x, _)| *x == k) {
                Some((_, list)) => list.push(f),
                None => by_kind.push((k, vec![f])),
            }
        }
    }
    let files_of = |k: &str| {
        by_kind.iter().find(|(x, _)| *x == k).map(|(_, list)| match list.len() {
            1 => list[0].to_string(),
            n => format!("{} and {} more", list[0], n - 1),
        })
    };
    if e.migration {
        add("migration", files_of("migration").unwrap_or_else(|| "the plan says so".into()), PLAN);
    }
    // What it breaks: the planner's word, then each dependent it breaks.
    let mut parts: Vec<String> = e.breaking.trim().is_empty().then(Vec::new).unwrap_or_else(|| vec![e.breaking.trim().to_string()]);
    parts.extend(e.breaks.iter().map(|b| b.trim().to_string()).filter(|b| !b.is_empty()));
    if !parts.is_empty() {
        let mut what = parts.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
        if parts.len() > 3 {
            what += &format!("; and {} more", parts.len() - 3);
        }
        add("breaking", what, PLAN);
    }
    // Each item under every kind it names: its reviewer may let one of them through.
    for x in e.escalate.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        let kinds = declared_kinds(x);
        if kinds.is_empty() {
            add("escalate", x.to_string(), PLAN);
        }
        for k in kinds {
            add(k, x.to_string(), PLAN);
        }
    }
    for (k, _) in &by_kind {
        let what = files_of(k).unwrap_or_default();
        add(k, if *k == "breaking" { format!("{what}: an API contract or schema") } else { what }, PATH);
    }
    for (k, words) in word_hits(&format!("{}\n{}", e.title, e.changes)) {
        add(k, words, WORD);
    }
    out.sort_by_key(|(k, ..)| weight(k));
    out.into_iter().map(|(k, said, from)| (k, format!("{} ({})", kind_words(k), said.join("; ")), from)).collect()
}

/// What a low-risk PR's card says it isn't.
pub const LOW_LINE: &str = "Low risk: no migration, breaking change, secrets, infrastructure or auth";

/// The score of what `e` says.
pub fn score(e: &Evidence) -> Score {
    let found = hits(e);
    let reasons: Vec<String> = found.iter().map(|(_, r, _)| r.clone()).collect();
    let flags: Vec<String> = found.iter().map(|(k, ..)| k.to_string()).collect();
    let from = found.iter().map(|(k, _, f)| (k.to_string(), f.to_string())).collect();
    let line = if reasons.is_empty() { LOW_LINE.to_string() } else { format!("Needs review: {}", reasons_line(&reasons)) };
    let mut s = Score { needs_review: !reasons.is_empty(), line, reasons, flags, from, ..Default::default() };
    s.escalates(&e.escalate);
    s
}

/// The first two reasons, and how many more.
fn reasons_line(reasons: &[String]) -> String {
    let mut line = reasons.iter().take(2).cloned().collect::<Vec<_>>().join("; ");
    if reasons.len() > 2 {
        line += &format!("; and {} more", reasons.len() - 2);
    }
    line
}

/// The score a real PR carries: its prediction's (when a plan predicted
/// it) with what its own title and files at `sha` show added. What the real
/// PR shows and the plan didn't is said so.
pub fn combine(predicted: Option<&Score>, real: &Score, sha: &str) -> Score {
    let mut s = predicted.cloned().unwrap_or_default();
    let mut unplanned: Vec<String> = vec![];
    for (k, r) in real.flags.iter().zip(&real.reasons) {
        if !s.flags.contains(k) {
            s.flags.push(k.clone());
            s.reasons.push(r.clone());
            unplanned.push(r.clone());
            s.from_impact |= k == "breaking" && real.from_impact;
            s.from.extend(real.from.get(k).map(|f| (k.clone(), f.clone())));
        } else if let Some(f) = guess(real, k)
            && guess(&s, k).is_some()
            && let Some(i) = s.flags.iter().position(|x| x == k)
        {
            // Found by a word or a path, then and now: what shows it now, not a file it had before.
            s.reasons[i] = r.clone();
            s.from.insert(k.clone(), f);
        }
    }
    // Heaviest first, as `hits` orders them.
    let mut both: Vec<(String, String)> = s.flags.iter().cloned().zip(s.reasons.iter().cloned()).collect();
    both.sort_by_key(|(k, _)| weight(k));
    (s.flags, s.reasons) = both.into_iter().unzip();
    s.needs_review = !s.reasons.is_empty();
    s.line = match () {
        _ if !s.needs_review => LOW_LINE.to_string(),
        // The plan said low risk: what the real PR shows instead is the news.
        _ if predicted.is_some_and(|p| !p.needs_review) => format!("Needs review: {}, which the plan didn't predict", reasons_line(&unplanned)),
        _ => format!("Needs review: {}", reasons_line(&s.reasons)),
    };
    s.sha = sha.to_string();
    s
}

/// The score of a real PR by its own title and files (`gh pr view --json files`).
pub fn real_score(title: &str, files: &[String]) -> Score {
    score(&Evidence { title: title.into(), files: files.to_vec(), ..Default::default() })
}

/// The flag of a PR GitHub doesn't show whole (it doesn't list all its files,
/// or gives no diff of a change that large): what it does isn't all known, so
/// its merge is the user's and no reviewer clears it.
pub const UNLISTED: &str = "unlisted";

/// `s` with that flag, or without it, as its files were read just now.
pub fn with_unlisted(mut s: Score, read: &crate::prs::Files) -> Score {
    let had = s.flags.iter().position(|f| f == UNLISTED);
    if had.is_none() && read.of == 0 && !read.no_diff {
        return s;
    }
    if let Some(i) = had {
        s.flags.remove(i);
        s.reasons.remove(i);
        s.from.remove(UNLISTED);
    }
    if read.of > 0 || read.no_diff {
        s.flags.push(UNLISTED.into());
        s.reasons.push(if read.of > 0 {
            format!("it changes {} files and GitHub lists only {} of them", read.of, read.files.len())
        } else {
            let n = read.files.len();
            format!("it changes {n} file{}, and GitHub gives no diff of a change that large, so nobody searched who depends on it", if n == 1 { "" } else { "s" })
        });
        s.from.insert(UNLISTED.into(), crate::into_dev::PLAN.into());
    }
    s.needs_review = !s.reasons.is_empty();
    s.line = if s.needs_review { format!("Needs review: {}", reasons_line(&s.reasons)) } else { LOW_LINE.to_string() };
    s
}

/// The file paths of `gh pr view --json files`.
pub fn files_of(v: &Value) -> Vec<String> {
    v["files"].as_array().into_iter().flatten().filter_map(|f| f["path"].as_str().or(f.as_str())).map(String::from).collect()
}

/// What a PR found just now carries from the start (the daemon's scorer):
/// its score, the validation its plan gives it, and who depends on what it changes.
#[derive(Debug, Clone, Default)]
pub struct Scored {
    pub score: Option<Score>,
    pub validation: Option<Validation>,
    pub impact: Option<crate::impact::Impact>,
}

/// Where flag `kind` of `s` comes from, when that is a word or a path (what
/// the plan declares, and the search for what it breaks, aren't).
fn guess(s: &Score, kind: &str) -> Option<String> {
    let i = s.flags.iter().position(|k| k == kind).filter(|_| kind != "breaking")?;
    let from = s.from.get(kind).cloned().unwrap_or_else(|| crate::into_dev::source_of(&s.reasons[i]).to_string());
    [crate::into_dev::WORD, crate::into_dev::PATH].contains(&from.as_str()).then_some(from)
}

/// Ends a reason the PR no longer shows (`say_gone`).
pub(crate) const GONE: &str = ", not in the PR as it is now";

/// Each reason of `s` that a word or a path gave, and the PR's own title and
/// files (`real`) no longer show: it stays a flag, and says so.
pub fn say_gone(s: &mut Score, real: &Score) {
    let gone: Vec<usize> = (0..s.flags.len()).filter(|i| !real.flags.contains(&s.flags[*i]) && guess(s, &s.flags[*i]).is_some() && !s.reasons[*i].ends_with(GONE)).collect();
    for i in gone {
        let (was, from) = (s.reasons[i].clone(), guess(s, &s.flags[i]).unwrap_or_default());
        s.reasons[i] = format!("{was}{GONE}");
        s.line = s.line.replace(&was, &s.reasons[i]);
        s.from.insert(s.flags[i].clone(), from);
    }
}

/// Two readings of the same real PR as one score (its files and words,
/// and who depends on what it changes): every reason of both.
pub fn union(a: &Score, b: &Score) -> Score {
    let mut s = a.clone();
    s.escalates(&b.escalate);
    for (k, r) in b.flags.iter().zip(&b.reasons) {
        if !s.flags.contains(k) {
            s.flags.push(k.clone());
            s.reasons.push(r.clone());
            s.from_impact |= k == "breaking" && b.from_impact;
            s.from.extend(b.from.get(k).map(|f| (k.clone(), f.clone())));
        }
    }
    let mut both: Vec<(String, String)> = s.flags.iter().cloned().zip(s.reasons.iter().cloned()).collect();
    both.sort_by_key(|(k, _)| weight(k));
    (s.flags, s.reasons) = both.into_iter().unzip();
    s.needs_review = !s.reasons.is_empty();
    s.line = if s.needs_review { format!("Needs review: {}", reasons_line(&s.reasons)) } else { LOW_LINE.to_string() };
    s
}

/// Its score without the breaking reason the search for dependents gave
/// it (a clean check at its head cleared that, or a search by newer rules
/// found nothing); its other reasons as they were. A score from before that
/// was marked is known by the reason's words: `legacy`, what the search
/// said then. A breaking reason of its plan, files or title stays.
pub fn without_impact(s: &Score, legacy: Option<&str>) -> Score {
    let mut out = s.clone();
    let Some(i) = out.flags.iter().position(|f| f == "breaking") else { return out };
    if !(out.from_impact || legacy.is_some_and(|l| out.reasons.get(i).is_some_and(|r| r == l))) {
        return out;
    }
    out.flags.remove(i);
    out.from.remove("breaking");
    if i < out.reasons.len() {
        out.reasons.remove(i);
    }
    out.from_impact = false;
    out.needs_review = !out.reasons.is_empty();
    out.line = if out.needs_review { format!("Needs review: {}", reasons_line(&out.reasons)) } else { LOW_LINE.to_string() };
    out
}

// ---- reading the planner's list ----

/// A repo's folder name, from a name or a path.
pub fn folder_name(repo: &str) -> &str {
    repo.trim().trim_end_matches('/').rsplit('/').next().unwrap_or(repo).trim_end_matches(".git")
}

/// A field that is a list of words, or one string of them (comma-separated).
fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        Value::String(s) => s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        _ => vec![],
    }
}

/// The predicted PRs the planner wrote (`{"prs": [...]}`, or the list
/// alone), checked against the draft's repos (folders, whole or by name)
/// and scored. Each needs its repo and title; `base` is `dev` when not said.
pub fn check(v: &Value, repos: &[String]) -> Result<Vec<Predicted>> {
    let list = v.get("prs").unwrap_or(v).as_array().ok_or_else(|| anyhow::anyhow!("the PRs: {{\"prs\":[{{\"repo\",\"base\",\"title\",\"changes\",\"files\",\"migration\",\"breaking\",\"escalate\",\"after\"}}]}}"))?;
    if list.len() > MAX_PRS {
        bail!("{} PRs: a plan predicts {MAX_PRS} at most", list.len());
    }
    let names: Vec<&str> = repos.iter().map(|r| folder_name(r)).collect();
    let mut out: Vec<Predicted> = vec![];
    for (i, x) in list.iter().enumerate() {
        let n = i as u32 + 1;
        let s = |k: &str| x[k].as_str().unwrap_or("").trim().to_string();
        let repo = s("repo");
        let Some(name) = names.iter().find(|r| r.eq_ignore_ascii_case(folder_name(&repo))).filter(|_| !repo.is_empty()) else {
            bail!("PR {n}: its repo {repo:?} isn't one of the draft's ({})", names.join(", "));
        };
        let title = s("title");
        if title.is_empty() {
            bail!("PR {n} ({name}): it has no title");
        }
        let base = match s("base") {
            b if b.is_empty() => "dev".to_string(),
            b => b,
        };
        let breaking = match &x["breaking"] {
            Value::Bool(true) => "the plan says it breaks something".to_string(),
            Value::String(t) => t.trim().to_string(),
            _ => String::new(),
        };
        let (checks, edge_cases) = validation_of(x, n, name)?;
        let (dependents, outside) = dependents_of(x, n, name)?;
        let mut p = Predicted {
            n,
            repo: name.to_string(),
            base,
            title,
            changes: s("changes"),
            files: strings(&x["files"]),
            migration: x["migration"].as_bool().unwrap_or(false),
            breaking,
            escalate: strings(&x["escalate"]),
            after: x["after"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|a| a as u32).filter(|a| *a != n).collect(),
            checks,
            edge_cases,
            dependents,
            outside,
            ..Default::default()
        };
        p.score = score(&p.evidence());
        out.push(p);
    }
    for p in &out {
        if let Some(a) = p.after.iter().find(|a| **a == 0 || **a as usize > out.len()) {
            bail!("PR {} waits for PR {a}, which isn't in the list", p.n);
        }
    }
    Ok(out)
}

/// A predicted PR's checks and edge cases, as the planner wrote them: each
/// check says what it shows, how (the exact test, command or live step)
/// and its evidence; each edge case names the checks that cover it.
fn validation_of(x: &Value, n: u32, name: &str) -> Result<(Vec<Check>, Vec<EdgeCase>)> {
    let pr = format!("PR {n} ({name})");
    let list = x["checks"].as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
        anyhow::anyhow!("{pr} has no checks: say how it is validated for sure, \"checks\": [{{\"id\": \"c1\", \"what\": \"<what it shows>\", \"how\": \"<the exact test, command or live step>\", \"evidence\": \"<test output, a screenshot, a log>\"}}]")
    })?;
    let mut checks: Vec<Check> = vec![];
    for (i, c) in list.iter().enumerate() {
        let s = |k: &str| c[k].as_str().unwrap_or("").trim().to_string();
        let id = match s("id") {
            id if id.is_empty() => format!("c{}", i + 1),
            id => id,
        };
        if checks.iter().any(|x| x.id.eq_ignore_ascii_case(&id)) {
            bail!("{pr}: two checks are {id}");
        }
        for (k, says) in [("what", "what it shows"), ("how", "the exact test, command or live step"), ("evidence", "the evidence it produces (test output, a screenshot, a log)")] {
            if s(k).is_empty() {
                bail!("{pr}, check {id}: no \"{k}\" ({says})");
            }
        }
        let mut c = Check { id, what: s("what"), how: s("how"), evidence: s("evidence"), status: PLANNED.into(), ..Default::default() };
        // One only dev can show, once the PR is merged and deployed there.
        if matches!(s("when").to_lowercase().replace('-', "_").as_str(), "after_merge" | "on_dev") {
            let why = s("why");
            crate::into_dev::claim(&c, &why).map_err(|e| anyhow::anyhow!("{pr}, check {}: \"when\": \"after_merge\" is for what only dev can show, with \"why\" (what only dev has): {e:#}", c.id))?;
            (c.when, c.proof) = (AFTER.into(), why);
        }
        checks.push(c);
    }
    let list = x["edge_cases"].as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
        anyhow::anyhow!("{pr} has no edge cases: \"edge_cases\": [{{\"case\": \"<the edge case>\", \"checks\": [\"<the checks that cover it>\"]}}]")
    })?;
    let mut edges: Vec<EdgeCase> = vec![];
    for e in list {
        let case = e["case"].as_str().or(e.as_str()).unwrap_or("").trim().to_string();
        if case.is_empty() {
            bail!("{pr}: an edge case with no \"case\"");
        }
        let mut by = strings(&e["checks"]);
        by.extend(strings(&e["check"]));
        if by.is_empty() {
            bail!("{pr}, edge case \"{case}\": name the check that covers it (\"checks\": [\"c1\"])");
        }
        let mut ids = vec![];
        for b in by {
            let Some(c) = checks.iter().find(|c| c.id.eq_ignore_ascii_case(&b)) else {
                bail!("{pr}, edge case \"{case}\": no check {b} (its checks are {})", checks.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(", "));
            };
            ids.push(c.id.clone());
        }
        edges.push(EdgeCase { case, checks: ids });
    }
    Ok((checks, edges))
}

/// Who outside depends on what a predicted PR changes, as the planner
/// found it (`dependents`: what, used by whom, whether it breaks), and how
/// it checked (`outside`). One of them is needed: a PR nothing depends on says so.
fn dependents_of(x: &Value, n: u32, name: &str) -> Result<(Vec<Uses>, String)> {
    let pr = format!("PR {n} ({name})");
    let mut out = vec![];
    for d in x["dependents"].as_array().into_iter().flatten() {
        let s = |k: &str| d[k].as_str().unwrap_or("").trim().to_string();
        let (what, used_by) = (s("what"), s("used_by"));
        if what.is_empty() || used_by.is_empty() {
            bail!("{pr}: a dependent needs \"what\" (what the PR changes that it uses) and \"used_by\" (repo, file, function)");
        }
        out.push(Uses { what, used_by, breaks: d["breaks"].as_bool().unwrap_or(false) });
    }
    let outside = x["outside"].as_str().unwrap_or("").trim().to_string();
    if out.is_empty() && outside.is_empty() {
        bail!(
            "{pr}: say who outside depends on what it changes: \"dependents\": [{{\"what\": \"<what it changes>\", \"used_by\": \"<repo, file, function>\", \"breaks\": true}}], or \"outside\": \"<nothing outside depends on it: what you searched>\""
        );
    }
    Ok((out, outside))
}

/// The predicted PRs in a few lines, as `tower plan prs` prints them for
/// the planner (to put in the plan as they are) and `tower plan show` says.
pub fn said(prs: &[Predicted]) -> String {
    prs.iter()
        .map(|p| {
            let mut s = format!("PR {} · {} → {}: {}\n  {}", p.n, p.repo, p.base, p.title, p.score.line);
            for c in &p.checks {
                s += &format!("\n  check {}: {} (how: {}; evidence: {})", c.id, c.what, c.how, c.evidence);
            }
            for e in &p.edge_cases {
                s += &format!("\n  edge case: {} (covered by {})", e.case, e.checks.join(", "));
            }
            for d in &p.dependents {
                s += &format!("\n  {}: {}", if d.breaks { "BREAKS" } else { "depends on it, still works" }, d.said());
            }
            if p.dependents.is_empty() {
                s += &format!("\n  nothing outside depends on it: {}", p.outside);
            } else if !p.outside.is_empty() {
                s += &format!("\n  checked: {}", p.outside);
            }
            if !p.after.is_empty() {
                s += &format!("\n  after PR {}", p.after.iter().map(u32::to_string).collect::<Vec<_>>().join(", PR "));
            }
            if let Some(k) = &p.pr {
                s += &format!("\n  opened: {k}");
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- the real PR ----

/// The words of a title worth comparing.
fn title_words(t: &str) -> Vec<String> {
    tokens(t).into_iter().filter(|w| w.len() >= 3 && !matches!(w.as_str(), "the" | "and" | "for" | "with" | "into" | "from" | "feat" | "fix" | "chore")).collect()
}

/// A predicted path (`lib/x.js`, `src/**`, `app/help/`, or with the
/// planner's aside: `tests/a.mjs (or a new one)`) covers the real `path`.
pub fn path_covers(predicted: &str, path: &str) -> bool {
    let p = predicted.split(" (").next().unwrap_or("").trim().trim_start_matches("./");
    if p.is_empty() {
        return false;
    }
    match p.find('*') {
        Some(i) => path.starts_with(&p[..i]),
        None if p.ends_with('/') => path.starts_with(p),
        None => path == p,
    }
}

/// How much a real PR (titled `words`, changing `files`) has of a
/// prediction: the distinct words their titles share, and how many of its
/// files the prediction names.
fn evidence(p: &Predicted, words: &[String], files: &[String]) -> (usize, usize) {
    let mut own = title_words(&p.title);
    own.sort();
    own.dedup();
    let shared = own.iter().filter(|w| words.contains(w)).count();
    let covered = files.iter().filter(|f| p.files.iter().any(|x| path_covers(x, f))).count();
    (shared, covered)
}

/// The words two titles must share for a PR to be a prediction on its title alone.
pub const MATCH_WORDS: usize = 2;

/// The prediction a real PR (`repo` as `owner/name`, into `base`, titled
/// `title`, changing `files`: empty when GitHub couldn't say) is: one of
/// the same repo and base not matched yet, and only one it shows it is:
/// its title shares `MATCH_WORDS` words with the prediction's, or at least
/// half its files are the prediction's, or it is into the branch of a
/// release the plan predicts (titled a release, into main, not dev). Of those, the one it has the
/// most of; then the first in order. None: no plan predicted it (a later PR
/// in the same repo never takes a prediction it merely shares a repo with).
pub fn best_match(prs: &[Predicted], repo: &str, base: &str, title: &str, files: &[String]) -> Option<usize> {
    matched(prs, repo, base, title, files, |_| true)
}

/// The prediction a PR found before its plan predicted it is, once a
/// revision does (`plans::Book::late_link`): a free one of its repo and
/// base, as `best_match` takes them, whose own words also name the PR
/// (`names_pr`). Words alone are not enough here: a later prediction of
/// work not opened yet shares its ticket and its scope with every earlier
/// PR of the plan.
pub fn late_match(prs: &[Predicted], repo: &str, base: &str, title: &str, number: u64) -> Option<usize> {
    matched(prs, repo, base, title, &[], |p| names_pr(p, number))
}

/// Whether the prediction's own words (its title, what it changes) name
/// real PR `number` of its repo: `web #41`, `web#41`, `acme/web#41`,
/// `PR #41`, or a bare `(#41)`. After another word (`api #41`) it is
/// another repo's PR, and `#410` is no `#41`.
pub fn names_pr(p: &Predicted, number: u64) -> bool {
    let want = number.to_string();
    let folder = folder_name(&p.repo).to_lowercase();
    let text = format!("{} {}", p.title, p.changes);
    text.match_indices('#').any(|(at, _)| {
        let digits: String = text[at + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits != want {
            return false;
        }
        let before = text[..at].trim_end();
        let word: String = before.chars().rev().take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')).collect::<Vec<_>>().into_iter().rev().collect();
        let word = word.rsplit('/').next().unwrap_or("").to_lowercase();
        word.is_empty() || word == folder || word == "pr"
    })
}

fn matched(prs: &[Predicted], repo: &str, base: &str, title: &str, files: &[String], also: impl Fn(&Predicted) -> bool) -> Option<usize> {
    let name = folder_name(repo);
    let words = title_words(title);
    // Only into the branch it predicts: a release into main is never taken by a PR into dev.
    let same_base = |p: &Predicted| base.trim().is_empty() || p.base.trim().is_empty() || p.base.trim().eq_ignore_ascii_case(base.trim());
    // A release the plan predicts (its title says so) into a branch that isn't dev: the branch is enough.
    // (Not any prediction into a repo's own working branch, `entitlment` and the like.)
    let release = |p: &Predicted| {
        !base.trim().is_empty() && p.base.trim().eq_ignore_ascii_case(base.trim()) && !is_dev(&p.base) && tokens(&p.title).iter().any(|w| w == "release")
    };
    prs.iter()
        .enumerate()
        .filter(|(_, p)| p.pr.is_none() && p.repo.eq_ignore_ascii_case(name) && same_base(p) && also(p))
        .map(|(i, p)| (i, p, evidence(p, &words, files)))
        .filter(|(_, p, (shared, covered))| *shared >= MATCH_WORDS || (*covered > 0 && covered * 2 >= files.len()) || release(p))
        .max_by(|a, b| (a.2.0 + 2 * a.2.1).cmp(&(b.2.0 + 2 * b.2.1)).then(b.0.cmp(&a.0)))
        .map(|(i, _, _)| i)
}

// ---- merging it without asking ----

/// The branches a low-risk PR may be merged into by the tower.
pub fn is_dev(base: &str) -> bool {
    matches!(base.trim().to_lowercase().as_str(), "dev" | "develop" | "development")
}

/// The tower's own merge of a PR, as it went.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Auto {
    /// `merged` or `failed`.
    pub state: String,
    /// Why it failed; how it went.
    pub why: String,
    /// The head commit it was for.
    pub sha: String,
    pub at_ms: u64,
}

/// Where a PR stands with the tower's auto-merge.
#[derive(Debug, Clone, PartialEq)]
pub enum Path {
    /// The setting is off: every merge is the user's.
    Off,
    /// The user's to merge: why.
    Yours(String),
    /// The tower will merge it once this is done: what it waits for.
    Waits(String),
    /// The tower merges it now.
    Ready,
}

/// How far the tower merges PRs into dev itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// `[prs] auto_merge` is off.
    Off,
    /// It is on, and the user hasn't said so since it covers more than
    /// low-risk PRs: their card on it is still to be answered (dismissed is
    /// no answer). Until then only what was merged before is: low-risk PRs
    /// where they had that on (`low_risk`), else none.
    Asked { low_risk: bool },
    On,
}

/// (Tests only: the switch alone doesn't say whether the user was asked.)
#[cfg(test)]
impl From<bool> for Reach {
    fn from(on: bool) -> Reach {
        if on { Reach::On } else { Reach::Off }
    }
}

impl Reach {
    /// It merges some PRs now.
    pub fn merges(self) -> bool {
        !matches!(self, Reach::Off | Reach::Asked { low_risk: false })
    }

    /// The user's answer is still to come.
    pub fn asked(self) -> bool {
        matches!(self, Reach::Asked { .. })
    }

    /// As the windows read it from the state (`auto_merge`, `auto_merge_asked`).
    pub fn of(merges: bool, asked: bool) -> Reach {
        match (asked, merges) {
            (true, low_risk) => Reach::Asked { low_risk },
            (_, true) => Reach::On,
            _ => Reach::Off,
        }
    }
}

/// Why a PR is the user's while that answer is missing.
const UNANSWERED: &str = "you haven't said yet whether the tower may merge every reviewed PR into dev (its card, or Settings)";

/// What auto-merge didn't cover before December 2026, of a PR it would merge
/// now: none of it goes in before the user has answered (`Reach::Asked`).
fn wider(pr: &Pr) -> bool {
    pr.score.as_ref().is_none_or(|s| s.needs_review)
        || pr.review.as_ref().is_none_or(|r| r.rounds > 0 || r.critical > 0)
        || match &pr.validation {
            Some(v) if !v.checks.is_empty() => v.checks.iter().any(|c| c.on_dev() && !c.passed()),
            // Merged on its review and its CI once its session was asked and said nothing.
            _ => pr.asked_validation && pr.validation_wait_ms == 0,
        }
}

/// Whether the tower merges `pr` itself (`reach`, from `[prs] auto_merge`):
/// `path_on`; while the user hasn't answered what it covers now, only what
/// it merged before that (`wider`).
pub fn auto_path(pr: &Pr, reach: impl Into<Reach>) -> Path {
    match (reach.into(), path_on(pr)) {
        (Reach::Off, _) => Path::Off,
        (Reach::On, p) | (_, p @ Path::Yours(_)) => p,
        (Reach::Asked { low_risk }, p) => if low_risk && !wider(pr) { p } else { Path::Yours(UNANSWERED.into()) },
    }
}

/// Whether the tower merges `pr` itself with auto-merge on: every
/// PR into dev whose reviewer agreed at its head and whose CI checks pass,
/// but what stays the user's (`crate::into_dev`): a migration, secrets,
/// money, deleted data; an auth change its reviewer didn't check itself; an
/// infrastructure or deploy change that reaches outside dev; a break nobody
/// has adapted; a flag its reviewer didn't rule on; a hold they set; a check
/// that failed or could have run and didn't, conflicts, a draft, and a merge
/// GitHub refused at this commit. Into main or prod: always the user's.
/// PRs that adapt what it breaks go in first (`into_dev::group`), and
/// nothing but a repair goes into a dev the tower's last merges broke
/// (`crate::dev_health`): a PR waits for that, and is the user's, with why,
/// once they let the card about it go.
///
/// What makes it the user's is said before what it still waits for: a PR
/// waited for is out of their queue, and one that ends up theirs anyway
/// must not hide there.
fn path_on(pr: &Pr) -> Path {
    let (mut yours, mut waits): (Option<String>, Option<String>) = (None, None);
    let mut mine = |s: String| {
        yours.get_or_insert(s);
    };
    let mut wait = |s: String| {
        waits.get_or_insert(s);
    };
    if !pr.open() {
        mine("it isn't open".into());
    }
    if let Some(a) = pr.auto.as_ref().filter(|a| a.state == "failed" && a.sha == pr.head_sha) {
        mine(format!("the tower couldn't merge it: {}", a.why));
    }
    if let Some(h) = &pr.held {
        mine(h.line());
    }
    if !is_dev(&pr.base) {
        mine(if crate::prs::is_prod(&pr.base) {
            format!("it merges into {}: that ships to production", pr.base)
        } else {
            format!("it merges into {}, not dev", if pr.base.is_empty() { "?" } else { &pr.base })
        });
    }
    // What it does that stays the user's, read at its head.
    let agreed = pr.review.as_ref().is_some_and(|r| r.status == "agreed" && !r.sha.is_empty() && !r.outdated(&pr.head_sha));
    match (&pr.score, &pr.impact) {
        (None, _) => mine("it has no review score".into()),
        (_, None) => mine("who depends on what it changes wasn't checked".into()),
        (Some(s), Some(i)) => {
            for (_, stand) in crate::into_dev::stands(pr) {
                match stand {
                    crate::into_dev::Stand::Users(r) => mine(format!("Needs review: {r}")),
                    crate::into_dev::Stand::Unruled(r) if agreed => mine(format!("Needs review: {r}; its reviewer didn't say whether it really does that")),
                    crate::into_dev::Stand::With(with, _) if pr.behind.as_ref().is_none_or(|b| b.with != with) => wait(format!("a look at {}, which adapts what it breaks", with.join(" and "))),
                    crate::into_dev::Stand::Unruled(_) | crate::into_dev::Stand::Free(_) | crate::into_dev::Stand::With(..) => {}
                }
            }
            if i.breaks() && !s.flags.iter().any(|k| k == "breaking") {
                mine(format!("Breaking change: {}", i.breaking().join("; ")));
            }
            if i.sha != pr.head_sha {
                wait("its dependents checked at its head commit".into());
            }
            // The score was read at this commit (a push since may have brought anything).
            if s.sha != pr.head_sha {
                wait("its files read at its head commit".into());
            }
        }
    }
    // Its reviewer: agreed at its head, after however many rounds.
    match &pr.review {
        None => mine("no reviewer looked at it".into()),
        // Agreed on an older commit: what was pushed since waits for its review.
        Some(r) if r.outdated(&pr.head_sha) => wait("its reviewer, for the commits pushed since it agreed".into()),
        // An agreement kept without its commit (by an older tower) may be older than the last push.
        Some(r) if r.status == "agreed" && r.sha.is_empty() => mine("its review doesn't say which commit it agreed on".into()),
        // Agreed on for another branch (its base was changed since), or for one not known: not this merge.
        Some(r) if r.status == "agreed" && r.base != pr.base => mine(match r.base.as_str() {
            "" => format!("whether it was reviewed for {} isn't known", pr.base),
            was => format!("it was reviewed for merging into {was}, and merges into {} now", pr.base),
        }),
        Some(r) => match r.status.as_str() {
            "agreed" => {}
            "reviewing" => wait("its reviewer".into()),
            "changes" => wait("its session, to fix what its reviewer found".into()),
            "ended" => mine(match r.why.as_str() {
                "" => "its review ended without agreement".into(),
                why => format!("its review ended without agreement: {why}"),
            }),
            _ => mine("its reviewer and its session don't agree".into()),
        },
    }
    // How its session validated it.
    let unplanned = pr.score.as_ref().is_some_and(|s| s.planned.is_none());
    match &pr.validation {
        // No plan, nothing reported: its session is asked once, and its answer waited for a while
        // (`Prs::validation_waited`). None came: its reviewer and its CI are what it is merged on.
        v if unplanned && v.as_ref().is_none_or(|v| v.checks.is_empty()) => {
            if !pr.waiting || !pr.asked_validation || pr.validation_wait_ms > 0 {
                wait("its session to report how it validated it (tower validate)".into());
            }
        }
        None => mine("its plan lists no checks for it".into()),
        Some(v) if v.checks.is_empty() => mine("its plan lists no checks for it".into()),
        Some(v) if v.any_bad() => mine(format!("{}: {}", if unplanned { "its checks didn't all pass" } else { "planned checks missing" }, v.missing_line())),
        Some(v) if !v.missing().is_empty() => wait(format!("its planned checks ({})", v.missing().iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(", "))),
        Some(_) => {}
    }
    // The PRs it goes in with, and a dev that works.
    if let Some(b) = &pr.behind {
        if !b.yours.is_empty() {
            mine(b.yours.clone());
        }
        if !b.waits.is_empty() {
            wait(b.waits.clone());
        }
    }
    if !pr.undoes.is_empty() {
        mine(pr.undoes.clone());
    }
    if !pr.dev_broken.is_empty() && pr.dev_held.is_empty() {
        wait(format!("{} to work again ({})", pr.base, pr.dev_broken));
    }
    if pr.draft {
        mine("it's a draft".into());
    }
    if pr.mergeable == "conflicting" {
        mine("it has conflicts".into());
    }
    // One it had at this commit and hasn't now: what is left says nothing of it.
    let gone = pr.had.as_ref().filter(|h| h.sha == pr.head_sha && !h.gone.is_empty());
    if let Some(h) = gone {
        let names = h.gone.join(", ");
        match h.late {
            true => mine(format!("a check it had is gone and didn't come back ({names})")),
            false => wait(format!("a check it had to come back ({names})")),
        }
    }
    match pr.checks.state.as_str() {
        "failing" => mine("its checks fail".into()),
        "none" if gone.is_some() => {}
        "none" if pr.checks.skipped > 0 => mine(format!("no check ran on it ({})", crate::prs::skipped_words(pr.checks.skipped))),
        "none" => mine("no checks ran on it".into()),
        "pending" => wait("its checks".into()),
        _ => {}
    }
    if pr.mergeable != "mergeable" {
        wait("GitHub to say it merges cleanly".into());
    }
    if let Some(b) = crate::prs::gate(pr).blocked {
        mine(b);
    }
    match (yours, waits) {
        (Some(y), _) => Path::Yours(y),
        (None, Some(w)) => Path::Waits(w),
        // The tower would merge it now, and nobody is to say when that dev works again.
        (None, None) if !pr.dev_held.is_empty() => Path::Yours(pr.dev_held.clone()),
        (None, None) => Path::Ready,
    }
}

/// What the user decides about: the PRs as they are, but those the tower
/// is on its way to merging itself (`Waits`, `Ready`) wait for nobody.
pub fn for_the_user(prs: &[Pr], reach: impl Into<Reach>) -> Vec<Pr> {
    let on = reach.into();
    prs.iter()
        .map(|p| match auto_path(p, on) {
            Path::Waits(_) | Path::Ready if p.waiting => Pr { waiting: false, ..p.clone() },
            _ => p.clone(),
        })
        .collect()
}

/// A score's line as a card says it: what it needs the user's eyes for,
/// without the files in brackets ("Needs review: a database migration;
/// infrastructure; and 1 more"). The files are in the warning of the merge itself.
pub fn short(line: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0usize);
    for c in line.chars() {
        match c {
            '(' => {
                depth += 1;
                if depth == 1 {
                    out.truncate(out.trim_end().len());
                }
            }
            ')' if depth > 0 => depth -= 1,
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// What a PR's card says of the tower's auto-merge, when there is
/// anything to say: it was merged by the tower, it will be, or why not.
pub fn auto_line(pr: &Pr, on: impl Into<Reach>) -> Option<String> {
    if let Some(a) = pr.auto.as_ref().filter(|a| a.state == "merged") {
        return Some(format!("The tower merged it: {}", a.why));
    }
    match auto_path(pr, on) {
        Path::Off => pr.score.as_ref().filter(|s| !s.needs_review && is_dev(&pr.base)).map(|_| "Auto-merge is off: yours to merge.".to_string()),
        Path::Waits(w) => Some(format!("The tower merges it itself after {w}.")),
        Path::Ready => Some("The tower is merging it.".into()),
        // Its score's line says it already.
        Path::Yours(why) if pr.score.as_ref().is_some_and(|s| s.needs_review && s.line == why) => None,
        Path::Yours(why) => Some(format!("Yours to merge: {}.", why.trim_end_matches('.'))),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    fn ev(title: &str, changes: &str, files: &[&str]) -> Evidence {
        Evidence { title: title.into(), changes: changes.into(), files: files.iter().map(|f| f.to_string()).collect(), ..Default::default() }
    }

    /// A plan leaves a check for dev only with what dev alone has; its reviewer reads that reason.
    #[test]
    fn a_plan_says_why_a_check_waits_for_dev() {
        let of = |how: &str, why: Value| {
            let check = serde_json::json!({ "what": "the totals match", "how": how, "evidence": "a screenshot", "when": "after_merge", "why": why });
            validation_of(&serde_json::json!({ "checks": [check], "edge_cases": [{ "case": "an empty cart", "checks": ["c1"] }] }), 1, "Totals")
        };
        let (checks, _) = of("open /cart on dev", "only dev has the orders".into()).unwrap();
        assert_eq!((checks[0].when.as_str(), checks[0].proof.as_str(), checks[0].status.as_str()), (AFTER, "only dev has the orders", PLANNED));
        let e = of("open /cart on dev", Value::Null).unwrap_err().to_string();
        assert!(e.contains("check c1") && e.contains("\"why\"") && e.contains("say what only dev has"), "{e}");
        assert!(of("npm test on the deployed dev", "only dev has the orders".into()).is_err());
    }

    #[test]
    fn a_score_is_said_on_a_card_without_its_files() {
        assert_eq!(short("Needs review: a database migration (src/migrations/0042-x.ts); infrastructure (.github/workflows/a.yml and 2 more); and 1 more"), "Needs review: a database migration; infrastructure; and 1 more");
        assert_eq!(short("Low risk: no migration, breaking change, secrets, infrastructure or auth"), "Low risk: no migration, breaking change, secrets, infrastructure or auth");
        assert_eq!(short("Needs review: a release (dev (3 PRs) into main)"), "Needs review: a release");
    }

    #[test]
    fn a_migration_needs_review_and_a_plain_ui_change_is_low_risk() {
        let m = score(&ev("Add the orders table", "A table for orders, read by the API.", &["db/migrations/0042_orders.sql", "src/orders/model.ts"]));
        assert!(m.needs_review);
        assert_eq!(m.flags, ["migration"]);
        assert_eq!(m.line, "Needs review: a database migration (db/migrations/0042_orders.sql)");
        let ui = score(&ev("Show the order total on the cart page", "The cart shows the total, styled like the rest.", &["src/components/Cart.tsx", "src/styles/cart.css"]));
        assert!(!ui.needs_review, "{ui:?}");
        assert_eq!(ui.line, LOW_LINE);
        assert_eq!((ui.word(), ui.reason()), ("Low risk", "no migration, breaking change, secrets, infrastructure or auth"));
        assert_eq!((m.word(), m.reason()), ("Needs review", "a database migration (db/migrations/0042_orders.sql)"));
    }

    #[test]
    fn what_the_planner_declares_counts_first_and_said_as_not_done_doesnt() {
        let declared = Evidence { title: "Orders API v2".into(), migration: true, breaking: "renames the total field to amount".into(), ..Default::default() };
        let s = score(&declared);
        assert_eq!(s.flags, ["migration", "breaking"]);
        assert_eq!(s.line, "Needs review: a database migration (the plan says so); a breaking change (renames the total field to amount)");
        // "No migration", "without breaking changes": not a reason.
        let calm = score(&ev("Tidy the cart", "No migration, no breaking change, without new dependencies.", &["src/Cart.tsx"]));
        assert!(!calm.needs_review, "{calm:?}");
        // Renaming a button isn't renaming something public; renaming a field is.
        assert!(!score(&ev("Rename the Save button to Submit", "", &[])).needs_review);
        let renamed = score(&ev("Orders", "Renames the total field in the response to amount.", &[]));
        assert_eq!(renamed.flags, ["breaking"], "{renamed:?}");
        // A release build isn't a release; a release is.
        assert!(!score(&ev("Faster release build", "", &[])).needs_review);
        assert_eq!(score(&ev("release: dev into main", "", &[])).flags, ["deploy"]);
        // The escalate list in the planner's words, filed by its kind.
        let e = Evidence { title: "Webhooks".into(), escalate: vec!["a new AWS SQS queue".into(), "something only the user knows".into()], ..Default::default() };
        assert_eq!(score(&e).flags, ["infrastructure", "escalate"]);
    }

    /// A file its reviewer may vouch for, and that is about money too: both are asked about.
    #[test]
    fn a_file_counts_under_every_kind() {
        for (f, kinds) in [
            ("terraform/billing/stripe.tf", vec!["infrastructure", "money"]),
            ("infra/payments/queue.ts", vec!["infrastructure", "money"]),
            ("src/auth/payments.ts", vec!["auth", "money"]),
            ("src/login/pricing.ts", vec!["auth", "money"]),
            ("terraform/auth/pool.tf", vec!["auth", "infrastructure"]),
            ("db/migrations/20261201_payments.sql", vec!["migration", "money"]),
            ("terraform/main.tf", vec!["infrastructure"]),
            ("src/billing/total.ts", vec!["money"]),
            ("src/auth/payments.spec.ts", vec![]),
        ] {
            let mut found = real_score("Orders", &[f.into()]).flags;
            found.sort();
            assert_eq!(found, kinds, "{f}");
        }
    }

    #[test]
    fn files_say_what_nobody_said() {
        let kind = |p: &str| file_kind(p);
        for (p, k) in [
            ("db/migrations/20261113_add_orders.sql", Some("migration")),
            ("prisma/schema.prisma", Some("migration")),
            ("api/openapi.yaml", Some("breaking")),
            ("proto/orders.proto", Some("breaking")),
            (".env.production", Some("secrets")),
            (".env.example", None),
            ("infra/main.tf", Some("infrastructure")),
            (".github/workflows/deploy.yml", Some("infrastructure")),
            ("serverless.yml", Some("infrastructure")),
            ("Dockerfile", Some("infrastructure")),
            ("src/auth/session.ts", Some("auth")),
            ("src/components/AuthProvider.tsx", Some("auth")),
            ("src/pages/sign-in.tsx", Some("auth")),
            ("src/components/AuthorCard.tsx", None),
            ("src/billing/invoice.ts", Some("money")),
            ("package.json", Some("dependencies")),
            ("package-lock.json", None),
            ("src/components/Cart.tsx", None),
            ("README.md", None),
            // A test of a migration, or under a database folder, is a test (20 Nov: #1621).
            ("src/core/database/additive-migrations.spec.ts", None),
            ("db/migrations/__tests__/0042.test.ts", None),
            ("src/db/migration_test.go", None),
            ("tests/fixtures/seed.sql", None),
            ("app/src/test/java/MigrationTest.java", None),
            ("src/auth/session.test.ts", None),
            ("src/billing/invoice.spec.ts", None),
            ("tests/fixtures/server.pem", Some("secrets")),
            ("spec/.env.production", Some("secrets")),
            // What runs is still what it is.
            ("src/core/database/additive-migrations.ts", Some("migration")),
            ("src/core/database/migrations/0278_rename.sql", Some("migration")),
            ("src/testing/auth.ts", Some("auth")),
        ] {
            assert_eq!(kind(p), k, "{p}");
        }
        assert!(is_test_file("src/a.spec.ts") && is_test_file("pkg/x_test.go") && is_test_file("tests/test_orders.py") && is_test_file("e2e/login.cy.ts"));
        assert!(!is_test_file("src/latest.ts") && !is_test_file("src/contest/entry.ts") && !is_test_file("src/specials.ts"));
        // A PR whose only "migration" is its test needs no review for it.
        let s = score(&ev("Slack", "", &["src/core/viewer-support/slack.ts", "src/core/database/additive-migrations.spec.ts"]));
        assert!(!s.flags.iter().any(|f| f == "migration"), "{:?}", s.reasons);
        let s = score(&ev("UI", "", &["src/a.tsx", "db/migrations/1.sql", "db/migrations/2.sql", ".github/workflows/ci.yml"]));
        assert_eq!(s.reasons, ["a database migration (db/migrations/1.sql and 1 more)", "infrastructure (.github/workflows/ci.yml)"]);
    }

    fn draft_repos() -> Vec<String> {
        vec!["/w/eyz/eyz-customer-support".into(), "/w/eyz/eyzflow-admin-dashboard".into()]
    }

    /// The plan of the validation: a migration PR and a plain UI PR.
    pub(crate) fn two_prs() -> Value {
        json!({ "prs": [
            { "repo": "eyz-customer-support", "title": "Store each message's translation", "changes": "A translations table and the endpoint that fills it.",
              "files": ["db/migrations/0042_message_translations.sql", "src/messages/translate.ts"], "migration": true,
              "checks": [
                { "id": "c1", "what": "The migration creates message_translations and rolls back cleanly", "how": "npm run db:migrate, then npm run db:rollback, on a scratch database", "evidence": "the migrate and rollback output" },
                { "id": "c2", "what": "The endpoint stores one translation per message and language", "how": "add src/messages/translate.test.ts and run npm test -- translate", "evidence": "test output" },
                { "id": "c3", "what": "On dev, translating a real message stores its row", "how": "after the deploy to dev, call the endpoint for one message and query the table", "evidence": "the response and the row, in a log" },
              ],
              "edge_cases": [
                { "case": "A message already translated: no second row", "checks": ["c2"] },
                { "case": "An unsupported language is refused", "checks": ["c2"] },
                { "case": "Rolling back after rows exist", "checks": ["c1"] },
              ],
              "dependents": [{ "what": "GET /v1/messages and its response", "used_by": "eyzflow-admin-dashboard src/inbox/api.ts loadMessages", "breaks": false }],
              "outside": "rg over ~/Work for /v1/messages and message_translations: the field is added, nothing is renamed or removed" },
            { "repo": "eyzflow-admin-dashboard", "title": "Show translated messages in the inbox", "changes": "The inbox shows each message's translation under it, with a toggle.",
              "files": ["src/inbox/MessageRow.tsx", "src/inbox/TranslationToggle.tsx"], "after": [1],
              "checks": [
                { "id": "c1", "what": "Each message shows its translation, and the toggle shows the original", "how": "add src/inbox/MessageRow.test.tsx and run npm test -- MessageRow", "evidence": "test output" },
                { "id": "c2", "what": "On dev, the inbox shows translated messages to a German-speaking agent", "how": "open the inbox on dev as that agent and toggle one message", "evidence": "two screenshots: translated and original" },
              ],
              "edge_cases": [
                { "case": "A message with no translation yet shows the original, no empty line", "checks": ["c1"] },
                { "case": "A very long message wraps, nothing is cut", "checks": ["c2"] },
              ],
              "outside": "rg over ~/Work for MessageRow and TranslationToggle: only the inbox uses them" },
        ]})
    }

    #[test]
    fn the_planners_list_is_checked_against_the_draft_and_scored() {
        let prs = check(&two_prs(), &draft_repos()).unwrap();
        assert_eq!(prs.len(), 2);
        assert_eq!((prs[0].n, prs[0].repo.as_str(), prs[0].base.as_str()), (1, "eyz-customer-support", "dev"), "dev when not said");
        assert!(prs[0].score.needs_review && prs[0].score.flags == ["migration"], "{:?}", prs[0].score);
        assert_eq!(prs[0].score.line, "Needs review: a database migration (db/migrations/0042_message_translations.sql)");
        assert!(!prs[1].score.needs_review, "{:?}", prs[1].score);
        assert_eq!((prs[1].after.as_slice(), prs[1].files.len()), ([1].as_slice(), 2));
        // The list alone reads too; a whole path is its folder's name.
        let ok_checks = json!([{ "what": "w", "how": "h", "evidence": "e" }]);
        let ok_edges = json!([{ "case": "c", "check": "c1" }]);
        let bare = json!([{ "repo": "/w/eyz/eyzflow-admin-dashboard/", "title": "x", "base": "main", "files": "a.tsx, b.tsx", "checks": ok_checks, "edge_cases": ok_edges, "outside": "nothing" }]);
        let p = check(&bare, &draft_repos()).unwrap();
        assert_eq!((p[0].repo.as_str(), p[0].base.as_str(), p[0].files.len()), ("eyzflow-admin-dashboard", "main", 2));
        // What can't be.
        assert!(check(&json!({"prs":[{"repo":"nope","title":"x"}]}), &draft_repos()).unwrap_err().to_string().contains("isn't one of the draft's (eyz-customer-support, eyzflow-admin-dashboard)"));
        assert!(check(&json!({"prs":[{"repo":"eyz-customer-support"}]}), &draft_repos()).unwrap_err().to_string().contains("no title"));
        assert!(check(&json!({"prs":[{"repo":"eyz-customer-support","title":"x","after":[4]}]}), &draft_repos()).is_err());
        assert!(check(&json!({"nope":1}), &draft_repos()).is_err());
        // Each PR's validation: its checks (ids given or numbered), its edge cases tied to them, none reported yet.
        assert_eq!(prs[0].checks.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["c1", "c2", "c3"]);
        assert_eq!((prs[0].checks[0].how.as_str(), prs[0].checks[0].status.as_str()), ("npm run db:migrate, then npm run db:rollback, on a scratch database", PLANNED));
        assert_eq!(prs[0].edge_cases[2], EdgeCase { case: "Rolling back after rows exist".into(), checks: vec!["c1".into()] });
        assert_eq!((prs[1].checks.len(), prs[1].edge_cases.len()), (2, 2));
        assert_eq!(p[0].checks[0].id, "c1", "numbered when not given");
        let v = prs[1].validation();
        assert_eq!((v.all_passed(), v.missing().len(), v.line().as_str()), (false, 2, "Checks missing: c1 Each message shows its translation, and the toggle shows the… (not reported yet), c2 On dev, the inbox shows translated messages to a German-spea… (not reported yet) (0 of 2 passed)"));
        // What the planner must give: checks with what, how and evidence; edge cases each covered by a check.
        let one = |checks: Value, edges: Value| check(&json!([{ "repo": "eyz-customer-support", "title": "x", "checks": checks, "edge_cases": edges, "outside": "nothing" }]), &draft_repos());
        assert!(one(json!([]), ok_edges.clone()).unwrap_err().to_string().contains("has no checks: say how it is validated for sure"));
        assert!(one(json!([{ "what": "w", "evidence": "e" }]), ok_edges.clone()).unwrap_err().to_string().contains("check c1: no \"how\""));
        assert!(one(json!([{ "what": "w", "how": "h" }]), ok_edges.clone()).unwrap_err().to_string().contains("no \"evidence\""));
        assert!(one(ok_checks.clone(), json!([])).unwrap_err().to_string().contains("has no edge cases"));
        assert!(one(ok_checks.clone(), json!([{ "case": "c" }])).unwrap_err().to_string().contains("name the check that covers it"));
        assert!(one(ok_checks.clone(), json!([{ "case": "c", "checks": ["c7"] }])).unwrap_err().to_string().contains("no check c7 (its checks are c1)"));
        assert!(one(json!([{ "id": "a", "what": "w", "how": "h", "evidence": "e" }, { "id": "A", "what": "w", "how": "h", "evidence": "e" }]), ok_edges.clone()).unwrap_err().to_string().contains("two checks are"));
        let said = said(&prs);
        assert!(said.contains("\n  check c1: The migration creates message_translations and rolls back cleanly (how: npm run db:migrate"), "{said}");
        assert!(said.contains("\n  edge case: Rolling back after rows exist (covered by c1)"), "{said}");
        assert!(said.contains("PR 1 · eyz-customer-support → dev: Store each message's translation\n  Needs review: a database migration"), "{said}");
        assert!(said.contains("PR 2 · eyzflow-admin-dashboard → dev: Show translated messages in the inbox\n  Low risk:") && said.contains("after PR 1"), "{said}");
    }

    #[test]
    fn the_searchs_breaking_reason_goes_once_cleared_and_every_other_reason_stays() {
        let found = Score {
            needs_review: true,
            line: "Needs review: a breaking change (removes x, used by web a.ts:1)".into(),
            reasons: vec!["a breaking change (removes x, used by web a.ts:1)".into()],
            flags: vec!["breaking".into()],
            from_impact: true,
            ..Default::default()
        };
        let files = real_score("Pace the model calls", &[".github/workflows/release.yml".into(), "src/pace.go".into()]);
        assert!(files.needs_review && !files.flags.contains(&"breaking".to_string()), "{files:?}");
        // Marked as the search's through a union and a combine; gone without it, the rest as it was.
        let s = combine(None, &union(&files, &found), "h1");
        assert!(s.from_impact && s.flags.contains(&"breaking".to_string()), "{s:?}");
        let w = without_impact(&s, None);
        assert_eq!((w.flags.clone(), w.reasons.clone(), w.needs_review, w.from_impact), (files.flags.clone(), files.reasons.clone(), true, false));
        assert!(!w.line.contains("breaking change") && w.line.starts_with("Needs review: "), "{}", w.line);
        // Nothing else left: low risk.
        assert_eq!(without_impact(&found, None).line, LOW_LINE);
        // A score from before the mark: known by what the search said then, else kept.
        let mut old = s.clone();
        old.from_impact = false;
        assert_eq!(without_impact(&old, None), old);
        assert_eq!(without_impact(&old, Some("a breaking change (something else)")), old);
        assert_eq!(without_impact(&old, Some("a breaking change (removes x, used by web a.ts:1)")).flags, files.flags);
        // A breaking reason its files give (an API contract) is theirs: it stays.
        let proto = union(&real_score("Orders v2", &["proto/orders.proto".into()]), &found);
        assert!(!proto.from_impact && proto.flags == ["breaking"], "{proto:?}");
        assert_eq!(without_impact(&proto, None), proto);
    }

    #[test]
    fn a_planned_pr_says_who_depends_on_it_and_one_that_breaks_them_is_a_breaking_change() {
        let base = || json!({ "repo": "eyz-customer-support", "title": "Messages carry their translation", "changes": "The messages response sends the translation under a new key.",
            "checks": [{ "what": "the dashboard still reads it", "how": "npx tsc --noEmit in eyzflow-admin-dashboard, then npm test -- inbox", "evidence": "the output" }],
            "edge_cases": [{ "case": "an old client", "checks": ["c1"] }] });
        // Nothing said about who depends on it: refused.
        assert!(check(&json!([base()]), &draft_repos()).unwrap_err().to_string().contains("say who outside depends on what it changes"));
        // A dependent it breaks: a breaking change, naming what breaks and who uses it.
        let mut b = base();
        b["dependents"] = json!([
            { "what": "the response field translated_text", "used_by": "eyzflow-admin-dashboard src/inbox/api.ts loadMessages", "breaks": true },
            { "what": "GET /v1/messages", "used_by": "eyz-mobile src/sync.kt syncAll", "breaks": false },
        ]);
        b["outside"] = json!("rg over ~/Work for translated_text and /v1/messages");
        let p = check(&json!([b]), &draft_repos()).unwrap();
        assert!(p[0].score.needs_review && p[0].score.flags == ["breaking"], "{:?}", p[0].score);
        assert_eq!(p[0].score.line, "Needs review: a breaking change (the response field translated_text, used by eyzflow-admin-dashboard src/inbox/api.ts loadMessages)");
        let text = said(&p);
        assert!(text.contains("BREAKS: the response field translated_text, used by eyzflow-admin-dashboard src/inbox/api.ts loadMessages"), "{text}");
        assert!(text.contains("depends on it, still works: GET /v1/messages, used by eyz-mobile src/sync.kt syncAll") && text.contains("checked: rg over ~/Work"), "{text}");
        // Dependents it doesn't break, or none at all (said so): not a breaking change.
        let mut fine = base();
        fine["outside"] = json!("rg over ~/Work for translated_text: nothing outside reads it");
        let p = check(&json!([fine]), &draft_repos()).unwrap();
        assert!(!p[0].score.flags.contains(&"breaking".to_string()), "{:?}", p[0].score);
        assert!(said(&p).contains("nothing outside depends on it: rg over ~/Work for translated_text"));
        // A dependent needs what and who.
        let mut bad = base();
        bad["dependents"] = json!([{ "what": "x" }]);
        assert!(check(&json!([bad]), &draft_repos()).unwrap_err().to_string().contains("\"used_by\""));
    }

    /// p6 (2026-11-19): its release PR 3 (MediaRoom dev → main) was taken by
    /// #1592, a spec-only fix into dev that came first.
    #[test]
    fn a_predicted_path_covers_the_files_it_names() {
        assert!(path_covers("lib/support/helpPages.js", "lib/support/helpPages.js"));
        assert!(path_covers("tests/support-help.test.mjs (or a new tests/support-help-cache.test.mjs)", "tests/support-help.test.mjs"));
        assert!(path_covers("src/messages/**", "src/messages/a/b.ts") && path_covers("app/help/", "app/help/x.js") && path_covers("./a.js", "a.js"));
        assert!(!path_covers("lib/support/helpPages.js", "lib/support/helpPages.json") && !path_covers("", "a") && !path_covers("app/help/", "app/helpers.js"));
    }

    #[test]
    fn a_release_into_main_is_never_taken_by_a_pr_into_dev() {
        let pred = |n: u32, repo: &str, base: &str, title: &str| Predicted { n, repo: repo.into(), base: base.into(), title: title.into(), ..Default::default() };
        let mut prs = vec![
            pred(1, "eyz-mediaroom-serverless", "dev", "feat(storefront-users): filter the users list by access, watch history and plan"),
            pred(2, "eyzflow", "dev", "feat(storefront-users): filter viewers by access, watch history and plan"),
            pred(3, "eyz-mediaroom-serverless", "main", "release: eyz-mediaroom-serverless dev → main (storefront users filter)"),
            pred(4, "eyzflow", "main", "release: eyzflow dev → main (storefront users filter)"),
        ];
        prs[0].pr = Some("eyzhub/eyz-mediaroom-serverless#1591".into());
        prs[1].pr = Some("eyzhub/eyzflow#972".into());
        // The spec fix into dev: every dev prediction of the repo is taken, and the release is into main: none.
        assert_eq!(best_match(&prs, "eyzhub/eyz-mediaroom-serverless", "dev", "test(storefront-users): type the filter spec's stubs so tsc on specs passes", &[]), None);
        // The real release into main: PR 3, and the other repo's release stays for its own.
        assert_eq!(best_match(&prs, "eyzhub/eyz-mediaroom-serverless", "main", "release: eyz-mediaroom-serverless dev → main (storefront users filter)", &[]), Some(2));
        assert_eq!(best_match(&prs, "eyzhub/eyzflow", "main", "release: eyzflow dev → main", &[]), Some(3));
        // Base names in another case are the same branch; a PR into another branch than any predicted: none.
        assert_eq!(best_match(&prs, "eyzhub/eyzflow", "Main", "anything", &[]), Some(3));
        assert_eq!(best_match(&prs, "eyzhub/eyzflow", "staging", "release: eyzflow dev → main", &[]), None);
    }

    #[test]
    fn a_real_pr_finds_its_prediction_and_is_scored_on_its_own_files_too() {
        let mut prs = check(&two_prs(), &draft_repos()).unwrap();
        prs.push(Predicted { n: 3, repo: "eyzflow-admin-dashboard".into(), base: "dev".into(), title: "Settings page for translation language".into(), ..Default::default() });
        // The same repo, the closest title.
        assert_eq!(best_match(&prs, "eyzhub/eyzflow-admin-dashboard", "dev", "feat: translated messages in the inbox", &[]), Some(1));
        assert_eq!(best_match(&prs, "eyzhub/eyzflow-admin-dashboard", "dev", "language settings page", &[]), Some(2));
        assert_eq!(best_match(&prs, "eyzhub/other", "dev", "anything", &[]), None);
        prs[1].pr = Some("eyzhub/eyzflow-admin-dashboard#7".into());
        // Matched once: the inbox prediction is taken, and a title that shares nothing with what's left takes nothing.
        assert_eq!(best_match(&prs, "eyzhub/eyzflow-admin-dashboard", "dev", "translated messages", &[]), None, "a prediction is matched once");
        assert_eq!(best_match(&prs, "eyzhub/eyzflow-admin-dashboard", "dev", "Settings: translation language", &[]), Some(2));
        // Its own files: low risk as predicted; or a migration the plan didn't predict.
        let ui = &prs[1].score;
        let same = combine(Some(ui), &real_score("Show translated messages", &["src/inbox/MessageRow.tsx".into()]), "abc");
        assert!(!same.needs_review && same.sha == "abc");
        let worse = combine(Some(ui), &real_score("Show translated messages", &["src/inbox/MessageRow.tsx".into(), "db/migrations/0043_flags.sql".into()]), "def");
        assert!(worse.needs_review);
        assert_eq!(worse.line, "Needs review: a database migration (db/migrations/0043_flags.sql), which the plan didn't predict");
        // No plan: its own files alone.
        let alone = combine(None, &real_score("Infra", &["infra/main.tf".into()]), "x");
        assert_eq!((alone.needs_review, alone.line.as_str()), (true, "Needs review: infrastructure (infra/main.tf)"));
        assert_eq!(files_of(&json!({"files":[{"path":"a.ts","additions":3},{"path":"b.sql"}]})), ["a.ts", "b.sql"]);
    }

    fn low_pr(base: &str) -> Pr {
        Pr {
            repo: "o/app".into(),
            number: 7,
            base: base.into(),
            head_sha: "abc".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            waiting: true,
            checks: crate::prs::Checks { state: "passing".into(), passed: 1, total: 1, ..Default::default() },
            review: Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "abc".into(), ..Default::default() }),
            score: Some(Score { line: LOW_LINE.into(), planned: Some("p1#2".into()), sha: "abc".into(), ..Default::default() }),
            validation: Some(Validation {
                checks: vec![Check { id: "c1".into(), what: "It works".into(), how: "npm test".into(), evidence: "test output".into(), status: PASSED.into(), ..Default::default() }],
                edge_cases: vec![EdgeCase { case: "empty".into(), checks: vec!["c1".into()] }],
            }),
            impact: Some(crate::impact::Impact { sha: "abc".into(), searched: vec!["shop-web".into()], ..Default::default() }),
            ..Default::default()
        }
    }

    /// A PR into dev that no plan predicted merges by itself (auto-merge on)
    /// once its CI passes, its reviewer agreed, nothing of it is the user's,
    /// and its session reported how it validated it, or was asked and didn't
    /// answer in time. A migration, one into main and one with red CI don't.
    #[test]
    fn an_unplanned_low_risk_pr_into_dev_with_green_ci_and_a_clean_review_merges_by_itself() {
        // Scored on its own files only (no prediction), as the tower scores a PR it finds.
        let unplanned = |base: &str, files: &[&str]| {
            let mut p = low_pr(base);
            let mut s = combine(None, &real_score("fix(dates): day first in the invitation email", &files.iter().map(|f| f.to_string()).collect::<Vec<_>>()), "abc");
            assert_eq!(s.planned, None);
            s.sha = "abc".into();
            p.score = Some(s);
            p.validation = None;
            p
        };
        let files = ["src/shared/utils/date/date-text.ts", "src/shared/utils/date/date-text.test.ts"];
        let mut pr = unplanned("dev", &files);
        assert!(!pr.score.as_ref().unwrap().needs_review, "{:?}", pr.score);
        // While its session is on it, or was just asked, the tower waits for its validation; no answer: its review and its CI decide.
        assert!(matches!(auto_path(&pr, true), Path::Waits(_)), "about to be asked");
        pr.asked_validation = true;
        assert!(matches!(auto_path(&Pr { validation_wait_ms: 1, ..pr.clone() }, true), Path::Waits(_)), "asked: its answer is waited for");
        assert!(matches!(auto_path(&Pr { asked_validation: false, draft: true, ..pr.clone() }, true), Path::Yours(_)), "a draft isn't asked about");
        assert_eq!(auto_path(&Pr { waiting: false, ..pr.clone() }, true), Path::Waits("its session to report how it validated it (tower validate)".into()));
        assert_eq!(auto_path(&pr, true), Path::Ready);
        // Its session reports its own checks with evidence (`tower validate <pr> "<what>" passed --evidence …`): it merges by itself.
        let v = pr.validation.get_or_insert_with(Default::default);
        v.report_own("the date formatter test", "passed", "12 passed", "t1s1", 1).unwrap();
        v.report_own("type check", "passed", "tsc --noEmit: exit 0", "t1s1", 2).unwrap();
        assert!(v.report_own("x", "passed", "", "t1s1", 3).is_err(), "evidence is needed");
        assert_eq!(auto_path(&pr, true), Path::Ready);
        assert_eq!(auto_path(&pr, false), Path::Off, "only with auto-merge on");
        assert_eq!(auto_line(&pr, true).as_deref(), Some("The tower is merging it."));
        // A check that didn't pass: the user's.
        let mut bad = pr.clone();
        bad.validation.as_mut().unwrap().report_own("the invitation email", "failed", "the date is month first", "t1s1", 4).unwrap();
        assert!(matches!(auto_path(&bad, true), Path::Yours(w) if w.starts_with("its checks didn't all pass")));
        let with_checks = |mut p: Pr| {
            p.validation = pr.validation.clone();
            auto_path(&p, true)
        };
        // A migration (on its own files): needs review, the user's.
        assert!(matches!(with_checks(unplanned("dev", &["db/migrations/0043_dates.sql"])), Path::Yours(w) if w.starts_with("Needs review: a database migration")));
        // Into main (a release among them): the user's.
        assert_eq!(with_checks(unplanned("main", &files)), Path::Yours("it merges into main: that ships to production".into()));
        // Red CI, or none at all: the user's.
        assert_eq!(with_checks(Pr { checks: crate::prs::Checks { state: "failing".into(), ..Default::default() }, ..unplanned("dev", &files) }), Path::Yours("its checks fail".into()));
        assert_eq!(with_checks(Pr { checks: crate::prs::Checks { state: "none".into(), ..Default::default() }, ..unplanned("dev", &files) }), Path::Yours("no checks ran on it".into()));
        // No reviewer, or one that didn't agree: the user's. One that agreed after a round of fixes: merged.
        assert_eq!(with_checks(Pr { review: None, ..unplanned("dev", &files) }), Path::Yours("no reviewer looked at it".into()));
        assert!(matches!(with_checks(Pr { review: Some(crate::reviews::Brief { status: "stuck".into(), rounds: 3, critical: 1, ..Default::default() }), ..unplanned("dev", &files) }), Path::Yours(_)));
        assert_eq!(with_checks(Pr { review: Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "abc".into(), rounds: 1, critical: 1, ..Default::default() }), ..unplanned("dev", &files) }), Path::Ready);
        // Auth, by a file's name: its reviewer didn't rule on it. New dependencies hold nothing.
        assert!(matches!(with_checks(unplanned("dev", &["src/auth/login.ts"])), Path::Yours(w) if w.starts_with("Needs review")));
        assert_eq!(with_checks(unplanned("dev", &["package.json"])), Path::Ready);
    }

    #[test]
    fn a_planned_pr_into_dev_that_passed_everything_merges_by_itself_and_what_holds_one_is_said() {
        let pr = low_pr("dev");
        assert_eq!(auto_path(&pr, true), Path::Ready);
        assert_eq!(auto_path(&pr, false), Path::Off, "the setting is off: the user's");
        let with = |f: &dyn Fn(&mut Pr)| {
            let mut p = low_pr("dev");
            f(&mut p);
            auto_path(&p, true)
        };
        assert_eq!(auto_path(&low_pr("main"), true), Path::Yours("it merges into main: that ships to production".into()));
        assert_eq!(auto_path(&low_pr("feature/x"), true), Path::Yours("it merges into feature/x, not dev".into()));
        assert!(matches!(with(&|p| p.score = Some(score(&ev("x", "", &["db/migrations/1.sql"])))), Path::Yours(w) if w.starts_with("Needs review: a database migration")));
        // No plan, and its session, asked, reported nothing of how it validated it: its review and its CI decide.
        let unreported = |p: &mut Pr| {
            (p.score.as_mut().unwrap().planned, p.validation) = (None, None);
            (p.asked_validation, p.validation_wait_ms) = (true, 1);
        };
        assert_eq!(with(&|p| { unreported(p); p.validation_wait_ms = 0; }), Path::Ready);
        // Its answer is waited for only where it decides: not without a reviewer, or on failing checks.
        assert!(matches!(with(&unreported), Path::Waits(_)));
        assert_eq!(with(&|p| { unreported(p); p.review = None; }), Path::Yours("no reviewer looked at it".into()));
        assert_eq!(with(&|p| { unreported(p); p.checks.state = "failing".into(); }), Path::Yours("its checks fail".into()));
        assert_eq!(with(&|p| p.score = None), Path::Yours("it has no review score".into()));
        // Who depends on what it changes: checked at its head, and nothing breaks.
        assert_eq!(with(&|p| p.impact = None), Path::Yours("who depends on what it changes wasn't checked".into()));
        assert_eq!(with(&|p| p.impact.as_mut().unwrap().sha = "old".into()), Path::Waits("its dependents checked at its head commit".into()));
        let broken = |p: &mut Pr| {
            let i = p.impact.as_mut().unwrap();
            i.things = vec![crate::impact::Thing { kind: "function".into(), name: "formatTotal".into(), change: "removed".into(), file: "src/money.ts".into(), ..Default::default() }];
            i.dependents = vec![crate::impact::Dependent { repo: "shop-web".into(), file: "src/cart/Total.tsx".into(), line: 4, uses: "formatTotal".into(), within: "renderTotal".into(), ..Default::default() }];
        };
        assert_eq!(with(&broken), Path::Yours("Breaking change: removes formatTotal, used by shop-web src/cart/Total.tsx:4 in renderTotal".into()));
        assert_eq!(with(&|p| p.checks.state = "pending".into()), Path::Waits("its checks".into()));
        assert_eq!(with(&|p| p.checks.state = "failing".into()), Path::Yours("its checks fail".into()));
        assert_eq!(with(&|p| p.checks.state = "none".into()), Path::Yours("no checks ran on it".into()));
        assert_eq!(with(&|p| p.review = None), Path::Yours("no reviewer looked at it".into()));
        assert_eq!(with(&|p| p.review.as_mut().unwrap().status = "reviewing".into()), Path::Waits("its reviewer".into()));
        // The reviewer found something: its session's to fix; agreed on after that, it merges.
        assert!(matches!(with(&|p| { let r = p.review.as_mut().unwrap(); (r.status, r.rounds, r.critical) = ("changes".into(), 1, 2); }), Path::Waits(_)));
        assert_eq!(with(&|p| p.review.as_mut().unwrap().rounds = 1), Path::Ready);
        assert_eq!(with(&|p| p.draft = true), Path::Yours("it's a draft".into()));
        assert_eq!(with(&|p| p.mergeable = "conflicting".into()), Path::Yours("it has conflicts".into()));
        assert_eq!(with(&|p| p.mergeable = "unknown".into()), Path::Waits("GitHub to say it merges cleanly".into()));
        // A push since its files were read: they are read again first.
        assert_eq!(with(&|p| p.head_sha = "new".into()), Path::Waits("its dependents checked at its head commit".into()));
        assert_eq!(
            with(&|p| {
                p.head_sha = "new".into();
                p.impact.as_mut().unwrap().sha = "new".into();
            }),
            Path::Waits("its files read at its head commit".into())
        );
        // The tower couldn't merge it at this commit: the user's; a new commit tries again.
        let failed = Auto { state: "failed".into(), why: "a review is required".into(), sha: "abc".into(), at_ms: 1 };
        assert_eq!(with(&|p| p.auto = Some(failed.clone())), Path::Yours("the tower couldn't merge it: a review is required".into()));
        // On the tower's way: no merge decision for the user meanwhile; the rest as they are.
        let list = [low_pr("dev"), low_pr("main"), Pr { checks: crate::prs::Checks { state: "pending".into(), ..Default::default() }, ..low_pr("dev") }];
        let waits: Vec<bool> = for_the_user(&list, true).iter().map(|p| p.waiting).collect();
        assert_eq!(waits, [false, true, false]);
        assert_eq!(for_the_user(&list, false).iter().filter(|p| p.waiting).count(), 3, "off: all the user's");
        // What its card says.
        assert_eq!(auto_line(&low_pr("dev"), false).as_deref(), Some("Auto-merge is off: yours to merge."));
        assert_eq!(auto_line(&list[2], true).as_deref(), Some("The tower merges it itself after its checks."));
        assert_eq!(auto_line(&low_pr("main"), true).as_deref(), Some("Yours to merge: it merges into main: that ships to production."));
        let migration = Pr { score: Some(score(&ev("x", "", &["db/migrations/1.sql"]))), ..low_pr("dev") };
        // Its file says it: nobody rules on it, and its score's line says it already.
        assert_eq!(auto_line(&migration, true), None);
        let auth = Pr { score: Some(score(&ev("x", "", &["src/auth/roles.ts"]))), ..low_pr("dev") };
        assert!(auto_line(&auth, true).is_some_and(|l| l.starts_with("Yours to merge: Needs review: auth") && l.contains("didn't say")));
        // So does one its plan declares.
        let mut planned = migration.clone();
        planned.score.as_mut().unwrap().from.insert("migration".into(), crate::into_dev::PLAN.into());
        assert_eq!(auto_line(&planned, true), None, "its score says it");
    }

    /// A check of the session's own is named by its words: the line that says it is missing says them once.
    #[test]
    fn a_check_named_by_its_words_is_said_once() {
        let mut v = Validation::default();
        v.report_own("Carts keep their delivery", "failed", "two of five lost it", "t1", 1).unwrap();
        assert_eq!(v.line(), "Checks missing: Carts keep their delivery (failed) (0 of 1 passed)");
        v.checks[0].id = "c1".into();
        assert_eq!(v.checks[0].short(), "c1 Carts keep their delivery");
    }

    /// A prediction a revision adds for a PR found before it names it:
    /// `web #11`, and the late link (`late_match`) needs that as well as its title.
    #[test]
    fn a_prediction_names_its_pr_in_its_own_words_and_only_then_takes_it_late() {
        let p = |title: &str, changes: &str| Predicted { n: 2, repo: "web".into(), base: "dev".into(), title: title.into(), changes: changes.into(), ..Default::default() };
        let fade = p("ABC-7 fix(player): a pinned caption skips its fade", "Follow-up to PR 1 (web #11): a pinned caption gets no fade.");
        assert!(names_pr(&fade, 11));
        for named in ["web#11 does it", "acme/web#11", "PR #11, the follow-up", "the follow-up (#11)", "#11"] {
            assert!(names_pr(&p("T:", named), 11), "{named}");
        }
        for not in ["api #11, the backend's", "web #110", "web #1", "issue #11", "no number"] {
            assert!(!names_pr(&p("T:", not), 11), "{not}");
        }
        let prs = vec![Predicted { pr: Some("acme/web#10".into()), ..p("ABC-7 feat(player): pin the caption lane to the speaker", "") }, fade.clone()];
        assert_eq!(late_match(&prs, "acme/web", "dev", "ABC-7 fix(player): a pinned caption skips its fade", 11), Some(1));
        // Named, but its title shares nothing with it: a PR it mentions as context.
        assert_eq!(late_match(&prs, "acme/web", "dev", "ABC-9 chore(settings): a switch in preferences", 11), None);
        // Its title fits, but it names another PR (or none): not this one.
        assert_eq!(late_match(&prs, "acme/web", "dev", "ABC-7 fix(player): a pinned caption skips its fade", 12), None);
        // Into another branch, or of another repo: not it.
        assert_eq!(late_match(&prs, "acme/web", "main", "ABC-7 fix(player): a pinned caption skips its fade", 11), None);
        assert_eq!(late_match(&prs, "acme/api", "dev", "ABC-7 fix(player): a pinned caption skips its fade", 11), None);
        // Taken already: never a second PR's.
        let taken = vec![Predicted { pr: Some("acme/web#9".into()), ..fade }];
        assert_eq!(late_match(&taken, "acme/web", "dev", "ABC-7 fix(player): a pinned caption skips its fade", 11), None);
    }
}
