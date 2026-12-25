//! Whether what the tower typed into a session reached it.
//!
//! Herdr says that the keys went in. What a session shows in place of its
//! input box may take them all the same, and at work Herdr can't tell. A
//! Claude Code session writes every message into its transcript at once: a
//! line of its own when it starts a turn on it, one of its queue (`enqueue`)
//! while it works. So the transcript is asked, and only a transcript that is
//! surely this session's own says that something isn't there.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::typed::{self, plain, words};
use crate::hc;

/// How long a message may take into the transcript (a moment; more on a busy Mac).
pub const WITHIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 8 });
/// The same, when Herdr waited for its turn already and saw none start.
pub const WITHIN_NOT_STARTED: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 2 });
/// How long Herdr is asked again when it doesn't answer, while somebody waits for it.
pub const INSIST: Duration = Duration::from_millis(2_500);
/// Between two looks.
const EVERY: Duration = Duration::from_millis(150);
/// A clock's own small differences.
const SLACK_MS: u64 = 1_000;
/// A text this long may have had something added at its end (a word that rode with it).
const LONG: usize = 40;

/// Herdr typed it, and saw no turn start on it.
#[derive(Debug)]
pub struct NotStarted;

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Herdr typed it, and the session started nothing on it")
    }
}

impl std::error::Error for NotStarted {}

/// Herdr didn't answer when it was asked about a session: that says nothing
/// yet, and it is asked again.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoWord;

/// Asks until there is an answer, for `within`.
pub fn insist<T>(ask: impl Fn() -> Result<T, NoWord>, within: Duration) -> Result<T, NoWord> {
    let from = Instant::now();
    loop {
        match ask() {
            Err(NoWord) if from.elapsed() < within => std::thread::sleep(EVERY),
            said => return said,
        }
    }
}

/// Asks `look` until it says yes, for `within`. "Can't tell" is an answer.
pub fn wait(look: impl Fn() -> Option<bool>, within: Duration) -> Option<bool> {
    let from = Instant::now();
    loop {
        match look() {
            Some(false) if from.elapsed() < within => std::thread::sleep(EVERY),
            said => return said,
        }
    }
}

/// Whether `text`, typed into the session at `address` at `since_ms` or
/// later, is in its transcript. None: nobody can tell (another machine's
/// session, another program, a command of Claude Code's own, or no
/// transcript that is surely the one it writes now).
pub fn arrived(address: &str, text: &str, since_ms: u64) -> Option<bool> {
    // `/clear`, `!ls`: written down in other words.
    if text.trim_start().starts_with(['/', '!', '#']) {
        return None;
    }
    in_transcripts(&written_by(address).ok()??, text, since_ms)
}

/// How long a transcript was before something was typed into its session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    path: PathBuf,
    len: u64,
    /// It was surely the one that session wrote then (`may_write`).
    #[serde(default)]
    its_own: bool,
}

#[cfg(test)]
impl Place {
    /// Where the transcript at `path` ends now.
    pub fn of(path: &Path, its_own: bool) -> Place {
        Place { path: path.into(), len: std::fs::metadata(path).map_or(0, |m| m.len()), its_own }
    }
}

/// Where the transcripts of the session at `address` end now: what is typed
/// there from here on stands behind that.
pub fn places(address: &str) -> Vec<Place> {
    let len = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    // (Without it nobody can tell later: a call that fails on a busy Mac is made again.)
    let paths = insist(|| written_by(address), INSIST).ok().flatten().unwrap_or_default();
    paths.into_iter().map(|(path, its_own)| Place { len: len(&path), path, its_own }).collect()
}

/// `places`, also of a session that was only just started: it has no
/// transcript before its first prompt, and the one it will write is empty.
pub fn places_begun(address: &str) -> Vec<Place> {
    let all = places(address);
    let begun = || {
        let hc::Lookup::Found(t) = hc::lookup(address) else { return None };
        let pid = t["foreground"]["pid"].as_u64().filter(|_| hc::agent_app(&t).as_deref() == Some("claude-code"))?;
        crate::questions::transcript_path_to_be(pid as u32).map(|path| Place { len: 0, path, its_own: true })
    };
    if all.is_empty() && !address.contains('/') { begun().into_iter().collect() } else { all }
}

/// `arrived`, for a text typed after its transcripts ended at `from`: read
/// from there on, whatever the times of the lines. None as well when the
/// session writes another transcript by now (`/clear`, a move to another account).
/// One that is over is read as it left them (`left_behind`).
pub fn arrived_behind(address: &str, text: &str, from: &[Place]) -> Result<Option<bool>, NoWord> {
    behind_by(&hc::lookup, address, text, from)
}

/// `arrived_behind`, by what `look` says of the session.
pub fn behind_by(look: &dyn Fn(&str) -> hc::Lookup, address: &str, text: &str, from: &[Place]) -> Result<Option<bool>, NoWord> {
    if a_command(text) || address.contains('/') {
        return Ok(None);
    }
    let said = look(address);
    if over(&said)? {
        return Ok(left_behind(text, from));
    }
    Ok(writes(address, &said)?.and_then(|paths| behind(&paths, text, from)))
}

/// `arrived_behind`, of a session that is over, whoever has its address by
/// now: its transcripts lie where they ended. Not there only when one of them
/// was surely its own as the text was typed.
pub fn left_behind(text: &str, from: &[Place]) -> Option<bool> {
    if a_command(text) {
        return None;
    }
    let left: Vec<(PathBuf, bool)> = from.iter().map(|p| (p.path.clone(), p.its_own)).collect();
    behind(&left, text, from)
}

/// Whether a session is over, by what Herdr says of it. (Saying nothing is no word on it.)
pub fn over(said: &hc::Lookup) -> Result<bool, NoWord> {
    match said {
        hc::Lookup::Found(t) => Ok(hc::status_live(t).ended()),
        hc::Lookup::Gone => Ok(true),
        hc::Lookup::Unreachable(_) => Err(NoWord),
    }
}

/// `/clear`, `!ls`: written down in other words. ("/srv/boats, not the other
/// one" and "#12 first" are words like any other.)
pub fn a_command(text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or("");
    first.starts_with('!') || first.strip_prefix('/').is_some_and(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "-_:".contains(c)))
}

fn behind(paths: &[(PathBuf, bool)], text: &str, from: &[Place]) -> Option<bool> {
    let there = |p: &PathBuf| Some(lines_behind(from.iter().find(|x| x.path == *p)?)?.iter().flat_map(messages).any(|said| same(text, &said)));
    if paths.iter().any(|(p, _)| there(p) == Some(true)) {
        return Some(true);
    }
    // (The first that is surely its own is the one it writes now.)
    let (now, _) = paths.iter().find(|(_, its_own)| *its_own)?;
    there(now).filter(|_| !rewritten(text))
}

/// The lines of a transcript behind `from`. None: it can't be read, or is another by now.
fn lines_behind(from: &Place) -> Option<Vec<Value>> {
    let mut f = std::fs::File::open(&from.path).ok()?;
    if f.metadata().ok()?.len() < from.len {
        return None;
    }
    f.seek(SeekFrom::Start(from.len)).ok()?;
    let mut bytes = vec![];
    f.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

/// The transcripts the session at `address` may write (`may_write`). None:
/// another machine's session, another program, or none any more.
fn written_by(address: &str) -> Result<Option<Vec<(PathBuf, bool)>>, NoWord> {
    if address.contains('/') {
        return Ok(None);
    }
    writes(address, &hc::lookup(address))
}

/// `written_by`, by what Herdr says of the session.
fn writes(address: &str, said: &hc::Lookup) -> Result<Option<Vec<(PathBuf, bool)>>, NoWord> {
    let t = match said {
        hc::Lookup::Found(t) => t,
        hc::Lookup::Gone => return Ok(None),
        hc::Lookup::Unreachable(_) => return Err(NoWord),
    };
    if hc::agent_app(t).as_deref() != Some("claude-code") {
        return Ok(None);
    }
    let hooks = super::sessions::registry().get(address).map(|h| (PathBuf::from(h.transcript), h.prompt_ms));
    Ok(Some(may_write(t, hooks, crate::questions::transcript_path_of)))
}

/// What a session's transcript has in place of the answer that is looked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hand {
    /// The answer after all, behind what stood in the input box already.
    Behind,
    /// Something the user typed there themselves.
    Theirs,
}

/// What came in at `address` in place of the answer `text`, since its
/// transcripts ended at `from`. Only what is surely the user's own counts as
/// theirs: with any doubt the answer counts as lost, and they are asked again.
pub fn by_hand(address: &str, text: &str, from: &[Place]) -> Option<Hand> {
    let given = hc::get(address).as_ref().and_then(typed::given_task);
    typed_there(text, from, typed::remembers_since(), &|said| typed::known(address, said, given.as_deref(), text))
}

/// `by_hand`, in the transcripts it may write; `known`: the tower typed it,
/// or another session, which nobody can tell of a line from before
/// `remembers_ms` (an earlier run of the tower's may have typed that one).
fn typed_there(text: &str, from: &[Place], remembers_ms: u64, known: &dyn Fn(&str) -> bool) -> Option<Hand> {
    let lines: Vec<Value> = from.iter().filter_map(lines_behind).flatten().collect();
    let said: Vec<(&Value, String)> = lines.iter().filter_map(|v| Some((v, persons(v)?))).filter(|(_, said)| !known(said)).collect();
    if said.iter().any(|(_, said)| ends_with(said, text)) {
        return Some(Hand::Behind);
    }
    let (waits, taken): (Vec<_>, Vec<_>) = said.iter().filter(|(v, _)| time(v) >= remembers_ms).partition(|(v, _)| v["type"] == "queue-operation");
    // One that still waits is nobody's for sure: what a schedule of the session's own fires looks the same
    // there. And one taken from there was typed when it went in, which may be long ago.
    let waited: Vec<String> = waits.iter().map(|(_, said)| words(said)).collect();
    let theirs = |(v, said): &&(&Value, String)| {
        let queued = v["type"] == "attachment" || v["promptSource"] == "queued";
        !queued || waited.iter().any(|w| words(said).contains(w))
    };
    taken.iter().any(theirs).then_some(Hand::Theirs)
}

/// The whole answer `text` stands at the end of the message `said`, as it
/// was typed: it went in behind what stood in the input box. (Anywhere else
/// it may be the user's own words: a "Yes" stands in many.) One word that
/// only ends another one, or a number, doesn't: "1" in "fix #31".
fn ends_with(said: &str, text: &str) -> bool {
    let (said, text) = (plain(said), plain(text));
    let Some(before) = said.strip_suffix(&*text).filter(|_| !text.is_empty()) else { return false };
    let part = |c: char| c.is_alphanumeric() || c == '#';
    let goes_on = text.starts_with(|c: char| c.is_lowercase() || c.is_numeric()) && before.ends_with(part);
    !goes_on || text.contains(' ')
}

/// The message a line of the transcript says a person gave: Claude Code
/// notes whose each is, but for one that still waits while it works (it may
/// be anyone's). A command of its own (`/clear`) by its name.
fn persons(v: &Value) -> Option<String> {
    let said = messages(v).join("\n");
    if let Some((name, _)) = said.trim_start().strip_prefix("<command-name>").and_then(|r| r.split_once("</command-name>")) {
        return Some(name.trim().to_string());
    }
    let person = match v["type"].as_str()? {
        "user" => v["origin"]["kind"] == "human" && v["isMeta"] != true,
        "attachment" => v["attachment"]["origin"]["kind"] == "human",
        _ => !["<task-notification>", "<cross-session-message", "<agent-message "].iter().any(|own| said.trim_start().starts_with(own)),
    };
    (person && !said.trim().is_empty()).then_some(said)
}

/// The transcripts the session `t` may write, each with whether it is surely
/// the one it writes now. Claude Code says so of its process
/// (`sessions/<pid>.json`), also of a session without hooks, as a tower's is.
/// The one the hooks named (with when the last prompt came, 0: never) is its
/// own when it was written to since that prompt.
fn may_write(t: &Value, hooks: Option<(PathBuf, u64)>, of_process: impl Fn(u32) -> Option<PathBuf>) -> Vec<(PathBuf, bool)> {
    let now = t["foreground"]["pid"].as_u64().and_then(|pid| of_process(pid as u32));
    let told = hooks.filter(|(p, _)| !p.as_os_str().is_empty() && Some(p) != now.as_ref());
    let told = told.map(|(p, prompt_ms)| {
        let own = prompt_ms > 0 && written_ms(&p).is_some_and(|m| m + SLACK_MS >= prompt_ms);
        (p, own)
    });
    now.map(|p| (p, true)).into_iter().chain(told).collect()
}

/// `arrived`, in the transcripts it may write (`may_write`). In one of them
/// is enough. Not there only when one that can be read is its own now, and
/// the text would stand there as it was typed.
fn in_transcripts(paths: &[(PathBuf, bool)], text: &str, since_ms: u64) -> Option<bool> {
    let mut own = false;
    for (p, its_own) in paths {
        let Ok(said) = since(p, since_ms.saturating_sub(SLACK_MS)) else { continue };
        if said.iter().any(|s| same(text, s)) {
            return Some(true);
        }
        own |= its_own;
    }
    (own && !rewritten(text)).then_some(false)
}

/// Whether Claude Code may write `text` down in other words: the path of a
/// picture becomes `[Image #1]` (it looks at each line, and at each piece of
/// one that begins with a path), a letter with its mark apart becomes one
/// letter, and signs nobody sees are left out.
fn rewritten(text: &str) -> bool {
    let quote = ['"', '\''];
    let picture = |piece: &str| {
        let p = piece.trim().trim_matches(quote).to_lowercase();
        [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| p.ends_with(e))
    };
    let pictures = |line: &str| {
        let begins = line.match_indices(' ').map(|(i, _)| i).filter(|i| line[i + 1..].trim_start_matches(quote).starts_with('/'));
        begins.chain([line.len()]).any(|end| picture(&line[..end]))
    };
    let apart = |c| matches!(c, '\u{300}'..='\u{36f}' | '\u{1100}'..='\u{11ff}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{3099}' | '\u{309a}');
    text.lines().any(pictures) || text.chars().any(|c| apart(c) || typed::unseen(c))
}

fn written_ms(path: &Path) -> Option<u64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// The message `said` is the one typed: word for word, or a long one with
/// something added at its end. ("yes" isn't "yes, but only the first".)
pub fn same(typed: &str, said: &str) -> bool {
    let (typed, said) = (words(typed), words(said));
    !typed.is_empty() && (typed == said || typed.len() >= LONG && said.starts_with(&typed))
}

/// When a line of the transcript was written (0: it doesn't say).
pub(super) fn time(v: &Value) -> u64 {
    v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0)
}

/// The messages that came in since `since_ms`, from the end of the
/// transcript at `path`: as much of it is read as reaches back that far.
fn since(path: &Path, since_ms: u64) -> std::io::Result<Vec<String>> {
    Ok(lines_since(path, since_ms)?.iter().flat_map(messages).collect())
}

/// The side chat of the session at `address` as its transcript has it: each
/// question and its answer. Claude Code writes the whole chat down anew at a
/// turn's end, or as an answer comes while it rests, and that it was closed.
/// None: nobody can tell, or it never had one.
pub fn side_chat(address: &str) -> Option<Vec<(String, String)>> {
    let (path, _) = written_by(address).ok()??.into_iter().find(|(_, its_own)| *its_own)?;
    side_chat_in(&path)
}

fn side_chat_in(path: &Path) -> Option<Vec<(String, String)>> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut take = 1024 * 1024;
    loop {
        let from = len.saturating_sub(take);
        f.seek(SeekFrom::Start(from)).ok()?;
        let mut bytes = vec![];
        f.by_ref().take(len - from).read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        // (The first line may be cut, and is none then: read whole with the next step.)
        let last = text.lines().filter(|l| l.contains("\"pluginRow\"")).filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| {
            v["type"] == "system" && v["pluginRow"]["plugin"] == "cc-plugin-btw" && v["pluginRow"]["name"] == "state:kept"
        });
        if let Some(v) = last.last() {
            let said = |x: &Value, k: &str| x[k].as_str().unwrap_or("").to_string();
            let all = v["pluginRow"]["data"]["value"].as_array().cloned().unwrap_or_default();
            return Some(all.iter().map(|x| (said(x, "question"), said(x, "answer"))).collect());
        }
        if from == 0 {
            return None;
        }
        take *= 8;
    }
}

pub(super) fn lines_since(path: &Path, since_ms: u64) -> std::io::Result<Vec<Value>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut take = 256 * 1024;
    let mut before = None;
    loop {
        let from = len.saturating_sub(take);
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = vec![];
        f.by_ref().take(len - from).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        // (The first line may be cut, unless it is the file's own first.)
        let whole = if from == 0 { &*text } else { text.split_once('\n').map(|(_, rest)| rest).unwrap_or("") };
        let lines: Vec<Value> = whole.lines().filter(|l| l.contains("\"timestamp\"")).filter_map(|l| serde_json::from_str(l).ok()).collect();
        // (Lines don't stand in the order of their times: an older one alone doesn't say that nothing
        // newer stands before it. Read until a step further back brings nothing more.)
        let older = lines.iter().any(|v| (1..since_ms).contains(&time(v)));
        let lines: Vec<Value> = lines.into_iter().filter(|v| time(v) >= since_ms).collect();
        if from == 0 || older && before == Some(lines.len()) {
            return Ok(lines);
        }
        before = Some(lines.len());
        take *= 4;
    }
}

/// What a line of the transcript says came in: a turn's own message, one
/// that waits while the session works, or one it read in the middle of a turn.
fn messages(v: &Value) -> Vec<String> {
    let texts = |c: &Value| match c {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter(|x| x["type"] == "text").filter_map(|x| x["text"].as_str().map(String::from)).collect(),
        _ => vec![],
    };
    match v["type"].as_str() {
        Some("user") => texts(&v["message"]["content"]),
        Some("queue-operation") if v["operation"] == "enqueue" => texts(&v["content"]),
        Some("attachment") if v["attachment"]["type"] == "queued_command" => texts(&v["attachment"]["prompt"]),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A call that fails says nothing yet: the next one may. Not for ever.
    #[test]
    fn a_failed_call_is_made_again() {
        let n = std::cell::Cell::new(0);
        let ask = |good: u32| {
            n.set(0);
            insist(|| { n.set(n.get() + 1); if n.get() >= good { Ok(good) } else { Err(NoWord) } }, Duration::from_millis(400))
        };
        assert_eq!((ask(1), n.get()), (Ok(1), 1));
        assert_eq!((ask(2), n.get()), (Ok(2), 2));
        assert_eq!(ask(1_000), Err(NoWord));
        assert!(n.get() > 1);
    }

    /// Only a command of the session's own is written down in other words.
    #[test]
    fn a_path_or_a_number_is_no_command() {
        for c in ["/clear", " /model opus", "/plugin:do-it now", "!ls -l"] {
            assert!(a_command(c), "{c}");
            assert_eq!(arrived_behind("t0", c, &[]), Ok(None), "{c}");
        }
        for c in ["#12 first, then #14", "/srv/boats, not the other one", "/etc.", "/", "Yes.", ""] {
            assert!(!a_command(c), "{c}");
        }
    }

    /// Seconds after ten o'clock, as a transcript writes them.
    fn at(s: u64) -> String {
        format!("2027-03-01T10:{:02}:{:02}.000Z", s / 60, s % 60)
    }
    fn ms(s: u64) -> u64 {
        crate::releases::ms_of_iso(&at(s)).unwrap()
    }

    fn file(name: &str, lines: &[Value]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tower-arrived-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        path
    }

    /// Where the transcript at `p` ends now.
    fn ended(p: &Path) -> Place {
        Place::of(p, true)
    }

    fn add(p: &Path, lines: &[Value]) {
        let mut all = std::fs::read_to_string(p).unwrap();
        all.extend(lines.iter().map(|l| format!("{l}\n")));
        std::fs::write(p, all).unwrap();
    }

    fn long(s: u64) -> Value {
        json!({ "type": "assistant", "timestamp": at(s), "message": { "content": "x".repeat(20_000) } })
    }

    fn user(s: u64, text: &str) -> Value {
        json!({ "type": "user", "timestamp": at(s), "message": { "role": "user", "content": text } })
    }

    /// A message is there in each of the ways a session writes one down, by
    /// its own words and only since it was typed.
    #[test]
    fn a_message_is_found_however_the_session_took_it() {
        let long = "Paint the second boat shed in the same green as the first one, please.";
        let p = file(
            "ways",
            &[
                user(1, "Count the oars."),
                json!({ "type": "queue-operation", "operation": "enqueue", "timestamp": at(20), "content": "Then the  life\njackets." }),
                json!({ "type": "queue-operation", "operation": "dequeue", "timestamp": at(21) }),
                json!({ "type": "attachment", "timestamp": at(30), "attachment": { "type": "queued_command", "prompt": [{ "type": "text", "text": "And the buoys." }] } }),
                user(40, &format!("{long}\n\nIf you find a fault on the way, write it down.")),
                json!({ "type": "user", "timestamp": at(50), "message": { "content": [{ "type": "tool_result", "content": "Hang up the ropes." }, { "type": "text", "text": "<hc from=\"t9\">Close the gate.</hc>" }] } }),
                json!({ "type": "assistant", "timestamp": at(60), "message": { "content": [{ "type": "text", "text": "Sweep the pier." }] } }),
                user(70, "Yes, but only the first."),
                user(80, "?"),
                user(81, "👍🏽"),
            ],
        );
        let found = |text: &str, since_s: u64| in_transcripts(&[(p.clone(), true)], text, ms(since_s)).unwrap();
        for (text, since_s) in [("Then the life jackets.", 20), ("And the buoys.", 25), (long, 39), ("Close the gate.", 45), ("Count the oars.", 1), ("yes, but only the first.", 70), ("?", 75), ("👍🏽", 75)] {
            assert!(found(text, since_s), "{text}");
        }
        for (text, since_s, why) in [
            ("Count the oars.", 10, "said before it was typed"),
            ("Hang up the ropes.", 1, "a command's output"),
            ("Sweep the pier.", 1, "its own words"),
            ("Yes", 1, "the beginning of another, short"),
            ("Paint the third boat shed.", 1, "never came"),
        ] {
            assert!(!found(text, since_s), "{text}: {why}");
        }
    }

    /// What is typed into a side chat stands in the transcript too, as a question of that chat: it reached nobody.
    #[test]
    fn a_question_in_a_side_chat_is_no_arrival() {
        let path = std::env::temp_dir().join(format!("tower-arrived-chat-{}.jsonl", std::process::id()));
        let kept = |value: Value| {
            let row = serde_json::json!({"plugin": "cc-plugin-btw", "name": "state:kept", "data": {"key": "chat", "id": "btw-1", "value": value}});
            serde_json::json!({"type": "system", "subtype": "informational", "content": "", "timestamp": "2026-12-23T18:25:13.043Z", "pluginRow": row}).to_string()
        };
        let say = |lines: &[String]| std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let words = "Paint the shed blue, and leave the door as it is.";
        let user = serde_json::json!({"type": "user", "timestamp": "2026-12-23T18:25:14.000Z", "message": {"role": "user", "content": words}}).to_string();
        let chat = kept(serde_json::json!([{"question": "is it tight?", "calls": [], "answer": "It is."}, {"question": words, "calls": [], "answer": "I can't."}]));
        say(&[chat.clone()]);
        assert_eq!(in_transcripts(&[(path.clone(), true)], words, 1), Some(false));
        assert_eq!(side_chat_in(&path).unwrap()[1], (words.to_string(), "I can't.".to_string()));
        say(&[chat.clone(), user.clone()]);
        assert_eq!(in_transcripts(&[(path.clone(), true)], words, 1), Some(true));
        // Another row of it says nothing of what is in it.
        say(&[chat.clone(), kept(Value::Null).replace("state:kept", "state:shown")]);
        assert_eq!(side_chat_in(&path).unwrap().len(), 2);
        // Closed: nothing is in it any more. Far back, behind much else, it is found as well.
        say(&[chat.clone(), kept(Value::Null)]);
        assert_eq!(side_chat_in(&path), Some(vec![]));
        let long = serde_json::json!({"type": "assistant", "text": "x".repeat(700_000)}).to_string();
        say(&[user.clone(), chat, long.clone(), long]);
        assert_eq!(side_chat_in(&path).unwrap().len(), 2);
        say(&[user]);
        assert_eq!(side_chat_in(&path), None);
        let _ = std::fs::remove_file(&path);
    }

    /// It says "not there" only of the transcript the session writes now.
    #[test]
    fn a_transcript_of_another_time_says_nothing() {
        let p = file("own", &[user(1, "Count the oars.")]);
        let written = written_ms(&p).unwrap();
        // What its hooks say, and the file Claude Code names for its process.
        let ask = |hooks: Option<(&PathBuf, u64)>, process: Option<&PathBuf>| {
            let t = json!({ "foreground": { "pid": 7 } });
            let of_process = |pid| process.filter(|_| pid == 7).cloned();
            in_transcripts(&may_write(&t, hooks.map(|(p, ms)| (p.clone(), ms)), of_process), "Close the gate.", 0)
        };
        assert_eq!(ask(Some((&p, written - 60_000)), None), Some(false), "written to since its last prompt");
        assert_eq!(ask(Some((&p, written + 60_000)), None), None, "its last prompt went somewhere else");
        assert_eq!(ask(Some((&p, 0)), None), None, "its hooks never spoke");
        assert_eq!(ask(None, None), None);
        let gone = p.with_file_name("gone.jsonl");
        assert_eq!(ask(Some((&gone, 1)), None), None);
        // A session without hooks, as a tower's: Claude Code names its file.
        assert_eq!(ask(None, Some(&p)), Some(false));
        assert_eq!(ask(Some((&PathBuf::new(), 0)), Some(&p)), Some(false));
        assert_eq!(ask(Some((&gone, written)), Some(&p)), Some(false), "the hooks' one isn't there");
        assert_eq!(ask(Some((&p, written + 60_000)), Some(&gone)), None, "the one it writes now can't be read");
        // There in either one of two is there.
        let other = file("own2", &[user(2, "Close the gate.")]);
        assert_eq!(ask(Some((&p, written)), Some(&other)), Some(true));
        assert_eq!(ask(Some((&other, 0)), Some(&p)), Some(true));
    }

    /// A session that is over is asked by what it left: gone, or finished and still listed. One
    /// Herdr says nothing of, another program, another machine's: as ever.
    #[test]
    fn a_session_that_is_over_is_read_as_it_left_its_transcript() {
        let gone = |_: &str| hc::Lookup::Gone;
        let finished = |_: &str| hc::Lookup::Found(json!({ "address": "t0", "state": "finished", "status": null }));
        let silent = |_: &str| hc::Lookup::Unreachable("no answer".into());
        let other = |_: &str| hc::Lookup::Found(json!({ "address": "t0", "state": "live", "status": { "state": "idle", "app": "codex" } }));
        let p = file("over", &[user(1, "Close the gate.")]);
        let (own, not_sure) = ([Place::of(&p, true)], [Place::of(&p, false)]);
        let looks: [&dyn Fn(&str) -> hc::Lookup; 2] = [&gone, &finished];
        for look in looks {
            let ask = |text: &str, from: &[Place]| behind_by(look, "t0", text, from).unwrap();
            assert_eq!(ask("Close the gate.", &own), Some(false), "said before it was typed");
            assert_eq!(ask("Close the gate.", &not_sure), None, "it may have written another one");
            assert_eq!(ask("Close the gate.", &[]), None);
            assert_eq!(ask("Hang it up like in /tmp/pier.png", &own), None, "written down in other words");
            assert_eq!((ask("/clear", &own), left_behind("/clear", &own)), (None, None));
            assert_eq!(ask("Close the gate.", &[Place { path: p.with_file_name("cleaned-up.jsonl"), len: 0, its_own: true }]), None);
        }
        add(&p, &[user(9, "Close the gate.")]);
        for look in looks {
            assert_eq!((behind_by(look, "t0", "Close the gate.", &own), behind_by(look, "t0", "Close the gate.", &not_sure)), (Ok(Some(true)), Ok(Some(true))));
        }
        assert_eq!(behind_by(&silent, "t0", "Close the gate.", &own), Err(NoWord));
        assert_eq!(behind_by(&other, "t0", "Close the gate.", &own), Ok(None));
        assert_eq!(behind_by(&|_| unreachable!(), "boathouse/t0", "Close the gate.", &own), Ok(None));
        // One noted before it was said whose it is: nobody can tell of it.
        assert!(!serde_json::from_value::<Place>(json!({ "path": p, "len": 3 })).unwrap().its_own);
    }

    /// What a person typed there is told from what the tower typed, another
    /// session wrote, or Claude Code itself.
    #[test]
    fn what_the_user_typed_there_is_told_from_everything_else() {
        let answer = "Yes, sort the boats by name, and the small ones first.";
        let by = |kind: &str, s: u64, text: &str| {
            let mut v = user(s, text);
            v["origin"] = json!({ "kind": kind });
            v
        };
        let waits = |s: u64, text: &str| json!({ "type": "queue-operation", "operation": "enqueue", "timestamp": at(s), "content": text });
        let read = |kind: &str, s: u64, text: &str| json!({ "type": "attachment", "timestamp": at(s), "attachment": { "type": "queued_command", "prompt": text, "origin": { "kind": kind } } });
        let mut meta = by("human", 20, "Caveat: what follows was run by the user.");
        meta["isMeta"] = true.into();
        let mut queued = by("human", 21, "Paint the pier.");
        queued["promptSource"] = "queued".into();
        let typed_by_the_tower = |said: &str| said == "Count the oars." || said == "/compact";
        let (behind, theirs) = (Some(Hand::Behind), Some(Hand::Theirs));
        for (n, (lines, hand)) in [
            (vec![by("human", 5, "Paint the pier.")], None),
            (vec![by("human", 20, "Count the oars."), read("human", 21, "Count the oars."), waits(22, "Count the oars.")], None),
            (vec![by("task-notification", 20, "<task-notification>the list is ready"), waits(21, "<task-notification>the list is ready")], None),
            (vec![by("peer", 20, "Where are the oars?"), read("peer", 21, "Where are the oars?"), waits(22, "<cross-session-message from=\"t9\">Where?</cross-session-message>"), waits(23, "<agent-message from=\"a1\">Done.</agent-message>")], None),
            // (A summary, a caveat, a tool's result: no word on whose it is, or nobody's.)
            (vec![user(20, "This session continues an earlier one."), meta], None),
            (vec![user(20, "<command-name>/compact</command-name>")], None),
            (vec![by("task-notification", 20, "<task-notification>"), by("human", 21, "Paint the pier.")], theirs),
            (vec![user(20, "<command-name>/clear</command-name>\n<command-message>clear</command-message>")], theirs),
            // One that still waits may be a schedule of the session's own; a person's once it is taken.
            (vec![waits(20, "Paint the pier.")], None),
            (vec![waits(20, "Paint the pier."), read("human", 21, "Paint the pier.")], theirs),
            (vec![waits(20, "Paint the pier."), queued.clone()], theirs),
            // Taken from there, and noted as another session's.
            (vec![waits(20, "Where are the oars?"), read("peer", 21, "Where are the oars?")], None),
            // It waited there since before the answer was typed: whose it is can't be told.
            (vec![waits(5, "Paint the pier."), read("human", 21, "Paint the pier.")], None),
            (vec![waits(5, "Paint the pier."), queued], None),
            // From before this run of the tower's: it may have typed that one.
            (vec![by("human", 12, "Paint the pier.")], None),
            // The answer went in behind what stood in the input box, or waits there with it.
            (vec![by("human", 20, &format!("And the oars. {answer}"))], behind),
            (vec![by("human", 12, &format!("And the oars{answer}"))], behind),
            (vec![waits(20, &format!("x{answer}"))], behind),
            // Not at its end: the user's own words.
            (vec![by("human", 20, &format!("{answer} And the oars."))], theirs),
            (vec![waits(20, &format!("<agent-message from=\"a1\">They said: {answer}"))], None),
        ]
        .into_iter()
        .enumerate()
        {
            // (What stood there before the answer was typed isn't looked at.)
            let old: Vec<Value> = lines.iter().filter(|l| time(l) < ms(10)).cloned().collect();
            let p = file(&format!("hand{n}"), &old);
            let from = [ended(&p)];
            add(&p, &lines[old.len()..]);
            assert_eq!(typed_there(answer, &from, ms(15), &typed_by_the_tower), hand, "{n}");
        }
        // A short answer behind half a line, or behind one sign; in the middle of a longer message it isn't one.
        assert!(ends_with("and the oarsYes", "Yes") && ends_with(".Yes", "Yes") && ends_with("Yes", "Yes"));
        assert!(!ends_with("Paint it. Yes, but only the first.", "Yes") && !ends_with("Oh yes", "Yes") && !ends_with("Well.", ""));
        // One word that only ends another one, or a number, is no answer. More than one is.
        for (said, text) in [("Paint boat 31", "1"), ("Look at #1", "1"), ("Lead them to the casino", "no"), ("Open your eyes", "yes")] {
            assert!(!ends_with(said, text), "{said:?} {text:?}");
        }
        for (said, text) in [("Paint boat 3, 1", "1"), ("Paint the pier. no", "no"), ("and the oarsyes please", "yes please"), ("1", "1")] {
            assert!(ends_with(said, text), "{said:?} {text:?}");
        }
        // So such a line is the user's own, also when the answer went in right behind half a word: they
        // hear of it, and nothing is typed again. While it waits, nobody can tell whose it is.
        for (n, (line, hand)) in [(by("human", 20, "Fix #31"), theirs), (by("human", 20, "and the oars1"), theirs), (waits(20, "and the oars1"), None), (by("human", 20, "and the oars 1"), behind)].into_iter().enumerate() {
            let p = file(&format!("short{n}"), &[]);
            let from = [ended(&p)];
            add(&p, &[line]);
            assert_eq!(typed_there("1", &from, ms(15), &typed_by_the_tower), hand, "{n}");
        }
    }

    /// What Claude Code writes down in other words isn't "not there": nobody
    /// can tell. When it stands there as typed, it is there.
    #[test]
    fn a_text_written_down_in_other_words_may_be_there() {
        let p = file("words", &[user(1, "[Image #1] Which boat is this?"), user(2, "Paint the T\u{fc}r."), user(3, "Draw it like \u{2600}\u{fe0f}"), user(4, "It says <\\pasted_content id=\"7\">x<\\/pasted_content> there"), user(5, "Paint the boatshed.")]);
        let ask = |text: &str| in_transcripts(&[(p.clone(), true)], text, 0);
        for text in [
            "Which boat is this?\n/tmp/shed/boat.png",
            "  \"/tmp/shed/The old boat.JPG\"  \nWhich boat is this?",
            "/tmp/shed/boat.webp /tmp/shed/oars.txt",
            "/tmp/shed/boat.gif '/tmp/shed/oars.txt'",
            "Paint the Tu\u{308}ren.",
            "Paint\u{200b} the shed.",
            "Paint the boat\u{ad}house.",
            "\u{feff}Paint the shed.",
        ] {
            assert_eq!(ask(text), None, "{text:?}");
        }
        for text in ["Is /tmp/shed/boat.png the old one?", "Save it as boat.png, then stop.", "Paint the \u{fc}ber boat.", "Look at /tmp/shed/oars.txt"] {
            assert_eq!(ask(text), Some(false), "{text:?}");
        }
        for text in ["Draw it like \u{2600}\u{fe0f}", "Paint the Tu\u{308}r.", "Paint the boat\u{ad}shed.\u{200b}", "It says <pasted_content id=\"7\">x</pasted_content> there"] {
            assert_eq!(ask(text), Some(true), "{text:?}");
        }
    }

    /// A line from before it stands behind the message, far from it: it is found all the same.
    #[test]
    fn a_message_is_found_behind_lines_out_of_order() {
        let mut lines: Vec<Value> = (0..70).map(long).collect();
        lines.push(user(200, "Close the gate."));
        lines.extend((0..15).map(|i| long(if i == 9 { 150 } else { 210 + i })));
        let p = file("order", &lines);
        assert_eq!(since(&p, ms(190)).unwrap(), ["Close the gate."]);
        assert_eq!(in_transcripts(&[(p, true)], "Close the gate.", ms(200)), Some(true));
    }

    /// An answer is looked for behind where its transcript ended, however much
    /// follows it and whatever its lines say of their time. In another
    /// transcript, or one that is shorter by now, nobody can tell.
    #[test]
    fn an_answer_is_looked_for_behind_where_its_transcript_ended() {
        let p = file("behind", &[user(1, "Close the gate."), long(2)]);
        let from = [ended(&p)];
        let ask = |paths: &[(&PathBuf, bool)]| behind(&paths.iter().map(|(p, own)| ((*p).clone(), *own)).collect::<Vec<_>>(), "Close the gate.", &from);
        assert_eq!(ask(&[(&p, true)]), Some(false), "said before, not since");
        add(&p, &[long(50)]);
        assert_eq!(ask(&[(&p, true)]), Some(false));
        assert_eq!(ask(&[(&p, false)]), None, "it may write another");
        // Another one by now (cleared, moved to another account), whatever it says: also when the old one is there still.
        let other = file("behind2", &[user(1, "Close the gate."), user(60, "Hello.")]);
        assert_eq!(ask(&[(&other, true)]), None);
        assert_eq!(ask(&[(&other, true), (&p, true)]), None);
        // There, 300 KB back, and an older line behind it.
        add(&p, &[user(60, "Close the gate.")]);
        add(&p, &(0..15).map(|i| long(if i == 9 { 3 } else { 61 + i })).collect::<Vec<_>>());
        assert_eq!(ask(&[(&p, true)]), Some(true));
        assert_eq!(ask(&[(&other, true), (&p, false)]), Some(true), "it arrived before the session went on elsewhere");
        // Claude Code writes the path of a picture down in other words.
        assert_eq!(behind(&[(p.clone(), true)], "Hang it like /tmp/gate.png", &from), None);
        std::fs::write(&p, "").unwrap();
        assert_eq!(ask(&[(&p, true)]), None);
        assert_eq!(behind(&[(p, true)], "Close the gate.", &[]), None);
    }

    /// Only the end is read, as far back as the message was typed.
    #[test]
    fn a_long_transcript_is_read_from_its_end() {
        let mut lines = vec![user(1, "Count the oars.")];
        lines.extend((0..90).map(|i| json!({ "type": "assistant", "timestamp": at(100 + i), "message": { "content": "x".repeat(20_000) } })));
        lines.push(user(300, "Close the gate."));
        let p = file("long", &lines);
        assert_eq!(since(&p, ms(200)).unwrap(), ["Close the gate."]);
        assert_eq!(since(&p, ms(0)).unwrap(), ["Count the oars.", "Close the gate."]);
    }

    /// It is asked again until it says yes; "can't tell" isn't waited for.
    #[test]
    fn it_waits_for_a_yes_only() {
        let n = std::cell::Cell::new(0);
        let third = || {
            n.set(n.get() + 1);
            Some(n.get() == 3)
        };
        assert_eq!((wait(third, Duration::from_secs(5)), n.get()), (Some(true), 3));
        let none = || {
            n.set(n.get() + 1);
            None
        };
        assert_eq!((wait(none, Duration::from_secs(5)), n.get()), (None, 4));
        assert_eq!(wait(|| Some(false), Duration::from_millis(10)), Some(false));
    }
}
