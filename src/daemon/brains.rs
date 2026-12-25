//! The brains in the daemon (see `crate::brains`): which run, which space
//! each is for, who gets a note or a request, and when a space's own brain
//! is started and stopped.
//!
//! - The radar tells it of every brain terminal it sees (`seen`, `gone`):
//!   the main one and each `tower-<space>`. That is all it knows them by,
//!   so a restarted daemon finds the brains that were running again.
//! - With the missions' look at the sessions (every 20 seconds, and when
//!   one starts or ends) comes `round`: `brains::step` says which spaces'
//!   brains to start or stop, and each running one's instructions are
//!   written again as its space stands now.
//! - `note` and `ask` hand a note or a request to the brain of its space
//!   when that one can take it, else to the main brain.
//! - The state carries them: `brains`, `brain_model`, and each mission's
//!   `tower`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::book::{self, Pending};
use super::decisions::Decisions;
use super::narrate::Narrator;
use super::state::{Shared, lock};
use super::tts::Mouth;
use super::watch::{Had, Watches};
use crate::brain::inside::{Inside, inside};
use crate::brain::start::{NotYet, Theirs};
use crate::brain::{self, Away, Target};
use crate::brains::{self, Do, Down, Known, Life, SpaceNow, To};
use crate::config::Config;
use crate::hc;

#[derive(Clone)]
pub struct Brains {
    inner: Arc<Mutex<Inner>>,
    shared: Shared,
    narrator: Narrator,
}

#[derive(Default)]
struct Inner {
    /// Every brain terminal Herdr has, by its name.
    known: BTreeMap<String, Known>,
    /// What is kept about each space's brain between looks.
    lives: BTreeMap<String, Life>,
    /// The spaces that are due a brain of their own, as of the last look.
    wanted: BTreeSet<String>,
    /// The brains this daemon restarted to run them in the user's login
    /// shell (`brains::to_restart_for_shell`): each once.
    reshelled: BTreeSet<String>,
    /// Since when memory has been too tight for bug work, while it is.
    tight_since: Option<u64>,
    /// The main brain's life, as `lives` has the spaces' (`brains::main_due`).
    main: Life,
    /// Starts that came to nothing, by the brain's name: how many in a row, and why the last did.
    failed: BTreeMap<String, (u32, String)>,
    /// Since when a brain has been on its way up.
    starting: BTreeMap<String, u64>,
    /// The brains that got through their start: a question on their screen is one of their work.
    ran: BTreeSet<String>,
    /// Since when the shell in a brain's terminal is busy in itself, or is typed in, and which.
    busy: BTreeMap<String, (u64, NotYet)>,
    /// The planners that don't start, and why (the plans say so: `planner_down`).
    planners: BTreeMap<String, NotYet>,
    /// Since when a shell of a space's own brain has stood where none is due (`brains::leftovers`).
    unneeded: BTreeMap<String, u64>,
    /// The brains the card tells of. None: this run hasn't looked yet.
    told: Option<BTreeSet<String>>,
}

static RUNNING: OnceLock<Brains> = OnceLock::new();

/// Where what a brain isn't there for is kept, and who tells the user when
/// one doesn't start. (Both are the radar's, which starts after the brains.)
static KEEPS: OnceLock<(Watches, Decisions)> = OnceLock::new();

pub(super) fn keep_in(watches: Watches, decisions: Decisions) {
    let _ = KEEPS.set((watches, decisions));
}

fn keeper() -> Option<&'static Watches> {
    KEEPS.get().map(|k| &k.0)
}

/// The tower itself is at that terminal: what runs there is being moved to
/// another account, or restarted. A shell that stands there is about to be used.
pub fn held(address: &str) -> bool {
    super::failover::holds(address) || super::restart::holds(address)
}

/// The daemon's brains, once it runs (None in a command, and in tests).
pub fn get() -> Option<&'static Brains> {
    RUNNING.get()
}

/// The settings as config.toml has them now (a file that doesn't read: as they last read).
fn settings() -> Config {
    Config::live()
}

/// A terminal's command line: its agent's own (`claude …` once `cca` or a
/// shell started it: a brain moved to another account runs in the shell
/// Herdr kept), else what the terminal was started with.
fn argv_of(t: &Value) -> Vec<String> {
    let of = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect() };
    let fg = of(&t["foreground"]["argv"]);
    if fg.first().is_some_and(|p| matches!(p.rsplit('/').next(), Some("claude" | "codex"))) {
        return fg;
    }
    of(&t["argv"])
}

/// A brain's terminal as the tower keeps it, on what it knew (`before`): a
/// look that says less (a row of `hc ls` has no labels and no command line)
/// blanks nothing.
pub fn known_of(name: &str, t: &Value, before: Option<&Known>) -> Known {
    let argv = argv_of(t);
    let main = !brains::is_space_brain(name);
    // Live is Herdr's word for the terminal: a shell may be all that stands there. (A look that doesn't say: as it was.)
    let stands = t["state"].as_str().is_none_or(|s| s == "live");
    let now = inside(t);
    let empty = stands && now.absent().unwrap_or_else(|| before.is_some_and(|b| b.empty));
    let pid = t["pid"].as_u64().or_else(|| before.and_then(|b| b.pid));
    Known {
        name: name.to_string(),
        // Its label says its space; a look without labels keeps what was known; its folder knows too.
        space: match main {
            true => None,
            false => t["labels"][brains::LABEL_SPACE]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| before.and_then(|b| b.space.clone()))
                .or_else(|| brains::card_of(name).map(|c| c.space)),
        },
        address: t["address"].as_str().map(String::from).or_else(|| before.map(|b| b.address.clone())).unwrap_or_default(),
        live: stands && !empty,
        empty,
        pid,
        under: match now {
            Inside::Agent | Inside::Starting => pid.filter(|p| t["foreground"]["pid"].as_u64().is_some_and(|f| f != *p)),
            _ => before.and_then(|b| b.under),
        },
        status: hc::status(t),
        argv: if argv.is_empty() { before.map(|b| b.argv.clone()).unwrap_or_default() } else { argv },
        created_ms: hc::created_ms(t).or_else(|| before.and_then(|b| b.created_ms)),
        // Its claude's own (a look with no pid, or while cca starts it: as it was).
        account: t["state"].as_str().is_none_or(|s| s == "live").then(|| crate::accounts::of_terminal(t)).flatten().or_else(|| before.and_then(|b| b.account.clone())),
        launched: match t["argv"].as_array() {
            Some(a) if !a.is_empty() => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            _ => before.map(|b| b.launched.clone()).unwrap_or_default(),
        },
    }
}

/// The spaces' own brains as each mission's `tower`: `{"name", "status",
/// "address", "account"}` for a space that has one (`status`: `ready`, `working`,
/// `starting`, `blocked`; `off` for one that is due and doesn't run).
pub fn towers_of(known: &[Known], wanted: &BTreeSet<String>) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for space in wanted {
        out.insert(space.clone(), json!({ "name": brains::name_for(space), "status": "off", "address": null, "account": null }));
    }
    for k in known.iter().filter(|k| k.live) {
        if let Some(space) = &k.space {
            out.insert(space.clone(), json!({ "name": k.name, "status": k.word(), "address": k.address, "account": k.account }));
        }
    }
    out
}

/// Each mission's `tower`, set from `towers` (by the space's name, any case; none: null).
pub fn mark_missions(missions: &mut Value, towers: &BTreeMap<String, Value>) {
    for m in missions["spaces"].as_array_mut().into_iter().flatten() {
        let name = m["name"].as_str().unwrap_or("").to_string();
        m["tower"] = towers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
    }
}

/// The brains as the state lists them: the main one first.
pub fn listed(known: &[Known]) -> Vec<Value> {
    let mut rows: Vec<&Known> = known.iter().filter(|k| k.live).collect();
    rows.sort_by(|a, b| (a.space.is_some(), &a.name).cmp(&(b.space.is_some(), &b.name)));
    rows.iter()
        .map(|k| {
            let s = brains::started_with(&k.argv);
            json!({ "name": k.name, "space": k.space, "address": k.address, "status": if k.status == hc::SessionStatus::Starting { "starting" } else { k.status.word() }, "model": s.model, "effort": s.effort, "account": k.account })
        })
        .collect()
}

/// The brains that run, for the model's report.
pub fn running_of(known: &[Known]) -> Vec<brains::Running> {
    let mut rows: Vec<&Known> = known.iter().filter(|k| k.live).collect();
    rows.sort_by(|a, b| (a.space.is_some(), &a.name).cmp(&(b.space.is_some(), &b.name)));
    rows.iter().map(|k| brains::Running { brain: k.name.clone(), space: k.space.clone(), address: k.address.clone(), argv: k.argv.clone() }).collect()
}

/// The spaces' brains now, for the missions (`{}` before the daemon's brains run).
pub fn towers() -> BTreeMap<String, Value> {
    match get() {
        Some(b) => {
            let inner = lock(&b.inner);
            towers_of(&inner.known.values().cloned().collect::<Vec<_>>(), &inner.wanted)
        }
        None => BTreeMap::new(),
    }
}

/// A terminal at this address is a brain the tower knows.
pub fn is_brain_address(address: &str) -> bool {
    get().is_some_and(|b| lock(&b.inner).known.values().any(|k| k.address == address))
}

/// The brain whose terminal this is: its name.
pub fn name_at(address: &str) -> Option<String> {
    get().and_then(|b| lock(&b.inner).known.values().find(|k| k.address == address || k.name == address).map(|k| k.name.clone()))
}

/// The space of the brain called `name` (None: the main one, or not known).
pub fn space_of(name: &str) -> Option<String> {
    get().and_then(|b| lock(&b.inner).known.get(name).and_then(|k| k.space.clone()))
}

/// The radar saw a brain's terminal (`name`: `tower`, `tower-<space>`).
pub fn seen(name: &str, t: &Value) {
    if let Some(b) = get() {
        b.seen(name, t);
    }
}

/// The radar lost the terminal at `address`.
pub fn gone(address: &str) {
    if let Some(b) = get() {
        b.gone(address);
    }
}

/// Where what is about `space` goes now.
pub(super) fn target(space: Option<&str>) -> Target {
    let Some(b) = get() else { return Target::main() };
    let known: Vec<Known> = lock(&b.inner).known.values().cloned().collect();
    match brains::route(space, settings().brains.per_space, &known) {
        To::Main => Target::main(),
        To::Space { brain, address, space } => Target { name: brain, terminal: address, space: Some(space) },
    }
}

/// Whether the user talks with the tower that hears about `space` (None: the
/// main one) now: its turn is theirs, or they were with it a moment ago.
pub fn talking(space: Option<&str>, now: u64) -> bool {
    let to = target(space);
    let t = crate::hc::get(&to.terminal);
    let status = t.as_ref().map(|t| (crate::hc::status_live(t), t["status_ms"].as_u64().unwrap_or(0)));
    in_talk(brain::turn_of(&to.name).user == Some(true), status, brain::last_asked(&to.name).map(|(at, _)| at), now)
}

/// `talking`, from what is known: whether the tower's latest turn began with
/// the user's words, its status and since when, and when they last asked it.
fn in_talk(theirs: bool, status: Option<(crate::hc::SessionStatus, u64)>, asked: Option<u64>, now: u64) -> bool {
    let lately = |at: u64| now.saturating_sub(at) < crate::agenda::LAST_WORD_MS;
    asked.is_some_and(lately) || (theirs && status.is_some_and(|(s, since)| s.passing() || (s.ready() && lately(since))))
}

/// Where a session's message for the main brain goes instead: the address
/// of its own space's brain, when that space has one that can take it (a
/// session's own tower is its space's). None: as it was addressed.
pub fn own_tower_of(sender_space: Option<&str>, sender_is_brain: bool, to_main: bool) -> Option<String> {
    let b = get()?;
    let known: Vec<Known> = lock(&b.inner).known.values().cloned().collect();
    match brains::session_to(sender_space, sender_is_brain, to_main, settings().brains.per_space, &known) {
        To::Space { address, .. } => Some(address),
        To::Main => None,
    }
}

/// The space a session is in, as Herdr says now.
fn space_at(address: &str) -> Option<String> {
    hc::get(address).as_ref().and_then(crate::spaces::space_of)
}

/// `note`, for a note that names its session (`[question] t5 …`): to the
/// brain of that session's space.
pub fn note_about(text: &str, record: bool) -> Result<()> {
    let space = get().and_then(|_| brains::note_space(None, text, &space_at));
    note(space.as_deref(), text, record)
}

/// Hands a note to the brain it belongs to: the brain of `space`, if that
/// space has one that can take it; else the main brain. A space's brain
/// that fails to take it (ended this moment, stuck on its own screen)
/// passes it to the main one too, so nothing is dropped.
///
/// Where neither is there (only a shell stands in its terminal, or it is
/// just starting) it is kept, and goes in once one runs: that is no error.
pub fn note(space: Option<&str>, text: &str, record: bool) -> Result<()> {
    or_keep(keeper(), space, "", text, record, || to_its_brain(space, |_| false, |to| brain::note_to(to, text, record)))
}

/// `note`, for one that holds the user's own words (their answer to a card,
/// say). Where no brain is there it is kept however long, and says when they
/// said it; `waits` is what they hear when none comes for minutes.
pub(super) fn note_theirs(space: Option<&str>, text: &str, record: bool, waits: &str) -> Result<()> {
    or_keep_as(keeper(), space, "", text, record, Some(waits), || to_its_brain(space, |_| false, |to| brain::note_to(to, text, record)))
}

/// Hands `text` to the brain called `name` if it is there now: it isn't kept
/// for it, the caller has somebody else for it.
pub(super) fn note_now(name: &str, text: &str) -> Result<()> {
    let to = named(name).ok_or(Away::Absent)?;
    brain::note_to(&to, text, false)
}

/// `note`, for the one brain `to`.
pub(super) fn note_or_keep(to: &Target, text: &str) -> Result<()> {
    or_keep(keeper(), to.space.as_deref(), &to.name, text, false, || brain::note_to(to, text, false))
}

/// `text`, on which `to` stopped at its account's limit, once more: the user's words are still theirs. (Kept for
/// one that doesn't run they are handed on later all the same, but as a note: they answer no card then.)
pub(super) fn again_or_keep(to: &Target, text: &str) -> Result<()> {
    or_keep(keeper(), to.space.as_deref(), &to.name, text, false, || brain::again(to, text))
}

/// Hands a note on with `hand`, or keeps it (in `keeper`) when its brain
/// isn't there, or when older ones wait for that brain: they go first.
/// `to`: the one brain it is for (empty: its space's, else the main one).
fn or_keep(keeper: Option<&Watches>, space: Option<&str>, to: &str, text: &str, record: bool, hand: impl FnOnce() -> Result<()>) -> Result<()> {
    or_keep_as(keeper, space, to, text, record, None, hand)
}

/// `or_keep`. `theirs`: the user's own words are in it, and this is what they
/// hear when it waits for long (`Pending::theirs`).
fn or_keep_as(keeper: Option<&Watches>, space: Option<&str>, to: &str, text: &str, record: bool, theirs: Option<&str>, hand: impl FnOnce() -> Result<()>) -> Result<()> {
    let keep = |w: &Watches| {
        w.keep_for_brain(Pending {
            space: space.map(String::from),
            msg: text.into(),
            kind: book::KEPT.into(),
            at_ms: crate::history::now_ms(),
            to: to.into(),
            record,
            theirs: theirs.is_some(),
            speech: theirs.unwrap_or_default().into(),
            ..Default::default()
        })
    };
    if let Some(w) = keeper
        && older_wait(w, &whose(to, space))
    {
        keep(w);
        return Ok(());
    }
    match (hand(), keeper) {
        (Err(e), Some(w)) if e.is::<Away>() => {
            keep(w);
            Ok(())
        }
        (r, _) => r,
    }
}

/// The brain that gets what is kept for `to`, or for `space`, now: its name.
fn whose(to: &str, space: Option<&str>) -> String {
    if to.is_empty() { target(space).name } else { to.to_string() }
}

/// Something kept waits for the brain called `name`.
fn older_wait(w: &Watches, name: &str) -> bool {
    w.keeps(|p| whose(&p.to, p.space.as_deref()) == name)
}

/// Hands on what the radar owes the brains, and what is kept for them.
pub(super) trait Hands {
    /// The brain that what is for `to`, or for `space`, goes to now.
    fn whose(&self, to: &str, space: Option<&str>) -> String;
    fn note(&self, space: Option<&str>, text: &str, record: bool) -> Result<()>;
    /// What was kept, as it is. `going` is asked right before its first key,
    /// with the terminal and the text as it is typed there.
    fn kept(&self, p: &Pending, going: &dyn Fn(&str, &str) -> bool) -> Result<()>;
    /// Whether what was being typed stands in the transcript of the session it
    /// was typed into, whoever has that terminal by now. None: that can't be told.
    fn arrived(&self, g: &book::Going) -> Option<bool> {
        super::arrived::left_behind(&g.text, &g.places)
    }
}

pub(super) struct Handing<'a> {
    pub shared: &'a Shared,
    pub mouth: &'a Mouth,
}

impl Hands for Handing<'_> {
    fn whose(&self, to: &str, space: Option<&str>) -> String {
        whose(to, space)
    }

    fn note(&self, space: Option<&str>, text: &str, record: bool) -> Result<()> {
        note_soon(space, text, record)
    }

    fn kept(&self, p: &Pending, going: &dyn Fn(&str, &str) -> bool) -> Result<()> {
        if p.kind == book::ASKED {
            // As it is asked now: with what the radar and the plans have for the main brain.
            let waits = super::plans::waiting(None);
            brain::ask_late(&p.msg, &with_findings(with_mcp(super::stt::radar(self.shared), &p.msg), &waits), &p.source, p.at_ms, p.again, going)?;
            waits.iter().for_each(|(_, w)| super::plans::told(w));
            self.mouth.asked(&p.msg, p.phone.clone(), p.aloud);
            return Ok(());
        }
        let words = p.words(crate::history::now_ms());
        match p.to.as_str() {
            "" => to_its_brain(p.space.as_deref(), |e| e.is::<hc::NotFree>() || e.is::<brain::TakenBack>() || e.is::<brain::MayBeIn>(), |to| brain::kept_soon(to, &words, p.record, going)),
            name => brain::kept_soon(&named(name).ok_or(Away::Absent)?, &words, p.record, going),
        }
    }
}

/// Tests have one brain for each space, and what is typed there.
#[cfg(test)]
impl Hands for &dyn Fn(Option<&str>, &str, bool) -> Result<()> {
    fn whose(&self, to: &str, space: Option<&str>) -> String {
        if to.is_empty() { space.unwrap_or("tower").into() } else { to.into() }
    }

    fn note(&self, space: Option<&str>, text: &str, record: bool) -> Result<()> {
        self(space, text, record)
    }

    fn kept(&self, p: &Pending, going: &dyn Fn(&str, &str) -> bool) -> Result<()> {
        let words = p.words(crate::history::now_ms());
        if !going("", &words) {
            return Err(brain::TakenBack.into());
        }
        self(p.space.as_deref(), &words, p.record)
    }
}

/// Keeps what the user said, when `asked` (`ask`'s error) is that no brain is
/// there: it is in the chat from now on, and the main brain gets it once it
/// runs, with the time it was said. What the user hears of it; None: not kept.
pub(super) fn keep_words(shared: &Shared, space: Option<&str>, text: &str, phone: Option<String>, source: &str, spoken: bool, asked: &anyhow::Error) -> Option<String> {
    let away = *asked.downcast_ref::<Away>()?;
    let w = keeper()?;
    let name = space.map(str::trim).filter(|s| !s.is_empty()).map(|s| space_named(shared, s));
    // (As the main brain would have had it: `ask`.)
    let words = name.as_deref().map_or(text.to_string(), |n| in_space(n, text));
    let at = crate::history::now_ms();
    if let Some(n) = &name {
        super::goals::heard(n, text, at, "the main tower");
    }
    let (said, from) = (words.clone(), source.to_string());
    crate::history::later(move || crate::history::record_request_at(at, &said, &from, None));
    w.keep_for_brain(Pending { msg: words, kind: book::ASKED.into(), at_ms: at, to: brain::name(), source: source.into(), phone, aloud: spoken, ..Default::default() });
    let comes = get().is_some_and(|b| lock(&b.inner).known.get(&brain::name()).is_some_and(|k| k.empty && !k.left()));
    Some(kept_words(away, comes))
}

/// What the user hears when their words are kept. `comes`: the brain is started again by itself.
fn kept_words(away: Away, comes: bool) -> String {
    match (away, comes) {
        (Away::Starting, _) => "The tower is only just starting. It gets this in a moment.",
        (Away::Absent, true) => "The tower isn't running. It is being started again, and gets this then.",
        (Away::Absent, false) => "The tower isn't running. It gets this once it does: start it with tower up.",
    }
    .into()
}

/// `note`, for a caller that has notes for others too. While somebody else
/// is at that brain's terminal it is handed to nobody (`hc::NotFree`), not
/// to the main brain either: the caller has it again at its next round.
pub fn note_soon(space: Option<&str>, text: &str, record: bool) -> Result<()> {
    to_its_brain(space, |e| e.is::<hc::NotFree>(), |to| brain::note_soon(to, text, record))
}

/// `keeps`: an error after which the caller has the note again itself.
fn to_its_brain(space: Option<&str>, keeps: impl Fn(&anyhow::Error) -> bool, hand: impl Fn(&Target) -> Result<()>) -> Result<()> {
    let to = if get().is_none() { Target::main() } else { target(space) };
    match hand(&to) {
        Err(e) if to.space.is_some() && !keeps(&e) => {
            eprintln!("[brains] {} can't take it ({e:#}): to the main brain", to.name);
            hand(&Target::main())
        }
        r => r,
    }
}

/// `note_about`, for a note nobody has again when it isn't taken, from where
/// nothing may wait for long (the radar's round): at once, else on a thread
/// of its own, once that brain's terminal is free.
pub fn note_about_or_later(text: &str, record: bool) {
    let space = get().and_then(|_| brains::note_space(None, text, &space_at));
    let failed = |e: anyhow::Error| eprintln!("[questions] the brain can't take it: {e:#}");
    match or_keep(keeper(), space.as_deref(), "", text, record, || note_soon(space.as_deref(), text, record)) {
        Err(e) if e.is::<hc::NotFree>() => {
            let text = text.to_string();
            thread::spawn(move || note(space.as_deref(), &text, record).unwrap_or_else(failed));
        }
        r => r.unwrap_or_else(failed),
    }
}

/// Hands `text` to the brain called `name` (`tower`, `tower-<space>`) and to
/// no other: what is asked of one tower is no other's to answer.
pub fn note_named(name: &str, text: &str) -> Result<()> {
    let Some(to) = named(name) else { anyhow::bail!("no tower called {name}") };
    note_or_keep(&to, text)
}

/// The brain called `name`, when there is one.
fn named(name: &str) -> Option<Target> {
    let known = get().and_then(|b| lock(&b.inner).known.get(name).map(|k| Target { name: k.name.clone(), terminal: k.address.clone(), space: k.space.clone() }));
    known.or_else(|| (name == brain::name()).then(Target::main))
}

/// The words the main brain gets when a space's own can't take what was
/// asked there: the space is named in front (as the panel did it before
/// spaces had towers).
pub fn in_space(space: &str, text: &str) -> String {
    format!("In {space}: {text}")
}

/// The space `asked` names among those the state has (its whole name in
/// any case, else as it was asked).
pub(super) fn space_named(shared: &Shared, asked: &str) -> String {
    let names: Vec<String> = shared.with(|s| s.missions["spaces"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect());
    crate::spaces::resolve(asked, &names).unwrap_or_else(|| asked.trim().to_string())
}

/// The radar line, and what the Claude accounts have of the services the
/// user's words name (`[mcp] Sentry: connected on orca; needs sign-in on
/// default`), as last read: the brain's instructions say it as of their
/// writing, this as of now.
fn with_mcp(radar: String, text: &str) -> String {
    match crate::mcps::radar_note(text, &crate::mcps::load(), &[]) {
        Some(note) => format!("{radar} {note}"),
        None => radar,
    }
}

/// The radar line, with the plans' findings that wait for the user
/// (`plans::waiting`): told once the brain has the request (`plans::told`).
fn with_findings(radar: String, waits: &Option<(String, super::plans::Waiting)>) -> String {
    match waits {
        Some((note, _)) => format!("{radar} {note}"),
        None => radar,
    }
}

/// The radar line a space's brain gets: its own sessions only.
fn radar_of(shared: &Shared, space: &str) -> String {
    let (mine, agents) = shared.with(|s| {
        let mine: Vec<String> = s.missions["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(space)))
            .flat_map(|m| m["sessions"].as_array().cloned().unwrap_or_default())
            .filter_map(|x| x["address"].as_str().map(String::from))
            .collect();
        (mine, s.agents.clone())
    });
    let agents: Vec<super::state::AgentLine> = agents.into_iter().filter(|a| mine.contains(&a.address)).collect();
    super::stt::radar_line(&agents)
}

/// Hands what the user said to a brain. Asked in a space's view (`space`):
/// that space's own brain gets it, with its own sessions as the radar
/// line, and the request is kept as that space's. Asked of the tower, or of
/// a space whose brain can't take it: the main brain (for a space, with the
/// space named in front).
pub fn ask(space: Option<&str>, text: &str, shared: &Shared, source: &str) -> Result<()> {
    // What they said before is kept still: that goes first (`keep_words` has this one then).
    let in_order = || match keeper() {
        Some(w) if older_wait(w, &brain::name()) => Err(anyhow::Error::from(if brain::is_up(&brain::name()) { Away::Starting } else { Away::Absent })),
        _ => Ok(()),
    };
    let Some(asked) = space.map(str::trim).filter(|s| !s.is_empty()) else {
        in_order()?;
        let waits = super::plans::waiting(None);
        brain::ask(text, &with_findings(with_mcp(super::stt::radar(shared), text), &waits), source)?;
        waits.iter().for_each(|(_, w)| super::plans::told(w));
        return Ok(());
    };
    let name = space_named(shared, asked);
    // The request is that space's, by its whole name (the agenda reads it so).
    shared.update(|s| s.heard_space = Some(name.clone()));
    let to = target(Some(&name));
    // The user is in that space now: its plan's findings with it, muted or not.
    let waits = super::plans::waiting(Some(&name));
    if let Some(own) = to.space.clone() {
        match brain::ask_as(&to, text, &with_findings(with_mcp(radar_of(shared, &own), text), &waits), source) {
            Ok(()) => {
                waits.iter().for_each(|(_, w)| super::plans::told(w));
                eprintln!("[brains] asked of {} ({own})", to.name);
                // A request there: it may add to what the space is for.
                super::goals::heard(&own, text, crate::history::now_ms(), "its tower");
                return Ok(());
            }
            Err(e) => eprintln!("[brains] {} can't take the request ({e:#}): to the main brain", to.name),
        }
    }
    in_order()?;
    brain::ask(&in_space(&name, text), &with_findings(with_mcp(super::stt::radar(shared), text), &waits), source)?;
    waits.iter().for_each(|(_, w)| super::plans::told(w));
    super::goals::heard(&name, text, crate::history::now_ms(), "the main tower");
    Ok(())
}

/// The user takes back the request at `at` (the chat's "Take back"): its
/// brain is stopped (`hc interrupt`) if that is still the latest request
/// it was given and it is working, and the chat is told no answer comes.
/// One that was answered already, or given up on, is left as it is.
pub fn withdraw(at: u64) -> Result<Value> {
    let entries = crate::history::load_tail(4 << 20);
    let Some(asked) = entries.iter().find(|e| e.at == at && e.kind == "request") else {
        anyhow::bail!("there is no request at {at} to take back");
    };
    if entries.iter().any(|e| e.reply_to == Some(at) && matches!(e.kind.as_str(), "answer" | "unanswered")) {
        return Ok(json!({ "taken_back": false, "why": "it was answered already" }));
    }
    let space = asked.space.clone();
    // No brain has it yet: it goes to none.
    let kept = keeper().and_then(|w| w.unkeep(at));
    if kept == Some(Had::None) {
        crate::history::record_unanswered(at, "taken-back", "You took it back.", space);
        eprintln!("[brains] the request at {at} was taken back before any brain had it");
        return Ok(json!({ "taken_back": true, "stopped": false, "stops_later": false }));
    }
    // Its keys may be on their way, or its brain has them and doesn't say so yet: stopped once it does.
    if let Some(w) = keeper().filter(|w| w.just_went(at)) {
        let hold = w.stopping();
        thread::spawn(move || {
            let _hold = hold;
            let main = Target::main();
            let on_it = || brain::last_asked(&main.name).is_some_and(|(a, _)| a == at) && !over(&crate::history::load_tail(4 << 20), at) && hc::get(&main.terminal).is_some_and(|t| hc::status(&t) == hc::SessionStatus::Working);
            let r = stop_soon(on_it, || hc::typing_within(&main.terminal, hc::HISTORY_ENDS), || hc::run(&["interrupt", &main.terminal]).is_ok_and(|o| o.code == 0), |d| thread::sleep(d));
            match r {
                Ok(stopped) => eprintln!("[brains] the request at {at}, taken back as it went in: {}", if stopped { "its brain stopped" } else { "its brain wasn't on it" }),
                Err(e) => eprintln!("[brains] the request at {at}, taken back as it went in, isn't stopped: {e}"),
            }
        });
        crate::activity::clear();
        crate::history::record_unanswered(at, "taken-back", "You took it back.", space);
        eprintln!("[brains] the request at {at} was taken back as it went in");
        return Ok(json!({ "taken_back": true, "stopped": false, "stops_later": true }));
    }
    // Its brain, if that brain still runs for it (a space's that is gone is not the main one's).
    let to = target(space.as_deref());
    // (The user doesn't wait for whoever is at that terminal: it is taken back now, and stopped once that is over.)
    let mut later = false;
    let stopped = to.space == space
        && stop(&to.terminal, at, space.as_deref(), hc::SOON).unwrap_or_else(|e| {
            eprintln!("[brains] the request at {at} is stopped later: {e}");
            later = true;
            let (terminal, space) = (to.terminal.clone(), space.clone());
            thread::spawn(move || match stop(&terminal, at, space.as_deref(), hc::HISTORY_ENDS) {
                Ok(stopped) => eprintln!("[brains] the request at {at}: {}", if stopped { "its brain stopped" } else { "its brain was on to something else" }),
                Err(e) => eprintln!("[brains] the request at {at} isn't stopped: {e}"),
            });
            false
        });
    if to.space.is_none() && (stopped || latest_request(&entries, None) == Some(at)) {
        crate::activity::clear();
    }
    // (The last run of the daemon was typing it as it stopped: that it isn't sent again is all that is known.)
    let maybe = kept == Some(Had::Maybe) && !stopped && !later;
    crate::history::record_unanswered(at, "taken-back", if maybe { MAYBE_BACK } else { "You took it back." }, space);
    eprintln!("[brains] the request at {at} was taken back{}", if stopped { &", its brain stopped" } else if maybe { &"; nobody knows whether a brain has it" } else { &"" });
    Ok(json!({ "taken_back": true, "stopped": stopped, "stops_later": later, "may_be_in": maybe }))
}

/// What the chat says of a request taken back that was going in as the daemon stopped.
const MAYBE_BACK: &str = "You took it back: it isn't sent again. The tower may have it already, as it was just being handed over.";

/// Interrupts the brain in `terminal` if it works on the request at `at`.
/// `hc::NotFree`: somebody else is at that terminal for longer than `limit`.
fn stop(terminal: &str, at: u64, space: Option<&str>, limit: std::time::Duration) -> Result<bool, hc::NotFree> {
    let on_it = || works_on(&crate::history::load_tail(4 << 20), space, at) && hc::get(terminal).is_some_and(|t| hc::status(&t) == hc::SessionStatus::Working);
    stop_in(on_it, || hc::typing_within(terminal, limit), || hc::run(&["interrupt", terminal]).is_ok_and(|o| o.code == 0))
}

/// Looked at (`on_it`) once its terminal is had: by then the request may be
/// answered, and what the brain works on another one, or a note.
fn stop_in<T, E>(on_it: impl Fn() -> bool, typing: impl FnOnce() -> Result<T, E>, interrupt: impl FnOnce() -> bool) -> Result<bool, E> {
    if !on_it() {
        return Ok(false);
    }
    let _typing = typing()?;
    Ok(on_it() && interrupt())
}

/// How long a brain has to say that it works on what was just typed.
const SAYS_SO: Duration = Duration::from_secs(8);

/// `stop_in`, for what is being typed now: whoever types it is waited for
/// (`typing`), and then the brain, until it is on it.
fn stop_soon<T, E>(on_it: impl Fn() -> bool, typing: impl FnOnce() -> Result<T, E>, interrupt: impl FnOnce() -> bool, sleep: impl Fn(Duration)) -> Result<bool, E> {
    let _typing = typing()?;
    let mut waited = Duration::ZERO;
    while !on_it() {
        if waited >= SAYS_SO {
            return Ok(false);
        }
        sleep(Duration::from_millis(200));
        waited += Duration::from_millis(200);
    }
    Ok(interrupt())
}

/// Whether the request at `at` is still what its brain was asked last, and
/// its turn isn't over: with an answer, or without one. (That it was taken
/// back is written down beside it, and doesn't end that turn.)
fn works_on(entries: &[crate::history::Entry], space: Option<&str>, at: u64) -> bool {
    latest_request(entries, space) == Some(at) && !over(entries, at)
}

/// The turn on the request at `at` is over: with an answer, or without one.
fn over(entries: &[crate::history::Entry], at: u64) -> bool {
    entries.iter().any(|e| e.reply_to == Some(at) && (e.kind == "answer" || e.kind == "unanswered" && e.status.as_deref() != Some("taken-back")))
}

/// The latest request of the user's to a brain (`space`: a space's own,
/// None: the main one), by its `at`.
fn latest_request(entries: &[crate::history::Entry], space: Option<&str>) -> Option<u64> {
    entries
        .iter()
        .rev()
        .filter(|e| e.kind == "request" && e.space.as_deref() == space)
        .find(|e| !e.source.as_deref().is_some_and(|s| s.starts_with("terminal:") || s.starts_with("answer:")))
        .map(|e| e.at)
}

/// Tells every brain that runs (but `except`, by its terminal's address)
/// to read its instructions again: `what` says why, and each is given its
/// own file. Each is told on a thread of its own (typing waits for a
/// person to pause): joined, one gives the brain's name if it took it.
pub fn reread(what: &str, except: Option<&str>) -> Vec<thread::JoinHandle<Option<String>>> {
    let mut told = vec![];
    let main = crate::config::brain_dir().join("CLAUDE.md");
    let mut all: Vec<(Target, std::path::PathBuf)> = vec![(Target::main(), main)];
    // (In a command, with no daemon's brains to ask: as Herdr has them.)
    let known: Vec<Known> = match get() {
        Some(b) => lock(&b.inner).known.values().cloned().collect(),
        None => brains::known_from_herdr(),
    };
    for k in known.iter().filter(|k| k.live && k.space.is_some()) {
        all.push((Target { name: k.name.clone(), terminal: k.address.clone(), space: k.space.clone() }, brains::dir_of(&k.name).join("CLAUDE.md")));
    }
    let except = except.map(str::trim).filter(|a| !a.is_empty()).and_then(|a| hc::get(a).and_then(|t| t["address"].as_str().map(String::from)));
    for (to, file) in all {
        // The one that made the change knows it.
        if except.is_some() && hc::get(&to.terminal).and_then(|t| t["address"].as_str().map(String::from)) == except {
            continue;
        }
        let note = format!("[behaviors] {what}: read {} again, and write nothing.", file.display());
        told.push(thread::spawn(move || match brain::note_to(&to, &note, false) {
            Ok(()) => Some(to.name),
            // It may have read them before the change. (One that isn't there reads them as it starts.)
            Err(e) if e.downcast_ref() == Some(&Away::Starting) => note_or_keep(&to, &note).is_ok().then_some(to.name),
            Err(_) => None,
        }));
    }
    told
}

/// The planner called `name` doesn't start (`why`), or runs again (None).
/// `left`: the terminal where the user can have it started (`NotYet::left`).
pub fn planner_down(name: &str, why: Option<&str>, left: Option<&str>) {
    let Some(b) = get() else { return };
    let mut inner = lock(&b.inner);
    match why {
        Some(w) => drop(inner.planners.insert(name.to_string(), NotYet { why: w.to_string(), left: left.map(String::from) })),
        None => drop(inner.planners.remove(name)),
    }
}

/// The user pressed "Start it there" on the card (`brains::START`): the brain
/// or the planner whose shell stands in `terminal` is started at once, over
/// what stands at the prompt. An error: it can't be, and nothing was pressed.
/// Else `close` puts that card away, and the others on it get a new one.
pub fn start_here(terminal: &str, close: &dyn Fn()) -> Result<()> {
    let b = get().context("the tower isn't through its own start yet")?;
    brain::start::allow(&brain::start::Real { make: &|| anyhow::bail!("not made here") }, terminal)?;
    let known = lock(&b.inner).known.values().find(|k| k.address == terminal).map(|k| k.name.clone());
    match known {
        Some(name) => at_once(&mut lock(&b.inner), &name),
        None if super::plans::start_now(terminal) => {}
        None => anyhow::bail!("no tower and no planner is missing in {terminal} any more"),
    }
    card_anew(&b.inner, close);
    super::missions::kick();
    Ok(())
}

/// The user's word on what they said at `at`, which may be in already
/// (`book::Pending::unsure`): it goes in `again`, or it is left.
pub fn decide(at: u64, again: bool) {
    if let Some(w) = keeper() {
        w.decide(at, again);
    }
}

/// The card about those that don't run is put away (`close`), and the next look
/// makes a new one for the ones that are left. In this order: one that a look
/// made before would be put away with it.
fn card_anew(inner: &Mutex<Inner>, close: &dyn Fn()) {
    close();
    lock(inner).told = None;
}

/// The brain called `name` is tried again at the next look.
fn at_once(inner: &mut Inner, name: &str) {
    inner.busy.remove(name);
    if let Some(l) = life(inner, name) {
        l.next_try_ms = 0;
    }
}

/// How the brain called `name` was started so far.
fn life<'a>(inner: &'a mut Inner, name: &str) -> Option<&'a mut Life> {
    if name == brain::name() { Some(&mut inner.main) } else { inner.lives.iter_mut().find(|(s, _)| brains::name_for(s) == name).map(|(_, l)| l) }
}

/// Nothing was typed for the brain called `name`, as its shell is busy (`why`):
/// that was no try, and it is looked at again soon.
fn not_yet(inner: &mut Inner, name: &str, why: NotYet, now: u64) {
    let since = inner.busy.get(name).map_or(now, |(since, _)| *since);
    inner.busy.insert(name.to_string(), (since, why));
    if let Some(l) = life(inner, name) {
        (l.tries, l.next_try_ms) = (l.tries.saturating_sub(1), now + brains::AGAIN_MS);
    }
}

/// The brain called `name` didn't start (`e`). What the user runs there is no
/// try that failed: it is looked at again within a minute, for as long as it runs.
fn failed(inner: &mut Inner, name: &str, e: &anyhow::Error, now: u64) {
    inner.busy.remove(name);
    let f = inner.failed.entry(name.to_string()).or_default();
    *f = (f.0 + 1, format!("{e:#}"));
    let looks = f.0;
    if let Some(l) = life(inner, name).filter(|_| e.is::<Theirs>()) {
        (l.tries, l.next_try_ms) = (l.tries.saturating_sub(1), now + brains::look_again_ms(looks));
    }
}

/// The brains and planners the card is about now, when there is something to
/// say of them (none of them: the card goes). None: it stays as it is.
fn to_tell(inner: &mut Inner, now: u64) -> Option<Vec<Down>> {
    let down = down_now(inner, now);
    // (One the user can start now, and couldn't before, is one more.)
    let names: BTreeSet<String> = down.iter().map(|d| if d.left.is_some() { format!("{}, with a button", d.name) } else { d.name.clone() }).collect();
    // (Told of until all of them run.)
    let told = inner.told.take();
    inner.told = Some(if names.is_empty() { BTreeSet::new() } else { told.iter().flatten().chain(&names).cloned().collect() });
    match told {
        // (The last run may have left one.)
        None => Some(down),
        Some(t) if names.is_empty() && !t.is_empty() => Some(vec![]),
        Some(t) => (!names.is_subset(&t)).then_some(down),
    }
}

/// `down`, each that waits at something on its screen with what that is (`stuck`).
fn with_what(down: &[Down], stuck: &dyn Fn(&str) -> String) -> Vec<Down> {
    down.iter().cloned().map(|d| Down { why: d.why + &d.at.as_deref().map(stuck).unwrap_or_default(), ..d }).collect()
}

/// The brains that should run now and don't, though they were started a few
/// times, or have been on their way up for minutes.
fn down_now(inner: &mut Inner, now: u64) -> Vec<Down> {
    let mut all: Vec<(String, Option<String>, u32)> = vec![];
    let main = brain::name();
    if inner.known.get(&main).is_some_and(|k| k.live || (k.empty && !k.left())) {
        all.push((main, None, inner.main.tries));
    }
    // (Only those due one now: a space that was closed meanwhile has none to miss.)
    all.extend(inner.wanted.iter().map(|s| (brains::name_for(s), Some(s.clone()), inner.lives.get(s).map_or(0, |l| l.tries))));
    let mut down = vec![];
    for (name, space, tries) in &all {
        let k = inner.known.get(name).filter(|k| k.live);
        let (mut at, mut left) = (None, None);
        let why = match k {
            // (Or it stands at a question that the tower doesn't answer, and never got further.)
            Some(k) if k.status == hc::SessionStatus::Starting || (k.status == hc::SessionStatus::Blocked && !inner.ran.contains(name)) => {
                inner.busy.remove(name);
                let since = *inner.starting.entry(name.clone()).or_insert(now);
                let long = now.saturating_sub(since);
                at = Some(k.address.clone());
                (long >= brains::STARTING_MS).then(|| format!("it has been {} for {} minutes: ", if k.status == hc::SessionStatus::Blocked { "waiting" } else { "starting" }, long / 60_000))
            }
            Some(_) => {
                inner.ran.insert(name.clone());
                inner.failed.remove(name);
                inner.starting.remove(name);
                inner.busy.remove(name);
                None
            }
            None => {
                inner.starting.remove(name);
                inner.ran.remove(name);
                let failed = inner.failed.get(name).filter(|(n, _)| *n >= brains::TELL_AFTER);
                // (Told of already, for a program there that is over by now: what it is now, at once.)
                let busy = inner.busy.get(name).filter(|(since, _)| failed.is_some() || now.saturating_sub(*since) >= brains::STARTING_MS);
                match failed {
                    _ if let Some((_, n)) = busy => {
                        left = n.left.clone();
                        Some(format!("{}: {n}", brains::NOT_TYPED))
                    }
                    Some((_, why)) => Some(why.clone()),
                    // Each start went well, and none lasted.
                    _ if *tries > brains::TELL_AFTER => Some("it ends again soon after it is started".into()),
                    _ => None,
                }
            }
        };
        down.extend(why.map(|why| Down { name: name.clone(), space: space.clone(), why, at, left }));
    }
    inner.failed.retain(|n, _| all.iter().any(|(a, ..)| a == n));
    inner.starting.retain(|n, _| all.iter().any(|(a, ..)| a == n));
    inner.ran.retain(|n| all.iter().any(|(a, ..)| a == n));
    inner.busy.retain(|n, _| all.iter().any(|(a, ..)| a == n));
    down.extend(inner.planners.iter().map(|(name, n)| Down { name: name.clone(), space: None, why: n.why.clone(), at: None, left: n.left.clone() }));
    down
}

impl Brains {
    pub fn start(shared: Shared, narrator: Narrator) -> Brains {
        let b = Brains { inner: Arc::default(), shared, narrator };
        // A daemon that tests the tower beside the real one keeps its hands
        // off the real tower's brains: it knows none, starts and stops
        // none, and everything of its own goes to its own main brain.
        if !super::watch::test_daemon() {
            let _ = RUNNING.set(b.clone());
        }
        b.publish();
        b
    }

    fn known(&self) -> Vec<Known> {
        lock(&self.inner).known.values().cloned().collect()
    }

    fn seen(&self, name: &str, t: &Value) {
        let k = {
            let mut inner = lock(&self.inner);
            // A `tower-…` terminal that isn't run from this tower's folders is somebody else's.
            if !inner.known.contains_key(name) && !brains::is_ours(name, t) {
                return;
            }
            let k = known_of(name, t, inner.known.get(name));
            if inner.known.get(name) == Some(&k) {
                return;
            }
            let before = inner.known.insert(name.to_string(), k.clone());
            if k.empty && !before.as_ref().is_some_and(|b| b.empty) {
                eprintln!("[brains] {name} ({}) doesn't run: only a shell, or a program of the user's, is in its terminal", k.address);
            }
            // What is kept for it goes in now, not at the next look.
            if k.takes()
                && !before.is_some_and(|b| b.takes())
                && let Some(w) = keeper()
            {
                w.kick();
            }
            k
        };
        // A space's own brain speaks like the main one: its transcripts are followed.
        if k.space.is_some() && k.live {
            self.narrator.follow(&k.name, &brains::dir_of(&k.name));
        }
        self.publish();
    }

    fn gone(&self, address: &str) {
        let lost: Vec<String> = {
            let mut inner = lock(&self.inner);
            let names: Vec<String> = inner.known.values().filter(|k| k.address == address).map(|k| k.name.clone()).collect();
            inner.known.retain(|_, k| k.address != address);
            names
        };
        if lost.is_empty() {
            return;
        }
        for name in &lost {
            eprintln!("[brains] {name} ({address}) is gone");
            if brains::is_space_brain(name) {
                self.narrator.unfollow(name);
                brain::forget_turn(name);
            }
        }
        self.publish();
    }

    /// The brains Herdr has now, taken in at once (the radar tells of them
    /// as it sees them; a daemon that has only just started may be asked
    /// about them before its first look).
    fn discover(&self) {
        for k in brains::known_from_herdr() {
            if let Some(t) = hc::get(&k.address) {
                self.seen(&k.name, &t);
            }
        }
    }

    /// The brains' model now (`brain_model`).
    pub fn model(&self) -> Value {
        brains::report(&settings(), &running_of(&self.known()))
    }

    /// The state says which brains run, on what, and each mission's own.
    pub fn publish(&self) {
        let (known, wanted) = {
            let inner = lock(&self.inner);
            (inner.known.values().cloned().collect::<Vec<_>>(), inner.wanted.clone())
        };
        let (list, model, towers) = (listed(&known), brains::report(&settings(), &running_of(&known)), towers_of(&known, &wanted));
        self.shared.update(|s| {
            s.brains = list;
            s.brain_model = model;
            mark_missions(&mut s.missions, &towers);
        });
    }

    /// One look, with the missions': `sessions` are the live sessions of
    /// every space, `spaces` the missions as kept, `view` the state's
    /// missions (a space's row describes it to its brain). Refreshes what
    /// each brain is doing, starts and stops the spaces' own, and keeps
    /// their instructions current.
    pub fn round(&self, sessions: &[crate::missions::Seen], spaces: &crate::spaces::Spaces, view: &Value) {
        let now = crate::history::now_ms();
        let cfg = settings();
        // Each brain as Herdr has it now (the radar tells of changes; this catches what it missed).
        for k in self.known() {
            match hc::lookup(&k.address) {
                hc::Lookup::Found(t) if hc::name(&t) == Some(k.name.as_str()) => self.seen(&k.name, &t),
                hc::Lookup::Found(_) | hc::Lookup::Gone => self.gone(&k.address),
                hc::Lookup::Unreachable(_) => {}
            }
        }
        let known = self.known();
        // (One the tower is moving to another account stands as a shell for a moment: it is up.)
        let up: Vec<String> = known.iter().filter(|k| k.live || held(&k.address)).filter_map(|k| k.space.clone()).collect();
        let mut now_spaces: BTreeMap<String, SpaceNow> = BTreeMap::new();
        for x in sessions {
            now_spaces.entry(x.space.clone()).or_default().sessions += 1;
        }
        for (name, m) in &spaces.missions {
            if m.state == crate::missions::State::Closed || m.archived_ms.is_some() {
                now_spaces.entry(name.clone()).or_default().over = true;
            }
        }
        // A brain whose space has no session left: is the space itself still there?
        let empty: Vec<&String> = up.iter().filter(|s| now_spaces.get(*s).is_none_or(|n| n.sessions == 0)).collect();
        if !empty.is_empty() {
            let windows = crate::spaces::windows();
            for s in empty {
                if !windows.is_empty() && !windows.iter().any(|w| w.name.eq_ignore_ascii_case(s)) {
                    now_spaces.entry(s.clone()).or_default().gone = true;
                }
            }
        }
        let main_name = brain::name();
        let main = known.iter().find(|k| k.name == main_name);
        let main_up = main.is_some_and(|k| k.live) || brain::is_up(&main_name);
        // Its terminal stands without it (Herdr kept a shell there, after a restart of the Mac): started again.
        if !main.is_some_and(|k| held(&k.address)) && brains::main_due(&mut lock(&self.inner).main, main, now) {
            eprintln!("[brains] {main_name} doesn't run, and its terminal is there: starting it again");
            let (me, cfg) = (self.clone(), cfg.clone());
            thread::spawn(move || {
                me.started(&brain::name(), brain::launch(&cfg, &cfg.brain));
                // The spaces' own start beside it: not at the next look only.
                super::missions::kick();
            });
        }
        let per_space = cfg.brains.per_space;
        // Bug spaces: their own brains wait for room and memory, and stop when memory stays tight.
        if per_space && let Some(bug) = crate::findings::bug_now() {
            let tight_long = {
                let mut inner = lock(&self.inner);
                match bug.room.tight() {
                    Some(_) => now.saturating_sub(*inner.tight_since.get_or_insert(now)) >= bug.room.limits.stop_towers_s * 1000,
                    None => {
                        inner.tight_since = None;
                        false
                    }
                }
            };
            let stop_on = bug.room.limits.stop_towers_s > 0 && tight_long;
            for (name, n) in now_spaces.iter_mut().filter(|(name, _)| bug.spaces.iter().any(|b| b.eq_ignore_ascii_case(name))) {
                let runs = known.iter().find(|k| k.live && k.space.as_deref() == Some(name.as_str()));
                match runs {
                    None => n.held = bug.room.hold_for(name),
                    Some(k) => {
                        // Never in a turn of its own, nor while one of its space's sessions works.
                        let idle = !matches!(k.status, hc::SessionStatus::Working)
                            && sessions.iter().filter(|x| x.space.eq_ignore_ascii_case(name)).all(|x| x.status != "working" && x.job.is_none());
                        n.shed = stop_on && idle;
                    }
                }
            }
        }
        let todo = {
            let mut inner = lock(&self.inner);
            let todo = brains::step(&mut inner.lives, &now_spaces, &up, per_space, main_up, now);
            inner.wanted = if per_space { now_spaces.iter().filter(|(_, s)| s.sessions > 0 && !s.over).map(|(n, _)| n.clone()).collect() } else { BTreeSet::new() };
            todo
        };
        let mission_of = |space: &str| -> Value {
            view["spaces"].as_array().into_iter().flatten().find(|m| m["name"].as_str() == Some(space)).cloned().unwrap_or_else(|| json!({ "name": space }))
        };
        for d in todo {
            match d {
                // (In a shell Herdr kept it takes a few seconds each: beside the look.)
                Do::Start(space) => {
                    let (me, cfg, mission) = (self.clone(), cfg.clone(), mission_of(&space));
                    thread::spawn(move || {
                        let up = brain::launch_space(&space, &mission, &cfg);
                        let address = up.as_ref().ok().cloned();
                        me.started(&brains::name_for(&space), up);
                        // Its folder is new to its program: the first-run question is ours to answer.
                        if let Some(a) = address {
                            brain::settle(&a);
                        }
                    });
                }
                Do::Stop { space, why } => {
                    for k in self.known().into_iter().filter(|k| k.space.as_deref() == Some(space.as_str())) {
                        eprintln!("[brains] stopping {} ({}): {why}", k.name, k.address);
                        brain::stop(&k.address);
                        self.gone(&k.address);
                    }
                }
            }
        }
        self.end_leftovers(&now_spaces, per_space, now);
        self.tell_down(now);
        // A brain started the old way (no login shell: its hooks may not find
        // node) is started again the new way once it is idle, never in a turn.
        if !super::watch::test_daemon() {
            self.restart_for_shell(&cfg);
        }
        // Each running brain's instructions say how its space stands now (it reads them when told to).
        for k in self.known().iter().filter(|k| k.live) {
            if let Some(space) = &k.space
                && let Err(e) = brains::write_space_files(space, &mission_of(space))
            {
                eprintln!("[brains] {}: its folder couldn't be written: {e:#}", k.name);
            }
        }
        self.publish();
    }

    /// Ends the shells left of spaces' own brains that no space needs any
    /// more, when nothing of the user's runs there.
    fn end_leftovers(&self, spaces: &BTreeMap<String, SpaceNow>, per_space: bool, now: u64) {
        let known = self.known();
        let shells: Vec<brains::Shell> = known
            .iter()
            .filter(|k| k.empty && !held(&k.address))
            .filter_map(|k| {
                let n = spaces.get(k.space.as_deref()?).cloned().unwrap_or_default();
                let over = !per_space || n.over;
                Some(brains::Shell { name: k.name.clone(), wanted: n.sessions > 0 && !over, over })
            })
            .collect();
        for name in brains::leftovers(&mut lock(&self.inner).unneeded, &shells, now) {
            let Some(address) = known.iter().find(|k| k.name == name).map(|k| k.address.clone()) else { continue };
            let none = || anyhow::bail!("not made here");
            if hc::get(&address).is_some_and(|t| brain::start::free(&brain::start::Real { make: &none }, &t, &address).is_ok()) {
                eprintln!("[brains] ending {name} ({address}): only a shell, and its space needs no tower");
                brain::stop(&address);
                self.gone(&address);
            }
        }
    }

    /// What came of starting the brain called `name`.
    fn started(&self, name: &str, up: Result<String>) {
        match up {
            Ok(address) => {
                eprintln!("[brains] started {name} ({address})");
                lock(&self.inner).busy.remove(name);
                if let Some(t) = hc::get(&address) {
                    self.seen(name, &t);
                }
            }
            Err(ref e) if let Some(n) = e.downcast_ref::<NotYet>() => {
                eprintln!("[brains] {name} isn't started yet: {n}");
                not_yet(&mut lock(&self.inner), name, n.clone(), crate::history::now_ms());
            }
            Err(e) => {
                eprintln!("[brains] {name} didn't start: {e:#}");
                failed(&mut lock(&self.inner), name, &e, crate::history::now_ms());
            }
        }
    }

    /// The user is told of the brains that don't start: one card for all of
    /// them, told again only for one more, gone once they all run.
    fn tell_down(&self, now: u64) {
        let Some(down) = to_tell(&mut lock(&self.inner), now) else { return };
        let Some((_, decisions)) = KEEPS.get() else { return };
        // (What it asks is read only for a card that comes: it is a look at its screen.)
        decisions.offer_brains(brains::down_card(&with_what(&down, &brain::stuck_at)));
    }

    /// Restarts each brain `brains::to_restart_for_shell` names, once: a
    /// space's own is stopped and the next look starts it again at once; the
    /// main one is stopped and started here. Each starts a new conversation,
    /// as `tower restart --brain` has it.
    fn restart_for_shell(&self, cfg: &Config) {
        let todo = {
            let inner = lock(&self.inner);
            brains::to_restart_for_shell(&inner.known.values().cloned().collect::<Vec<_>>(), &inner.reshelled)
        };
        for k in todo {
            lock(&self.inner).reshelled.insert(k.name.clone());
            eprintln!("[brains] restarting {} ({}): it was started without the user's login shell, so its hooks may not find node", k.name, k.address);
            brain::stop(&k.address);
            self.gone(&k.address);
            match &k.space {
                Some(space) => {
                    let mut inner = lock(&self.inner);
                    if let Some(l) = inner.lives.iter_mut().find(|(s, _)| s.eq_ignore_ascii_case(space)).map(|(_, l)| l) {
                        (l.tries, l.next_try_ms, l.up_since_ms) = (0, 0, None);
                    }
                }
                None => {
                    let which = match brains::started_with(&k.argv).program.as_str() {
                        p @ ("claude" | "codex") => p.to_string(),
                        _ => cfg.brain.clone(),
                    };
                    // (Started, and seen past its first-run question, beside the look.)
                    let (me, cfg) = (self.clone(), cfg.clone());
                    thread::spawn(move || match brain::launch(&cfg, &which) {
                        Ok(address) => {
                            eprintln!("[brains] {} runs again as {address}", brain::NAME);
                            if let Some(t) = hc::get(&address) {
                                me.seen(brain::NAME, &t);
                            }
                        }
                        Err(e) => eprintln!("[brains] the main brain didn't start again: {e:#}"),
                    });
                }
            }
        }
    }

    /// A space is being closed (`tower space close`): its brain is ended
    /// first, and not started again for a while.
    pub fn close(&self, space: &str) -> Vec<String> {
        let now = crate::history::now_ms();
        let name = brains::name_for(space);
        if !self.known().iter().any(|k| k.name == name) {
            self.discover();
        }
        let mut ended = vec![];
        for k in self.known().into_iter().filter(|k| k.name == name || k.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space))) {
            eprintln!("[brains] stopping {} ({}): its space is being closed", k.name, k.address);
            brain::stop(&k.address);
            self.gone(&k.address);
            ended.push(k.name);
        }
        {
            let mut inner = lock(&self.inner);
            let held = now + 2 * 60_000;
            let keys: Vec<String> = inner.lives.keys().filter(|k| k.eq_ignore_ascii_case(space)).cloned().collect();
            for k in keys {
                inner.lives.entry(k).and_modify(|l| l.held_until_ms = held);
            }
            inner.lives.entry(space.to_string()).or_insert_with(|| Life { last_live_ms: now, held_until_ms: held, ..Default::default() });
        }
        self.publish();
        ended
    }

    /// Restarts every brain that runs, so each starts on the setting as it
    /// is now: the spaces' own are stopped (the next look starts them
    /// again, at once), the main one is stopped and started here. Returns
    /// the names of those it restarts.
    pub fn restart(&self) -> Vec<String> {
        self.restart_as(super::watch::test_daemon())
    }

    /// `restart`. `testing`: this daemon tests the tower beside the real
    /// one (`HERDER_TOWER_TEST`); the brains Herdr has are the real tower's,
    /// and it restarts none of them.
    fn restart_as(&self, testing: bool) -> Vec<String> {
        if testing {
            eprintln!("[brains] a test daemon restarts no brain: those that run are the real tower's");
            return vec![];
        }
        self.discover();
        let known: Vec<Known> = self.known().into_iter().filter(|k| k.live).collect();
        let names: Vec<String> = known.iter().map(|k| k.name.clone()).collect();
        let me = self.clone();
        thread::spawn(move || {
            for k in known.iter().filter(|k| k.space.is_some()) {
                eprintln!("[brains] restarting {} ({})", k.name, k.address);
                brain::stop(&k.address);
                me.gone(&k.address);
            }
            {
                // Back at once, whatever came before.
                let mut inner = lock(&me.inner);
                for l in inner.lives.values_mut() {
                    (l.tries, l.next_try_ms, l.up_since_ms) = (0, 0, None);
                }
            }
            if let Some(main) = known.iter().find(|k| k.space.is_none()) {
                eprintln!("[brains] restarting {} ({})", main.name, main.address);
                brain::stop(&main.address);
                me.gone(&main.address);
                let cfg = settings();
                // The program it ran (it may have been started as the other one: `tower up --brain`).
                let which = match brains::started_with(&main.argv).program.as_str() {
                    p @ ("claude" | "codex") => p.to_string(),
                    _ => cfg.brain.clone(),
                };
                match brain::launch(&cfg, &which) {
                    Ok(address) => {
                        eprintln!("[brains] {} runs again as {address}", brain::NAME);
                        if let Some(t) = hc::get(&address) {
                            me.seen(brain::NAME, &t);
                        }
                    }
                    Err(e) => eprintln!("[brains] the main brain didn't start again: {e:#}"),
                }
            }
            // The spaces' own come back with the next look.
            super::missions::kick();
        });
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hc::SessionStatus;

    use crate::brain::inside::tests::{BARE, CLAUDE, brain as running, shell, starting, term};

    #[test]
    fn a_brain_whose_terminal_is_only_a_shell_does_not_run() {
        let up = known_of("tower", &running("idle"), None);
        assert!(up.live && !up.empty && up.takes());
        // The Mac restarted: the same terminal, and a shell in it.
        let k = known_of("tower", &shell(), Some(&up));
        assert_eq!((k.live, k.empty, k.takes(), k.word(), k.left()), (false, true, false, "off", false));
        assert!(listed(&[k.clone()]).is_empty() && running_of(&[k.clone()]).is_empty());
        // A look that says less (a row of `hc ls`) changes nothing of that.
        let row = json!({ "address": "t1", "name": "tower", "state": "live" });
        assert!(known_of("tower", &row, Some(&k)).empty);
        assert!(known_of("tower", &row, Some(&up)).live && known_of("tower", &row, None).live);
        // On its way up it is there, and takes nothing yet.
        let s = known_of("tower", &starting(), Some(&k));
        assert_eq!((s.live, s.empty, s.takes(), s.word()), (true, false, false, "starting"));
        // A program of the user's there: no brain either.
        assert!(known_of("tower", &term(&BARE, &["vim"], 140, Value::Null), Some(&k)).empty);
        // Started there by hand, and ended: known for as long as it is that shell.
        let by_hand = known_of("tower", &term(&BARE, &CLAUDE, 140, json!("idle")), Some(&k));
        assert!(by_hand.live && known_of("tower", &shell(), Some(&by_hand)).left());
        // A space's own reads as off, not as starting for ever.
        let own = Known { space: Some("Shop".into()), ..known_of("tower-shop", &shell(), None) };
        let towers = towers_of(&[own], &BTreeSet::from(["Shop".to_string()]));
        assert_eq!(towers["Shop"]["status"], "off");
    }

    fn kept(w: &Watches) -> Vec<(String, String)> {
        let list = std::cell::RefCell::new(vec![]);
        w.keeps(|p| {
            list.borrow_mut().push((p.to.clone(), p.msg.clone()));
            false
        });
        list.into_inner()
    }

    #[test]
    fn what_a_brain_is_not_there_for_is_kept_and_keeps_its_order() {
        let w = Watches::for_test();
        let away = |a: Away| move || Err(a.into());
        assert!(or_keep(Some(&w), None, "", "first", false, away(Away::Absent)).is_ok(), "kept is no error");
        // It could take this one now: the first goes first.
        let asked = std::cell::Cell::new(false);
        let takes = || {
            asked.set(true);
            Ok(())
        };
        assert!(or_keep(Some(&w), None, "", "second", true, takes).is_ok() && !asked.get());
        assert!(or_keep(Some(&w), Some("Shop"), "tower-shop", "for that one", false, away(Away::Starting)).is_ok());
        let is = |list: &[(&str, &str)]| assert_eq!(kept(&w), list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>());
        is(&[("", "first"), ("", "second"), ("tower-shop", "for that one")]);
        // Another brain has nothing kept: at once.
        assert!(or_keep(Some(&w), None, "tower-docs", "x", false, takes).is_ok() && asked.get());
        // The same note again is one.
        assert!(or_keep(Some(&w), None, "", "first", false, away(Away::Absent)).is_ok());
        is(&[("", "first"), ("", "second"), ("tower-shop", "for that one")]);
        // Any other reason is its caller's, as before; and without a place to keep it, this one is too.
        let w = Watches::for_test();
        assert!(or_keep(Some(&w), None, "", "x", false, || anyhow::bail!("brain-blocked")).is_err());
        assert!(or_keep(Some(&w), None, "", "x", false, || Err(hc::NotFree::test("t1"))).is_err_and(|e| e.is::<hc::NotFree>()));
        assert!(or_keep(None, None, "", "x", false, away(Away::Absent)).is_err());
        assert!(kept(&w).is_empty());
    }

    #[test]
    fn the_users_words_in_a_note_are_kept_as_theirs() {
        let w = Watches::for_test();
        let absent = || Err(Away::Absent.into());
        assert!(or_keep_as(Some(&w), Some("Shop"), "", "[card] they said yes", true, Some("Your answer waits."), absent).is_ok());
        assert!(or_keep(Some(&w), None, "", "[question] one", false, absent).is_ok());
        let of = |theirs: bool| w.keeps(|p| p.theirs == theirs && p.speech == if theirs { "Your answer waits." } else { "" } && p.record == theirs);
        assert!(of(true) && of(false));
        // "It is yours to act on" waits for no tower that isn't there: the caller asks the next one.
        assert_eq!(note_now("tower-nowhere", "x").unwrap_err().downcast_ref(), Some(&Away::Absent));
        assert!(named("tower-nowhere").is_none() && named(&brain::name()).is_some(), "and never to the main one under another's name");
    }

    /// Something of the user's stands at the prompt in a tower's shell, and in a planner's: the card has a button for
    /// each, and one press has that one looked at again at once, and the card made anew for the other.
    #[test]
    fn the_card_starts_a_tower_there_on_the_users_word() {
        let mut i = Inner::default();
        let known = |name: &str, address: &str| Known { name: name.into(), address: address.into(), empty: true, pid: Some(7), ..Default::default() };
        i.known.insert(brain::name(), known(&brain::name(), "t1"));
        let left = |t: &str| NotYet { why: format!("something may stand in {t}"), left: Some(t.into()) };
        (i.main.tries, i.main.next_try_ms) = (1, 99);
        not_yet(&mut i, &brain::name(), left("t1"), 5);
        i.planners.insert("tower-planner-p3".into(), left("t3"));
        let down = down_now(&mut i, 5 + brains::STARTING_MS);
        assert_eq!(down.iter().map(|d| d.left.as_deref()).collect::<Vec<_>>(), [Some("t1"), Some("t3")]);
        let d = Decisions::new(Shared::new(crate::daemon::state::State::new("ptt", "test", "test")));
        let (id, _) = d.offer_brains(brains::down_card(&down)).unwrap();
        let card = d.get(&id).unwrap();
        assert_eq!(card.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Start the main tower (tower) there", "Start the planner tower-planner-p3 there", "Noted"]);
        assert!(card.options.iter().all(|o| !o.pick) && card.options[0].why.contains("at the prompt in t1 is thrown away"));
        let pressed = |n: usize| crate::decisions::act(&card, &json!({ "choice": n }), true).unwrap();
        assert!(matches!(pressed(1), crate::decisions::Act::StartThere { terminal, .. } if terminal == "t3"));
        assert!(matches!(pressed(2), crate::decisions::Act::Noted { .. }));
        // Words on it start nothing.
        assert!(matches!(crate::decisions::act(&card, &json!({ "other": "start it" }), true), Ok(crate::decisions::Act::Noted { .. })));
        at_once(&mut i, &brain::name());
        assert!(i.main.next_try_ms == 0 && i.busy.is_empty());
        assert_eq!(down_now(&mut i, 6 + brains::STARTING_MS).len(), 1, "the planner's still");
        // Not there any more: said, and nothing begun.
        assert!(start_here("t-nowhere", &|| panic!("the card stays")).is_err());
    }

    /// Three planners on one card. The user starts one of them: the others get a new card with their buttons, after
    /// the old one is put away. Whoever runs, or is told of already, brings none.
    #[test]
    fn who_is_left_on_the_card_gets_a_new_one_when_one_of_them_is_started() {
        let inner = Mutex::new(Inner::default());
        let left = |t: &str| NotYet { why: format!("something may stand in {t}"), left: Some(t.into()) };
        for n in 1..=3 {
            lock(&inner).planners.insert(format!("tower-planner-p{n}"), left(&format!("t{n}")));
        }
        let told = || to_tell(&mut lock(&inner), 9).map(|d| d.iter().filter_map(|d| d.left.clone()).collect::<Vec<_>>());
        assert_eq!(told().unwrap(), ["t1", "t2", "t3"]);
        assert!(told().is_none(), "told of already");
        // Started from the card. A look in between changes nothing: that card is put away.
        for (n, rest) in [(1, vec!["t2", "t3"]), (2, vec!["t3"]), (3, vec![])] {
            lock(&inner).planners.remove(&format!("tower-planner-p{n}"));
            card_anew(&inner, &|| assert!(rest.is_empty() || told().is_none(), "p{n}: the new one comes after that"));
            assert_eq!(told().unwrap(), rest, "p{n}");
            assert!(told().is_none(), "p{n}: once");
        }
    }

    /// Taken back as it is typed: the brain is stopped once it says that it is on it, and not before the keys are in.
    #[test]
    fn what_is_taken_back_as_it_goes_in_stops_its_brain() {
        let did = std::cell::RefCell::new(vec![]);
        let run = |says_so_after: usize| {
            did.borrow_mut().clear();
            let looks = std::cell::Cell::new(0);
            let on_it = || {
                looks.set(looks.get() + 1);
                looks.get() > says_so_after
            };
            let typing = || -> Result<(), &str> {
                assert_eq!(looks.get(), 0, "whoever types it is waited for first");
                did.borrow_mut().push("typed");
                Ok(())
            };
            let r = stop_soon(on_it, typing, || {
                did.borrow_mut().push("stopped");
                true
            }, |_| ());
            (r, did.borrow().join(", "))
        };
        assert_eq!(run(0), (Ok(true), "typed, stopped".into()));
        assert_eq!(run(5), (Ok(true), "typed, stopped".into()), "it takes a second to say so");
        assert_eq!(run(9_999), (Ok(false), "typed".into()), "it never is on it: nothing else is stopped");
    }

    #[test]
    fn the_user_hears_that_their_words_are_kept() {
        assert!(kept_words(Away::Absent, true).contains("being started again"));
        assert!(kept_words(Away::Absent, false).contains("tower up"));
        assert!(kept_words(Away::Starting, false).contains("in a moment"));
    }

    #[test]
    fn a_brain_that_does_not_start_is_told_of_after_a_few_tries() {
        let main = |live: bool, status: &str| Known { name: "tower".into(), address: "t1".into(), live, empty: !live, status: SessionStatus::parse(status), pid: Some(7), ..Default::default() };
        let mut i = Inner::default();
        let names = |d: Vec<Down>| d.into_iter().map(|d| format!("{}: {}", d.name, d.why)).collect::<Vec<_>>();
        i.known.insert("tower".into(), main(false, ""));
        (i.main.tries, i.failed) = (2, BTreeMap::from([("tower".to_string(), (2, "vim runs there".to_string()))]));
        assert!(down_now(&mut i, 1).is_empty(), "not at the first hitch");
        i.failed.get_mut("tower").unwrap().0 = 3;
        assert_eq!(names(down_now(&mut i, 2)), ["tower: vim runs there"]);
        // It runs: over, and the tries are forgotten.
        i.known.insert("tower".into(), main(true, "idle"));
        assert!(down_now(&mut i, 3).is_empty() && i.failed.is_empty());
        // Every start went well, and none lasted.
        i.known.insert("tower".into(), main(false, ""));
        i.main.tries = 4;
        assert_eq!(names(down_now(&mut i, 4)), ["tower: it ends again soon after it is started"]);
        // Its shell is busy: no try, looked at again soon, and told of only when that goes on for minutes.
        i.main.tries = 1;
        for (n, at) in [4, 5, 6].into_iter().enumerate() {
            i.main.tries += 1;
            not_yet(&mut i, "tower", NotYet::new("its shell is busy"), at);
            assert_eq!((i.main.tries, i.main.next_try_ms), (1, at + brains::AGAIN_MS), "{n}");
        }
        assert!(down_now(&mut i, 7).is_empty());
        assert_eq!(names(down_now(&mut i, 4 + brains::STARTING_MS)), ["tower: nothing is typed there: its shell is busy"]);
        // A program of the user's there: told of after three looks, and looked at within a minute for as long as it runs.
        let theirs = || Theirs("vim runs there".into()).into();
        (i.busy, i.main.tries) = (Default::default(), 0);
        for n in 1..=30 {
            i.main.tries += 1;
            failed(&mut i, "tower", &theirs(), 100);
            assert_eq!((i.main.tries, i.main.next_try_ms), (0, 100 + brains::look_again_ms(n)), "{n}");
            assert_eq!(names(down_now(&mut i, 101)).is_empty(), n < brains::TELL_AFTER, "{n}");
        }
        // (Another failure has its own pause, which grows.)
        (i.main.tries, i.main.next_try_ms) = (9, 77);
        failed(&mut i, "tower", &anyhow::anyhow!("the shell in t1 didn't start it"), 100);
        assert_eq!((i.main.tries, i.main.next_try_ms, i.failed["tower"].0), (9, 77, 31));
        (i.failed, i.main.tries) = (Default::default(), 1);
        // Told of for a program there, which is over by now: the card says what it is now, at once.
        i.busy.clear();
        i.failed.insert("tower".into(), (brains::TELL_AFTER, "vim runs there".into()));
        assert_eq!(names(down_now(&mut i, 7)), ["tower: vim runs there"]);
        not_yet(&mut i, "tower", NotYet { why: "a line may stand there".into(), left: Some("t1".into()) }, 8);
        let now = down_now(&mut i, 9);
        assert!(now[0].left.as_deref() == Some("t1") && names(now) == ["tower: nothing is typed there: a line may stand there"]);
        (i.failed, i.main.tries) = (Default::default(), 1);
        i.lives.insert("Barn".into(), Life { tries: 2, ..Default::default() });
        not_yet(&mut i, "tower-barn", NotYet::new("its shell is busy"), 5);
        assert_eq!((i.lives["Barn"].tries, i.main.tries), (1, 1));
        // On its way up for minutes.
        i.known.insert("tower".into(), main(true, ""));
        assert!(down_now(&mut i, 5).is_empty() && i.busy.is_empty());
        assert!(down_now(&mut i, 5 + brains::STARTING_MS)[0].why.contains("starting for 3 minutes"));
        // At a question the tower doesn't answer: the same clock goes on, and the card says what it is.
        i.known.insert("tower".into(), main(true, "blocked"));
        assert!(down_now(&mut i, 4 + brains::STARTING_MS).is_empty());
        let at_one = down_now(&mut i, 6 + brains::STARTING_MS);
        assert_eq!(names(with_what(&at_one, &|a| format!("asks in {a}"))), ["tower: it has been waiting for 3 minutes: asks in t1"]);
        // It got through: a question of its work is no start that hangs. As a shell again it is at its start.
        i.known.insert("tower".into(), main(true, "idle"));
        assert!(down_now(&mut i, 7 + brains::STARTING_MS).is_empty());
        i.known.insert("tower".into(), main(true, "blocked"));
        assert!(down_now(&mut i, 8).is_empty() && down_now(&mut i, 9 + brains::STARTING_MS).is_empty());
        i.known.insert("tower".into(), main(false, ""));
        i.main = Life::default();
        assert!(down_now(&mut i, 10).is_empty());
        i.known.insert("tower".into(), main(true, "blocked"));
        assert!(down_now(&mut i, 11).is_empty() && down_now(&mut i, 11 + brains::STARTING_MS).len() == 1);
        // Stopped by the user (its terminal is gone): nothing is missed.
        i.known.clear();
        assert!(down_now(&mut i, 6 + brains::STARTING_MS).is_empty());
        // A space's own, while its space is due one; and a planner, as the plans say.
        i.lives.insert("Shop".into(), Life { tries: 9, ..Default::default() });
        assert!(down_now(&mut i, 7).is_empty());
        i.wanted.insert("Shop".into());
        i.planners.insert("tower-planner-p3".into(), NotYet::new("no"));
        assert_eq!(down_now(&mut i, 8).iter().map(|d| (d.name.as_str(), d.space.as_deref())).collect::<Vec<_>>(), [("tower-shop", Some("Shop")), ("tower-planner-p3", None)]);
    }

    #[test]
    fn the_card_for_towers_that_do_not_start_is_one_and_goes_by_itself() {
        let d = Decisions::new(Shared::new(crate::daemon::state::State::new("ptt", "test", "test")));
        let down = |why: &str| brains::down_card(&[Down { name: "tower".into(), space: None, why: why.into(), at: None, left: None }]);
        let (id, _) = d.offer_brains(down("a")).unwrap();
        assert_eq!(d.offer_brains(down("b")).unwrap().0, id, "changed in place");
        let card = d.get(&id).unwrap();
        assert!(card.closed_ms.is_none() && card.detail.contains(": b"));
        // Its one button notes it: no session is told, and no rule is made of it.
        assert!(matches!(crate::decisions::act(&card, &json!({ "choice": 0 }), true), Ok(crate::decisions::Act::Noted { .. })));
        assert_eq!(crate::decisions::rule_for(card.kind, &card.why, &card.title, None, "Noted"), None);
        d.offer_brains(None);
        assert!(d.get(&id).is_none_or(|c| c.closed_ms.is_some()));
    }

    /// "Take back" stops the brain only while it works on that request. Whoever is at its terminal is waited for,
    /// and by then it may be answered, and the brain be on another request, or on a note: that turn isn't stopped.
    #[test]
    fn a_request_taken_back_never_stops_the_next_one() {
        use crate::history::Entry;
        use std::cell::{Cell, RefCell};
        let request = |at: u64, space: Option<&str>, source: &str| Entry { at, kind: "request".into(), space: space.map(String::from), source: Some(source.into()), ..Default::default() };
        let reply = |kind: &str, status: Option<&str>| Entry { at: 15, kind: kind.into(), status: status.map(String::from), reply_to: Some(10), ..Default::default() };
        let mine = || request(10, None, "mac");
        for (what, then, stops) in [
            ("nothing new", vec![mine()], true),
            ("another request", vec![mine(), request(12, None, "mac")], false),
            ("another space's request", vec![mine(), request(12, Some("Shop"), "mac")], true),
            ("its answer, and a note since", vec![mine(), reply("answer", None)], false),
            ("its turn over without one, and a note since", vec![mine(), reply("unanswered", Some("empty"))], false),
            ("failed, and a note since", vec![mine(), reply("unanswered", Some("failed"))], false),
            ("written down as taken back", vec![mine(), reply("unanswered", Some("taken-back"))], true),
        ] {
            let (now, interrupted) = (RefCell::new(vec![mine()]), Cell::new(0));
            let run = |free: bool| {
                let typing = || {
                    *now.borrow_mut() = then.clone();
                    if free { Ok(()) } else { Err("not free") }
                };
                let interrupt = || {
                    interrupted.set(interrupted.get() + 1);
                    true
                };
                stop_in(|| works_on(&now.borrow(), None, 10), typing, interrupt)
            };
            assert_eq!((run(true), interrupted.take()), (Ok(stops), u32::from(stops)), "{what}");
            *now.borrow_mut() = vec![mine()];
            assert_eq!((run(false), interrupted.take()), (Err("not free"), 0), "{what}");
        }
        // Not its request to begin with: nobody is waited for.
        assert_eq!(stop_in(|| false, || -> Result<(), &str> { panic!("it waits") }, || panic!("it stops it")), Ok(false));
    }

    #[test]
    fn a_tower_is_in_talk_during_the_users_turn_and_a_moment_after() {
        use crate::hc::SessionStatus as S;
        let (now, short, long) = (10_000_000u64, 60_000u64, 3_600_000u64);
        let at = |s: &str, ago: u64| Some((S::parse(s), now - ago));
        for (theirs, status, asked, want) in [
            // Their turn: as long as it runs, and also when it asks them something.
            (true, at("working", long), Some(now - long), true),
            (true, at("blocked", long), None, true),
            (true, at("idle", short), Some(now - long), true),
            (true, at("idle", long), Some(now - long), false),
            // They asked just now (its turn hasn't begun, or a note's is on first).
            (false, at("working", short), Some(now - short), true),
            // A note's turn is no talk, nor is a tower that is gone or has ended.
            (false, at("working", short), None, false),
            (true, None, None, false),
            (true, Some((S::Exited, now)), Some(now - long), false),
        ] {
            assert_eq!(in_talk(theirs, status.clone(), asked, now), want, "{theirs} {status:?} {asked:?}");
        }
    }

    #[test]
    fn a_test_daemon_restarts_no_brain() {
        // It was told of the real tower's brain (a `tower model --restart` in a sandbox finds it by its name).
        let mouth = crate::daemon::tts::Mouth::silent(Arc::new(crate::daemon::lan::hub::Hub::default()));
        let b = Brains { inner: Arc::default(), shared: Shared::new(crate::daemon::state::State::new("ptt", "test", "test")), narrator: Narrator::start(false, mouth, 300) };
        b.seen("tower", &json!({ "address": "t1", "name": "tower", "state": "live", "argv": ["claude", "-n", "tower"], "status": { "state": "idle" } }));
        assert_eq!(b.known().len(), 1);
        assert!(b.restart_as(true).is_empty(), "the real tower's brain is left running");
        assert!(b.known()[0].live);
    }

    #[test]
    fn a_brains_terminal_is_kept_as_herdr_describes_it() {
        // As `hc get` has a space's brain.
        let whole = json!({
            "address": "t12", "name": "tower-sandbox", "state": "live", "created_ms": 7000, "cwd": "/h/brains/sandbox",
            "argv": ["claude", "-n", "tower-sandbox", "--model", "claude-opus-5-5", "--effort", "high"],
            "labels": { "tower.space": "Sandbox" }, "status": { "app": "claude-code", "state": "idle" },
        });
        let k = known_of("tower-sandbox", &whole, None);
        assert_eq!((k.space.as_deref(), k.address.as_str(), k.live, k.status.clone(), k.created_ms), (Some("Sandbox"), "t12", true, SessionStatus::Idle, Some(7000)));
        assert_eq!(k.argv.len(), 7);
        assert!(k.takes() && k.word() == "ready");
        // As a row of `hc ls` has it later: no labels, no command line. What was known stays.
        let row = json!({ "address": "t12", "name": "tower-sandbox", "agent": "claude-code", "state": "live", "status": "working", "turn": 3 });
        let later = known_of("tower-sandbox", &row, Some(&k));
        assert_eq!((later.space.as_deref(), later.argv.len(), later.status.clone(), later.created_ms, later.word()), (Some("Sandbox"), 7, SessionStatus::Working, Some(7000), "working"));
        // Still starting: no status yet. It takes nothing, and its space's view says so.
        let fresh = known_of("tower-docs", &json!({ "address": "t13", "name": "tower-docs", "state": "live", "labels": { "tower.space": "Docs" }, "argv": ["claude"] }), None);
        assert_eq!((fresh.status.clone(), fresh.takes(), fresh.word()), (SessionStatus::Starting, false, "starting"));
        // The main brain has no space, whatever its labels say.
        let main = known_of("tower", &json!({ "address": "t7", "name": "tower", "state": "live", "labels": { "tower.space": "X" }, "argv": ["claude", "-n", "tower", "--model", "sonnet", "--effort", "medium"], "status": { "state": "done" } }), None);
        assert_eq!((main.space.clone(), main.takes()), (None, true));
        // Its program ended: the terminal is there, the brain isn't.
        let ended = known_of("tower-sandbox", &json!({ "address": "t12", "name": "tower-sandbox", "state": "finished" }), Some(&k));
        assert_eq!((ended.live, ended.takes(), ended.word()), (false, false, "off"));

        // The state's list, the model's report and the missions' `tower` are made from them.
        let known = [k.clone(), fresh.clone(), main.clone(), ended];
        let list = listed(&[fresh.clone(), k.clone(), main.clone()]);
        assert_eq!(list.iter().map(|b| (b["name"].as_str().unwrap(), b["status"].as_str().unwrap(), b["model"].as_str())).collect::<Vec<_>>(), [("tower", "done", Some("sonnet")), ("tower-docs", "starting", None), ("tower-sandbox", "idle", Some("claude-opus-5-5"))]);
        assert_eq!(list[2], json!({ "name": "tower-sandbox", "space": "Sandbox", "address": "t12", "status": "idle", "model": "claude-opus-5-5", "effort": "high", "account": null }));
        let running = running_of(&[k.clone(), main.clone()]);
        assert_eq!(running.iter().map(|r| (r.brain.as_str(), r.space.as_deref())).collect::<Vec<_>>(), [("tower", None), ("tower-sandbox", Some("Sandbox"))]);
        let wanted: BTreeSet<String> = ["Sandbox".to_string(), "Docs".to_string(), "Shop".to_string()].into();
        let towers = towers_of(&known[..3], &wanted);
        assert_eq!(towers["Sandbox"], json!({ "name": "tower-sandbox", "status": "ready", "address": "t12", "account": null }));
        assert_eq!(towers["Docs"]["status"], "starting");
        assert_eq!(towers["Shop"], json!({ "name": "tower-shop", "status": "off", "address": null, "account": null }), "due one, and it doesn't run (it died, or the main brain is down)");
        assert_eq!(towers.len(), 3, "the main brain is nobody's own tower");
    }

    #[test]
    fn each_mission_says_whether_it_has_its_own_tower() {
        let mut missions = json!({ "spaces": [{ "name": "Sandbox", "sessions": [] }, { "name": "docs", "sessions": [] }, { "name": "Shop" }], "quiet": [], "closed_today": [] });
        let towers: BTreeMap<String, Value> = [("Sandbox".to_string(), json!({ "name": "tower-sandbox", "status": "working", "address": "t12" })), ("Docs".to_string(), json!({ "name": "tower-docs", "status": "off", "address": null }))].into();
        mark_missions(&mut missions, &towers);
        assert_eq!(missions["spaces"][0]["tower"], json!({ "name": "tower-sandbox", "status": "working", "address": "t12" }));
        assert_eq!(missions["spaces"][1]["tower"]["name"], "tower-docs", "by the space's name, in any case");
        assert!(missions["spaces"][2]["tower"].is_null(), "one brain for everything, or a space that isn't due one");
        // Its brain is gone again: the mission says so.
        mark_missions(&mut missions, &BTreeMap::new());
        assert!(missions["spaces"][0]["tower"].is_null());
        // The brain itself is never one of a mission's sessions.
        assert!(crate::missions::seen_of(&crate::hc::row(json!({ "address": "t12", "name": "tower-sandbox", "state": "live", "status": "idle", "where": "Sandbox / tower-sandbox" })), None, None).is_none());
    }

    #[test]
    fn without_the_daemons_brains_everything_is_the_main_brains() {
        // In a command, and in tests: nothing is known, so nothing is routed away.
        assert!(get().is_none());
        assert_eq!(target(Some("Sandbox")), Target::main());
        assert!(towers().is_empty() && !is_brain_address("t12") && name_at("t12").is_none() && space_of("tower-sandbox").is_none());
        assert_eq!(in_space("sandbox", "what's left?"), "In sandbox: what's left?", "as the panel named a space before it had a tower");
    }
}
