//! herdr-core (`hc`), run as a program.
//!
//! Every call has a deadline (a hung `hc`, or an ssh link to another machine
//! that went quiet, never holds a thread forever), and typing into a terminal
//! goes one writer at a time (`typing_within`).

use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::config;

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// How long a call may take: typing waits for a person to pause, and another
/// machine is reached over ssh.
fn deadline_for(args: &[&str]) -> Duration {
    match args.first().copied() {
        Some("send" | "keys" | "exec" | "interrupt" | "put") => Duration::from_secs(60),
        Some("machine") => Duration::from_secs(90),
        _ => Duration::from_secs(30),
    }
}

pub fn run(args: &[&str]) -> Result<Output> {
    run_for(args, deadline_for(args))
}

/// Runs hc, killing it if it takes longer than `limit`.
pub fn run_for(args: &[&str], limit: Duration) -> Result<Output> {
    let mut cmd = Command::new(config::hc_bin());
    cmd.args(args);
    output_within(cmd, &format!("hc {}", args.first().copied().unwrap_or("")), limit)
        .with_context(|| format!("running hc {}", args.join(" ")))
}

/// What terminal `address` shows now. Nothing in hc waits for this, and it
/// waits for nothing: the tower's own looks need no more.
pub fn screen(address: &str) -> Result<Output> {
    run(&["read", address, "--lines", "0"])
}

/// How long somebody waits for a look at what is above a screen. Usually it is there in a second or two.
const HISTORY_WITHIN: Duration = Duration::from_secs(5);
/// When a look is taken to be over, whatever hc says.
pub const HISTORY_ENDS: Duration = Duration::from_secs(90);
/// How long a terminal may keep somebody waiting who looks after others too (`typing_within`, `free_within`): it is
/// left for the next round then.
pub const SOON: Duration = Duration::from_secs(5);
/// A terminal where it took longer is asked only for its screen for this long.
const SCREEN_ONLY: Duration = Duration::from_secs(3600);

/// What terminal `address` shows, and up to `lines` from above it, for
/// somebody who wants to read there; only the screen where that is all to be had.
///
/// hc scrolls a full-screen program for those lines (Claude Code's is one).
/// Where something on that screen moves, this can take a minute. hc is at it
/// until then, whoever still waits for it, and what is typed there comes after
/// it. So after one that took long, the terminal is left alone with it, and
/// while one runs there is no second, from the window neither, and nobody types (`typing_within`).
pub fn history(address: &str, lines: u32) -> Result<Output> {
    history_in(&reads_dir(), address, lines, SystemTime::now(), HISTORY_WITHIN, |args, limit| run_for(args, limit))
}

fn history_in(dir: &Path, address: &str, lines: u32, now: SystemTime, within: Duration, run: impl Fn(&[&str], Duration) -> Result<Output> + Clone + Send + 'static) -> Result<Output> {
    if let Some(held) = (lines > 0).then(|| for_history(dir, address, now)).flatten() {
        let (tell, told) = std::sync::mpsc::channel();
        let (mark, look, a) = (held.0.try_clone(), run.clone(), address.to_string());
        thread::spawn(move || {
            let out = look(&["read", &a, "--lines", &lines.to_string()], HISTORY_ENDS);
            // (hc is done there only now, whoever still waits for it.)
            drop(held);
            let _ = tell.send(out);
        });
        match told.recv_timeout(within) {
            // (No answer at all says nothing about that terminal.)
            Ok(out) => return out,
            Err(_) => {
                eprintln!("[hc] {address}: a look above its screen took longer than {}s: only its screen is read for the next hour", within.as_secs());
                let _ = mark.and_then(|mut m| m.write_all(b"slow"));
            }
        }
    }
    let screen = ["read", address, "--lines", "0"];
    run(&screen, deadline_for(&screen))
}

/// Waits until a key goes into terminal `address` at once. A look above its
/// screen that somebody began by hand, while it was at rest, goes on when a
/// prompt comes up there, and a key comes after it. So F12 goes first, which
/// no dialog of Claude Code's takes for anything, also when it comes late. At
/// a prompt hc begins no such look: what shows after this can be answered.
/// Only where a prompt shows (`once_free`): a shell writes F12 out.
pub fn free(address: &str) -> Result<()> {
    free_within(address, HISTORY_ENDS)
}

/// `free`, for no longer than `limit`: for a caller that looks after other terminals too. `NotFree`: the key waits still.
pub fn free_within(address: &str, limit: Duration) -> Result<()> {
    let from = Instant::now();
    let out = run_for(&["keys", address, "f12"], limit).map_err(|e| if from.elapsed() >= limit { NotFree::after(address, limit).into() } else { e })?;
    if out.code != 0 {
        bail!("hc keys: {}", out.stderr.trim());
    }
    Ok(())
}

/// What `shows` finds on `address`'s screen (a prompt it can answer), looked
/// at again once a key goes in at once (`free_within`, `limit`): the keys are for that. None:
/// it isn't there, or no longer. An error: nobody can tell. For whoever holds `Typing`.
pub fn once_free<T>(address: &str, limit: Duration, shows: impl Fn(&str) -> Option<T>) -> Result<Option<T>> {
    once_free_in(|| shown(screen(address)?), || free_within(address, limit), shows)
}

/// A screen that was read. (One that couldn't be is empty too: that is no "nothing shows there".)
fn shown(read: Output) -> Result<String> {
    if read.code != 0 {
        bail!("hc read: {}", read.stderr.trim());
    }
    Ok(read.stdout)
}

/// Whether the prompt at the end of `screen` is one that `free`'s key was
/// tried at: Claude Code's, by its cursor. Nobody knows yet what F12 does at
/// one of Codex's, which has another cursor: there it isn't pressed. (A look
/// of the tower's own is over there all the same, by `typing_within`.)
pub fn takes_f12(screen: &str) -> bool {
    screen.lines().rev().map(|l| l.trim_start_matches(|c: char| c.is_whitespace() || c == '│')).find(|l| l.starts_with(['❯', '›', '>'])).is_some_and(|l| l.starts_with('❯'))
}

fn once_free_in<T>(look: impl Fn() -> Result<String>, free: impl FnOnce() -> Result<()>, shows: impl Fn(&str) -> Option<T>) -> Result<Option<T>> {
    let screen = look()?;
    if shows(&screen).is_none() {
        return Ok(None);
    }
    if takes_f12(&screen) {
        free()?;
    }
    Ok(shows(&look()?))
}

/// Terminal `address` for one look above its screen. None: somebody else is
/// at it, in this program or another, or types there, or it took too long
/// less than an hour ago (its file has a word in it since then).
fn for_history(dir: &Path, address: &str, now: SystemTime) -> Option<Held> {
    let held = hold(dir, address, Instant::now()).ok()??;
    let had = held.0.metadata().ok()?;
    if had.len() > 0 && now.duration_since(had.modified().ok()?).is_ok_and(|ago| ago < SCREEN_ONLY) {
        return None;
    }
    held.0.set_len(0).ok()?;
    Some(held)
}

/// A terminal for one alone, among all the tower's programs: a look above its
/// screen, or whoever types there. Let go by word, as a program that is being
/// started at that moment has the file too, until it begins.
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn reads_dir() -> PathBuf {
    config::state_dir().join("history-reads")
}

/// `address` for one alone, once it is free. None: it wasn't until `until`. An
/// error: its file can't be had, so nobody can say.
fn hold(dir: &Path, address: &str, until: Instant) -> std::io::Result<Option<Held>> {
    std::fs::create_dir_all(dir)?;
    let file = File::options().create(true).truncate(false).write(true).open(dir.join(address.replace('/', "_")))?;
    while let Err(e) = file.try_lock() {
        match e {
            TryLockError::Error(e) => return Err(e),
            TryLockError::WouldBlock if Instant::now() >= until => return Ok(None),
            TryLockError::WouldBlock => thread::sleep(AGAIN),
        }
    }
    Ok(Some(Held(file)))
}

/// How soon somebody who waits for a terminal asks again.
const AGAIN: Duration = Duration::from_millis(20);

/// Runs a program to its end, or kills it after `limit`.
pub fn output_within(mut cmd: Command, what: &str, limit: Duration) -> Result<Output> {
    crate::prs::outside_a_step(what);
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Read both pipes meanwhile, so a chatty hc never blocks on a full pipe.
    let drain = |p: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{what} took longer than {}s", limit.as_secs());
        }
        thread::sleep(Duration::from_millis(15));
    };
    Ok(Output {
        code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned(),
    })
}

/// Held while typing into a terminal (a prompt, an answer, keys), so two
/// writers (the send queue, an answer from the phone, a note for the brain)
/// never interleave their keys there. No look above that screen runs
/// meanwhile (`history`): a key would come after it, and the screen may be
/// another one by then. So whoever presses a key for what is on the screen
/// takes this first, and looks then (`once_free`).
pub struct Typing {
    _alone: Option<Held>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Somebody else was at a terminal for as long as its caller could wait: a
/// look above its screen, or whoever types there. Not a key went in.
#[derive(Debug, Clone, PartialEq)]
pub struct NotFree {
    address: String,
    after: Duration,
}

impl NotFree {
    fn after(address: &str, after: Duration) -> NotFree {
        NotFree { address: address.into(), after }
    }

    /// For a test: what a caller hears then.
    #[cfg(test)]
    pub fn test(address: &str) -> anyhow::Error {
        NotFree::after(address, SOON).into()
    }
}

impl std::fmt::Display for NotFree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "somebody else was at the terminal {} for {} seconds (a look above its screen, or typing); nothing went in", self.address, self.after.as_secs())
    }
}

impl std::error::Error for NotFree {}

/// `address` for whoever types there, once it is free, for no longer than
/// `limit`. Who types one thing and keeps nobody else waiting can wait as long
/// as a look above the screen can take (`HISTORY_ENDS`). Who looks after other
/// terminals too waits a moment (`SOON`), and comes again at its next round.
pub fn typing_within(address: &str, limit: Duration) -> Result<Typing, NotFree> {
    typing_in(&reads_dir(), address, limit)
}

fn typing_in(dir: &Path, address: &str, limit: Duration) -> Result<Typing, NotFree> {
    static LOCKS: OnceLock<Mutex<HashMap<String, &'static Mutex<()>>>> = OnceLock::new();
    // (One time for both: whoever types in this program, and a look or a typist in another.)
    let until = Instant::now() + limit;
    let lock: &'static Mutex<()> = {
        let mut all = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        // One small lock per address ever typed into: kept for the process's life.
        all.entry(address.to_string()).or_insert_with(|| Box::leak(Box::new(Mutex::new(()))))
    };
    let guard = loop {
        match lock.try_lock() {
            Ok(g) => break g,
            Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() >= until => return Err(NotFree::after(address, limit)),
            Err(std::sync::TryLockError::WouldBlock) => thread::sleep(AGAIN),
        }
    };
    let alone = match hold(dir, address, until) {
        Ok(Some(held)) => Some(held),
        Ok(None) => return Err(NotFree::after(address, limit)),
        // Without that file no look above a screen begins either (`for_history`). An answer goes in all the same.
        Err(e) => {
            eprintln!("[hc] {address}: it can't be told whether somebody looks above its screen ({e})");
            None
        }
    };
    Ok(Typing { _alone: alone, _guard: guard })
}

/// Runs hc with `--json` and parses what it prints.
pub fn json(args: &[&str]) -> Result<Value> {
    let mut all: Vec<&str> = args.to_vec();
    all.push("--json");
    let out = run(&all)?;
    let value: Value = serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null);
    if out.code != 0 && value.is_null() {
        bail!("hc {} failed: {}{}", args.join(" "), out.stderr.trim(), out.stdout.trim());
    }
    Ok(value)
}

/// One terminal's facts, or None when there is no such terminal (or hc
/// couldn't say: see `lookup` to tell those apart).
pub fn get(terminal: &str) -> Option<Value> {
    match lookup(terminal) {
        Lookup::Found(v) => Some(v),
        _ => None,
    }
}

/// What hc says about a terminal.
#[derive(Debug, Clone)]
pub enum Lookup {
    /// Its facts (live or finished: see `state`).
    Found(Value),
    /// hc answered: there is no such terminal.
    Gone,
    /// hc couldn't say (not running, a machine out of reach, too slow).
    Unreachable(String),
}

pub fn lookup(terminal: &str) -> Lookup {
    let out = match run(&["get", "--json", "--", terminal]) {
        Ok(o) => o,
        Err(e) => return Lookup::Unreachable(format!("{e:#}")),
    };
    classify(&out)
}

fn classify(out: &Output) -> Lookup {
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null);
    if v.get("address").is_some() {
        return Lookup::Found(v);
    }
    // A failing hc prints its error (as JSON) on stderr.
    let v = if v.is_null() { serde_json::from_str(out.stderr.trim()).unwrap_or(Value::Null) } else { v };
    match v["error"]["kind"].as_str() {
        Some("not_found") => Lookup::Gone,
        Some(kind) => Lookup::Unreachable(format!("{kind}: {}", v["error"]["message"].as_str().unwrap_or(""))),
        None => Lookup::Unreachable(format!("hc get: {}{}", out.stderr.trim(), out.stdout.trim())),
    }
}

/// When a terminal was made: with its address, who it is (an address can
/// come back for another terminal after the first is removed).
pub fn created_ms(t: &Value) -> Option<u64> {
    t["created_ms"].as_u64()
}

/// When this machine's core started (Unix ms, from its uptime): a later
/// one than a session was seen under means the core (or the Mac) started
/// again since, and every program it ran then is gone. None: hc didn't say.
pub fn core_since_ms() -> Option<u64> {
    let v = json(&["server", "status"]).ok()?;
    let up = v["uptime_ms"].as_u64()?;
    Some(crate::history::now_ms().saturating_sub(up))
}

/// The terminal it was started from (`parent`: its address, or its facts).
pub fn parent(t: &Value) -> Option<&str> {
    t["parent"].as_str().or_else(|| t["parent"]["address"].as_str()).filter(|p| !p.is_empty())
}

/// How many turns the agent in it has taken (Herdr counts them).
pub fn turn(t: &Value) -> Option<u64> {
    t["turn"].as_u64()
}

pub fn is_live(terminal: &str) -> bool {
    get(terminal).is_some_and(|t| t["state"] == "live")
}

/// Ends a terminal's program and takes the terminal away. Err: why it may
/// still run.
pub fn end(terminal: &str) -> Result<(), String> {
    let killed = run(&["kill", terminal]);
    let _ = run(&["rm", terminal]);
    over(killed, || lookup(terminal))
}

/// Whether a terminal is over after `hc kill` said `killed`; when that failed,
/// by what Herdr says of it `now`. (No answer isn't "it is gone": one on a
/// machine that is out of reach runs on.)
fn over(killed: Result<Output>, now: impl FnOnce() -> Lookup) -> Result<(), String> {
    let said = match killed {
        Ok(o) if o.code == 0 => return Ok(()),
        Ok(o) => o.stderr.trim().to_string(),
        Err(e) => return Err(format!("{e:#}")),
    };
    let why = match now() {
        Lookup::Found(t) if t["state"] == "live" => "it still runs",
        Lookup::Found(_) | Lookup::Gone => return Ok(()),
        Lookup::Unreachable(_) => "Herdr didn't say whether it has ended",
    };
    Err(if said.is_empty() { why.to_string() } else { said })
}

/// What a session is doing, as the tower understands it: Herdr's status
/// word for it, or its agent's hooks, in one vocabulary (see
/// docs/state-machines.md, section 1). On disk and on the wire it is its
/// word, as before; older words fold in (the hooks' `waiting` is blocked,
/// `ended` is exited), and a word Herdr adds later is kept as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "String")]
pub enum SessionStatus {
    /// Live, no status reported yet (starting, a first-run question, or a plain program). Its word is "".
    #[default]
    Starting,
    Idle,
    Working,
    /// Waiting on a person: a dialog (question, permission, plan, menu) or
    /// other (`block_kind` says which).
    Blocked,
    Done,
    Error,
    /// The terminal is there; its program ended.
    Exited,
    /// Herdr doesn't know the address any more (or it is another terminal now).
    Gone,
    /// A machine that doesn't answer: not gone, unknown.
    Unreachable,
    Other(String),
}

impl SessionStatus {
    pub fn parse(s: &str) -> SessionStatus {
        match s {
            "" => SessionStatus::Starting,
            "idle" => SessionStatus::Idle,
            "working" => SessionStatus::Working,
            "blocked" | "waiting" => SessionStatus::Blocked,
            "done" => SessionStatus::Done,
            "error" => SessionStatus::Error,
            "exited" | "ended" => SessionStatus::Exited,
            "gone" => SessionStatus::Gone,
            "unreachable" => SessionStatus::Unreachable,
            other => SessionStatus::Other(other.to_string()),
        }
    }

    pub fn word(&self) -> &str {
        match self {
            SessionStatus::Starting => "",
            SessionStatus::Idle => "idle",
            SessionStatus::Working => "working",
            SessionStatus::Blocked => "blocked",
            SessionStatus::Done => "done",
            SessionStatus::Error => "error",
            SessionStatus::Exited => "exited",
            SessionStatus::Gone => "gone",
            SessionStatus::Unreachable => "unreachable",
            SessionStatus::Other(s) => s,
        }
    }

    /// Takes an instruction: not working, not waiting on a question.
    pub fn ready(&self) -> bool {
        matches!(self, SessionStatus::Idle | SessionStatus::Done)
    }

    /// Goes back to ready by itself: an instruction can wait it out.
    pub fn passing(&self) -> bool {
        matches!(self, SessionStatus::Working | SessionStatus::Blocked)
    }

    /// Stopped for someone to look at it: finished, failed or waiting on a person.
    pub fn stopped(&self) -> bool {
        matches!(self, SessionStatus::Idle | SessionStatus::Done | SessionStatus::Error | SessionStatus::Blocked)
    }

    /// Its program is over, one way or another.
    pub fn ended(&self) -> bool {
        matches!(self, SessionStatus::Exited | SessionStatus::Gone)
    }
}

impl From<String> for SessionStatus {
    fn from(s: String) -> SessionStatus {
        SessionStatus::parse(&s)
    }
}

impl From<&str> for SessionStatus {
    fn from(s: &str) -> SessionStatus {
        SessionStatus::parse(s)
    }
}

impl From<SessionStatus> for String {
    fn from(s: SessionStatus) -> String {
        s.word().to_string()
    }
}

impl std::fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

/// What a blocked session waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Question,
    Permission,
    Other,
}

/// What a terminal's agent says it is doing (Starting for none: see `status_word`).
pub fn status(t: &Value) -> SessionStatus {
    status_word(t).map(|w| SessionStatus::parse(&w)).unwrap_or_default()
}

/// What a terminal is doing, its program's end included: Exited when it isn't live.
pub fn status_live(t: &Value) -> SessionStatus {
    if t["state"].as_str().is_some_and(|s| s != "live") { SessionStatus::Exited } else { status(t) }
}

/// What a blocked terminal waits on (herdr-core's `status.kind`).
pub fn block_kind(t: &Value) -> BlockKind {
    match t["status"]["kind"].as_str() {
        Some("question") => BlockKind::Question,
        Some("permission") => BlockKind::Permission,
        _ => BlockKind::Other,
    }
}

/// The agent status word a terminal reports (`idle`, `working`, `blocked`,
/// `done`, `error`), or None for a plain program.
///
/// A Claude Code session whose turn is over but that left background work
/// running (a shell, a monitor, a subagent) stays `working` in Herdr for as
/// long as it runs (a dev server: for hours), its status line saying "1
/// shell still running", or "1 shell, 1 monitor still running". That is a
/// finished turn at its prompt: `done`, so its turn's end is looked at, its
/// PRs found, and what waits in the queue goes in.
pub fn status_word(t: &Value) -> Option<String> {
    match &t["status"] {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => {
            let state = o.get("state").and_then(Value::as_str)?;
            let msg = o.get("msg").and_then(Value::as_str).unwrap_or("");
            Some(if state == "working" && background_only(msg) { "done".into() } else { state.into() })
        }
        _ => None,
    }
}

/// Claude Code's line for a turn that is over with background work left
/// ("1 shell still running", "2 shells still running", "1 background task
/// still running", "1 shell, 1 monitor still running"): a count and a kind
/// of background work for each, and nothing of the turn itself working.
pub fn background_only(msg: &str) -> bool {
    let low = msg.trim().trim_end_matches('.').to_lowercase();
    let Some(rest) = low.strip_suffix(" still running") else { return false };
    rest.split(',').flat_map(|part| part.split(" and ")).all(|part| {
        let mut words = part.split_whitespace();
        let count = words.next().is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0));
        let what: Vec<&str> = words.collect();
        let kind = |w: &str| matches!(w, "shell" | "shells" | "task" | "tasks" | "monitor" | "monitors" | "agent" | "agents" | "subagent" | "subagents");
        count && match what.as_slice() {
            [w] => kind(w),
            ["background" | "local", w] => kind(w),
            _ => false,
        }
    })
}

/// The program that reported the status (`claude-code`, `codex`, ...).
pub fn agent_app(t: &Value) -> Option<String> {
    t["status"].get("app").and_then(Value::as_str).map(String::from)
}

/// A terminal's name: hc's, or the one `tower start --space` gave it (a tab
/// made in a space can't carry an hc name, so it's the label `tower.name`).
pub fn name(t: &Value) -> Option<&str> {
    t["name"].as_str().filter(|n| !n.is_empty()).or_else(|| t["labels"]["tower.name"].as_str().filter(|n| !n.is_empty()))
}

/// What a terminal's session is called within its space: its own name, else
/// its project (see `crate::names`, which also says it with its space).
pub fn spoken_name(t: &Value) -> String {
    crate::names::short_of(t)
}

/// The machines added with `hc machine add`.
pub fn machines() -> Vec<String> {
    let Ok(v) = json(&["machine", "ls"]) else { return vec![] };
    v["machines"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect()).unwrap_or_default()
}

/// A line of `hc ls`: all it says of a terminal. It is short: neither the
/// name `tower start --space` gave a session (a label, as its worktree, its
/// role and its space's tests are), nor which program reports its status, nor
/// the line under that (only background work left: `status_word`), nor what
/// runs in it, nor when it was made. Who wants to know one of those reads it
/// whole (`whole`): asked of the row it would always be missing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    /// With its machine (`vps/t3`) when that is another one.
    pub address: String,
    /// The program that reports a status, else the one that runs.
    pub agent: String,
    pub cwd: String,
    pub live: bool,
    /// Herdr's word. None: a plain program, or an agent that reports none yet.
    pub status: Option<String>,
    pub turn: Option<u64>,
    /// `<space> / <tab>`, empty in no space.
    pub place: String,
    /// Its own name (`hc run --name`): a brain's, a reviewer's.
    pub name: Option<String>,
    pub machine: Option<String>,
}

impl Row {
    fn of(v: &Value, machine: Option<&str>) -> Option<Row> {
        let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
        let address = text("address")?;
        Some(Row {
            address: machine.map_or_else(|| address.clone(), |m| format!("{m}/{address}")),
            agent: text("agent").unwrap_or_default(),
            cwd: text("cwd").unwrap_or_default(),
            live: v["state"].as_str().is_none_or(|s| s == "live"),
            status: text("status"),
            turn: v["turn"].as_u64(),
            place: text("where").unwrap_or_default(),
            name: text("name"),
            machine: machine.map(String::from),
        })
    }

    pub fn status(&self) -> SessionStatus {
        self.status.as_deref().map(SessionStatus::parse).unwrap_or_default()
    }

    /// The space it is in.
    pub fn space(&self) -> Option<&str> {
        self.place.split(" / ").next().map(str::trim).filter(|s| !s.is_empty())
    }

    /// Everything Herdr knows of it (None: it is gone, or hc didn't answer).
    pub fn whole(&self) -> Option<Value> {
        get(&self.address)
    }

    /// As a record with no more in it than this, for what reads both and
    /// knows that the rest is missing.
    pub fn thin(&self) -> Value {
        let mut v = serde_json::json!({ "address": self.address, "agent": self.agent, "cwd": self.cwd, "state": if self.live { "live" } else { "finished" } });
        let more = [("status", &self.status), ("name", &self.name), ("machine", &self.machine), ("where", &Some(self.place.clone()).filter(|p| !p.is_empty()))];
        for (k, text) in more {
            if let Some(text) = text {
                v[k] = text.as_str().into();
            }
        }
        if let Some(n) = self.turn {
            v["turn"] = n.into();
        }
        v
    }
}

/// The live terminals here, each whole. An error when hc didn't answer for
/// the list or for one of them: then nobody can say who isn't there.
pub fn wholes() -> Result<Vec<Value>> {
    whole_of(&list_on(None)?, &lookup)
}

fn whole_of(rows: &[Row], look: &dyn Fn(&str) -> Lookup) -> Result<Vec<Value>> {
    let mut all = vec![];
    for r in rows.iter().filter(|r| r.live) {
        match look(&r.address) {
            Lookup::Found(t) => all.push(t),
            Lookup::Gone => {}
            Lookup::Unreachable(e) => bail!("{}: {e}", r.address),
        }
    }
    Ok(all)
}

/// The live terminals on one machine (`None`: this one), a row each.
pub fn list_on(machine: Option<&str>) -> Result<Vec<Row>> {
    let there: Vec<&str> = machine.map(|m| vec!["exec", "--on", m, "--", "hc"]).unwrap_or_default();
    let out = run(&[there.as_slice(), &["ls", "--json"]].concat())?;
    rows_in(&out, machine).with_context(|| format!("listing the terminals{}", machine.map(|m| format!(" on {m}")).unwrap_or_default()))
}

/// The rows of what `hc ls` answered. Only its own word that all went well
/// makes an empty list "none is there": an error, or no answer, doesn't.
fn rows_in(out: &Output, machine: Option<&str>) -> Result<Vec<Row>> {
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null);
    if out.code != 0 || !v.is_object() || !v["error"].is_null() {
        bail!("hc ls failed: {}{}", out.stderr.trim(), out.stdout.trim());
    }
    Ok(v["terminals"].as_array().into_iter().flatten().filter_map(|t| Row::of(t, machine)).collect())
}

/// A row for a test, from what `hc ls` prints: nothing it doesn't print can
/// be in it, or the test would prove what never happens.
#[cfg(test)]
pub fn row(v: Value) -> Row {
    const HAS: [&str; 9] = ["address", "agent", "cwd", "state", "status", "turn", "where", "name", "machine"];
    let more: Vec<&String> = v.as_object().unwrap().keys().filter(|k| !HAS.contains(&k.as_str())).collect();
    assert!(more.is_empty() && (v["status"].is_null() || v["status"].is_string()), "hc ls doesn't say {more:?}, and its status is a word: {v}");
    let row = Row::of(&v, None).unwrap();
    Row { machine: v["machine"].as_str().map(String::from), ..row }
}

/// Pastes text into a terminal and presses Enter (one writer at a time; text
/// that starts with `-` is text, not an option). hc refuses a terminal that
/// is blocked on a dialog. Enter is all it presses (no Esc, no interrupt):
/// a Claude Code session that is working keeps what is typed and sends it
/// as its next message when its turn ends.
pub fn send(terminal: &str, text: &str) -> Result<()> {
    send_if(terminal, text, None)
}

/// `send`, only while the terminal's status is exactly `status` (`idle`,
/// `working`): hc looks again as it types, and refuses otherwise.
pub fn send_if(terminal: &str, text: &str, status: Option<&str>) -> Result<()> {
    send_started(terminal, text, status, HISTORY_ENDS, || Ok(())).map(drop)
}

/// `send`, for a caller that hands something to others too (`typing_within`, `SOON`).
pub fn send_soon(terminal: &str, text: &str) -> Result<()> {
    send_started(terminal, text, None, SOON, || Ok(())).map(drop)
}

/// `send_if`, and whether hc saw the program start on it (it waits a few
/// seconds for that). While the program works it can't tell, and says yes.
/// `limit`: how long it waits for others at that terminal (`typing_within`).
/// `ready`: asked once nobody else types there; its error, and not a key goes.
pub fn send_started(terminal: &str, text: &str, status: Option<&str>, limit: Duration, ready: impl Fn() -> Result<()>) -> Result<bool> {
    let text = clean(text);
    let _typing = typing_within(terminal, limit)?;
    ready()?;
    let mut args = vec!["send", "--json"];
    if let Some(s) = status {
        args.extend(["--if", s]);
    }
    args.extend(["--", terminal, &text]);
    let out = run(&args)?;
    if out.code != 0 {
        let msg = if out.stderr.trim().is_empty() { out.stdout.trim() } else { out.stderr.trim() };
        bail!("{msg}");
    }
    Ok(started(&out.stdout))
}

/// What `hc send --json` printed says a turn started (an hc that doesn't say: yes).
pub fn started(printed: &str) -> bool {
    serde_json::from_str::<Value>(printed.trim()).ok().and_then(|v| v["started"].as_bool()).unwrap_or(true)
}

/// Text fit to type into a terminal: no control characters (an escape or a
/// carriage return would drive the program, not say something), but line
/// breaks and tabs; and no sign that only turns the direction of writing.
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| (!c.is_control() || *c == '\n' || *c == '\t') && !turns(*c)).collect()
}

/// A sign nobody sees that only turns the direction of writing (a number
/// copied out of an address book has them): a session's program takes a text
/// in without them. Not one that parts or joins letters (U+200C, U+200D) or
/// gives an emoji its colour (U+FE0F): those belong to what the text says.
fn turns(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A look above the screen that takes long is not waited for, and the screen is there all the same. Then that
    /// terminal is asked for nothing more for an hour, another one is; and while one runs, there is no second.
    #[test]
    fn a_terminals_history_is_asked_for_once_when_it_takes_long() {
        use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
        const HANGS: u8 = 0;
        const GONE: u8 = 1;
        const THERE: u8 = 2;
        const LONG: Duration = Duration::from_secs(20);
        let (asked, does) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicU8::new(HANGS)));
        let dir = config::tests_own("history-reads-test").unwrap();
        let now = SystemTime::now();
        let out = |s: &str| Ok(Output { code: 0, stdout: s.into(), stderr: String::new() });
        let (a, d, at) = (asked.clone(), does.clone(), dir.clone());
        let run = move |args: &[&str], limit: Duration| {
            a.lock().unwrap().push(format!("{} {}", args[1], args[3]));
            if args[3] == "0" {
                return out("screen");
            }
            assert_eq!(limit, HISTORY_ENDS);
            // Somebody else looks there meanwhile (the window has no more than the same file): the screen, at once.
            let other = history_in(&at, args[1], 40, now, LONG, move |args, _| {
                assert_eq!(args[3], "0", "two at a time");
                out("screen")
            });
            assert_eq!(other.unwrap().stdout, "screen");
            while d.load(SeqCst) == HANGS {
                thread::sleep(Duration::from_millis(2));
            }
            if d.load(SeqCst) == GONE { bail!("running hc read: No such file or directory") } else { out("history") }
        };
        let waits = |within: Duration, a: &str, lines: u32, min: u64| {
            let said = history_in(&dir, a, lines, now + Duration::from_secs(60 * min), within, run.clone()).map_or_else(|e| format!("{e:#}"), |o| o.stdout);
            (said, std::mem::take(&mut *asked.lock().unwrap()).join(", "))
        };
        let read = |a: &str, lines: u32, min: u64| waits(LONG, a, lines, min);
        let is = |said: &str, asked: &str| (said.to_string(), asked.to_string());
        assert_eq!(waits(Duration::from_millis(200), "t5", 40, 0), is("screen", "t5 40, t5 0"));
        // It goes on there: no second one, and nobody types.
        assert_eq!(read("t5", 40, 61), is("screen", "t5 0"));
        assert!(hold(&dir, "t5", Instant::now() + Duration::from_millis(50)).unwrap().is_none());
        does.store(THERE, SeqCst);
        assert!(hold(&dir, "t5", Instant::now() + LONG).unwrap().is_some(), "it is over");
        assert_eq!(read("t5", 40, 1), is("screen", "t5 0"));
        assert_eq!(read("t5", 40, 59), is("screen", "t5 0"));
        // hc isn't there for a moment (an update of it): that says nothing about the terminal.
        does.store(GONE, SeqCst);
        assert_eq!(read("mini/t6", 60, 1), is("running hc read: No such file or directory", "mini/t6 60"));
        does.store(THERE, SeqCst);
        assert_eq!(read("mini/t6", 60, 2), is("history", "mini/t6 60"));
        assert_eq!(read("mini/t6", 60, 3), is("history", "mini/t6 60"), "one that has it is asked again");
        assert_eq!(read("mini/t6", 0, 3), is("screen", "mini/t6 0"));
        assert_eq!(read("t5", 40, 61), is("history", "t5 40"), "an hour later it may have it");
        assert_eq!(read("t5", 40, 62), is("history", "t5 40"), "and what was is forgotten");
    }

    /// Whoever types waits until a look above that screen is over, though nobody waits for the look (the screen
    /// may be another one by then); and none begins while somebody types.
    #[test]
    fn nobody_types_while_a_look_above_the_screen_runs() {
        let (over, still) = std::sync::mpsc::channel::<()>();
        let (still, said) = (Arc::new(Mutex::new(still)), Arc::new(Mutex::new(vec![])));
        let s = said.clone();
        let look = move |args: &[&str], _: Duration| {
            if args[3] != "0" {
                let _ = still.lock().unwrap().recv();
                s.lock().unwrap().push("the look is over");
            }
            Ok(Output { code: 0, stdout: args[3].into(), stderr: String::new() })
        };
        let read = || history_in(&reads_dir(), "t-test-look", 40, SystemTime::now(), Duration::from_millis(50), look.clone()).unwrap().stdout;
        assert_eq!(read(), "0", "given up");
        let typist = thread::spawn({
            let said = said.clone();
            move || {
                let _typing = typing_within("t-test-look", HISTORY_ENDS).unwrap();
                said.lock().unwrap().push("typed");
            }
        });
        thread::sleep(Duration::from_millis(150));
        assert!(said.lock().unwrap().is_empty(), "nothing is typed yet");
        over.send(()).unwrap();
        typist.join().unwrap();
        assert_eq!(*said.lock().unwrap(), ["the look is over", "typed"]);
        let at_it = typing_within("t-test-other", HISTORY_ENDS).unwrap();
        assert!(for_history(&reads_dir(), "t-test-other", SystemTime::now()).is_none());
        drop(at_it);
        // Free at once, though a program that is being started has the file for a moment longer.
        let held = for_history(&reads_dir(), "t-test-other", SystemTime::now()).unwrap();
        let _started = held.0.try_clone().unwrap();
        drop(held);
        assert!(for_history(&reads_dir(), "t-test-other", SystemTime::now()).is_some());
    }

    /// The keys are for what shows once they go in at once: not for a prompt that was there before. Nothing goes in
    /// where none shows (a shell writes it out), nor when it can't be told that the terminal is free.
    #[test]
    fn a_prompt_is_looked_at_once_its_terminal_is_free() {
        let answers_at = |cursor: &str, before: &str, after: &str, free: bool| {
            let waited = std::cell::Cell::new(false);
            let looks = std::cell::Cell::new(0);
            let look = || {
                looks.set(looks.get() + 1);
                shown(match if looks.get() > 1 { after } else { before } {
                    "fails" => Output { code: 1, stdout: String::new(), stderr: "no answer\n".into() },
                    s => Output { code: 0, stdout: format!("> an older line\n{s}\n{cursor} 1. Yes\n  2. No\n"), stderr: String::new() },
                })
            };
            let wait = || {
                waited.set(true);
                if free { Ok(()) } else { bail!("hc keys took longer than 60s") }
            };
            let said = once_free_in(look, wait, |s| s.lines().find_map(|l| l.strip_prefix("asks ")).map(String::from)).map_err(|e| e.to_string());
            (said, waited.get())
        };
        let answers = |before: &str, after: &str, free: bool| answers_at("❯", before, after, free);
        assert_eq!(answers("asks A", "asks A", true), (Ok(Some("A".into())), true));
        assert_eq!(answers("asks A", "asks B", true), (Ok(Some("B".into())), true));
        assert_eq!(answers("asks A", "at work", true), (Ok(None), true));
        assert_eq!(answers("asks A", "asks A", false), (Err("hc keys took longer than 60s".into()), true));
        assert_eq!(answers("$", "asks A", true), (Ok(None), false));
        // A screen that can't be read says nothing: not that no prompt is there, before the key and after it.
        assert_eq!(answers("fails", "asks A", true), (Err("hc read: no answer".into()), false));
        assert_eq!(answers("asks A", "fails", true), (Err("hc read: no answer".into()), true));
        // Codex's question gets no F12, and is looked at once more all the same.
        assert_eq!(answers_at("›", "asks A", "asks A", false), (Ok(Some("A".into())), false));
        assert_eq!(answers_at("›", "asks A", "asks B", false), (Ok(Some("B".into())), false));
    }

    /// Somebody who has others to look after doesn't wait long for a terminal, whoever is at it: a look above its
    /// screen, a typist in this program, or one behind the other. They hear that it isn't free, and have nothing.
    #[test]
    fn a_terminal_that_isnt_free_in_time_is_not_given() {
        let short = Duration::from_millis(120);
        let tried = |address: &str| {
            let from = Instant::now();
            let got = typing_within(address, short).map(drop);
            assert!(from.elapsed() < Duration::from_secs(20), "{address}: {:?}", from.elapsed());
            got
        };
        let not = |address: &str| Err(NotFree::after(address, short));
        let look = for_history(&reads_dir(), "t-test-soon", SystemTime::now()).unwrap();
        assert_eq!(tried("t-test-soon"), not("t-test-soon"), "a look");
        // One who can wait is at it already, behind that look: the next one waits for both no longer than for one.
        let patient = thread::spawn(|| typing_within("t-test-soon", HISTORY_ENDS).map(drop));
        thread::sleep(Duration::from_millis(60));
        assert_eq!(tried("t-test-soon"), not("t-test-soon"), "a typist who waits for the look");
        assert_eq!(tried("t-test-soon-2"), Ok(()), "another terminal");
        drop(look);
        assert_eq!(patient.join().unwrap(), Ok(()));
        assert_eq!(tried("t-test-soon"), Ok(()), "free again");
        let typist = typing_within("t-test-soon", HISTORY_ENDS).unwrap();
        assert_eq!(thread::scope(|s| s.spawn(|| tried("t-test-soon")).join().unwrap()), not("t-test-soon"), "a typist");
        drop(typist);
        // Where the file for it can't be had, no look above a screen begins either: who types isn't kept from it.
        let no_dir = config::tests_own("history-reads-no-dir").unwrap();
        std::fs::write(&no_dir, "a file").unwrap();
        assert!(typing_in(&no_dir, "t-test-soon", short).is_ok() && for_history(&no_dir, "t-test-soon", SystemTime::now()).is_none());
        std::fs::remove_file(no_dir).unwrap();
    }

    /// A row of `hc ls` has nine things and no more; the rest is only in the whole record.
    #[test]
    fn a_row_of_hc_ls_has_only_what_it_says() {
        use serde_json::json;
        let said = json!({ "address": "t5", "agent": "claude-code", "cwd": "/w/shop", "state": "live", "status": "working", "turn": 3, "where": "Shop / shop-menu" });
        let r = row(said.clone());
        assert_eq!((r.address.as_str(), r.space(), r.status(), r.turn, r.live, r.name.as_deref()), ("t5", Some("Shop"), SessionStatus::Working, Some(3), true, None));
        assert_eq!(r.thin(), said, "nothing is added to it");
        let far = Row::of(&said, Some("vps")).unwrap();
        assert_eq!((far.address.as_str(), far.machine.as_deref()), ("vps/t5", Some("vps")));
        let shell = row(json!({ "address": "t6", "agent": "zsh", "cwd": "/w", "state": "finished" }));
        assert_eq!((shell.live, shell.space(), shell.status.as_deref(), shell.thin()["where"].is_null()), (false, None, None, true));
        for wrong in [json!({ "address": "t5", "labels": {} }), json!({ "address": "t5", "status": { "app": "codex" } }), json!({ "address": "t5", "title": "x" })] {
            assert!(std::panic::catch_unwind(|| row(wrong)).is_err(), "a test can't hand in what hc ls never says");
        }
    }

    /// Who is there is only said when Herdr answered for each.
    #[test]
    fn the_whole_records_are_all_of_them_or_none() {
        use serde_json::json;
        let rows = ["t1", "t2", "t3"].map(|a| row(json!({ "address": a, "state": if a == "t3" { "finished" } else { "live" } })));
        let look = |a: &str| if a == "t1" { Lookup::Found(json!({ "address": a, "labels": { "tower.name": "menu" } })) } else { Lookup::Gone };
        assert_eq!(whole_of(&rows, &look).unwrap().iter().filter_map(name).collect::<Vec<_>>(), ["menu"], "one that ended meanwhile isn't there");
        assert!(whole_of(&rows, &|a| if a == "t2" { Lookup::Unreachable("busy".into()) } else { look(a) }).is_err());
    }

    #[test]
    fn what_hc_says_of_a_start_is_read() {
        assert!(!started(r#"{"started":false,"status":"done","turn":4}"#));
        assert!(started(r#"{"started":true,"status":"working","turn":2}"#));
        assert!(started("") && started("sent") && started("{}"), "an hc that doesn't say");
    }

    #[test]
    fn a_terminals_parent_is_its_address_or_its_facts() {
        use serde_json::json;
        assert_eq!(parent(&json!({ "parent": "t2" })), Some("t2"));
        assert_eq!(parent(&json!({ "parent": { "address": "t2" } })), Some("t2"));
        assert!([json!({}), json!({ "parent": null }), json!({ "parent": "" })].iter().all(|t| parent(t).is_none()));
    }

    #[test]
    fn a_turn_over_with_a_shell_left_running_is_done() {
        let t = |state: &str, msg: &str| serde_json::json!({ "status": { "app": "claude-code", "state": state, "msg": msg } });
        // As Herdr says it for a session whose dev server runs in the background (t1mv, 19 Nov: "working" for half an hour).
        assert_eq!(status(&t("working", "1 shell still running")), SessionStatus::Done);
        assert_eq!(status(&t("working", "2 shells still running")), SessionStatus::Done);
        assert_eq!(status(&t("working", "1 background task still running")), SessionStatus::Done);
        // Several kinds at once: a turn that ended with a background shell and a monitor (a
        // session's turn over at its prompt, 11 Dec), and with subagents left.
        assert_eq!(status(&t("working", "1 shell, 1 monitor still running")), SessionStatus::Done);
        assert_eq!(status(&t("working", "2 shells, 1 agent still running")), SessionStatus::Done);
        assert_eq!(status(&t("working", "2 background agents still running")), SessionStatus::Done);
        // At work: its own activity line.
        assert_eq!(status(&t("working", "Running m=$(gh pr view 963 --json mergedAt -q…")), SessionStatus::Working);
        assert_eq!(status(&t("working", "Checks are still running")), SessionStatus::Working);
        assert_eq!(status(&t("working", "1 shell, the build still running")), SessionStatus::Working);
        assert_eq!(status(&t("working", "0 shells still running")), SessionStatus::Working);
        assert_eq!(status(&t("working", ", still running")), SessionStatus::Working);
        assert_eq!(status(&t("working", "")), SessionStatus::Working);
        // Only a working one: blocked on a dialog stays blocked.
        assert_eq!(status(&t("blocked", "1 shell still running")), SessionStatus::Blocked);
        assert_eq!(status(&serde_json::json!({ "status": "working" })), SessionStatus::Working);
    }

    #[test]
    fn one_vocabulary_for_a_session() {
        use SessionStatus as S;
        for (w, st) in [("", S::Starting), ("idle", S::Idle), ("working", S::Working), ("blocked", S::Blocked), ("done", S::Done), ("error", S::Error), ("exited", S::Exited), ("gone", S::Gone)] {
            assert_eq!(S::parse(w), st);
            assert_eq!(st.word(), w, "the words on disk and on the wire stay as they were");
        }
        // The hooks' words fold in.
        assert_eq!(S::parse("waiting"), S::Blocked);
        assert_eq!(S::parse("ended"), S::Exited);
        assert_eq!(S::parse("thinking"), S::Other("thinking".into()), "a word Herdr adds later is kept");
        assert!(S::Idle.ready() && S::Done.ready() && !S::Blocked.ready() && !S::Other("x".into()).ready());
        assert!(S::Working.passing() && S::Blocked.passing() && !S::Error.passing());
        assert!(S::Error.stopped() && S::Blocked.stopped() && !S::Working.stopped() && !S::Exited.stopped());
        assert!(S::Gone.ended() && S::Exited.ended() && !S::Unreachable.ended(), "out of reach isn't gone");
        let t = serde_json::json!({"state": "finished", "status": {"state": "idle", "kind": "question"}});
        assert_eq!((status(&t), status_live(&t)), (S::Idle, S::Exited));
        assert_eq!(block_kind(&t), BlockKind::Question);
        assert_eq!(status(&serde_json::json!({"state": "live"})), S::Starting, "a plain program: no status");
        let v: Vec<S> = serde_json::from_str(r#"["", "waiting", "idle"]"#).unwrap();
        assert_eq!(v, [S::Starting, S::Blocked, S::Idle]);
        assert_eq!(serde_json::to_string(&v).unwrap(), r#"["","blocked","idle"]"#);
    }

    fn out(code: i32, stdout: &str) -> Output {
        Output { code, stdout: stdout.into(), stderr: String::new() }
    }

    #[test]
    fn tells_gone_from_unreachable() {
        assert!(matches!(classify(&out(0, r#"{"address":"t5","state":"live"}"#)), Lookup::Found(_)));
        assert!(matches!(classify(&out(3, r#"{"error":{"kind":"not_found","message":"no terminal \"t9\""}}"#)), Lookup::Gone));
        assert!(matches!(
            classify(&out(4, r#"{"error":{"kind":"machine_unknown","message":"unknown machine"}}"#)),
            Lookup::Unreachable(_)
        ));
        assert!(matches!(classify(&out(1, "")), Lookup::Unreachable(_)));
        // As the real hc does it: the error on stderr.
        let real = Output { code: 3, stdout: String::new(), stderr: r#"{"error":{"hint":"see `hc ls --all`","kind":"not_found","message":"no terminal \"t48\""}}"#.into() };
        assert!(matches!(classify(&real), Lookup::Gone));
    }

    /// `hc kill` fails for a terminal that is gone, and also when Herdr is silent: only the first is over.
    #[test]
    fn a_terminal_is_over_only_by_herdrs_own_word() {
        let failed = |stderr: &str| Ok(Output { stderr: stderr.into(), ..out(1, "") });
        let state = |s: &str| Lookup::Found(serde_json::json!({ "address": "t5", "state": s }));
        assert_eq!(over(Ok(out(0, "")), || panic!("it said so")), Ok(()));
        assert_eq!(over(failed("no terminal"), || Lookup::Gone), Ok(()));
        assert_eq!(over(failed(""), || state("exited")), Ok(()));
        assert_eq!(over(failed(""), || state("live")), Err("it still runs".into()));
        assert_eq!(over(failed(""), || Lookup::Unreachable("ssh".into())), Err("Herdr didn't say whether it has ended".into()));
        assert_eq!(over(failed("ssh: no route\n"), || Lookup::Unreachable("ssh".into())), Err("ssh: no route".into()));
        assert!(over(Err(anyhow::anyhow!("too slow")), || Lookup::Gone).is_err());
    }

    #[test]
    fn typed_text_has_no_control_keys() {
        assert_eq!(clean("yes\u{1b}[A\rmore\n\tok\u{9b}"), "yes[Amore\n\tok");
    }

    /// The signs that only turn the direction of writing aren't typed, each of them, wherever it stands. Every other
    /// sign is.
    #[test]
    fn typed_text_has_no_sign_that_only_turns_the_direction_of_writing() {
        let turn = [
            '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ];
        for c in turn {
            assert_eq!(clean(&format!("{c}call {c}12 34 56{c}\n{c}about the boat{c}")), "call 12 34 56\nabout the boat", "U+{:04X}", c as u32);
        }
        let gone: Vec<char> = ('\u{a0}'..=char::MAX).filter(|c| clean(&c.to_string()).is_empty()).collect();
        assert_eq!(gone, turn);
        for (what, stays) in [("letters that are parted", "نیم\u{200c}روز"), ("a joined emoji", "\u{1f469}\u{200d}\u{1f527}"), ("an emoji in colour", "\u{2764}\u{fe0f}")] {
            assert_eq!(clean(stays), stays, "{what}");
        }
    }

    #[test]
    fn one_writer_per_terminal() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static INSIDE: AtomicU32 = AtomicU32::new(0);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                thread::spawn(|| {
                    let _t = typing_within("t-test-typing", HISTORY_ENDS).unwrap();
                    assert_eq!(INSIDE.fetch_add(1, Ordering::SeqCst), 0, "two writers at once");
                    thread::sleep(Duration::from_millis(20));
                    INSIDE.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }

    #[test]
    fn a_slow_call_is_cut_off() {
        // `sleep` stands in for a hung hc.
        let start = Instant::now();
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let r = output_within(cmd, "sleep", Duration::from_millis(200));
        assert!(r.is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        let mut cmd = Command::new("echo");
        cmd.arg("hi");
        assert_eq!(output_within(cmd, "echo", Duration::from_secs(5)).unwrap().stdout, "hi\n");
    }

    /// No answer, or an error, isn't "no terminals"; an answer that leaves them out is.
    #[test]
    fn a_machine_without_terminals_answers_all_the_same() {
        let out = |code: i32, stdout: &str, stderr: &str| Output { code, stdout: stdout.into(), stderr: stderr.into() };
        assert_eq!(rows_in(&out(0, r#"{"terminals":[]}"#, ""), None).unwrap().len(), 0);
        assert_eq!(rows_in(&out(0, r#"{"hidden_finished":0}"#, ""), Some("vps")).unwrap().len(), 0);
        let one = r#"{"terminals":[{"address":"t5","agent":"claude","state":"live"}]}"#;
        assert_eq!(rows_in(&out(0, one, ""), Some("vps")).unwrap()[0].address, "vps/t5");
        // (hc prints its error on stderr.)
        assert!(rows_in(&out(1, "", r#"{"error":{"message":"no core"}}"#), None).is_err_and(|e| format!("{e:#}").contains("no core")));
        for silent in [out(0, "", ""), out(1, "{}", ""), out(1, r#"{"terminals":[]}"#, ""), out(0, r#"{"error":{"message":"no core"}}"#, "")] {
            assert!(rows_in(&silent, None).is_err());
        }
    }
}
