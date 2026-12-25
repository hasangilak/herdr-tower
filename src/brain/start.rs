//! Starting a brain's program: in a new terminal, or in its own one where
//! Herdr left only a shell (`inside::Inside::Shell`). In its own it keeps its
//! address, its tab and what waits for it.
//!
//! Never twice: whoever starts one holds its name (`alone`), and looks again
//! then. Never over what the user runs there: another program, one they
//! stopped (ctrl+z leaves a shell that looks as if nothing ran), or one the
//! tower is moving to another account. And only at the shell's empty prompt:
//! one that is busy in itself (its profile runs still, a loop, a `read`) has
//! nothing under it either, a line that changes is being typed, and one that
//! stands there still may be half a command of the user's (`NotYet`). That
//! nothing stands there is known of a shell nobody ever typed in, and of a
//! prompt that looks as it did then (`Prompt`). With any doubt nothing is
//! pressed, no ctrl+c either: the user starts it from the card (`allow`).

use std::collections::BTreeMap;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::inside::{Inside, inside};
use crate::hc::{self, Lookup};

/// How long one waits for another that starts the same brain.
const ALONE_WITHIN: Duration = Duration::from_secs(40);
/// Between the two looks at a shell before something is typed there.
const LOOK_AGAIN_MS: u64 = 1_500;
/// How long a shell is waited for that isn't at its prompt. Each round counts with both of its looks, also when the
/// first one says no at once: then it is over after some 3 s. A longer profile is looked at again soon (`NotYet`).
const READY_MS: u64 = 12_000;
/// How long Herdr may take with the line that starts it: a second mostly, and 5 s where a program told it how it stood
/// before. It holds a line for a minute where somebody is typing, and then puts it behind theirs: both would run as
/// one. One that is given up before that never comes.
const GIVEN_WITHIN: Duration = Duration::from_secs(10);
/// How long the shell has to start the program it was given.
const TAKES_MS: u64 = 15_000;
/// How long the shell stands at its prompt again before what it was given is
/// taken to be over (or never begun). It may end between two looks.
const OVER_MS: u64 = 2_000;

/// How long the user's word from the card counts (`allow`): the start it asks for comes in seconds.
const ALLOWED: Duration = Duration::from_secs(60);

/// Nothing was typed: the shell there isn't at its prompt, somebody types
/// there or did, or another one starts the same brain. No try that failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotYet {
    pub why: String,
    /// The terminal whose shell is at its prompt, where something of the
    /// user's may stand: only they can have it started there (`allow`).
    pub left: Option<String>,
}

impl NotYet {
    pub fn new(why: impl Into<String>) -> NotYet {
        NotYet { why: why.into(), left: None }
    }
}

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for NotYet {}

/// Something of the user's runs there: nothing was typed, and the start waits
/// for its end. The user is told of it, but it is no start that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theirs(pub String);

impl std::fmt::Display for Theirs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Theirs {}

/// Whether `e` says that nothing was typed.
pub fn not_typed(e: &anyhow::Error) -> bool {
    e.is::<NotYet>() || e.is::<Theirs>()
}

/// What a terminal shows whose shell is at its prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub screen: String,
    /// Nothing is typed there, for sure, or the user said that it may go.
    pub empty: bool,
}

/// What starting asks of Herdr, so tests have their own.
pub trait Terminals {
    fn get(&self, terminal: &str) -> Lookup;
    /// What runs, or is stopped, under the process `pid` (None: not known).
    fn under(&self, pid: u64) -> Option<Vec<String>>;
    /// What the terminal shows, when its shell `pid` is at its prompt. None:
    /// it is busy in itself, or waits for a line or a key.
    fn prompt(&self, address: &str, pid: u64) -> Result<Option<Prompt>>;
    /// The tower itself is at it: it moves it to another account, or restarts it.
    fn held(&self, address: &str) -> bool;
    /// Nobody else types in `address` for as long as this is kept.
    fn typing(&self, address: &str) -> Result<Box<dyn std::any::Any>>;
    /// Types `line` at the empty prompt of the shell in `address`.
    fn type_line(&self, address: &str, line: &str) -> Result<()>;
    /// Makes a terminal for it. Its address.
    fn make(&self) -> Result<String>;
    fn sleep(&self, ms: u64);
}

/// A brain's name for one alone, for as long as it is kept.
pub struct Alone(#[allow(dead_code)] File);

/// `name` for whoever starts its brain, or ends it to start it again: in this
/// program and in every other (`tower up` beside the daemon).
pub fn alone(name: &str) -> Result<Alone> {
    alone_in(&crate::config::state_dir().join("brain-starts"), name, ALONE_WITHIN)
}

fn alone_in(dir: &Path, name: &str, within: Duration) -> Result<Alone> {
    std::fs::create_dir_all(dir)?;
    let file = File::options().create(true).truncate(false).write(true).open(dir.join(name.replace('/', "_")))?;
    let until = Instant::now() + within;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Alone(file)),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() >= until => return Err(NotYet::new(format!("{name} is being started already")).into()),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// How a brain came to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Up {
    /// It ran already, or was on its way.
    There(String),
    /// Started in the terminal it had.
    InPlace(String),
    /// Started in a new one.
    New(String),
}

impl Up {
    pub fn address(self) -> String {
        match self {
            Up::There(a) | Up::InPlace(a) | Up::New(a) => a,
        }
    }
}

/// Starts the brain called `name` unless it runs. `line`: what its own shell is given to run.
/// The caller has its name alone (`alone`).
pub fn start(h: &dyn Terminals, name: &str, line: &str) -> Result<Up> {
    let t = match h.get(name) {
        Lookup::Found(t) => t,
        Lookup::Gone => return h.make().map(Up::New),
        // (One may well run there: no second beside it.)
        Lookup::Unreachable(e) => bail!("Herdr doesn't say whether {name} runs: {e}"),
    };
    let address = t["address"].as_str().unwrap_or(name).to_string();
    match inside(&t) {
        Inside::Ended => h.make().map(Up::New),
        Inside::Agent | Inside::Starting | Inside::Unknown => Ok(Up::There(address)),
        Inside::Other(program) => Err(Theirs(format!("{program} runs in its terminal ({address}): it is started again once that is over")).into()),
        Inside::Shell => {
            in_its_shell(h, &t, &address, line)?;
            Ok(Up::InPlace(address))
        }
    }
}

/// What the user runs in `terminal`, where a brain or a planner was: a
/// program of theirs, or one they stopped in the shell there.
pub fn users_program(h: &dyn Terminals, terminal: &str) -> Option<String> {
    let Lookup::Found(t) = h.get(terminal) else { return None };
    match inside(&t) {
        Inside::Other(program) => Some(program),
        Inside::Shell => h.under(t["pid"].as_u64()?)?.into_iter().next(),
        _ => None,
    }
}

/// The shell in `t` is at its empty prompt, has nothing under it, and the
/// tower isn't at it. Its process, and what its terminal shows.
pub fn free(h: &dyn Terminals, t: &Value, address: &str) -> Result<(u64, String)> {
    if inside(t) != Inside::Shell {
        bail!("something else runs in its terminal ({address}) now");
    }
    if h.held(address) {
        bail!("the tower is moving or restarting what runs in {address}");
    }
    let pid = t["pid"].as_u64().filter(|p| *p > 0).context("Herdr doesn't say which process its shell is")?;
    // (Before what is under it: a profile starts programs too, and they come and go.)
    let Some(prompt) = h.prompt(address, pid)? else {
        return Err(NotYet::new(format!("the shell in {address} is busy: its profile runs still, or something of the user's")).into());
    };
    match h.under(pid) {
        None => bail!("what runs under the shell in {address} isn't known"),
        Some(all) => match all.first() {
            None if prompt.empty => Ok((pid, prompt.screen)),
            None => Err(NotYet { why: format!("something of the user's may stand at the prompt in {address}: somebody typed there"), left: Some(address.into()) }.into()),
            Some(one) => Err(Theirs(format!("a program the shell in {address} started is still there ({one})")).into()),
        },
    }
}

/// Looks at the shell in `t` twice, and holds its terminal from the second
/// look on: it is at its prompt, and nobody types there.
fn at_rest(h: &dyn Terminals, t: &Value, address: &str) -> Result<Box<dyn std::any::Any>> {
    let first = free(h, t, address)?;
    h.sleep(LOOK_AGAIN_MS);
    // (Whoever is at it first may take a while: looked at once nobody is.)
    let typing = h.typing(address)?;
    let Lookup::Found(t) = h.get(address) else { bail!("its terminal ({address}) is gone") };
    let now = free(h, &t, address)?;
    if now.0 != first.0 {
        return Err(NotYet::new(format!("the shell in {address} is a new one")).into());
    }
    if now.1 != first.1 {
        return Err(NotYet::new(format!("somebody types in {address}, or something is written there")).into());
    }
    Ok(typing)
}

fn in_its_shell(h: &dyn Terminals, t: &Value, address: &str, line: &str) -> Result<()> {
    let (mut t, mut waited) = (t.clone(), 0);
    let typing = loop {
        match at_rest(h, &t, address) {
            // (What somebody left there doesn't go by itself.)
            Err(e) if e.downcast_ref::<NotYet>().is_some_and(|n| n.left.is_none()) && waited < READY_MS => {
                h.sleep(500);
                waited += 500 + LOOK_AGAIN_MS;
                // (Not known for a moment: as it was.)
                match h.get(address) {
                    Lookup::Found(now) => t = now,
                    Lookup::Gone => bail!("its terminal ({address}) is gone"),
                    Lookup::Unreachable(_) => {}
                }
            }
            r => break r?,
        }
    };
    h.type_line(address, line)?;
    drop(typing);
    let (mut waited, mut over) = (0, 0);
    loop {
        match h.get(address) {
            Lookup::Found(t) => match inside(&t) {
                Inside::Agent | Inside::Starting => return Ok(()),
                Inside::Ended => bail!("its terminal ({address}) ended as it started"),
                Inside::Shell if over >= OVER_MS => bail!("it ended as soon as it was started in {address}, or never was (`hc read {address}` shows what it said)"),
                Inside::Shell if t["pid"].as_u64().is_some_and(|p| h.prompt(address, p).is_ok_and(|s| s.is_some())) => over += 300,
                _ if waited >= TAKES_MS => bail!("the shell in {address} didn't start it"),
                _ => {}
            },
            Lookup::Gone => bail!("its terminal ({address}) ended as it started"),
            Lookup::Unreachable(e) if waited >= TAKES_MS => bail!("Herdr doesn't say whether it started: {e}"),
            Lookup::Unreachable(_) => {}
        }
        h.sleep(300);
        waited += 300;
    }
}

/// Herdr's own. `make`: what makes a terminal for this one.
pub struct Real<'a> {
    pub make: &'a dyn Fn() -> Result<String>,
}

impl Terminals for Real<'_> {
    fn get(&self, terminal: &str) -> Lookup {
        hc::lookup(terminal)
    }

    fn under(&self, pid: u64) -> Option<Vec<String>> {
        let out = std::process::Command::new("/bin/ps").args(["-axo", "pid=,ppid=,etime=,pcpu=,command="]).output().ok().filter(|o| o.status.success())?;
        let all = crate::running::parse_ps(&String::from_utf8_lossy(&out.stdout));
        // (A list without the shell itself says nothing of it.)
        all.iter().any(|p| u64::from(p.pid) == pid).then(|| all.iter().filter(|p| u64::from(p.ppid) == pid).map(|p| p.command.chars().take(60).collect()).collect())
    }

    fn prompt(&self, address: &str, pid: u64) -> Result<Option<Prompt>> {
        let tty = tty_of(pid)?;
        if !at_its_prompt(&tty)? {
            return Ok(None);
        }
        let out = hc::screen(address)?;
        if out.code != 0 {
            bail!("what {address} shows can't be read: {}", out.stderr.trim());
        }
        // (Behind the screen: a key that came since then is known of too.)
        let untouched = never_typed_in(pid, &tty).unwrap_or(false);
        let empty = known_empty(&mut known(), (address, pid), &out.stdout, untouched, Instant::now());
        Ok(Some(Prompt { screen: out.stdout, empty }))
    }

    fn held(&self, address: &str) -> bool {
        crate::daemon::brains::held(address)
    }

    fn typing(&self, address: &str) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(hc::typing_within(address, hc::HISTORY_ENDS)?))
    }

    fn type_line(&self, address: &str, line: &str) -> Result<()> {
        give(&|args, within| within.map_or_else(|| hc::run(args), |w| hc::run_for(args, w)), address, line)
    }

    fn make(&self) -> Result<String> {
        (self.make)()
    }

    fn sleep(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Gives the shell in `address` its `line`, with `run` for hc and how long it may take.
fn give(run: &dyn Fn(&[&str], Option<Duration>) -> Result<hc::Output>, address: &str, line: &str) -> Result<()> {
    let clears = known().iter().any(|((a, _), k)| a == address && k.allowed(Instant::now()));
    for (args, within) in [(vec!["keys", address, "ctrl+c"], None), (vec!["send", "--", address, line], Some(GIVEN_WITHIN))] {
        // Only on the user's own word is what stands there thrown away.
        if args[0] == "keys" && !clears {
            continue;
        }
        let out = match run(&args, within) {
            // Held behind what somebody types there, or typed already: into a program they started meanwhile, or just
            // slowly. So it is no `NotYet`, and the next try looks at what is there by then. Their word that what stood
            // there may go is used up: what stands there now is newer.
            Err(e) if within.is_some() => {
                known().iter_mut().filter(|((a, _), _)| a == address).for_each(|(_, k)| k.allowed = None);
                bail!("whether the line that starts it went in isn't known: {} in {address}", e.root_cause());
            }
            r => r?,
        };
        if out.code != 0 {
            bail!("hc {}: {}{}", args[0], out.stderr.trim(), out.stdout.trim());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// What is known of a shell's prompt: its terminal's address, and its process.
#[derive(Debug, Default)]
struct Seen {
    /// Its last line, when nothing was typed there for sure.
    bare: Option<String>,
    /// The user said that what stands there may go.
    allowed: Option<Instant>,
}

impl Seen {
    fn allowed(&self, now: Instant) -> bool {
        self.allowed.is_some_and(|at| now.duration_since(at) < ALLOWED)
    }
}

type Shells = BTreeMap<(String, u64), Seen>;

static KNOWN: Mutex<Shells> = Mutex::new(BTreeMap::new());

fn known() -> std::sync::MutexGuard<'static, Shells> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether nothing is typed at the prompt that `screen` ends with, for sure:
/// nobody ever typed there (`untouched`), or its last line is the one it had
/// then (what the tower gave that shell is over). Or the user said that it
/// may go. A prompt that changes (the time in it) is in doubt.
fn known_empty(all: &mut Shells, of: (&str, u64), screen: &str, untouched: bool, now: Instant) -> bool {
    let line = screen.lines().map(str::trim_end).rfind(|l| !l.trim().is_empty());
    let seen = all.entry((of.0.to_string(), of.1)).or_default();
    if untouched {
        seen.bare = line.map(String::from);
        return true;
    }
    (line.is_some() && seen.bare.as_deref() == line) || seen.allowed(now)
}

/// The user has a brain started in `terminal`, on the card that said that
/// something of theirs may stand at the prompt there: what stands there is
/// thrown away for it. Never over a program, a loop or a `read` of theirs.
pub fn allow(h: &dyn Terminals, terminal: &str) -> Result<()> {
    let Lookup::Found(t) = h.get(terminal) else { bail!("the terminal {terminal} isn't there") };
    match free(h, &t, terminal) {
        Err(e) if e.downcast_ref::<NotYet>().is_none_or(|n| n.left.is_none()) => return Err(e),
        _ => {}
    }
    let pid = t["pid"].as_u64().unwrap_or(0);
    known().entry((terminal.to_string(), pid)).or_default().allowed = Some(Instant::now());
    Ok(())
}

/// The shell `pid`'s own terminal.
fn tty_of(pid: u64) -> Result<PathBuf> {
    let out = std::process::Command::new("/bin/ps").args(["-o", "tty=", "-p", &pid.to_string()]).output()?;
    let tty = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !tty.starts_with("tty") || !tty.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("the shell's own terminal isn't known");
    }
    Ok(Path::new("/dev").join(tty))
}

/// Whether nothing was ever read from the terminal `tty` since its shell
/// `pid` began: nobody typed there. (Some shells read it once by themselves,
/// a zsh without a profile and bash: of those it isn't known.)
fn never_typed_in(pid: u64, tty: &Path) -> Result<bool> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a plain C struct of exactly `size` bytes, and zeroes are one.
    let (n, info) = unsafe { (libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size), info.assume_init()) };
    if n != size {
        bail!("the process {pid} isn't there");
    }
    let read = std::fs::metadata(tty)?;
    Ok((read.atime(), read.atime_nsec() / 1000) <= (info.pbi_start_tvsec as i64, info.pbi_start_tvusec as i64))
}

/// Whether a shell is at its prompt in the terminal `tty`, by the mode its
/// line editor sets (`edits`). (Only looked at: it is not to become this
/// program's own.)
fn at_its_prompt(tty: &Path) -> Result<bool> {
    let file = File::options().read(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(tty).with_context(|| tty.display().to_string())?;
    edits(&file)
}

/// The line editors of zsh, bash and fish take the terminal out of its line
/// mode and echo the keys themselves, and give both back before anything
/// runs. So does a script that waits for one key in silence, but it leaves
/// what enter means as it was: zsh and bash don't. A `read` for one key that
/// shows (oh-my-zsh's "Would you like to update?") echoes still. (A plain
/// `sh` has no such editor, and is never seen to be at its prompt.)
fn edits(tty: &File) -> Result<bool> {
    let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: the file is open, and what it is asked for is written before it is read.
    if unsafe { libc::tcgetattr(tty.as_raw_fd(), mode.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("the shell's terminal doesn't say its mode");
    }
    let m = unsafe { mode.assume_init() };
    let enter = m.c_iflag & (libc::INLCR | libc::ICRNL) != libc::ICRNL;
    Ok(m.c_lflag & (libc::ICANON | libc::ECHO) == 0 && enter)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};

    use super::super::inside::tests::{BARE, CLAUDE, brain, shell, starting, term};
    use super::*;

    /// A made-up Herdr: what each look says in turn (the last one stays), and what was done.
    pub(crate) struct Fake {
        looks: RefCell<Vec<Lookup>>,
        under: Option<Vec<String>>,
        held: Cell<bool>,
        /// What each look at the prompt says in turn (the last one stays).
        prompts: RefCell<Vec<Option<&'static str>>>,
        pub(crate) did: RefCell<Vec<String>>,
        /// What stands there once a line was typed.
        after: Lookup,
        /// Herdr wasn't through with the line in time.
        given_up: bool,
    }

    pub(crate) fn fake(looks: Vec<Lookup>) -> Fake {
        Fake { looks: RefCell::new(looks), under: Some(vec![]), held: Cell::new(false), prompts: RefCell::new(vec![Some("% ")]), did: RefCell::default(), after: Lookup::Found(term(&BARE, &CLAUDE, 100, Value::Null)), given_up: false }
    }

    impl Terminals for Fake {
        fn get(&self, _: &str) -> Lookup {
            let mut l = self.looks.borrow_mut();
            if l.len() > 1 { l.remove(0) } else { l[0].clone() }
        }
        fn under(&self, _: u64) -> Option<Vec<String>> {
            self.under.clone()
        }
        fn prompt(&self, _: &str, _: u64) -> Result<Option<Prompt>> {
            let mut p = self.prompts.borrow_mut();
            // (Behind its `% ` stands what somebody typed.)
            Ok(if p.len() > 1 { p.remove(0) } else { p[0] }.map(|s| Prompt { screen: s.into(), empty: s.ends_with("% ") }))
        }
        fn held(&self, _: &str) -> bool {
            self.held.get()
        }
        fn typing(&self, _: &str) -> Result<Box<dyn std::any::Any>> {
            Ok(Box::new(()))
        }
        fn type_line(&self, address: &str, line: &str) -> Result<()> {
            self.did.borrow_mut().push(format!("typed into {address}: {line}"));
            *self.looks.borrow_mut() = vec![self.after.clone()];
            if self.given_up { give(&|_, w| bail!("hc send took longer than {}s", w.unwrap().as_secs()), address, line) } else { Ok(()) }
        }
        fn make(&self) -> Result<String> {
            self.did.borrow_mut().push("made a terminal".into());
            Ok("t9".into())
        }
        fn sleep(&self, _: u64) {}
    }

    fn found(t: Value) -> Lookup {
        Lookup::Found(t)
    }
    fn go(f: &Fake) -> String {
        match start(f, "tower", "cd /b && exec claude") {
            Ok(up) => format!("{up:?}"),
            Err(e) => format!("no: {e:#}"),
        }
    }

    #[test]
    fn a_shell_kept_under_the_brains_name_gets_the_brain_again() {
        let f = fake(vec![found(shell())]);
        assert_eq!(go(&f), "InPlace(\"t1\")");
        assert_eq!(*f.did.borrow(), ["typed into t1: cd /b && exec claude"], "in its own terminal, no second one");
    }

    #[test]
    fn a_brain_that_runs_or_starts_is_not_started_twice() {
        for t in [starting(), brain("idle"), brain("working"), brain("blocked"), term(&BARE, &CLAUDE, 100, Value::Null)] {
            let f = fake(vec![found(t.clone())]);
            assert_eq!((go(&f).as_str(), f.did.borrow().len()), ("There(\"t1\")", 0), "{t}");
        }
        // Herdr doesn't answer: one may well run.
        let f = fake(vec![Lookup::Unreachable("no answer".into())]);
        assert!(go(&f).starts_with("no: ") && f.did.borrow().is_empty());
        // Gone, or ended: a new one.
        for l in [Lookup::Gone, found(serde_json::json!({ "address": "t1", "state": "finished" }))] {
            let f = fake(vec![l]);
            assert_eq!((go(&f).as_str(), f.did.borrow().join(",").as_str()), ("New(\"t9\")", "made a terminal"));
        }
    }

    #[test]
    fn nothing_is_started_over_what_the_user_runs_there() {
        let no = |f: Fake, why: &str| {
            let said = go(&f);
            assert!(said.starts_with("no: ") && said.contains(why), "{said}");
            assert!(f.did.borrow().is_empty(), "{:?}", f.did.borrow());
        };
        no(fake(vec![found(term(&BARE, &["vim", "a.md"], 140, Value::Null))]), "vim runs in its terminal");
        // Stopped with ctrl+z: the shell looks as if nothing ran.
        no(Fake { under: Some(vec!["vim a.md".into()]), ..fake(vec![found(shell())]) }, "vim a.md");
        no(Fake { under: None, ..fake(vec![found(shell())]) }, "isn't known");
        // Either is the user's own, no try that failed. What isn't known is neither.
        let theirs = |f: Fake| start(&f, "tower", "line").is_err_and(|e| e.is::<Theirs>() && not_typed(&e));
        assert!(theirs(fake(vec![found(term(&BARE, &["vim", "a.md"], 140, Value::Null))])));
        assert!(theirs(Fake { under: Some(vec!["vim a.md".into()]), ..fake(vec![found(shell())]) }));
        assert!(!theirs(Fake { under: None, ..fake(vec![found(shell())]) }));
        assert!(not_typed(&NotYet::new("busy").into()) && !not_typed(&anyhow::anyhow!("it didn't start")));
        // Begun between the two looks.
        no(fake(vec![found(shell()), found(term(&BARE, &["vim", "a.md"], 140, Value::Null))]), "something else runs");
    }

    #[test]
    fn a_shell_that_is_not_at_its_prompt_is_left_to_itself() {
        let said = |f: &Fake| {
            let e = start(f, "tower", "cd /b && exec claude").unwrap_err();
            assert!(e.is::<NotYet>() && f.did.borrow().is_empty(), "no try that failed, and nothing typed: {e:#}");
            e.to_string()
        };
        // Its profile runs still, or a loop, or a `read` of the user's; programs come and go under it.
        let busy = fake(vec![found(shell())]);
        *busy.prompts.borrow_mut() = vec![None];
        assert!(said(&busy).contains("is busy"));
        assert!(said(&Fake { under: Some(vec!["node".into()]), prompts: RefCell::new(vec![None]), ..fake(vec![found(shell())]) }).contains("is busy"));
        // Busy at the second look only.
        let begins = fake(vec![found(shell())]);
        *begins.prompts.borrow_mut() = [Some("% "), None].repeat(9);
        said(&begins);
        // Something is written there still, a line at every look.
        let lines: Vec<String> = (0..40).map(|n| format!("{n}\n% ")).collect();
        let writes = fake(vec![found(shell())]);
        *writes.prompts.borrow_mut() = lines.iter().map(|s| Some(&*s.clone().leak())).collect();
        assert!(said(&writes).contains("something is written there"));
        // Through with it: started, once.
        let ready = fake(vec![found(shell())]);
        *ready.prompts.borrow_mut() = vec![None, None, Some("% "), Some("Welcome\n% "), Some("Welcome\n% ")];
        assert_eq!((go(&ready).as_str(), ready.did.borrow().len()), ("InPlace(\"t1\")", 1));
        // Another shell by the second look: looked at again as that one.
        let mut other = shell();
        (other["pid"], other["foreground"]["pid"]) = (200.into(), 200.into());
        let f = fake(vec![found(shell()), found(other.clone())]);
        assert_eq!((go(&f).as_str(), f.did.borrow().len()), ("InPlace(\"t1\")", 1));
        // (One look at that one isn't enough: it is busy at the next.)
        let f = fake(vec![found(shell()), found(other)]);
        *f.prompts.borrow_mut() = vec![Some("% "), Some("% "), None];
        said(&f);
    }

    /// Half a command of the user's stands there, however long: nothing is pressed, no ctrl+c either, and only they
    /// can have it started there.
    #[test]
    fn a_line_somebody_left_at_the_prompt_is_never_touched() {
        let left = |f: &Fake| {
            let e = start(f, "tower", "cd /b && exec claude").unwrap_err();
            assert!(f.did.borrow().is_empty(), "{:?}", f.did.borrow());
            e.downcast::<NotYet>().unwrap()
        };
        let f = fake(vec![found(shell())]);
        *f.prompts.borrow_mut() = vec![Some("% rm -r boats"), Some("% ")];
        let n = left(&f);
        assert!(n.left.as_deref() == Some("t1") && n.why.contains("something of the user's may stand at the prompt in t1"), "{n:?}");
        assert_eq!(f.prompts.borrow().len(), 1, "it doesn't go by itself: not waited for");
        // Begun between the two looks.
        let f = fake(vec![found(shell())]);
        *f.prompts.borrow_mut() = vec![Some("% "), Some("% r")];
        assert!(left(&f).left.is_some());
        // Busy, or a program under it: not one that a word of the user's starts.
        let f = fake(vec![found(shell())]);
        *f.prompts.borrow_mut() = vec![None];
        assert_eq!(left(&f).left, None);
        assert!(!start(&Fake { under: Some(vec!["vim a.md".into()]), prompts: RefCell::new(vec![Some("% r")]), ..fake(vec![found(shell())]) }, "tower", "x").unwrap_err().is::<NotYet>());
    }

    /// Nothing is typed at a prompt: nobody ever typed in that shell, or it looks as it did then.
    #[test]
    fn a_prompt_is_empty_only_when_that_is_known() {
        let now = Instant::now();
        let mut all = Shells::new();
        let mut is = |pid: u64, screen: &str, untouched: bool| known_empty(&mut all, ("t1", pid), screen, untouched, now);
        assert!(!is(7, "~ % ", false), "it may be, but nobody knows");
        assert!(is(7, "Welcome\n~ % \n\n", true));
        // What the tower typed there is over, and the prompt is the same again.
        assert!(is(7, "Welcome\n~ % claude\nNo conversation found\n~ %\n", false));
        for other in ["~ % rm -r boats", "~ % claude\nquote>", "/tmp % ", "", " \n"] {
            assert!(!is(7, other, false), "{other}");
        }
        assert!(!is(8, "~ % ", false), "another shell there");
        assert!(!is(9, " \n", false), "one that shows nothing, and was never seen");
        // Only for a while, for that one shell.
        all.entry(("t1".into(), 7)).or_default().allowed = Some(now);
        assert!(known_empty(&mut all, ("t1", 7), "~ % rm -r boats", false, now + ALLOWED / 2));
        assert!(!known_empty(&mut all, ("t1", 7), "~ % rm -r boats", false, now + ALLOWED) && !known_empty(&mut all, ("t1", 8), "~ % rm", false, now));
    }

    /// The user's word from the card: for a line at a prompt, and for nothing that runs there.
    #[test]
    fn the_users_word_starts_it_over_a_line_and_over_nothing_else() {
        let may = |terminal: &str| known().get(&(terminal.to_string(), 100)).is_some_and(|k| k.allowed(Instant::now()));
        let busy = fake(vec![found(shell())]);
        *busy.prompts.borrow_mut() = vec![None];
        assert!(allow(&busy, "t-busy").unwrap_err().to_string().contains("is busy") && !may("t-busy"));
        let vim = Fake { under: Some(vec!["vim a.md".into()]), ..fake(vec![found(shell())]) };
        assert!(allow(&vim, "t-vim").unwrap_err().to_string().contains("vim a.md") && !may("t-vim"));
        assert!(allow(&fake(vec![Lookup::Gone]), "t-gone").is_err());
        assert!(allow(&fake(vec![found(brain("idle"))]), "t-runs").is_err() && !may("t-runs"));
        let line = fake(vec![found(shell())]);
        *line.prompts.borrow_mut() = vec![Some("% rm -r boats")];
        assert!(allow(&line, "t-line").is_ok() && may("t-line") && line.did.borrow().is_empty());
    }

    /// The mode of a real terminal, as a line editor sets it and gives it back.
    #[test]
    fn a_line_editor_is_known_by_its_terminals_mode() {
        use std::os::fd::FromRawFd;
        let (mut a, mut b) = (0, 0);
        // SAFETY: both are written by the call, and each is owned by one `File` from then on.
        let (_a, b) = unsafe {
            assert_eq!(libc::openpty(&mut a, &mut b, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            (File::from_raw_fd(a), File::from_raw_fd(b))
        };
        assert!(!edits(&b).unwrap(), "as a program finds it");
        let set = |local: libc::tcflag_t, input: libc::tcflag_t| unsafe {
            let mut m = std::mem::MaybeUninit::<libc::termios>::uninit();
            assert_eq!(libc::tcgetattr(b.as_raw_fd(), m.as_mut_ptr()), 0);
            let mut m = m.assume_init();
            m.c_lflag = m.c_lflag & !(libc::ICANON | libc::ECHO) | local;
            m.c_iflag = m.c_iflag & !(libc::INLCR | libc::ICRNL) | input;
            assert_eq!(libc::tcsetattr(b.as_raw_fd(), libc::TCSANOW, &m), 0);
        };
        for (local, input, at_prompt, what) in [
            (0, libc::ICRNL | libc::INLCR, true, "zsh"),
            (0, 0, true, "bash"),
            (libc::ICANON | libc::ECHO, libc::ICRNL, false, "a profile, a loop, a `read`"),
            (libc::ICANON, libc::ICRNL, false, "`read -s`"),
            (libc::ICANON, 0, false, "`read -s`, where enter is sent as it is (`stty -icrnl`)"),
            (libc::ECHO, libc::ICRNL, false, "`read -k 1`, as an update of the profile's asks"),
            (0, libc::ICRNL, false, "`read -s -k 1`"),
        ] {
            set(local, input);
            assert_eq!(edits(&b).unwrap(), at_prompt, "{what}");
        }
        // What is no terminal, or can't be found, says neither.
        assert!(edits(&File::open("/dev/null").unwrap()).is_err() && tty_of(u32::MAX.into()).is_err() && never_typed_in(u32::MAX.into(), Path::new("/dev/null")).is_err());
    }

    /// Read since its shell began, or not.
    #[test]
    fn a_terminal_nobody_typed_in_was_last_read_before_its_shell_began() {
        let file = std::env::temp_dir().join(format!("tower-tty-{}-{}", std::process::id(), line!()));
        std::fs::write(&file, "x").unwrap();
        let read = |at: std::time::SystemTime| File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_accessed(at)).unwrap();
        let me = u64::from(std::process::id());
        read(std::time::UNIX_EPOCH + Duration::from_secs(1_000));
        assert!(never_typed_in(me, &file).unwrap());
        read(std::time::SystemTime::now());
        assert!(!never_typed_in(me, &file).unwrap());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_shell_the_tower_made_itself_to_move_the_brain_is_left_to_it() {
        let f = fake(vec![found(shell())]);
        f.held.set(true);
        assert!(go(&f).contains("moving or restarting") && f.did.borrow().is_empty());
    }

    #[test]
    fn a_start_that_comes_to_nothing_is_said() {
        let f = Fake { after: found(shell()), ..fake(vec![found(shell())]) };
        assert!(go(&f).contains("ended as soon as it was started"), "its shell is at its prompt again");
        assert_eq!(f.did.borrow().len(), 1, "typed once, not again and again");
        // The shell takes the line, and is busy with it to the end.
        let f = Fake { after: found(shell()), prompts: RefCell::new(vec![Some("% "), Some("% "), None]), ..fake(vec![found(shell())]) };
        assert!(go(&f).contains("didn't start it"));
        let f = Fake { after: Lookup::Gone, ..fake(vec![found(shell())]) };
        assert!(go(&f).contains("ended as it started"));
    }

    /// Somebody begins a line right after the second look: Herdr holds the tower's own for a minute, and puts it
    /// behind theirs then.
    #[test]
    fn a_line_held_behind_the_users_never_comes() {
        let stands = RefCell::new("% rm -r boats".to_string());
        let herdr = |takes: u64| {
            let stands = &stands;
            move |args: &[&str], within: Option<Duration>| {
                // (hc's own limit for a `send` is that minute too.)
                if within.unwrap_or(Duration::from_secs(60)) < Duration::from_secs(takes) {
                    bail!("hc {} took longer than {}s", args[0], within.unwrap().as_secs());
                }
                stands.borrow_mut().push_str(args[args.len() - 1]);
                Ok(hc::Output { code: 0, stdout: String::new(), stderr: String::new() })
            }
        };
        assert!(give(&herdr(60), "t-held", "cd /b && exec claude").is_err());
        assert_eq!(*stands.borrow(), "% rm -r boats", "theirs alone");
        // Where a program told its state before, it takes 5 s without anybody there.
        stands.replace("% ".into());
        give(&herdr(6), "t-held", "cd /b && exec claude").unwrap();
        assert_eq!(*stands.borrow(), "% cd /b && exec claude");
    }

    /// The line was given up, and may be in all the same: nobody says that nothing was typed, and what is there by
    /// then decides.
    #[test]
    fn a_line_given_up_may_be_in_and_is_looked_at_anew() {
        let given_up = |after: Value| Fake { after: found(after), given_up: true, ..fake(vec![found(shell())]) };
        for (after, then) in [(brain("idle"), "There"), (term(&BARE, &["cat"], 140, Value::Null), "no: cat runs in its terminal"), (shell(), "no: something of the user's")] {
            let f = given_up(after);
            let e = start(&f, "tower", "cd /b && exec claude").unwrap_err();
            assert!(!not_typed(&e) && e.to_string() == "whether the line that starts it went in isn't known: hc send took longer than 10s in t1", "{e:#}");
            *f.prompts.borrow_mut() = vec![Some("% rm -r boats")];
            assert!(go(&f).starts_with(then), "{then}");
            assert_eq!(f.did.borrow().len(), 1, "one line, whatever became of it");
        }
    }

    /// The user's word is for what stood there as they gave it, not for what they begin after it.
    #[test]
    fn the_users_word_is_used_up_by_a_line_given_up() {
        let line = fake(vec![found(shell())]);
        *line.prompts.borrow_mut() = vec![Some("% rm -r boats")];
        allow(&line, "t-word").unwrap();
        let ran = RefCell::new(vec![]);
        let herdr = |ok: bool| {
            let ran = &ran;
            move |args: &[&str], _: Option<Duration>| {
                ran.borrow_mut().push(args[0].to_string());
                if args[0] == "send" && !ok { bail!("hc send took longer than 10s") }
                Ok(hc::Output { code: 0, stdout: String::new(), stderr: String::new() })
            }
        };
        // (One that is in leaves it: a planner without a conversation is started twice.)
        give(&herdr(true), "t-word", "x").unwrap();
        assert!(give(&herdr(false), "t-word", "x").is_err());
        assert_eq!(ran.take(), ["keys", "send", "keys", "send"]);
        give(&herdr(true), "t-word", "x").unwrap();
        assert_eq!(ran.take(), ["send"], "no ctrl+c over what they typed since");
    }

    #[test]
    fn one_at_a_time_starts_a_brain() {
        let dir = crate::config::tests_own("brain-starts-test").unwrap();
        let short = Duration::from_millis(120);
        let first = alone_in(&dir, "tower", short).unwrap();
        assert!(alone_in(&dir, "tower", short).is_err_and(|e| e.is::<NotYet>() && e.to_string().contains("being started already")));
        assert!(alone_in(&dir, "tower-shop", short).is_ok(), "another brain has its own");
        drop(first);
        assert!(alone_in(&dir, "tower", short).is_ok());
    }
}
