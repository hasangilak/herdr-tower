//! Restarting a Claude Code session on an update that is installed: what the
//! tower reads for it, what it keeps, and what it says (`daemon::restart`
//! does it).
//!
//! Claude Code installs an update beside the one a session runs, and says so
//! right over the input box ("Update installed · /restart to apply").
//! `/restart` starts the new version in the same process and terminal, with
//! the same conversation, name, model, effort and permission mode. Ultracode
//! is on for one start only: it is off after it, and nothing says so.
//!
//! - **The screen** (`read`): the input box and what is typed in it, the line
//!   over it, and what the footer says. None while anything else is there (a
//!   dialog, a panel, a side column).
//! - **Its answers** (`answer_to`): what `/effort` and `/restart` printed, from
//!   the transcript, where they are whole.
//! - **As it was** (`Before`, `changed`): what has to be the same again.
//! - **The book** (`restarts.json`): one entry per conversation, with the stage
//!   it is in, written before each step, so a daemon that ends in between goes
//!   on from there, and none is restarted twice for one update.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claude_code::Version;
use crate::daemon::progress::{Typing, chat, without_chat};
use crate::failover::Card;

/// How long a session has to be left alone before it is restarted.
pub const QUIET_MS: u64 = 5 * 60_000;
/// How long the one in the shown tab has to: someone may be reading there.
pub const SHOWN_MS: u64 = 30 * 60_000;
/// How long the new version may take to come up, before it is looked at again with the other looks.
pub const BACK_MS: u64 = 60_000;
/// How long what is left to do waits for the session to be free (someone types there, a dialog is open).
pub const OWED_MS: u64 = 30 * 60_000;
/// When one that couldn't be restarted is tried again: nothing of it changed.
const AGAIN_MS: [u64; 4] = [30 * 60_000, 2 * 3600_000, 6 * 3600_000, 24 * 3600_000];
/// When one is, of whose restart nothing went in (something held the typing
/// up for a moment): soon the first times, then like the others.
const SOON_MS: [u64; 3] = [3 * 60_000, 5 * 60_000, 10 * 60_000];
/// After so many of those in a row the user hears that it stays on the old version.
pub const TELL_AFTER: u32 = 3;
/// A wake-up or a scheduled prompt may come this much late.
const LATE_MS: u64 = 2 * 60_000;
/// An entry that is over is kept this long.
const KEEP_MS: u64 = 30 * 24 * 3600_000;

/// What the line over the input box says once an update waits (its end, "/restart to apply", may be cut off).
const UPDATE: &str = "Update installed";

// ---- the screen ----

/// A Claude Code session's screen at its input box.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Screen {
    /// What is typed in the box and not sent.
    pub typed: String,
    /// An update waits for a restart.
    pub update: bool,
    /// A draft is put aside (ctrl+s): a restart would lose it.
    pub stashed: bool,
    /// The footer counts background work (`1 shell`).
    pub background: bool,
    /// The footer offers a key for something that goes on or is open (`esc to interrupt`), or a side chat beside it
    /// goes on under what shows of it: an answer may still be written there.
    pub open: bool,
    /// The permission mode, in the footer's words (`plan mode`).
    pub mode: Option<String>,
    /// The words of the conversation over the box, and of a side chat beside it: the same as long as nothing happens there.
    pub words: u64,
}

/// A line that is only a rule (the box's lower edge).
fn rule(l: &str) -> bool {
    let l = l.trim();
    l.chars().count() >= 10 && l.chars().all(|c| c == '─')
}

/// `screen` at its input box. None when the box isn't what it ends on: a
/// dialog or a panel takes its place, a side column stands beside the chat, or
/// another program runs there.
pub fn read(screen: &str) -> Option<Screen> {
    // A side chat beside it is in nobody's way while the typing goes to the session: it is there again after a
    // restart. (What is half typed in it wouldn't be, nor an answer that is still written.)
    let (own, beside) = match chat(screen) {
        Some(c) if c.typing == Typing::Session && !c.draft && !c.coming => (without_chat(screen), Some(c)),
        Some(_) => return None,
        None if crate::questions::has_side(screen) => return None,
        None => (screen.to_string(), None),
    };
    let under = beside.as_ref().is_some_and(|c| c.under > 0);
    let beside = beside.map(|c| format!("{:?} {} {}", c.said, c.over, c.under));
    let screen = own.as_str();
    let lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    let low = lines.iter().rposition(|l| rule(l))?;
    // Its upper edge may carry the session's name ("──── fix-login ─").
    let top = lines[..low].iter().rposition(|l| l.starts_with("────"))?;
    let first = lines.get(top + 1).filter(|_| top + 1 < low)?.strip_prefix('❯')?;
    let foot: Vec<&str> = lines[low + 1..].iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    // Under it only the footer (and a status line of the user's own): never another prompt or menu.
    if foot.len() > 8 || foot.iter().any(|l| l.starts_with(['❯', '›'])) {
        return None;
    }
    let typed = std::iter::once(first)
        .chain(lines[top + 2..low].iter().copied())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    // (What an empty box of a new session shows.)
    let typed = if typed.starts_with("Try \"") && typed.ends_with('"') { String::new() } else { typed };
    let over = top.checked_sub(1).map_or("", |i| lines[i].trim());
    let parts: Vec<&str> = foot.iter().flat_map(|l| l.split('·')).map(str::trim).collect();
    Some(Screen {
        typed,
        update: offered(over),
        stashed: over.contains("stashed"),
        background: parts.iter().any(|p| counts_work(p)),
        open: parts.iter().any(|p| p.starts_with("esc ") || p.to_lowercase().starts_with("enter to ")) || under,
        mode: parts.iter().find_map(|p| mode_in(p)),
        words: digest(&lines[..top.saturating_sub(1)].iter().copied().chain(beside.as_deref()).collect::<Vec<_>>()),
    })
}

/// Whether the line over the box offers `/restart` for an update. (Its end may
/// be cut off. "Restart to update", without the slash, is another offer:
/// `/restart` isn't what Claude Code asks for there.)
fn offered(over: &str) -> bool {
    let Some((_, rest)) = over.split_once(UPDATE) else { return false };
    let rest = rest.trim_start_matches([' ', '·']).trim_end_matches('…').to_lowercase();
    let word = rest.split_whitespace().next().unwrap_or("");
    word.is_empty() || !"restart".starts_with(word)
}

/// The next key towards the whole conversation in Claude Code's own dialog
/// "Resume from summary / Resume full session as-is" (a long conversation left
/// alone for a while), which only a restart brings up. One at a time: enter is
/// for a cursor that is seen on the right line. None: it isn't that dialog.
pub fn resume_key(screen: &str) -> Option<&'static str> {
    let lines: Vec<&str> = screen.lines().collect();
    towards(&lines, "Resume full session", "Resume from summary")
}

/// The next key towards "Yes, add it" where Claude Code asks once more about
/// a folder the session was started with (`--add-dir`): it had that one, and
/// the restart alone asks. None for any other folder: that is the user's.
pub fn folder_key(screen: &str, folders: &[PathBuf]) -> Option<&'static str> {
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines.iter().rposition(|l| l.trim() == "Adding a new directory:")?;
    let asked = real(Path::new(lines.get(at + 1)?.trim()));
    folders.iter().any(|f| real(f) == asked).then(|| towards(&lines[at..], "Yes, add it", "No, "))?
}

/// A folder without its links (`/tmp` is one), as far as it is there.
fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// One key from the option `from`, where the cursor stands, to `to`, or enter
/// on it. None: the cursor is on neither.
fn towards(lines: &[&str], to: &str, from: &str) -> Option<&'static str> {
    let cursor = lines.iter().rposition(|l| l.trim_start().starts_with('❯'))?;
    let option = |words: &str| {
        lines.iter().rposition(|l| {
            l.trim_start_matches(|c: char| c == '❯' || c == '.' || c.is_ascii_digit() || c.is_whitespace()).starts_with(words)
        })
    };
    let (from, to) = (option(from)?, option(to)?);
    match cursor {
        c if c == to => Some("enter"),
        c if c == from => Some(if to > from { "down" } else { "up" }),
        _ => None,
    }
}

/// The folders a command line adds (`--add-dir a b`, `--add-dir=a`), from `cwd` on.
pub fn folders(argv: &[String], cwd: &str) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut adds = false;
    for a in argv {
        if let Some(one) = a.strip_prefix("--add-dir=") {
            (adds, out) = (false, [out, vec![one]].concat());
        } else if a.starts_with('-') {
            adds = a == "--add-dir";
        } else if adds {
            out.push(a);
        }
    }
    out.into_iter().map(|f| Path::new(cwd).join(f)).collect()
}

/// `1 shell`, `2 monitors`: background work of this session. (`← 2 agents` are other sessions.)
fn counts_work(part: &str) -> bool {
    let mut words = part.split_whitespace();
    let count = words.next().is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0));
    count && words.any(|w| matches!(w.trim_end_matches('s'), "shell" | "monitor" | "task" | "agent" | "subagent" | "workflow"))
}

/// `⏵⏵ auto mode on (shift+tab to cycle)` → `auto mode`.
fn mode_in(part: &str) -> Option<String> {
    let p = part.split(" (").next().unwrap_or(part).trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    let mode = p.strip_suffix(" on")?;
    (mode.ends_with(" mode") || matches!(mode, "accept edits" | "bypass permissions")).then(|| mode.to_string())
}

fn digest(lines: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for w in lines.iter().flat_map(|l| l.split(|c: char| !c.is_alphanumeric())).filter(|w| !w.is_empty()) {
        w.hash(&mut h);
    }
    h.finish()
}

// ---- what its commands answered ----

/// What the last of `commands` in these transcript rows printed (None: none was run, or it hasn't answered).
pub fn answer_to(rows: &str, commands: &[&str]) -> Option<String> {
    let mut asked = false;
    let mut answer = None;
    for row in rows.lines() {
        let Ok(v) = serde_json::from_str::<Value>(row) else { continue };
        let Some(text) = own_text(&v) else { continue };
        if let Some(name) = text.strip_prefix("<command-name>/").and_then(|t| t.split('<').next()) {
            asked = commands.contains(&name);
            if asked {
                answer = None;
            }
        } else if asked && let Some(out) = printed(text) {
            answer = Some(out);
        }
    }
    answer
}

/// Whether these rows, written since `/restart`, hold a command that isn't the
/// tower's own: someone is at that session.
pub fn someone_there(rows: &str) -> bool {
    let command = |row: &str| -> Option<bool> {
        let v = serde_json::from_str::<Value>(row).ok()?;
        let text = own_text(&v)?;
        let name = text.strip_prefix("<command-name>/")?.split('<').next()?;
        let args = text.split_once("<command-args>").and_then(|(_, t)| t.split('<').next()).unwrap_or("").trim();
        Some(!(matches!(name, "restart" | "update") || name == "effort" && matches!(args, "status" | "ultracode")))
    };
    rows.lines().any(|r| command(r) == Some(true))
}

/// What a row says of a command Claude Code ran itself: the command, or what it printed.
fn own_text(row: &Value) -> Option<&str> {
    match row["type"].as_str() {
        Some("user") => row["message"]["content"].as_str(),
        Some("system") if row["subtype"] == "local_command" => row["content"].as_str(),
        _ => None,
    }
    .map(str::trim_start)
}

fn printed(text: &str) -> Option<String> {
    let out = ["<local-command-stdout>", "<local-command-stderr>"].iter().find_map(|t| text.strip_prefix(t))?;
    Some(plain(out.split("</local-command-").next().unwrap_or(out)))
}

/// Without its colours.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// What `/effort status` says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effort {
    pub level: String,
    pub ultracode: bool,
}

/// "Current effort level: high (…) · Ultracode on", "Effort level: auto (currently high)".
pub fn effort_of(answer: &str) -> Option<Effort> {
    let rest = answer
        .strip_prefix("Current effort level: ")
        .or_else(|| Some(answer.strip_prefix("Effort level: auto (currently ")?.split(')').next()?))?;
    let level: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    (!level.is_empty()).then(|| Effort { level, ultracode: answer.contains("· Ultracode on") })
}

/// `/effort ultracode` turned it on.
pub fn turned_on(answer: &str) -> bool {
    answer.starts_with("Ultracode on")
}

/// What `/restart` answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    /// It started again (on the update, or on what it ran).
    Started,
    /// It didn't, and says why. Nothing changed.
    Refused(String),
}

pub fn restart_said(answer: &str) -> Said {
    // (An older version may be the one it is to run on: a release that was taken back.)
    if ["Successfully updated from ", "Successfully downgraded from ", "Session resumed"].iter().any(|w| answer.starts_with(w)) {
        Said::Started
    } else {
        Said::Refused(answer.to_string())
    }
}

/// A refusal that stays one however long the tower waits.
fn for_good(said: &str) -> bool {
    [
        "background session",
        "isn't being saved",
        "isn't saved to disk",
        "started with",
        "saved file can't be found",
        "this session here",
        "is on hold",
        "restrictions a restart can't carry over",
        "Restart manually",
    ]
    .iter()
    .any(|w| said.contains(w))
}

/// Whether the session waits for a wake-up it set itself (a `/loop` that
/// paces itself): Claude Code doesn't set it again after a restart.
pub fn wakes_itself(rows: &str, now_ms: u64) -> bool {
    let mut due = 0;
    for row in rows.lines().filter(|l| l.contains("\"ScheduleWakeup\"")) {
        let Ok(v) = serde_json::from_str::<Value>(row) else { continue };
        let at = v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0);
        for c in
            v["message"]["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_use" && c["name"] == "ScheduleWakeup")
        {
            let input = &c["input"];
            // (Claude Code keeps the delay within an hour.)
            due = if input["stop"] == true {
                0
            } else {
                at + input["delaySeconds"].as_f64().unwrap_or(3600.0).clamp(60.0, 3600.0) as u64 * 1000
            };
        }
    }
    due > 0 && due + LATE_MS > now_ms
}

/// The prompts scheduled in a session (`CronCreate`, which a `/loop` with a
/// fixed interval uses too), as its transcript tells them row by row. They
/// live in the session's program: whether `/restart` keeps them isn't known,
/// and nobody would miss one that never comes. What can't be told counts as
/// one that waits.
#[derive(Debug, Default)]
pub struct Planned {
    /// The conversations `/clear` left for this one: what was scheduled in them goes on.
    pub cleared: Vec<String>,
    /// The jobs that were deleted, also some from before a `/clear`.
    pub deleted: BTreeSet<String>,
    /// All jobs were listed here, also those from before a `/clear`.
    pub listed: bool,
    /// Calls whose result isn't there yet, by their id.
    asked: HashMap<String, Value>,
    /// Until when each job may still come.
    jobs: BTreeMap<String, u64>,
}

impl Planned {
    pub fn row(&mut self, row: &str) {
        if !row.contains("\"Cron") && !row.contains("\"derived-from\"") && !self.asked.keys().any(|id| row.contains(id.as_str())) {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(row) else { return };
        if v["type"] == "derived-from" {
            let from = v["sessions"].as_array().into_iter().flatten().filter(|s| s["via"] == "clear");
            self.cleared.extend(from.filter_map(|s| s["id"].as_str().map(String::from)));
        }
        // (Claude Code keeps copies of its requests there too.)
        if !matches!(v["type"].as_str(), Some("assistant" | "user")) {
            return;
        }
        let at = v["timestamp"].as_str().and_then(crate::releases::ms_of_iso);
        for c in v["message"]["content"].as_array().into_iter().flatten() {
            let text = |k: &str| c[k].as_str().unwrap_or_default();
            if text("type") == "tool_use" && matches!(text("name"), "CronCreate" | "CronDelete" | "CronList") {
                self.asked.insert(text("id").into(), c.clone());
            } else if text("type") == "tool_result"
                && let Some(call) = self.asked.remove(text("tool_use_id"))
                && c["is_error"] != true
            {
                self.answered(&call, &v["toolUseResult"], at);
            }
        }
    }

    fn answered(&mut self, call: &Value, said: &Value, at: Option<u64>) {
        let input = &call["input"];
        match call["name"].as_str() {
            Some("CronCreate") => {
                let id = said["id"].as_str().or(call["id"].as_str()).unwrap_or_default();
                let repeats = said["recurring"].as_bool().or(input["recurring"].as_bool()).unwrap_or(true);
                self.jobs.insert(id.into(), comes_until(repeats, &said["nextFireAt"], at));
            }
            Some("CronDelete") => {
                self.deleted.insert(input["id"].as_str().unwrap_or_default().into());
            }
            // All there are.
            _ => {
                let Some(all) = said["jobs"].as_array() else { return };
                self.listed = true;
                let had = std::mem::take(&mut self.jobs);
                for j in all {
                    let id = j["id"].as_str().unwrap_or_default();
                    let until = had.get(id).copied().unwrap_or_else(|| comes_until(j["recurring"] == true, &j["nextFireAt"], at));
                    self.jobs.insert(id.into(), until);
                }
            }
        }
    }

    /// Whether a scheduled prompt may still come, but for the `deleted` ones.
    pub fn waits(&self, deleted: &BTreeSet<String>, now_ms: u64) -> bool {
        self.jobs.iter().any(|(id, until)| *until > now_ms && !deleted.contains(id))
            || self.asked.values().any(|c| c["name"] == "CronCreate")
    }
}

/// Until when a job made (or listed) at `at` may still come: one that repeats
/// ends itself after 30 days, the others come once.
fn comes_until(repeats: bool, next: &Value, at: Option<u64>) -> u64 {
    let until = if repeats { at.map(|ms| ms + 31 * 24 * 3600_000) } else { next.as_f64().map(|ms| ms as u64 + LATE_MS) };
    until.unwrap_or(u64::MAX)
}

// ---- as it was ----

/// A model, however it is written: `claude-opus-5-6[1m]`, `opus`, "Opus 5.6 (1M context)".
#[derive(Debug, Clone, PartialEq)]
struct Model {
    family: String,
    version: Option<String>,
}

/// None for one that names no model by itself (`default`, `opusplan`).
fn model_of(s: &str) -> Option<Model> {
    let s = s.to_lowercase();
    let words: Vec<&str> = s.split(|c: char| !c.is_ascii_alphanumeric() && c != '.').filter(|w| !w.is_empty()).collect();
    let at = words.iter().position(|w| crate::failover::FAMILIES.contains(w))?;
    // (A date at the end is no part of it.)
    let version: Vec<&str> =
        words[at + 1..].iter().take_while(|w| w.len() <= 4 && w.chars().all(|c| c.is_ascii_digit() || c == '.')).copied().collect();
    Some(Model { family: words[at].to_string(), version: (!version.is_empty()).then(|| version.join(".")) })
}

/// The same model, as far as both say.
fn same_model(a: &str, b: &str) -> bool {
    match (model_of(a), model_of(b)) {
        (Some(a), Some(b)) => a.family == b.family && (a.version.is_none() || b.version.is_none() || a.version == b.version),
        _ => true,
    }
}

/// What a flag of a command line was given (`--model x`, `--model=x`).
pub fn flag<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    argv.iter().enumerate().rev().find_map(|(i, a)| match a.split_once('=') {
        Some((k, v)) if k == name => Some(v),
        _ if a == name => argv.get(i + 1).map(String::as_str),
        _ => None,
    })
}

/// The model a session is on, as far as anything Claude Code writes says it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ran {
    pub model: Option<String>,
    /// It was picked in the session, in these words. (Else it is the one that
    /// answered last, or the one the session was started with.)
    pub picked: bool,
    /// Nothing answered since it was picked. (Else it may have been changed
    /// since without a trace: alt+p writes nothing down.)
    pub sure: bool,
}

/// The model of a session with these transcript rows, started with `argv`.
pub fn ran(rows: &str, argv: &[String]) -> Ran {
    let (mut pick, mut reply): (Option<String>, Option<String>) = (None, None);
    let mut sure = false;
    for row in rows.lines() {
        let Ok(v) = serde_json::from_str::<Value>(row) else { continue };
        if v["isSidechain"] == true {
            continue;
        }
        if v["type"] == "assistant" {
            if let Some(m) = v["message"]["model"].as_str().filter(|m| model_of(m).is_some()) {
                (reply, sure) = (Some(m.to_string()), false);
            }
        } else if let Some(m) = own_text(&v).and_then(printed).as_deref().and_then(picked) {
            (pick, sure) = (Some(m.to_string()), true);
        }
    }
    // One picked and answered with since: its own words say more (a 1M context).
    let pick = pick.filter(|p| sure || reply.as_ref().is_none_or(|r| same_model(p, r)));
    let started = || flag(argv, "--model").filter(|m| model_of(m).is_some()).map(String::from);
    Ran { picked: pick.is_some(), sure, model: pick.or(reply).or_else(started) }
}

/// "Set model to `Opus 5.6` …", "Fast mode ON · model set to `Opus 5.6`": the model's name in it.
fn picked(answer: &str) -> Option<&str> {
    let m = answer.strip_prefix("Set model to ").or_else(|| Some(answer.strip_prefix("Fast mode ON")?.split_once("model set to ")?.1))?;
    model_of(m).map(|_| m)
}

/// What a session was, before its restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Before {
    /// Its name, if the user or the tower gave it one.
    pub name: Option<String>,
    pub ran: Ran,
    pub effort: String,
    pub ultracode: bool,
    pub mode: Option<String>,
}

/// What it is now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct After {
    pub conversation: String,
    pub name: Option<String>,
    /// The one its program was started with: `/restart` hands on the session's own.
    pub model: Option<String>,
    /// None: what it says of it can't be read.
    pub effort: Option<Effort>,
    pub mode: Option<String>,
}

/// The model it is on now, where the transcript told of another one.
pub fn other_model<'a>(was: &Before, is: &'a After) -> Option<&'a str> {
    is.model.as_deref().filter(|b| was.ran.model.as_ref().is_some_and(|a| !same_model(a, b)))
}

/// What isn't as it was, in words (ultracode aside: that is turned on again).
/// What one of the two doesn't say isn't compared, nor a model that is only a
/// guess: the session's own is the better witness then.
pub fn changed(conversation: &str, was: &Before, is: &After) -> Vec<String> {
    let mut out = vec![];
    if is.conversation != conversation {
        out.push("it is in another conversation".to_string());
    }
    if let (Some(a), Some(b)) = (&was.name, &is.name)
        && a != b
    {
        out.push(format!("it is called {b}, not {a}"));
    }
    if let (Some(a), Some(b)) = (&was.ran.model, other_model(was, is).filter(|_| was.ran.sure)) {
        out.push(format!("it is on the model {b}, not {a}"));
    }
    if let Some(e) = is.effort.as_ref().filter(|e| e.level != was.effort) {
        out.push(format!("its effort is {}, not {}", e.level, was.effort));
    }
    if let (Some(a), Some(b)) = (&was.mode, &is.mode)
        && a != b
    {
        out.push(format!("it is in {b}, not {a}"));
    }
    out
}

/// What `--permission-mode` takes for a mode in the footer's words.
fn mode_flag(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "manual mode" => "default",
        "plan mode" => "plan",
        "accept edits" => "acceptEdits",
        "auto mode" => "auto",
        "bypass permissions" => "bypassPermissions",
        _ => return None,
    })
}

/// What `--model` takes for a model in the picker's words ("Opus 4.6 (1M context)").
fn model_flag(m: &str) -> String {
    match model_of(m) {
        Some(x) if m.contains(' ') || !m.contains('-') => {
            let id = x.version.map_or(x.family.clone(), |v| format!("claude-{}-{}", x.family, v.replace('.', "-")));
            if m.to_lowercase().contains("1m context") { format!("{id}[1m]") } else { id }
        }
        _ => m.to_string(),
    }
}

/// The flags its conversation is resumed with: those it was started with
/// (`reopen::flags_of`), with the model, effort and mode it had at the end.
pub fn flags(started: &[String], was: &Before) -> Vec<String> {
    let model = was.ran.model.as_ref().filter(|m| {
        // (The started one says more than a reply of the same model: `opusplan`, `…[1m]`.)
        was.ran.picked || !flag(started, "--model").is_some_and(|s| same_model(s, m))
    });
    // Not into more rights than it had last: they are only on offer then, as they were.
    const BYPASS: &str = "--dangerously-skip-permissions";
    let mode = was.mode.as_deref().and_then(mode_flag);
    let less = mode.is_some_and(|m| m != "bypassPermissions");
    let started: Vec<String> =
        started.iter().map(|f| if less && f == BYPASS { "--allow-dangerously-skip-permissions".into() } else { f.clone() }).collect();
    let now = [
        ("--model", model.map(|m| model_flag(m))),
        ("--effort", Some(was.effort.clone()).filter(|e| !e.is_empty())),
        ("--permission-mode", mode.map(String::from)),
    ];
    now.into_iter().filter_map(|(k, v)| Some((k, v?))).fold(started, |f, (k, v)| with_flag(&f, k, Some(&v)))
}

/// `flags` with `name` given `value` (None: without it).
pub fn with_flag(flags: &[String], name: &str, value: Option<&str>) -> Vec<String> {
    let mut out = vec![];
    let mut rest = flags.iter();
    while let Some(a) = rest.next() {
        if a.split('=').next() != Some(name) {
            out.push(a.clone());
        } else if !a.contains('=') {
            rest.next();
        }
    }
    out.extend(value.into_iter().flat_map(|v| [name.to_string(), v.to_string()]));
    out
}

// ---- the book ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// It wasn't restarted, and nothing of it changed: again later.
    #[default]
    Later,
    /// `/restart` is typed, or about to be.
    Restarting,
    /// Its conversation is resumed by the tower (the one try to put it right).
    Mending,
    /// It runs again: looked at, and ultracode turned on.
    Back,
    /// As it was, on the update.
    Done,
    /// It says it can't be restarted, and that stays so.
    Refused,
    /// Not as it was: the user has a card.
    Failed,
}

/// One conversation's restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub address: String,
    /// What the user calls it, and its space.
    pub called: String,
    pub stage: Stage,
    /// Since when (Unix ms).
    pub at_ms: u64,
    /// The version it ran, and the one it is restarted on.
    pub from: String,
    pub to: String,
    pub before: Before,
    /// How far its transcript went before `/restart`.
    pub read_to: u64,
    /// Its turn count then.
    pub turn: Option<u64>,
    /// Herdr kept its terminal before (else the tower puts that back).
    pub was_kept: bool,
    /// How its conversation is resumed, should it have to be.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reopen: Option<crate::reopen::Kept>,
    pub mended: bool,
    /// `/restart` went in, or may have, and hasn't shown yet what it did.
    pub typed: bool,
    /// Someone may have been at it since it came back: what is different then is theirs.
    pub touched: bool,
    /// The new version asked something, or stood there for a while: a program that ends then was ended by the user.
    pub up: bool,
    /// The permission mode it came back in: another one since is the user's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub came_in: Option<String>,
    /// How often it was asked for its effort since and gave no answer.
    pub asked: u32,
    /// The folders it was started with besides its own.
    pub folders: Vec<PathBuf>,
    /// How many keys its questions about the restart itself were given.
    pub keys: u32,
    /// How often it couldn't be restarted on this update, and when it is tried again.
    pub tries: u32,
    pub again_ms: u64,
    /// How often in a row nothing of its restart went in.
    pub missed: u32,
    /// Nothing said whether `/restart` went in.
    pub unsure: bool,
    /// The user was told that it stays on the old version, for now.
    pub stays: bool,
    /// The history has its refusal.
    pub told: bool,
    /// Its card is open.
    pub card: bool,
    /// No Claude Code ran there when that card was raised: it doesn't go with the terminal.
    pub lost: bool,
}

impl Entry {
    /// Something is left to do for it: what waits for it is held.
    pub fn open(&self) -> bool {
        matches!(self.stage, Stage::Restarting | Stage::Mending | Stage::Back)
    }

    /// It wasn't restarted: when it is tried again.
    pub fn later(&mut self, now: u64) {
        self.stage = Stage::Later;
        self.at_ms = now;
        self.again_ms = now + AGAIN_MS[(self.tries as usize).min(AGAIN_MS.len() - 1)];
        self.tries += 1;
    }

    /// Nothing of its restart went in: when it is tried again.
    pub fn not_begun(&mut self, now: u64) {
        match SOON_MS.get(self.missed as usize) {
            Some(ms) => (self.stage, self.at_ms, self.again_ms) = (Stage::Later, now, now + ms),
            None => self.later(now),
        }
        self.missed += 1;
    }

    /// It said no.
    pub fn refused(&mut self, said: &str, now: u64) {
        self.later(now);
        self.typed = false;
        if for_good(said) {
            self.stage = Stage::Refused;
        }
    }
}

/// Every conversation the tower restarted, or tried to, by its id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub sessions: BTreeMap<String, Entry>,
}

impl Book {
    /// Whether this conversation may be restarted on `to` now: never again
    /// once it was, or once it said that it can't.
    pub fn may(&self, conversation: &str, to: &Version, now: u64) -> bool {
        let Some(e) = self.sessions.get(conversation) else { return true };
        match e.stage {
            _ if e.open() => false,
            _ if Version::parse(&e.to).is_none_or(|v| v < *to) => true,
            Stage::Later => now >= e.again_ms,
            _ => false,
        }
    }

    /// Without those long over. Whether any went.
    pub fn tidy(&mut self, now: u64) -> bool {
        let n = self.sessions.len();
        self.sessions.retain(|_, e| e.open() || (e.card && !e.lost) || now.saturating_sub(e.at_ms) < KEEP_MS);
        n != self.sessions.len()
    }
}

pub fn path() -> PathBuf {
    crate::config::state_dir().join("restarts.json")
}

pub fn load_from(path: &Path) -> Book {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

// ---- what is said ----

/// The history's line for one that is over. `note`: what the user should know
/// of it (None: it is as it was). `ultra`: ultracode is on again.
pub fn done_line(e: &Entry, to: &str, note: Option<&str>, ultra: bool) -> String {
    if to == e.from {
        return format!("{} was restarted for Claude Code {}, and still runs {to}: the update didn't take.", e.called, e.to);
    }
    let how = match note {
        Some(n) => n,
        None if e.mended => "It didn't come back as it was at first; the tower resumed its conversation, and now it is.",
        None => "Same conversation, name, model, effort and permission mode.",
    };
    let ultra = if ultra { " Ultracode is on again." } else { "" };
    format!("{} was restarted on Claude Code {to} (it ran {}). {how}{ultra}", e.called, e.from)
}

/// The history's line for one that said no.
/// It ended after its restart, by the user's hand as far as can be told.
pub fn closed_line(conversation: &str, e: &Entry) -> String {
    let cwd = e.reopen.as_ref().map(|k| k.cwd.as_str()).filter(|c| !c.is_empty());
    let cd = cwd.map(|c| format!("cd {} && ", crate::reopen::quote(c))).unwrap_or_default();
    format!(
        "{} was restarted on Claude Code {} (it ran {}) and ended after that. If you didn't end it, `{cd}claude --resume {conversation}` opens its conversation again.",
        e.called, e.to, e.from
    )
}

pub fn refused_line(e: &Entry, said: &str) -> String {
    let then = if e.stage == Stage::Refused { "It stays on that version" } else { "The tower tries again later" };
    format!("{} still runs Claude Code {}: /restart says \"{}\" {then}.", e.called, e.from, said.trim())
}

/// The card for one whose restart couldn't be begun, a few times in a row.
pub fn stays_card(e: &Entry) -> Card {
    Card {
        title: format!("{} stays on Claude Code {} for now", e.called, e.from),
        detail: String::from(
            "The tower couldn't begin its restart on the update so far, and keeps trying. To do it yourself, type `/restart` in its terminal; if ultracode was on there, `/effort ultracode` after it turns it on again."
        ),
        options: vec![("Noted".into(), "nothing is sent to the session".into(), "restart:noted".into(), false)],
    }
}

/// The card for one that isn't as it was (`why`: what is wrong, in words).
pub fn card(conversation: &str, e: &Entry, why: &str) -> Card {
    let was: Vec<String> = [
        e.before.ran.model.as_ref().map(|m| format!("model {m}")),
        Some(format!("effort {}{}", e.before.effort, if e.before.ultracode { " with ultracode" } else { "" })),
        e.before.mode.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let tried = if e.mended { " It resumed the conversation once to put that right." } else { "" };
    let ultra = if e.before.ultracode { " `/effort ultracode` in its terminal turns ultracode on for that session." } else { "" };
    Card {
        title: format!("{} isn't as it was after its Claude Code update", e.called),
        detail: format!(
            "The tower restarted it to go from {} to {}, and {why}.{tried} Before, it had: {}.{ultra} Its conversation is kept: `claude --resume {conversation}` opens it. The tower doesn't try this update there again.",
            e.from,
            e.to,
            was.join(", ")
        ),
        options: vec![("Noted".into(), "nothing is sent to the session".into(), "restart:noted".into(), false)],
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    const WIDE: usize = 100;

    /// A Claude Code screen: the conversation, the line over the box, what is typed, the footer.
    pub(crate) fn screen(said: &str, over: &str, typed: &str, foot: &str) -> String {
        let name = "──── fix-login ─";
        let top = format!("{}{name}", "─".repeat(WIDE - name.chars().count()));
        format!("{said}\n{over:>WIDE$}\n{top}\n❯\u{a0}{typed}\n{}\n  {foot}\n", "─".repeat(WIDE))
    }

    pub(crate) const LINE: &str = "✔ Update installed · /restart to apply";
    pub(crate) const PLAN: &str = "⏸ plan mode on (shift+tab to cycle)";
    pub(crate) const FOOT: &str = "⏵⏵ auto mode on (shift+tab to cycle) · ← 2 agents";

    #[test]
    fn the_line_over_the_input_box_says_an_update_waits() {
        let s = read(&screen("⏺ Fixed.", LINE, "", FOOT)).unwrap();
        assert_eq!(
            (s.typed.as_str(), s.update, s.stashed, s.background, s.open, s.mode.as_deref()),
            ("", true, false, false, false, Some("auto mode"))
        );
        assert!(
            read(&screen("⏺ Fixed.", &format!("new task? /clear to save 118k tokens · {LINE}"), "", FOOT)).unwrap().update,
            "behind another notice"
        );
        assert!(read(&screen("⏺ Fixed.", "✔ Update installed · /rest…", "", FOOT)).unwrap().update, "cut off in a narrow window");
        // Another offer: `/restart` isn't what it asks for.
        for end in ["Restart to update", "restart to apply", "Rest…"] {
            assert!(!read(&screen("⏺ Fixed.", &format!("✔ Update installed · {end}"), "", FOOT)).unwrap().update, "{end}");
        }
        // The same words in the conversation are none.
        assert!(!read(&screen(&format!("⏺ It says \"{LINE}\".\n"), "● high · /effort", "", FOOT)).unwrap().update);
    }

    #[test]
    fn what_is_typed_put_aside_or_running_shows_at_the_box() {
        let at = |over: &str, typed: &str, foot: &str| read(&screen("⏺ Fixed.", over, typed, foot)).unwrap();
        assert_eq!(at(LINE, "now the ot", FOOT).typed, "now the ot");
        assert_eq!(at(LINE, "one\n  two", FOOT).typed, "one\ntwo");
        assert_eq!(at(LINE, "Try \"fix lint errors\"", FOOT).typed, "", "what an empty box of a new session shows");
        assert!(at(&format!("draft stashed · {LINE}"), "", FOOT).stashed);
        assert!(at(LINE, "", "⏵⏵ auto mode on · 1 shell · ← 2 agents · ↓ to manage").background);
        assert!(at(LINE, "", "⏵⏵ auto mode on · 2 background tasks").background);
        assert!(at(LINE, "", "⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt").open);
        for (foot, mode) in [
            ("⏸ manual mode on", "manual mode"),
            ("⏸ plan mode on (shift+tab to cycle)", "plan mode"),
            ("⏵⏵ accept edits on · 1 shell", "accept edits"),
        ] {
            assert_eq!(at(LINE, "", foot).mode.as_deref(), Some(mode));
        }
        // A status line of the user's own beside it.
        assert_eq!(at(LINE, "", "shop · main · 41% left\n  ⏸ plan mode on").mode.as_deref(), Some("plan mode"));
    }

    #[test]
    fn anything_but_the_input_box_is_no_place_to_type() {
        let rule = "─".repeat(WIDE);
        // A dialog, a side question's panel, a plain shell.
        assert_eq!(
            read(&format!("⏺ Look.\n{rule}\n Bash command\n\n   ls\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n")),
            None
        );
        assert_eq!(
            read(&format!("⏺ Look.\n{}\n  /btw how far?\n\n  Nearly done.\n\n  c to copy · f to fork · esc to close\n", "▔".repeat(WIDE))),
            None
        );
        assert_eq!(read("~/shop % \n"), None);
        // A menu under the box.
        assert_eq!(read(&screen("⏺ Look.", LINE, "", "❯ 1. Keep it\n    2. Drop it")), None);
        // A side question's panel stands where the box is: nothing typed there would arrive.
        let panel = crate::daemon::progress::tests::drawn(&[], "is the roof tight?", "    It is.", "c to copy · f to fork · esc to close");
        let over = screen("⏺ Look.", LINE, "", FOOT);
        assert!(read(&panel).is_none() && read(&format!("{over}{panel}")).is_none_or(|s| s.open));
        // A side column beside the chat.
        let beside: String = (0..12).map(|i| format!("{:<60}│ note {i}\n", format!("line {i}"))).collect();
        assert_eq!(read(&screen(beside.trim_end(), LINE, "", FOOT)), None);
        // A side chat: read beside it while the typing is the session's, else something would take its `/restart`.
        use crate::daemon::progress::tests::{IN_CHAT, IN_SESSION, ROOF, beside as in_a_column, framed};
        for draw in [in_a_column, framed] {
            let left = ["❯ paint the shed", "⏺ It is blue.", ""];
            let read_it = read(&draw(&left, &ROOF, None, IN_SESSION)).expect("it is read");
            assert_eq!((read_it.typed.as_str(), read_it.open), ("", false));
            let more = draw(&["❯ paint the shed", "⏺ It is green.", ""], &ROOF, None, IN_SESSION);
            assert_ne!(read(&more).unwrap().words, read_it.words, "its own words count");
            for (typed, footer) in [(None, IN_CHAT), (Some("and the door"), IN_SESSION), (None, "esc to leave it")] {
                assert_eq!(read(&draw(&left, &ROOF, typed, footer)), None, "{typed:?} {footer}");
            }
            // (Its answer is still written: a restart would cut it off.)
            assert_eq!(read(&draw(&left, &["", " ❯ is the roof tight?", "", " ✳ Answering…"], None, IN_SESSION)), None);
            // It may be, out of sight, where the chat goes on under what shows: that waits. Over it, all is written. And
            // what grows in sight is something that happens there.
            let part = |rows: &[&str]| read(&draw(&left, rows, None, IN_SESSION)).unwrap();
            let [over, under, both] = [" ↑ 9 more", " ↓ 3 more", " ↑ 9 more · ↓ 3 more"].map(|l| part(&["", " ❯ is the roof tight?", "", " ⏺ It is.", l]));
            assert_eq!([over.open, under.open, both.open], [false, true, true]);
            assert!(under.typed.is_empty(), "nobody writes there");
            let grows = [&["", " ❯ is the roof tight?", "", " ⏺ It is."][..], &["", " ❯ is the roof tight?", "", " ⏺ It is. All of it."][..]].map(|r| part(r).words);
            assert!(grows[0] != grows[1] && over.words != grows[0]);
        }
    }

    pub(crate) fn how_to_resume(at: usize) -> String {
        let cursor = |i: usize| if i == at { "❯" } else { " " };
        format!(
            "❯ fix the login\n⏺ Fixed.\n{}\n  This session is 2h old and 140k tokens.\n\n  Resuming the full session uses a lot of your usage limits.\n\n  {} 1. Resume from summary (instant, recommended)\n  {} 2. Resume full session as-is\n  {} 3. Don't ask me again\n\n  Enter to confirm · Esc to cancel\n",
            "─".repeat(WIDE),
            cursor(0),
            cursor(1),
            cursor(2)
        )
    }

    #[test]
    fn a_resume_dialog_gets_the_whole_conversation_and_no_other_dialog_a_key() {
        assert_eq!([0, 1, 2].map(|i| resume_key(&how_to_resume(i))), [Some("down"), Some("enter"), None]);
        assert_eq!(resume_key("⏺ Look.\n Do you trust this folder?\n ❯ 1. Yes\n   2. No, exit\n"), None);
        // Its words in the conversation, over the input box.
        assert_eq!(resume_key(&screen("⏺ It asks:\n  1. Resume from summary\n  2. Resume full session as-is", LINE, "", FOOT)), None);
    }

    /// As 2.1.356 asks it after `/restart`.
    pub(crate) fn folder_question(folder: &str, at: usize) -> String {
        let cursor = |i: usize| if i == at { "❯" } else { " " };
        format!(
            "❯ /restart\n{}\n Adding a new directory:\n {folder}\n This session hasn't worked here before. Is this a directory you created or one you trust?\n Learn more\n {} No, exit\n {} Yes, add it\n enter to confirm · esc to exit\n",
            "─".repeat(WIDE),
            cursor(0),
            cursor(1)
        )
    }

    #[test]
    fn only_a_folder_it_was_started_with_is_added_again() {
        let argv = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let had = folders(&argv("claude --add-dir /w/docs ../api --model opus --add-dir=/w/ui go"), "/w/shop");
        assert_eq!(had, ["/w/docs", "/w/shop/../api", "/w/ui"].map(PathBuf::from));
        assert!(folders(&argv("claude --model opus /w/docs"), "/w/shop").is_empty());
        let key = |folder: &str, at| folder_key(&folder_question(folder, at), &had);
        assert_eq!([key("/w/docs", 0), key("/w/docs", 1), key("/w/ui", 0)], [Some("down"), Some("enter"), Some("down")]);
        for other in ["/w/other", "/w/docs/inner", "/w", ""] {
            assert_eq!((key(other, 0), key(other, 1)), (None, None), "{other}");
        }
        // Its other wording, before the session is there.
        let q = folder_question("/w/docs", 0).replace("No, exit", "No, start without it");
        assert_eq!(folder_key(&q, &had), Some("down"));
        // Another question about the same folder.
        assert_eq!(folder_key(&folder_question("/w/docs", 0).replace("Adding a new directory:", "Trust this folder?"), &had), None);
        // The same folder by a link to it.
        let link = std::env::temp_dir().join(format!("tower-restart-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(std::env::temp_dir(), &link).unwrap();
        let there = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(folder_key(&folder_question(&there.to_string_lossy(), 1), std::slice::from_ref(&link)), Some("enter"));
        let _ = std::fs::remove_file(&link);
    }

    #[test]
    fn the_conversation_is_the_same_until_something_is_said_there() {
        let words = |said: &str, over: &str, foot: &str| read(&screen(said, over, "", foot)).unwrap().words;
        let was = words("⏺ Fixed the login.", LINE, FOOT);
        assert_eq!(
            was,
            words("∷ Fixed  the login.", "● high · /effort", "⏸ plan mode on"),
            "a sign that blinks, another notice, the footer"
        );
        assert_ne!(was, words("⏺ Fixed the login.\n❯ and the logout", LINE, FOOT));
    }

    /// `name`: the command as it is typed, without its slash.
    fn command(name: &str, out: &str) -> String {
        let (name, args) = name.split_once(' ').unwrap_or((name, ""));
        [json!({ "type": "user", "rowSource": "local", "message": { "content": format!("<command-name>/{name}</command-name>\n  <command-args>{args}</command-args>") } }), json!({ "type": "user", "rowSource": "local", "message": { "content": format!("<local-command-stdout>{out}</local-command-stdout>") } })]
            .map(|v| v.to_string())
            .join("\n")
    }

    #[test]
    fn a_commands_answer_is_read_from_the_transcript() {
        let rows = [
            command("effort", "Current effort level: low (Quick)"),
            command("cost", "$1.20"),
            command("effort", "Current effort level: \u{1b}[1mhigh\u{1b}[22m (Thorough) · Ultracode on"),
        ]
        .join("\n");
        assert_eq!(effort_of(&answer_to(&rows, &["effort"]).unwrap()), Some(Effort { level: "high".into(), ultracode: true }));
        assert_eq!(answer_to(&command("cost", "$1.20"), &["effort"]), None);
        // Asked again and not answered yet: the answer before isn't this one's.
        let asked = format!("{rows}\n{}", command("effort", "x").lines().next().unwrap());
        assert_eq!(answer_to(&asked, &["effort"]), None);
        // `/restart` writes rows of the program's own.
        let restart: Vec<String> = crate::questions::tests::rows_of_a_restart();
        assert_eq!(
            answer_to(&restart.join("\n"), &["restart", "update"]).as_deref(),
            Some("Successfully updated from 9.0.1 to version 9.0.2")
        );
    }

    #[test]
    fn a_command_that_isnt_the_towers_says_someone_is_there() {
        let ours = [
            command("restart", "Successfully updated from 9.0.1 to version 9.0.2"),
            command("effort status", "Current effort level: high (Thorough)"),
            command("effort ultracode", "Ultracode on (this session only)"),
        ]
        .join("\n");
        assert!(!someone_there(&ours));
        assert!(!someone_there(&crate::questions::tests::rows_of_a_restart().join("\n")));
        for theirs in ["effort low", "effort", "model opus", "clear"] {
            assert!(someone_there(&format!("{ours}\n{}", command(theirs, "Set"))), "{theirs}");
        }
    }

    #[test]
    fn the_effort_is_read_with_whatever_stands_behind_it() {
        let of = |s: &str| effort_of(s).map(|e| (e.level, e.ultracode));
        assert_eq!(of("Current effort level: max (Maximum capability. Use sparingly.)"), Some(("max".into(), false)));
        assert_eq!(
            of("Current effort level: xhigh (Deeper (on supported models)) · Effort isn't used on this model"),
            Some(("xhigh".into(), false))
        );
        assert_eq!(of("Current effort level: high (Thorough) · Ultracode on"), Some(("high".into(), true)));
        assert_eq!(of("Effort level: auto (currently high)"), Some(("high".into(), false)));
        assert_eq!(of("Unknown option: status"), None);
        assert!(turned_on("Ultracode on (this session only): dynamic workflows on every task. Effort stays high."));
        assert!(!turned_on("Ultracode isn't available on this model. Options: low, medium, high"));
    }

    #[test]
    fn one_that_could_not_be_begun_is_tried_again_within_minutes_and_then_further_apart() {
        let mut e = Entry::default();
        let next: Vec<u64> = (0..6).map(|_| (e.not_begun(1_000), (e.again_ms - 1_000) / 60_000).1).collect();
        assert_eq!((next, e.stage, e.missed), (vec![3, 5, 10, 30, 120, 360], Stage::Later, 6));
    }

    #[test]
    fn a_refusal_is_told_from_a_restart_and_the_lasting_from_the_passing() {
        assert_eq!(restart_said("Successfully updated from 9.0.1 to version 9.0.2"), Said::Started);
        assert_eq!(restart_said("Successfully downgraded from 9.0.3 to version 9.0.2"), Said::Started);
        assert_eq!(restart_said("Session resumed"), Said::Started);
        let busy = "Can't restart while work is running in the background. Wait for it to finish or stop it in /tasks, then try again.";
        assert_eq!(restart_said(busy), Said::Refused(busy.into()));
        let mut e = Entry::default();
        e.refused(busy, 1_000);
        assert_eq!((e.stage, e.again_ms), (Stage::Later, 1_000 + 30 * 60_000));
        e.refused(busy, 2_000);
        assert_eq!((e.stage, e.again_ms), (Stage::Later, 2_000 + 2 * 3600_000), "further apart each time");
        for said in [
            "Can't restart. This session isn't being saved.",
            "This is a background session. Detach first.",
            "Can't restart this session. It was started with x.",
            "9.0.2 is on hold, so this session is staying on 9.0.1. Nothing was changed.",
            "Can't switch to the new version from inside this session: it has restrictions a restart can't carry over (x). Nothing was changed.",
            "Can't restart from here. Its transcript is in x. Restart manually with --resume to continue on the latest version.",
        ] {
            let mut e = Entry::default();
            e.refused(said, 1_000);
            assert_eq!(e.stage, Stage::Refused, "{said}");
        }
    }

    #[test]
    fn it_isnt_resumed_into_more_rights_than_it_had_last() {
        let started = ["--dangerously-skip-permissions", "--model", "sonnet"].map(String::from);
        let of = |mode: Option<&str>| flags(&started, &Before { mode: mode.map(String::from), ..Default::default() });
        for (mode, flag) in [("plan mode", "plan"), ("manual mode", "default"), ("accept edits", "acceptEdits")] {
            assert_eq!(of(Some(mode)), ["--allow-dangerously-skip-permissions", "--model", "sonnet", "--permission-mode", flag]);
        }
        assert_eq!(
            of(Some("bypass permissions")),
            ["--dangerously-skip-permissions", "--model", "sonnet", "--permission-mode", "bypassPermissions"]
        );
        assert_eq!(of(None), started);
    }

    #[test]
    fn the_history_says_how_to_open_one_again_that_ended() {
        let kept = |cwd: &str| Some(crate::reopen::Kept { cwd: cwd.into(), ..Default::default() });
        let mut e = Entry {
            called: "fix-login (Shop)".into(),
            from: "9.0.1".into(),
            to: "9.0.2".into(),
            reopen: kept("/w/my shop"),
            ..Default::default()
        };
        assert_eq!(
            closed_line("c1", &e),
            "fix-login (Shop) was restarted on Claude Code 9.0.2 (it ran 9.0.1) and ended after that. If you didn't end it, `cd '/w/my shop' && claude --resume c1` opens its conversation again."
        );
        e.reopen = kept("");
        assert!(closed_line("c1", &e).contains("`claude --resume c1`"));
    }

    #[test]
    fn a_loop_that_paces_itself_waits_for_its_wake_up() {
        let at = |t: &str, input: Value| {
            json!({ "type": "assistant", "timestamp": t, "message": { "content": [{ "type": "tool_use", "name": "ScheduleWakeup", "input": input }] } }).to_string()
        };
        let ms = |t: &str| crate::releases::ms_of_iso(t).unwrap();
        let set = at("2026-01-05T10:00:00.000Z", json!({ "delaySeconds": 1200, "prompt": "look again" }));
        assert!(wakes_itself(&set, ms("2026-01-05T10:19:00.000Z")));
        assert!(!wakes_itself(&set, ms("2026-01-05T10:23:00.000Z")), "it came, or won't");
        let stopped = at("2026-01-05T10:05:00.000Z", json!({ "stop": true }));
        assert!(!wakes_itself(&format!("{set}\n{stopped}"), ms("2026-01-05T10:06:00.000Z")));
        assert!(!wakes_itself("", 1));
    }

    pub(crate) fn called(tool: &str, id: &str, input: Value) -> String {
        json!({ "type": "assistant", "timestamp": "2026-01-05T10:00:00.000Z", "message": { "content": [{ "type": "tool_use", "id": id, "name": tool, "input": input }] } }).to_string()
    }

    pub(crate) fn gave(id: &str, wrong: bool, said: Value) -> String {
        json!({ "type": "user", "timestamp": "2026-01-05T10:00:01.000Z", "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": wrong, "content": "…" }] }, "toolUseResult": said }).to_string()
    }

    /// A prompt scheduled at 10:00 on 5 January 2026, as 2.1.354 writes it.
    pub(crate) fn scheduled(job: &str, repeats: bool, next_ms: u64) -> Vec<String> {
        let call = format!("toolu_{job}");
        vec![
            called("CronCreate", &call, json!({ "cron": "17 4 28 1 *", "prompt": "look again", "recurring": repeats })),
            gave(&call, false, json!({ "id": job, "humanSchedule": "…", "nextFireAt": next_ms, "recurring": repeats, "durable": false })),
        ]
    }

    #[test]
    fn a_scheduled_prompt_waits_until_it_came_or_was_deleted() {
        let ms = |t: &str| crate::releases::ms_of_iso(t).unwrap();
        let waits = |rows: &[Vec<String>], now: &str| {
            let mut p = Planned::default();
            rows.iter().flatten().for_each(|r| p.row(r));
            p.waits(&p.deleted, ms(now))
        };
        let (soon, next) = ("2026-01-05T10:06:00.000Z", ms("2026-01-28T04:17:00.000Z"));
        assert!(!waits(&[], soon));

        let once = scheduled("aaaa1111", false, next);
        assert!(waits(std::slice::from_ref(&once), soon));
        assert!(waits(std::slice::from_ref(&once), "2026-01-28T04:18:00.000Z"), "a little late");
        assert!(!waits(std::slice::from_ref(&once), "2026-01-28T04:20:00.000Z"), "it came");

        let every = scheduled("bbbb2222", true, ms("2026-01-05T10:10:00.000Z"));
        assert!(waits(std::slice::from_ref(&every), "2026-02-03T10:00:00.000Z"), "it comes again and again");
        assert!(!waits(std::slice::from_ref(&every), "2026-02-06T10:00:00.000Z"), "it ended itself after 30 days");

        // Deleted: that one, and only once it is.
        let delete =
            |job: &str, wrong| vec![called("CronDelete", "toolu_d", json!({ "id": job })), gave("toolu_d", wrong, json!({ "id": job }))];
        assert!(!waits(&[once.clone(), delete("aaaa1111", false)], soon));
        assert!(waits(&[once.clone(), delete("bbbb2222", false)], soon));
        assert!(waits(&[once.clone(), delete("aaaa1111", true)], soon));

        // A list says all there are.
        let list = |jobs: Value| vec![called("CronList", "toolu_l", json!({})), gave("toolu_l", false, json!({ "jobs": jobs }))];
        let one = |job: &str| json!([{ "id": job, "cron": "17 4 28 1 *", "nextFireAt": next as f64 + 0.5, "durable": false }]);
        assert!(!waits(&[once.clone(), list(json!([]))], soon));
        assert!(waits(&[once.clone(), list(one("aaaa1111"))], soon));
        assert!(waits(&[list(one("cccc3333"))], soon), "made where this transcript doesn't show it");
        assert!(!waits(&[list(one("cccc3333"))], "2026-01-28T04:20:00.000Z"));
        assert!(waits(&[once.clone(), vec![called("CronList", "toolu_l", json!({})), gave("toolu_l", false, json!("…"))]], soon));

        // It was refused; it can't be told; nobody called it.
        assert!(!waits(&[vec![once[0].clone(), gave("toolu_aaaa1111", true, json!("Error: …"))]], soon));
        assert!(waits(&[vec![once[0].clone()]], "2027-01-05T10:00:00.000Z"), "no result");
        assert!(waits(&[vec![once[0].clone(), gave("toolu_aaaa1111", false, Value::Null)]], "2027-01-05T10:00:00.000Z"), "no time in it");
        // Where a `/clear` came from, as 2.1.356 writes it; not who started it.
        let mut p = Planned::default();
        p.row(r#"{"type":"derived-from","v":1,"sessionId":"new","sessions":[{"type":"claude_code_session","id":"old","via":"clear"},{"type":"claude_code_session","id":"starter","via":"subprocess"}]}"#);
        assert_eq!((p.cleared.clone(), p.waits(&p.deleted, ms(soon))), (vec!["old".to_string()], false));

        let copy = once[0].replace("\"type\":\"assistant\"", "\"type\":\"api-request-blob\"");
        assert!(copy != once[0] && !waits(&[vec![copy]], soon));
    }

    #[test]
    fn models_are_the_same_as_far_as_both_say() {
        for (a, b) in [
            ("claude-opus-5-6", "Opus 5.6"),
            ("claude-opus-5-6[1m]", "opus"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("Opus 5.6 (1M context) for this session only", "claude-opus-5-6[1m]"),
            ("opusplan", "claude-sonnet-5-6"),
        ] {
            assert!(same_model(a, b), "{a} / {b}");
        }
        for (a, b) in [("claude-opus-5-6", "claude-sonnet-5-6"), ("claude-opus-5-6", "claude-opus-5-5"), ("sonnet", "Fable 5.2")] {
            assert!(!same_model(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn its_model_is_the_one_picked_else_what_answers_or_what_it_was_started_with() {
        let reply = |m: &str| json!({ "type": "assistant", "message": { "model": m, "content": [] } }).to_string();
        let argv: Vec<String> = ["claude", "--model", "sonnet"].map(String::from).to_vec();
        let of = |rows: &[String]| {
            let r = ran(&rows.join("\n"), &argv);
            (r.model.unwrap_or_default(), r.picked, r.sure)
        };
        let is = |m: &str, picked, sure| (m.to_string(), picked, sure);
        assert_eq!(of(&[]), is("sonnet", false, false));
        assert_eq!(of(&[reply("claude-sonnet-5-6"), reply("<synthetic>")]), is("claude-sonnet-5-6", false, false));
        // Picked, and nothing answered since.
        let picked = [reply("claude-sonnet-5-6"), command("model", "Set model to `Opus 5.6` for this session only")];
        assert_eq!(of(&picked), is("`Opus 5.6` for this session only", true, true));
        assert_eq!(of(&[command("fast", "Fast mode ON · model set to `Opus 5.6`")]), is("`Opus 5.6`", true, true));
        // It answered since: that is still it, but may have been changed again without a trace.
        let [a, b] = picked;
        assert_eq!(of(&[a.clone(), b.clone(), reply("claude-opus-5-6")]), is("`Opus 5.6` for this session only", true, false));
        assert_eq!(of(&[a, b, reply("claude-fable-5-2")]), is("claude-fable-5-2", false, false), "and here it was");
    }

    fn was() -> Before {
        Before {
            name: Some("fix-login".into()),
            ran: Ran { model: Some("claude-opus-5-6".into()), picked: true, sure: true },
            effort: "high".into(),
            ultracode: true,
            mode: Some("plan mode".into()),
        }
    }

    fn is() -> After {
        After {
            conversation: "c1".into(),
            name: Some("fix-login".into()),
            model: Some("claude-opus-5-6".into()),
            effort: Some(Effort { level: "high".into(), ultracode: false }),
            mode: Some("plan mode".into()),
        }
    }

    #[test]
    fn what_is_not_as_it_was_is_named() {
        assert!(changed("c1", &was(), &is()).is_empty(), "ultracode is turned on again, no fault");
        assert_eq!(changed("c1", &was(), &After { conversation: "c2".into(), ..is() }), ["it is in another conversation"]);
        assert_eq!(changed("c1", &was(), &After { name: Some("untitled".into()), ..is() }), ["it is called untitled, not fix-login"]);
        assert_eq!(
            changed("c1", &was(), &After { model: Some("sonnet".into()), ..is() }),
            ["it is on the model sonnet, not claude-opus-5-6"]
        );
        assert_eq!(
            changed("c1", &was(), &After { effort: Some(Effort { level: "low".into(), ultracode: true }), ..is() }),
            ["its effort is low, not high"]
        );
        assert_eq!(changed("c1", &was(), &After { mode: Some("manual mode".into()), ..is() }), ["it is in manual mode, not plan mode"]);
        // What isn't said isn't compared.
        assert!(changed("c1", &was(), &After { name: None, model: None, mode: None, effort: None, ..is() }).is_empty());
        // Nor a model that is only a guess: that one is told, and no fault.
        let guess = Before { ran: Ran { sure: false, ..was().ran }, ..was() };
        let other = After { model: Some("sonnet".into()), ..is() };
        assert!(changed("c1", &guess, &other).is_empty());
        assert_eq!((other_model(&guess, &other), other_model(&guess, &is())), (Some("sonnet"), None));
    }

    #[test]
    fn a_resume_gets_the_model_effort_and_mode_it_had_at_the_end() {
        let started: Vec<String> =
            ["--model", "sonnet", "--effort=low", "--add-dir", "/w/docs", "--dangerously-skip-permissions"].map(String::from).to_vec();
        assert_eq!(
            flags(&started, &was()),
            [
                "--add-dir",
                "/w/docs",
                "--allow-dangerously-skip-permissions",
                "--model",
                "claude-opus-5-6",
                "--effort",
                "high",
                "--permission-mode",
                "plan"
            ]
        );
        let with = |model: &str, picked| Before { ran: Ran { model: Some(model.into()), picked, sure: false }, mode: None, ..was() };
        assert_eq!(flags(&[], &with("`Opus 5.6` for this session only", true)), ["--model", "claude-opus-5-6", "--effort", "high"]);
        // What it was started with says more than a reply of the same model; a pick says more than both.
        let on = |m: &str| ["--model", m].map(String::from).to_vec();
        for m in ["claude-opus-4-6[1m]", "opusplan"] {
            assert_eq!(flags(&on(m), &with("claude-opus-4-6", false))[..2], on(m));
        }
        assert_eq!(flags(&on("claude-opus-4-6[1m]"), &with("Opus 4.6", true))[..2], on("claude-opus-4-6"));
        assert_eq!(flags(&[], &with("Opus 4.6 (1M context)", true))[..2], on("claude-opus-4-6[1m]"));
        assert_eq!(with_flag(&flags(&on("opus"), &with("opus", true)), "--model", None), ["--effort", "high"]);
        assert_eq!(flags(&started, &Before::default()), started, "nothing known: as it was started");
    }

    #[test]
    fn no_session_is_restarted_twice_for_one_update() {
        let v = |s: &str| Version::parse(s).unwrap();
        let mut b = Book::default();
        assert!(b.may("c1", &v("9.0.2"), 0));
        for (stage, same, next) in [
            (Stage::Done, false, true),
            (Stage::Refused, false, true),
            (Stage::Failed, false, true),
            (Stage::Restarting, false, false),
            (Stage::Back, false, false),
            (Stage::Mending, false, false),
        ] {
            b.sessions.insert("c1".into(), Entry { stage, to: "9.0.2".into(), ..Default::default() });
            assert_eq!((b.may("c1", &v("9.0.2"), 9), b.may("c1", &v("9.0.10"), 9)), (same, next), "{stage:?}");
        }
        let mut e = Entry { to: "9.0.2".into(), ..Default::default() };
        e.later(1_000);
        b.sessions.insert("c1".into(), e);
        assert!(!b.may("c1", &v("9.0.2"), 1_000 + 29 * 60_000));
        assert!(b.may("c1", &v("9.0.2"), 1_000 + 30 * 60_000));
    }

    #[test]
    fn the_words_say_what_happened_and_what_to_do() {
        let e = Entry { called: "fix-login (Shop)".into(), from: "9.0.1".into(), to: "9.0.2".into(), before: was(), ..Default::default() };
        assert_eq!(
            done_line(&e, "9.0.2", None, true),
            "fix-login (Shop) was restarted on Claude Code 9.0.2 (it ran 9.0.1). Same conversation, name, model, effort and permission mode. Ultracode is on again."
        );
        assert_eq!(
            refused_line(&e, "Can't restart."),
            "fix-login (Shop) still runs Claude Code 9.0.1: /restart says \"Can't restart.\" The tower tries again later."
        );
        assert_eq!(
            done_line(&e, "9.0.1", None, true),
            "fix-login (Shop) was restarted for Claude Code 9.0.2, and still runs 9.0.1: the update didn't take."
        );
        let c = card("c1", &Entry { mended: true, ..e }, "its effort is low, not high");
        assert_eq!(c.title, "fix-login (Shop) isn't as it was after its Claude Code update");
        for part in [
            "its effort is low, not high",
            "resumed the conversation once",
            "model claude-opus-5-6, effort high with ultracode, plan mode",
            "`/effort ultracode`",
            "claude --resume c1",
        ] {
            assert!(c.detail.contains(part), "{part}: {}", c.detail);
        }
    }
}
