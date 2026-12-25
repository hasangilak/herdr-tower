//! What stands in a brain's terminal. Live is not enough: Herdr keeps a
//! terminal whose program was lost (a restart of the Mac), with a login shell
//! in it, under the same name and address. What is typed there is run.
//!
//! How a brain that is only starting is told from such a shell: both have the
//! terminal's own shell in the foreground, and neither reports a status. But
//! a brain is started by a command given to that shell (`zsh -lic 'exec "$@"'
//! zsh claude …`), and the shell Herdr leaves has none (`zsh -l`).

use serde_json::Value;

use crate::hc;

/// The programs that are an agent, or start one.
const AGENTS: [&str; 3] = ["claude", "codex", "cca"];
/// The programs that run another one, named among their words.
const RUNS_ANOTHER: [&str; 11] = ["env", "sh", "bash", "zsh", "fish", "dash", "node", "nice", "nohup", "caffeinate", "sandbox-exec"];
/// How far into a command line its program is looked for (past a shell, `env` and its settings).
const PROGRAM_WITHIN: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inside {
    /// Its agent runs, and says how it stands: what is typed reaches it.
    Agent,
    /// Its agent is on its way up, or hasn't said yet how it stands.
    Starting,
    /// Only a shell at its prompt.
    Shell,
    /// Another program, that the user runs there.
    Other(String),
    /// Its program ended, and the terminal with it.
    Ended,
    /// This look doesn't say (a row of `hc ls` has no foreground).
    Unknown,
}

impl Inside {
    /// Something can be typed for the brain.
    pub fn runs(&self) -> bool {
        *self == Inside::Agent
    }

    /// No brain is there, nor on its way (None: not known).
    pub fn absent(&self) -> Option<bool> {
        match self {
            Inside::Shell | Inside::Other(_) | Inside::Ended => Some(true),
            Inside::Agent | Inside::Starting => Some(false),
            Inside::Unknown => None,
        }
    }
}

fn words(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word).trim_start_matches('-')
}

/// A command line that is an agent, or starts one: `claude …`, `env X=1 claude …`,
/// `bash /x/cca work …`, `zsh -lic 'exec "$@"' zsh claude …`.
/// (Not `less x/claude`: only what runs another program has it among its words.)
fn starts_agent(argv: &[&str]) -> bool {
    let Some(first) = argv.first().map(|w| base(w)) else { return false };
    AGENTS.contains(&first) || RUNS_ANOTHER.contains(&first) && argv.iter().take(PROGRAM_WITHIN).any(|w| AGENTS.contains(&base(w)))
}

/// What stands in the terminal `t` (`hc get`).
pub fn inside(t: &Value) -> Inside {
    if t["state"].as_str().is_some_and(|s| s != "live") {
        return Inside::Ended;
    }
    // First: a shell is one whatever status is left from before.
    if crate::reopen::kept_shell(t) {
        return Inside::Shell;
    }
    if hc::status_word(t).is_some_and(|w| !w.is_empty()) {
        return Inside::Agent;
    }
    let fg = words(&t["foreground"]["argv"]);
    let Some(program) = fg.first().map(|p| base(p)) else { return Inside::Unknown };
    match program {
        // (Whether it says so at its prompt isn't known: it is written to, as before.)
        "codex" => Inside::Agent,
        // What its shell's profile runs before the agent is there counts too.
        _ if starts_agent(&fg) || starts_agent(&words(&t["argv"])) => Inside::Starting,
        _ => Inside::Other(program.to_string()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// `hc get` as measured on 24 December 2026, with made-up terminals.
    pub(crate) fn term(own: &[&str], fg: &[&str], fg_pid: u64, status: Value) -> Value {
        json!({ "address": "t1", "name": "tower", "state": "live", "pid": 100, "argv": own, "foreground": { "argv": fg, "pid": fg_pid }, "status": status })
    }
    pub(crate) const BARE: [&str; 2] = ["/bin/zsh", "-l"];
    pub(crate) const START: [&str; 7] = ["/bin/zsh", "-lic", "exec \"$@\"", "/bin/zsh", "claude", "-n", "tower"];
    pub(crate) const CLAUDE: [&str; 3] = ["claude", "-n", "tower"];

    pub(crate) fn shell() -> Value {
        term(&BARE, &BARE, 100, Value::Null)
    }
    pub(crate) fn starting() -> Value {
        term(&START, &START, 100, Value::Null)
    }
    pub(crate) fn brain(status: &str) -> Value {
        term(&START, &CLAUDE, 100, json!({ "app": "claude-code", "state": status }))
    }

    #[test]
    fn a_program_that_only_reads_an_agents_file_is_the_users() {
        assert_eq!(inside(&term(&BARE, &["less", "notes/claude"], 140, Value::Null)), Inside::Other("less".into()));
        for starts in [&["claude", "-n", "tower"][..], &["env", "X=1", "/x/claude"], &["/bin/bash", "/x/cca", "work"], &["node", "/x/claude"]] {
            assert_eq!(inside(&term(&BARE, starts, 140, Value::Null)), Inside::Starting, "{starts:?}");
        }
    }

    #[test]
    fn a_brain_that_only_starts_is_no_shell() {
        // The same process, the same program, no status: the command makes the difference.
        assert_eq!(inside(&shell()), Inside::Shell);
        assert_eq!(inside(&starting()), Inside::Starting);
        assert!(!crate::reopen::kept_shell(&starting()), "no session is resumed over one that starts, either");
        // Then its agent is there, and says nothing yet.
        assert_eq!(inside(&term(&START, &CLAUDE, 100, Value::Null)), Inside::Starting);
        // What the shell's profile runs meanwhile is no program of the user's.
        assert_eq!(inside(&term(&START, &["node", "-v"], 140, Value::Null)), Inside::Starting);
        // Through an account, and typed into the kept shell.
        assert_eq!(inside(&term(&BARE, &["bash", "/x/bin/cca", "work", "-n", "tower"], 100, Value::Null)), Inside::Starting);
        assert_eq!(inside(&term(&BARE, &["env", "-u", "CLAUDECODE", "A=1", "claude"], 100, Value::Null)), Inside::Starting);
    }

    #[test]
    fn a_brain_runs_once_it_says_how_it_stands() {
        for s in ["idle", "working", "done", "blocked", "error"] {
            assert_eq!(inside(&brain(s)), Inside::Agent, "{s}");
        }
        // Typed into the kept shell by hand: a process of its own there.
        assert_eq!(inside(&term(&BARE, &CLAUDE, 140, json!({ "state": "idle" }))), Inside::Agent);
        assert_eq!(inside(&term(&["/bin/zsh", "-lic", "x", "zsh", "codex"], &["codex"], 100, Value::Null)), Inside::Agent, "as before");
    }

    #[test]
    fn a_shell_is_one_whatever_it_is_called_or_said_before() {
        for bare in [&["-zsh"][..], &["/bin/bash", "-l"], &["/bin/zsh", "-li"], &["/opt/homebrew/bin/fish", "--login"], &["sh"]] {
            assert_eq!(inside(&term(&BARE, bare, 100, Value::Null)), Inside::Shell, "{bare:?}");
        }
        assert_eq!(inside(&term(&BARE, &BARE, 100, json!({ "state": "idle" }))), Inside::Shell, "a status left from before");
    }

    #[test]
    fn a_program_of_the_users_is_neither() {
        assert_eq!(inside(&term(&BARE, &["vim", "notes.md"], 140, Value::Null)), Inside::Other("vim".into()));
        // A shell of their own in that one, and a script.
        assert_eq!(inside(&term(&BARE, &["bash"], 140, Value::Null)), Inside::Other("bash".into()));
        assert_eq!(inside(&term(&BARE, &["bash", "deploy.sh"], 100, Value::Null)), Inside::Other("bash".into()));
    }

    #[test]
    fn a_look_that_says_too_little_says_so() {
        assert_eq!(inside(&json!({ "address": "t1", "state": "live" })), Inside::Unknown);
        assert_eq!(inside(&json!({ "address": "t1", "state": "live", "status": "idle" })), Inside::Agent, "a row with a status");
        assert_eq!(inside(&json!({ "state": "finished", "status": "idle" })), Inside::Ended);
        let said: Vec<Option<bool>> = [Inside::Shell, Inside::Other("x".into()), Inside::Ended, Inside::Agent, Inside::Starting, Inside::Unknown].iter().map(Inside::absent).collect();
        assert_eq!(said, [Some(true), Some(true), Some(true), Some(false), Some(false), None]);
    }
}
