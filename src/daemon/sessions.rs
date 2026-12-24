//! What every agent session tells the tower itself, through its hooks
//! (`tower hook agent <event>`, installed for Claude Code and Codex by
//! `tower hooks install`): which Herdr terminal it runs in, its session id
//! and transcript, the prompt it is working on, what it last said, and when
//! it started, stopped, asked for permission or ended.
//!
//! Herdr's own view (`hc events`) says *that* a terminal changed; the hooks
//! say *what* the agent did, at once, and tie the agent to its terminal for
//! good (`HC_TERMINAL_ID`, and a `tower.session` label on the terminal). So
//! the tower doesn't lose track of a session when an event stream drops, a
//! status reads late, or an address comes back for another terminal.
//!
//! Kept in `~/.local/state/herder-tower/sessions.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::hc::SessionStatus;

fn is_zero_ms(n: &u64) -> bool {
    *n == 0
}

/// One hook call, as `tower hook agent` hands it over.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AgentEvent {
    /// `claude-code` or `codex`.
    pub app: String,
    /// `start`, `prompt`, `permission`, `notify`, `stop`, `stop-failed`,
    /// `limited` (a failed turn that ended on the account's usage limit:
    /// see `crate::failover`), `end`.
    pub event: String,
    /// The Herdr terminal it runs in (`HC_TERMINAL_ID`), when in Herdr.
    #[serde(default)]
    pub terminal: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub cwd: String,
    /// The prompt (`prompt`), the last answer (`stop`), the notice (`notify`,
    /// `permission`), or why it ended (`end`).
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub at_ms: u64,
    /// A failed turn's error type, as Claude Code's StopFailure says it
    /// (`rate_limit`, `billing_error`, …).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// The agent process that ran the hook (0: not known). Only the
    /// terminal's own agent (Herdr's foreground process) speaks for it: a
    /// `claude -p` run inside a session inherits its terminal, but isn't it.
    #[serde(default)]
    pub pid: u32,
    /// The conversation this one is a copy of, for a `start` whose
    /// transcript says so (`forkedFrom`: Claude Code's "copy to this
    /// account and continue", `/branch`, `--fork-session`). Filled in by
    /// the daemon from the transcript (`copy_of`), not by the hook.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub forked_from: String,
}

/// How many of a transcript's first lines are read for the conversation it
/// was copied from: a copy's first copied entry is its third or fourth line
/// (after its account and request-route lines, maybe a compaction's).
const COPY_HEAD_LINES: usize = 16;

/// The conversation the transcript at `path` was copied from (the session
/// id its first copied entry's `forkedFrom` names). None: it is no copy, or
/// it can't be read. Claude Code writes a copy's entries before its
/// SessionStart hook runs (source `fork`), so its `start` can tell.
pub fn copy_of(path: &str) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    if path.is_empty() {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    BufReader::new(f.take(4 << 20)).lines().take(COPY_HEAD_LINES).map_while(Result::ok).find_map(|l| forked_from_line(&l))
}

/// The session id a transcript line's `forkedFrom` names.
fn forked_from_line(line: &str) -> Option<String> {
    if !line.contains("\"forkedFrom\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    v["forkedFrom"]["sessionId"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Whether an event comes from the terminal's own agent: the hook's agent
/// is the terminal's foreground process (either not known: it is).
pub fn from_terminals_agent(ev: &AgentEvent, foreground_pid: Option<u64>) -> bool {
    match foreground_pid {
        Some(fg) if ev.pid != 0 => u64::from(ev.pid) == fg,
        _ => true,
    }
}

/// A turn the user spoke in that ended, as the session's own hook said. (Herdr
/// doesn't count one that ends with a background job still going.)
const OVER: u64 = u64::MAX;

/// An agent session as its hooks describe it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AgentSession {
    pub terminal: String,
    pub app: String,
    pub session_id: String,
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub cwd: String,
    /// Idle, working, blocked (on a permission or a question), done, exited:
    /// the radar's own vocabulary (`hc::SessionStatus`). Older files said
    /// `waiting` and `ended`; they read the same.
    pub state: crate::hc::SessionStatus,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub prompt_ms: u64,
    /// What it said at the end of its last turn.
    #[serde(default)]
    pub said: String,
    #[serde(default)]
    pub said_ms: u64,
    /// The last notice it raised (a permission it needs, waiting for input).
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub notice_ms: u64,
    /// When its last turn ended on the account's usage limit, until a turn
    /// ends again (0: it didn't): the next that goes through shows the
    /// limit lifted (`crate::daemon::failover::Turn`).
    #[serde(default, skip_serializing_if = "is_zero_ms")]
    pub limited_ms: u64,
    /// The tower on whose instruction it works (`tower-shop`), until the
    /// user speaks there: what it asks at the end of a turn is that tower's
    /// to answer first (`Asks::asked_first`). Empty: the user's words, or
    /// nobody knows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub works_for: String,
    /// The turn (its count) the user spoke in last: theirs, whoever else writes into it. `OVER` once it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users_turn: Option<u64>,
    pub event: String,
    pub event_ms: u64,
    #[serde(default)]
    pub started_ms: u64,
    /// The git worktree the tower gave it for its space, its branch and its
    /// dev port (`crate::worktrees`; from its terminal's labels).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// What an event changed, for the radar and the send queue.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// A new session in this terminal (label it).
    Started,
    /// It took a prompt.
    Prompted,
    /// It needs a person (a permission, a question).
    Waiting,
    /// Its turn ended; what it said.
    Stopped(String),
    /// Its turn ended on its account's usage limit (the message): no
    /// answer, no failure; the tower moves it to another account.
    Limited(String),
    /// The agent ended (the terminal may stay, as a shell).
    Ended,
    Nothing,
}

/// The longest prompt or answer kept (the start and the end of it).
const KEEP_CHARS: usize = 2000;
/// Sessions not heard from in this long are forgotten.
const FORGET_MS: u64 = 7 * 24 * 3600 * 1000;

/// How long the terminal a conversation ended in is remembered, for its resume (`predecessor`).
const ENDED_KEEP_MS: u64 = 24 * 3600 * 1000;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    /// By terminal address.
    sessions: BTreeMap<String, AgentSession>,
    /// The terminal each conversation was last in, once that terminal is
    /// gone (`forget`): by session id, the terminal and when it went.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ended: BTreeMap<String, (String, u64)>,
    /// The tower that opened a session with its first task, by the terminal,
    /// until its first hook event is here (`given`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    opened: BTreeMap<String, String>,
}

pub struct Sessions {
    book: Mutex<Book>,
    path: PathBuf,
}

/// The daemon's registry.
pub fn registry() -> &'static Sessions {
    static R: OnceLock<Sessions> = OnceLock::new();
    R.get_or_init(|| {
        let path = if cfg!(test) {
            std::env::temp_dir().join(format!("tower-sessions-test-{}.json", std::process::id()))
        } else {
            config::state_dir().join("sessions.json")
        };
        Sessions::at(path)
    })
}

/// Where hooks leave events while no daemon runs (read at its start).
pub fn spool_path() -> PathBuf {
    config::state_dir().join("agent-events.jsonl")
}

impl Sessions {
    pub fn at(path: PathBuf) -> Sessions {
        let book = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Sessions { book: Mutex::new(book), path }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The terminal a conversation was in before the one `ev` comes from,
    /// when `ev` is its start in another terminal: the same conversation
    /// (session id) resumed elsewhere (moved to another space's tab, put
    /// back after a restart), or a copy of it going on there (`forked_from`:
    /// a resume Claude Code made a copy of, on another account). That
    /// terminal's work is this one's now
    /// (`daemon::Daemon::carry_over`). None: a new conversation, or one
    /// going on in the same terminal (a failover types its resume into the
    /// terminal it was in). Asked before `apply` takes the event in.
    pub fn predecessor(&self, ev: &AgentEvent) -> Option<String> {
        if ev.event != "start" || ev.session_id.is_empty() || ev.terminal.is_empty() {
            return None;
        }
        let b = self.lock();
        if b.sessions.get(&ev.terminal).is_some_and(|s| s.session_id == ev.session_id) {
            return None;
        }
        // Still listed under another terminal (its end not seen yet), else gone from one lately.
        let was_in = |id: &str| {
            b.sessions
                .values()
                .filter(|s| s.session_id == id && s.terminal != ev.terminal)
                .max_by_key(|s| s.event_ms)
                .map(|s| s.terminal.clone())
                .or_else(|| b.ended.get(id).filter(|(t, _)| *t != ev.terminal).map(|(t, _)| t.clone()))
        };
        // A copy of a conversation goes on with it: where the one it was copied from was.
        was_in(&ev.session_id).or_else(|| Some(ev.forked_from.as_str()).filter(|f| !f.is_empty()).and_then(was_in))
    }

    /// A conversation went on in `to`: the terminal it was in (`from`) is no
    /// longer its own (its entry goes, so it is never taken for it again).
    /// `origin`: the conversation `to`'s is a copy of (`forked_from`), if it is one.
    pub fn moved(&self, from: &str, to: &str, origin: &str) {
        let mut b = self.lock();
        let id = b.sessions.get(to).map(|s| s.session_id.clone()).unwrap_or_default();
        let ours = |s: &str| s == id || (!origin.is_empty() && s == origin);
        let mut changed = false;
        if b.sessions.get(from).is_some_and(|s| id.is_empty() || ours(&s.session_id)) {
            // Whose word it works on goes with it, unless it has a new one there.
            if let Some(was) = b.sessions.remove(from)
                && let Some(s) = b.sessions.get_mut(to)
                && s.works_for.is_empty()
                && s.users_turn.is_none()
            {
                s.works_for = was.works_for;
            }
            changed = true;
        }
        if !id.is_empty() && b.ended.remove(&id).is_some() {
            changed = true;
        }
        if !origin.is_empty() && b.ended.get(origin).is_some_and(|(t, _)| t == from) {
            b.ended.remove(origin);
            changed = true;
        }
        if changed {
            self.save(&b);
        }
    }

    /// Whose words the session in `terminal` works on from here: a tower's
    /// (`Some`: its name) or the user's (`None`), in the turn it is on
    /// (`turn`: its count). A turn the user spoke in stays theirs when a
    /// tower's instruction comes into it as well, until it ends (`OVER`).
    pub fn given(&self, terminal: &str, tower: Option<&str>, turn: Option<u64>) {
        let mut b = self.lock();
        let Some(s) = b.sessions.get_mut(terminal) else {
            // Just opened: none of its hooks has said a word yet.
            if let Some(t) = tower {
                b.opened.insert(terminal.to_string(), t.to_string());
                self.save(&b);
            }
            return;
        };
        match tower {
            Some(_) if turn.is_some() && s.users_turn == turn => return,
            Some(t) => (s.works_for, s.users_turn) = (t.to_string(), None),
            None => (s.works_for, s.users_turn) = (String::new(), turn),
        }
        self.save(&b);
    }

    /// Takes in one event; says what changed.
    pub fn apply(&self, ev: &AgentEvent) -> Change {
        if ev.terminal.is_empty() {
            return Change::Nothing;
        }
        let now = if ev.at_ms > 0 { ev.at_ms } else { crate::history::now_ms() };
        let mut b = self.lock();
        let opened = b.opened.remove(&ev.terminal);
        let s = b.sessions.entry(ev.terminal.clone()).or_default();
        // A copy of the conversation it had (Claude Code went on with it under
        // a new id, as on another account): the same conversation, so what it
        // asked and said stays.
        // (So does one whose conversation was compacted.)
        let forked = ev.event == "start" && !ev.forked_from.is_empty() && ev.forked_from == s.session_id;
        let copy = !ev.session_id.is_empty() && (ev.event == "compact" || forked);
        if copy {
            s.session_id = ev.session_id.clone();
        }
        // Another agent session in the same terminal starts over.
        if !ev.session_id.is_empty() && s.session_id != ev.session_id {
            // Where it works is its terminal's, not the agent session's.
            *s = AgentSession {
                terminal: ev.terminal.clone(),
                session_id: ev.session_id.clone(),
                started_ms: now,
                worktree: s.worktree.take(),
                branch: s.branch.take(),
                port: s.port.take(),
                ..Default::default()
            };
        }
        if let Some(tower) = opened {
            s.works_for = tower;
        }
        // An event older than what we have (a spooled one) only fills gaps.
        let stale = now < s.event_ms;
        s.terminal = ev.terminal.clone();
        if !ev.app.is_empty() {
            s.app = ev.app.clone();
        }
        if !ev.transcript.is_empty() {
            s.transcript = ev.transcript.clone();
        }
        if !ev.cwd.is_empty() {
            s.cwd = ev.cwd.clone();
        }
        if stale {
            return Change::Nothing;
        }
        s.event = ev.event.clone();
        s.event_ms = now;
        let text = keep(&ev.text);
        let change = match ev.event.as_str() {
            "start" => {
                s.state = SessionStatus::Idle;
                s.limited_ms = 0;
                if s.started_ms == 0 {
                    s.started_ms = now;
                }
                Change::Started
            }
            // Its conversation was compacted: it goes on with what it does, or stays idle.
            "compact" => Change::Nothing,
            "prompt" => {
                s.state = SessionStatus::Working;
                s.prompt = text;
                s.prompt_ms = now;
                Change::Prompted
            }
            "permission" | "notify" => {
                s.notice = text;
                s.notice_ms = now;
                // "Waiting for your input" after a finished turn is no question.
                if ev.event == "permission" || s.state == SessionStatus::Working {
                    s.state = SessionStatus::Blocked;
                    Change::Waiting
                } else {
                    Change::Nothing
                }
            }
            "stop" | "stop-failed" => {
                s.state = SessionStatus::Done;
                s.limited_ms = 0;
                s.users_turn = s.users_turn.map(|_| OVER);
                if !text.is_empty() {
                    s.said = text.clone();
                    s.said_ms = now;
                }
                Change::Stopped(text)
            }
            // What it said before stays its last words: the limit's message is none.
            "limited" => {
                s.state = SessionStatus::Done;
                s.limited_ms = now;
                Change::Limited(text)
            }
            "end" => {
                s.state = SessionStatus::Exited;
                Change::Ended
            }
            _ => Change::Nothing,
        };
        b.sessions.retain(|_, s| now.saturating_sub(s.event_ms) < FORGET_MS);
        self.save(&b);
        change
    }

    pub fn get(&self, terminal: &str) -> Option<AgentSession> {
        self.lock().sessions.get(terminal).cloned()
    }

    pub fn all(&self) -> Vec<AgentSession> {
        self.lock().sessions.values().cloned().collect()
    }

    /// The worktree, branch and dev port the tower gave the session in
    /// `terminal` (a session its hooks haven't told of yet isn't made here).
    pub fn place(&self, terminal: &str, worktree: Option<&str>, branch: Option<&str>, port: Option<u16>) {
        let mut b = self.lock();
        let Some(s) = b.sessions.get_mut(terminal) else { return };
        let given = (worktree.map(String::from), branch.map(String::from), port);
        if (s.worktree.clone(), s.branch.clone(), s.port) != given {
            (s.worktree, s.branch, s.port) = given;
            self.save(&b);
        }
    }

    /// The terminal is gone (Herdr removed it): its session goes too, so a
    /// terminal that later gets the same address starts clean.
    pub fn forget(&self, terminal: &str) {
        let mut b = self.lock();
        b.opened.remove(terminal);
        if let Some(s) = b.sessions.remove(terminal) {
            // Its conversation may go on in another terminal: where it was is kept a while.
            let now = crate::history::now_ms();
            if !s.session_id.is_empty() {
                b.ended.insert(s.session_id.clone(), (terminal.to_string(), now));
            }
            b.ended.retain(|_, (_, at)| now.saturating_sub(*at) < ENDED_KEEP_MS);
            self.save(&b);
        }
    }

    /// What the session said at the end of its last turn, if that was after `since_ms`.
    pub fn said_since(&self, terminal: &str, since_ms: u64) -> Option<String> {
        self.get(terminal).filter(|s| s.said_ms >= since_ms && !s.said.is_empty()).map(|s| s.said)
    }

    /// Events hooks left while no daemon ran: into the registry (they're
    /// history now, so nothing fires for them).
    pub fn take_spool(&self, path: &Path) -> usize {
        let Ok(text) = std::fs::read_to_string(path) else { return 0 };
        let _ = std::fs::remove_file(path);
        let mut n = 0;
        for line in text.lines() {
            if let Ok(mut ev) = serde_json::from_str::<AgentEvent>(line) {
                if ev.event == "start" && ev.forked_from.is_empty() {
                    ev.forked_from = copy_of(&ev.transcript).unwrap_or_default();
                }
                self.apply(&ev);
                n += 1;
            }
        }
        n
    }

    fn save(&self, b: &Book) {
        let tmp = self.path.with_extension(format!("json.{}.tmp", std::process::id()));
        if let Ok(bytes) = serde_json::to_vec_pretty(b)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// The start and the end of a long text.
fn keep(text: &str) -> String {
    let text = text.trim();
    let n = text.chars().count();
    if n <= KEEP_CHARS {
        return text.to_string();
    }
    let head: String = text.chars().take(KEEP_CHARS / 2).collect();
    let tail: String = text.chars().skip(n - KEEP_CHARS / 2).collect();
    format!("{head} … {tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: &str, text: &str, at: u64) -> AgentEvent {
        AgentEvent {
            app: "claude-code".into(),
            event: event.into(),
            terminal: "t5".into(),
            session_id: "s1".into(),
            cwd: "/w/app".into(),
            text: text.into(),
            at_ms: at,
            ..Default::default()
        }
    }

    fn reg() -> (Sessions, PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("tower-sessions-{}-{n}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        (Sessions::at(p.clone()), p)
    }

    #[test]
    fn a_conversation_resumed_in_another_terminal_knows_where_it_was() {
        let (r, p) = reg();
        let at = |e: &str, terminal: &str, session: &str, t: u64| AgentEvent { terminal: terminal.into(), session_id: session.into(), ..ev(e, "", t) };
        r.apply(&at("start", "t5", "s1", 100));
        r.apply(&at("stop", "t5", "s1", 200));
        // Its terminal ended (moved to another space's tab), then it is resumed in t9.
        r.forget("t5");
        let resumed = at("start", "t9", "s1", 300);
        assert_eq!(r.predecessor(&resumed).as_deref(), Some("t5"));
        r.apply(&resumed);
        r.moved("t5", "t9", "");
        assert_eq!(r.predecessor(&resumed), None, "taken once: t9 is its terminal now");
        // Still listed under its old terminal (its end not seen yet): that one.
        r.apply(&at("start", "t6", "s2", 400));
        assert_eq!(r.predecessor(&at("start", "t7", "s2", 500)).as_deref(), Some("t6"));
        // A failover types the resume into the terminal it was in: nothing moved. A new conversation: none.
        assert_eq!(r.predecessor(&at("start", "t6", "s2", 600)), None);
        assert_eq!(r.predecessor(&at("start", "t8", "s3", 600)), None);
        // Only a start is a resume: a prompt from a terminal that took over isn't.
        assert_eq!(r.predecessor(&at("prompt", "t7", "s2", 700)), None);
        // Where an ended conversation was is kept in the file.
        r.forget("t6");
        assert_eq!(Sessions::at(p.clone()).predecessor(&at("start", "t7", "s2", 800)).as_deref(), Some("t6"));
        let _ = std::fs::remove_file(&p);
    }

    /// Whose word a session works on: the tower's that opened it or told it something, until the
    /// user speaks there, and then the user's for that whole turn. Kept in the file, and through
    /// a move to another terminal; its own prompts and turns change nothing.
    #[test]
    fn a_session_works_for_whoever_spoke_to_it_last() {
        let (r, p) = reg();
        let of = |r: &Sessions, t: &str| r.get(t).map(|s| s.works_for).unwrap();
        // Opened by a tower with its first task, before any of its hooks said a word.
        r.given("t5", Some("tower-harbour"), None);
        let r = { drop(r); Sessions::at(p.clone()) };
        r.apply(&ev("start", "", 100));
        r.apply(&ev("prompt", "Sort the boat list.", 110));
        r.apply(&ev("stop", "Sorted.", 120));
        assert_eq!(of(&r, "t5"), "tower-harbour");
        // The user speaks there: theirs, also when the tower's instruction comes into that turn.
        r.given("t5", None, Some(2));
        r.given("t5", Some("tower-harbour"), Some(2));
        assert_eq!(of(&r, "t5"), "");
        // The tower's next instruction starts a turn of its own.
        r.given("t5", Some("tower-harbour"), Some(3));
        assert_eq!(of(&Sessions::at(p.clone()), "t5"), "tower-harbour", "also after a restart");
        // The user joins in later in that turn: theirs.
        r.given("t5", None, Some(3));
        assert_eq!(of(&r, "t5"), "");
        // Something still runs as that turn ends, so Herdr doesn't count it: over all the same.
        r.given("t5", Some("tower-harbour"), Some(3));
        assert_eq!(of(&r, "t5"), "", "it goes on");
        r.apply(&ev("stop", "Sorted, and the labels are printing.", 130));
        assert_eq!(of(&r, "t5"), "", "their word was the last one");
        r.given("t5", Some("tower-harbour"), Some(3));
        assert_eq!(of(&r, "t5"), "tower-harbour");
        // It goes on in another terminal: with whose word it works on.
        r.given("t5", Some("tower-harbour"), Some(4));
        r.apply(&AgentEvent { terminal: "t9".into(), ..ev("start", "", 200) });
        r.moved("t5", "t9", "");
        assert_eq!(of(&r, "t9"), "tower-harbour");
        // One that was opened and closed again before it said a word leaves nothing behind.
        r.given("t12", Some("tower-harbour"), None);
        r.forget("t12");
        r.apply(&AgentEvent { terminal: "t12".into(), session_id: "s12".into(), ..ev("start", "", 300) });
        assert_eq!(of(&r, "t12"), "");
        let _ = std::fs::remove_file(&p);
    }

    /// Where a session works (its worktree, its dev port) is its
    /// terminal's: kept through another agent session in the same terminal,
    /// in the file, and gone with the terminal.
    #[test]
    fn a_turn_at_the_usage_limit_is_no_answer_and_no_failure() {
        let (r, _) = reg();
        let t0 = crate::history::now_ms();
        r.apply(&ev("prompt", "fix the login bug", t0));
        r.apply(&ev("stop", "Looked at the login form.", t0 + 10));
        let change = r.apply(&ev("limited", "You've hit your 5-hour limit · resets 3pm", t0 + 20));
        assert_eq!(change, Change::Limited("You've hit your 5-hour limit · resets 3pm".into()));
        let s = r.get("t5").unwrap();
        assert_eq!((s.event.as_str(), s.said.as_str(), s.state), ("limited", "Looked at the login form.", SessionStatus::Done), "its last words stay its own");
        // It stays a session whose last turn ended on the limit through a notice, until a turn ends again.
        assert_eq!(s.limited_ms, t0 + 20);
        r.apply(&ev("permission", "Claude needs your permission to use Bash", t0 + 30));
        assert_eq!(r.get("t5").unwrap().limited_ms, t0 + 20);
        r.apply(&ev("stop", "Fixed it.", t0 + 40));
        assert_eq!(r.get("t5").unwrap().limited_ms, 0);
        r.apply(&ev("limited", "You've hit your 5-hour limit · resets 3pm", t0 + 50));
        r.apply(&ev("start", "", t0 + 60));
        assert_eq!(r.get("t5").unwrap().limited_ms, 0, "a new conversation in the terminal: its own");
    }

    #[test]
    fn what_the_tower_gave_a_session_is_kept_with_it() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        r.place("t5", Some("/w/.tower-worktrees/shop/app"), Some("shop/app"), Some(3004));
        assert!(r.get("t5").is_none(), "its hooks haven't told of it yet: nothing is made up");
        r.apply(&ev("start", "", t0));
        r.place("t5", Some("/w/.tower-worktrees/shop/app"), Some("shop/app"), Some(3004));
        let s = r.get("t5").unwrap();
        assert_eq!((s.worktree.as_deref(), s.branch.as_deref(), s.port), (Some("/w/.tower-worktrees/shop/app"), Some("shop/app"), Some(3004)));
        // Another agent session in that terminal (`/clear`, a restart): the same place.
        let mut again = ev("start", "", t0 + 10);
        again.session_id = "s2".into();
        r.apply(&again);
        let s = r.get("t5").unwrap();
        assert_eq!((s.session_id.as_str(), s.worktree.as_deref(), s.port), ("s2", Some("/w/.tower-worktrees/shop/app"), Some(3004)));
        // Kept across a restart of the voice, and `tower sessions` carries it.
        let back = Sessions::at(p.clone());
        assert_eq!(back.get("t5").unwrap().port, Some(3004));
        let v = serde_json::to_value(back.get("t5").unwrap()).unwrap();
        assert_eq!((v["worktree"].as_str(), v["branch"].as_str(), v["port"].as_u64()), (Some("/w/.tower-worktrees/shop/app"), Some("shop/app"), Some(3004)));
        // One that was given nothing says nothing of it.
        r.apply(&AgentEvent { terminal: "t6".into(), ..ev("start", "", t0) });
        assert!(serde_json::to_value(r.get("t6").unwrap()).unwrap().get("worktree").is_none());
        r.forget("t5");
        assert!(r.get("t5").is_none());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_turn_from_prompt_to_answer() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        assert_eq!(r.apply(&ev("start", "", t0)), Change::Started);
        assert_eq!(r.apply(&ev("prompt", "fix the login", t0 + 1)), Change::Prompted);
        assert_eq!(r.get("t5").unwrap().state, SessionStatus::Working);
        assert_eq!(r.apply(&ev("notify", "Claude needs your permission to use Bash", t0 + 2)), Change::Waiting);
        assert_eq!(r.apply(&ev("stop", "Fixed it; tests pass.", t0 + 3)), Change::Stopped("Fixed it; tests pass.".into()));
        let s = r.get("t5").unwrap();
        assert_eq!((s.state.word(), s.prompt.as_str(), s.said.as_str()), ("done", "fix the login", "Fixed it; tests pass."));
        assert_eq!(r.said_since("t5", t0), Some("Fixed it; tests pass.".into()));
        assert_eq!(r.said_since("t5", t0 + 10), None);
        // Kept across a restart.
        assert_eq!(Sessions::at(p.clone()).get("t5").unwrap().said, "Fixed it; tests pass.");
        // An idle reminder after the turn is no question.
        assert_eq!(r.apply(&ev("notify", "Claude is waiting for your input", t0 + 4)), Change::Nothing);
        let _ = std::fs::remove_file(p);
    }

    /// A long turn's conversation is compacted on the way: the session works
    /// on, and what it says of itself then still counts. After a turn, it stays done.
    #[test]
    fn a_compaction_leaves_the_session_as_it_is() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        r.apply(&ev("start", "", t0));
        r.apply(&ev("prompt", "paint the boat shed", t0 + 1));
        assert_eq!(r.apply(&ev("compact", "", t0 + 2)), Change::Nothing);
        let s = r.get("t5").unwrap();
        assert_eq!((s.state, s.prompt.as_str(), s.event_ms), (SessionStatus::Working, "paint the boat shed", t0 + 2));
        assert_eq!(r.apply(&ev("notify", "Claude needs your permission to use Bash", t0 + 3)), Change::Waiting);
        r.apply(&ev("stop", "Painted.", t0 + 4));
        r.apply(&AgentEvent { session_id: "s2".into(), ..ev("compact", "", t0 + 5) });
        let s = r.get("t5").unwrap();
        assert_eq!((s.state, s.said.as_str(), s.session_id.as_str()), (SessionStatus::Done, "Painted.", "s2"));
        // One that doesn't say which conversation it is: it stays the one it was.
        r.apply(&AgentEvent { session_id: String::new(), ..ev("compact", "", t0 + 6) });
        assert_eq!(r.get("t5").unwrap().session_id, "s2");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_new_session_in_the_terminal_starts_clean() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        r.apply(&ev("stop", "old answer", t0));
        let mut e = ev("start", "", t0 + 1);
        e.session_id = "s2".into();
        r.apply(&e);
        let s = r.get("t5").unwrap();
        assert_eq!((s.session_id.as_str(), s.said.as_str()), ("s2", ""));
        r.forget("t5");
        assert!(r.get("t5").is_none());
        let _ = std::fs::remove_file(p);
    }

    /// A copy's transcript as Claude Code writes it when a conversation goes
    /// on on another account as a copy: its account and request-route lines
    /// first, then the copied entries, each naming the one it came from.
    fn copy_transcript(from: &str, to: &str) -> String {
        [
            format!(r#"{{"type":"session-owner","accountUuid":"a-2","organizationUuid":"o-2","via":"login","sessionId":"{to}"}}"#),
            format!(r#"{{"type":"api-request-route","provider":"anthropic","credential":"login","sessionId":"{to}"}}"#),
            format!(r#"{{"parentUuid":null,"type":"user","message":{{"role":"user","content":"fix the login bug"}},"uuid":"m-1","sessionId":"{to}","forkedFrom":{{"sessionId":"{from}","messageUuid":"m-1"}}}}"#),
            format!(r#"{{"parentUuid":"m-1","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"Looking."}}]}},"uuid":"m-2","sessionId":"{to}","forkedFrom":{{"sessionId":"{from}","messageUuid":"m-2"}}}}"#),
        ]
        .join("\n")
            + "\n"
    }

    #[test]
    fn a_copy_names_the_conversation_it_was_copied_from() {
        let dir = std::env::temp_dir().join(format!("tower-copy-of-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("s2.jsonl");
        std::fs::write(&copy, copy_transcript("s1", "s2")).unwrap();
        assert_eq!(copy_of(copy.to_str().unwrap()).as_deref(), Some("s1"));
        // Its own conversation (no entry was copied), none, or one that isn't there: no copy.
        let own = dir.join("s1.jsonl");
        std::fs::write(&own, "{\"type\":\"session-owner\",\"sessionId\":\"s1\"}\n{\"type\":\"user\",\"sessionId\":\"s1\"}\n").unwrap();
        assert_eq!(copy_of(own.to_str().unwrap()), None);
        assert_eq!(copy_of(""), None);
        assert_eq!(copy_of(dir.join("gone.jsonl").to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// At a usage limit the tower resumes a session on another account in its
    /// own terminal. A Claude Code that stops at its account dialog goes on
    /// in a copy there (a new session id whose entries name the old one): the
    /// same conversation, so what it asked and said stays its own. A new
    /// conversation in that terminal still starts clean.
    #[test]
    fn a_copy_of_the_conversation_in_its_own_terminal_goes_on_as_it() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        r.apply(&ev("start", "", t0));
        r.apply(&ev("prompt", "fix the login bug", t0 + 1));
        r.apply(&ev("stop", "Looked at the login form.", t0 + 2));
        let started = r.get("t5").unwrap().started_ms;
        let copy = AgentEvent { session_id: "s2".into(), forked_from: "s1".into(), ..ev("start", "", t0 + 3) };
        assert_eq!(r.predecessor(&copy), None, "it stays in its terminal: nothing to carry over");
        assert_eq!(r.apply(&copy), Change::Started, "its terminal's label follows the new id");
        let s = r.get("t5").unwrap();
        assert_eq!(
            (s.session_id.as_str(), s.prompt.as_str(), s.said.as_str(), s.started_ms),
            ("s2", "fix the login bug", "Looked at the login form.", started)
        );
        // A copy of another conversation than the one here, or a new one: clean.
        let other = AgentEvent { session_id: "s3".into(), forked_from: "s9".into(), ..ev("start", "", t0 + 4) };
        r.apply(&other);
        assert_eq!(r.get("t5").map(|s| (s.session_id, s.said)), Some(("s3".to_string(), String::new())));
        let _ = std::fs::remove_file(p);
    }

    /// A copy that goes on in another terminal (a resume put back on another
    /// account, in a new tab) carries the work of the terminal its original
    /// was in, as a resume of the same id does.
    #[test]
    fn a_copy_in_another_terminal_knows_where_its_original_was() {
        let (r, p) = reg();
        let at = |terminal: &str, session: &str, from: &str, t: u64| AgentEvent {
            terminal: terminal.into(),
            session_id: session.into(),
            forked_from: from.into(),
            ..ev("start", "", t)
        };
        r.apply(&at("t5", "s1", "", 100));
        r.forget("t5");
        let copy = at("t9", "s2", "s1", 200);
        assert_eq!(r.predecessor(&copy).as_deref(), Some("t5"));
        r.apply(&copy);
        r.moved("t5", "t9", "s1");
        assert_eq!(r.predecessor(&at("t10", "s3", "s1", 250)), None, "taken once: its original went on in t9");
        // Its own id, where known, first: a copy whose original ran in t6 that was itself resumed in t7.
        r.apply(&at("t6", "s4", "", 300));
        r.apply(&at("t7", "s5", "", 310));
        r.forget("t7");
        assert_eq!(r.predecessor(&at("t8", "s5", "s4", 400)).as_deref(), Some("t7"));
        // A copy of nothing known: none.
        assert_eq!(r.predecessor(&at("t8", "s7", "s8", 500)), None);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn spooled_events_fill_in_but_never_go_back() {
        let (r, p) = reg();
        let t0 = crate::history::now_ms();
        r.apply(&ev("stop", "newest", t0 + 5));
        let spool = p.with_extension("spool.jsonl");
        std::fs::write(&spool, serde_json::to_string(&ev("prompt", "older", t0)).unwrap() + "\n").unwrap();
        assert_eq!(r.take_spool(&spool), 1);
        assert_eq!(r.get("t5").unwrap().state, SessionStatus::Done);
        assert!(!spool.exists());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_nested_agent_is_not_the_terminal() {
        let mut e = ev("end", "", 1);
        e.pid = 52490;
        assert!(!from_terminals_agent(&e, Some(48435)), "a claude -p run inside the session");
        e.pid = 48435;
        assert!(from_terminals_agent(&e, Some(48435)));
        assert!(from_terminals_agent(&e, None), "foreground not known");
        e.pid = 0;
        assert!(from_terminals_agent(&e, Some(48435)), "pid not known");
    }

    #[test]
    fn long_texts_keep_both_ends() {
        let long = "a".repeat(3000) + "END";
        let k = keep(&long);
        assert!(k.chars().count() < 2100 && k.ends_with("END"));
    }

    #[test]
    fn events_without_a_terminal_are_ignored() {
        let (r, p) = reg();
        let mut e = ev("prompt", "x", 1);
        e.terminal.clear();
        assert_eq!(r.apply(&e), Change::Nothing);
        let _ = std::fs::remove_file(p);
    }
}
