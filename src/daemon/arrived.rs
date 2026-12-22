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

use serde_json::Value;

use super::typed::words;
use crate::hc;

/// How long a message may take into the transcript (a moment; more on a busy Mac).
pub const WITHIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 8 });
/// The same, when Herdr waited for its turn already and saw none start.
pub const WITHIN_NOT_STARTED: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 2 });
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
    if address.contains('/') || text.trim_start().starts_with(['/', '!', '#']) {
        return None;
    }
    let t = hc::get(address)?;
    if hc::agent_app(&t).as_deref() != Some("claude-code") {
        return None;
    }
    let hooks = super::sessions::registry().get(address);
    let prompt_ms = hooks.as_ref().map(|h| h.prompt_ms).unwrap_or(0);
    let mut paths: Vec<PathBuf> = hooks.map(|h| PathBuf::from(h.transcript)).filter(|p| !p.as_os_str().is_empty()).into_iter().collect();
    if let Some(p) = t["foreground"]["pid"].as_u64().and_then(|pid| crate::questions::transcript_path_of(pid as u32))
        && !paths.contains(&p)
    {
        paths.push(p);
    }
    in_transcripts(&paths, text, since_ms, prompt_ms)
}

/// `arrived`, in the transcripts it may write. In one of them is enough. Not
/// there only when one of them is its own now: written to since its last
/// prompt (`prompt_ms`, as its hooks said; 0: they never did).
fn in_transcripts(paths: &[PathBuf], text: &str, since_ms: u64, prompt_ms: u64) -> Option<bool> {
    let mut own = false;
    for p in paths {
        let Ok(said) = since(p, since_ms.saturating_sub(SLACK_MS)) else { continue };
        if said.iter().any(|s| same(text, s)) {
            return Some(true);
        }
        own |= prompt_ms > 0 && written_ms(p).is_some_and(|m| m + SLACK_MS >= prompt_ms);
    }
    own.then_some(false)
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

/// The messages that came in since `since_ms`, from the end of the
/// transcript at `path`: as much of it is read as reaches back that far.
fn since(path: &Path, since_ms: u64) -> std::io::Result<Vec<String>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut take = 256 * 1024;
    loop {
        let from = len.saturating_sub(take);
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = vec![];
        f.by_ref().take(len - from).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        // (The first line may be cut, unless it is the file's own first.)
        let whole = if from == 0 { &*text } else { text.split_once('\n').map(|(_, rest)| rest).unwrap_or("") };
        let lines: Vec<Value> = whole.lines().filter(|l| l.contains("\"timestamp\"")).filter_map(|l| serde_json::from_str(l).ok()).collect();
        let at = |v: &Value| v["timestamp"].as_str().and_then(crate::releases::ms_of_iso).unwrap_or(0);
        if from == 0 || lines.iter().any(|v| (1..since_ms).contains(&at(v))) {
            return Ok(lines.iter().filter(|v| at(v) >= since_ms).flat_map(messages).collect());
        }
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
        let found = |text: &str, since_s: u64| in_transcripts(std::slice::from_ref(&p), text, ms(since_s), 1).unwrap();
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

    /// It says "not there" only of the transcript the session writes now.
    #[test]
    fn a_transcript_of_another_time_says_nothing() {
        let p = file("own", &[user(1, "Count the oars.")]);
        let written = written_ms(&p).unwrap();
        let ask = |paths: &[PathBuf], prompt_ms| in_transcripts(paths, "Close the gate.", 0, prompt_ms);
        assert_eq!(ask(std::slice::from_ref(&p), written - 60_000), Some(false), "written to since its last prompt");
        assert_eq!(ask(std::slice::from_ref(&p), written + 60_000), None, "its last prompt went somewhere else");
        assert_eq!(ask(std::slice::from_ref(&p), 0), None, "its hooks never spoke");
        assert_eq!(ask(&[], 1), None);
        assert_eq!(ask(&[p.with_file_name("gone.jsonl")], 1), None);
        // There in either one of two is there.
        let other = file("own2", &[user(2, "Close the gate.")]);
        assert_eq!(ask(&[p, other], written + 60_000), Some(true));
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
