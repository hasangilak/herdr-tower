//! Starting a brain's program: in a new terminal, or in its own one where
//! Herdr left only a shell (`inside::Inside::Shell`). In its own it keeps its
//! address, its tab and what waits for it.
//!
//! Never twice: whoever starts one holds its name (`alone`), and looks again
//! then. Never over what the user runs there: another program, one they
//! stopped (ctrl+z leaves a shell that looks as if nothing ran), or one the
//! tower is moving to another account. And only at the shell's prompt: one
//! that is busy in itself (its profile runs still, a loop, a `read`) has
//! nothing under it either, and a line that changes is being typed (`NotYet`).

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::inside::{Inside, inside};
use crate::hc::{self, Lookup};

/// How long one waits for another that starts the same brain.
const ALONE_WITHIN: Duration = Duration::from_secs(40);
/// Between the two looks at a shell before something is typed there.
const LOOK_AGAIN_MS: u64 = 1_500;
/// How long a shell is waited for that isn't at its prompt: most profiles are through by then.
const READY_MS: u64 = 12_000;
/// How long the shell has to start the program it was given.
const TAKES_MS: u64 = 15_000;
/// How long the shell stands at its prompt again before what it was given is
/// taken to be over (or never begun). It may end between two looks.
const OVER_MS: u64 = 2_000;

/// Nothing was typed: the shell there isn't at its prompt, somebody types
/// there, or another one starts the same brain. No try that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotYet(pub String);

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotYet {}

/// What starting asks of Herdr, so tests have their own.
pub trait Terminals {
    fn get(&self, terminal: &str) -> Lookup;
    /// What runs, or is stopped, under the process `pid` (None: not known).
    fn under(&self, pid: u64) -> Option<Vec<String>>;
    /// What the terminal shows, when its shell `pid` reads a line there or a
    /// key: at its prompt. None: the shell is busy in itself.
    fn prompt(&self, address: &str, pid: u64) -> Result<Option<String>>;
    /// The tower itself is at it: it moves it to another account, or restarts it.
    fn held(&self, address: &str) -> bool;
    /// Nobody else types in `address` for as long as this is kept.
    fn typing(&self, address: &str) -> Result<Box<dyn std::any::Any>>;
    /// Types `line` at the prompt of the shell in `address`, whatever was left there.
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
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() >= until => return Err(NotYet(format!("{name} is being started already")).into()),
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
        Inside::Other(program) => bail!("{program} runs in its terminal ({address}): it is started again once that is over"),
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

/// The shell in `t` is at its prompt, has nothing under it, and the tower
/// isn't at it. Its process, and what its terminal shows.
pub fn free(h: &dyn Terminals, t: &Value, address: &str) -> Result<(u64, String)> {
    if inside(t) != Inside::Shell {
        bail!("something else runs in its terminal ({address}) now");
    }
    if h.held(address) {
        bail!("the tower is moving or restarting what runs in {address}");
    }
    let pid = t["pid"].as_u64().filter(|p| *p > 0).context("Herdr doesn't say which process its shell is")?;
    // (Before what is under it: a profile starts programs too, and they come and go.)
    let Some(screen) = h.prompt(address, pid)? else {
        return Err(NotYet(format!("the shell in {address} is busy: its profile runs still, or something of the user's")).into());
    };
    match h.under(pid) {
        None => bail!("what runs under the shell in {address} isn't known"),
        Some(all) => match all.first() {
            None => Ok((pid, screen)),
            Some(one) => bail!("a program the shell in {address} started is still there ({one})"),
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
        return Err(NotYet(format!("the shell in {address} is a new one")).into());
    }
    if now.1 != first.1 {
        return Err(NotYet(format!("somebody types in {address}, or something is written there")).into());
    }
    Ok(typing)
}

fn in_its_shell(h: &dyn Terminals, t: &Value, address: &str, line: &str) -> Result<()> {
    let (mut t, mut waited) = (t.clone(), 0);
    let typing = loop {
        match at_rest(h, &t, address) {
            Err(e) if e.is::<NotYet>() && waited < READY_MS => {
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

    fn prompt(&self, address: &str, pid: u64) -> Result<Option<String>> {
        if !reads_a_line(pid)? {
            return Ok(None);
        }
        let out = hc::screen(address)?;
        if out.code != 0 {
            bail!("what {address} shows can't be read: {}", out.stderr.trim());
        }
        Ok(Some(out.stdout))
    }

    fn held(&self, address: &str) -> bool {
        crate::daemon::brains::held(address)
    }

    fn typing(&self, address: &str) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(hc::typing_within(address, hc::HISTORY_ENDS)?))
    }

    fn type_line(&self, address: &str, line: &str) -> Result<()> {
        // What was typed there before may be half a command, or a quote that is still open: it is dropped, not run.
        for args in [vec!["keys", address, "ctrl+c"], vec!["send", "--", address, line]] {
            let out = hc::run(&args)?;
            if out.code != 0 {
                bail!("hc {}: {}{}", args[0], out.stderr.trim(), out.stdout.trim());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn make(&self) -> Result<String> {
        (self.make)()
    }

    fn sleep(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Whether the shell `pid` reads a line in its terminal, or a key: the line
/// editors of zsh, bash and fish take the terminal out of its line mode for
/// that, and give it back before anything runs. (A plain `sh` has no such
/// editor, and is never seen to be at its prompt.)
fn reads_a_line(pid: u64) -> Result<bool> {
    let out = std::process::Command::new("/bin/ps").args(["-o", "tty=", "-p", &pid.to_string()]).output()?;
    let tty = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !tty.starts_with("tty") || !tty.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("the shell's own terminal isn't known");
    }
    // (Only looked at: it is not to become this program's own.)
    let file = File::options().read(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(Path::new("/dev").join(&tty)).with_context(|| format!("/dev/{tty}"))?;
    Ok(!line_mode(&file)?)
}

fn line_mode(tty: &File) -> Result<bool> {
    let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: the file is open, and what it is asked for is written before it is read.
    if unsafe { libc::tcgetattr(tty.as_raw_fd(), mode.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("the shell's terminal doesn't say its mode");
    }
    Ok(unsafe { mode.assume_init() }.c_lflag & libc::ICANON != 0)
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
    }

    pub(crate) fn fake(looks: Vec<Lookup>) -> Fake {
        Fake { looks: RefCell::new(looks), under: Some(vec![]), held: Cell::new(false), prompts: RefCell::new(vec![Some("% ")]), did: RefCell::default(), after: Lookup::Found(term(&BARE, &CLAUDE, 100, Value::Null)) }
    }

    impl Terminals for Fake {
        fn get(&self, _: &str) -> Lookup {
            let mut l = self.looks.borrow_mut();
            if l.len() > 1 { l.remove(0) } else { l[0].clone() }
        }
        fn under(&self, _: u64) -> Option<Vec<String>> {
            self.under.clone()
        }
        fn prompt(&self, _: &str, _: u64) -> Result<Option<String>> {
            let mut p = self.prompts.borrow_mut();
            Ok(if p.len() > 1 { p.remove(0) } else { p[0] }.map(String::from))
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
            Ok(())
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
        // Somebody types a line, a key at every look.
        let typed: Vec<String> = (0..40).map(|n| format!("% {}", "x".repeat(n))).collect();
        let types = fake(vec![found(shell())]);
        *types.prompts.borrow_mut() = typed.iter().map(|s| Some(&*s.clone().leak())).collect();
        assert!(said(&types).contains("somebody types"));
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
        assert!(line_mode(&b).unwrap(), "as a program finds it");
        let set = |icanon: bool| unsafe {
            let mut m = std::mem::MaybeUninit::<libc::termios>::uninit();
            assert_eq!(libc::tcgetattr(b.as_raw_fd(), m.as_mut_ptr()), 0);
            let mut m = m.assume_init();
            m.c_lflag = if icanon { m.c_lflag | libc::ICANON } else { m.c_lflag & !libc::ICANON };
            assert_eq!(libc::tcsetattr(b.as_raw_fd(), libc::TCSANOW, &m), 0);
        };
        set(false);
        assert!(!line_mode(&b).unwrap(), "at a prompt");
        set(true);
        assert!(line_mode(&b).unwrap());
        // What is no terminal, or can't be found, says neither.
        assert!(line_mode(&File::open("/dev/null").unwrap()).is_err() && reads_a_line(u32::MAX.into()).is_err());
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
