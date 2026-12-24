//! Starting a brain's program: in a new terminal, or in its own one where
//! Herdr left only a shell (`inside::Inside::Shell`). In its own it keeps its
//! address, its tab and what waits for it.
//!
//! Never twice: whoever starts one holds its name (`alone`), and looks again
//! then. Never over what the user runs there: another program, one they
//! stopped (ctrl+z leaves a shell that looks as if nothing ran), or one the
//! tower is moving to another account.

use std::fs::File;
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
/// How long the shell has to start the program it was given.
const TAKES_MS: u64 = 15_000;

/// What starting asks of Herdr, so tests have their own.
pub trait Terminals {
    fn get(&self, terminal: &str) -> Lookup;
    /// What runs, or is stopped, under the process `pid` (None: not known).
    fn under(&self, pid: u64) -> Option<Vec<String>>;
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
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() >= until => bail!("{name} is being started already"),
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

/// The shell in `t` has nothing under it, and nobody is at it. Its process.
pub fn free(h: &dyn Terminals, t: &Value, address: &str) -> Result<u64> {
    if inside(t) != Inside::Shell {
        bail!("something else runs in its terminal ({address}) now");
    }
    if h.held(address) {
        bail!("the tower is moving or restarting what runs in {address}");
    }
    let pid = t["pid"].as_u64().filter(|p| *p > 0).context("Herdr doesn't say which process its shell is")?;
    match h.under(pid) {
        None => bail!("what runs under the shell in {address} isn't known"),
        Some(all) => match all.first() {
            None => Ok(pid),
            Some(one) => bail!("a program the shell in {address} started is still there ({one})"),
        },
    }
}

fn in_its_shell(h: &dyn Terminals, t: &Value, address: &str, line: &str) -> Result<()> {
    // Twice: a shell just come up runs its profile, and one the tower ended a program for is about to be used.
    let first = free(h, t, address)?;
    h.sleep(LOOK_AGAIN_MS);
    // (Whoever is at it first may take a while: looked at once nobody is.)
    let typing = h.typing(address)?;
    let Lookup::Found(t) = h.get(address) else { bail!("its terminal ({address}) is gone") };
    if free(h, &t, address)? != first {
        bail!("the shell in {address} is a new one: at the next look");
    }
    h.type_line(address, line)?;
    drop(typing);
    let mut waited = 0;
    loop {
        match h.get(address) {
            Lookup::Found(t) => match inside(&t) {
                Inside::Agent | Inside::Starting => return Ok(()),
                Inside::Ended => bail!("its terminal ({address}) ended as it started"),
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
        pub(crate) did: RefCell<Vec<String>>,
        /// What stands there once a line was typed.
        after: Lookup,
    }

    pub(crate) fn fake(looks: Vec<Lookup>) -> Fake {
        Fake { looks: RefCell::new(looks), under: Some(vec![]), held: Cell::new(false), did: RefCell::default(), after: Lookup::Found(term(&BARE, &CLAUDE, 100, Value::Null)) }
    }

    impl Terminals for Fake {
        fn get(&self, _: &str) -> Lookup {
            let mut l = self.looks.borrow_mut();
            if l.len() > 1 { l.remove(0) } else { l[0].clone() }
        }
        fn under(&self, _: u64) -> Option<Vec<String>> {
            self.under.clone()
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
        // Another shell by then.
        let mut other = shell();
        (other["pid"], other["foreground"]["pid"]) = (200.into(), 200.into());
        no(fake(vec![found(shell()), found(other)]), "a new one");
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
        assert!(go(&f).contains("didn't start it"));
        assert_eq!(f.did.borrow().len(), 1, "typed once, not again and again");
        let f = Fake { after: Lookup::Gone, ..fake(vec![found(shell())]) };
        assert!(go(&f).contains("ended as it started"));
    }

    #[test]
    fn one_at_a_time_starts_a_brain() {
        let dir = crate::config::tests_own("brain-starts-test").unwrap();
        let short = Duration::from_millis(120);
        let first = alone_in(&dir, "tower", short).unwrap();
        assert!(alone_in(&dir, "tower", short).is_err_and(|e| e.to_string().contains("being started already")));
        assert!(alone_in(&dir, "tower-shop", short).is_ok(), "another brain has its own");
        drop(first);
        assert!(alone_in(&dir, "tower", short).is_ok());
    }
}
