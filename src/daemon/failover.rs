//! Moving work off a Claude account at its usage limit, in the daemon (see
//! `crate::failover`).
//!
//! - **What tells of a limit.** An agent session's StopFailure hook (space
//!   sessions, reviewers, the planner: `Request::Agent`, read as the event
//!   `limited`), and a tower's own (the main tower's, each space tower's:
//!   `Request::Limited` from `tower hook claude-failed`).
//! - **The move** (`limited` → `move_one`, in a thread): the account it ran
//!   on is marked out, the next one with usage is picked, and the session
//!   is resumed on it in its own terminal (`Hands`: Herdr keeps the
//!   terminal, the tower ends its `claude`, and types the resume into the
//!   shell Herdr left). A session then gets what it was doing once more
//!   through the queue (a quiet note: it waits its turn); a tower gets its
//!   unfinished prompt again, as it was. The user is told in one line (a
//!   chat message of kind `account`).
//! - **Meanwhile** (`holds`) the agenda leaves its task alone: the limit is
//!   no failure, and the session's next turn says how it went.
//! - **Every account out.** The session waits in the book, and one card
//!   (`Decisions::offer_accounts`) says when the first account resets.
//!   Every `TICK` the tower looks again: a session whose own account is
//!   back is told to go on; one that can move is moved. The card follows
//!   what still waits, and stops when nothing does. "Leave them stopped"
//!   lets them go.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::state::lock;
use crate::accounts::{Account, Usage};
use crate::failover::{self, Book, Limit, Moved, Pick, Waiting};
use crate::{hc, usage};

/// How often the sessions that wait for an account are looked at.
const TICK: Duration = Duration::from_secs(30);
/// How long the shell Herdr leaves may take to come up, and the resumed session to start.
const SHELL_WAIT_MS: u64 = 15_000;
const START_WAIT_MS: u64 = 45_000;

/// A session at its limit, as a hook tells of it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Hit {
    /// Its terminal (`HC_TERMINAL_ID`).
    pub terminal: String,
    pub session_id: String,
    pub transcript: String,
    pub cwd: String,
    /// StopFailure's `error` and the message Claude Code showed.
    pub error: String,
    pub text: String,
    /// The tower it is (`tower`, `tower-<space>`), when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tower: Option<String>,
    /// What it was doing: its last prompt.
    pub prompt: String,
}

/// What failing over needs of Herdr, the mod and the rest of the tower.
pub trait Hands: Send + Sync {
    fn get(&self, address: &str) -> Option<Value>;
    /// Herdr keeps the terminal as a shell when its program dies (or stops keeping it).
    fn keep(&self, address: &str, on: bool) -> Result<()>;
    /// Ends the session's program at once (its turn is over: nothing is lost).
    fn end(&self, pid: u32) -> Result<()>;
    fn type_line(&self, address: &str, line: &str) -> Result<()>;
    /// Past a first-run question in a folder the session already worked in, until it is ready.
    fn settle(&self, address: &str);
    fn account_of(&self, t: &Value) -> Option<String>;
    fn accounts(&self) -> Result<(Vec<Account>, std::collections::BTreeMap<String, Usage>)>;
    fn cca(&self) -> Option<String>;
    /// What a session took last (its hooks).
    fn last_prompt(&self, address: &str) -> String;
    /// A quiet note for a session, through the queue, ahead of what waits for it there.
    fn note_session(&self, address: &str, text: &str) -> Result<()>;
    /// The session is the queue's again (it held what waited for it meanwhile).
    fn released(&self, address: &str);
    /// A tower's prompt, typed as the tower types its notes.
    fn note_tower(&self, name: &str, address: &str, space: Option<&str>, text: &str) -> Result<()>;
    /// The line the user is told.
    fn tell(&self, entry: crate::history::Entry);
    fn sleep(&self, ms: u64);
    fn now(&self) -> u64;
    /// Whether the tower leaves this terminal alone (a test session for the real tower, the rest for a test one).
    fn left_alone(&self, t: &Value) -> bool;
    /// Every account's MCP servers, as last read (`crate::mcps`).
    fn mcps(&self) -> crate::mcps::Map;
    /// The MCP servers a session used, by tool key: from `transcript`, else its registry's.
    fn used_mcps(&self, address: &str, transcript: &str) -> Vec<String>;
    /// The last lines of a session's screen.
    fn screen(&self, address: &str) -> String;
    /// The plan's usage as Claude Code last counted it for the account a terminal's session runs on.
    fn counted(&self, t: &Value) -> Option<failover::Counted>;
}

/// A turn that went through (`stop`), as `Failover::worked` reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub terminal: String,
    /// When its prompt came (0: not known).
    pub prompted_ms: u64,
    /// When the session's turn before this one ended on the usage limit (0: it didn't).
    pub limited_ms: u64,
    /// Its transcript: the model of its last reply, for a model's limit (`failover::last_model`).
    pub transcript: String,
    /// Its terminal, as Herdr had it at the hook (None: asked then).
    pub t: Option<Value>,
}

impl Turn {
    /// The turn a hook event ended, if it went through: a Claude Code
    /// session's `stop` the registry took (`change`), with the session as
    /// the registry had it before (`before`) and has it now (`after`).
    pub fn of(event: &super::sessions::AgentEvent, change: &super::sessions::Change, before: Option<&super::sessions::AgentSession>, after: Option<&super::sessions::AgentSession>) -> Option<Turn> {
        let went = event.event == "stop" && event.app == "claude-code" && matches!(change, super::sessions::Change::Stopped(_));
        // Its last words the limit's message: it didn't go through, whatever the hook says.
        let limited = failover::limit_of(&event.error, &event.text, event.at_ms).is_some();
        (went && !limited).then(|| Turn {
            terminal: event.terminal.clone(),
            prompted_ms: after.map_or(0, |s| s.prompt_ms),
            limited_ms: before.map_or(0, |s| s.limited_ms),
            transcript: event.transcript.clone(),
            t: None,
        })
    }
}

#[derive(Clone)]
pub struct Failover {
    book: Arc<Mutex<Book>>,
    path: PathBuf,
    decisions: super::decisions::Decisions,
    hands: Arc<dyn Hands>,
    /// The terminals being moved now.
    moving: Arc<Mutex<BTreeSet<String>>>,
    /// One look at the waiting at a time.
    busy: Arc<Mutex<()>>,
    /// Something changed: the accounts' board is looked at again now (`publish_to`).
    kick: Arc<(Mutex<bool>, Condvar)>,
    /// The windows the mod records as spent (not refilled), by account and
    /// reset: when the tower first saw each so (`note_usage`). An account out
    /// by them alone was out since then.
    seen: Arc<Mutex<BTreeMap<String, BTreeMap<u64, u64>>>>,
}

static RUNNING: OnceLock<Failover> = OnceLock::new();

/// The daemon's, once it runs (None in a command, and in tests).
pub fn get() -> Option<&'static Failover> {
    RUNNING.get()
}

/// The session is moving to another account, or waits for one: what it
/// was doing isn't judged meanwhile (its next turn says how it went).
pub fn holds(address: &str) -> bool {
    get().is_some_and(|f| f.holding(address))
}

/// A session at its account's usage limit: the failover moves it or it
/// waits for an account (`holds`), or, while the failover runs, the bottom
/// of its screen says so ("You've hit your weekly limit · resets …") before
/// the hook that tells the failover has come in. That is no error, and
/// nothing for the user to look at in Herdr: the failover says in one line
/// what happens (13 Nov: "stuck on an error" alerts and a "can't read" card,
/// seconds before the sessions moved).
pub fn at_limit(address: &str) -> bool {
    if holds(address) {
        return true;
    }
    if get().is_none() {
        return false;
    }
    hc::screen(address).is_ok_and(|o| o.code == 0 && limit_on_screen(&o.stdout))
}

/// The last lines of a screen show a usage limit (`failover::limit_of`);
/// what scrolled up from the conversation doesn't count.
pub fn limit_on_screen(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(12)..].join("\n");
    failover::limit_of("", &tail, crate::history::now_ms()).is_some()
}

fn program(t: &Value) -> String {
    t["foreground"]["argv"][0].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string()
}

/// Ends the program `pid` in `address`, and waits for the shell Herdr leaves in its place.
pub(super) fn end_for_a_shell(h: &dyn Hands, address: &str, pid: u32) -> Result<()> {
    h.keep(address, true)?;
    h.end(pid)?;
    let mut waited = 0;
    loop {
        match h.get(address) {
            Some(t) if crate::reopen::kept_shell(&t) => return Ok(()),
            Some(t) if t["state"] != "live" => bail!("its terminal ended instead of keeping a shell"),
            None => bail!("its terminal is gone"),
            _ if waited >= SHELL_WAIT_MS => bail!("no shell came up in its terminal"),
            _ => {}
        }
        h.sleep(300);
        waited += 300;
    }
}

/// Waits for the session resumed in `address`, past its first-run question (`at`: " on work", for the words).
pub(super) fn started(h: &dyn Hands, address: &str, at: &str) -> Result<()> {
    let mut waited = 0;
    loop {
        let t = h.get(address);
        if t.as_ref().is_some_and(|t| program(t) == "claude") {
            break;
        }
        if t.as_ref().is_none_or(|t| t["state"] != "live") {
            bail!("its terminal ended as the session started{at}");
        }
        if waited >= START_WAIT_MS {
            bail!("the session didn't start again{at}");
        }
        h.sleep(500);
        waited += 500;
    }
    h.settle(address);
    Ok(())
}

/// Herdr and the rest of the tower, for another part that resumes a session in its terminal.
pub(super) fn hands(sendq: super::sendq::SendQueue) -> Arc<dyn Hands> {
    Arc::new(Real { sendq })
}

impl Failover {
    pub fn open(decisions: super::decisions::Decisions, sendq: super::sendq::SendQueue) -> Failover {
        Failover::with(failover::path(), decisions, Arc::new(Real { sendq }))
    }

    pub fn with(path: PathBuf, decisions: super::decisions::Decisions, hands: Arc<dyn Hands>) -> Failover {
        let book = failover::load_from(&path);
        Failover {
            book: Arc::new(Mutex::new(book)),
            path,
            decisions,
            hands,
            moving: Arc::default(),
            busy: Arc::default(),
            kick: Arc::default(),
            seen: Arc::default(),
        }
    }

    /// Runs it: the tick that looks at what waits for an account.
    pub fn start(&self) {
        let _ = RUNNING.set(self.clone());
        let me = self.clone();
        let _ = thread::Builder::new().name("failover".into()).spawn(move || {
            loop {
                thread::sleep(TICK);
                me.tick();
            }
        });
    }

    fn save(&self, b: &Book) {
        if let Err(e) = failover::save_to(&self.path, b) {
            eprintln!("[failover] {}: {e:#}", self.path.display());
        }
        self.kick();
    }

    fn set_moving(&self, address: &str, on: bool) {
        {
            let mut m = lock(&self.moving);
            if on {
                m.insert(address.to_string());
            } else {
                m.remove(address);
            }
        }
        self.kick();
    }

    /// The board is looked at again now, not at the next `usage::LOOK`.
    fn kick(&self) {
        let (flag, cv) = &*self.kick;
        *lock(flag) = true;
        cv.notify_all();
    }

    /// Each account's usage and what the tower found of it (`crate::usage`).
    /// None: the accounts mod didn't answer.
    pub fn board(&self) -> Option<usage::Board> {
        let (list, used) = self.hands.accounts().ok()?;
        let moving: Vec<String> = lock(&self.moving).iter().cloned().collect();
        let now = self.hands.now();
        let book = {
            let mut b = lock(&self.book);
            if b.note_spent(&used, now) {
                self.save(&b);
            }
            b.clone()
        };
        self.note_usage(&book, &used, now);
        Some(usage::board(&list, &used, &book, &moving, now))
    }

    /// When each window the mod records as spent (and that wasn't found
    /// refilled) was first seen so; those no longer spent are forgotten.
    fn note_usage(&self, book: &Book, usage: &BTreeMap<String, Usage>, now: u64) {
        let mut seen = lock(&self.seen);
        for (name, u) in usage {
            let spent: Vec<u64> = u.spent(now).into_iter().filter(|r| !failover::refilled_window(book, name, Some(*r))).collect();
            let at = seen.entry(name.clone()).or_default();
            at.retain(|r, _| spent.contains(r));
            for r in spent {
                at.entry(r).or_insert(now);
            }
        }
        seen.retain(|name, at| usage.contains_key(name) && !at.is_empty());
    }

    /// Keeps the state's `accounts` current: every `usage::LOOK`, and at
    /// once when the failover changes something (an account found out, a
    /// session moving, moved, or waiting). Written only when it changed.
    pub fn publish_to(&self, shared: super::state::Shared) {
        let me = self.clone();
        let _ = thread::Builder::new().name("accounts".into()).spawn(move || {
            loop {
                if let Some(b) = me.board() {
                    let v = serde_json::to_value(&b).unwrap_or_default();
                    shared.update(|s| {
                        if s.accounts != v {
                            s.accounts = v;
                        }
                    });
                }
                let (flag, cv) = &*me.kick;
                let mut kicked = lock(flag);
                if !*kicked {
                    kicked = cv.wait_timeout(kicked, usage::LOOK).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
                }
                *kicked = false;
            }
        });
    }

    pub fn holding(&self, address: &str) -> bool {
        lock(&self.moving).contains(address) || lock(&self.book).waiting.iter().any(|w| w.address == address)
    }

    /// A session (or a tower) hit its usage limit. Whether the tower takes
    /// it on: it moves (in a thread), or waits for an account. False: it
    /// isn't a limit, nor a Claude session here the tower runs.
    pub fn limited(&self, hit: Hit) -> Value {
        let now = self.hands.now();
        let Some(limit) = failover::limit_of(&hit.error, &hit.text, now) else {
            return json!({ "moving": false, "why": "not a usage limit" });
        };
        let address = hit.terminal.trim().to_string();
        let t = match self.hands.get(&address).filter(|t| t["state"] == "live") {
            Some(t) if !address.contains('/') && t["machine"].is_null() => t,
            _ => return json!({ "moving": false, "why": "no live terminal of this machine" }),
        };
        if self.hands.left_alone(&t) {
            return json!({ "moving": false, "why": "a session this tower leaves alone" });
        }
        if program(&t) != "claude" && hc::agent_app(&t).as_deref() != Some("claude-code") {
            return json!({ "moving": false, "why": "no Claude Code session" });
        }
        if lock(&self.moving).contains(&address) {
            return json!({ "moving": true, "why": "already moving" });
        }
        let (list, usage) = match self.hands.accounts() {
            Ok(l) => l,
            Err(e) => return json!({ "moving": false, "why": format!("the accounts mod didn't answer: {e:#}") }),
        };
        if list.is_empty() {
            eprintln!("[failover] {address} hit its {}, and there is no other account: the accounts mod (cca) isn't installed", limit.what);
            return json!({ "moving": false, "why": "no accounts" });
        }
        let from = self.hands.account_of(&t).unwrap_or_else(|| list[0].name.clone());
        let until = limit.resets_ms.or_else(|| usage.get(&from).and_then(|u| failover::window_reset(&limit, u, now).or_else(|| u.spent_until(now))));
        // The MCP servers it used: where it goes should have them connected too (`mcps::lost`).
        let uses = self.hands.used_mcps(&address, &hit.transcript);
        let map = self.hands.mcps();
        let (pick, lost) = {
            let mut b = lock(&self.book);
            b.mark_out(&from, &limit, until, now);
            let picked = failover::pick_keeping(&list, &usage, &b, Some(&from), now, &|to| crate::mcps::lost(&map, &from, to, &uses));
            self.save(&b);
            picked
        };
        // A tower's space: as the brains know it, else as its own folder's card says.
        let space = crate::spaces::space_of(&t)
            .or_else(|| hit.tower.as_deref().and_then(super::brains::space_of))
            .or_else(|| hit.tower.as_deref().and_then(crate::brains::card_of).map(|c| c.space));
        let name = hc::name(&t).unwrap_or(&address).to_string();
        let prompt = if hit.prompt.trim().is_empty() { self.hands.last_prompt(&address) } else { hit.prompt.clone() };
        eprintln!(
            "[failover] {address} ({name}) hit the {from} account's {}{}: {pick:?}{}",
            limit.what,
            until.map(|u| format!(", out until {}", failover::when(u, now))).unwrap_or_default(),
            if lost.is_empty() { String::new() } else { format!(", losing {}", lost.join(", ")) }
        );
        match pick {
            Pick::To(to) => {
                self.set_moving(&address, true);
                let me = self.clone();
                let answer = json!({ "moving": true, "from": from, "to": to, "lost": lost });
                let _ = thread::Builder::new().name("failover-move".into()).spawn(move || {
                    me.carry(&address, &hit, &name, space, &from, &to, &limit, until, &prompt, &lost);
                    me.set_moving(&address, false);
                    me.hands.released(&address);
                });
                answer
            }
            Pick::AllOut { first } => {
                self.wait(
                    Waiting {
                        address: address.clone(),
                        name,
                        space,
                        tower: hit.tower.clone(),
                        account: from.clone(),
                        since_ms: now,
                        limit,
                        prompt,
                        uses,
                    },
                    first,
                );
                json!({ "moving": false, "waiting": true, "from": from })
            }
            Pick::NoAccounts => json!({ "moving": false, "why": "no accounts" }),
        }
    }

    /// Moves it, sends what it was doing again and tells the user (or
    /// why it couldn't).
    #[allow(clippy::too_many_arguments)]
    fn carry(
        &self,
        address: &str,
        hit: &Hit,
        name: &str,
        space: Option<String>,
        from: &str,
        to: &str,
        limit: &Limit,
        until: Option<u64>,
        prompt: &str,
        lost: &[String],
    ) {
        let now = self.hands.now();
        let who = failover::called(name, space.as_deref(), hit.tower.as_deref());
        let done = self.move_one(address, hit, to);
        let mut m = Moved {
            at_ms: now,
            address: address.to_string(),
            name: name.to_string(),
            space: space.clone(),
            tower: hit.tower.clone(),
            from: from.to_string(),
            to: to.to_string(),
            session_id: hit.session_id.clone(),
            how: "moved".into(),
            why: String::new(),
            lost: lost.to_vec(),
        };
        let (line, status) = match &done {
            // A server it used that `to` lacks is said with the move.
            Ok(()) => (format!("{}{}", failover::told(&who, from, to, limit, until, now), failover::lost_words(to, lost)), "moved"),
            Err(e) => {
                (m.how, m.why) = ("failed".into(), format!("{e:#}"));
                (format!("{} hit {from}'s {} and couldn't move to {to}: {e:#}.", failover::opening(&who), limit.what), "failed")
            }
        };
        eprintln!("[failover] {line}");
        {
            let mut b = lock(&self.book);
            b.moved(m);
            self.save(&b);
        }
        self.hands.tell(crate::history::Entry {
            kind: "account".into(),
            status: Some(status.into()),
            text: line,
            session: Some(address.to_string()),
            name: Some(name.to_string()),
            space: space.clone(),
            account: Some(if done.is_ok() { to } else { from }.to_string()),
            ..Default::default()
        });
        if done.is_ok() {
            self.go_on(address, name, space.as_deref(), hit.tower.as_deref(), from, to, limit, prompt, lost);
        }
    }

    /// What it was doing, once more: a session's in a note that says why,
    /// a tower's own prompt as it was (its answer then pairs with the request).
    #[allow(clippy::too_many_arguments)]
    fn go_on(
        &self,
        address: &str,
        name: &str,
        space: Option<&str>,
        tower: Option<&str>,
        from: &str,
        to: &str,
        limit: &Limit,
        prompt: &str,
        lost: &[String],
    ) {
        let sent = match tower {
            Some(t) if prompt.trim().is_empty() => {
                eprintln!("[failover] {t}: no unfinished prompt to send again");
                return;
            }
            Some(t) => self.hands.note_tower(t, address, space, prompt),
            // (And what it used that isn't here now.)
            None => self.hands.note_session(address, &format!("{}{}", failover::carry_on(from, to, limit, prompt), failover::lost_note(to, lost))),
        };
        if let Err(e) = sent {
            eprintln!("[failover] {address} ({name}): what it was doing couldn't be sent again: {e:#}");
        }
    }

    /// The move itself: in the session's own terminal, its conversation resumed on `to`.
    fn move_one(&self, address: &str, hit: &Hit, to: &str) -> Result<()> {
        let h = &self.hands;
        let t = h.get(address).filter(|t| t["state"] == "live").context("its terminal ended")?;
        let session_id = Some(hit.session_id.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| t["labels"][crate::reopen::LABEL_SESSION].as_str().map(String::from))
            .context("its conversation isn't known, so it can't be resumed")?;
        let argv: Vec<String> =
            t["foreground"]["argv"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        let flags = crate::reopen::flags_of(&argv);
        let cwd = [hit.cwd.as_str(), t["foreground"]["cwd"].as_str().unwrap_or(""), t["cwd"].as_str().unwrap_or("")]
            .into_iter()
            .find(|c| !c.is_empty())
            .unwrap_or("")
            .to_string();
        let name = hc::name(&t).unwrap_or("").to_string();
        let cca = h.cca().context("the accounts mod's cca isn't installed")?;
        let pid = crate::accounts::claude_pid(&t)
            .or_else(|| t["foreground"]["pid"].as_u64().map(|p| p as u32))
            .context("no claude runs there")?;
        let was_kept = t["keep"].as_bool() == Some(true);
        // A tower's own: nobody else starts it in the shell that stands there meanwhile (`tower up`, the brains' round).
        let _alone = crate::brain::brain_of(&t).map(crate::brain::start::alone).transpose()?;
        end_for_a_shell(h.as_ref(), address, pid)?;
        // The tower's own folders when they aren't the usual ones, and the planner's plan (it runs with it in its environment).
        let mut env = crate::plans::tower_env();
        if let Some(plan) = t["labels"][crate::plans::LABEL_PLAN].as_str().filter(|p| !p.is_empty()) {
            env.push((crate::plans::ENV_PLAN.to_string(), plan.to_string()));
        }
        // On the other account it goes on in place: not stopped at Claude Code's account dialog, nor a copy under a new id.
        let (k, v) = crate::accounts::NO_ACCOUNT_DIALOG.split_once('=').unwrap_or_default();
        env.push((k.to_string(), v.to_string()));
        // A session (not a tower's brain) keeps its task list on where it goes (`[sessions] todo_tools`).
        if crate::brain::brain_of(&t).is_none() && crate::config::todo_tools() {
            let (k, v) = crate::accounts::TODO_TOOLS.split_once('=').unwrap_or_default();
            env.push((k.to_string(), v.to_string()));
        }
        // A session keeps its advisor, or gets `[sessions] advisor` (a tower's brain is left as it was).
        let flags = if crate::brain::brain_of(&t).is_none() { crate::accounts::with_advisor(flags, crate::config::advisor().as_deref()) } else { flags };
        let line = failover::resume_line(&cwd, &failover::resume_argv(&cca, to, &name, &flags, &session_id, &env));
        eprintln!("[failover] {address}: {line}");
        h.type_line(address, &line)?;
        started(h.as_ref(), address, &format!(" on {to}"))?;
        if !was_kept {
            let _ = h.keep(address, false);
        }
        match h.get(address).and_then(|t| h.account_of(&t)) {
            Some(a) if a != to => eprintln!("[failover] {address} runs on {a}, not {to}"),
            _ => {}
        }
        Ok(())
    }

    /// Every account is out: it waits, and the card says when the first is back.
    fn wait(&self, w: Waiting, first: Option<(String, u64)>) {
        let now = self.hands.now();
        let mut b = lock(&self.book);
        b.hold = false;
        match b.waiting.iter_mut().find(|x| x.address == w.address) {
            Some(x) => *x = w,
            None => {
                // One more waits: the card is the user's again, even if they put the last one away.
                b.waiting.push(w);
                b.card_closed = false;
            }
        }
        self.offer(&mut b, first, now);
        self.save(&b);
    }

    /// The card, as what waits stands now. One the user answered or put
    /// away isn't raised again for the same sessions (`card_closed`).
    fn offer(&self, b: &mut Book, first: Option<(String, u64)>, now: u64) {
        if b.waiting.is_empty() {
            b.card_closed = false;
        }
        let out: Vec<(String, Option<u64>)> = b.out.iter().map(|(a, o)| (a.clone(), failover::out_until(o, now))).collect();
        let card = failover::card(&b.waiting, first.as_ref(), &out, now);
        if (card.is_none() || b.card_closed) && b.decision.is_none() {
            return;
        }
        match self.decisions.offer_accounts(card) {
            Some((id, told)) => {
                if b.decision.as_deref() != Some(id.as_str()) {
                    eprintln!("[failover] every account is out: {id} for the user{}", if told { " (told)" } else { "" });
                }
                b.decision = Some(id);
            }
            None => b.decision = None,
        }
    }

    /// What waits for an account: on, as soon as one has usage again.
    pub fn tick(&self) {
        let _one = lock(&self.busy);
        let now = self.hands.now();
        let (waiting, hold) = {
            let mut b = lock(&self.book);
            // The card answered or dismissed elsewhere: not raised again for these.
            if b.decision.as_deref().is_some_and(|id| self.decisions.get(id).is_none_or(|d| d.closed_ms.is_some())) {
                b.decision = None;
                b.card_closed = true;
            }
            let changed = b.tidy(now);
            if changed {
                self.save(&b);
            }
            (b.waiting.clone(), b.hold)
        };
        if waiting.is_empty() || hold {
            return;
        }
        let Ok((list, usage)) = self.hands.accounts() else { return };
        let map = self.hands.mcps();
        let mut left: Vec<Waiting> = vec![];
        let mut went: Vec<String> = vec![];
        let mut first: Option<(String, u64)> = None;
        for w in waiting {
            let Some(t) = self.hands.get(&w.address).filter(|t| t["state"] == "live" && program(t) == "claude") else {
                eprintln!("[failover] {} ({}) no longer runs: it waits no more", w.address, w.name);
                continue;
            };
            let own = self.hands.account_of(&t).unwrap_or_else(|| w.account.clone());
            let book = lock(&self.book).clone();
            if failover::account_out(&book, usage.get(&own), &own, now).is_none() {
                // Its own account is back: it goes on where it is.
                let line = failover::told_back(&failover::called(&w.name, w.space.as_deref(), w.tower.as_deref()), &own);
                eprintln!("[failover] {line}");
                self.hands.tell(crate::history::Entry {
                    kind: "account".into(),
                    status: Some("back".into()),
                    text: line,
                    session: Some(w.address.clone()),
                    name: Some(w.name.clone()),
                    space: w.space.clone(),
                    account: Some(own.clone()),
                    ..Default::default()
                });
                // Claude Code goes on by itself at the reset: a note of the tower's would be a second turn.
                // A tower's note is the user's own request, which its own continue may not answer: it goes in.
                let itself = w.tower.is_none()
                    && (hc::status(&t) == crate::hc::SessionStatus::Working
                        || (w.limit.resets_ms.is_some_and(|r| now >= r) && failover::continues_itself(&self.hands.screen(&w.address))));
                if itself {
                    eprintln!("[failover] {} ({}) goes on by itself at the reset: nothing sent", w.address, w.name);
                }
                let note = match &w.tower {
                    _ if itself => String::new(),
                    Some(_) => w.prompt.clone(),
                    None => failover::carry_back(&own, &w.limit, &w.prompt),
                };
                if !note.trim().is_empty() {
                    let sent = match &w.tower {
                        Some(name) => self.hands.note_tower(name, &w.address, w.space.as_deref(), &note),
                        None => self.hands.note_session(&w.address, &note),
                    };
                    if let Err(e) = sent {
                        eprintln!("[failover] {}: couldn't be told to go on: {e:#}", w.address);
                    }
                }
                went.push(w.address.clone());
                continue;
            }
            // It works again though its account is out (its user switched paid usage credits on there, say):
            // it goes on where it is, not moved from under its own turn. At its next limit it is back here.
            // (Its screen can't be read: it keeps waiting, and is looked at again.)
            if hc::status(&t) == crate::hc::SessionStatus::Working {
                let screen = self.hands.screen(&w.address);
                if screen.trim().is_empty() {
                    left.push(w);
                    continue;
                }
                if !limit_on_screen(&screen) {
                    eprintln!("[failover] {} ({}) works again on {own}, which is out: it waits no more", w.address, w.name);
                    went.push(w.address.clone());
                    continue;
                }
            }
            match failover::pick_keeping(&list, &usage, &book, Some(&own), now, &|to| crate::mcps::lost(&map, &own, to, &w.uses)) {
                (Pick::To(to), lost) => {
                    self.set_moving(&w.address, true);
                    let hit = Hit { terminal: w.address.clone(), tower: w.tower.clone(), prompt: w.prompt.clone(), ..Default::default() };
                    let until = book.out.get(&own).and_then(|o| failover::out_until(o, now));
                    self.carry(&w.address, &hit, &w.name, w.space.clone(), &own, &to, &w.limit, until, &w.prompt, &lost);
                    self.set_moving(&w.address, false);
                    went.push(w.address.clone());
                }
                (Pick::AllOut { first: f }, _) => {
                    first = match (first, f) {
                        (Some(a), Some(b)) => Some(if b.1 < a.1 { b } else { a }),
                        (a, b) => a.or(b),
                    };
                    left.push(w);
                }
                (Pick::NoAccounts, _) => left.push(w),
            }
        }
        {
            let mut b = lock(&self.book);
            b.waiting.retain(|w| left.iter().any(|l| l.address == w.address));
            self.offer(&mut b, first, now);
            self.save(&b);
        }
        for a in went {
            self.hands.released(&a);
        }
    }

    /// The card's answer: wait for the reset (the tower goes on by itself),
    /// or leave them stopped (they wait no more).
    pub fn answer(&self, wait: bool) -> Result<Value> {
        let (n, let_go) = {
            let mut b = lock(&self.book);
            let n = b.waiting.len();
            let mut let_go = vec![];
            if wait {
                b.hold = false;
            } else {
                let_go = b.waiting.drain(..).map(|w| w.address).collect();
                b.hold = true;
            }
            b.decision = None;
            b.card_closed = true;
            self.save(&b);
            (n, let_go)
        };
        for a in let_go {
            self.hands.released(&a);
        }
        eprintln!("[failover] the user says: {}", if wait { "go on at the reset" } else { "leave them stopped" });
        if wait {
            let me = self.clone();
            thread::spawn(move || me.tick());
        }
        Ok(json!({ "waiting": if wait { n } else { 0 }, "left": if wait { 0 } else { n } }))
    }

    /// `tower failover`: what is out, what moved, what waits.
    pub fn status(&self) -> Value {
        let now = self.hands.now();
        let b = lock(&self.book).clone();
        let (list, usage) = self.hands.accounts().unwrap_or_default();
        let accounts: Vec<Value> = list
            .iter()
            .map(|a| {
                let out = failover::account_out(&b, usage.get(&a.name), &a.name, now);
                let back = b.back.get(&a.name).map(|k| json!({ "at_ms": k.at_ms, "at": failover::when(k.at_ms, now), "by": k.by }));
                json!({ "name": a.name, "email": a.email, "out_until_ms": out, "out_until": out.map(|u| failover::when(u, now)), "back": back, "usage": usage.get(&a.name) })
            })
            .collect();
        json!({ "accounts": accounts, "out": b.out, "moves": b.moves, "waiting": b.waiting, "decision": b.decision, "moving": lock(&self.moving).iter().cloned().collect::<Vec<_>>() })
    }

    /// `tower failover move <session> [--to <account>]`: the user moves one by hand.
    pub fn move_by_hand(&self, address: &str, to: Option<&str>) -> Result<Value> {
        let t = self.hands.get(address).filter(|t| t["state"] == "live").with_context(|| format!("no live terminal {address}"))?;
        let address = t["address"].as_str().unwrap_or(address).to_string();
        if program(&t) != "claude" {
            bail!("{address} runs no Claude Code session");
        }
        if lock(&self.moving).contains(&address) {
            bail!("{address} is moving already");
        }
        let (list, usage) = self.hands.accounts()?;
        let from = self.hands.account_of(&t).or_else(|| list.first().map(|a| a.name.clone())).unwrap_or_default();
        let registry = super::sessions::registry().get(&address);
        // The MCP servers it used: kept where it can be, and what is lost said.
        let uses = self.hands.used_mcps(&address, registry.as_ref().map(|s| s.transcript.as_str()).unwrap_or(""));
        let map = self.hands.mcps();
        let lost_on = |to: &str| crate::mcps::lost(&map, &from, to, &uses);
        let (to, lost) = match to {
            Some(w) => {
                let to = crate::accounts::resolve(Some(w), &list)?.context("no accounts")?;
                let lost = lost_on(&to);
                (to, lost)
            }
            None => match failover::pick_keeping(&list, &usage, &lock(&self.book), Some(&from), self.hands.now(), &lost_on) {
                (Pick::To(a), lost) => (a, lost),
                _ => bail!("no other account has usage left"),
            },
        };
        if to == from {
            bail!("{address} runs on {to} already");
        }
        let tower = hc::name(&t).filter(|n| crate::brains::is_space_brain(n) || *n == crate::brain::name()).map(String::from);
        let hit = Hit {
            terminal: address.clone(),
            session_id: registry.as_ref().map(|s| s.session_id.clone()).unwrap_or_default(),
            cwd: registry.as_ref().map(|s| s.cwd.clone()).unwrap_or_default(),
            tower: tower.clone(),
            ..Default::default()
        };
        let name = hc::name(&t).unwrap_or(&address).to_string();
        let space = crate::spaces::space_of(&t);
        self.set_moving(&address, true);
        let me = self.clone();
        let (a, f, to2, lost2) = (address.clone(), from.clone(), to.clone(), lost.clone());
        thread::spawn(move || {
            let done = me.move_one(&a, &hit, &to2);
            let moved_ok = done.is_ok();
            let now = me.hands.now();
            let line = match &done {
                Ok(()) => format!(
                    "{} moved from the {f} account to {to2}, as you asked.{}",
                    failover::opening(&failover::called(&name, space.as_deref(), hit.tower.as_deref())),
                    failover::lost_words(&to2, &lost2)
                ),
                Err(e) => format!(
                    "{} couldn't move to {to2}: {e:#}.",
                    failover::opening(&failover::called(&name, space.as_deref(), hit.tower.as_deref()))
                ),
            };
            eprintln!("[failover] {line}");
            let mut b = lock(&me.book);
            b.moved(Moved {
                at_ms: now,
                address: a.clone(),
                name: name.clone(),
                space: space.clone(),
                tower: hit.tower.clone(),
                from: f.clone(),
                to: to2.clone(),
                session_id: hit.session_id.clone(),
                how: if done.is_ok() { "moved".into() } else { "failed".into() },
                why: done.err().map(|e| format!("{e:#}")).unwrap_or_default(),
                lost: if moved_ok { lost2.clone() } else { vec![] },
            });
            me.save(&b);
            drop(b);
            me.set_moving(&a, false);
            me.hands.released(&a);
        });
        Ok(json!({ "moving": address, "from": from, "to": to, "lost": lost }))
    }

    /// A turn went through (`stop`) on a Claude account that is out of
    /// usage. That alone doesn't bring it back: paid usage credits let a
    /// turn through too, and nothing in the turn tells the two apart. Only
    /// Claude Code's own count of the plan's usage does (`Hands::counted`):
    /// taken after the limit, with that window really lower
    /// (`failover::stands_lower`), a limit reset was used. Then the account
    /// is out no more: new sessions start on it again, and the sessions
    /// waiting for it go on (`tick`).
    ///
    /// Without it the account stays out until its reset, or until the user
    /// says it is back (`clear`). This session goes on by itself: it waits
    /// no more. The user is told once (`failover::told_paid`), when the turn
    /// began after the account was found out, or came after this session's
    /// own turn ended on the limit; for a model's limit, only by a turn on
    /// that model.
    pub fn worked(&self, turn: &Turn) -> Value {
        let now = self.hands.now();
        // The usual case, at every turn's end: nothing out, nothing asked of Herdr.
        if !lock(&self.book).out.values().any(|o| failover::out_until(o, now).is_some()) && lock(&self.seen).is_empty() {
            return json!({ "back": false, "why": "no account is out" });
        }
        let address = turn.terminal.trim().to_string();
        let t = match turn.t.clone().or_else(|| self.hands.get(&address)).filter(|t| t["state"] == "live") {
            Some(t) if !address.contains('/') && t["machine"].is_null() => t,
            _ => return json!({ "back": false, "why": "no live terminal of this machine" }),
        };
        if self.hands.left_alone(&t) {
            return json!({ "back": false, "why": "a session this tower leaves alone" });
        }
        self.goes_on_itself(&address, turn, now);
        let Some(account) = self.hands.account_of(&t) else {
            return json!({ "back": false, "why": "its account isn't known" });
        };
        let name = hc::name(&t).unwrap_or(&address).to_string();
        // Out as the tower found it (its limit), else as the mod records it (since the tower first saw that).
        let found = lock(&self.book).out.get(&account).filter(|o| failover::out_until(o, now).is_some()).cloned();
        let by_record = found.is_none();
        let out = match found {
            Some(o) => o,
            None => {
                let windows = lock(&self.seen).get(&account).cloned().unwrap_or_default();
                let (Some(since), Some(until)) = (windows.values().max().copied(), windows.keys().max().copied()) else {
                    return json!({ "back": false, "why": "its account isn't out" });
                };
                let what = if windows.keys().any(|r| r.saturating_sub(now) > 5 * 3_600_000) { "weekly limit" } else { "5-hour limit" };
                failover::Out { since_ms: since, until_ms: Some(until), limit: Limit { what: what.into(), ..Default::default() }, ..Default::default() }
            }
        };
        if turn.limited_ms == 0 && turn.prompted_ms <= out.since_ms {
            return json!({ "back": false, "why": "the turn began before the account was found out" });
        }
        if !failover::past_limit(&out.limit, &|| failover::last_model(&turn.transcript)) {
            return json!({ "back": false, "why": format!("a turn on another model (or one not known) says nothing of the {}", out.limit.what) });
        }
        // Counted after its latest limit. By the record alone no message says when that was: counted since this turn began.
        let after = out.since_ms.max(out.last_ms).max(turn.limited_ms).max(if by_record { turn.prompted_ms } else { 0 });
        let Some(used) = failover::stands_lower(&out.limit, self.hands.counted(&t), after) else {
            self.on_credits(&account, &address, &name, &t, now);
            return json!({ "back": false, "why": "nothing shows its usage is back: the turn may be on paid usage credits" });
        };
        // What the mod records as spent now was refilled with it.
        let spent = self.hands.accounts().ok().and_then(|(_, u)| u.get(&account).map(|u| u.spent(now))).unwrap_or_default();
        let left = {
            let mut b = lock(&self.book);
            b.found_back(&account, &name, &spent, now);
            self.save(&b);
            !b.waiting.is_empty()
        };
        lock(&self.seen).remove(&account);
        let space = crate::spaces::space_of(&t);
        let who = failover::called(&name, space.as_deref(), None);
        let line = failover::told_reset(&account, &who, &out, used, now);
        eprintln!("[failover] {line}");
        self.hands.tell(crate::history::Entry {
            kind: "account".into(),
            status: Some("back".into()),
            text: line,
            session: Some(address.clone()),
            name: Some(name),
            space,
            account: Some(account.clone()),
            ..Default::default()
        });
        // The others that wait for it go on now, not at the next `TICK`.
        if left {
            let me = self.clone();
            let _ = thread::Builder::new().name("failover-back".into()).spawn(move || me.tick());
        }
        json!({ "back": true, "account": account })
    }

    /// A waiting session whose turn went through goes on by itself (on paid
    /// usage credits, say): it waits no more, and nothing is typed into it.
    /// The others still wait; the card follows at the next `tick`.
    fn goes_on_itself(&self, address: &str, turn: &Turn, now: u64) {
        {
            let mut b = lock(&self.book);
            let n = b.waiting.len();
            b.waiting.retain(|w| w.address != address || (turn.limited_ms == 0 && turn.prompted_ms <= w.since_ms));
            if b.waiting.len() == n {
                return;
            }
            if b.waiting.is_empty() {
                self.offer(&mut b, None, now);
            }
            self.save(&b);
        }
        self.hands.released(address);
    }

    /// A turn went through on `account`, which stays out (`Book::paid`):
    /// the user is told so once, with how to say it is back.
    fn on_credits(&self, account: &str, address: &str, name: &str, t: &Value, now: u64) {
        let until = {
            let mut b = lock(&self.book);
            let Some(until) = failover::account_out(&b, None, account, now) else { return };
            if b.paid.contains_key(account) {
                return;
            }
            b.paid.insert(account.to_string(), now);
            self.save(&b);
            until
        };
        let space = crate::spaces::space_of(t);
        let line = failover::told_paid(account, &failover::called(name, space.as_deref(), None), until, now);
        eprintln!("[failover] {line}");
        self.hands.tell(crate::history::Entry {
            kind: "account".into(),
            status: Some("out".into()),
            text: line,
            session: Some(address.to_string()),
            name: Some(name.to_string()),
            space,
            account: Some(account.to_string()),
            ..Default::default()
        });
    }

    /// `tower failover clear [<account>]`, the user's own word that it (or
    /// every one) has usage again, a limit reset used, say: what was found
    /// out of it is forgotten, what the mod records as spent reads as
    /// refilled, and what waits goes on. For every one while the mod doesn't
    /// answer: `unread` says why what it records stays as it is.
    pub fn clear(&self, account: &str) -> Result<Value> {
        let now = self.hands.now();
        let read = self.hands.accounts();
        let one = match account.trim() {
            "" => None,
            a => Some(crate::accounts::resolve(Some(a), &read.as_ref().map_err(|e| anyhow::anyhow!("the accounts mod didn't answer: {e:#}"))?.0)?.context("no accounts")?),
        };
        let (usage, unread) = match read {
            Ok((_, u)) => (u, None),
            Err(e) => (BTreeMap::new(), Some(format!("{e:#}"))),
        };
        let (n, waiting) = {
            let mut b = lock(&self.book);
            let names: BTreeSet<String> = match &one {
                Some(a) => [a.clone()].into(),
                None => b.out.keys().chain(usage.keys()).cloned().collect(),
            };
            let n = names.iter().filter(|a| failover::account_out(&b, usage.get(*a), a, now).is_some()).count();
            for a in names {
                let spent = usage.get(&a).map(|u| u.spent(now)).unwrap_or_default();
                b.found_back(&a, failover::BY_CLEAR, &spent, now);
                lock(&self.seen).remove(&a);
            }
            b.hold = false;
            let mut card = None;
            std::mem::swap(&mut card, &mut b.decision);
            if card.is_some() {
                let _ = self.decisions.offer_accounts(None);
            }
            self.save(&b);
            (n, b.waiting.len())
        };
        // Those that waited go on where they are, each told to (`tick`): not dropped.
        if waiting > 0 {
            let me = self.clone();
            let _ = thread::Builder::new().name("failover-clear".into()).spawn(move || me.tick());
        }
        let mut v = json!({ "account": one, "forgot_out": n, "going_on": waiting });
        if let Some(why) = unread {
            v["unread"] = why.into();
        }
        Ok(v)
    }
}

/// Herdr, the mod and the tower, for real.
struct Real {
    sendq: super::sendq::SendQueue,
}

impl Hands for Real {
    fn get(&self, address: &str) -> Option<Value> {
        hc::get(address)
    }

    fn mcps(&self) -> crate::mcps::Map {
        crate::mcps::load()
    }

    fn used_mcps(&self, address: &str, transcript: &str) -> Vec<String> {
        let path = match transcript.trim() {
            "" => super::sessions::registry().get(address).map(|s| s.transcript).unwrap_or_default(),
            t => t.to_string(),
        };
        crate::mcps::used_in_file(&path)
    }

    fn keep(&self, address: &str, on: bool) -> Result<()> {
        let out = if on { hc::run(&["keep", address])? } else { hc::run(&["keep", address, "--off"])? };
        if out.code != 0 {
            bail!("hc keep: {}{}", out.stderr.trim(), out.stdout.trim());
        }
        Ok(())
    }

    fn end(&self, pid: u32) -> Result<()> {
        // SIGKILL: a signal's death is what Herdr keeps a shell for (Claude Code
        // ends cleanly on SIGTERM, and Herdr takes that as the terminal's end).
        // Its turn is over and its conversation is on disk.
        // SAFETY: plain kill(2) on a pid Herdr says runs in the terminal.
        if pid == 0 || unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } != 0 {
            bail!("couldn't end its claude (pid {pid}): {}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn type_line(&self, address: &str, line: &str) -> Result<()> {
        let out = hc::run(&["send", address, line])?;
        if out.code != 0 {
            bail!("hc send: {}{}", out.stderr.trim(), out.stdout.trim());
        }
        Ok(())
    }

    fn settle(&self, address: &str) {
        crate::brain::settle(address);
    }

    fn account_of(&self, t: &Value) -> Option<String> {
        crate::accounts::of_terminal(t)
    }

    fn accounts(&self) -> Result<(Vec<Account>, std::collections::BTreeMap<String, Usage>)> {
        crate::accounts::list_with_usage()
    }

    fn cca(&self) -> Option<String> {
        crate::accounts::cca_bin().map(|p| p.to_string_lossy().into_owned())
    }

    fn last_prompt(&self, address: &str) -> String {
        super::sessions::registry().get(address).map(|s| s.prompt).unwrap_or_default()
    }

    fn note_session(&self, address: &str, text: &str) -> Result<()> {
        self.sendq.add_note_first(address, text).map(|_| ())
    }

    fn released(&self, _address: &str) {
        self.sendq.kick();
    }

    fn note_tower(&self, name: &str, address: &str, space: Option<&str>, text: &str) -> Result<()> {
        let to = crate::brain::Target { name: name.to_string(), terminal: address.to_string(), space: space.map(String::from) };
        // Ready first: it was only just started again.
        for _ in 0..40 {
            if hc::get(address).and_then(|t| hc::status_word(&t)).is_some_and(|w| w == "idle" || w == "done") {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
        super::brains::again_or_keep(&to, text)
    }

    fn tell(&self, entry: crate::history::Entry) {
        crate::history::later(move || crate::history::append(entry));
    }

    fn sleep(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    fn now(&self) -> u64 {
        crate::history::now_ms()
    }

    fn left_alone(&self, t: &Value) -> bool {
        super::watch::left_alone(t)
    }

    fn screen(&self, address: &str) -> String {
        hc::screen(address).ok().filter(|o| o.code == 0).map(|o| o.stdout).unwrap_or_default()
    }

    fn counted(&self, t: &Value) -> Option<failover::Counted> {
        let file = crate::questions::claude_json_of(crate::accounts::claude_pid(t)?)?;
        failover::counted_in(&std::fs::read_to_string(file).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::{Shared, State};
    use std::collections::BTreeMap;

    /// Herdr and the mod, as a test has them: one terminal, whose program a
    /// signal ends into a shell, and that a typed resume starts again.
    #[derive(Default)]
    struct Fake {
        t: Mutex<Value>,
        accounts: Vec<Account>,
        usage: BTreeMap<String, Usage>,
        calls: Mutex<Vec<String>>,
        now: u64,
        mcps: crate::mcps::Map,
        used: Vec<String>,
        /// More terminals, as they are.
        others: Vec<Value>,
        /// What the session's screen shows at its bottom.
        screen: String,
        /// The plan's usage as Claude Code last counted it.
        counted: Mutex<Option<failover::Counted>>,
        /// The accounts mod doesn't answer.
        silent: Mutex<bool>,
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            lock(&self.calls).clone()
        }
        fn call(&self, c: String) {
            lock(&self.calls).push(c);
        }
    }

    impl Hands for Fake {
        fn get(&self, address: &str) -> Option<Value> {
            let t = lock(&self.t).clone();
            (t["address"] == address).then_some(t).or_else(|| self.others.iter().find(|o| o["address"] == address).cloned())
        }
        fn keep(&self, address: &str, on: bool) -> Result<()> {
            self.call(format!("keep {address} {on}"));
            lock(&self.t)["keep"] = on.into();
            Ok(())
        }
        fn end(&self, pid: u32) -> Result<()> {
            self.call(format!("end {pid}"));
            let mut t = lock(&self.t);
            t["foreground"] = json!({ "argv": ["/bin/zsh", "-l"], "pid": 900, "cwd": "/w/app" });
            t["pid"] = 900.into();
            t["status"] = Value::Null;
            Ok(())
        }
        fn type_line(&self, address: &str, line: &str) -> Result<()> {
            self.call(format!("type {address} {line}"));
            let account = line.split(" exec ").nth(1).and_then(|c| c.split(' ').nth(1)).unwrap_or("").to_string();
            let mut t = lock(&self.t);
            t["foreground"] = json!({ "argv": ["claude", "-n", "fix-login", "--resume", "s-1"], "pid": 901, "cwd": "/w/app" });
            t["status"] = json!({ "state": "idle", "app": "claude-code" });
            t["account"] = account.into();
            Ok(())
        }
        fn settle(&self, address: &str) {
            self.call(format!("settle {address}"));
        }
        fn account_of(&self, t: &Value) -> Option<String> {
            t["account"].as_str().map(String::from)
        }
        fn accounts(&self) -> Result<(Vec<Account>, BTreeMap<String, Usage>)> {
            if *self.silent.lock().unwrap() {
                anyhow::bail!("no answer in time");
            }
            Ok((self.accounts.clone(), self.usage.clone()))
        }
        fn cca(&self) -> Option<String> {
            Some("/u/cca".into())
        }
        fn last_prompt(&self, _: &str) -> String {
            "fix the login bug".into()
        }
        fn note_session(&self, address: &str, text: &str) -> Result<()> {
            self.call(format!("note {address} {text}"));
            Ok(())
        }
        fn released(&self, _: &str) {}
        fn note_tower(&self, name: &str, address: &str, _: Option<&str>, text: &str) -> Result<()> {
            self.call(format!("tower {name} {address} {text}"));
            Ok(())
        }
        fn tell(&self, e: crate::history::Entry) {
            self.call(format!("tell {} {}", e.status.unwrap_or_default(), e.text));
        }
        fn sleep(&self, _: u64) {}
        fn now(&self) -> u64 {
            self.now
        }
        fn left_alone(&self, _: &Value) -> bool {
            false
        }
        fn mcps(&self) -> crate::mcps::Map {
            self.mcps.clone()
        }
        fn used_mcps(&self, _: &str, _: &str) -> Vec<String> {
            self.used.clone()
        }
        fn screen(&self, _: &str) -> String {
            self.screen.clone()
        }
        fn counted(&self, _: &Value) -> Option<failover::Counted> {
            *lock(&self.counted)
        }
    }

    fn acc(name: &str) -> Account {
        Account { name: name.into(), email: format!("{name}@example.com"), browser: None }
    }

    fn session(address: &str, name: &str) -> Value {
        json!({
            "address": address, "state": "live", "name": name, "keep": false, "pid": 77, "cwd": "/w/app",
            "foreground": { "argv": ["claude", "-n", name, "--model", "claude-opus-5-5"], "pid": 77, "cwd": "/w/app" },
            "status": { "state": "idle", "app": "claude-code" }, "account": "default",
            "labels": { "tower.session": "s-1" }
        })
    }

    fn setup(fake: Fake) -> (Failover, Arc<Fake>, super::super::decisions::Decisions, PathBuf) {
        // One folder per test: two that read the clock in the same millisecond once shared a book.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tower-failover-{}-{}-{n}", std::process::id(), fake.now));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let shared = Shared::new(State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let fake = Arc::new(fake);
        let f = Failover::with(dir.join("failover.json"), decisions.clone(), fake.clone());
        (f, fake, decisions, dir)
    }

    fn hit(address: &str) -> Hit {
        Hit {
            terminal: address.into(),
            session_id: "s-1".into(),
            cwd: "/w/app".into(),
            error: "rate_limit".into(),
            text: "You've hit your 5-hour limit · resets 3pm".into(),
            ..Default::default()
        }
    }

    fn settled(f: &Failover, address: &str) {
        for _ in 0..200 {
            if !lock(&f.moving).contains(address) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{address} never finished moving");
    }

    /// 13 Nov, 23:08: t138's limit screen became a "can't read" card, and
    /// t138 and t139 "stuck on an error" alerts, seconds before the failover
    /// moved them. The bottom of the screen says it is the limit.
    #[test]
    fn a_limit_on_the_screens_last_lines_is_one_and_one_scrolled_up_is_not() {
        let limit = "⏺ Running the dev smoke suite…\n\n  ⎿  You've hit your weekly limit · resets Nov 15 at 2am (Europe/Berlin)\n     /upgrade or /extra-usage to finish what you're working on.\n\n────────\n❯ \n────────\n  ⏵⏵ accept edits on\n";
        assert!(limit_on_screen(limit));
        let scrolled = format!("{limit}{}", (1..=20).map(|i| format!("⏺ step {i} done\n")).collect::<String>());
        assert!(!limit_on_screen(&scrolled), "talk of a limit higher up isn't this one");
        assert!(!limit_on_screen("⎿  API Error: 500 {\"type\":\"error\"}\n❯ \n"), "a plain error stays an error");
    }

    #[test]
    fn the_states_board_follows_the_usage_and_a_move_at_once() {
        // The clock now: the board says who is out against the real clock, so a
        // fixed day here made "resets 3pm" a time already past once that day came.
        let now = crate::history::now_ms();
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: Some(crate::accounts::Window { used: 64.0, resets_ms: Some(now + 3_600_000) }), seven_day: None });
        let (f, _, _, dir) = setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default"), acc("orca")], usage, now, ..Default::default() });
        let shared = Shared::new(State::new("ptt", "test", "test"));
        f.publish_to(shared.clone());
        // Within 3 s, far less than a `usage::LOOK`: only a kick gets it there that soon.
        let wait = |what: &str, ok: &dyn Fn(&crate::usage::Board) -> bool| {
            for _ in 0..300 {
                if let Some(b) = shared.with(|s| crate::usage::of_state(&json!({ "accounts": s.accounts }))).filter(|b| ok(b)) {
                    return b;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("the board never showed {what}: {}", shared.with(|s| s.accounts.clone()));
        };
        let first = wait("the accounts", &|b| b.list.len() == 2);
        assert_eq!((first.list[0].five_hour.as_ref().map(|w| w.used), first.list[0].out_until_ms, first.starts_on.as_deref()), (Some(64.0), None, Some("default")));
        assert!(first.moves.is_empty() && first.moving.is_empty());
        f.limited(hit("t5"));
        settled(&f, "t5");
        let after = wait("the move", &|b| !b.moves.is_empty() && b.moving.is_empty());
        let m = &after.moves[0];
        assert_eq!((m.address.as_str(), m.from.as_str(), m.to.as_str(), m.how.as_str()), ("t5", "default", "orca", "moved"));
        assert_eq!((after.list[0].out_why.as_str(), after.starts_on.as_deref()), ("5-hour limit", Some("orca")), "the default is out, so new sessions start on orca");
        assert!(after.list[0].out_until_ms.is_some_and(|u| u > now));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_at_its_limit_resumes_on_the_next_account_in_its_own_terminal() {
        // The clock now (see the board's test).
        let now = crate::history::now_ms();
        let (f, fake, _, dir) = setup(Fake {
            t: Mutex::new(session("t5", "fix-login")),
            accounts: vec![acc("default"), acc("spare")],
            now,
            ..Default::default()
        });
        let v = f.limited(hit("t5"));
        assert_eq!((v["moving"].as_bool(), v["from"].as_str(), v["to"].as_str()), (Some(true), Some("default"), Some("spare")), "{v}");
        assert!(f.holding("t5"), "the agenda leaves its task alone meanwhile");
        settled(&f, "t5");
        let calls = fake.calls();
        assert_eq!(
            calls[..4],
            [
                "keep t5 true".to_string(),
                "end 77".into(),
                "type t5 cd /w/app && exec env CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1 CLAUDE_CODE_ENABLE_TODO_TOOLS=1 /u/cca spare -n fix-login --model claude-opus-5-5 --advisor fable --resume s-1".into(),
                "settle t5".into()
            ]
        );
        assert_eq!(calls[4], "keep t5 false", "kept as it was");
        assert!(
            calls[5].starts_with("tell moved fix-login moved from the default account to spare: default hit its 5-hour limit (back at "),
            "{}",
            calls[5]
        );
        assert!(
            calls[6].starts_with("note t5 The Claude account default hit its 5-hour limit, so the tower moved you to the spare account")
                && calls[6].ends_with("fix the login bug"),
            "{}",
            calls[6]
        );
        assert_eq!(calls.len(), 7, "told once: {calls:?}");
        assert!(!f.holding("t5"));
        let b = failover::load_from(&dir.join("failover.json"));
        assert!(b.out.contains_key("default") && b.moves.len() == 1 && b.moves[0].to == "spare" && b.waiting.is_empty());
        // Not a limit: nothing happens.
        let mut plain = hit("t5");
        plain.text = "API Error: overloaded".into();
        assert_eq!(f.limited(plain)["moving"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tower_gets_its_unfinished_prompt_again() {
        let now = 1_794_580_100_000;
        let mut t = session("t9", "tower-sandbox");
        t["cwd"] = "/brains/sandbox".into();
        let (f, fake, _, dir) = setup(Fake { t: Mutex::new(t), accounts: vec![acc("default"), acc("orca")], now, ..Default::default() });
        let mut h = hit("t9");
        (h.tower, h.prompt) = (Some("tower-sandbox".into()), "[voice] how is the sandbox doing?".into());
        assert_eq!(f.limited(h)["to"], "orca");
        settled(&f, "t9");
        let calls = fake.calls();
        assert!(
            calls.iter().any(|c| c.starts_with("tell moved The tower moved from the default account to orca")
                || c.starts_with("tell moved The sandbox tower moved")),
            "{calls:?}"
        );
        assert_eq!(calls.last().unwrap(), "tower tower-sandbox t9 [voice] how is the sandbox doing?", "its own prompt, as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_move_keeps_the_mcp_servers_a_session_used_or_says_what_it_loses() {
        let now = crate::history::now_ms();
        // Here: Sentry is connected on orca only. A session on orca that used Sentry hits orca's limit.
        let on_orca = || {
            let mut t = session("t5", "fix-login");
            t["account"] = "orca".into();
            t
        };
        let used = vec!["plugin_sentry_sentry".to_string(), "claude_ai_Claude_Docs".into(), "claude-in-chrome".into()];
        // Only default is left: it goes there all the same, and the user and the session are told what it lost.
        let (f, fake, _, dir) = setup(Fake {
            t: Mutex::new(on_orca()),
            accounts: vec![acc("default"), acc("orca")],
            now,
            mcps: crate::mcps::sample(),
            used: used.clone(),
            ..Default::default()
        });
        let v = f.limited(hit("t5"));
        assert_eq!((v["from"].as_str(), v["to"].as_str(), v["lost"].clone()), (Some("orca"), Some("default"), json!(["Sentry"])), "{v}");
        settled(&f, "t5");
        let calls = fake.calls();
        let told = calls.iter().find(|c| c.starts_with("tell moved")).unwrap();
        assert!(told.ends_with(". It used Sentry, which default doesn't have connected."), "{told}");
        let note = calls.iter().find(|c| c.starts_with("note t5")).unwrap();
        assert!(note.contains("Note: you used Sentry before the move, and the default account doesn't have it connected"), "{note}");
        let b = failover::load_from(&dir.join("failover.json"));
        assert_eq!(b.moves[0].lost, ["Sentry"]);
        let _ = std::fs::remove_dir_all(&dir);
        // A third account has Sentry connected: it goes there, past default (first in the mod's order), and nothing is lost.
        let mut map = crate::mcps::sample();
        let mut third = map.of("orca").unwrap().clone();
        third.account = "third".into();
        map.accounts.push(third);
        let (f, fake, _, dir) = setup(Fake {
            t: Mutex::new(on_orca()),
            accounts: vec![acc("default"), acc("orca"), acc("third")],
            now: now + 1,
            mcps: map.clone(),
            used: used.clone(),
            ..Default::default()
        });
        let v = f.limited(hit("t5"));
        assert_eq!((v["to"].as_str(), v["lost"].clone()), (Some("third"), json!([])), "{v}");
        settled(&f, "t5");
        assert!(fake.calls().iter().any(|c| c.starts_with("tell moved") && c.ends_with(".")), "{:?}", fake.calls());
        assert!(!fake.calls().iter().any(|c| c.contains("It used")), "nothing lost, nothing said");
        let _ = std::fs::remove_dir_all(&dir);
        // Every account out: it waits, and what it used is kept for when one is back (`tick` picks with it).
        let spent = Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 3_600_000) }) };
        let usage: BTreeMap<String, Usage> = ["default", "orca"].iter().map(|a| (a.to_string(), spent.clone())).collect();
        let (f, _, _, dir) = setup(Fake {
            t: Mutex::new(on_orca()),
            accounts: vec![acc("default"), acc("orca")],
            usage,
            now: now + 3,
            mcps: crate::mcps::sample(),
            used: used.clone(),
            ..Default::default()
        });
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert_eq!(failover::load_from(&dir.join("failover.json")).waiting[0].uses, used);
        let _ = std::fs::remove_dir_all(&dir);
        // A session that used no server: the mod's order, as before.
        let (f, _, _, dir) = setup(Fake { t: Mutex::new(on_orca()), accounts: vec![acc("default"), acc("orca"), acc("third")], now: now + 2, mcps: map, ..Default::default() });
        assert_eq!(f.limited(hit("t5"))["to"], "default");
        settled(&f, "t5");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_account_out_is_one_decision_and_the_session_goes_on_at_the_reset() {
        let now = 1_794_580_200_000;
        let mut usage = BTreeMap::new();
        // orca is spent too, back in ten minutes.
        usage.insert(
            "orca".to_string(),
            Usage { five_hour: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 600_000) }), seven_day: None },
        );
        let (f, fake, decisions, dir) = setup(Fake {
            t: Mutex::new(session("t5", "fix-login")),
            accounts: vec![acc("default"), acc("orca")],
            usage,
            now,
            ..Default::default()
        });
        let v = f.limited(hit("t5"));
        assert_eq!((v["moving"].as_bool(), v["waiting"].as_bool()), (Some(false), Some(true)), "{v}");
        let list = decisions.list(None, false);
        assert_eq!(list["count"], 1, "{list}");
        let d = &list["decisions"][0];
        assert!(
            d["title"].as_str().unwrap().starts_with("Every Claude account is out of usage: fix-login waits. The first back is orca, at "),
            "{d}"
        );
        assert!(f.holding("t5"));
        // A second hit of the same session: still one decision.
        f.limited(hit("t5"));
        assert_eq!(decisions.list(None, false)["count"], 1);
        assert!(fake.calls().is_empty(), "nothing moved, nothing typed: {:?}", fake.calls());
        // Ten minutes later orca is back: the session moves there, and the card stops.
        let later = Fake {
            t: Mutex::new(session("t5", "fix-login")),
            accounts: vec![acc("default"), acc("orca")],
            now: now + 601_000,
            ..Default::default()
        };
        let f2 = Failover::with(dir.join("failover.json"), decisions.clone(), Arc::new(later));
        f2.tick();
        assert!(!f2.holding("t5"));
        assert_eq!(decisions.list(None, false)["count"], 0, "the card stops once nothing waits");
        let b = failover::load_from(&dir.join("failover.json"));
        assert!(b.waiting.is_empty() && b.moves.last().is_some_and(|m| m.to == "orca" && m.how == "moved"), "{b:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_card_put_away_isnt_raised_again_until_another_session_waits() {
        let now = 1_794_580_400_000;
        let (f, _, decisions, dir) =
            setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], now, ..Default::default() });
        f.limited(hit("t5"));
        let id = decisions.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
        decisions.dismiss(&id).unwrap();
        f.tick();
        assert_eq!(decisions.list(None, false)["count"], 0, "dismissed: not raised again for the same session");
        assert!(f.holding("t5"), "it still waits, and goes on at the reset");
        // Another session at its limit: the card is back, with both.
        *lock(&f.book) = {
            let mut b = lock(&f.book).clone();
            b.waiting[0].address = "t4".into();
            b
        };
        f.limited(hit("t5"));
        let list = decisions.list(None, false);
        assert_eq!(list["count"], 1, "{list}");
        assert!(list["decisions"][0]["title"].as_str().unwrap().contains("2 sessions wait"), "{list}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leave_them_stopped_lets_them_go() {
        let now = 1_794_580_300_000;
        let (f, _, decisions, dir) =
            setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], now, ..Default::default() });
        assert_eq!(f.limited(hit("t5"))["waiting"], true, "one account, and it is out");
        assert_eq!(decisions.list(None, false)["count"], 1);
        f.answer(false).unwrap();
        assert!(!f.holding("t5"));
        f.tick();
        let b = failover::load_from(&dir.join("failover.json"));
        assert!(b.waiting.is_empty() && b.hold);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn turn(terminal: &str, prompted_ms: u64, limited_ms: u64) -> Turn {
        Turn { terminal: terminal.into(), prompted_ms, limited_ms, transcript: String::new(), t: None }
    }

    /// The week as Claude Code counted it at `at_ms`.
    fn week(at_ms: u64, used: f64) -> Option<failover::Counted> {
        Some(failover::Counted { at_ms, five_hour: None, seven_day: Some(used) })
    }

    fn waited_out(f: &Failover, address: &str) {
        for _ in 0..300 {
            if !f.holding(address) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{address} still waits");
    }

    const NOT_BACK: &str = "nothing shows its usage is back: the turn may be on paid usage credits";

    /// The default account is out until Sunday. A turn that goes through on
    /// it may be on paid usage credits as well as after a limit reset, so
    /// alone it says nothing: only the week counted lower since the limit does.
    #[test]
    fn a_turn_on_an_account_out_brings_it_back_only_with_its_week_counted_lower() {
        let now = 1_794_580_500_000;
        let reset = now + 30 * 3_600_000;
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(reset) }) });
        let (f, fake, _, dir) =
            setup(Fake { t: Mutex::new(session("t7", "release-notes")), accounts: vec![acc("default"), acc("spare")], usage, now, ..Default::default() });
        let weekly = Limit { what: "weekly limit".into(), resets: "Sun 2am".into(), resets_ms: Some(reset) };
        let since = now - 3_600_000;
        assert_eq!(f.worked(&turn("t7", now, 0))["why"], "no account is out");
        lock(&f.book).mark_out("default", &weekly, Some(reset), since);
        let board = || f.board().unwrap();
        let out = || (board().list[0].out_until_ms, board().starts_on);
        assert_eq!(out(), (Some(reset), Some("spare".into())));
        // A turn already under way when the limit came.
        let v = f.worked(&turn("t7", since - 1, 0));
        assert_eq!((v["back"].as_bool(), v["why"].as_str()), (Some(false), Some("the turn began before the account was found out")), "{v}");
        // A session on another account: nothing of default's.
        lock(&fake.t)["account"] = "spare".into();
        assert_eq!(f.worked(&turn("t7", now - 60_000, 0))["why"], "its account isn't out");
        lock(&fake.t)["account"] = "default".into();
        assert_eq!(f.worked(&turn("t9", now - 60_000, 0))["why"], "no live terminal of this machine");
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());
        // It went through: the account stays out, and the user is told, once.
        let told = format!(
            "tell out A turn of release-notes went through on the default account, which is out of usage until {}. The tower can't tell a limit reset from paid usage credits, so nothing else goes there until then. If you used a limit reset, say so: tower failover clear default.",
            failover::when(reset, now)
        );
        // Nor is it back by a count from before the limit (or of that moment), or one still at it.
        for counted in [None, week(since - 60_000, 3.0), week(since, 3.0), week(now, 100.0), week(now, 99.0), week(now, 90.0)] {
            *lock(&fake.counted) = counted;
            for t in [turn("t7", now - 60_000, 0), turn("t7", since - 1, since)] {
                let v = f.worked(&t);
                assert_eq!((v["back"].as_bool(), v["why"].as_str()), (Some(false), Some(NOT_BACK)), "{counted:?}: {v}");
            }
            assert_eq!(out(), (Some(reset), Some("spare".into())), "{counted:?}");
        }
        assert_eq!(fake.calls(), [told], "once, not at each turn");
        // It hit its limit again since: a count from between the two is an old one.
        lock(&f.book).mark_out("default", &weekly, Some(reset), now - 30_000);
        *lock(&fake.counted) = week(now - 40_000, 3.0);
        assert_eq!(f.worked(&turn("t7", now - 20_000, 0))["why"], NOT_BACK);
        assert_eq!(fake.calls().len(), 1);
        // Counted since, and really lower: a limit reset. It is back.
        *lock(&fake.counted) = week(now - 10_000, 3.6);
        let v = f.worked(&turn("t7", now - 20_000, 0));
        assert_eq!((v["back"].as_bool(), v["account"].as_str()), (Some(true), Some("default")), "{v}");
        let b = board();
        assert_eq!((b.list[0].out_until_ms, b.list[0].out_why.as_str(), b.starts_on.as_deref()), (None, "", Some("default")), "{b:?}");
        assert_eq!(b.list[0].seven_day, None, "the mod's 100 % is from before the reset: not known now");
        assert_eq!(
            fake.calls()[1..],
            [format!(
                "tell back The default account has usage again before its weekly limit reset (it was out until {}): a turn of release-notes went through at {}, and Claude Code counts 4% used.",
                failover::when(reset, now),
                failover::when(now, now)
            )]
        );
        let kept = failover::load_from(&dir.join("failover.json"));
        assert!(kept.out.is_empty() && kept.paid.is_empty() && kept.spent.is_empty() && kept.back["default"].windows == [reset], "{kept:?}");
        let st = f.status();
        assert_eq!((st["accounts"][0]["out_until_ms"].is_null(), st["accounts"][0]["back"]["by"].as_str()), (true, Some("release-notes")), "{st}");
        assert_eq!(f.worked(&turn("t7", now, 0))["why"], "no account is out");
        assert_eq!(fake.calls().len(), 2);
        // At its next limit it is out again, the mod's spent window with it.
        f.limited(hit("t7"));
        settled(&f, "t7");
        assert!(board().list[0].out_until_ms.is_some());
        assert_eq!(board().list[0].seven_day.as_ref().map(|w| w.used), Some(100.0), "spent again: as recorded");
        assert!(!failover::load_from(&dir.join("failover.json")).back.contains_key("default"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every account out, two sessions waiting. The user switches paid usage
    /// credits on in one of them, and it goes on: only that one. The other
    /// waits for the reset, and nothing new starts on that account.
    #[test]
    fn with_paid_credits_on_only_that_session_goes_on_and_the_rest_wait_for_the_reset() {
        let now = 1_794_580_550_000;
        let other = |address: &str, name: &str, account: &str| json!({
            "address": address, "state": "live", "name": name, "keep": false, "pid": 78, "cwd": "/w/docs",
            "foreground": { "argv": ["claude", "-n", name], "pid": 78, "cwd": "/w/docs" },
            "status": { "state": "idle", "app": "claude-code" }, "account": account
        });
        let fake = |now: u64| Fake {
            t: Mutex::new(session("t5", "fix-login")),
            accounts: vec![acc("default"), acc("spare")],
            now,
            others: vec![other("t6", "docs", "default"), other("t8", "menu", "spare")],
            ..Default::default()
        };
        let (f, calls, decisions, dir) = setup(fake(now));
        lock(&f.book).mark_out("spare", &Limit { what: "weekly limit".into(), ..Default::default() }, Some(now + 90 * 3_600_000), now - 60_000);
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert_eq!(f.limited(hit("t6"))["waiting"], true);
        let reset = lock(&f.book).out["default"].until_ms.unwrap();
        assert_eq!(f.board().unwrap().starts_on.as_deref(), Some("default"), "all out: the first, where it waits");
        // Its next turn goes through.
        assert_eq!(f.worked(&turn("t5", now - 600_000, now))["why"], NOT_BACK);
        assert!(!f.holding("t5") && f.holding("t6"));
        f.tick();
        assert!(f.holding("t6"), "not let go");
        assert_eq!(decisions.list(None, false)["count"], 1, "the card stays for the one that waits");
        let title = decisions.list(None, false)["decisions"][0]["title"].as_str().unwrap_or("").to_string();
        assert!(title.contains("docs") && !title.contains("fix-login"), "{title}");
        assert!(calls.calls().iter().all(|c| c.starts_with("tell out ")) && calls.calls().len() == 1, "nothing typed, nothing moved: {:?}", calls.calls());
        let b = f.board().unwrap();
        assert_eq!((b.list[0].out_until_ms, b.starts_on.as_deref()), (Some(reset), Some("spare")), "a new one waits on spare, it isn't paid on default");
        // The reset it named passes: it is back by itself, and the other goes on.
        let later = Arc::new(fake(reset + 1_000));
        let f2 = Failover::with(dir.join("failover.json"), decisions.clone(), later.clone());
        f2.tick();
        assert!(!f2.holding("t6"));
        assert!(later.calls().iter().any(|c| c.starts_with("note t6 The Claude account default has usage again after its 5-hour limit. Carry on")), "{:?}", later.calls());
        assert!(!later.calls().iter().any(|c| c.contains("t5")), "{:?}", later.calls());
        let kept = failover::load_from(&dir.join("failover.json"));
        assert!(!kept.out.contains_key("default") && kept.paid.is_empty(), "{kept:?}");
        assert_eq!(f2.board().unwrap().starts_on.as_deref(), Some("default"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A waiting session that works again, on an account still out, isn't
    /// moved off it in the middle of its turn when another account is back.
    #[test]
    fn a_waiting_session_that_works_again_isnt_moved_from_under_its_turn() {
        let now = 1_794_580_560_000;
        let limit = "● Running the tests.\n  ⎿  You've hit your 5-hour limit · resets 3pm\n\n> ";
        let on = "● Now the second file.\n\n> ";
        for (state, screen, waits, moved) in [("working", on, false, false), ("working", limit, false, true), ("idle", "> ", false, true), ("working", " \n", true, false)] {
            let fake = |now: u64, state: &str| {
                let mut t = session("t5", "fix-login");
                t["status"]["state"] = state.into();
                Fake { t: Mutex::new(t), accounts: vec![acc("default"), acc("spare")], now, screen: screen.into(), ..Default::default() }
            };
            let (f, _, decisions, dir) = setup(fake(now, "idle"));
            lock(&f.book).mark_out("spare", &Limit { what: "5-hour limit".into(), ..Default::default() }, Some(now + 60_000), now - 60_000);
            assert_eq!(f.limited(hit("t5"))["waiting"], true);
            let later = Arc::new(fake(now + 61_000, state));
            let f2 = Failover::with(dir.join("failover.json"), decisions, later.clone());
            assert!(failover::account_out(&lock(&f2.book), None, "default", now + 61_000).is_some(), "its own account is still out");
            f2.tick();
            assert_eq!(f2.holding("t5"), waits, "{state} {screen}");
            assert_eq!(later.calls().iter().any(|c| c.starts_with("end ")), moved, "{state} {screen}: {:?}", later.calls());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Paid usage credits on before the limit: no message ever comes, the
    /// mod's record alone reads 100 %. Nothing new starts there either, and
    /// a turn that goes through is told once.
    #[test]
    fn an_account_at_its_limit_by_the_mods_record_alone_gets_nothing_new() {
        let now = 1_794_580_570_000;
        let reset = now + 30 * 3_600_000;
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(reset) }) });
        let (f, fake, _, dir) =
            setup(Fake { t: Mutex::new(session("t7", "release-notes")), accounts: vec![acc("default"), acc("spare")], usage, now, ..Default::default() });
        let b = f.board().unwrap();
        assert_eq!((b.list[0].out_until_ms, b.starts_on.as_deref()), (Some(reset), Some("spare")));
        let kept = failover::load_from(&dir.join("failover.json"));
        assert_eq!(kept.spent["default"], reset, "for what starts a session: it reads no record of the mod's");
        for _ in 0..2 {
            assert_eq!(f.worked(&turn("t7", now + 1, 0))["why"], NOT_BACK);
        }
        assert_eq!(fake.calls().len(), 1, "{:?}", fake.calls());
        assert!(fake.calls()[0].starts_with("tell out A turn of release-notes went through on the default account, which is out of usage until "));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every account out: the sessions wait. The user uses a limit reset in
    /// one of them, and it goes on by itself: its account is back, and the
    /// others waiting for it go on too, with no card left.
    #[test]
    fn a_waiting_session_that_goes_on_brings_its_account_back_and_the_others_with_it() {
        let now = 1_794_580_600_000;
        let (f, fake, decisions, dir) = setup(Fake {
            t: Mutex::new(session("t5", "fix-login")),
            accounts: vec![acc("default")],
            now,
            others: vec![json!({
                "address": "t6", "state": "live", "name": "docs", "keep": false, "pid": 78, "cwd": "/w/docs",
                "foreground": { "argv": ["claude", "-n", "docs"], "pid": 78, "cwd": "/w/docs" },
                "status": { "state": "idle", "app": "claude-code" }, "account": "default"
            })],
            ..Default::default()
        });
        // The only one waiting goes on: the card goes with it.
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert_eq!(decisions.list(None, false)["count"], 1);
        let five = |used: f64| Some(failover::Counted { at_ms: now + 1, five_hour: Some(used), seven_day: Some(40.0) });
        *lock(&fake.counted) = five(0.0);
        assert_eq!(f.worked(&turn("t5", now - 600_000, now))["back"], true);
        assert!(!f.holding("t5"));
        assert_eq!(decisions.list(None, false)["count"], 0, "nothing waits: the card is gone");
        // Out again, two waiting.
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert_eq!(f.limited(hit("t6"))["waiting"], true);
        assert_eq!(decisions.list(None, false)["count"], 1);
        // Its prompt came before the limit, but its last turn ended on it: this one went through.
        assert_eq!(f.worked(&turn("t5", now - 600_000, now))["back"], true);
        assert!(!f.holding("t5"), "it goes on by itself");
        waited_out(&f, "t6"); // At once, not at the next tick.
        let calls = fake.calls();
        assert!(!calls.iter().any(|c| c.starts_with("note t5")), "nothing typed into the one already going: {calls:?}");
        assert!(calls.iter().any(|c| c.starts_with("note t6 The Claude account default has usage again after its 5-hour limit. Carry on")), "{calls:?}");
        assert!(calls.iter().any(|c| c == "tell back docs goes on: the default account has usage again."), "{calls:?}");
        assert_eq!(decisions.list(None, false)["count"], 0, "nothing waits: the card is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every account out, one session waiting: at the reset Claude Code goes
    /// on by itself ("Continue automatically at usage limit", on unless
    /// turned off), and a note of the tower's would be a second turn. Before
    /// the reset (a limit reset used) it still waits for that time: the
    /// tower's note goes in.
    #[test]
    fn a_session_claude_code_goes_on_with_at_the_reset_isnt_told_again() {
        let now = 1_794_580_600_000;
        let limit = "● Running the tests.\n  ⎿  You've hit your 5-hour limit · resets 3pm";
        let foot = "\n\n╭──────────────────────╮\n│ >                    │\n╰──────────────────────╯";
        let waits = format!("{limit}\n     Continuing automatically 3pm{foot}");
        let wont = format!("{limit}\n     Automatic continue was turned off · this task will not resume on its own{foot}");
        // At the reset, as the session's screen and status are then: the calls made.
        let at_reset = |screen: &str, state: &str, tower: Option<&str>| -> Vec<String> {
            let (f, _, decisions, dir) = setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], now, ..Default::default() });
            let mut h = hit("t5");
            if let Some(prompt) = tower {
                (h.tower, h.prompt) = (Some("tower-sandbox".into()), prompt.into());
            }
            assert_eq!(f.limited(h)["waiting"], true);
            let resets = lock(&f.book).waiting[0].limit.resets_ms.expect("the reset is read");
            let mut t = session("t5", "fix-login");
            t["status"]["state"] = state.into();
            let later = Arc::new(Fake { t: Mutex::new(t), accounts: vec![acc("default")], now: resets + 1_000, screen: screen.into(), ..Default::default() });
            let f2 = Failover::with(dir.join("failover.json"), decisions.clone(), later.clone());
            f2.tick();
            assert!(!f2.holding("t5"), "it waits no more");
            assert_eq!(decisions.list(None, false)["count"], 0, "the card is gone");
            let _ = std::fs::remove_dir_all(&dir);
            later.calls()
        };
        let noted = |calls: &[String]| calls.iter().any(|c| c.starts_with("note t5 The Claude account default has usage again after its 5-hour limit. Carry on"));
        let told = |calls: &[String]| calls.iter().any(|c| c == "tell back fix-login goes on: the default account has usage again.");
        // Claude Code says it goes on at the reset: the tower sends nothing.
        let calls = at_reset(&waits, "idle", None);
        assert!(!calls.iter().any(|c| c.starts_with("note t5")) && told(&calls), "{calls:?}");
        // It went on already, and works: nothing either.
        let calls = at_reset("", "working", None);
        assert!(!calls.iter().any(|c| c.starts_with("note t5")) && told(&calls), "{calls:?}");
        // Turned off, or a screen that says nothing of it: the tower's note, as before.
        for screen in [wont.as_str(), limit, ""] {
            let calls = at_reset(screen, "idle", None);
            assert!(noted(&calls) && told(&calls), "{screen}: {calls:?}");
        }
        // A tower waiting: its note is the user's own request, which Claude Code's continue
        // may not answer, so it goes in whatever its screen says.
        let calls = at_reset(&waits, "idle", Some("[voice] how is the sandbox doing?"));
        assert!(calls.iter().any(|c| c == "tower tower-sandbox t5 [voice] how is the sandbox doing?"), "{calls:?}");
        // Back before the reset (`tower failover clear` after a limit reset): Claude Code still
        // waits for 3pm, so the tower's note goes in, whatever its screen says.
        let (f, fake, _, dir) =
            setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], now, screen: waits.clone(), ..Default::default() });
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert!(lock(&f.book).waiting[0].limit.resets_ms.is_some_and(|r| r > now));
        assert_eq!(f.clear("").unwrap()["going_on"], 1);
        waited_out(&f, "t5");
        assert!(noted(&fake.calls()), "{:?}", fake.calls());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every account out, one session waiting, the mod recording the week
    /// spent: `tower failover clear` (after a limit reset) brings the
    /// account back, and the one waiting goes on, told to: it isn't dropped.
    #[test]
    fn failover_clear_brings_the_accounts_back_and_the_waiting_go_on() {
        let now = 1_794_580_600_000;
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 30 * 3_600_000) }) });
        let (f, fake, decisions, dir) = setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], usage, now, ..Default::default() });
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        assert_eq!(decisions.list(None, false)["count"], 1);
        assert_eq!(f.clear("").unwrap()["going_on"], 1);
        waited_out(&f, "t5");
        let calls = fake.calls();
        assert!(calls.iter().any(|c| c.starts_with("note t5 The Claude account default has usage again after its 5-hour limit. Carry on")), "{calls:?}");
        assert_eq!(decisions.list(None, false)["count"], 0, "the card is gone");
        let b = f.board().unwrap();
        assert_eq!((b.list[0].out_until_ms, b.list[0].seven_day.as_ref()), (None, None), "{b:?}");
        assert_eq!(f.status()["accounts"][0]["back"]["by"], failover::BY_CLEAR);
        assert_eq!(failover::said_back("19:20", failover::BY_CLEAR), "has usage again since 19:20, before its reset (you said so: tower failover clear)");
        assert_eq!(failover::said_back("19:20", "fix-login"), "has usage again since 19:20, before its reset (a turn of fix-login went through, and Claude Code counts it lower)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The user used a limit reset on one account and says so: that one is
    /// back at once, whatever Claude Code counts; the other stays out.
    #[test]
    fn the_users_word_brings_back_the_account_they_name_and_no_other() {
        let now = 1_794_580_610_000;
        let reset = now + 30 * 3_600_000;
        let full = Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(reset) }) };
        let usage: BTreeMap<String, Usage> = ["default", "spare"].map(|a| (a.to_string(), full.clone())).into();
        let (f, fake, decisions, dir) =
            setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default"), acc("spare"), acc("third")], usage, now, ..Default::default() });
        for a in ["default", "third"] {
            lock(&f.book).mark_out(a, &Limit { what: "weekly limit".into(), ..Default::default() }, Some(reset), now - 60_000);
        }
        f.board();
        assert_eq!(f.worked(&turn("t5", now - 1, 0))["why"], NOT_BACK);
        assert_eq!(f.limited(hit("t5"))["waiting"], true);
        // A name no account has: nothing is taken back.
        assert!(f.clear("work").unwrap_err().to_string().contains("no Claude account"));
        assert_eq!(f.board().unwrap().list.iter().filter(|l| l.out_until_ms.is_some()).count(), 3);
        let v = f.clear("Default").unwrap();
        assert_eq!((v["account"].as_str(), v["forgot_out"].as_u64(), v["going_on"].as_u64()), (Some("default"), Some(1), Some(1)), "{v}");
        waited_out(&f, "t5");
        assert!(fake.calls().iter().any(|c| c.starts_with("note t5 The Claude account default has usage again")), "{:?}", fake.calls());
        assert_eq!(decisions.list(None, false)["count"], 0);
        let b = f.board().unwrap();
        assert_eq!(b.list.iter().map(|l| l.out_until_ms).collect::<Vec<_>>(), [None, Some(reset), Some(reset)]);
        assert_eq!(b.starts_on.as_deref(), Some("default"));
        assert!(lock(&f.book).paid.is_empty());
        assert_eq!(f.clear("default").unwrap()["forgot_out"], 0, "it isn't out now");
        // None named: every one. While the mod doesn't answer, those the tower found, and it says so.
        *lock(&fake.silent) = true;
        assert!(f.clear("spare").unwrap_err().to_string().contains("the accounts mod didn't answer"));
        let v = f.clear("").unwrap();
        assert_eq!((v["forgot_out"].as_u64(), v["unread"].as_str()), (Some(1), Some("no answer in time")), "{v}");
        *lock(&fake.silent) = false;
        assert_eq!(f.board().unwrap().list.iter().map(|l| l.out_until_ms).collect::<Vec<_>>(), [None, Some(reset), None]);
        let v = f.clear("").unwrap();
        assert_eq!((v["forgot_out"].as_u64(), v.get("unread")), (Some(1), None), "{v}");
        assert!(f.board().unwrap().list.iter().all(|l| l.out_until_ms.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the daemon reads off each hook event, as it does: the session
    /// before the registry takes the event, the change, the session after.
    #[test]
    fn a_turn_that_went_through_is_read_off_the_hooks_with_its_session() {
        let dir = std::env::temp_dir().join(format!("tower-turn-of-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let r = super::super::sessions::Sessions::at(dir.join("sessions.json"));
        let t0 = crate::history::now_ms();
        let ev = |event: &str, at: u64| super::super::sessions::AgentEvent {
            app: "claude-code".into(),
            event: event.into(),
            terminal: "t5".into(),
            session_id: "s1".into(),
            transcript: "/w/s1.jsonl".into(),
            text: "ok".into(),
            at_ms: at,
            ..Default::default()
        };
        let take = |e: super::super::sessions::AgentEvent| {
            let was = r.get(&e.terminal);
            let change = r.apply(&e);
            Turn::of(&e, &change, was.as_ref(), r.get(&e.terminal).as_ref())
        };
        assert_eq!(take(ev("prompt", t0)), None);
        assert_eq!(take(ev("stop", t0 + 10)), Some(Turn { terminal: "t5".into(), prompted_ms: t0, limited_ms: 0, transcript: "/w/s1.jsonl".into(), t: None }));
        // Its turn ended on the limit; a notice since; then one went through.
        assert_eq!(take(ev("limited", t0 + 20)), None);
        assert_eq!(take(ev("permission", t0 + 30)), None);
        assert_eq!(take(ev("stop", t0 + 40)).map(|t| (t.prompted_ms, t.limited_ms)), Some((t0, t0 + 20)));
        assert_eq!(take(ev("stop", t0 + 50)).map(|t| t.limited_ms), Some(0), "once");
        // A stop whose last words are the limit's message didn't go through.
        let limit = super::super::sessions::AgentEvent { text: "You've hit your weekly limit · resets Mon 9am".into(), ..ev("stop", t0 + 52) };
        assert_eq!(take(limit), None);
        // A spooled stop older than what the registry has, a turn that failed, and Codex's: none.
        assert_eq!(take(ev("stop", t0 + 45)), None);
        assert_eq!(take(ev("stop-failed", t0 + 60)), None);
        assert_eq!(take(super::super::sessions::AgentEvent { app: "codex".into(), ..ev("stop", t0 + 70) }), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Out by what the mod records alone (a limit the tower didn't see, or
    /// one whose own reset it didn't know and that it forgot after an hour):
    /// back the same way, by a count since the turn began, for no message
    /// says when it last hit its limit; `tower failover clear` does too.
    #[test]
    fn an_account_out_by_the_mods_record_alone_comes_back_the_same_way() {
        let now = 1_794_580_800_000;
        let reset = now + 30 * 3_600_000;
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(reset) }) });
        let fake = || Fake { t: Mutex::new(session("t7", "release-notes")), accounts: vec![acc("default"), acc("spare")], usage: usage.clone(), now, ..Default::default() };
        let (f, calls, _, dir) = setup(fake());
        // Not looked at yet: nothing to go by.
        assert_eq!(f.worked(&turn("t7", now + 1, 0))["why"], "no account is out");
        assert_eq!(f.board().unwrap().list[0].out_until_ms, Some(reset), "out by the record");
        *lock(&calls.counted) = week(now + 5, 2.0);
        assert_eq!(f.worked(&turn("t7", now + 9, 0))["why"], NOT_BACK, "counted before this turn");
        assert_eq!(f.worked(&turn("t7", now + 1, now + 7))["why"], NOT_BACK, "counted before the limit its last turn ended on");
        // A terminal Herdr (here) doesn't know, but the hook had it: that is the one read.
        assert_eq!(f.worked(&turn("t8", now + 1, now))["why"], "no live terminal of this machine");
        let mut handed = session("t8", "release-notes");
        handed["account"] = "default".into();
        let v = f.worked(&Turn { t: Some(handed), ..turn("t8", now + 1, 0) });
        assert_eq!(v["back"], true, "{v}");
        let b = f.board().unwrap();
        assert_eq!((b.list[0].out_until_ms, b.list[0].seven_day.as_ref(), b.starts_on.as_deref()), (None, None, Some("default")));
        assert!(calls.calls()[1].starts_with("tell back The default account has usage again before its weekly limit reset (it was out until "), "{:?}", calls.calls());
        let _ = std::fs::remove_dir_all(&dir);
        // `tower failover clear`: what the tower found and what the mod records as spent, both forgotten.
        let (f, _, _, dir) = setup(fake());
        lock(&f.book).mark_out("default", &Limit { what: "weekly limit".into(), ..Default::default() }, Some(reset), now - 60_000);
        assert_eq!(f.board().unwrap().list[0].out_until_ms, Some(reset));
        assert_eq!(f.clear("").unwrap()["forgot_out"], 1);
        let b = f.board().unwrap();
        assert_eq!((b.list[0].out_until_ms, b.list[0].seven_day.as_ref(), b.starts_on.as_deref()), (None, None, Some("default")), "{b:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A model's limit isn't a window Claude Code's count tells of: a turn on
    /// that model may be paid, one on another model was never held. Out until
    /// its reset, or the user's word.
    #[test]
    fn a_models_limit_stays_until_its_reset_or_the_users_word() {
        let now = 1_794_580_700_000;
        let (f, fake, _, dir) =
            setup(Fake { t: Mutex::new(session("t7", "release-notes")), accounts: vec![acc("default"), acc("spare")], now, ..Default::default() });
        let fable = failover::limit_of("rate_limit", "You've reached your Fable limit for this week. Switch models?", now).unwrap();
        lock(&f.book).mark_out("default", &fable, Some(now + 86_400_000), now - 60_000);
        *lock(&fake.counted) = week(now, 3.0);
        let transcript = dir.join("t7.jsonl");
        let reply = |model: &str| json!({ "type": "assistant", "message": { "role": "assistant", "model": model, "content": "done" } }).to_string();
        let went = |model: &str| {
            std::fs::write(&transcript, reply(model)).unwrap();
            f.worked(&Turn { terminal: "t7".into(), prompted_ms: now, limited_ms: 0, transcript: transcript.display().to_string(), t: None })
        };
        assert_eq!(went("claude-opus-5-5")["back"], false, "an Opus turn says nothing of Fable's limit");
        assert!(fake.calls().is_empty(), "nor is it paid: {:?}", fake.calls());
        assert_eq!(went("claude-fable-5-2")["why"], NOT_BACK);
        assert!(lock(&f.book).out.contains_key("default") && fake.calls().len() == 1, "{:?}", fake.calls());
        f.clear("default").unwrap();
        assert!(lock(&f.book).out.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A weekly limit whose message names no time: out until the week the
    /// mod records resets (99 % there at the limit), not for an hour.
    #[test]
    fn a_limit_that_names_no_time_lasts_until_its_window_resets() {
        let now = 1_794_580_710_000;
        let reset = now + 30 * 3_600_000;
        let window = |used: f64, resets_ms: u64| Some(crate::accounts::Window { used, resets_ms: Some(resets_ms) });
        let mut usage = BTreeMap::new();
        usage.insert("default".to_string(), Usage { five_hour: window(20.0, now + 3_600_000), seven_day: window(99.0, reset) });
        for (text, until) in [("You've hit your weekly limit", Some(reset)), ("You've hit your 5-hour limit", Some(now + 3_600_000)), ("You're out of usage credits", None)] {
            let (f, _, _, dir) = setup(Fake { t: Mutex::new(session("t5", "fix-login")), accounts: vec![acc("default")], usage: usage.clone(), now, ..Default::default() });
            f.limited(Hit { text: text.into(), ..hit("t5") });
            assert_eq!(lock(&f.book).out["default"].until_ms, until, "{text}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
