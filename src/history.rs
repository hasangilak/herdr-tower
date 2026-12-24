//! The tower's history: everything said to and by it, every alert, and the
//! jobs it hands out, kept in `~/.local/share/herder-tower/history.jsonl`
//! (one JSON object a line, only ever appended to). The daemon, the brain's
//! hooks and `tower job` / `tower summary` / `tower log` write it; the orb's
//! panel shows it.
//!
//! A job is a piece of work the brain handed to a session: `tower watch`
//! starts one, the watch firing (or `tower job done`) ends it. Its events
//! share a `job` id; the latest one says where it stands.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config;
use crate::hc;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Entry {
    /// Unix milliseconds.
    pub at: u64,
    /// `request` (the user, spoken or typed), `answer` (the brain),
    /// `watch` (a watched session reporting back), `alert`, `job`,
    /// `summary` (of a session), `note` (a line of activity, or what the
    /// brain wrote on a note turn at a quiet level), `peer` (one session's
    /// message to another), `raised` (a decision put to the user), `receipt`
    /// (the one line for a finished request), `space` (a space went quiet,
    /// is ready to close, or was closed: `status`, and for a close its
    /// report), `act` (what the tower opened for a request, and its undo),
    /// `creation` (a message of the conversation that made a space, in the
    /// full window's New space, kept as that space's once it launched:
    /// `status` is who said it, `you`, `tower` or `planner`; always
    /// `record`), `reply` (a session's last words at the end of a turn
    /// that a message of the user's or the tower's started: `reply_to`
    /// names that message), `unanswered` (no answer will come to the
    /// request `reply_to` names: `status` says why, `empty`, `failed` or
    /// `taken-back`), and others (`queue`, `screenshot`, `pr`,
    /// `behavior`, `introduce`, `answered`, `restart`: a session restarted on
    /// a Claude Code update, or not: `status` is `restarted`, `refused` or
    /// `failed`; always `record`).
    pub kind: String,
    /// The session's address (`t3`, `vps/t2`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Its name, as Herdr shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The Herdr space it is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// The Claude account the session runs under (a name from the
    /// claude-accounts mod, `cca`). Absent for Codex, other machines, or
    /// when it can't be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// For jobs: `working`, `done`, `blocked`, `error`, `exited`, `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub text: String,
    /// Files the user attached.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// News from a space that wasn't in focus, kept instead of spoken (see `spaces`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// `screenshot`: its id (the stored file's name), for `GET /v1/screenshots/<id>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `screenshot`: what it shows, in the session's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// `screenshot`: the tower's own copy (absolute, under attachments/screenshots).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `answer`: the screenshots the brain attached to it (ids), from its
    /// `[shot:<id>]` / `[shots:<session>]` markers, which `text` no longer has.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<String>,
    /// `request`: where it came from: `mac` (typed in the panel or `tower
    /// ask`), `voice` (the Mac's microphone) or `phone:<device id>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `behavior`: what changed, line by line (`+ `, `- `, `  `).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Written down, not told (see `tell`): not a chat message, never spoken.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub record: bool,
    /// `peer`: the session that wrote it (`session` is the one it is for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `peer`: the sender's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    /// `raised`: the kind of decision (merge, deploy, delete, money, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// `raised`: the choices offered, as the brain gave them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<serde_json::Value>,
    /// `receipt`: the request (its agenda's id) it closes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agenda: Option<String>,
    /// `act`: what the tower opened (`crate::acts`): `{kind, by, assumed,
    /// sessions, request_at}`. Its `id` is the act's, its `status` `done`
    /// or `undone`, its `text` the line the reply shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act: Option<serde_json::Value>,
    /// `answer`, `reply`: the message it answers, by its `at`: the user's
    /// request a brain's turn began with (`request_for_prompt`), or what a
    /// session was given that started its turn (`message_for_turn`);
    /// `unanswered`: the request no answer will come to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    /// When what it records began (a `bgjob`: the background job's start).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

pub fn path() -> PathBuf {
    // Tests keep theirs in a temporary folder: never the user's, which each job they give the
    // history's thread (`later`) read whole, and could have written to.
    if cfg!(test) {
        static FRESH: std::sync::Once = std::sync::Once::new();
        let path = std::env::temp_dir().join(format!("herder-tower-test-{}", std::process::id())).join("history.jsonl");
        // (One left by an earlier run that had this process id is no history of this one's.)
        FRESH.call_once(|| drop(std::fs::remove_file(&path)));
        return path;
    }
    config::data_dir().join("history.jsonl")
}

/// Where attached files are kept, so they outlive the place they came from.
pub fn attachments_dir() -> PathBuf {
    config::data_dir().join("attachments")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Adds an entry. Never fails the caller: history is a record, not a duty.
pub fn append(mut e: Entry) {
    if e.at == 0 {
        e.at = now_ms();
    }
    let Ok(line) = serde_json::to_string(&e) else { return };
    let path = path();
    let _ = path.parent().map(std::fs::create_dir_all);
    let _ = crate::save::line(path, &line);
}

/// An entry about a session, with its name and space filled in from Herdr.
pub fn about(kind: &str, session: &str, text: &str) -> Entry {
    let mut e = Entry { kind: kind.into(), session: Some(session.into()), text: text.into(), ..Default::default() };
    if let Some(t) = hc::get(session) {
        e.name = t["name"].as_str().filter(|n| !n.is_empty()).map(String::from).or_else(|| Some(hc::spoken_name(&t)));
        // `where` reads "<space> / <tab>" (the planner is in none: `spaces::space_of`).
        e.space = crate::spaces::space_of(&t);
        if let Some(a) = t["address"].as_str() {
            e.session = Some(a.into());
        }
        e.account = crate::accounts::of_terminal(&t);
    }
    e
}

/// Runs `f` on the history's own thread: the daemon's threads never wait
/// for history (filling in a session's name asks herdr-core), and entries
/// go in the order they came (one writer, one at a time).
pub fn later(f: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static WRITER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
    let tx = WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().name("history".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        std::sync::Mutex::new(tx)
    });
    let sent = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Box::new(f));
    if let Err(e) = sent {
        // The writer is gone (it can't be, short of a panic): run it here.
        (e.0)();
    }
}

/// The history past `max_bytes` is compacted: the whole file is kept aside
/// (`history-<ms>.jsonl`), and the live one keeps the last `keep` entries
/// plus every entry of a job still open. Returns how many entries went.
pub fn compact(path: &std::path::Path, max_bytes: u64, keep: usize) -> std::io::Result<usize> {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) <= max_bytes {
        return Ok(0);
    }
    let text = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let entries: Vec<Option<Entry>> = lines.iter().map(|l| serde_json::from_str(l).ok()).collect();
    let all: Vec<Entry> = entries.iter().flatten().cloned().collect();
    let open: std::collections::HashSet<String> = jobs(&all).into_iter().filter(|j| j.open()).map(|j| j.id).collect();
    let from = lines.len().saturating_sub(keep);
    let kept: Vec<&str> = lines
        .iter()
        .zip(&entries)
        .enumerate()
        .filter(|(i, (_, e))| *i >= from || e.as_ref().and_then(|e| e.job.as_ref()).is_some_and(|j| open.contains(j)))
        .map(|(_, (l, _))| *l)
        .collect();
    let aside = path.with_file_name(format!("history-{}.jsonl", now_ms()));
    std::fs::copy(path, &aside)?;
    let tmp = path.with_extension(format!("jsonl.{}.tmp", std::process::id()));
    std::fs::write(&tmp, kept.join("\n") + "\n")?;
    std::fs::rename(&tmp, path)?;
    Ok(lines.len() - kept.len())
}

pub fn record(kind: &str, text: &str) {
    append(Entry { kind: kind.into(), text: text.into(), ..Default::default() });
}

/// What a brain said (its Stop hook): the text without its screenshot
/// markers, and the screenshots they name. `space`: a space's own brain's
/// words are that space's (None: the main brain's).
pub fn record_said(kind: &str, text: &str, space: Option<String>, reply_to: Option<u64>) {
    let (clean, refs) = crate::text::shot_refs(text);
    if refs.is_empty() {
        return append(Entry { kind: kind.into(), text: text.into(), space, reply_to, ..Default::default() });
    }
    let shots = resolve_shots(&refs, &load());
    if clean.trim().is_empty() && shots.is_empty() {
        return;
    }
    append(Entry { kind: kind.into(), text: clean, shots, space, reply_to, ..Default::default() });
}

/// The history's last `max_bytes` (whole lines): enough to find what a
/// turn that ends now was given, without reading it all.
pub fn load_tail(max_bytes: u64) -> Vec<Entry> {
    tail_of(&path(), max_bytes)
}

/// `load_tail`, of the history in `path`.
fn tail_of(path: &std::path::Path, max_bytes: u64) -> Vec<Entry> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return vec![];
    }
    // (Bytes: the cut can fall inside a letter that has several.)
    let mut buf = vec![];
    if f.read_to_end(&mut buf).is_err() {
        return vec![];
    }
    // A line cut at the start is left out.
    let from = if start > 0 { buf.iter().position(|b| *b == b'\n').map_or(buf.len(), |i| i + 1) } else { 0 };
    String::from_utf8_lossy(&buf[from..]).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Words compared loosely: case, punctuation and spacing aside.
fn loose(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

/// The user's request a brain's turn began with (`prompt`, as its
/// transcript has it: `[voice] <their words> <what the radar adds>`), by
/// its `at`: the latest request of theirs to that brain (`space`: a
/// space's own, None: the main one) whose words begin the prompt. None
/// for a turn that began with anything else (a note, a watch, a question).
pub fn request_for_prompt(entries: &[Entry], prompt: &str, space: Option<&str>) -> Option<u64> {
    let asked = loose(prompt.trim().strip_prefix("[voice]")?);
    entries
        .iter()
        .rev()
        .filter(|e| e.kind == "request" && e.space.as_deref() == space)
        .filter(|e| !e.source.as_deref().is_some_and(|s| s.starts_with("terminal:") || s.starts_with("answer:")))
        .find(|e| {
            let words = loose(&e.text);
            !words.is_empty() && asked.starts_with(&words)
        })
        .map(|e| e.at)
}

/// What a session was given that started the turn ending now (`prompt`,
/// which came at `prompt_ms`), by its `at`: what the user typed in its
/// terminal, their answer on its card, or what the tower queued for it.
/// The latest such message for that session, from the 30 minutes before
/// the prompt, whose words are the prompt's (one contains the other). For
/// a message the tower queued, the first line of it (`queued`), as the
/// conversation shows it. None: the turn began with something else (a
/// message from another session, a note, an introduction).
pub fn message_for_turn(entries: &[Entry], session: &str, prompt: &str, prompt_ms: u64) -> Option<u64> {
    let p = loose(prompt);
    if p.is_empty() {
        return None;
    }
    let close = |e: &Entry| e.session.as_deref() == Some(session) && e.at <= prompt_ms + 10_000 && prompt_ms.saturating_sub(e.at) < 30 * 60_000;
    let words_of = |e: &Entry| -> Option<String> {
        let source = e.source.as_deref().unwrap_or("");
        match (e.kind.as_str(), e.status.as_deref()) {
            ("request", _) if source.starts_with("terminal:") || source.starts_with("answer:") => Some(e.text.clone()),
            ("queue", Some("queued" | "delivered" | "sent")) => Some(e.text.split_once(": ").map(|(_, m)| m.to_string()).unwrap_or_else(|| e.text.clone())),
            _ => None,
        }
    };
    let same = |w: &str| {
        let w = loose(w);
        !w.is_empty() && (p.contains(&w) || w.contains(&p))
    };
    let hit = entries.iter().rev().filter(|e| close(e)).find(|e| words_of(e).is_some_and(|w| same(&w)))?;
    if hit.kind != "queue" {
        return Some(hit.at);
    }
    // The tower's message: its first line (queued), as its row has it.
    let text = words_of(hit).unwrap_or_default();
    entries.iter().filter(|e| close(e) && e.kind == "queue" && e.at <= hit.at && words_of(e).as_deref() == Some(text.as_str())).map(|e| e.at).min()
}

/// How many screenshots one message carries.
pub const SHOTS_PER_MESSAGE: usize = 4;
/// Screenshots a session sent this close together came in one go.
const ONE_GO_MS: u64 = 2 * 60 * 1000;

/// The screenshot ids the markers name, in order, each once, at most
/// `SHOTS_PER_MESSAGE`: `[shot:<id>]` if there is one; `[shots:<session>]`
/// the latest ones the session (address or name) sent in one go.
pub fn resolve_shots(refs: &[crate::text::ShotRef], entries: &[Entry]) -> Vec<String> {
    use crate::text::ShotRef;
    let shots: Vec<&Entry> = entries.iter().filter(|e| e.kind == "screenshot" && e.id.is_some()).collect();
    let mut out: Vec<String> = vec![];
    for r in refs {
        let ids: Vec<String> = match r {
            ShotRef::Id(id) => shots.iter().filter(|e| e.id.as_deref() == Some(id)).map(|_| id.clone()).take(1).collect(),
            ShotRef::Session(who) => {
                let of = |e: &&&Entry| {
                    e.session.as_deref() == Some(who.as_str()) || e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(who))
                };
                let latest = shots.iter().filter(of).map(|e| e.at).max().unwrap_or(0);
                shots.iter().filter(of).filter(|e| e.at + ONE_GO_MS >= latest).filter_map(|e| e.id.clone()).collect()
            }
        };
        for id in ids {
            if !out.contains(&id) && out.len() < SHOTS_PER_MESSAGE {
                out.push(id);
            }
        }
    }
    out
}

pub fn record_session(kind: &str, session: &str, text: &str, status: Option<&str>) {
    record_session_as(kind, session, text, status, false);
}

/// `record_session`; `record`: written down only, not a chat message (see `tell`).
pub fn record_session_as(kind: &str, session: &str, text: &str, status: Option<&str>, record: bool) {
    let mut e = about(kind, session, text);
    e.status = status.map(String::from);
    e.record = record;
    append(e);
}

/// What a brain wrote on a note turn at a quiet level: kept as a `note`
/// about the session the note was about (None: no one session), without its
/// screenshot markers. By a space's own brain (`space`), a note about no
/// one session, or one whose space Herdr doesn't say, is that space's.
pub fn record_note(session: Option<&str>, text: &str, space: Option<String>) {
    let (clean, _) = crate::text::shot_refs(text);
    if clean.trim().is_empty() {
        return;
    }
    let mut e = match session {
        Some(t) => about("note", t, &clean),
        None => Entry { kind: "note".into(), text: clean, ..Default::default() },
    };
    e.space = e.space.filter(|s| !s.is_empty()).or(space);
    e.record = true;
    append(e);
}

/// An entry about a space (and, when given, one of its sessions).
pub fn record_space(kind: &str, space: &str, session: Option<&str>, text: &str) {
    let mut e = match session {
        Some(t) => about(kind, t, text),
        None => Entry { kind: kind.into(), text: text.into(), ..Default::default() },
    };
    e.space = Some(space.into());
    append(e);
}

/// What the user asked. A message typed in the orb's panel may end with the
/// files attached to it (see `compose`). What was asked of a space's own
/// brain (`space`) is that space's request, answered there.
pub fn record_request(message: &str, source: &str, space: Option<String>) {
    let (text, attachments) = split(message);
    let source = (!source.is_empty()).then(|| source.to_string());
    append(Entry { kind: "request".into(), text, attachments, source, space, ..Default::default() });
}

/// No answer will come to the request at `reply_to`: the brain's turn
/// ended without one (`why`: `empty`), it failed (`failed`, `text` says
/// how), or the user took the request back (`taken-back`). The chat says
/// so on the question instead of waiting.
pub fn record_unanswered(reply_to: u64, why: &str, text: &str, space: Option<String>) {
    append(Entry { kind: "unanswered".into(), status: Some(why.into()), text: text.into(), reply_to: Some(reply_to), space, record: true, ..Default::default() });
}

/// The record that no answer will come to the request at `at`, if any.
pub fn unanswered_of(entries: &[Entry], at: u64) -> Option<&Entry> {
    entries.iter().rev().find(|e| e.kind == "unanswered" && e.reply_to == Some(at))
}

/// A job starts: the brain handed `session` this work. Returns its id.
pub fn job_start(session: &str, title: &str) -> String {
    job_start_on(session, title, None)
}

/// `job_start` for a session started on a known Claude account (`tower start`):
/// recorded as given, since claude may not be running yet to ask.
pub fn job_start_on(session: &str, title: &str, account: Option<String>) -> String {
    let mut e = about("job", session, title);
    if account.is_some() {
        e.account = account;
    }
    let id = format!("{}-{}", e.session.as_deref().unwrap_or(session).replace('/', "_"), now_ms());
    e.job = Some(id.clone());
    e.status = Some("working".into());
    append(e);
    id
}

/// Where a job stands. In the history it is its word (`working`,
/// `blocked`, `done`, `failed`, `error`, `exited`); older words fold in
/// (`idle` was recorded for a finish, `gone` for an end), and a word this
/// version doesn't know is kept, as a finished job. See docs/state-machines.md, section 4.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum JobState {
    #[default]
    Working,
    /// Waiting on a person (a question, a permission, a first-run trust).
    Blocked,
    Done,
    /// Recorded by hand: it didn't work out.
    Failed,
    /// The session hit an error.
    Error,
    /// The session ended.
    Exited,
    Other(String),
}

impl JobState {
    pub fn parse(s: &str) -> JobState {
        match s {
            "working" => JobState::Working,
            "blocked" => JobState::Blocked,
            "done" | "idle" => JobState::Done,
            "failed" => JobState::Failed,
            "error" => JobState::Error,
            "exited" | "gone" => JobState::Exited,
            other => JobState::Other(other.to_string()),
        }
    }

    pub fn word(&self) -> &str {
        match self {
            JobState::Working => "working",
            JobState::Blocked => "blocked",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Error => "error",
            JobState::Exited => "exited",
            JobState::Other(s) => s,
        }
    }

    pub fn open(&self) -> bool {
        matches!(self, JobState::Working | JobState::Blocked)
    }

    /// What a session doing `status` means for its job (`live`: its
    /// program still runs). None: nothing to say (no status yet, out of reach).
    pub fn of_session(status: &hc::SessionStatus, live: bool) -> Option<JobState> {
        use hc::SessionStatus as S;
        if !live {
            return Some(JobState::Exited);
        }
        match status {
            S::Working => Some(JobState::Working),
            S::Blocked => Some(JobState::Blocked),
            S::Idle | S::Done => Some(JobState::Done),
            S::Error => Some(JobState::Error),
            S::Exited | S::Gone => Some(JobState::Exited),
            S::Starting | S::Unreachable | S::Other(_) => None,
        }
    }

    /// Where `ev` takes a job in this state: by hand anywhere; from what the
    /// session does only while the job is open, and only to somewhere else.
    pub fn next(&self, ev: &JobEv) -> Result<JobState, JobRefused> {
        match ev {
            JobEv::ByHand(to) => Ok(to.clone()),
            JobEv::Session(_) if !self.open() => Err(JobRefused::Over),
            JobEv::Session(to) if to == self => Err(JobRefused::Same),
            JobEv::Session(to) => Ok(to.clone()),
        }
    }
}

impl std::fmt::Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

/// What moves a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEv {
    /// The brain (or the user) says so: `tower job done|failed|update`.
    ByHand(JobState),
    /// Its session did something (the radar saw it, a watch fired, the start's reconcile).
    Session(JobState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobRefused {
    /// The job is over: what the session does next is another job's.
    Over,
    /// It is there already.
    Same,
}

/// Where a session's latest job stands now, by hand (`tower job done`,
/// `failed`, `update`), with what happened. Starts a job if the session has none.
pub fn job_update(session: &str, status: JobState, text: &str) {
    let jobs = jobs(&load());
    let mut e = about("job", session, text);
    let addr = e.session.clone().unwrap_or_else(|| session.into());
    let job = jobs.iter().filter(|j| j.session == addr).max_by_key(|j| (j.open(), j.started));
    e.job = Some(match job {
        Some(j) => j.id.clone(),
        None => format!("{}-{}", addr.replace('/', "_"), now_ms()),
    });
    // By hand, any job may go anywhere (the table never refuses it).
    let next = job.map(|j| j.status.clone()).unwrap_or_default().next(&JobEv::ByHand(status.clone())).unwrap_or(status);
    e.status = Some(next.word().to_string());
    // A finish is written down, not told, unless the tower tells everything.
    e.record = crate::tell::for_record(crate::tell::level(), next.word());
    append(e);
}

/// The entry that moves `session`'s open job to `to` because of what the
/// session did, if it moves (see `JobState::next`): none for a session
/// with no open job, or a job there already.
pub fn follow(jobs: &[Job], session: &str, to: &JobState, text: &str) -> Option<Entry> {
    let job = jobs.iter().filter(|j| j.session == session && j.open()).max_by_key(|j| j.started)?;
    let next = job.status.next(&JobEv::Session(to.clone())).ok()?;
    Some(Entry { kind: "job".into(), session: Some(session.into()), job: Some(job.id.clone()), status: Some(next.word().into()), text: text.into(), ..Default::default() })
}

/// A session's job follows what the session does (the radar sees it): back
/// to working after a question, done when it stops, exited when it ends.
/// Nothing for a session without an open job.
/// `session` is its address as Herdr gives it (Herdr is asked about it only
/// when a job moves).
pub fn job_follow(session: &str, to: JobState, text: &str) {
    let Some(f) = follow(&jobs(&load()), session, &to, text) else { return };
    let mut e = about("job", session, text);
    e.job = f.job;
    e.status = f.status;
    append(e);
}

/// A watched session stopped (`status`): ends its open job, or, when the
/// watch began before any job was recorded, records the job (titled with
/// what was asked) and its end.
pub fn job_watched(session: &str, status: JobState, asked: &str) {
    let addr = hc::get(session).and_then(|t| t["address"].as_str().map(String::from)).unwrap_or_else(|| session.into());
    if !jobs(&load()).iter().any(|j| j.session == addr && j.open()) {
        job_start(session, asked);
    }
    job_follow(&addr, status, "");
}

/// Every entry, oldest first. Lines that don't parse are skipped.
pub fn load() -> Vec<Entry> {
    load_from(&path())
}

/// `load`, of the history in `path`.
pub fn load_from(path: &std::path::Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else { return vec![] };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: String,
    pub session: String,
    pub name: String,
    pub space: String,
    /// The Claude account it ran on, when known.
    pub account: Option<String>,
    /// What was asked.
    pub title: String,
    pub status: JobState,
    /// The latest word on it (a watch report or `tower job done`).
    pub summary: String,
    pub started: u64,
    pub updated: u64,
}

impl Job {
    pub fn open(&self) -> bool {
        self.status.open()
    }
}

/// The jobs in `entries`, newest first.
pub fn jobs(entries: &[Entry]) -> Vec<Job> {
    let mut out: Vec<Job> = vec![];
    for e in entries.iter().filter(|e| e.kind == "job") {
        let Some(id) = &e.job else { continue };
        match out.iter_mut().find(|j| &j.id == id) {
            Some(j) => {
                if let Some(s) = &e.status {
                    j.status = JobState::parse(s);
                }
                if !e.text.is_empty() {
                    j.summary = e.text.clone();
                }
                if j.account.is_none() {
                    j.account = e.account.clone();
                }
                j.updated = e.at;
            }
            None => out.push(Job {
                id: id.clone(),
                session: e.session.clone().unwrap_or_default(),
                name: e.name.clone().unwrap_or_default(),
                space: e.space.clone().unwrap_or_default(),
                account: e.account.clone(),
                title: e.text.clone(),
                status: e.status.as_deref().map(JobState::parse).unwrap_or_default(),
                summary: String::new(),
                started: e.at,
                updated: e.at,
            }),
        }
    }
    out.sort_by_key(|j| std::cmp::Reverse(j.updated));
    out
}

impl Job {
    /// As `tower history --jobs` prints it when piped (and the phone API serves it).
    pub fn row(&self) -> serde_json::Value {
        serde_json::json!({
            "job": self.id, "session": self.session, "name": self.name, "space": self.space, "account": self.account,
            "status": self.status.word(), "asked": self.title, "summary": self.summary, "started_ms": self.started, "updated_ms": self.updated,
        })
    }
}

const ATTACHED: &str = " [attached: ";

/// One line for the brain: the message, then the files attached to it.
/// (One line, because `hc send` types it into the brain's prompt.)
pub fn compose(text: &str, attachments: &[String]) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if attachments.is_empty() { text } else { format!("{text}{ATTACHED}{}]", attachments.join(" | ")) }
}

/// `[Image #1] … [Image #n]` for the images the text doesn't already mark,
/// in front, as the panel puts a token where you attach (the Nth token is the Nth file).
pub fn with_image_markers(text: &str, n: usize) -> String {
    let missing: Vec<String> = (1..=n).map(|k| format!("[Image #{k}]")).filter(|m| !text.contains(m.as_str())).collect();
    let text = text.trim();
    match (missing.is_empty(), text.is_empty()) {
        (true, _) => text.to_string(),
        (false, true) => missing.join(" "),
        (false, false) => format!("{} {text}", missing.join(" ")),
    }
}

/// `compose` undone.
pub fn split(message: &str) -> (String, Vec<String>) {
    match message.rfind(ATTACHED) {
        Some(i) if message.ends_with(']') => {
            let files = &message[i + ATTACHED.len()..message.len() - 1];
            (message[..i].to_string(), files.split(" | ").map(String::from).filter(|f| !f.is_empty()).collect())
        }
        _ => (message.to_string(), vec![]),
    }
}

/// Copies a file the user attached into the tower's own folder (an APFS
/// clone, so even a big video costs nothing) and returns the copy's path;
/// the original's when copying fails.
pub fn keep_attachment(src: &std::path::Path) -> PathBuf {
    if src.starts_with(attachments_dir()) {
        return src.to_path_buf();
    }
    let dir = attachments_dir().join(now_ms().to_string());
    let name = src.file_name().map(|n| n.to_owned()).unwrap_or_else(|| "file".into());
    let dst = dir.join(name);
    if std::fs::create_dir_all(&dir).is_ok() && std::fs::copy(src, &dst).is_ok() { dst } else { src.to_path_buf() }
}

#[cfg(test)]
mod tests {
    use super::{message_for_turn, request_for_prompt};

    fn req(at: u64, text: &str, source: &str, space: Option<&str>, session: Option<&str>) -> super::Entry {
        super::Entry { at, kind: "request".into(), text: text.into(), source: Some(source.into()), space: space.map(String::from), session: session.map(String::from), ..Default::default() }
    }

    fn queue(at: u64, status: &str, session: &str, text: &str) -> super::Entry {
        super::Entry { at, kind: "queue".into(), status: Some(status.into()), session: Some(session.into()), text: text.into(), ..Default::default() }
    }

    /// Wherever the cut falls, inside a letter of several bytes too, the whole lines after it are there.
    #[test]
    fn the_end_of_the_history_is_read_wherever_it_is_cut() {
        let dir = std::env::temp_dir().join(format!("tower-history-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let lines: Vec<String> = ["Für die Tür: grün", "The boats → the shed ⛵", "Öl fürs Tor"].iter().map(|t| serde_json::to_string(&Entry { kind: "said".into(), text: (*t).into(), ..Default::default() }).unwrap() + "\n").collect();
        let all = lines.concat();
        std::fs::write(&path, &all).unwrap();
        let mut inside = 0;
        for max in 0..=all.len() + 1 {
            let cut = all.len().saturating_sub(max);
            inside += usize::from(!all.is_char_boundary(cut));
            // (One that begins right at the cut can't be told from the rest of one.)
            let whole = lines.iter().enumerate().filter(|(i, _)| cut == 0 || lines[..*i].concat().len() > cut).count();
            let read: Vec<String> = tail_of(&path, max as u64).iter().map(|e| serde_json::to_string(e).unwrap() + "\n").collect();
            assert_eq!(read, lines[lines.len() - whole..], "the last {max} of {} bytes", all.len());
        }
        assert_eq!(inside, 9, "the cuts inside a letter: ü four times, Ö, and two each in the arrow and the boat");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A brain's answer is to the request its turn began with: the one whose
    /// words open the prompt, of that brain (the main one, or a space's
    /// own), whatever came in between; a note's turn answers none.
    #[test]
    fn a_brains_answer_names_the_request_its_turn_began_with() {
        let entries = vec![
            req(10, "we tested on ingest filter and offer filters?", "mac", Some("isa"), None),
            req(20, "is it on prod?", "phone:p1", Some("isa"), None),
            req(30, "is it on prod?", "mac", None, None),
            req(40, "typed in its terminal", "terminal:t11k", Some("isa"), Some("t11k")),
        ];
        let prompt = "[voice] we tested on ingest filter and offer filters? [radar] t11k eyzflow: working";
        assert_eq!(request_for_prompt(&entries, prompt, Some("isa")), Some(10));
        assert_eq!(request_for_prompt(&entries, "[voice] Is it on prod?", Some("isa")), Some(20), "case and punctuation aside");
        assert_eq!(request_for_prompt(&entries, "[voice] is it on prod? [phone] [radar] t11k eyzflow: done", Some("isa")), Some(20), "asked on the phone: its tag comes after the words");
        assert_eq!(request_for_prompt(&entries, "[voice] is it on prod?", None), Some(30), "the main tower's own");
        assert_eq!(request_for_prompt(&entries, "[watch] t11k is done", Some("isa")), None);
        assert_eq!(request_for_prompt(&entries, "[voice] typed in its terminal", Some("isa")), None, "a session's, not the brain's");
    }

    /// A session's turn answers what started it: the user's words in its
    /// terminal, their answer on its card, or what the tower queued for it
    /// (its first line); not a message from another session.
    #[test]
    fn a_sessions_reply_names_the_message_that_started_its_turn() {
        let entries = vec![
            req(1_000, "we tested on ingest filter and offer filters?", "answer:t11k", Some("isa"), Some("t11k")),
            queue(2_000, "queued", "t11k", "Queued for eyzflow: Check Isa's filter on dev."),
            queue(2_100, "delivered", "t11k", "Delivered to eyzflow: Check Isa's filter on dev."),
            req(3_000, "now the release PR", "terminal:t11k", Some("isa"), Some("t11k")),
            req(3_500, "something else", "terminal:t11m", Some("isa"), Some("t11m")),
        ];
        assert_eq!(message_for_turn(&entries, "t11k", "we tested on ingest filter and offer filters?", 1_200), Some(1_000));
        assert_eq!(message_for_turn(&entries, "t11k", "Check Isa's filter on dev.", 2_200), Some(2_000), "the tower's message: its first line");
        assert_eq!(message_for_turn(&entries, "t11k", "now the release PR", 3_050), Some(3_000));
        assert_eq!(message_for_turn(&entries, "t11k", "From t11m: the API is ready", 3_600), None, "another session's message");
        assert_eq!(message_for_turn(&entries, "t11m", "now the release PR", 3_600), None, "another session's words");
        assert_eq!(message_for_turn(&entries, "t11k", "now the release PR", 3_000 + 31 * 60_000), None, "too long before");
    }

    use super::*;

    #[test]
    fn later_keeps_the_order() {
        let (tx, rx) = std::sync::mpsc::channel();
        for i in 0..50 {
            let tx = tx.clone();
            later(move || {
                let _ = tx.send(i);
            });
        }
        // (The one thread takes the entries of the tests beside this one too.)
        let got: Vec<i32> = (0..50).map(|_| rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap()).collect();
        assert_eq!(got, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn compacting_keeps_recent_and_open_jobs_and_loses_nothing() {
        let dir = std::env::temp_dir().join(format!("tower-history-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("history.jsonl");
        let mut lines = vec![];
        // An old job still open, an old job that ended, then lots of notes.
        let job = |id: &str, status: &str| Entry { at: 1, kind: "job".into(), job: Some(id.into()), session: Some("t1".into()), status: Some(status.into()), text: id.into(), ..Default::default() };
        lines.push(serde_json::to_string(&job("j-open", "working")).unwrap());
        lines.push(serde_json::to_string(&job("j-done", "working")).unwrap());
        lines.push(serde_json::to_string(&job("j-done", "done")).unwrap());
        for i in 0..100 {
            lines.push(serde_json::to_string(&Entry { at: 2, kind: "note".into(), text: format!("n{i}"), ..Default::default() }).unwrap());
        }
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        assert_eq!(compact(&p, u64::MAX, 10).unwrap(), 0, "small enough: untouched");
        let gone = compact(&p, 10, 10).unwrap();
        let left: Vec<Entry> = std::fs::read_to_string(&p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(left.len(), 11);
        assert_eq!(gone, 103 - 11);
        assert_eq!(left[0].job.as_deref(), Some("j-open"));
        assert_eq!(left.last().unwrap().text, "n99");
        let aside: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("history-")).collect();
        assert_eq!(aside.len(), 1, "the whole file is kept aside");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_markers_like_the_panel() {
        assert_eq!(with_image_markers("what is wrong here?", 2), "[Image #1] [Image #2] what is wrong here?");
        assert_eq!(with_image_markers("compare [Image #1] with [Image #2]", 2), "compare [Image #1] with [Image #2]", "marked already");
        assert_eq!(with_image_markers("see [Image #2]", 2), "[Image #1] see [Image #2]");
        assert_eq!(with_image_markers("  ", 1), "[Image #1]");
        assert_eq!(with_image_markers("no images", 0), "no images");
        let m = compose(&with_image_markers("fix this", 1), &["/a/x.png".into()]);
        assert_eq!(m, "[Image #1] fix this [attached: /a/x.png]");
    }

    #[test]
    fn markers_become_the_answers_screenshots() {
        use crate::text::ShotRef;
        let shot = |at, session: &str, name: &str, id: &str| Entry {
            at,
            kind: "screenshot".into(),
            session: Some(session.into()),
            name: Some(name.into()),
            id: Some(id.into()),
            ..Default::default()
        };
        let entries = vec![
            shot(1_000, "t26", "orb-rust", "old.png"),
            shot(900_000, "t26", "orb-rust", "a.png"),
            shot(901_000, "t26", "orb-rust", "b.png"),
            shot(902_000, "t3", "eyzflow", "c.png"),
        ];
        // A session's latest go (by address or name), not the old one.
        assert_eq!(resolve_shots(&[ShotRef::Session("t26".into())], &entries), vec!["a.png", "b.png"]);
        assert_eq!(resolve_shots(&[ShotRef::Session("Orb-Rust".into())], &entries), vec!["a.png", "b.png"]);
        // By id; unknown ids and repeats drop; never more than four.
        let refs = [ShotRef::Id("c.png".into()), ShotRef::Id("nope.png".into()), ShotRef::Session("t26".into()), ShotRef::Id("c.png".into()), ShotRef::Id("old.png".into())];
        assert_eq!(resolve_shots(&refs, &entries), vec!["c.png", "a.png", "b.png", "old.png"]);
        let many: Vec<Entry> = (0..6).map(|i| shot(1_000 + i, "t9", "x", &format!("{i}.png"))).collect();
        assert_eq!(resolve_shots(&[ShotRef::Session("t9".into())], &many).len(), SHOTS_PER_MESSAGE);
    }

    #[test]
    fn compose_and_split() {
        let files = vec!["/tmp/a b.png".to_string(), "/tmp/c.mov".to_string()];
        let m = compose("look at\nthis https://x.dev/a.", &files);
        assert_eq!(m, "look at this https://x.dev/a. [attached: /tmp/a b.png | /tmp/c.mov]");
        assert_eq!(split(&m), ("look at this https://x.dev/a.".to_string(), files));
        assert_eq!(split("no files"), ("no files".to_string(), vec![]));
    }

    #[test]
    fn account_is_kept_only_when_known() {
        let e = Entry { at: 1, kind: "job".into(), account: Some("work".into()), ..Default::default() };
        let line = serde_json::to_string(&e).unwrap();
        assert!(line.contains(r#""account":"work""#), "{line}");
        assert_eq!(serde_json::from_str::<Entry>(&line).unwrap(), e);
        let none = serde_json::to_string(&Entry { kind: "note".into(), ..Default::default() }).unwrap();
        assert!(!none.contains("account"), "{none}");
        // Entries written before accounts existed still load.
        let old: Entry = serde_json::from_str(r#"{"at":1,"kind":"job","session":"t3","text":"x"}"#).unwrap();
        assert_eq!(old.account, None);
    }

    #[test]
    fn jobs_fold() {
        let e = |at, status: &str, text: &str| Entry {
            at,
            kind: "job".into(),
            session: Some("t3".into()),
            job: Some("t3-1".into()),
            status: Some(status.into()),
            text: text.into(),
            ..Default::default()
        };
        let mut first = e(1, "working", "run the tests");
        first.account = Some("work".into());
        let j = jobs(&[first, e(5, "done", "all 40 pass")]);
        assert_eq!(j.len(), 1);
        assert_eq!(j[0].account.as_deref(), Some("work"), "the job keeps the account it started on");
        assert_eq!((j[0].title.as_str(), j[0].status.word(), j[0].summary.as_str()), ("run the tests", "done", "all 40 pass"));
        assert!(!j[0].open());
        // Older lines: a finish recorded raw as `idle`, an end as `gone`; a word not known yet.
        assert_eq!(jobs(&[e(1, "working", "x"), e(2, "idle", "")])[0].status, JobState::Done);
        assert_eq!(jobs(&[e(1, "working", "x"), e(2, "gone", "")])[0].status, JobState::Exited);
        let odd = jobs(&[e(1, "working", "x"), e(2, "paused", "")]);
        assert_eq!((odd[0].status.word(), odd[0].open()), ("paused", false), "kept as it was, and not open forever");
        assert_eq!(odd[0].row()["status"], "paused");
    }

    #[test]
    fn the_jobs_table() {
        use JobState::*;
        let s = |st: &JobState, to: JobState| st.next(&JobEv::Session(to));
        assert_eq!(s(&Working, Blocked), Ok(Blocked));
        assert_eq!(s(&Blocked, Working), Ok(Working), "blocked goes back to working when the session carries on");
        assert_eq!(s(&Blocked, Done), Ok(Done));
        assert_eq!(s(&Working, Error), Ok(Error));
        assert_eq!(s(&Working, Exited), Ok(Exited));
        assert_eq!(s(&Working, Working), Err(JobRefused::Same), "nothing to record");
        assert_eq!(s(&Done, Working), Err(JobRefused::Over), "what the session does next is another job's");
        assert_eq!(s(&Failed, Done), Err(JobRefused::Over));
        assert_eq!(Done.next(&JobEv::ByHand(Failed)), Ok(Failed), "by hand, anywhere");
        assert_eq!(Exited.next(&JobEv::ByHand(Done)), Ok(Done));
        // The session's words, in one place.
        let of = |w: &str, live| JobState::of_session(&hc::SessionStatus::parse(w), live);
        assert_eq!(of("idle", true), Some(Done));
        assert_eq!(of("done", true), Some(Done));
        assert_eq!(of("blocked", true), Some(Blocked));
        assert_eq!(of("working", false), Some(Exited), "an ended program is an end, whatever it said last");
        assert_eq!(of("gone", true), Some(Exited));
        assert_eq!(of("", true), None, "no status yet: nothing to say");
        assert_eq!(of("unreachable", true), None, "out of reach isn't an end");
        for w in ["working", "blocked", "done", "failed", "error", "exited"] {
            assert_eq!(JobState::parse(w).word(), w);
        }
    }

    #[test]
    fn a_session_moves_only_its_open_job() {
        let e = |at, job: &str, session: &str, status: &str| Entry {
            at,
            kind: "job".into(),
            session: Some(session.into()),
            job: Some(job.into()),
            status: Some(status.into()),
            text: "t".into(),
            ..Default::default()
        };
        let all = jobs(&[e(1, "t3-1", "t3", "working"), e(2, "t3-1", "t3", "done"), e(3, "t3-2", "t3", "working"), e(4, "t3-2", "t3", "blocked")]);
        let f = follow(&all, "t3", &JobState::Working, "").unwrap();
        assert_eq!((f.job.as_deref(), f.status.as_deref()), (Some("t3-2"), Some("working")), "the open one, back to work");
        assert!(follow(&all, "t3", &JobState::Blocked, "").is_none(), "there already");
        assert!(follow(&all, "t4", &JobState::Done, "").is_none(), "no job");
        let done = jobs(&[e(1, "t3-1", "t3", "working"), e(2, "t3-1", "t3", "idle")]);
        assert!(follow(&done, "t3", &JobState::Working, "").is_none(), "a finished job isn't reopened");
    }
}
