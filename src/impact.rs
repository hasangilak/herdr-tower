//! What outside a PR depends on what it changes, and whether the change
//! breaks it (`docs/quiet-tower.md`, "Breaking changes").
//!
//! - **What it changes** (`things`): from what merging the PR would change
//!   in its base as that is now (`prs::fetch_merging`), what others can use that it removes, renames or changes: public functions, types,
//!   classes and constants (a signature that changes counts), API routes,
//!   fields of what an API sends or takes (in API-like files), database
//!   columns a migration drops or renames, config keys it stops reading,
//!   events it stops sending.
//! - **Who uses it** (`scan`): every git checkout under the roots (the
//!   user's `~/Work`), searched with `git grep` for each of them: the PR's
//!   own repo outside the files the PR changes, and every other repo (the
//!   dashboard that calls a serverless API, the SDK, the mobile app). Each
//!   use is a `Dependent`: its repo, file, line and the function it is in.
//! - **Breaking** when anything outside uses what it removes or changes, or
//!   when the reviewer (or the PR's session) reports a break it found by
//!   compiling, type-checking or running the dependents' tests (`tower
//!   impact <pr> breaks "…"`). Then the PR needs review ("a breaking
//!   change"), with a warning that says what breaks and who uses it; it is
//!   never merged by the tower. Nothing found: it says so, and what was searched.
//!
//! The search is by name, so it can find a same-named thing that isn't the
//! same one: a false alarm sends the PR to the user, never the other way.
//! What can't be the same one isn't counted: a function's or type's name in
//! a file that can't call it, in a comment or a sentence, in a repo that
//! can't get at it, or that is another thing there (`crate::reach`), and a
//! local variable (Go's `x := …`), which isn't a field at all. And a clean check made at the PR's head (`tower impact
//! <pr> clean "…"`) clears what the search by name found; a break someone
//! reported stands.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

/// What a PR changes that others can use.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thing {
    /// `function`, `type`, `route`, `field`, `column`, `config`, `event`.
    pub kind: String,
    pub name: String,
    /// `removed`, `renamed`, `signature` (its parameters change).
    pub change: String,
    /// What it is called now, when it was renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<String>,
    /// The file of the PR it is changed in.
    pub file: String,
}

impl Thing {
    /// "renames formatTotal to formatAmount", "removes the field translated_text".
    pub fn said(&self) -> String {
        let what = match self.kind.as_str() {
            "function" | "type" => self.name.clone(),
            "route" => format!("the route {}", self.name),
            "field" => format!("the field {}", self.name),
            "column" => format!("the column {}", self.name),
            "config" => format!("the config key {}", self.name),
            "event" => format!("the event {}", self.name),
            k => format!("the {k} {}", self.name),
        };
        match (self.change.as_str(), &self.renamed_to) {
            ("renamed", Some(to)) => format!("renames {what} to {to}"),
            ("signature", _) => format!("changes the signature of {what}"),
            ("unread", _) => format!("stops reading {what}"),
            _ => format!("removes {what}"),
        }
    }
}

/// A use of something the PR changes, outside what the PR changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dependent {
    /// The repo's folder name.
    pub repo: String,
    pub file: String,
    pub line: u32,
    /// The name it uses (a `Thing`'s).
    pub uses: String,
    /// The function it is in, when there is one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub within: String,
    /// The line itself, cut short.
    pub text: String,
}

impl Dependent {
    /// "shop-web src/cart/Total.tsx:12 in renderTotal".
    pub fn said(&self) -> String {
        let within = if self.within.is_empty() { String::new() } else { format!(" in {}", self.within) };
        format!("{} {}:{}{within}", self.repo, self.file, self.line)
    }
}

/// What the reviewer (or the PR's session) found by compiling,
/// type-checking or running the dependents' tests.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    /// `breaks` or `clean`.
    pub verdict: String,
    pub text: String,
    pub by: String,
    pub at_ms: u64,
    /// The PR's head commit when it was made (empty: recorded before the
    /// tower kept it, which clears nothing).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha: String,
}

impl Report {
    /// " by t9", or nothing.
    fn by(&self) -> String {
        if self.by.is_empty() { String::new() } else { format!(" by {}", self.by) }
    }
}

/// A commit as people read it: its first 7 characters.
fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// The rules the search reads a diff and its uses by. A PR's impact found
/// under older ones is read again (`automerge`).
/// - 1: a local variable (`x := …`) and Go's unquoted keys aren't fields; a
///   function or type is used only from code in its own language; a Go
///   name under `internal/` only from its own repo.
/// - 2: a function or type is used only from code that can get at it
///   (`crate::reach`), and what a PR changes is what merging it would change
///   in its base as that is now (`prs::fetch_merging`); a line out of a test
///   removes no route, nor does one whose route still stands (`stands`).
pub const RULES: u32 = 2;

/// What depends on a PR's changes, as the tower found it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Impact {
    /// The PR's repo, by its folder name (its own uses are named after the others').
    #[serde(skip_serializing_if = "String::is_empty")]
    pub repo: String,
    pub things: Vec<Thing>,
    pub dependents: Vec<Dependent>,
    /// The repos searched, by folder name.
    pub searched: Vec<String>,
    pub reports: Vec<Report>,
    /// The head commit whose diff was read.
    pub sha: String,
    /// The newest commit of its base then: what a merge would have changed
    /// was read against it (`prs::fetch_merging`). Empty: not known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base: String,
    /// What was read, in short: the same again needs no new search.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub read: String,
    /// GitHub hasn't been able to say for a while what merging it changes
    /// now: what stands here is from before, and the PR is the user's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    pub checked_ms: u64,
    /// The rules it was found by (`RULES`; 0: before they were counted).
    #[serde(default)]
    pub rules: u32,
}

impl Default for Impact {
    fn default() -> Self {
        Impact { repo: String::new(), things: vec![], dependents: vec![], searched: vec![], reports: vec![], sha: String::new(), base: String::new(), read: String::new(), unread: false, checked_ms: 0, rules: RULES }
    }
}

/// How many dependents are kept, per thing and in all.
const PER_THING: usize = 8;
const ALL: usize = 40;

impl Impact {
    /// The clean check that clears what the search by name found: one
    /// made at the head commit whose diff the search read.
    pub fn cleared(&self) -> Option<&Report> {
        if self.sha.is_empty() {
            return None;
        }
        self.reports.iter().rev().find(|r| r.verdict == "clean" && r.sha == self.sha)
    }

    /// The uses the search found that still count: none once a clean check at its head cleared them.
    fn counted(&self) -> &[Dependent] {
        if self.cleared().is_some() { &[] } else { &self.dependents }
    }

    /// Something outside uses what it changes (and no clean check at its
    /// head cleared that), or a break was reported.
    pub fn breaks(&self) -> bool {
        !self.counted().is_empty() || self.reports.iter().any(|r| r.verdict == "breaks")
    }

    /// Why a clean check given doesn't clear it, while it still breaks:
    /// none when no clean check was given. `head`: the PR's head commit as the tower knows it.
    pub fn uncleared(&self, head: &str) -> Option<String> {
        if !self.breaks() {
            return None;
        }
        let clean = self.reports.iter().rev().find(|r| r.verdict == "clean")?;
        if let Some(b) = self.reports.iter().rev().find(|r| r.verdict == "breaks") {
            return Some(format!("a break reported{} stands ({}): a clean check clears only what the search by name found", b.by(), b.text));
        }
        if self.sha.is_empty() {
            return Some("the tower hasn't read its diff at a head commit yet: a clean check at the commit it reads clears it".into());
        }
        if clean.sha.is_empty() {
            return Some(format!(
                "the clean check{} was recorded before the tower kept the commit a check is made at: say it again (tower impact <pr> clean \"…\") to clear it at {}",
                clean.by(),
                short(&self.sha)
            ));
        }
        if clean.sha == head && head != self.sha {
            return Some(format!("the clean check{} is at its head {}, which the search hasn't read yet (it read {}): once it has, the check clears it", clean.by(), short(head), short(&self.sha)));
        }
        Some(format!("the clean check{} was made at {}, not at {}, the commit whose diff the search read: check again at it", clean.by(), short(&clean.sha), short(&self.sha)))
    }

    /// Each changed thing that something uses, with who uses it: "renames
    /// formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:12
    /// in renderTotal and 1 more".
    pub fn breaking(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .things
            .iter()
            .filter_map(|t| {
                let mut users: Vec<&Dependent> = self.counted().iter().filter(|d| d.uses == t.name).collect();
                // Another repo's use first, then a use inside a function (a call, not an import).
                users.sort_by_key(|d| (d.repo.eq_ignore_ascii_case(&self.repo), d.within.is_empty()));
                let first = users.first()?;
                let more = if users.len() > 1 { format!(" and {} more", users.len() - 1) } else { String::new() };
                Some(format!("{}, used by {}{more}", t.said(), first.said()))
            })
            .collect();
        out.extend(self.reports.iter().filter(|r| r.verdict == "breaks").map(|r| r.text.clone()));
        out
    }

    /// The warning a PR card shows: what breaks and who uses it; or that nothing outside depends on it.
    pub fn line(&self) -> String {
        let breaking = self.breaking();
        if !breaking.is_empty() {
            let mut s = format!("Breaking change: {}", breaking.iter().take(2).cloned().collect::<Vec<_>>().join("; "));
            if breaking.len() > 2 {
                s += &format!("; and {} more", breaking.len() - 2);
            }
            return s;
        }
        // What the search by name found, cleared by a clean check at its head.
        if let Some(r) = self.cleared().filter(|_| !self.dependents.is_empty()) {
            let mut names: Vec<&str> = vec![];
            for d in &self.dependents {
                if !names.contains(&d.uses.as_str()) {
                    names.push(&d.uses);
                }
            }
            let n = self.dependents.len();
            return format!(
                "Nothing outside breaks (checked at its head {}{}: {}; the search by name found {n} use{} of {} elsewhere)",
                short(&self.sha),
                r.by(),
                r.text,
                if n == 1 { "" } else { "s" },
                names.join(", ")
            );
        }
        let what = match self.things.len() {
            0 => "no name others can use changes".to_string(),
            1 => self.things[0].said(),
            n => format!("{} things others could use change", n),
        };
        let clean = self.reports.iter().rev().find(|r| r.verdict == "clean").map(|r| format!("; checked: {}", r.text)).unwrap_or_default();
        format!("Nothing outside depends on what it changes ({what}; searched {} repo{}{clean})", self.searched.len(), if self.searched.len() == 1 { "" } else { "s" })
    }

    /// Its part of the PR's score: a breaking change, naming what breaks and who uses it.
    pub fn score(&self) -> crate::prscore::Score {
        let breaking = self.breaking();
        if breaking.is_empty() {
            return crate::prscore::Score { line: crate::prscore::LOW_LINE.into(), ..Default::default() };
        }
        let mut what = breaking.iter().take(2).cloned().collect::<Vec<_>>().join("; ");
        if breaking.len() > 2 {
            what += &format!("; and {} more", breaking.len() - 2);
        }
        let reason = format!("a breaking change ({what})");
        crate::prscore::Score { needs_review: true, line: format!("Needs review: {reason}"), reasons: vec![reason], flags: vec!["breaking".into()], from_impact: true, ..Default::default() }
    }

    /// A break, or that nothing breaks, reported by the reviewer or the
    /// PR's session at the PR's head commit `sha`.
    pub fn report(&mut self, verdict: &str, text: &str, by: &str, sha: &str, now: u64) -> anyhow::Result<()> {
        let verdict = match verdict.trim().to_lowercase().as_str() {
            "breaks" | "break" | "broken" => "breaks",
            "clean" | "none" | "ok" => "clean",
            v => anyhow::bail!("a report is breaks or clean, not {v:?}"),
        };
        let text = text.trim();
        if text.is_empty() {
            anyhow::bail!("say what: breaks \"<what breaks, and who uses it: repo, file, function>\", clean \"<what you compiled, type-checked or ran>\"");
        }
        self.reports.push(Report { verdict: verdict.into(), text: text.chars().take(600).collect(), by: by.into(), at_ms: now, sha: sha.into() });
        Ok(())
    }
}

// ---- the diff ----

/// One file of a unified diff: its lines taken away and its lines added.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileDiff {
    /// Its path after the change (before it, for a file deleted).
    pub path: String,
    /// Its path before, when it was moved.
    pub was: Option<String>,
    /// The start of its content's id before and after, and whether the diff deletes it.
    pub old: String,
    pub new: String,
    pub gone: bool,
    /// Only GitHub's list of files has it, not the diff: what it changes isn't known.
    pub unread: bool,
    /// What the diff says of its mode (made executable, a new file, …).
    pub mode: String,
    /// Not text: only its content's id tells what it becomes.
    pub binary: bool,
    /// Its changed places, each with the lines around it (without their numbers).
    pub hunks: String,
    pub removed: Vec<String>,
    pub added: Vec<String>,
    /// Those of them that stand in a Rust file's `mod tests`.
    pub removed_tests: Vec<String>,
    pub added_tests: Vec<String>,
}

/// The files of a unified diff (`gh pr diff`, `git diff`).
pub fn parse_diff(diff: &str) -> Vec<FileDiff> {
    let mut out: Vec<FileDiff> = vec![];
    // Whether the file as it was, and as it becomes, is in its tests here (what a hunk begins in, its heading says).
    let (mut was, mut is) = (false, false);
    for line in diff.lines() {
        if let Some((_, heading)) = line.strip_prefix("@@").and_then(|l| l.split_once("@@")) {
            was = opens_tests(heading.trim_start()).unwrap_or(false);
            is = was;
        } else if let Some(begins) = line.get(1..).and_then(opens_tests) {
            was = if line.starts_with([' ', '-']) { begins } else { was };
            is = if line.starts_with([' ', '+']) { begins } else { is };
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // The same path twice, whatever is in it; else (moved) its new one. With other
            // letters than ASCII it stands in quotes, the letters as numbers.
            let half = rest.len() / 2;
            let twice = rest.get(half + 1..).and_then(|b| b.strip_prefix("b/")).filter(|b| rest.get(..half).and_then(|a| a.strip_prefix("a/")) == Some(b));
            let b = twice.or_else(|| Some(rest.rsplit_once(" b/").or_else(|| rest.trim_end_matches('"').rsplit_once(" \"b/"))?.1)).unwrap_or(rest);
            out.push(FileDiff { path: b.to_string(), ..Default::default() });
            continue;
        }
        let Some(f) = out.last_mut() else { continue };
        if let Some((_, heading)) = line.strip_prefix("@@").and_then(|l| l.split_once("@@")) {
            f.hunks.extend([heading, "\n"]);
            continue;
        }
        // From its first changed place on, all of it is the file's lines, whatever they look like.
        let heads = f.hunks.is_empty();
        if let Some(p) = line.strip_prefix("rename from ").filter(|_| heads) {
            f.was = Some(p.to_string());
        } else if heads && line.starts_with("--- ") {
        } else if let Some(p) = line.strip_prefix("+++ ").filter(|_| heads) {
            if let Some(p) = p.strip_prefix("b/") {
                // (Git ends one with a space in it with a tab.)
                f.path = p.trim_end_matches('\t').to_string();
            }
        } else if let Some(ids) = line.strip_prefix("index ").filter(|_| heads) {
            let (old, new) = ids.split(' ').next().and_then(|i| i.split_once("..")).unwrap_or((ids, ""));
            (f.old, f.new) = (old.to_string(), new.to_string());
        } else if heads && ["old mode ", "new mode ", "new file mode ", "deleted file mode "].iter().any(|m| line.starts_with(m)) {
            f.gone |= line.starts_with("deleted");
            f.mode.extend([line, "\n"]);
        } else if heads && (line.starts_with("Binary files ") || line == "GIT binary patch") {
            f.binary = true;
        } else if line.starts_with(['-', '+']) || (!heads && !line.is_empty()) {
            f.hunks.extend([line, "\n"]);
            if let Some(l) = line.strip_prefix('-') {
                f.removed.push(l.to_string());
                if was && f.path.ends_with(".rs") {
                    f.removed_tests.push(l.to_string());
                }
            } else if let Some(l) = line.strip_prefix('+') {
                f.added.push(l.to_string());
                if is && f.path.ends_with(".rs") {
                    f.added_tests.push(l.to_string());
                }
            }
        }
    }
    out
}

/// Whether a Rust file's tests begin with this line; None: it begins nothing (it is indented, a bracket, an attribute).
fn opens_tests(line: &str) -> Option<bool> {
    line.starts_with(is_ident_char).then(|| line.split_once("mod ").is_some_and(|(_, m)| m.starts_with("test")))
}

pub fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The identifier at the start of `s`.
fn ident(s: &str) -> Option<String> {
    let s = s.trim_start();
    let id: String = s.chars().take_while(|c| is_ident_char(*c)).collect();
    (!id.is_empty() && !id.chars().next().is_some_and(|c| c.is_ascii_digit())).then_some(id)
}

/// A definition on this line that others can use: (kind, name, the whole
/// signature). Public only: `export` (JS, TS), `pub` (Rust), a capital
/// (Go), a module-level name not starting with `_` (Python), not `private`
/// (Kotlin, Java, Swift).
pub fn definition(line: &str) -> Option<(&'static str, String)> {
    let raw = line;
    let t = line.trim_start();
    let indent = raw.len() - t.len();
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.is_empty() || t.starts_with("//") || t.starts_with('#') || t.starts_with('*') {
        return None;
    }
    let private = words.iter().any(|w| matches!(*w, "private" | "fileprivate" | "internal"));
    // Rust.
    if words[0] == "pub" || words[0].starts_with("pub(") {
        let mut it = words.iter().skip(1).skip_while(|w| matches!(**w, "async" | "const" | "unsafe" | "extern" | "\"C\"") && **w != "const");
        let kw = it.next()?;
        let kind = match *kw {
            "fn" => "function",
            "struct" | "enum" | "trait" | "type" | "union" => "type",
            "const" | "static" => "function",
            _ => return None,
        };
        let name = ident(it.next()?)?;
        return Some((kind, name));
    }
    // JS / TS.
    if words[0] == "export" {
        let mut rest: Vec<&str> = words[1..].to_vec();
        while rest.first().is_some_and(|w| matches!(*w, "default" | "async" | "declare" | "abstract")) {
            rest.remove(0);
        }
        let kw = rest.first()?;
        let (kind, at) = match *kw {
            "function" | "function*" => ("function", 1),
            "class" => ("type", 1),
            "interface" | "type" | "enum" => ("type", 1),
            "const" | "let" | "var" => ("function", 1),
            _ => return None,
        };
        let name = ident(rest.get(at)?.trim_start_matches('*'))?;
        return Some((kind, name));
    }
    if let Some(rest) = t.strip_prefix("module.exports.").or_else(|| t.strip_prefix("exports.")) {
        return ident(rest).map(|n| ("function", n));
    }
    // Python: module level only (a method is its class's).
    if indent == 0 && (words[0] == "def" || words[0] == "class" || (words[0] == "async" && words.get(1) == Some(&"def"))) {
        let at = if words[0] == "async" { 2 } else { 1 };
        let name = ident(words.get(at)?)?;
        if name.starts_with('_') {
            return None;
        }
        return Some((if words[at - 1] == "class" { "type" } else { "function" }, name));
    }
    // Go: an exported name begins with a capital.
    if words[0] == "func" || words[0] == "type" {
        let after = t[words[0].len()..].trim_start();
        let after = if words[0] == "func" && after.starts_with('(') { after.split_once(')').map(|(_, r)| r.trim_start()).unwrap_or("") } else { after };
        let name = ident(after)?;
        if name.chars().next().is_some_and(|c| c.is_uppercase()) {
            return Some((if words[0] == "type" { "type" } else { "function" }, name));
        }
        return None;
    }
    // Kotlin, Java, Swift: what isn't private.
    if !private {
        for (i, w) in words.iter().enumerate() {
            let kind = match *w {
                "fun" | "func" => "function",
                "class" | "interface" | "object" | "struct" | "protocol" | "record" if i + 1 < words.len() => "type",
                _ => continue,
            };
            if words[..i].iter().all(|m| matches!(*m, "public" | "open" | "data" | "sealed" | "abstract" | "final" | "static" | "suspend" | "override" | "inline" | "enum" | "@JvmStatic")) {
                // `fun Cart.total()`: total's, not Cart's.
                let head = words[i + 1].split('(').next().unwrap_or("");
                return ident(head.rsplit('.').next().unwrap_or(head)).map(|n| (kind, n));
            }
        }
    }
    None
}

/// Its parameters, as written: what is between the first `(` and its `)`.
fn params(line: &str) -> String {
    let Some(start) = line.find('(') else { return String::new() };
    let mut depth = 0;
    for (i, c) in line[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return line[start + 1..start + i].split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
            _ => {}
        }
    }
    line[start + 1..].split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A file whose fields others read: what an API sends or takes.
fn api_file(path: &str) -> bool {
    let p = path.to_lowercase();
    if [".proto", ".graphql", ".gql", ".avsc"].iter().any(|e| p.ends_with(e)) || p.contains("openapi") || p.contains("swagger") {
        return true;
    }
    let words: Vec<String> = p.split(|c: char| !c.is_alphanumeric()).map(String::from).collect();
    words.iter().any(|w| {
        matches!(
            w.as_str(),
            "api" | "apis" | "route" | "routes" | "router" | "handler" | "handlers" | "controller" | "controllers" | "function" | "functions" | "lambda" | "lambdas"
                | "serverless" | "server" | "graphql" | "schema" | "schemas" | "dto" | "dtos" | "types" | "model" | "models" | "resolver" | "resolvers" | "endpoint"
                | "endpoints" | "response" | "responses" | "request" | "requests" | "contract" | "contracts" | "events" | "payload" | "payloads" | "sdk" | "client"
                | "serializers" | "serializer"
        )
    })
}

/// Keys too common to search for by name.
const COMMON: &[&str] = &[
    "id", "name", "type", "data", "value", "values", "status", "error", "errors", "message", "title", "text", "url", "key", "items", "item", "default", "case", "return",
    "body", "headers", "method", "path", "query", "params", "result", "results", "count", "total", "page", "limit", "offset", "code", "label", "description", "created",
    "updated", "createdAt", "updatedAt", "user", "email", "date", "time", "list", "content", "options", "config", "props", "state", "style", "className", "children",
    "async", "await", "const", "import", "export", "from", "this", "self", "true", "false", "null", "none", "undefined",
];

/// An object's key at the start of this line (`translated_text: …`, `"translated_text": …`, `translated_text?: string;`).
fn key_of(line: &str) -> Option<String> {
    let t = line.trim_start();
    let t = t.strip_prefix("readonly ").unwrap_or(t);
    let (quoted, t) = match t.chars().next()? {
        '"' | '\'' => (true, &t[1..]),
        _ => (false, t),
    };
    let k = ident(t)?;
    let after = t[k.len()..].trim_start();
    let after = if quoted { after.strip_prefix(['"', '\'']).unwrap_or("").trim_start() } else { after };
    let after = after.strip_prefix('?').unwrap_or(after);
    // `x := …` declares a local (Go); `a::b` is a path.
    (after.starts_with(':') && !after.starts_with("::") && !after.starts_with(":=")).then_some(k)
}

/// A field of what an API sends or takes, at the start of this line of
/// `path`. In Go only a quoted key (a map's): an unquoted one sets a
/// struct's field in a literal, which changes no type, and a lowercase one
/// isn't exported at all.
fn field_of(path: &str, line: &str) -> Option<String> {
    if lang(path) == Some("go") && !line.trim_start().starts_with('"') {
        return None;
    }
    key_of(line)
}

/// The language a file's code is in, by its extension: what can call a
/// function or use a type of it. None: no code, or one not told apart
/// (YAML, JSON, shell), which may still name it.
pub fn lang(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    Some(match ext.as_str() {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "vue" | "svelte" | "astro" => "js",
        "go" => "go",
        "rs" => "rust",
        "py" | "pyi" => "python",
        "java" | "kt" | "kts" | "scala" | "groovy" => "jvm",
        "swift" | "m" | "mm" => "apple",
        "rb" => "ruby",
        "php" => "php",
        "cs" => "csharp",
        "dart" => "dart",
        _ => return None,
    })
}

/// Whether a use on a line of `file` in a repo (`own`: the PR's) can be a
/// use of `t`, by where each is: a function or type only from code in its
/// own language (or a file that isn't told apart), and a Go one under
/// `internal/` only from its own repo. Routes, fields, columns, config keys
/// and events cross languages: they are what one program sends another.
fn can_use(t: &Thing, file: &str, own: bool) -> bool {
    if !matches!(t.kind.as_str(), "function" | "type") {
        return true;
    }
    let of = lang(&t.file);
    if of == Some("go") && !own && t.file.split('/').any(|d| d == "internal") {
        return false;
    }
    match (of, lang(file)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// A key worth searching for: not common, not short.
fn distinctive(k: &str) -> bool {
    k.len() >= 5 && !COMMON.iter().any(|c| c.eq_ignore_ascii_case(k))
}

/// String literals on a line.
fn literals(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !matches!(c, '"' | '\'' | '`') {
            continue;
        }
        let start = i + 1;
        let mut end = None;
        for (j, d) in chars.by_ref() {
            if d == c {
                end = Some(j);
                break;
            }
        }
        if let Some(e) = end {
            out.push(line[start..e].to_string());
        }
    }
    out
}

/// A route on a line that defines one: its path.
fn route_of(line: &str) -> Option<String> {
    let l = line.to_lowercase();
    let hints = ["get(", "post(", "put(", "patch(", "delete(", "route", "router", "app.", "path", "@get", "@post", "endpoint", "handle(", "fetch(", "axios", "url"];
    if !hints.iter().any(|h| l.contains(h)) {
        return None;
    }
    // `path: v1/messages` in a serverless.yml.
    if let Some(v) = line.trim_start().strip_prefix("path:") {
        let v = v.trim().trim_matches(['"', '\'']);
        if v.len() >= 3 && v.chars().any(|c| c.is_alphabetic()) {
            return Some(if v.starts_with('/') { v.to_string() } else { format!("/{v}") });
        }
    }
    literals(line).into_iter().find(|s| s.starts_with('/') && s.len() >= 4 && s.chars().any(|c| c.is_alphabetic()) && !s.contains(' ') && !s.starts_with("//"))
}

/// A route as a line has it: its parameters made alike (`{id}`, `:id`), and
/// the call it stands in (`app.get(`).
fn route_at(line: &str) -> Option<(String, String)> {
    let route = route_of(line)?;
    let alike = |s: &str| if s.starts_with([':', '{', '<', '[']) || s.contains("${") { "{}".to_string() } else { s.to_string() };
    let call = line[..line.find(&route)?].trim_end_matches(['"', '\'', '`']).split_whitespace().last().unwrap_or("").to_string();
    Some((route.split('/').map(alike).collect::<Vec<_>>().join("/"), call))
}

/// Whether a line in this call only goes to its route: it was never the route itself.
fn goes_to(call: &str) -> bool {
    ["fetch(", ".push(", ".replace(", "redirect("].iter().any(|c| call.ends_with(c)) || call.contains("axios")
}

/// Whether a route the diff takes lines of still stands in the PR's repo
/// (`own`: its checkouts), so that nothing is removed:
/// - the same call with it is left in the same file (another file may be another server's);
/// - or the lines only went to it, and code there still has it.
fn stands(t: &Thing, files: &[FileDiff], own: &[&Repo]) -> bool {
    let removed: Vec<(&FileDiff, &String)> = files.iter().flat_map(|f| outside_tests(f, &f.removed, &f.removed_tests).into_iter().map(move |l| (f, l))).filter(|(_, l)| route_of(l).as_deref() == Some(&t.name)).collect();
    let key = t.name.split([':', '{', '$']).next().unwrap_or("").trim_end_matches('/').to_string();
    if own.is_empty() || removed.is_empty() || key.len() < 4 {
        return false;
    }
    let left = |r: &Repo| -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = grep(&r.path, &[&key], false).into_iter().filter(|(p, _, l)| !crate::prscore::is_test_file(&p.to_lowercase()) && !crate::reach::comment_line(l)).map(|(p, _, l)| (p, l)).collect();
        // The checkout still has the lines the PR takes out: each away once.
        for f in files {
            for l in &f.removed {
                if let Some(i) = out.iter().position(|(p, x)| (*p == f.path || Some(p) == f.was.as_ref()) && x.trim() == l.trim()) {
                    out.remove(i);
                }
            }
        }
        // (A Rust file's tests stand in the file itself.)
        out.retain(|(p, l)| !p.ends_with(".rs") || !only_in_tests(&r.path.join(p), l));
        out
    };
    own.iter().all(|r| {
        let left = left(r);
        removed.iter().all(|(f, l)| {
            let Some((route, call)) = route_at(l) else { return false };
            left.iter().any(|(p, x)| route_at(x).is_some_and(|(r, c)| r == route && (goes_to(&call) || (*p == f.path && c == call))))
        })
    })
}

/// Whether a line of a Rust file stands in its tests and nowhere else.
fn only_in_tests(file: &Path, line: &str) -> bool {
    let mut in_tests = false;
    std::fs::read_to_string(file).is_ok_and(|text| {
        text.lines().all(|l| {
            in_tests = opens_tests(l).unwrap_or(in_tests);
            in_tests || l.trim() != line.trim()
        })
    })
}

/// `lines` of a diff's file without those of its tests.
fn outside_tests<'a>(f: &FileDiff, lines: &'a [String], tests: &[String]) -> Vec<&'a String> {
    if crate::prscore::is_test_file(&f.path.to_lowercase()) {
        return vec![];
    }
    let mut tests = tests.to_vec();
    lines.iter().filter(|l| tests.iter().position(|t| t == *l).map(|i| tests.remove(i)).is_none()).collect()
}

/// A config key a line reads (`process.env.TRANSLATE_KEY`, `os.environ["X"]`, `env::var("X")`).
fn config_of(line: &str) -> Option<String> {
    for p in ["process.env.", "import.meta.env.", "process.env[\"", "process.env['", "os.environ[\"", "os.environ['", "os.environ.get(\"", "os.getenv(\"", "env::var(\"", "getenv(\"", "System.getenv(\""] {
        if let Some(i) = line.find(p) {
            let k = ident(&line[i + p.len()..])?;
            if k.len() >= 3 && k.chars().all(|c| c.is_uppercase() || c.is_ascii_digit() || c == '_') {
                return Some(k);
            }
        }
    }
    None
}

/// An event a line sends or listens to: its name.
fn event_of(line: &str) -> Option<String> {
    for p in ["emit(", "publish(", "dispatch(", "trigger(", "subscribe(", ".on(", "sendEvent(", "track("] {
        if let Some(i) = line.find(p) {
            let rest = &line[i + p.len()..];
            let lit = literals(rest).into_iter().next()?;
            if lit.len() >= 4 && !lit.contains(' ') && lit.chars().any(|c| c.is_alphabetic()) {
                return Some(lit);
            }
        }
    }
    None
}

/// A column a migration drops or renames: (name, renamed to).
fn column_of(line: &str) -> Option<(String, Option<String>)> {
    let l = line.to_lowercase();
    let words: Vec<String> = l.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(String::from).collect();
    let at = |w: &str| words.iter().position(|x| x == w);
    if let Some(i) = at("rename").filter(|i| words.get(i + 1).is_some_and(|w| w == "column")) {
        let from = words.get(i + 2)?.clone();
        let to = words.iter().skip(i + 3).skip_while(|w| *w != "to").nth(1).cloned();
        return Some((from, to));
    }
    if let Some(i) = at("drop").filter(|i| words.get(i + 1).is_some_and(|w| w == "column")) {
        let mut j = i + 2;
        if words.get(j).is_some_and(|w| w == "if") {
            j += 2;
        }
        return words.get(j).cloned().map(|c| (c, None));
    }
    // Knex, Rails, Alembic: their names are literals.
    let lits = literals(line);
    for (call, rename) in [("renamecolumn", true), ("rename_column", true), ("dropcolumn", false), ("removecolumn", false), ("remove_column", false), ("drop_column", false)] {
        if l.replace(['.', ':'], "").contains(call) {
            let syms: Vec<String> = if lits.is_empty() { words.iter().skip_while(|w| !w.contains(call.trim_start_matches("rename_").trim_start_matches("remove_"))).skip(1).cloned().collect() } else { lits.clone() };
            return match (rename, syms.len()) {
                (true, n) if n >= 3 => Some((syms[n - 2].clone(), Some(syms[n - 1].clone()))),
                (true, 2) => Some((syms[0].clone(), Some(syms[1].clone()))),
                (false, n) if n >= 1 => Some((syms[n - 1].clone(), None)),
                _ => None,
            };
        }
    }
    None
}

/// What the PR changes that others can use, from its diff.
pub fn things(files: &[FileDiff]) -> Vec<Thing> {
    let mut out: Vec<Thing> = vec![];
    let mut push = |t: Thing| {
        if !out.iter().any(|o| o.kind == t.kind && o.name == t.name) {
            out.push(t);
        }
    };
    // Definitions added anywhere: a name still defined isn't gone.
    let added_defs: Vec<(String, String, &'static str, &str)> =
        files.iter().flat_map(|f| f.added.iter().filter_map(move |l| definition(l).map(|(k, n)| (n, params(l), k, f.path.as_str())))).collect();
    let all_added: String = files.iter().flat_map(|f| f.added.iter()).cloned().collect::<Vec<_>>().join("\n");
    let code: Vec<&String> = files.iter().flat_map(|f| outside_tests(f, &f.added, &f.added_tests)).collect();
    let added_code: String = code.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n");
    let added_routes: Vec<Option<(String, String)>> = code.iter().map(|l| route_at(l)).filter(Option::is_some).collect();
    for f in files {
        let removed_defs: Vec<(&'static str, String, String)> = f.removed.iter().filter_map(|l| definition(l).map(|(k, n)| (k, n, params(l)))).collect();
        for (kind, name, before) in &removed_defs {
            // (Its own first: every type may have a `new`.)
            let of_name = |own: bool| added_defs.iter().filter(move |(n, _, _, p)| n == name && (*p == f.path) == own);
            let same = |d: &&(String, String, &'static str, &str)| d.1 == *before;
            match of_name(true).find(same).or_else(|| of_name(true).next()).or_else(|| of_name(false).next()) {
                Some((_, after, ..)) if after != before && !(before.is_empty() && after.is_empty()) => {
                    push(Thing { kind: (*kind).into(), name: name.clone(), change: "signature".into(), renamed_to: None, file: f.path.clone() });
                }
                Some(_) => {}
                None => {
                    // Renamed: one new definition of its kind in the same file that wasn't there.
                    let fresh: Vec<&String> = added_defs.iter().filter(|(n, _, k, p)| k == kind && *p == f.path && !removed_defs.iter().any(|(_, r, _)| r == n)).map(|(n, ..)| n).collect();
                    let (change, to) = if fresh.len() == 1 { ("renamed", Some(fresh[0].clone())) } else { ("removed", None) };
                    push(Thing { kind: (*kind).into(), name: name.clone(), change: change.into(), renamed_to: to, file: f.path.clone() });
                }
            }
        }
        // Routes, config keys and events no longer in what it adds.
        for l in outside_tests(f, &f.removed, &f.removed_tests) {
            // (What only a test says is no route: neither one gone nor one that is there.)
            if let Some(r) = route_of(l).filter(|r| !added_code.contains(r.as_str()) && !added_routes.contains(&route_at(l))) {
                push(Thing { kind: "route".into(), name: r, change: "removed".into(), renamed_to: None, file: f.path.clone() });
            }
        }
        for l in &f.removed {
            if let Some(k) = config_of(l).filter(|k| !all_added.contains(k.as_str())) {
                push(Thing { kind: "config".into(), name: k, change: "unread".into(), renamed_to: None, file: f.path.clone() });
            }
            if let Some(e) = event_of(l).filter(|e| !all_added.contains(&format!("\"{e}\"")) && !all_added.contains(&format!("'{e}'"))) {
                push(Thing { kind: "event".into(), name: e, change: "removed".into(), renamed_to: None, file: f.path.clone() });
            }
        }
        // Fields of what an API sends or takes.
        if api_file(&f.path) {
            let added_keys: Vec<String> = f.added.iter().filter_map(|l| field_of(&f.path, l)).collect();
            let removed_keys: Vec<String> = f.removed.iter().filter_map(|l| field_of(&f.path, l)).collect();
            let fresh: Vec<&String> = added_keys.iter().filter(|k| !removed_keys.contains(k)).collect();
            for k in removed_keys.iter().filter(|k| !added_keys.contains(k) && distinctive(k)) {
                let (change, to) = if fresh.len() == 1 { ("renamed", Some(fresh[0].clone())) } else { ("removed", None) };
                push(Thing { kind: "field".into(), name: k.clone(), change: change.into(), renamed_to: to, file: f.path.clone() });
            }
        }
        // Columns a migration drops or renames.
        if crate::prscore::file_kind(&f.path) == Some("migration") {
            for l in &f.added {
                if let Some((c, to)) = column_of(l).filter(|(c, _)| c.len() >= 3) {
                    let change = if to.is_some() { "renamed" } else { "removed" };
                    push(Thing { kind: "column".into(), name: c, change: change.into(), renamed_to: to, file: f.path.clone() });
                }
            }
        }
    }
    out
}

// ---- who uses it ----

/// A git checkout to search: its folder's name and where it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
}

/// A folder no one keeps a repo of theirs in: hidden, built or installed.
pub fn never_holds_repos(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "build" | "dist" | "vendor" | "Pods")
}

/// The git checkouts under `roots` (their own `.git` folder: a worktree of
/// another is that one's), three folders deep at most, without what is
/// hidden, built or installed.
pub fn repos_under(roots: &[PathBuf]) -> Vec<Repo> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<Repo>) {
        if dir.join(".git").is_dir() {
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Repo { name, path: dir.to_path_buf() });
            return;
        }
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut subs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        subs.sort();
        for p in subs {
            let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if never_holds_repos(&n) {
                continue;
            }
            walk(&p, depth - 1, out);
        }
    }
    let mut out = vec![];
    for r in roots {
        walk(r, 3, &mut out);
    }
    out
}

/// Whether `text` uses `name` as a whole word.
pub fn uses_word(text: &str, name: &str) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let at = from + i;
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        if !before.is_some_and(is_ident_char) && !after.is_some_and(is_ident_char) {
            return true;
        }
        from = at + name.len();
    }
    false
}

/// The function a line of a file is in: the nearest definition above it.
fn within(path: &Path, line: u32) -> String {
    let Ok(text) = std::fs::read_to_string(path) else { return String::new() };
    let lines: Vec<&str> = text.lines().collect();
    let at = (line as usize).saturating_sub(1).min(lines.len());
    for l in lines[at.saturating_sub(300)..=at.min(lines.len().saturating_sub(1))].iter().rev() {
        if let Some((_, n)) = definition(l).or_else(|| any_function(l).map(|n| ("function", n))) {
            return n;
        }
    }
    String::new()
}

/// A function's name on its first line, public or not (for "in <function>").
fn any_function(line: &str) -> Option<String> {
    let t = line.trim_start();
    for kw in ["function ", "async function ", "def ", "async def ", "fn ", "func ", "fun "] {
        if let Some(r) = t.strip_prefix(kw) {
            return ident(r.trim_start_matches('*'));
        }
    }
    // `const renderTotal = (…) =>`, `renderTotal(…) {` (a method).
    let r = t.strip_prefix("const ").or_else(|| t.strip_prefix("let ")).unwrap_or(t);
    let n = ident(r)?;
    let after = r[n.len()..].trim_start();
    // `= (…) =>`, `= async (…) =>`, `= x =>`, `= function`: not `= await fetch(…).then((r) => …)`.
    let value = after.strip_prefix('=').map(str::trim_start).filter(|_| !after.starts_with("=="));
    let arrow = value.is_some_and(|v| {
        let v = v.strip_prefix("async").map(str::trim_start).unwrap_or(v);
        v.starts_with("function") || (v.starts_with('(') && v.contains("=>")) || ident(v).is_some_and(|x| v[x.len()..].trim_start().starts_with("=>"))
    });
    let method = after.starts_with('(') && t.trim_end().ends_with('{') && !matches!(n.as_str(), "if" | "for" | "while" | "switch" | "catch" | "return");
    (arrow || method).then_some(n)
}

/// Files that are no one's functionality: docs, lockfiles, what is built.
pub fn ignored(path: &str) -> bool {
    let p = path.to_lowercase();
    [".md", ".txt", ".lock", ".min.js", ".map", ".snap", ".svg", ".csv"].iter().any(|e| p.ends_with(e))
        || ["dist/", "build/", "vendor/", "node_modules/", "__snapshots__/", "changelog"].iter().any(|d| p.contains(d))
        || p.ends_with("package-lock.json")
        || p.ends_with("pnpm-lock.yaml")
}

/// `git grep` in one checkout: (file, line, text) for each line with one of `names`.
fn grep(repo: &Path, names: &[&str], words: bool) -> Vec<(String, u32, String)> {
    if names.is_empty() {
        return vec![];
    }
    let mut args: Vec<String> = vec!["-C".into(), repo.display().to_string(), "grep".into(), "-n".into(), "-I".into(), "-F".into()];
    if words {
        args.push("-w".into());
    }
    for n in names {
        args.extend(["-e".into(), n.to_string()]);
    }
    let out = Command::new("git").args(&args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let Ok(out) = out else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (file, rest) = l.split_once(':')?;
            let (n, text) = rest.split_once(':')?;
            Some((file.to_string(), n.parse().ok()?, text.to_string()))
        })
        .filter(|(f, ..)| !ignored(f))
        .collect()
}

/// Whether this checkout is the PR's repo (`owner/name`, or its name).
fn is_prs_repo(r: &Repo, pr_repo: &str) -> bool {
    let name = crate::prscore::folder_name(pr_repo);
    if r.name.eq_ignore_ascii_case(name) {
        return true;
    }
    let url = Command::new("git").args(["-C", &r.path.display().to_string(), "remote", "get-url", "origin"]).stderr(Stdio::null()).output();
    url.ok().is_some_and(|o| {
        let u = String::from_utf8_lossy(&o.stdout).trim().trim_end_matches(".git").to_lowercase();
        pr_repo.contains('/') && u.ends_with(&pr_repo.to_lowercase())
    })
}

/// Who uses what the diff changes: every checkout under `roots`, the PR's
/// own (`pr_repo`) outside the files the PR changes.
pub fn scan(files: &[FileDiff], pr_repo: &str, roots: &[PathBuf]) -> Impact {
    let mut things = things(files);
    let repos = repos_under(roots);
    let own: Vec<bool> = repos.iter().map(|r| is_prs_repo(r, pr_repo)).collect();
    let mine: Vec<&Repo> = repos.iter().zip(&own).filter(|(_, o)| **o).map(|(r, _)| r).collect();
    things.retain(|t| t.kind != "route" || !stands(t, files, &mine));
    let changed: Vec<&str> = files.iter().flat_map(|f| std::iter::once(f.path.as_str()).chain(f.was.as_deref())).collect();
    let mut impact = Impact {
        repo: crate::prscore::folder_name(pr_repo).to_string(),
        things: things.clone(),
        searched: repos.iter().map(|r| r.name.clone()).collect(),
        rules: RULES,
        ..Default::default()
    };
    if things.is_empty() {
        return impact;
    }
    // Routes by their fixed part (up to a `:id` or `{id}`); the rest by the whole word.
    let route_key = |t: &Thing| t.name.split([':', '{']).next().unwrap_or(&t.name).trim_end_matches('/').to_string();
    let words: Vec<String> = things.iter().filter(|t| t.kind != "route").map(|t| t.name.clone()).collect();
    let routes: Vec<String> = things.iter().filter(|t| t.kind == "route").map(route_key).filter(|r| r.len() >= 4).collect();
    let reach = crate::reach::Reach::new(files, pr_repo, &mine);
    for (r, &own) in repos.iter().zip(&own) {
        let mut hits = grep(&r.path, &words.iter().map(String::as_str).collect::<Vec<_>>(), true);
        hits.extend(grep(&r.path, &routes.iter().map(String::as_str).collect::<Vec<_>>(), false));
        for (file, line, text) in hits {
            // The PR's own files are its to change; a definition of the same name isn't a use.
            if own && changed.iter().any(|c| *c == file) {
                continue;
            }
            for t in &things {
                let used = if t.kind == "route" { text.contains(&route_key(t)) } else { uses_word(&text, &t.name) };
                if !used || definition(&text).is_some_and(|(_, n)| n == t.name) || !can_use(t, &file, own) {
                    continue;
                }
                if reach.why_not(t, r, own, &file, line, &text).is_some() {
                    continue;
                }
                if impact.dependents.len() >= ALL || impact.dependents.iter().filter(|d| d.uses == t.name).count() >= PER_THING {
                    continue;
                }
                if impact.dependents.iter().any(|d| d.repo == r.name && d.file == file && d.line == line && d.uses == t.name) {
                    continue;
                }
                impact.dependents.push(Dependent {
                    repo: r.name.clone(),
                    file: file.clone(),
                    line,
                    uses: t.name.clone(),
                    within: within(&r.path.join(&file), line),
                    text: text.trim().chars().take(160).collect(),
                });
            }
        }
    }
    impact
}

/// The roots searched for dependents (`[prs] impact_roots`, `~` made whole).
pub fn roots() -> Vec<PathBuf> {
    crate::config::Config::live().prs.impact_roots.iter().map(|r| PathBuf::from(crate::dispatch::expand(r.trim()))).filter(|p| p.is_dir()).collect()
}

/// Whether two diffs do just the same to a file, though its base may have moved on: the same lines
/// at the same place (as the lines around them tell), its mode, and what isn't text by its content's
/// id. Where that can't be told, they don't.
pub fn same(a: &FileDiff, b: &FileDiff) -> bool {
    let id = |x: &str, y: &str| !x.is_empty() && !y.is_empty() && (x.starts_with(y) || y.starts_with(x));
    if a.unread || b.unread || (&a.path, &a.was, a.gone, &a.mode, a.binary) != (&b.path, &b.was, b.gone, &b.mode, b.binary) {
        return false;
    }
    // The same file before: the same after, or not.
    if id(&a.old, &b.old) || a.binary {
        return id(&a.new, &b.new);
    }
    // (Only moved, or only its mode: neither ids nor lines.)
    a.hunks == b.hunks && (!a.hunks.is_empty() || (a.new.is_empty() && b.new.is_empty()))
}

/// What a diff changes, in short: the same for two that change the same lines, wherever those stand.
pub fn fingerprint(files: &[FileDiff]) -> String {
    let mut text = String::new();
    for f in files {
        text.extend([f.was.as_deref().unwrap_or(""), "\0", &f.path, "\n-", &f.removed.join("\n-"), "\n+", &f.added.join("\n+"), "\n"]);
    }
    format!("{:016x}", crate::worktrees::fnv(&text))
}

/// What depends on what merging a real PR changes (`prs::fetch_merging`).
pub fn of_pr(repo: &str, merging: &crate::prs::Merging, roots: &[PathBuf]) -> Impact {
    let mut i = scan(&merging.files, repo, roots);
    i.sha = merging.head.clone();
    i.base = merging.base.clone();
    i.read = fingerprint(&merging.files);
    i.checked_ms = crate::history::now_ms();
    i
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A git checkout with these files, added to its index (`git grep` reads it).
    pub(crate) fn repo(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (p, text) in files {
            let path = dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let git = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&dir).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success(), "git {args:?}");
        git(&["init", "-q"]);
        git(&["add", "-A"]);
    }

    /// The scratch repos of the validation: an API (the PR's repo), a dashboard that uses it, and one that doesn't.
    pub(crate) fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tower-impact-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        repo(
            &root,
            "shop-api",
            &[
                ("src/money.ts", "export function formatTotal(cents: number): string {\n  return (cents / 100).toFixed(2);\n}\n"),
                ("src/report.ts", "import { formatTotal } from './money';\n\nexport function dailyReport(rows: Row[]) {\n  return rows.map((r) => formatTotal(r.cents));\n}\n"),
                ("src/api/messages.ts", "export async function getMessages() {\n  return rows.map((t) => ({\n    id: t.id,\n    translated_text: t.text,\n  }));\n}\n"),
                ("src/util.ts", "function trimSpaces(s: string) {\n  return s.trim();\n}\nexport const clean = (s: string) => trimSpaces(s);\n"),
                ("README.md", "Call formatTotal to format a total.\n"),
            ],
        );
        repo(
            &root,
            "shop-web",
            &[
                ("src/cart/Total.tsx", "import { formatTotal } from 'shop-api/money';\n\nexport function renderTotal(cents: number) {\n  return <span>{formatTotal(cents)}</span>;\n}\n"),
                ("src/inbox/api.ts", "export async function loadMessages() {\n  const rows = await fetch('/v1/messages').then((r) => r.json());\n  return rows.map((r) => r.translated_text);\n}\n"),
            ],
        );
        repo(&root, "unrelated", &[("main.py", "def trimSpaces(s):\n    return s\n")]);
        root
    }

    /// A rename of an exported function, and of a field the API sends.
    pub(crate) const BREAKING: &str = "diff --git a/src/money.ts b/src/money.ts
--- a/src/money.ts
+++ b/src/money.ts
@@ -1,3 +1,3 @@
-export function formatTotal(cents: number): string {
+export function formatAmount(cents: number): string {
   return (cents / 100).toFixed(2);
 }
diff --git a/src/api/messages.ts b/src/api/messages.ts
--- a/src/api/messages.ts
+++ b/src/api/messages.ts
@@ -2,5 +2,5 @@
   return rows.map((t) => ({
     id: t.id,
-    translated_text: t.text,
+    translation: t.text,
   }));
";

    /// A rename inside one file: a helper nobody else can import.
    pub(crate) const INTERNAL: &str = "diff --git a/src/util.ts b/src/util.ts
--- a/src/util.ts
+++ b/src/util.ts
@@ -1,4 +1,4 @@
-function trimSpaces(s: string) {
+function squeeze(s: string) {
   return s.trim();
 }
-export const clean = (s: string) => trimSpaces(s);
+export const clean = (s: string) => squeeze(s);
";

    /// The scratch repos of a Go module's PR: the module (the PR's repo), a
    /// TypeScript API with a config key of the same name as its locals, and
    /// another Go module with a struct field of that name.
    pub(crate) fn go_scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tower-impact-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        repo(
            &root,
            "clip-analyzer",
            &[
                ("go.mod", "module example.com/clip-analyzer\n"),
                ("internal/bedrock/client.go", "package bedrock\n\nfunc (c *Client) retry(call func() error) error {\n\tfor attempt := 0; ; attempt++ {\n\t\tif attempt >= c.pace.Retries(err)-1 {\n\t\t\treturn err\n\t\t}\n\t}\n}\n"),
                ("cmd/clips/main.go", "package main\n\nfunc run(ctx context.Context) error {\n\tout, err := client.InvokeModel(ctx, body)\n\treturn use(out, err)\n}\n"),
                ("deploy/job.yaml", "command: [\"clips\"]\n"),
            ],
        );
        repo(
            &root,
            "media-api",
            &[
                ("src/settings/retry.ts", "export default () => ({\n  upstream: {\n    maxRetries: numberFrom('RETRY_LIMIT', 2),\n  },\n});\n"),
                ("src/answers/picker.ts", "export class Picker {\n  private readonly maxRetries: number;\n  async pick() {\n    return this.ask({ maxRetries: this.maxRetries });\n  }\n}\n"),
                ("src/calls/model.ts", "export async function callModel(input: Input) {\n  return bedrock.InvokeModel(input);\n}\nexport async function download(url: string) {\n  return Fetch(url);\n}\n"),
                ("src/clips/api.ts", "export async function loadSummary(id: string) {\n  const body = await get(`/clips/${id}`);\n  return body.scene_summary;\n}\n"),
                ("serverless.yml", "functions:\n  download:\n    handler: Fetch\n"),
            ],
        );
        repo(
            &root,
            "file-fetcher",
            &[
                ("internal/fetch/web/web.go", "package web\n\ntype Getter struct {\n\tmaxRetries int\n}\n\nfunc New() *Getter {\n\treturn &Getter{\n\t\tmaxRetries: retryLimit,\n\t}\n}\n"),
                ("internal/fetch/describe/describe.go", "package describe\n\nfunc (m *Model) Describe(ctx context.Context, b []byte) ([]byte, error) {\n\treturn m.c.InvokeModel(ctx, b)\n}\n"),
                ("go.mod", "module example.com/file-fetcher\n\nrequire example.com/clip-analyzer v1.4.0\n"),
                ("cmd/fetch/main.go", "package main\n\nfunc main() {\n\tb, err := sdk.Fetch(os.Args[1])\n\tcheck(b, err)\n}\n"),
            ],
        );
        root
    }

    /// A Go module's retry loop loses two locals (`x := …`) in a client file
    /// under `internal/`: the shape of a PR the search once called breaking,
    /// by a TypeScript config key and another Go module's struct field of
    /// the same name.
    pub(crate) const GO_LOCALS: &str = "diff --git a/internal/bedrock/client.go b/internal/bedrock/client.go
--- a/internal/bedrock/client.go
+++ b/internal/bedrock/client.go
@@ -40,22 +40,10 @@ func (c *Client) retry(call func() error) error {
-\tthrottleBackoff := firstWait
 \tfor attempt := 0; ; attempt++ {
 \t\terr := call()
-\t\tmaxRetries := baseRetries
-\t\tif busy(err) {
-\t\t\tmaxRetries = busyRetries
-\t\t}
-\t\tif attempt >= maxRetries-1 {
+\t\tif attempt >= c.pace.Retries(err)-1 {
 \t\t\treturn err
 \t\t}
-\t\twait = throttleBackoff
-\t\tthrottleBackoff = min(throttleBackoff*2, longestWait)
+\t\twait = c.pace.Wait(attempt)
";

    #[test]
    fn go_locals_a_ts_config_key_and_another_modules_field_only_share_the_name() {
        let root = go_scratch("go-locals");
        let i = scan(&parse_diff(GO_LOCALS), "acme/clip-analyzer", &[root]);
        // `maxRetries := …` is a local: no field, nothing to search for.
        assert!(i.things.is_empty(), "{:?}", i.things);
        assert!(i.dependents.is_empty() && !i.breaks(), "{:?}", i.dependents);
        assert_eq!(i.line(), "Nothing outside depends on what it changes (no name others can use changes; searched 3 repos)");
        assert!(!i.score().needs_review);
        assert_eq!(i.rules, RULES);
    }

    #[test]
    fn a_go_name_is_used_only_from_go_and_one_under_internal_only_from_its_own_module() {
        let root = go_scratch("go-names");
        let diff = "diff --git a/internal/bedrock/client.go b/internal/bedrock/client.go\n--- a/internal/bedrock/client.go\n+++ b/internal/bedrock/client.go\n@@\n-func (c *Client) InvokeModel(ctx context.Context, body []byte) ([]byte, error) {\n+func (c *Client) Invoke(ctx context.Context, body []byte) ([]byte, error) {\ndiff --git a/pkg/sdk/fetch.go b/pkg/sdk/fetch.go\n--- a/pkg/sdk/fetch.go\n+++ b/pkg/sdk/fetch.go\n@@\n-func Fetch(url string) ([]byte, error) {\n+func Get(url string) ([]byte, error) {\ndiff --git a/internal/api/handlers.go b/internal/api/handlers.go\n--- a/internal/api/handlers.go\n+++ b/internal/api/handlers.go\n@@\n \treturn gin.H{\n-\t\t\"scene_summary\": s.Summary,\n+\t\t\"summary\": s.Summary,\n-\t\tSceneCount: n,\n \t}\n";
        let i = scan(&parse_diff(diff), "acme/clip-analyzer", &[root]);
        let things: Vec<(&str, &str)> = i.things.iter().map(|t| (t.kind.as_str(), t.name.as_str())).collect();
        // An unquoted Go key sets a struct's field in a literal: no field of an API.
        assert_eq!(things, [("function", "InvokeModel"), ("function", "Fetch"), ("field", "scene_summary")]);
        let deps: Vec<String> = i.dependents.iter().map(|d| format!("{} {}", d.uses, d.said())).collect();
        // Its own module's Go call of the internal function; the call of the public one by a module that
        // requires it (not a YAML of a repo that doesn't); the field another language reads from what the API sends.
        assert_eq!(
            deps,
            [
                "InvokeModel clip-analyzer cmd/clips/main.go:4 in run",
                "Fetch file-fetcher cmd/fetch/main.go:4 in main",
                "scene_summary media-api src/clips/api.ts:3 in loadSummary",
            ],
            "{:#?}",
            i.dependents
        );
        // Not: TypeScript calling a same-named function, nor another module's Go calling into this one's internal/.
        assert!(!i.dependents.iter().any(|d| d.file.ends_with("calls/model.ts") || d.file.ends_with("describe.go")), "{:#?}", i.dependents);
    }

    #[test]
    fn a_renamed_function_and_an_api_field_another_repo_reads_are_breaking_changes() {
        let root = scratch("breaking");
        let i = scan(&parse_diff(BREAKING), "acme/shop-api", &[root.clone()]);
        assert_eq!(
            i.things.iter().map(|t| (t.kind.as_str(), t.name.as_str(), t.change.as_str(), t.renamed_to.as_deref())).collect::<Vec<_>>(),
            [("function", "formatTotal", "renamed", Some("formatAmount")), ("field", "translated_text", "renamed", Some("translation"))]
        );
        assert_eq!(i.searched, ["shop-api", "shop-web", "unrelated"]);
        let deps: Vec<(String, String, String)> = i.dependents.iter().map(|d| (d.uses.clone(), d.said(), d.text.clone())).collect();
        // The other repo's callers, with the function each is in; its own repo's caller outside the PR's files; not the README.
        assert!(deps.contains(&("formatTotal".into(), "shop-web src/cart/Total.tsx:4 in renderTotal".into(), "return <span>{formatTotal(cents)}</span>;".into())), "{deps:#?}");
        assert!(deps.iter().any(|d| d.1 == "shop-api src/report.ts:4 in dailyReport"), "{deps:#?}");
        assert!(deps.contains(&("translated_text".into(), "shop-web src/inbox/api.ts:3 in loadMessages".into(), "return rows.map((r) => r.translated_text);".into())), "{deps:#?}");
        assert!(!deps.iter().any(|d| d.1.contains("README") || d.1.starts_with("unrelated")), "{deps:#?}");
        assert!(i.breaks());
        let line = i.line();
        // Another repo's call is named first, before the PR's own repo and before an import.
        assert!(line.starts_with("Breaking change: renames formatTotal to formatAmount, used by shop-web src/cart/Total.tsx:4 in renderTotal and 3 more"), "{line}");
        assert!(line.contains("renames the field translated_text to translation, used by shop-web src/inbox/api.ts:3 in loadMessages"), "{line}");
        let s = i.score();
        assert!(s.needs_review && s.flags == ["breaking"] && s.line.starts_with("Needs review: a breaking change (renames formatTotal to formatAmount, used by"), "{s:?}");
    }

    #[test]
    fn a_purely_internal_change_breaks_nothing_and_says_so() {
        let root = scratch("internal");
        let i = scan(&parse_diff(INTERNAL), "acme/shop-api", &[root]);
        assert!(i.things.is_empty(), "a helper nobody else can import: {:?}", i.things);
        assert!(i.dependents.is_empty() && !i.breaks());
        assert_eq!(i.line(), "Nothing outside depends on what it changes (no name others can use changes; searched 3 repos)");
        assert!(!i.score().needs_review);
        // An exported name nobody uses: named, and nothing found.
        let lonely = "diff --git a/src/util.ts b/src/util.ts\n--- a/src/util.ts\n+++ b/src/util.ts\n@@ -4 +4 @@\n-export const clean = (s: string) => trimSpaces(s);\n";
        let root = scratch("lonely");
        let i = scan(&parse_diff(lonely), "acme/shop-api", &[root]);
        assert_eq!(i.things.len(), 1);
        assert_eq!(i.line(), "Nothing outside depends on what it changes (removes clean; searched 3 repos)");
        // A reviewer's word: a break it found by running the dependents' tests counts; a clean run is said.
        let mut i = i;
        i.report("clean", "tsc --noEmit in shop-web: no errors", "t9", "", 1).unwrap();
        assert!(!i.breaks() && i.line().ends_with("checked: tsc --noEmit in shop-web: no errors)"), "{}", i.line());
        i.report("breaks", "the mobile app's sync job reads clean from the SDK (shop-mobile src/sync.kt in syncAll)", "t9", "", 2).unwrap();
        assert!(i.breaks() && i.line() == "Breaking change: the mobile app's sync job reads clean from the SDK (shop-mobile src/sync.kt in syncAll)", "{}", i.line());
        assert!(i.report("maybe", "x", "t9", "", 3).is_err() && i.report("breaks", " ", "t9", "", 3).is_err());
    }

    #[test]
    fn a_clean_check_at_its_head_clears_what_the_search_by_name_found_and_says_why_when_it_cant() {
        let root = scratch("cleared");
        let mut i = scan(&parse_diff(BREAKING), "acme/shop-api", &[root]);
        i.sha = "h2".into();
        let found = i.dependents.len();
        assert!(i.breaks() && found == 5 && i.uncleared("h2").is_none(), "no clean check given, nothing to explain: {found}");
        // Recorded before the tower kept the commit a check is made at: clears nothing, and says so.
        i.reports.push(Report { verdict: "clean".into(), text: "tsc in shop-web".into(), by: "t9".into(), at_ms: 1, sha: String::new() });
        assert!(i.breaks());
        assert_eq!(
            i.uncleared("h2").unwrap(),
            "the clean check by t9 was recorded before the tower kept the commit a check is made at: say it again (tower impact <pr> clean \"…\") to clear it at h2"
        );
        // Made at an older commit: which, and which the search read.
        i.report("clean", "tsc in shop-web", "t9", "h1", 2).unwrap();
        assert!(i.breaks());
        assert_eq!(i.uncleared("h2").unwrap(), "the clean check by t9 was made at h1, not at h2, the commit whose diff the search read: check again at it");
        // At the PR's head, which the search hasn't read yet: it counts once the search has.
        let mut ahead = i.clone();
        ahead.report("clean", "tsc in shop-web", "t9", "h3", 3).unwrap();
        assert!(ahead.breaks() && ahead.uncleared("h3").unwrap().contains("is at its head h3, which the search hasn't read yet (it read h2)"), "{:?}", ahead.uncleared("h3"));
        // At the head the search read: what it found by name no longer counts, and the line says why.
        i.report("clean", "tsc --noEmit and npm test in shop-web pass against it", "t9", "h2", 4).unwrap();
        assert!(!i.breaks() && i.breaking().is_empty() && i.uncleared("h2").is_none());
        assert_eq!(i.dependents.len(), found, "what it found is kept, cleared");
        assert_eq!(
            i.line(),
            "Nothing outside breaks (checked at its head h2 by t9: tsc --noEmit and npm test in shop-web pass against it; the search by name found 5 uses of formatTotal, translated_text elsewhere)"
        );
        assert!(!i.score().needs_review && i.score().line == crate::prscore::LOW_LINE);
        // A break someone reported stands: a clean check clears only what the search by name found.
        i.report("breaks", "shop-mobile's sync reads translated_text (src/sync.kt in syncAll)", "t4", "h2", 5).unwrap();
        assert!(i.breaks());
        assert_eq!(i.breaking(), ["shop-mobile's sync reads translated_text (src/sync.kt in syncAll)"]);
        assert!(i.uncleared("h2").unwrap().starts_with("a break reported by t4 stands (shop-mobile's sync reads"), "{:?}", i.uncleared("h2"));
    }

    #[test]
    fn an_impact_stored_before_rules_and_heads_were_kept_reads_as_old() {
        let old: Impact = serde_json::from_str(r#"{"sha":"h1","dependents":[{"repo":"web","file":"a.ts","line":1,"uses":"x"}],"reports":[{"verdict":"clean","text":"ran it","by":"t9","at_ms":1}]}"#).unwrap();
        assert_eq!((old.rules, old.reports[0].sha.as_str()), (0, ""));
        assert!(old.breaks() && old.cleared().is_none());
        // What the tower makes now, found or not, is by the rules it has.
        assert_eq!(Impact::default().rules, RULES);
        let back: Impact = serde_json::from_str(&serde_json::to_string(&Impact::default()).unwrap()).unwrap();
        assert_eq!(back.rules, RULES);
    }

    #[test]
    fn what_a_diff_changes_that_others_use() {
        let d = |kind: &str, line: &str| definition(line).filter(|(k, _)| *k == kind).map(|(_, n)| n);
        assert_eq!(d("function", "export async function getMessages() {"), Some("getMessages".into()));
        assert_eq!(d("type", "export interface Message {"), Some("Message".into()));
        assert_eq!(d("function", "pub fn merge_title(refs: &[PrRef]) -> String {"), Some("merge_title".into()));
        assert_eq!(d("type", "pub(crate) struct Gate {"), Some("Gate".into()));
        assert_eq!(d("function", "def load_rows(path):"), Some("load_rows".into()));
        assert_eq!(definition("    def method(self):"), None, "a method is its class's");
        assert_eq!(definition("def _private():"), None);
        assert_eq!(d("function", "func (s *Server) HandleOrders(w http.ResponseWriter) {"), Some("HandleOrders".into()));
        assert_eq!(definition("func handleOrders() {"), None, "unexported in Go");
        assert_eq!(d("function", "suspend fun syncAll(api: Api) {"), Some("syncAll".into()));
        assert_eq!(definition("private fun helper() {"), None);
        assert_eq!(definition("function local() {"), None, "not exported in JS");
        // A signature that changes; a route, a config key and an event it no longer has; a column a migration drops.
        let diff = "diff --git a/src/api/orders.ts b/src/api/orders.ts\n--- a/src/api/orders.ts\n+++ b/src/api/orders.ts\n@@\n-export function createOrder(cart: Cart) {\n+export function createOrder(cart: Cart, user: User) {\n-router.get('/v1/orders/:id', show);\n-const key = process.env.ORDERS_API_KEY;\n-bus.emit('order.created', order);\ndiff --git a/db/migrations/0043_drop.sql b/db/migrations/0043_drop.sql\n--- /dev/null\n+++ b/db/migrations/0043_drop.sql\n@@\n+ALTER TABLE orders DROP COLUMN IF EXISTS legacy_total;\n+ALTER TABLE orders RENAME COLUMN shipping_fee TO shipping_cents;\n";
        let t = things(&parse_diff(diff));
        let got: Vec<(&str, &str, &str)> = t.iter().map(|t| (t.kind.as_str(), t.name.as_str(), t.change.as_str())).collect();
        assert_eq!(
            got,
            [
                ("function", "createOrder", "signature"),
                ("route", "/v1/orders/:id", "removed"),
                ("config", "ORDERS_API_KEY", "unread"),
                ("event", "order.created", "removed"),
                ("column", "legacy_total", "removed"),
                ("column", "shipping_fee", "renamed"),
            ]
        );
        assert_eq!(t[5].renamed_to.as_deref(), Some("shipping_cents"));
        assert_eq!(t[0].said(), "changes the signature of createOrder");
        // A local (`:=`) isn't a key; in Go only a quoted key is an API's field; a file's language by its extension.
        assert_eq!(key_of("\t\tmaxRetries := baseRetries"), None);
        assert_eq!(key_of("  maxRetries: 3,"), Some("maxRetries".into()));
        assert_eq!(key_of("std::env::var"), None);
        assert_eq!(field_of("internal/api/handlers.go", "\t\tmaxRetries: 3,"), None);
        assert_eq!(field_of("internal/api/handlers.go", "\t\t\"max_retries\": 3,"), Some("max_retries".into()));
        assert_eq!(field_of("src/api/handlers.ts", "  maxRetries: 3,"), Some("maxRetries".into()));
        assert_eq!((lang("a/b.go"), lang("a/b.tsx"), lang("serverless.yml"), lang("Makefile")), (Some("go"), Some("js"), None, None));
        // A field of a file that isn't an API's, or a common key: not searched for.
        let ui = "diff --git a/src/components/Card.tsx b/src/components/Card.tsx\n--- a/src/components/Card.tsx\n+++ b/src/components/Card.tsx\n@@\n-  translated_text: t,\n";
        assert!(things(&parse_diff(ui)).is_empty());
        let common = "diff --git a/src/api/x.ts b/src/api/x.ts\n--- a/src/api/x.ts\n+++ b/src/api/x.ts\n@@\n-  status: s,\n";
        assert!(things(&parse_diff(common)).is_empty());
    }

    #[test]
    fn a_diffs_paths_are_read_whatever_is_in_them() {
        let d = "diff --git a/docs/a b/c d.md b/docs/a b/c d.md\nindex 1a2b3c4..5d6e7f8 100644\n--- a/docs/a b/c d.md\t\n+++ b/docs/a b/c d.md\t\n@@ -1 +1 @@\n-a\n+b\n\
                 diff --git a/img/a b/x.png b/img/a b/x.png\ndeleted file mode 100644\nindex 1a2b3c4..0000000\nBinary files differ\n\
                 diff --git a/old.ts b/new.ts\nsimilarity index 100%\nrename from old.ts\nrename to new.ts\n\
                 diff --git \"a/gr\\303\\274n.ts\" \"b/gr\\303\\274n.ts\"\nindex 1a2b3c4..5d6e7f8 100644\n";
        let f = parse_diff(d);
        assert_eq!(f.iter().map(|f| (f.path.as_str(), f.was.as_deref(), f.old.as_str(), f.gone)).collect::<Vec<_>>(), [
            ("docs/a b/c d.md", None, "1a2b3c4", false),
            ("img/a b/x.png", None, "1a2b3c4", true),
            ("new.ts", Some("old.ts"), "", false),
            ("gr\\303\\274n.ts", None, "1a2b3c4", false),
        ]);
    }

    /// The same change on a base that moved on, and none that only looks like it.
    #[test]
    fn the_same_change_is_the_same_place_mode_and_content() {
        let one = |d: &str| parse_diff(d).remove(0);
        let both = |a: &str, b: &str| (same(&one(a), &one(b)), same(&one(b), &one(a)));
        let pay = |ids: &str, at: &str, body: &str| format!("diff --git a/src/pay.ts b/src/pay.ts\nindex {ids} 100644\n--- a/src/pay.ts\n+++ b/src/pay.ts\n@@ -{at} @@ class Till {{\n{body}");
        let above = "   pay(user) {\n+    allowed(user);\n     charge(user);\n   }\n";
        let below = "   pay(user) {\n     charge(user);\n+    allowed(user);\n   }\n";
        let was = pay("1111111..2222222", "3,3 +3,4", above);
        // Its base changed another place of the file: further down, and with other ids.
        assert_eq!(both(&was, &pay("3333333..4444444", "9,3 +9,4", above)), (true, true));
        // (GitHub may give more of an id.)
        assert_eq!(both(&was, &pay("111111122..222222233", "3,3 +3,4", above)), (true, true));
        // The same lines at another place; the same file before, and another one after.
        assert_eq!(both(&was, &pay("3333333..4444444", "3,3 +3,4", below)), (false, false));
        assert_eq!(both(&was, &pay("1111111..4444444", "30,3 +30,4", above)), (false, false));
        // Another mode besides; an id with no lines to it.
        let mode = |m: &str| format!("diff --git a/run.sh b/run.sh\n{m}index 1111111..2222222\n--- a/run.sh\n+++ b/run.sh\n@@ -1 +1,2 @@\n one\n+two\n");
        assert_eq!(both(&mode(""), &mode("old mode 100644\nnew mode 100755\n")), (false, false));
        let bare = |ids: &str| format!("diff --git a/big.json b/big.json\nindex {ids} 100644\n");
        assert_eq!(both(&bare("1111111..2222222"), &bare("3333333..4444444")), (false, false));
        // What isn't text: by what it becomes.
        let key = |ids: &str| format!("diff --git a/app.p12 b/app.p12\nindex {ids} 100644\nBinary files a/app.p12 and b/app.p12 differ\n");
        assert_eq!(both(&key("1111111..2222222"), &key("1111111..3333333")), (false, false));
        assert_eq!(both(&key("1111111..2222222"), &key("4444444..2222222")), (true, true));
        // Only moved, and only another mode.
        let moved = |to: &str| format!("diff --git a/old.ts b/{to}\nsimilarity index 100%\nrename from old.ts\nrename to {to}\n");
        assert_eq!((both(&moved("new.ts"), &moved("new.ts")), both(&moved("new.ts"), &moved("other.ts"))), ((true, true), (false, false)));
    }

    /// A file's lines are its lines, also those that look like a diff's headings.
    #[test]
    fn a_line_that_looks_like_a_heading_is_a_line() {
        let d = "diff --git a/db/1.sql b/db/1.sql\nindex 1111111..2222222 100644\n--- a/db/1.sql\n+++ b/db/1.sql\n@@ -1,3 +1,3 @@\n select 1;\n--- the old way\n+++ b/docs/notes.md\n select 2;\n\\ No newline at end of file\n";
        let f = parse_diff(d);
        assert_eq!((f.len(), f[0].path.as_str(), &f[0].removed, &f[0].added), (1, "db/1.sql", &vec!["-- the old way".to_string()], &vec!["++ b/docs/notes.md".to_string()]));
    }

    /// The routes `diff` takes away from a repo with these files, and which another repo's app calls.
    fn routes(name: &str, files: &[(&str, &str)], diff: &str) -> Vec<String> {
        let root = std::env::temp_dir().join(format!("tower-impact-routes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        repo(&root, "till", files);
        repo(&root, "phone", &[("app/Api.kt", "package app\n\nfun close(id: String) = http.delete(\"/v1/orders/$id\")\n")]);
        let i = scan(&parse_diff(diff), "acme/till", &[root]);
        assert_eq!(i.breaks(), !i.things.is_empty(), "{:#?}", i.dependents);
        i.things.iter().map(|t| format!("{} {}", t.kind, t.name)).collect()
    }

    /// A round's merge card said it removes a route the phone app calls: only lines of a test had
    /// gone that call it, each with a name of its own for the id.
    #[test]
    fn a_line_out_of_a_test_removes_no_route() {
        let none = Vec::<String>::new();
        let rs = "fn serve(r: Request) {\n    match parts(&r) {\n        [\"v1\", \"orders\", id] => close(id),\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn closes() {\n        assert_eq!(r.delete(&format!(\"/v1/orders/{c}\")).0, 200);\n    }\n}\n";
        let line = "-        assert_eq!(r.delete(&format!(\"/v1/orders/{c}\")).0, 200);\n";
        let hunk = |heading: &str, body: &str| format!("diff --git a/src/web.rs b/src/web.rs\n--- a/src/web.rs\n+++ b/src/web.rs\n@@ -11 +11 @@{heading}\n{body}");
        assert_eq!(routes("rs", &[("src/web.rs", rs)], &hunk(" mod tests {", line)), none);
        // Where its tests begin inside the hunk; a test file of its own.
        assert_eq!(routes("rs2", &[("src/web.rs", rs)], &hunk(" fn serve(r: Request) {", &format!(" }}\n \n #[cfg(test)]\n mod tests {{\n{line}"))), none);
        assert_eq!(routes("ts", &[("tests/orders.test.ts", "")], &hunk("", "-  await api.delete('/v1/orders/7');\n").replace("src/web.rs", "tests/orders.test.ts")), none);
        // The same line in its code, or where nobody can tell: a route gone.
        let gone = ["route /v1/orders/{c}"];
        assert_eq!(routes("code", &[("src/web.rs", "")], &hunk(" fn serve(r: Request) {", line)), gone);
        assert_eq!(routes("untold", &[("src/web.rs", "")], &hunk("", line)), gone);
        // After its tests comes code again.
        assert_eq!(routes("after", &[("src/web.rs", "")], &hunk(" mod tests {", &format!(" }}\n fn more() {{\n{line}"))), gone);
        // In both: the one in the code counts.
        assert_eq!(routes("both", &[("src/web.rs", rs)], &format!("{}@@ -2 +2 @@ fn serve(r: Request) {{\n{line}", hunk(" mod tests {", line))), gone);
        // A new test that it is gone doesn't bring it back.
        let app = "-app.delete('/v1/orders/:id', close);\n";
        let test = "diff --git a/tests/orders.test.ts b/tests/orders.test.ts\n--- a/tests/orders.test.ts\n+++ b/tests/orders.test.ts\n@@ -1 +1 @@\n+expect((await api.delete('/v1/orders/:id')).status).toBe(404);\n";
        assert_eq!(routes("404", &[("src/web.ts", "")], &format!("{}{test}", hunk("", app).replace("web.rs", "web.ts"))), ["route /v1/orders/:id"]);
    }

    #[test]
    fn a_route_that_still_stands_in_the_new_code_is_not_removed() {
        let none = Vec::<String>::new();
        let gone = ["route /v1/orders/:id"];
        let d = |body: &str| format!("diff --git a/src/web.ts b/src/web.ts\n--- a/src/web.ts\n+++ b/src/web.ts\n@@ -1 +1 @@\n{body}");
        let web = "app.get('/v1/orders/:id', show);\napp.delete('/v1/orders/:id', close);\n";
        // Its parameter only has another name now.
        assert_eq!(routes("renamed", &[("src/web.ts", web)], &d("-app.delete('/v1/orders/:id', close);\n+app.delete('/v1/orders/:order', close);\n")), none);
        // It stood there twice, and one is left.
        assert_eq!(routes("twice", &[("src/web.ts", &format!("{web}app.delete('/v1/orders/:id', close);\n"))], &d("-app.delete('/v1/orders/:id', close);\n")), none);
        // Its other method, a call to it, a comment and a test are no longer the route itself, and another file may be another server's.
        let more = [("src/web.ts", web), ("src/call.ts", "// app.delete('/v1/orders/:id')\napi.delete('/v1/orders/:id');\n"), ("tests/web.test.ts", "app.delete('/v1/orders/:id', close);\n"), ("other/web.ts", web)];
        assert_eq!(routes("gone", &more, &d("-app.delete('/v1/orders/:id', close);\n")), gone);
        // What only went there never was the route: with it still in the code nothing is removed, else nobody can tell.
        let went = d("-  await fetch('/v1/orders/:id');\n");
        assert_eq!(routes("went", &more, &went), none);
        assert_eq!(routes("went-alone", &[("src/web.ts", "  await fetch('/v1/orders/:id');\n")], &went), gone);
        // The PR's repo isn't here to ask.
        let root = std::env::temp_dir().join(format!("tower-impact-routes-away-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        repo(&root, "phone", &[("app/Api.kt", "fun close(id: String) = http.delete(\"/v1/orders/$id\")\n")]);
        assert!(scan(&parse_diff(&went), "acme/till", &[root]).breaks());
    }
}
