//! Which shell command a Claude Code permission prompt is about: the
//! pending Bash call of the session's transcript, or of one of its helper
//! agents' (subagents and workflows write their own), that the prompt shows
//! on screen. The screen alone holds a long command's end only, wrapped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::questions::{claude_notice, sensitive_line, steady, ungutter};

/// A helper agent's transcript nobody wrote to in this long asks nothing.
const HELPER_AGE: Duration = Duration::from_secs(3 * 3600);
/// The end of one that is read: its pending call is in the last lines.
const HELPER_TAIL: u64 = 1024 * 1024;
const HELPERS: usize = 60;

/// A Bash call a transcript has no result of yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub command: String,
    /// What the agent said it is for, in a few words.
    pub what: String,
    /// The folder it runs in.
    pub dir: String,
    /// It asks to run outside the agent's sandbox.
    pub unboxed: bool,
    /// The transcript it is in: its session's, or a helper agent's.
    pub transcript: PathBuf,
}

/// The Bash calls of a transcript's last step that have no result yet (an
/// agent can make several at once).
pub fn pending(jsonl: &str) -> Vec<Call> {
    open_in(jsonl).into_iter().flatten().filter(|c| !c.command.is_empty()).collect()
}

/// Every call of a transcript's last step that has no result yet, whatever its tool (none but for Bash: only that it is).
fn open_in(jsonl: &str) -> Vec<Option<Call>> {
    let mut step = String::new();
    let mut open: Vec<(String, Option<Call>)> = vec![];
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(content) = v["message"]["content"].as_array() else { continue };
        for c in content {
            match c["type"].as_str() {
                Some("tool_use") => {
                    // The next step: what went before is over, with a result or without.
                    let of = v["message"]["id"].as_str().unwrap_or("").to_string();
                    if of.is_empty() || of != step {
                        open.clear();
                        step = of;
                    }
                    let input = &c["input"];
                    let text = |k: &str| input[k].as_str().unwrap_or("").to_string();
                    let call = (c["name"] == "Bash").then(|| Call {
                        command: text("command"),
                        what: text("description").split_whitespace().collect::<Vec<_>>().join(" "),
                        dir: v["cwd"].as_str().unwrap_or("").to_string(),
                        unboxed: input["dangerouslyDisableSandbox"] == true,
                        ..Default::default()
                    });
                    open.push((c["id"].as_str().unwrap_or("").to_string(), call));
                }
                Some("tool_result") => open.retain(|(id, _)| c["tool_use_id"].as_str() != Some(id)),
                _ => {}
            }
        }
    }
    open.into_iter().map(|(_, c)| c).collect()
}

/// Whether the session whose transcript is at `path` has something else open while its question stands: another call of
/// the same message, or one of a helper agent's. Its prompt would come up in the moment the question is over, and
/// nothing on the screen says so before; one that only runs looks the same. None: nobody can tell (its question isn't
/// in there).
pub fn open_beside_question(path: &Path) -> Option<bool> {
    let asked = crate::questions::transcript_questions(&last_of(path, 2 * HELPER_TAIL)?)?;
    // (A helper that waits writes nothing, however long the question has stood there. When that was, the question's own
    // line says; without it any helper's call counts, of whatever age.)
    let age = asked.at_ms.map_or(Duration::MAX, |at| HELPER_AGE + Duration::from_millis(crate::history::now_ms().saturating_sub(at)));
    Some(asked.beside || helpers(path, age).iter().any(|p| tail(p).is_none_or(|t| !open_in(&t).is_empty())))
}

/// The call the prompt `detail` shows, of the session whose transcript is at
/// `path`. None: none of them, or more than one it could be.
pub fn asked(path: &Path, detail: &str) -> Option<Call> {
    let own = std::fs::read(path).map(|b| String::from_utf8_lossy(&b[b.len().saturating_sub(2 * HELPER_TAIL as usize)..]).into_owned()).unwrap_or_default();
    let of = |calls: Vec<Call>, p: &Path| calls.into_iter().map(|c| Call { transcript: p.to_path_buf(), ..c }).collect::<Vec<_>>();
    if let Some(c) = one_of(of(pending(&own), path), detail) {
        return Some(c);
    }
    one_of(helpers(path, HELPER_AGE).iter().take(HELPERS).filter_map(|p| tail(p).map(|t| of(pending(&t), p))).flatten().collect(), detail)
}

// ---- what a session made ----

/// How far a transcript was read, and what it said so far.
#[derive(Debug, Clone, Default)]
struct Ledger {
    read: u64,
    /// The scratchpad Claude Code recorded last.
    scratch: Option<String>,
    /// Those it recorded before (the session was taken up again).
    earlier: Vec<String>,
    /// Those of the conversation this one was copied from.
    copied: Vec<String>,
    /// Calls that make temporary files, by id, until their result says they
    /// ran: what they name, and when they began (ms).
    pending: HashMap<String, (Vec<String>, u64)>,
    /// What calls that ran named there, with when they began and ended.
    made: Vec<(String, u64, u64)>,
}

/// What was read of each transcript so far.
static LEDGERS: LazyLock<Mutex<HashMap<PathBuf, Ledger>>> = LazyLock::new(Default::default);

/// What is a session's own in the temporary folders (`crate::command::Own`),
/// from its transcript at `path` and a helper agent's (`helper`): the
/// scratchpad Claude Code recorded for it last, what its calls that ran made
/// there (a file it wrote, what its shell lines made: `command::creates`),
/// with when each ran, and when its transcript began. Read on from where it
/// was read last.
pub fn own(path: &Path, helper: Option<&Path>) -> crate::command::Own {
    let all = &*LEDGERS;
    let mut own = crate::command::Own::default();
    for (i, p) in std::iter::once(path).chain(helper.filter(|h| *h != path)).enumerate() {
        // (Read without the lock: a long transcript takes a while the first time.)
        let mut l = all.lock().unwrap_or_else(|e| e.into_inner()).get(p).cloned().unwrap_or_default();
        read_on(p, &mut l);
        if i == 0 {
            own.scratch = l.scratch.clone();
            own.since_ms = std::fs::metadata(p).and_then(|m| m.created()).map(|t| t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64).unwrap_or(u64::MAX);
        }
        own.made.extend(l.made.iter().cloned());
        all.lock().unwrap_or_else(|e| e.into_inner()).insert(p.to_path_buf(), l);
    }
    own
}

/// Every scratchpad Claude Code recorded for the session whose transcript is
/// at `path`, the one it has now first.
pub fn scratchpads(path: &Path) -> Vec<String> {
    let l = read_now(path);
    l.scratch.iter().chain(l.earlier.iter().rev()).cloned().collect()
}

/// The scratchpads of the conversation the one at `path` was copied from:
/// not its own, but what it says can refer to them.
pub fn copied(path: &Path) -> Vec<String> {
    read_now(path).copied
}

fn read_now(path: &Path) -> Ledger {
    let mut l = LEDGERS.lock().unwrap_or_else(|e| e.into_inner()).get(path).cloned().unwrap_or_default();
    read_on(path, &mut l);
    LEDGERS.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf(), l.clone());
    l
}

/// Reads the whole lines `path` has after where `l` was read to.
fn read_on(path: &Path, l: &mut Ledger) {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return };
    if f.metadata().map(|m| m.len()).unwrap_or(0) < l.read {
        *l = Ledger::default();
    }
    if f.seek(SeekFrom::Start(l.read)).is_err() {
        return;
    }
    let session = path.file_stem().unwrap_or_default().to_string_lossy();
    let (mut r, mut line) = (BufReader::new(f), Vec::new());
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            // (A line still being written is read next time.)
            Ok(n) if n > 0 && line.ends_with(b"\n") => {
                l.read += n as u64;
                note(&String::from_utf8_lossy(&line), &session, l);
            }
            _ => return,
        }
    }
}

/// What one line of a transcript says of what its session (`session`: its id) has.
fn note(line: &str, session: &str, l: &mut Ledger) {
    use crate::command::{on_disk, temporary};
    let has = |s: &str| line.contains(s);
    let parse = || serde_json::from_str::<Value>(line).ok();
    // Claude Code's own record of the session (tool output can name the key too).
    // A copied conversation has those of the one it was copied from: that one may still run.
    // (Such a line says so, or it has the other session's id.)
    if has("\"scratchpadDirectory\"")
        && let Some(v) = parse()
        && v["type"] == "attachment"
        && v["attachment"]["type"] == "environment"
        && let Some(s) = v["attachment"]["snapshot"]["scratchpadDirectory"].as_str()
        && s.ends_with("/scratchpad")
        && temporary(&on_disk(s))
    {
        if !v["forkedFrom"].is_null() || v["sessionId"].as_str().is_some_and(|id| id != session) {
            l.copied.retain(|c| c != s);
            l.copied.push(s.to_string());
        } else {
            l.earlier.extend(l.scratch.take());
            l.earlier.retain(|e| e != s);
            l.scratch = Some(s.to_string());
        }
    }
    if has("\"tool_use\"")
        && (has("/tmp") || has("/var/folders"))
        && let Some(v) = parse()
        && v["type"] == "assistant"
    {
        let home = crate::config::home().to_string_lossy().into_owned();
        for c in v["message"]["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_use") {
            let made = match c["name"].as_str() {
                Some("Bash") => crate::command::creates(c["input"]["command"].as_str().unwrap_or(""), &crate::command::Place { dir: v["cwd"].as_str().unwrap_or("").into(), home: home.clone(), ..Default::default() }),
                Some("Write") => c["input"]["file_path"].as_str().map(on_disk).filter(|p| temporary(p)).into_iter().collect(),
                _ => vec![],
            };
            // (When it began: one not born since isn't its.)
            if let Some(id) = c["id"].as_str().filter(|_| !made.is_empty())
                && let Some(from) = v["timestamp"].as_str().and_then(crate::releases::ms_of_iso)
            {
                l.pending.insert(id.to_string(), (made, from));
            }
        }
    }
    // What ran: a result that isn't an error (refused, failed: nothing is counted).
    if !l.pending.is_empty() && has("\"tool_result\"") && let Some(v) = parse() {
        for c in v["message"]["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_result") {
            if let Some((made, from)) = c["tool_use_id"].as_str().and_then(|id| l.pending.remove(id))
                && c["is_error"] != true
                && let Some(to) = v["timestamp"].as_str().and_then(crate::releases::ms_of_iso)
            {
                l.made.extend(made.into_iter().map(|m| (m, from, to)));
            }
        }
    }
}

/// The one call of `calls` that `detail` shows: all of it, else a part that is no other's.
fn one_of(calls: Vec<Call>, detail: &str) -> Option<Call> {
    let one = |of: Vec<&Call>| of.first().filter(|f| of.iter().all(|c| c.command == f.command && c.dir == f.dir)).map(|c| (*c).clone());
    let shown: Vec<&Call> = calls.iter().filter(|c| shows(detail, &c.command)).collect();
    one(shown.iter().copied().filter(|c| shows_all(detail, &c.command)).collect()).or_else(|| one(shown))
}

/// The transcripts of the helper agents (subagents, workflows) of the
/// session whose own is at `transcript`, written to within `age`, the latest first.
pub(crate) fn helpers(transcript: &Path, age: std::time::Duration) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = vec![];
    let mut dirs = vec![(transcript.with_extension("").join("subagents"), 0)];
    while let Some((d, depth)) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
            if meta.is_dir() {
                if depth < 3 {
                    dirs.push((path, depth + 1));
                }
            } else if path.extension().is_some_and(|x| x == "jsonl")
                && let Ok(at) = meta.modified()
                && at.elapsed().unwrap_or_default() < age
            {
                found.push((at, path));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// A file's end (its first line there may be cut: no JSON, so left out).
fn tail(path: &Path) -> Option<String> {
    last_of(path, HELPER_TAIL)
}

fn last_of(path: &Path, bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(bytes))).ok()?;
    let mut b = vec![];
    f.read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

// ---- what became of a call ----

/// Claude Code refused this call by itself: it may delete too much, and
/// nobody approved it in time (`line`: the result's line in a transcript,
/// `result`: the result in it). Not one the user said no to.
fn by_itself(line: &Value, result: &Value) -> bool {
    let text = match &result["content"] {
        Value::String(s) => s.clone(),
        c => c.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(" "),
    };
    result["is_error"] == true && (line["toolResultRemedy"]["kind"] == "removal_refused" || text.trim_start().starts_with("Permission for this command was denied by a built-in Claude Code safety check"))
}

/// Whether Claude Code refused the call `command` by itself, of the session
/// whose transcript is at `path` or one of its helper agents, at `since`
/// (ms) or later. None: it has no result yet. `command` empty (its prompt
/// couldn't be read whole): any call refused like that since then.
pub fn refused(path: &Path, command: &str, since: u64) -> Option<bool> {
    let own = last_of(path, 2 * HELPER_TAIL).unwrap_or_default();
    refused_in(&own, command, since).or_else(|| helpers(path, HELPER_AGE).iter().take(HELPERS).filter_map(|p| tail(p)).find_map(|t| refused_in(&t, command, since)))
}

fn refused_in(jsonl: &str, command: &str, since: u64) -> Option<bool> {
    let mut asked: HashMap<String, bool> = HashMap::new();
    let mut said = None;
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        for c in v["message"]["content"].as_array().into_iter().flatten() {
            match c["type"].as_str() {
                Some("tool_use") => {
                    asked.insert(c["id"].as_str().unwrap_or("").into(), c["name"] == "Bash" && c["input"]["command"].as_str() == Some(command));
                }
                Some("tool_result") if v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).is_some_and(|at| at >= since) => {
                    let itself = by_itself(&v, c);
                    if asked.get(c["tool_use_id"].as_str().unwrap_or("")) == Some(&true) || (command.is_empty() && itself) {
                        said = Some(itself);
                    }
                }
                _ => {}
            }
        }
    }
    said
}

/// Whether the questions a session asked in a dialog (its transcript is at
/// `path`) were answered at `since` (ms) or later. None: no result yet.
/// False: they were sent away (Esc, another message, the session's end).
pub fn answered(path: &Path, since: u64) -> Option<bool> {
    answered_in(&last_of(path, 2 * HELPER_TAIL)?, since)
}

fn answered_in(jsonl: &str, since: u64) -> Option<bool> {
    let mut asked: Vec<String> = vec![];
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        for c in v["message"]["content"].as_array().into_iter().flatten() {
            match c["type"].as_str() {
                Some("tool_use") if c["name"] == "AskUserQuestion" => asked.extend(c["id"].as_str().map(String::from)),
                // (The first one: it is what stood there.)
                Some("tool_result") if v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).is_some_and(|at| at >= since) && asked.iter().any(|id| c["tool_use_id"] == id.as_str()) => {
                    return Some(c["is_error"] != true);
                }
                _ => {}
            }
        }
    }
    None
}

/// The call Claude Code refused by itself in the last step of the turn that
/// just ended, in the session's own transcript: it ran nothing after it.
pub fn stopped_on_refusal(path: &Path) -> Option<Call> {
    stopped_in(&last_of(path, 2 * HELPER_TAIL)?)
}

fn stopped_in(jsonl: &str) -> Option<Call> {
    let mut asked: HashMap<String, Call> = HashMap::new();
    let mut last = None;
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let content = &v["message"]["content"];
        // The next prompt: another turn.
        if v["type"] == "user" && v["isMeta"] != true && !crate::questions::own_command(&v) && (content.is_string() || content.as_array().is_some_and(|a| a.iter().any(|b| b["type"] == "text"))) {
            last = None;
        }
        for c in content.as_array().into_iter().flatten() {
            match c["type"].as_str() {
                Some("tool_use") => {
                    last = None;
                    let text = |k: &str| c["input"][k].as_str().unwrap_or("").to_string();
                    asked.insert(c["id"].as_str().unwrap_or("").into(), Call { command: text("command"), what: text("description").split_whitespace().collect::<Vec<_>>().join(" "), dir: v["cwd"].as_str().unwrap_or("").into(), ..Default::default() });
                }
                Some("tool_result") if by_itself(&v, c) => last = c["tool_use_id"].as_str().and_then(|id| asked.get(id)).cloned(),
                _ => {}
            }
        }
    }
    last
}

// ---- the command on screen ----

/// Its words without the spaces (the screen wraps where it likes), as it
/// was before a hook put `rtk` in front of its programs (`rtk read` is `cat`).
fn flat(s: &str) -> String {
    let mut out = String::new();
    let mut words = s.split_whitespace().peekable();
    while let Some(w) = words.next() {
        match w.strip_suffix("rtk") {
            Some(before) if !before.ends_with(|c: char| c.is_alphanumeric() || "/._-'\"$=".contains(c)) && words.peek().is_some() => {
                out.push_str(before);
                if words.next_if_eq(&"read").is_some() {
                    out.push_str("cat");
                }
            }
            _ => out.push_str(w),
        }
    }
    out
}

/// `tail -4 a.txt` where `s` begins (`-n 4` and `--lines=4` too, and `head`):
/// how long that is, and how rtk says it.
fn lines_of(s: &str) -> Option<(usize, String)> {
    let blank = |s: &str| s.len() - s.trim_start_matches([' ', '\t']).len();
    let past = |s: &str| (blank(s) > 0).then(|| s[blank(s)..].to_string());
    let (name, flag) = [("tail", "--tail-lines"), ("head", "--max-lines")].into_iter().find(|(n, _)| s.starts_with(n))?;
    let r = past(&s[name.len()..])?;
    let r = ["--lines=", "--lines", "-n", "-"].iter().find_map(|f| r.strip_prefix(f))?;
    let r = &r[blank(r)..];
    let number = &r[..r.len() - r.trim_start_matches(|c: char| c.is_ascii_digit()).len()];
    let r = past(&r[number.len()..]).filter(|_| !number.is_empty())?;
    let file = r.split(|c: char| c.is_whitespace() || ";|&<>()".contains(c)).next().filter(|f| !f.is_empty())?;
    Some((s.len() - (r.len() - file.len()), format!("rtk read {file} {flag} {number}")))
}

/// `command` with the words the hook has for `tail` and `head` with a number
/// (`tail -4 a.txt` runs as `rtk read a.txt --tail-lines 4`), where the
/// screen has them (`shown`, `flat`): it leaves some as they are, in a loop
/// or before a pipe.
fn hooked(command: &str, shown: &str) -> String {
    let (mut out, mut at) = (String::with_capacity(command.len()), 0);
    while let Some(c) = command[at..].chars().next() {
        match lines_of(&command[at..]).filter(|(_, to)| shown.contains(&flat(to))) {
            Some((len, to)) => {
                out.push_str(&to);
                at += len;
            }
            None => {
                out.push(c);
                at += c.len_utf8();
            }
        }
    }
    out
}

/// The command's lines on screen, out of their gutter, up to Claude Code's own words.
fn lines(detail: &str) -> Vec<&str> {
    detail.lines().take_while(|l| !claude_notice(l) && !sensitive_line(l)).filter(|l| l.trim_start().starts_with('│')).map(ungutter).filter(|l| !l.is_empty()).collect()
}

/// The transcript's `command` is the one a prompt's detail shows: each
/// command line on screen (wrapped, so spaces don't count; a cut `…` taken
/// off) is in it.
pub fn shows(detail: &str, command: &str) -> bool {
    let shown: Vec<String> = lines(detail).iter().map(|l| flat(l.trim_end_matches('…'))).filter(|l| !l.is_empty()).collect();
    let whole = flat(&hooked(command, &shown.concat()));
    !shown.is_empty() && shown.iter().all(|l| whole.contains(l.as_str()))
}

/// The prompt shows `command` and nothing else: all of it, or, when its
/// start has scrolled away, its end. What the tower says yes to itself is
/// this command, not one that only has the same lines in it.
pub fn shows_all(detail: &str, command: &str) -> bool {
    let shown = flat(&lines(detail).join("\n"));
    let whole = flat(&hooked(command, &shown));
    let from_the_start = detail.lines().next().is_some_and(bash_header);
    match from_the_start {
        true => whole == shown,
        false => shown.chars().count() >= 20 && whole.ends_with(&shown),
    }
}

/// Claude Code's header of a Bash prompt: alone, or with which helper agent
/// asks (`Bash command · from the "…" workflow`).
pub fn bash_header(line: &str) -> bool {
    line.trim().strip_prefix("Bash command").is_some_and(|r| r.is_empty() || r.starts_with(" · "))
}

/// What Claude Code wrote under the command, its countdown left out.
pub fn notes(detail: &str) -> String {
    let detail = steady(detail);
    let all: Vec<&str> = detail.lines().collect();
    // (Its notices can stand in the gutter too, over several lines.)
    let end = all.iter().position(|l| claude_notice(l)).unwrap_or(usize::MAX).min(all.iter().rposition(|l| l.trim_start().starts_with('│')).map_or(0, |i| i + 1));
    all[end..].iter().map(|l| ungutter(l)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// Claude Code asks because somebody wants to be asked about such a command
/// (a permission rule, an organization's policy, a guard, a hook), or because it
/// writes to a place it guards itself: never the tower's to wave through.
/// (Its warnings of a removal speak of rules and guards too, and are none.)
pub fn wanted(detail: &str) -> Option<&'static str> {
    const WANTED: &[&str] = &["permission rule", "update rules", "organization", "organisation", "guard", "monitor", "policy", "the setting", "hook pretooluse", "requested permissions to", "outside of the sandbox"];
    const ITS_OWN: &[&str] = &["cannot be auto-allowed by permission rules", "guard does not help", "guard would not stop this", "guard on it would not stop this", "guard the value with"];
    let mut notes = format!(" {} ", notes(detail).to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "));
    for own in ITS_OWN {
        notes = notes.replace(own, " ");
    }
    WANTED.iter().any(|w| notes.contains(w)).then_some("Claude Code says a rule wants it asked about")
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPORTS: &str = "grep -n \"^export\" cart-totals-by-region.ts";

    fn line(id: &str, dir: &str, content: &str) -> String {
        format!(r#"{{"cwd":"{dir}","message":{{"id":"{id}","content":[{content}]}}}}"#)
    }

    fn bash(id: &str, command: &str, what: &str) -> String {
        serde_json::json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command, "description": what } }).to_string()
    }

    fn result(id: &str) -> String {
        format!(r#"{{"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"x"}}]}}}}"#)
    }

    fn commands(jsonl: &[String]) -> Vec<String> {
        pending(&jsonl.join("\n")).into_iter().map(|c| c.command).collect()
    }

    #[test]
    fn the_calls_without_a_result_are_the_pending_ones() {
        let mut t = vec![line("m1", "/w", &bash("a", "ls", "List it")), result("a"), line("m2", "/w/shop", &bash("b", "python3 - <<'EOF'\nprint(1)\nEOF", " Count \n it "))];
        assert_eq!(pending(&t.join("\n")), [Call { command: "python3 - <<'EOF'\nprint(1)\nEOF".into(), what: "Count it".into(), dir: "/w/shop".into(), unboxed: false, ..Default::default() }]);
        // Several at once, a line each; a step later only its own count.
        t.push(line("m2", "/w/shop", &bash("c", "make", "")));
        assert_eq!(commands(&t).len(), 2);
        t.push(result("b"));
        assert_eq!(commands(&t), ["make"]);
        t.push(line("m3", "/w", r#"{"type":"tool_use","id":"d","name":"Read","input":{"file_path":"/x"}}"#));
        assert!(commands(&t).is_empty());
    }

    /// A result of the call `id` at second `at`: what Claude Code says when it
    /// refused it by itself, else `says`.
    fn became(id: &str, at: u64, says: Option<&str>) -> String {
        let own = "Permission for this command was denied by a built-in Claude Code safety check, not by the user. The check stops removals that can delete far more than intended.";
        serde_json::json!({ "type": "user", "timestamp": format!("2026-03-02T10:00:{at:02}.000Z"), "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": says != Some("done"), "content": says.unwrap_or(own) }] } }).to_string()
    }

    #[test]
    fn a_call_refused_by_claude_code_itself_is_told_from_one_the_user_refused() {
        let at = crate::releases::ms_of_iso("2026-03-02T10:00:10.000Z").unwrap();
        let no = "The user doesn't want to proceed with this tool use.";
        let t = |id: &str, sec: u64, says: Option<&str>| [line("m1", "/w", &bash("a", "rm -rf out", "")), line("m1", "/w", &bash("b", "ls", "")), became(id, sec, says)].join("\n");
        assert_eq!(refused_in(&t("a", 20, None), "rm -rf out", at), Some(true));
        assert_eq!(refused_in(&t("a", 20, Some(no)), "rm -rf out", at), Some(false));
        assert_eq!(refused_in(&t("a", 20, Some("done")), "rm -rf out", at), Some(false));
        // One that only prints such words was run.
        assert_eq!(refused_in(&t("a", 20, None).replace("\"is_error\":true", "\"is_error\":false"), "rm -rf out", at), Some(false));
        // Another call's result, or one from before: nothing is known of this one yet.
        assert_eq!(refused_in(&t("b", 20, None), "rm -rf out", at), None);
        assert_eq!(refused_in(&t("a", 5, None), "rm -rf out", at), None);
        // Its command isn't known: any refusal since then, and only that.
        assert_eq!((refused_in(&t("b", 20, None), "", at), refused_in(&t("b", 20, Some(no)), "", at)), (Some(true), None));
        // By the mark it carries, whatever its words.
        let marked = became("a", 20, Some("Refused.")).replacen('{', r#"{"toolResultRemedy":{"kind":"removal_refused"},"#, 1);
        assert_eq!(refused_in(&[line("m1", "/w", &bash("a", "rm -rf out", "")), marked].join("\n"), "rm -rf out", at), Some(true));
    }

    #[test]
    fn a_refusal_is_found_in_the_sessions_transcript_or_its_helpers() {
        let dir = std::env::temp_dir().join(format!("tower-refusals-{}", std::process::id()));
        let (own, helper) = (dir.join("s1.jsonl"), dir.join("s1/subagents/agent-1.jsonl"));
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        let at = crate::releases::ms_of_iso("2026-03-02T10:00:10.000Z").unwrap();
        let refusal = |command: &str| [line("m1", "/w", &bash("a", command, "")), became("a", 20, None)].join("\n");
        std::fs::write(&own, refusal("rm -rf out")).unwrap();
        std::fs::write(&helper, refusal("rm -rf old")).unwrap();
        assert_eq!((refused(&own, "rm -rf out", at), refused(&own, "rm -rf old", at), refused(&own, "rm -rf new", at)), (Some(true), Some(true), None));
        assert_eq!(stopped_on_refusal(&own).unwrap().command, "rm -rf out");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What waits beside a question: a call of its own message, or a helper's, whatever its tool and however long both
    /// have stood there.
    #[test]
    fn what_is_open_beside_a_question_is_known() {
        let call = |message: &str, id: &str, tool: &str, input: Value| line(message, "/w", &serde_json::json!({ "type": "tool_use", "id": id, "name": tool, "input": input }).to_string());
        let undated = call("m1", "q", "AskUserQuestion", serde_json::json!({ "questions": [{ "header": "Paint", "question": "Which colour?", "options": [{ "label": "Green" }, { "label": "Blue" }] }] }));
        // (The question has stood there for six hours. Its time in seconds since 1970, which reads as well.)
        let asks = undated.replacen('{', &format!(r#"{{"timestamp":"1970-01-01T00:00:{}Z","#, crate::history::now_ms() / 1000 - 6 * 3600), 1);
        // What Claude Code writes behind it when a message for the session is queued.
        let queued = serde_json::json!({ "type": "queue-operation", "operation": "enqueue", "sessionId": "s1", "content": "The boats are painted." }).to_string();
        let (edits, over) = (call("m1", "e", "Edit", serde_json::json!({ "file_path": "/w/a.txt" })), became("e", 5, Some("done")));
        let helpers_call = call("h1", "b", "WebFetch", serde_json::json!({ "url": "https://example.com" }));
        let helpers_over = became("b", 5, Some("done"));
        let hours_ago = |h: u64| SystemTime::now() - Duration::from_secs(h * 3600);
        // (What; the session's transcript, written to how many hours ago; a helper's, the same; something is open.)
        for (n, (what, own, wrote, helper, helper_wrote, open)) in [
            ("alone", vec![&asks], 6, vec![], 0, Some(false)),
            ("a call of the same message", vec![&asks, &edits], 6, vec![], 0, Some(true)),
            ("that one is over", vec![&edits, &asks, &over], 6, vec![], 0, Some(false)),
            ("a helper's call", vec![&asks], 6, vec![&helpers_call], 7, Some(true)),
            ("a helper's call, and a message was queued just now", vec![&asks, &queued], 0, vec![&helpers_call], 7, Some(true)),
            ("a helper's that is over", vec![&asks], 6, vec![&helpers_call, &helpers_over], 7, Some(false)),
            ("one nobody wrote to for long before the question", vec![&asks], 6, vec![&helpers_call], 12, Some(false)),
            ("nobody knows when it was asked", vec![&undated], 0, vec![&helpers_call], 12, Some(true)),
            ("no question", vec![&edits], 6, vec![], 0, None),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = std::env::temp_dir().join(format!("tower-beside-{}-{n}", std::process::id()));
            let (path, sub) = (dir.join("s1.jsonl"), dir.join("s1/subagents/workflows/w1/agent-1.jsonl"));
            std::fs::create_dir_all(sub.parent().unwrap()).unwrap();
            let write = |p: &Path, lines: &[&String], ago: u64| {
                std::fs::write(p, lines.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n")).unwrap();
                std::fs::File::options().write(true).open(p).unwrap().set_modified(hours_ago(ago)).unwrap();
            };
            write(&path, &own, wrote);
            write(&sub, &helper, helper_wrote);
            assert_eq!(open_beside_question(&path), open, "{what}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        assert_eq!(open_beside_question(Path::new("/nowhere/s1.jsonl")), None);
    }

    /// Questions in a dialog: answered, sent away, or still there.
    #[test]
    fn a_dialog_of_questions_was_answered_or_sent_away() {
        let at = crate::releases::ms_of_iso("2027-03-01T10:00:10.000Z").unwrap();
        let asks = |id: &str, tool: &str| serde_json::json!({ "type": "assistant", "timestamp": "2027-03-01T10:00:00.000Z", "message": { "content": [{ "type": "tool_use", "id": id, "name": tool, "input": {} }] } }).to_string();
        let result = |id: &str, s: u64, error: Option<bool>| {
            let mut c = serde_json::json!({ "type": "tool_result", "tool_use_id": id, "content": "The user answered: \"Which boat?\"=\"The red one\"." });
            if let Some(e) = error {
                c["is_error"] = e.into();
            }
            serde_json::json!({ "type": "user", "timestamp": format!("2027-03-01T10:00:{s:02}.000Z"), "message": { "content": [c] } }).to_string()
        };
        for (what, lines, said) in [
            ("no result yet", vec![asks("a", "AskUserQuestion")], None),
            ("answered", vec![asks("a", "AskUserQuestion"), result("a", 12, None)], Some(true)),
            ("answered, said so", vec![asks("a", "AskUserQuestion"), result("a", 12, Some(false))], Some(true)),
            ("sent away", vec![asks("a", "AskUserQuestion"), result("a", 12, Some(true))], Some(false)),
            ("the one before", vec![asks("a", "AskUserQuestion"), result("a", 5, None)], None),
            ("a command's", vec![asks("a", "AskUserQuestion"), asks("b", "Bash"), result("b", 12, None)], None),
            ("the first since then", vec![asks("a", "AskUserQuestion"), result("a", 12, None), asks("b", "AskUserQuestion"), result("b", 14, Some(true))], Some(true)),
        ] {
            assert_eq!(answered_in(&lines.join("\n"), at), said, "{what}");
        }
    }

    #[test]
    fn a_turn_stops_on_a_refusal_only_when_nothing_ran_after_it() {
        let first = line("m1", "/w", &bash("a", "rm -rf out", "Clear  the output"));
        let says = line("m2", "/w", r#"{"type":"text","text":"The rest is done."}"#);
        let stopped = |more: &[String]| stopped_in(&[&[first.clone(), became("a", 5, None)], more].concat().join("\n"));
        let call = stopped(&[says.clone()]).unwrap();
        assert_eq!((call.command.as_str(), call.what.as_str(), call.dir.as_str()), ("rm -rf out", "Clear the output", "/w"));
        // Restarted on an update since: that is no turn.
        assert!(stopped(&[vec![says.clone()], crate::questions::tests::rows_of_a_restart()].concat()).is_some());
        // It went on with another call; or that was an earlier turn.
        assert!(stopped(&[line("m2", "/w", &bash("b", "ls", "")), became("b", 8, Some("done")), says.clone()]).is_none());
        assert!(stopped(&[says.clone(), r#"{"type":"user","message":{"content":"Go on"}}"#.into(), says.clone()]).is_none());
        assert!(stopped_in(&[first.clone(), became("a", 5, Some("done")), says].join("\n")).is_none());
    }

    /// The hook runs `tail` and `head` with a number as `rtk read`, and leaves some as they are.
    #[test]
    fn a_prompt_shows_its_command_where_the_hook_says_tail_and_head_its_own_way() {
        let detail = |shown: &str| format!("Bash command\nLook\n{}\nThis command requires approval", shown.lines().map(|l| format!("│ {l}")).collect::<Vec<_>>().join("\n"));
        for (command, shown) in [
            ("tail -4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -n 4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail --lines=4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail --lines 4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail  -4   a.txt", "rtk read a.txt --tail-lines 4"),
            ("head -5 a.txt", "rtk read a.txt --max-lines 5"),
            ("head --lines=5 a.txt", "rtk read a.txt --max-lines 5"),
            ("head -n 5 a.txt", "head -n 5 a.txt"),
            ("tail -4 \"$S/a.txt\" 2>/dev/null; ls", "rtk read \"$S/a.txt\" --tail-lines 4 2>/dev/null; rtk ls"),
            ("cd /w\ntail -4 a.txt && head -3 ä.txt || ls", "cd /w\nrtk read a.txt --tail-lines 4 && rtk read ä.txt --max-lines 3 || rtk ls"),
            ("tail -4 a.txt | grep x; tail -4 b.txt", "tail -4 a.txt | rtk grep x; rtk read b.txt --tail-lines 4"),
            ("for f in a b; do tail -4 $f; done; tail -1 c", "for f in a b; do tail -4 $f; done; rtk read c --tail-lines 1"),
            ("time tail -4 a.txt", "time rtk read a.txt --tail-lines 4"),
            // Wrapped in the middle of it.
            ("tail -4 $S/runs/one.txt; ls", "rtk read $S/ru\nns/one.txt --tail-li\nnes 4; rtk ls"),
        ] {
            assert!(shows(&detail(shown), command) && shows_all(&detail(shown), command), "{command} | {shown}");
        }
        for (command, shown) in [
            ("tail -4 a.txt", "rtk read a.txt --tail-lines 40"),
            ("tail -40 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -4 a.txt", "rtk read b.txt --tail-lines 4"),
            ("tail -4 a.txt", "rtk read a.txt --max-lines 4"),
            ("head -4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -4 a.txt", "rtk read a.txt"),
            ("cat a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -f a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -c 4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("./tail -4 a.txt", "rtk read a.txt --tail-lines 4"),
            ("tail -4 a.txt; ls", "rtk read a.txt --tail-lines 4; rtk rm a.txt"),
            ("tail -4 a.txt", "rtk read a.txt --tail-lines 4; rm -rf b"),
            ("rm -rf b; tail -4 a.txt", "rtk read a.txt --tail-lines 4"),
            // One of the two only, and the screen has both the hook's way: in doubt it is no match.
            ("tail -4 a.txt | cat; tail -4 a.txt", "rtk read a.txt --tail-lines 4 | cat; tail -4 a.txt"),
        ] {
            assert!(!shows_all(&detail(shown), command), "{command} | {shown}");
        }
    }

    #[test]
    fn a_prompt_shows_its_command_however_it_is_wrapped_or_rewritten() {
        assert!(shows("│ grep -n \"^export\" cart-totals-\n│ by-region.ts\n│ Dangerous rm operation not ruled out", EXPORTS));
        for (screen, command) in [
            ("Bash command\nFind it\n│ grep -n \"^export\" cart-totals-\n│ by-region.ts", EXPORTS),
            ("Bash command · from the \"shop-review\" workflow\nLook\n│ cd /w && rtk git log -3; (rtk ls)", "cd /w && git log -3; (ls)"),
            ("Bash command\nLook\n│ rtk read a.txt | rtk grep x\nThis command requires approval", "cat a.txt | grep x"),
            // Only its end is left on screen.
            ("│ console.log(rows.map((r) => r.total))\n│ EOF\n│ Dangerous rm operation not ruled out", "cd /w\nnode - <<'EOF'\nconst rows = all()\nconsole.log(rows.map((r) => r.total))\nEOF"),
        ] {
            assert!(shows(screen, command) && shows_all(screen, command), "{screen}");
        }
        for (screen, command) in [
            // Lines of it, and not all: another command may have them too.
            ("Bash command\nFind it\n│ grep -n \"^export\" cart-totals-", EXPORTS),
            ("Bash command\nFind it\n│ by-region.ts", EXPORTS),
            ("│ EOF", "cat <<'EOF'\nx\nEOF"),
            // A program of that name is no prefix.
            ("Bash command\nRun\n│ ./rtk git status", "./git status"),
        ] {
            assert!(!shows_all(screen, command), "{screen}");
        }
        assert!(!shows("Bash command\nFind it\n│ rm x", EXPORTS) && !shows("Bash command\nFind it", EXPORTS));
    }

    #[test]
    fn a_helper_agents_call_is_in_its_own_transcript() {
        let dir = std::env::temp_dir().join(format!("tower-calls-{}", std::process::id()));
        let deep = dir.join("s1/subagents/workflows/w1");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(dir.join("s1.jsonl"), line("m1", "/w", &bash("a", "npm test", "Test"))).unwrap();
        std::fs::write(deep.join("agent-1.jsonl"), line("m1", "/w/a", &bash("a", "node scripts/count.mjs", "Count the rows"))).unwrap();
        std::fs::write(deep.join("agent-2.jsonl"), line("m1", "/w/b", &bash("a", "node scripts/sum.mjs", "Sum the rows"))).unwrap();
        let ask = |shown: &str| asked(&dir.join("s1.jsonl"), &format!("Bash command · from the \"rows\" workflow\nIt\n│ {shown}")).map(|c| (c.command, c.dir));
        assert_eq!(ask("rtk node scripts/sum.mjs"), Some(("node scripts/sum.mjs".into(), "/w/b".into())));
        assert_eq!(ask("npm test"), Some(("npm test".into(), "/w".into())));
        assert_eq!(ask("node scripts/"), None, "two it could be");
        assert_eq!(ask("node scripts/gone.mjs"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_claude_code_says_under_a_command_is_read_apart_from_it() {
        let detail = |under: &str| format!("Bash command\nCheck the policy text\n│ grep -c policy docs/guard.md\n{under}");
        let plain = detail("│ Dangerous rm operation not ruled out\nThis command requires approval\n⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session");
        assert_eq!(notes(&plain), "Dangerous rm operation not ruled out\nThis command requires approval");
        assert_eq!(wanted(&plain), None, "words of the command are no rule");
        // A warning wrapped over two lines: no part of it is the command.
        let wrapped = detail("│ Dangerous rm operation on possibly-empty variable path: \"$OUT/a\" in `rm \"$OUT/a\"` (rewrite it as\n│ \"${OUT:?}/a\" or use a literal path)");
        assert!(shows_all(&wrapped, "grep -c policy docs/guard.md") && notes(&wrapped).ends_with("\"${OUT:?}/a\" or use a literal path)") && notes(&wrapped).starts_with("Dangerous rm operation on"));
        for under in ["Permission rule Bash(grep:*) requires approval for this command\n\n/permissions to update rules", "Your organization\nrequires approval for this tool", "Hook PreToolUse:Bash requires confirmation for this command: look first", "Claude requested permissions to write to /w/.git/config, which is a sensitive file."] {
            assert!(wanted(&detail(under)).is_some(), "{under}");
        }
    }

    /// What a session made in the temporary folders, read from its transcript
    /// as it grows: only calls that ran, only Claude Code's own record of its
    /// scratchpad.
    #[test]
    fn a_sessions_own_temporary_files_are_read_from_its_transcript() {
        let dir = std::env::temp_dir().join(format!("tower-ledger-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s1.jsonl");
        let said = |id: &str, content: &str| format!(r#"{{"type":"assistant","cwd":"/w/shop","timestamp":"2026-03-02T10:00:00.250Z","message":{{"id":"{id}","content":[{content}]}}}}"#);
        let result = |id: &str| format!(r#"{{"type":"user","timestamp":"2026-03-02T10:00:03.500Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"x"}}]}}}}"#);
        let (from, to) = (crate::releases::ms_of_iso("2026-03-02T10:00:00.250Z").unwrap(), crate::releases::ms_of_iso("2026-03-02T10:00:03.500Z").unwrap());
        let write = |id: &str, file: &str| serde_json::json!({ "type": "tool_use", "id": id, "name": "Write", "input": { "file_path": file, "content": "x" } }).to_string();
        let failed = |id: &str| format!(r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":true,"content":"refused"}}]}}}}"#);
        let env = |s: &str| format!(r#"{{"type":"attachment","attachment":{{"type":"environment","snapshot":{{"workingDirectory":"/w/shop","scratchpadDirectory":"{s}"}}}}}}"#);
        let lines = [
            env("/private/tmp/claude-9/s/111/scratchpad"),
            said("m1", &bash("a", "mkdir -p /tmp/cart-run && echo 1 > /tmp/cart-run/n.txt", "Make it")),
            result("a"),
            said("m2", &bash("b", "mkdir /tmp/cart-other", "Try")),
            failed("b"),
            said("m3", &write("c", "/tmp/cart-notes.md")),
            result("c"),
            said("m4", &write("d", "/w/shop/notes.md")),
            result("d"),
            // A copy of a request, and tool output that names the key: neither is the session's record.
            format!(r#"{{"type":"api-request-blob","message":{{"content":[{}]}}}}"#, bash("e", "mkdir /tmp/cart-blob", "x")),
            result("e"),
            format!(r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"z","content":"\"scratchpadDirectory\": \"/private/tmp/claude-9/s/999/scratchpad\""}}]}}}}"#),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let own = own(&path, None);
        assert_eq!(own.scratch.as_deref(), Some("/private/tmp/claude-9/s/111/scratchpad"));
        let made = |p: &str| (p.to_string(), from, to);
        assert_eq!(own.made, [made("/private/tmp/cart-run"), made("/private/tmp/cart-run/n.txt"), made("/private/tmp/cart-notes.md")], "each with when its call ran");
        assert!(own.since_ms > 0 && own.since_ms < u64::MAX);
        // Read on: a later record and a later call; a line still being written waits.
        let more = [env("/private/tmp/claude-9/s/222/scratchpad"), said("m5", &bash("f", "touch /tmp/cart-late.txt", "Note")), result("f")].join("\n") + "\n" + &said("m6", &bash("g", "touch /tmp/cart-half", "x"));
        std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, more.as_bytes())).unwrap();
        let own = super::own(&path, None);
        assert_eq!(own.scratch.as_deref(), Some("/private/tmp/claude-9/s/222/scratchpad"), "the last one it recorded");
        assert_eq!(scratchpads(&path), ["/private/tmp/claude-9/s/222/scratchpad", "/private/tmp/claude-9/s/111/scratchpad"], "the one it has now first");
        assert_eq!(own.made.last().map(|m| m.0.as_str()), Some("/private/tmp/cart-late.txt"));
        // A copy of this conversation has its records too: those folders are the original's.
        let copy = dir.join("copy.jsonl");
        let forked = env("/private/tmp/claude-9/s/222/scratchpad").replacen('{', r#"{"forkedFrom":{"sessionId":"a"},"#, 1);
        std::fs::write(&copy, forked.clone() + "\n").unwrap();
        assert!(scratchpads(&copy).is_empty() && super::own(&copy, None).scratch.is_none());
        std::fs::write(&copy, forked + "\n" + &env("/private/tmp/claude-9/s/333/scratchpad") + "\n").unwrap();
        assert_eq!((scratchpads(&copy), copied(&copy)), (vec!["/private/tmp/claude-9/s/333/scratchpad".to_string()], vec!["/private/tmp/claude-9/s/222/scratchpad".to_string()]));
        // Or only the other session's id tells them apart.
        let by_id = dir.join("copy-2.jsonl");
        let of = |id: &str, s: &str| env(s).replacen('{', &format!(r#"{{"sessionId":"{id}","#), 1);
        std::fs::write(&by_id, [of("copy-1", "/private/tmp/claude-9/s/222/scratchpad"), of("copy-2", "/private/tmp/claude-9/s/444/scratchpad")].join("\n") + "\n").unwrap();
        assert_eq!((scratchpads(&by_id), copied(&by_id)), (vec!["/private/tmp/claude-9/s/444/scratchpad".to_string()], vec!["/private/tmp/claude-9/s/222/scratchpad".to_string()]));
        // A helper agent's calls are the session's too.
        let helper = dir.join("agent-1.jsonl");
        std::fs::write(&helper, [said("h1", &bash("h", "mkdir /tmp/cart-helper", "Make")), result("h")].join("\n") + "\n").unwrap();
        assert!(super::own(&path, Some(&helper)).made.contains(&made("/private/tmp/cart-helper")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Claude Code's warnings of a removal speak of rules and guards: they are none.
    #[test]
    fn a_removal_warning_is_no_rule_of_somebodys() {
        let detail = |under: &str| format!("Bash command\nTidy up\n│ rm -rf \"$OUT/a\"\n{under}");
        for own in [
            "│ Dangerous rm operation on possibly-empty variable path: \"$OUT/a\" in `rm -rf \"$OUT/a\"`. This requires explicit approval and cannot be\n│ auto-allowed by permission rules. Pass a literal path, or guard the value with ${NAME:?}.",
            "│ Dangerous rm operation: when $OUT is normally set, so a guard would not stop this",
        ] {
            assert_eq!(wanted(&detail(own)), None, "{own}");
        }
        assert!(wanted(&detail("A permission rule denies a command inside this shell -c script")).is_some());
    }

}
