//! Claude Code updates, read for what the tower reads (`tower claude-code`,
//! and the daemon's watch: `daemon::claude_code`).
//!
//! The tower reads Claude Code from the outside: its hooks' payloads, its
//! dialogs on screen, its usage-limit messages, its transcripts, the flags
//! it is launched with. A Claude Code update can change any of them, and
//! nothing tells the tower; it just stops reading them right. So when the
//! newest installed version changes, the tower looks at what changed and
//! tells the user which of the changes touch what it reads.
//!
//! - **What it reads** (`TOUCH`): a table of touch points, each a surface
//!   (a dialog's footer, the usage-limit wording, a hook's fields…), the
//!   file that reads it, and the strings that file matches, as they are
//!   written in the code. Words about a surface that are too common to
//!   tell anything in a binary (`words`: "status line", "account") count
//!   in the changelog only.
//! - **Two sources.** The changelog (`CHANGELOG_URL`, fetched with a plain
//!   GET: nothing of the user's goes with it), its sections between the
//!   last version handled and the new one; and the installed binaries' own
//!   text (`text_of`: its printable runs, as `strings` has them), because
//!   some changes never reach the changelog, and the changelog lags.
//! - **Matching** (`hits`) is case-insensitive, on word boundaries. In the
//!   binaries' text only prose counts (`piece`: at least three words), and
//!   a piece is new only when its words around the match (`context`) are
//!   nowhere in the older binary's text, as they are written: a footer
//!   that went from "Esc to cancel" to "esc to cancel" is a change.
//! - **The card** (`card`): one per new version, only when something
//!   matches: "Claude Code <version>: N changes may touch the tower", each
//!   change with the surface and file it touches. "Look into it" spins a
//!   finding into the tower's own repo (`finding_of`, `crate::findings`):
//!   a bug space checks each change against the code and opens a PR.
//!   "Dismiss" does nothing. The watch itself never asks a model anything.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// ---- what the tower reads ----

/// One thing of Claude Code's the tower reads (or does itself).
#[derive(Debug)]
pub struct Touch {
    /// What it is, in a few words.
    pub surface: &'static str,
    /// The file that reads it.
    pub file: &'static str,
    /// What that file matches, as it is written there (`reads`), else what
    /// Claude Code would say when it does it too: looked for in the
    /// changelog, and (`binary`) in the binaries' text.
    pub patterns: &'static [&'static str],
    /// Wording about it, looked for in the changelog only: too common in a
    /// binary's text to tell anything there.
    pub words: &'static [&'static str],
    /// The file matches `patterns` as they are (each is in it). False: the
    /// tower does this itself, and Claude Code doing it too would change
    /// what the tower should do.
    pub reads: bool,
    /// Its patterns are text Claude Code shows or writes (a dialog, a
    /// message, a tool's result), looked for in the binaries' text too. Not
    /// names (hook events, fields, flags): a binary mentions those in prose
    /// about everything, and a change to one is in the changelog.
    pub binary: bool,
    /// How much a change to it can break (higher first on the card).
    pub weight: u8,
}

/// Every touch point. Patterns are the strings the files match, cut to
/// what is the same in either apostrophe ("ve hit your": a curly one
/// splits a binary's text in two).
pub const TOUCH: &[Touch] = &[
    Touch {
        surface: "dialog footers",
        file: "src/questions.rs",
        patterns: &[
            "Enter to select",
            "Esc to cancel",
            "Press enter to confirm",
            "ctrl+g to edit",
            "Type something",
            "Review your answers",
            "Ready to submit your answers?",
            "not answered all questions",
            "nswered Claude's questions",
        ],
        words: &["footer", "key hint", "keyboard hint", "multiple-choice", "AskUserQuestion"],
        reads: true,
        binary: true,
        weight: 5,
    },
    Touch {
        surface: "question dialog",
        file: "src/questions/dialog.rs",
        patterns: &["Submit answers", "Type something else", " more option", " more line"],
        words: &["AskUserQuestion", "question dialog"],
        reads: true,
        binary: true,
        weight: 5,
    },
    Touch {
        surface: "new or changed dialogs",
        file: "src/questions.rs",
        patterns: &[],
        words: &["dialog", "confirmation prompt", "new prompt", "asks before", "now asks"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "permission prompts",
        file: "src/questions.rs",
        patterns: &[
            "Do you want to",
            "Would you like to proceed?",
            "Claude requested permissions to",
            "which is a sensitive file",
            "This will modify",
            "This command requires approval",
            "will automatically block this request",
            "dangerous rm operation",
            "rule out a dangerous",
            "the shell may read this command differently",
            "operation not ruled out",
        ],
        words: &["permission prompt", "permission dialog", "approval prompt", "plan approval", "sensitive file"],
        reads: true,
        binary: true,
        weight: 5,
    },
    Touch {
        surface: "answers on screen",
        file: "src/questions.rs",
        patterns: &[
            "User answered Claude's questions",
            "approved claude's plan",
            "rejected claude's plan",
            "interrupted by user",
            "t want to proceed",
        ],
        words: &["user rejected", "rejected the plan", "approved the plan"],
        reads: true,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "usage-limit wording",
        file: "src/failover.rs",
        patterns: &[
            "usage limit reached",
            "ve hit your",
            "you have hit your",
            "ve reached your",
            "you have reached your",
            "out of usage",
            "out of extra usage",
            "limit reached",
        ],
        words: &[
            "usage limit",
            "rate limit",
            "limit reset",
            "resets",
            "extra usage",
            "usage credits",
            "weekly limit",
            "5-hour limit",
            "session limit",
            "spend limit",
            "/rate-limit-options",
            "/extra-usage",
            "/usage",
        ],
        reads: true,
        binary: true,
        weight: 5,
    },
    Touch {
        surface: "auto-continue at a limit",
        file: "src/daemon/failover.rs",
        patterns: &["limit reset", "continue automatically", "when the limit resets", "automatic continue"],
        words: &[
            "auto-continue",
            "automatically continue",
            "continues automatically",
            "keep working",
            "wait for the reset",
            "waits for the reset",
        ],
        reads: false,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "login and account screens",
        file: "src/daemon/asks.rs",
        patterns: &["login reached its time limit", "please run /login", "oauth token"],
        words: &[
            "/login",
            "/logout",
            "login",
            "sign-in",
            "logged out",
            "log in again",
            "sign in again",
            "another account",
            "signed-in account",
            "switch accounts",
        ],
        reads: true,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "hook events",
        file: "src/install.rs",
        patterns: &["SessionStart", "UserPromptSubmit", "PermissionRequest", "StopFailure", "SessionEnd", "PreToolUse"],
        words: &["stop hook", "notification hook", "hook event"],
        reads: true,
        binary: false,
        weight: 4,
    },
    Touch {
        surface: "hook payload fields",
        file: "src/hooks.rs",
        patterns: &[
            "hook_event_name",
            "transcript_path",
            "last_assistant_message",
            "error_details",
            "error_message",
            "tool_input",
            "tool_name",
            "rate_limit",
            "authentication_failed",
            "billing_error",
            "invalid_request",
            "server_error",
            "max_output_tokens",
        ],
        words: &["hook input", "hook payload"],
        reads: true,
        binary: false,
        weight: 4,
    },
    Touch {
        surface: "launch flags (sessions)",
        file: "src/accounts.rs",
        patterns: &["--advisor", "CLAUDE_CODE_ENABLE_TODO_TOOLS"],
        words: &["advisor", "--name", "session name", "todo tools"],
        reads: true,
        binary: false,
        weight: 4,
    },
    Touch {
        surface: "launch flags (towers)",
        file: "src/brains.rs",
        patterns: &["--model", "--effort"],
        words: &["effort level", "default model", "model picker"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "resume after an account move",
        file: "src/failover.rs",
        patterns: &["--resume"],
        words: &["another organization", "resumed under", "resume under", "resuming under"],
        reads: true,
        binary: false,
        weight: 4,
    },
    Touch {
        surface: "flags kept on resume",
        file: "src/reopen.rs",
        patterns: &["--permission-mode", "--add-dir", "--settings", "--dangerously-skip-permissions"],
        words: &["permission mode", "bypass permissions"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "restarting on an update",
        file: "src/restart.rs",
        patterns: &["Update installed", "Current effort level: ", "Ultracode on", "Successfully updated from", "Successfully downgraded from", "Session resumed", "Resume full session"],
        words: &["/restart", "ultracode", "update installed", "effort level"],
        reads: true,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "headless calls",
        file: "src/ticket.rs",
        patterns: &["--output-format", "--no-session-persistence", "--strict-mcp-config", "disableAllHooks"],
        words: &["print mode", "claude -p"],
        reads: true,
        binary: false,
        weight: 2,
    },
    Touch {
        surface: "config folder and session files",
        file: "src/questions.rs",
        patterns: &["CLAUDE_CONFIG_DIR"],
        words: &["config dir", "config folder", "projects folder", "session file"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "transcript lines",
        file: "src/progress.rs",
        patterns: &[
            "isSidechain",
            "turn_duration",
            "toolUseResult",
            "isMeta",
            "TaskCreate",
            "TaskUpdate",
            "TodoWrite",
            "activeForm",
            "tool_use_id",
        ],
        words: &["transcript", "jsonl", "todo list", "task list"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "background jobs",
        file: "src/running.rs",
        patterns: &["in background with ID", "moved to the background", "Monitor started", "task-notification", "Monitor expired"],
        words: &["background task", "background shell", "background command", "run_in_background", "monitor tool", "/tasks"],
        reads: true,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "work still running at a turn's end",
        file: "src/hc.rs",
        patterns: &[],
        words: &["shells still running", "tasks still running", "still running in the background"],
        reads: true,
        binary: false,
        weight: 3,
    },
    Touch {
        surface: "sleep and wait loops",
        file: "src/running.rs",
        patterns: &["sleep command", "polling loop"],
        words: &["sleep", "wait loop", "polling", "long-running command"],
        reads: false,
        binary: true,
        weight: 2,
    },
    Touch {
        surface: "the /btw panel",
        file: "src/daemon/progress.rs",
        patterns: &["/btw", "Esc to close", "Esc to dismiss", "waiting for your answer", "earlier /btw"],
        words: &["side question", "side chat"],
        reads: true,
        binary: true,
        weight: 3,
    },
    Touch {
        surface: "Claude Code's own prompts",
        file: "src/daemon/typed.rs",
        patterns: &["<task-notification>", "<agent-message ", "pasted_content"],
        words: &["task notification", "pasted text"],
        reads: true,
        binary: true,
        weight: 3,
    },
    Touch {
        surface: "status line rate_limits",
        file: "the claude-accounts mod's usage-tap (outside this repo)",
        patterns: &["rate_limits", "used_percentage", "resets_at", "five_hour", "seven_day"],
        words: &["status line", "statusline"],
        reads: true,
        binary: true,
        weight: 4,
    },
    Touch {
        surface: "the plan's usage kept in .claude.json",
        file: "src/failover.rs",
        patterns: &["cachedUsageUtilization", "fetchedAtMs"],
        words: &["usage credits", "limit reset", "/limit-reset"],
        reads: true,
        binary: true,
        weight: 3,
    },
];

/// Changelog lines about another surface than the Mac's terminal, where
/// the tower runs Claude Code: a `[VSCode]` tag, `Windows:`, a cloud runner.
const ELSEWHERE: &[&str] = &[
    "self-hosted runner:",
    "windows:",
    "linux:",
    "wsl:",
    "remote control:",
    "vscode:",
    "ide:",
    "jetbrains:",
    "gateway:",
    "bedrock:",
    "vertex:",
    "foundry:",
    "sdk:",
];

/// Whether a changelog line is about another surface than the Mac's terminal.
pub fn elsewhere(line: &str) -> bool {
    let l = line.trim_start().to_ascii_lowercase();
    l.starts_with('[') || ELSEWHERE.iter().any(|p| l.starts_with(p))
}

/// The touch points looked for in a binary's text (`Touch::binary`) by
/// index, their lower-case patterns each once (with the touch points that
/// have it), for one pass of each over the text.
fn binary_patterns() -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = vec![];
    for (i, t) in TOUCH.iter().enumerate().filter(|(_, t)| t.binary) {
        for p in t.patterns {
            let p = p.to_ascii_lowercase();
            match out.iter_mut().find(|(q, _)| *q == p) {
                Some((_, ts)) => ts.push(i),
                None => out.push((p, vec![i])),
            }
        }
    }
    out
}

// ---- matching ----

/// A byte that goes on a word (`dash`: a flag's dashes too).
fn word_byte(b: u8, dash: bool) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || (dash && b == b'-')
}

/// What a changelog word may end in and still be that word.
const SUFFIXES: &[&str] = &["", "s", "es", "ed", "d", "ing"];

/// Whether `pattern` (lower case) at `i` in `text` (`lower`: the same, in
/// lower case) is a match of its own: it begins a word (or a word of its
/// own begins there: "modeEsc"), and, for a single token (a flag, a field,
/// an event) and anywhere in the changelog, it ends one too (`changelog`:
/// a plural or past ending may follow). A phrase in a binary's text may
/// run into the next string with nothing between them ("esc to
/// cancelnot_yet"): only where it begins counts there.
fn at_word(text: &[u8], lower: &[u8], pattern: &str, i: usize, changelog: bool) -> bool {
    let p = pattern.as_bytes();
    let dash = pattern.starts_with("--");
    if word_byte(p[0], false) && i > 0 {
        let (prev, first) = (text[i - 1], text[i]);
        let camel = prev.is_ascii_lowercase() && first.is_ascii_uppercase();
        if word_byte(prev, dash) && !camel {
            return false;
        }
    }
    let ends_word = word_byte(p[p.len() - 1], false);
    if !ends_word || (!changelog && pattern.contains(' ')) {
        return true;
    }
    let j = i + p.len();
    let ends_at = |k: usize| -> bool {
        k >= text.len() || !word_byte(text[k], dash) || (text[k].is_ascii_uppercase() && text[k - 1].is_ascii_lowercase())
    };
    if !changelog {
        return ends_at(j);
    }
    let last_letter = p[p.len() - 1].is_ascii_alphabetic();
    SUFFIXES.iter().filter(|s| s.is_empty() || last_letter).any(|s| lower[j..].starts_with(s.as_bytes()) && ends_at(j + s.len()))
}

/// The touch points a changelog line touches.
pub fn changelog_hits(line: &str) -> Vec<usize> {
    let lower = line.to_ascii_lowercase();
    let (text, low) = (line.as_bytes(), lower.as_bytes());
    let found = |pattern: &str| {
        let p = pattern.to_ascii_lowercase();
        lower.match_indices(&p).any(|(i, _)| at_word(text, low, &p, i, true))
    };
    TOUCH.iter().enumerate().filter(|(_, t)| t.patterns.iter().chain(t.words).any(|p| found(p))).map(|(i, _)| i).collect()
}

// ---- the changelog ----

/// Where Claude Code's changelog is read: its raw markdown, newest first,
/// a `## <version>` heading per release.
pub const CHANGELOG_URL: &str = "https://raw.githubusercontent.com/anthropics/claude-code/main/CHANGELOG.md";

/// A Claude Code version (`2.1.353`), compared number by number.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(Vec<u64>);

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches('v');
        let parts: Option<Vec<u64>> = s.split('.').map(|p| p.parse().ok()).collect();
        parts.filter(|p| p.len() >= 2).map(Version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.0.iter().map(u64::to_string).collect();
        write!(f, "{}", parts.join("."))
    }
}

/// The changelog's sections: each version and its lines (a bullet with
/// what continues it on the lines below), as they come (newest first).
pub fn sections(md: &str) -> Vec<(Version, Vec<String>)> {
    let mut out: Vec<(Version, Vec<String>)> = vec![];
    let mut in_one = false;
    for line in md.lines() {
        if let Some(head) = line.strip_prefix("## ") {
            let v = head.split_whitespace().next().and_then(Version::parse);
            in_one = v.is_some();
            if let Some(v) = v {
                out.push((v, vec![]));
            }
            continue;
        }
        if line.starts_with('#') {
            in_one = false;
            continue;
        }
        let Some((_, lines)) = out.last_mut().filter(|_| in_one) else { continue };
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            Some(item) => lines.push(item.trim().to_string()),
            None => match lines.last_mut() {
                Some(last) => {
                    last.push(' ');
                    last.push_str(t);
                }
                None => lines.push(t.to_string()),
            },
        }
    }
    out
}

/// The sections after `after` (None: from the first) up to `upto`, oldest first.
pub fn between(all: &[(Version, Vec<String>)], after: Option<&Version>, upto: &Version) -> Vec<(Version, Vec<String>)> {
    let mut out: Vec<(Version, Vec<String>)> = all.iter().filter(|(v, _)| after.is_none_or(|a| v > a) && v <= upto).cloned().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The changelog, fetched now: a plain GET with curl's own user agent and
/// none of the user's settings (`-q`: no `~/.curlrc`), no token, no cookie.
pub fn fetch_changelog() -> Result<String> {
    if cfg!(test) {
        bail!("tests never fetch the changelog");
    }
    let mut cmd = std::process::Command::new("/usr/bin/curl");
    cmd.args(["-q", "--silent", "--show-error", "--fail", "--location", "--max-time", "30", CHANGELOG_URL]);
    let out = crate::hc::output_within(cmd, "curl", Duration::from_secs(45))?;
    if out.code != 0 {
        bail!("the changelog couldn't be fetched: {}", out.stderr.trim().lines().next().unwrap_or("curl failed"));
    }
    if !out.stdout.lines().any(|l| l.starts_with("## ")) {
        bail!("the changelog came back without a version in it");
    }
    Ok(out.stdout)
}

// ---- the binaries' text ----

/// Where Claude Code keeps its versions: a file (or a link to one) per
/// version, named by it.
pub fn versions_dir() -> PathBuf {
    crate::config::home().join(".local/share/claude/versions")
}

/// The installed versions, oldest first, each with its binary. A version
/// written in the last `settle` is left out until it is whole (an update
/// downloads it while Claude Code runs).
pub fn installed(dir: &Path, settle: Duration) -> Vec<(Version, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<(Version, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let v = Version::parse(&e.file_name().to_string_lossy())?;
            let meta = std::fs::metadata(e.path()).ok().filter(|m| m.is_file())?;
            let fresh = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age < settle);
            (!fresh).then(|| (v, e.path()))
        })
        .collect();
    out.sort();
    out
}

/// The shortest run of printable characters that counts as text.
pub const RUN: usize = 12;

/// A binary's text: its runs of printable ASCII (and tabs) of `RUN`
/// characters or more, a line each: what `tr -c '\11\12\40-\176' '\n' | grep
/// -E '.{12,}'` makes of it, read a megabyte at a time.
pub fn text_of(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = String::new();
    let mut run: Vec<u8> = Vec::with_capacity(4096);
    let mut buf = vec![0u8; 1 << 20];
    let flush = |run: &mut Vec<u8>, out: &mut String| {
        if run.len() >= RUN {
            // (Printable ASCII: always UTF-8.)
            out.push_str(std::str::from_utf8(run).unwrap_or(""));
            out.push('\n');
        }
        run.clear();
    };
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\t' || (0x20..=0x7e).contains(&b) {
                run.push(b);
            } else {
                flush(&mut run, &mut out);
            }
        }
    }
    flush(&mut run, &mut out);
    Ok(out)
}

/// A piece is cut this far either side of its match at most.
const PIECE: usize = 120;
/// A match counts when the words next to it are prose: this many plain
/// words at least (`plain_words`), not a name in the code nor code that
/// happens to have spaces.
const PROSE_WORDS: usize = 3;

/// The words of `context` that are words: letters only, once the marks
/// around them are left out (`/btw`, "proceed?", "(deletes").
fn plain_words(context: &str) -> usize {
    context
        .split(' ')
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '(' | ')' | '"' | '/' | '\'')))
        .filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphabetic() || c == '-' || c == '\''))
        .count()
}
/// The words either side of a match its context takes.
const CONTEXT_WORDS: usize = 3;

/// Where one string seems to end and the next begin in a binary's text
/// (between `b[k - 1]` and `b[k]`): a quote or a tab, or a capital right
/// after a small letter, a digit or the end of a sentence with no space
/// between them (strings a bundle keeps one after the other).
fn joint(b: &[u8], k: usize) -> bool {
    let (x, y) = (b[k - 1], b[k]);
    let quote = |c: u8| matches!(c, b'"' | b'\'' | b'`' | b'\t');
    quote(x)
        || quote(y)
        || (y.is_ascii_uppercase()
            && (x.is_ascii_lowercase() || x.is_ascii_digit() || matches!(x, b'.' | b'!' | b'?' | b')' | b']' | b':' | b';')))
}

/// The matches in one string of a binary's text (its `piece`): the words
/// next to each (its context: whole words only, within the piece), and the
/// touch points each touches.
#[derive(Debug, Clone, Default, PartialEq)]
struct Piece {
    contexts: BTreeMap<String, BTreeSet<usize>>,
}

/// The piece and context of the match at `i..j` in the line `ls..le` of `b`.
fn piece_at(b: &[u8], (ls, le): (usize, usize), (i, j): (usize, usize)) -> (usize, usize, usize, usize) {
    let mut a = i;
    while a > ls && !joint(b, a) && i - a < PIECE {
        a -= 1;
    }
    let mut e = j;
    while e < le && !joint(b, e) && e - j < PIECE {
        e += 1;
    }
    // The words next to it: only across spaces (a word glued on is the next string's).
    let mut cs = i;
    if cs > a && b[cs - 1] == b' ' {
        for _ in 0..CONTEXT_WORDS {
            let mut k = cs;
            while k > a && b[k - 1] == b' ' {
                k -= 1;
            }
            if k == a {
                break;
            }
            while k > a && b[k - 1] != b' ' {
                k -= 1;
            }
            cs = k;
        }
    }
    let mut ce = j;
    if ce < e && b[ce] == b' ' {
        for _ in 0..CONTEXT_WORDS {
            let mut k = ce;
            while k < e && b[k] == b' ' {
                k += 1;
            }
            if k == e {
                break;
            }
            while k < e && b[k] != b' ' {
                k += 1;
            }
            ce = k;
        }
    }
    (a, e, cs, ce)
}

/// Every piece of prose in `text` (a binary's) that touches the tower, by its words.
fn scan(text: &str) -> BTreeMap<String, Piece> {
    let lower = text.to_ascii_lowercase();
    let (b, low) = (text.as_bytes(), lower.as_bytes());
    let mut out: BTreeMap<String, Piece> = BTreeMap::new();
    for (p, touches) in binary_patterns() {
        for (i, _) in lower.match_indices(&p) {
            if !at_word(b, low, &p, i, false) {
                continue;
            }
            let j = i + p.len();
            let ls = text[..i].rfind('\n').map_or(0, |n| n + 1);
            let le = text[j..].find('\n').map_or(text.len(), |n| j + n);
            let (a, e, cs, ce) = piece_at(b, (ls, le), (i, j));
            let piece = text[a..e].trim_matches(|c: char| c == ' ' || c == '"' || c == '\'' || c == '`');
            let context = text[cs..ce].trim().to_string();
            if plain_words(&context) < PROSE_WORDS {
                continue;
            }
            out.entry(piece.to_string()).or_default().contexts.entry(context).or_default().extend(touches.iter().copied());
        }
    }
    out
}

/// The prose in `new`'s text (a binary's) that touches the tower and that
/// `old`'s text hasn't: a piece `old` has is no change, nor a match whose
/// words next to it are in `old` as they are written (case and all). One
/// change per context, touching what its new matches touch.
pub fn binary_changes(old: &str, new: &str, version: &str) -> Vec<Change> {
    let mut by_context: BTreeMap<String, (String, BTreeSet<usize>)> = BTreeMap::new();
    for (piece, p) in scan(new) {
        let fresh: Vec<(&String, &BTreeSet<usize>)> = p.contexts.iter().filter(|(c, _)| !old.contains(c.as_str())).collect();
        let Some((key, _)) = fresh.first() else { continue };
        let e = by_context.entry((*key).clone()).or_insert_with(|| (piece.clone(), BTreeSet::new()));
        if piece.len() < e.0.len() {
            e.0 = piece.clone();
        }
        for (_, t) in fresh {
            e.1.extend(t.iter().copied());
        }
    }
    by_context
        .into_iter()
        .map(|(context, (piece, touches))| {
            Change::of("binary", version, &shown(&piece, &context), &touches.into_iter().collect::<Vec<_>>())
        })
        .collect()
}

/// A piece as the card shows it: about `SHOWN` characters around its context.
fn shown(piece: &str, context: &str) -> String {
    const SHOWN: usize = 200;
    if piece.len() <= SHOWN {
        return piece.to_string();
    }
    let at = piece.find(context).unwrap_or(0);
    let room = SHOWN.saturating_sub(context.len()) / 2;
    let (mut a, mut e) = (at.saturating_sub(room), (at + context.len() + room).min(piece.len()));
    while a > 0 && !piece.is_char_boundary(a) {
        a -= 1;
    }
    while e < piece.len() && !piece.is_char_boundary(e) {
        e += 1;
    }
    format!("{}{}{}", if a > 0 { "…" } else { "" }, &piece[a..e], if e < piece.len() { "…" } else { "" })
}

// ---- what changed ----

/// One change that may touch the tower.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    /// `changelog` (a line of it) or `binary` (text new in a binary).
    pub source: String,
    /// The changelog's section, or the binary it is new in.
    pub version: String,
    pub text: String,
    /// The touch points it touches: their surfaces and files.
    pub surfaces: Vec<String>,
    pub files: Vec<String>,
    /// The highest of theirs (`Touch::weight`).
    pub weight: u8,
}

/// What a changelog line that says "(breaking)" adds to its weight: first
/// on the card, whatever it touches.
const BREAKING: u8 = 3;

impl Change {
    fn of(source: &str, version: &str, text: &str, touches: &[usize]) -> Change {
        let mut c = Change { source: source.into(), version: version.into(), text: text.into(), ..Default::default() };
        for &i in touches {
            let t = &TOUCH[i];
            if !c.surfaces.iter().any(|s| s == t.surface) {
                c.surfaces.push(t.surface.into());
            }
            if !c.files.iter().any(|f| f == t.file) {
                c.files.push(t.file.into());
            }
            c.weight = c.weight.max(t.weight);
        }
        if source == "changelog" && text.to_ascii_lowercase().contains("(breaking)") {
            c.weight += BREAKING;
        }
        c
    }

    /// The line a list shows: where it is from, what it says, what it touches.
    pub fn line(&self, n: usize) -> String {
        let text = clip(&self.text, 240);
        let what = if self.source == "binary" {
            format!("{} (binary text): \"{text}\"", self.version)
        } else {
            format!("{} (changelog): {text}", self.version)
        };
        let touches: Vec<String> = self
            .surfaces
            .iter()
            .map(|s| match TOUCH.iter().find(|t| t.surface == s) {
                Some(t) if t.reads => format!("{s} ({})", t.file),
                Some(t) => format!("{s} (the tower does it itself: {})", t.file),
                None => s.clone(),
            })
            .collect();
        format!("{n}. {what}\n   touches: {}", touches.join("; "))
    }
}

/// What changed between two versions that may touch the tower.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    /// From after this version (empty: from the first)…
    pub since: String,
    /// …up to this one.
    pub to: String,
    /// The changelog's sections read (oldest first).
    pub sections: Vec<String>,
    /// The two binaries compared (older, newer), when they were.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binaries: Option<(String, String)>,
    /// What wasn't read, or not all of it: the user is told.
    pub notes: Vec<String>,
    /// Most important first.
    pub changes: Vec<Change>,
}

impl Report {
    /// How many touch each surface, most first.
    pub fn by_surface(&self) -> Vec<(String, usize)> {
        let mut n: BTreeMap<&str, usize> = BTreeMap::new();
        for c in &self.changes {
            for s in &c.surfaces {
                *n.entry(s).or_default() += 1;
            }
        }
        let mut v: Vec<(String, usize)> = n.into_iter().map(|(s, k)| (s.to_string(), k)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    /// Where it read: the changelog's sections, the binaries compared.
    pub fn read_line(&self) -> String {
        let log = match (self.sections.first(), self.sections.last()) {
            (Some(a), Some(b)) if a == b => format!("the changelog's {a}"),
            (Some(a), Some(b)) => format!("the changelog from {a} to {b} ({} sections)", self.sections.len()),
            _ => "no changelog section".to_string(),
        };
        let bin = match &self.binaries {
            Some((a, b)) => format!("the binaries' text from {a} to {b}"),
            None => "no binary text".to_string(),
        };
        format!("Read: {log}; {bin}.")
    }

    /// The headline: "Claude Code 2.1.353: 4 changes may touch the tower".
    pub fn title(&self) -> String {
        let n = self.changes.len();
        format!("Claude Code {}: {n} change{} may touch the tower", self.to, if n == 1 { "" } else { "s" })
    }

    /// Everything, for a terminal (`tower claude-code changes`).
    pub fn text(&self) -> String {
        let mut s = format!("{}{}\n", self.title(), if self.since.is_empty() { String::new() } else { format!(" (since {})", self.since) });
        s += &format!("{}\n", self.read_line());
        for n in &self.notes {
            s += &format!("Note: {n}\n");
        }
        if !self.changes.is_empty() {
            let counts: Vec<String> = self.by_surface().iter().map(|(s, n)| format!("{s} {n}")).collect();
            s += &format!("By what they touch: {}.\n\n", counts.join(", "));
            for (i, c) in self.changes.iter().enumerate() {
                s += &c.line(i + 1);
                s.push('\n');
            }
        }
        s
    }
}

/// Most important first: by what they touch (`weight`), then the
/// changelog's before a binary's (they say what changed), newest first.
pub fn rank(changes: &mut [Change]) {
    changes.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then((a.source == "binary").cmp(&(b.source == "binary")))
            .then(Version::parse(&b.version).cmp(&Version::parse(&a.version)))
            .then(a.text.cmp(&b.text))
    });
}

/// The changelog lines of `sections` that touch the tower (not those
/// about another surface: `elsewhere`).
pub fn changelog_changes(sections: &[(Version, Vec<String>)]) -> Vec<Change> {
    let mut out = vec![];
    for (v, lines) in sections {
        for line in lines.iter().filter(|l| !elsewhere(l)) {
            let hits = changelog_hits(line);
            if !hits.is_empty() {
                out.push(Change::of("changelog", &v.to_string(), line, &hits));
            }
        }
    }
    out
}

/// The installed binary to compare `to` with, for changes since `since`:
/// `since`'s own, else the newest older one; else the oldest after it
/// (the text new in between is missed: `Some(note)`). None: none before `to`.
pub fn base_of<'a>(installed: &'a [(Version, PathBuf)], since: &Version, to: &Version) -> Option<(&'a (Version, PathBuf), Option<String>)> {
    if let Some(b) = installed.iter().rev().find(|(v, _)| v <= since && v < to) {
        return Some((b, None));
    }
    let b = installed.iter().find(|(v, _)| v > since && v < to)?;
    Some((
        b,
        Some(format!(
            "no binary of {since} or older is installed: its text is compared from {} (the oldest installed), so text new before that isn't seen",
            b.0
        )),
    ))
}

/// What may touch the tower from after `since` up to `to`: `changelog`,
/// its text (Err: why it couldn't be read); `binaries`, the older and the
/// newer binary's text when both are there.
pub fn report(
    since: Option<&Version>,
    to: &Version,
    changelog: Result<&str, String>,
    binaries: Option<(&Version, &str, &str)>,
    notes: Vec<String>,
) -> Report {
    let mut r = Report { since: since.map(Version::to_string).unwrap_or_default(), to: to.to_string(), notes, ..Default::default() };
    match changelog {
        Ok(md) => {
            let all = sections(md);
            let read = between(&all, since, to);
            r.sections = read.iter().map(|(v, _)| v.to_string()).collect();
            let top = all.iter().map(|(v, _)| v).max();
            if top.is_some_and(|t| t < to) {
                r.notes.push(format!(
                    "the changelog goes up to {} only: {to} isn't in it yet",
                    top.map(Version::to_string).unwrap_or_default()
                ));
            }
            r.changes.extend(changelog_changes(&read));
        }
        Err(why) => r.notes.push(format!("the changelog wasn't read: {why}")),
    }
    if let Some((old_v, old, new)) = binaries {
        r.binaries = Some((old_v.to_string(), to.to_string()));
        r.changes.extend(binary_changes(old, new, &to.to_string()));
    }
    rank(&mut r.changes);
    r
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>().trim_end())
    }
}

// ---- the card ----

/// The card's options' codes (`decisions::Opt::text`).
pub const LOOK: &str = "claude-code:look";
pub const DISMISS: &str = "claude-code:dismiss";
/// The card's whole text is kept up to `decisions::READ`: its list stops
/// before, with how to see the rest.
const CARD_TEXT: usize = 5_400;

/// The card for `r` (None: nothing in it touches the tower). `late`: the
/// lines its changelog section brought after the version's first card.
pub fn card(r: &Report, late: bool) -> Option<crate::failover::Card> {
    if r.changes.is_empty() {
        return None;
    }
    let counts: Vec<String> = r.by_surface().iter().map(|(s, n)| format!("{s} {n}")).collect();
    let mut detail = format!("By what they touch: {}.\n", counts.join(", "));
    if late {
        detail += &format!("From {}'s changelog section, which came after its first card.\n", r.to);
    }
    detail += &format!("{}\n", r.read_line());
    for n in &r.notes {
        detail += &format!("Note: {n}\n");
    }
    detail.push('\n');
    let all = match r.since.as_str() {
        "" => format!("tower claude-code changes --to {}", r.to),
        since => format!("tower claude-code changes --since {since} --to {}", r.to),
    };
    for (i, c) in r.changes.iter().enumerate() {
        let line = c.line(i + 1);
        if detail.len() + line.len() > CARD_TEXT {
            detail += &format!("… and {} more: `{all}` lists them all.\n", r.changes.len() - i);
            break;
        }
        detail += &line;
        detail.push('\n');
    }
    Some(crate::failover::Card {
        title: r.title(),
        detail: detail.trim_end().to_string(),
        options: vec![
            (
                "Look into it".into(),
                "a bug space in the tower's own repo checks each against the code that reads it, and opens a PR".into(),
                LOOK.into(),
                false,
            ),
            ("Dismiss".into(), "nothing is done".into(), DISMISS.into(), false),
        ],
    })
}

// ---- what the watch keeps ----

/// What the watch keeps (`claude-code.json` in the state folder).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Seen {
    /// The newest version handled: its binary compared with the one before.
    pub version: String,
    /// The changelog was read up to this version (its sections up to here
    /// were matched). Below `version` while the changelog lags.
    pub changelog: String,
    /// When the changelog was last fetched (ms).
    pub fetched_ms: u64,
    /// When `version` was handled (ms).
    pub at_ms: u64,
    /// The card raised for `version` (its id), and what it lists (its
    /// changelog's lines that came later added).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub card: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
}

pub fn state_path() -> PathBuf {
    crate::config::state_dir().join("claude-code.json")
}

impl Seen {
    pub fn load(path: &Path) -> Seen {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        Ok(std::fs::rename(&tmp, path)?)
    }
}

/// A lagging changelog is fetched again this often, until it has the version handled.
pub const REFETCH_MS: u64 = 6 * 3600 * 1000;

/// What the watch reads, so a test can give its own.
pub struct World<'a> {
    /// The installed versions, oldest first.
    pub installed: Vec<(Version, PathBuf)>,
    pub changelog: &'a dyn Fn() -> Result<String>,
    pub text: &'a dyn Fn(&Path) -> Result<String>,
    pub now: u64,
}

/// What a look found.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Nothing new (or nothing installed).
    Nothing,
    /// The first look: the newest version recorded, nothing raised.
    First(String),
    /// A newer version is installed, handled: what may touch the tower.
    Update(Report),
    /// The changelog caught up with the version handled: its new lines.
    Late(Report),
}

/// The changelog read up to where it is, for `version`: up to `version`,
/// or as far as it goes when it lags.
fn read_up_to(md: &str, version: &Version) -> Option<Version> {
    sections(md).into_iter().map(|(v, _)| v).max().map(|top| top.min(version.clone()))
}

/// One look of the watch, `seen` changed as it goes (the caller keeps it).
pub fn look(seen: &mut Seen, w: &World) -> Found {
    let Some((newest, new_bin)) = w.installed.last().cloned() else { return Found::Nothing };
    let handled = Version::parse(&seen.version);
    let Some(handled) = handled else {
        // The first look: what is installed now is where it starts.
        (seen.version, seen.changelog, seen.at_ms) = (newest.to_string(), newest.to_string(), w.now);
        return Found::First(newest.to_string());
    };
    let read = Version::parse(&seen.changelog);
    if newest < handled {
        // Gone back to an older one: noted, nothing said.
        seen.version = newest.to_string();
        return Found::Nothing;
    }
    if newest == handled {
        // The changelog lags: read it again now and then, until it has this version.
        if read.as_ref().is_some_and(|r| *r >= handled) || w.now.saturating_sub(seen.fetched_ms) < REFETCH_MS {
            return Found::Nothing;
        }
        seen.fetched_ms = w.now;
        let Ok(md) = (w.changelog)() else { return Found::Nothing };
        let r = report(read.as_ref(), &handled, Ok(&md), None, vec![]);
        if let Some(upto) = read_up_to(&md, &handled) {
            let floor = read.clone().unwrap_or_else(|| upto.clone());
            seen.changelog = upto.max(floor).to_string();
        }
        if r.changes.is_empty() {
            return Found::Nothing;
        }
        // What the version's card lists, with them.
        if let Some(all) = seen.report.as_mut().filter(|all| all.to == r.to) {
            all.sections.extend(r.sections.iter().cloned());
            all.notes.retain(|n| !n.contains("isn't in it yet"));
            all.changes.extend(r.changes.iter().cloned());
            rank(&mut all.changes);
        }
        return Found::Late(r);
    }
    // A newer version: its binary against the one handled (or the newest older one), and the changelog since.
    let since = read.clone().unwrap_or(handled.clone());
    let fetched = (w.changelog)();
    seen.fetched_ms = w.now;
    let mut notes = vec![];
    let base = w.installed.iter().rev().find(|(v, _)| *v == handled).or_else(|| w.installed.iter().rev().find(|(v, _)| *v < newest));
    let texts = match base {
        Some((bv, bp)) => match ((w.text)(bp), (w.text)(&new_bin)) {
            (Ok(old), Ok(new)) => Some((bv.clone(), old, new)),
            (Err(e), _) | (_, Err(e)) => {
                notes.push(format!("the binaries' text wasn't read: {e:#}"));
                None
            }
        },
        None => {
            notes.push(format!("no older binary is installed to compare {newest} with: only the changelog was read"));
            None
        }
    };
    if let Some((bv, _, _)) = &texts
        && *bv != handled
    {
        notes.push(format!("{handled}'s binary is gone: {newest}'s text is compared with {bv}'s"));
    }
    let mut r = report(
        Some(&since),
        &newest,
        fetched.as_deref().map_err(|e| format!("{e:#}")),
        texts.as_ref().map(|(v, o, n)| (v, o.as_str(), n.as_str())),
        notes,
    );
    // The binary's text since the version handled, the changelog since where it was read up to.
    r.since = handled.to_string();
    if let Ok(md) = &fetched
        && let Some(upto) = read_up_to(md, &newest)
    {
        seen.changelog = upto.max(since).to_string();
    }
    (seen.version, seen.at_ms, seen.card) = (newest.to_string(), w.now, String::new());
    seen.report = Some(r.clone());
    Found::Update(r)
}

// ---- "Look into it" ----

/// The tower's own repo, where a finding about Claude Code's changes goes:
/// `[claude_code] repo`, else the checkout this tower was built from (its
/// main one), while it is there.
pub fn own_repo() -> Option<String> {
    let set = crate::config::Config::live().claude_code.repo;
    let set = set.trim();
    if !set.is_empty() {
        let p = set.strip_prefix("~/").map(|r| crate::config::home().join(r)).unwrap_or_else(|| PathBuf::from(set));
        return p.is_dir().then(|| p.display().to_string());
    }
    let built = Path::new(env!("CARGO_MANIFEST_DIR"));
    built.join("Cargo.toml").is_file().then(|| built.display().to_string())
}

/// What "Look into it" does with the words it files (`finding_of`), on its card.
pub const LOOK_DOES: &str = "This is filed as a finding in the tower's own repo. The main tower publishes it as a page, and opens a space whose session works on it.";

/// The finding for a card's changes (`version`, its words `text`): in the
/// tower's own repo, found by the watch (no session, no space).
pub fn finding_of(version: &str, text: &str, repo: &str) -> crate::findings::Report {
    let places: Vec<String> = TOUCH
        .iter()
        .map(|t| t.file)
        .filter(|f| f.starts_with("src/") && text.contains(*f))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(String::from)
        .collect();
    crate::findings::Report {
        title: format!("Claude Code {version} changes what the tower reads"),
        what: format!(
            "Claude Code {version} is installed, and these of its changes touch what the tower reads (from its changelog, and from text new in its binary). Check each against the code that reads it: fix what it breaks, with a test that shows it; adapt to what it adds where the tower can use it; and say which need nothing. This repo's PRs go into main.\n\n{}",
            text.trim()
        ),
        repo: repo.to_string(),
        places,
        repro: format!(
            "`tower claude-code changes --to {version}` lists them again (`--since <version>` for a range, `--changelog <file>` to read a copy of the changelog). The binaries are in ~/.local/share/claude/versions: `LC_ALL=C tr -c '\\11\\12\\40-\\176' '\\n' < <binary> | grep -aE '.{{12,}}'` is their text."
        ),
        evidence: "The changelog's lines and the binary's text, as listed above, each with the surface and file it touches.".into(),
        space: String::new(),
        session: String::new(),
        session_name: "the tower's Claude Code watch".into(),
    }
}

/// What the main tower is told when the user wants a version's changes
/// looked into: publish the finding filed for them, and open its space.
pub fn look_note(version: &str, id: &str, writeup: &str) -> String {
    format!(
        "[claude-code] The user wants Claude Code {version}'s changes looked into: the tower filed them as finding {id}, written up in {writeup}, in the tower's own repo. Publish it as an HTML page Artifact with your Artifact tool (its words as they are), then run `tower finding published {id} --url <its link>`: that opens a bug space for it, whose session checks each change and opens a PR. Say nothing more about it."
    )
}

/// "Look into it" on a card about `version` with the words `text`: the
/// finding filed in `book` (its write-up beside it), and the main tower
/// told (`note`) to publish it. What was done.
pub fn look_into_at(
    book: &Path,
    version: &str,
    text: &str,
    repo: Option<String>,
    open: impl Fn(&str) -> bool,
    note: &dyn Fn(&str) -> Result<()>,
    now: u64,
) -> Result<Value> {
    let Some(repo) = repo else {
        bail!("the tower's own repo wasn't found: set `[claude_code] repo` in config.toml to its checkout, then answer the card again");
    };
    let filed = crate::findings::file_own(book, finding_of(version, text, &repo), now, open)?;
    let id = filed["id"].as_str().unwrap_or("").to_string();
    if filed["filed"] == "new" {
        let writeup = filed["writeup"].as_str().unwrap_or("").to_string();
        note(&look_note(version, &id, &writeup)).context("the main tower couldn't be told to publish it")?;
    }
    Ok(filed)
}

// ---- the command ----

/// `tower claude-code [status]` and `tower claude-code changes [--since <v>] [--to <v>] [--changelog <file>] [--json]`.
pub fn cmd(action: &str, since: Option<&str>, to: Option<&str>, changelog: Option<&Path>, json_out: bool) -> Result<()> {
    let installed = installed(&versions_dir(), Duration::ZERO);
    match action {
        "status" => {
            let seen = Seen::load(&state_path());
            let on = crate::config::Config::live().claude_code.watch;
            let v = json!({
                "watch": on,
                "installed": installed.iter().map(|(v, _)| v.to_string()).collect::<Vec<_>>(),
                "handled": seen.version,
                "changelog_read_to": seen.changelog,
                "handled_at_ms": seen.at_ms,
                "card": seen.card,
                "listed": seen.report.as_ref().map_or(0, |r| r.changes.len()),
            });
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            match (installed.first(), installed.last()) {
                (Some(a), Some(b)) => {
                    println!("Claude Code: {} is the newest installed ({} installed, {} to {}).", b.0, installed.len(), a.0, b.0)
                }
                _ => println!("Claude Code: no version installed in {}.", versions_dir().display()),
            }
            if !on {
                println!("The watch is off ([claude_code] watch = false): no card is raised when it updates.");
            }
            if seen.version.is_empty() {
                println!("The watch hasn't looked yet: its first look records the newest version, and raises nothing.");
            } else {
                println!(
                    "Handled up to {} ({}), the changelog read up to {}{}.",
                    seen.version,
                    crate::failover::when(seen.at_ms, crate::history::now_ms()),
                    seen.changelog,
                    match (&seen.report, seen.card.is_empty()) {
                        (Some(r), false) => format!("; its card: {} ({} changes)", seen.card, r.changes.len()),
                        (Some(r), true) if r.changes.is_empty() => "; nothing in it touched the tower".to_string(),
                        (Some(r), true) => format!("; {} changes, no card", r.changes.len()),
                        (None, _) => String::new(),
                    }
                );
            }
            println!("`tower claude-code changes` lists what the last update changed; --since <version> for a range.");
            Ok(())
        }
        "changes" => {
            let to = match to {
                Some(t) => Version::parse(t).with_context(|| format!("--to {t}: not a version"))?,
                None => installed.last().map(|(v, _)| v.clone()).context("no Claude Code version is installed: say --to <version>")?,
            };
            let since = match since {
                Some(s) => Some(Version::parse(s).with_context(|| format!("--since {s}: not a version"))?),
                None => installed.iter().rev().find(|(v, _)| *v < to).map(|(v, _)| v.clone()),
            };
            let md = match changelog {
                Some(p) => std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display())).map_err(|e| format!("{e:#}")),
                None => fetch_changelog().map_err(|e| format!("{e:#}")),
            };
            let mut notes = vec![];
            let new_bin = installed.iter().find(|(v, _)| *v == to);
            let base = since.as_ref().and_then(|s| base_of(&installed, s, &to));
            let texts = match (base, new_bin) {
                (Some(((bv, bp), note)), Some((_, np))) => {
                    notes.extend(note);
                    Some((bv.clone(), text_of(bp)?, text_of(np)?))
                }
                (_, None) => {
                    notes.push(format!("{to} isn't installed: only the changelog was read"));
                    None
                }
                (None, _) => {
                    notes.push(format!("no older binary is installed to compare {to} with: only the changelog was read"));
                    None
                }
            };
            let r = report(
                since.as_ref(),
                &to,
                md.as_deref().map_err(String::clone),
                texts.as_ref().map(|(v, o, n)| (v, o.as_str(), n.as_str())),
                notes,
            );
            if json_out {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print!("{}", r.text());
            }
            Ok(())
        }
        other => bail!(
            "tower claude-code {other}: say status (the default) or changes [--since <version>] [--to <version>] [--changelog <file>] [--json]"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An invented changelog: three releases, newest first.
    const LOG: &str = "# Changelog\n\n## 9.4.12\n\n- Added a garden view for plants\n- Mended the usage limit notice showing twice\n- Changed the permission prompt's layout\n  so it wraps\n\n## 9.4.10\n\n- Added `--resume-from-cloud` for cloud runs\n- Fixed `--resume` dropping the first message\n- Fixed a hook firing twice on SessionEnd\n\n## 9.4.9\n\n- Added emoji to the welcome banner\n- Fixed a typo in the help\n";

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn surfaces(line: &str) -> Vec<&'static str> {
        changelog_hits(line).into_iter().map(|i| TOUCH[i].surface).collect()
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(v("2.1.100") > v("2.1.99"));
        assert!(v("3.0.0") > v("2.99.999"));
        assert_eq!(v("v1.2.3").to_string(), "1.2.3");
        for bad in ["bundles", "1", "1.x.2", "", ".DS_Store"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_changelog_sections_between_two_versions() {
        let all = sections(LOG);
        assert_eq!(all.iter().map(|(v, _)| v.to_string()).collect::<Vec<_>>(), ["9.4.12", "9.4.10", "9.4.9"]);
        assert_eq!(all[0].1[2], "Changed the permission prompt's layout so it wraps", "a line goes on below its bullet");
        // After 9.4.9 up to 9.4.12: both newer ones, oldest first.
        let got = between(&all, Some(&v("9.4.9")), &v("9.4.12"));
        assert_eq!(got.iter().map(|(v, _)| v.to_string()).collect::<Vec<_>>(), ["9.4.10", "9.4.12"]);
        // Up to a version between them: not past it.
        assert_eq!(between(&all, Some(&v("9.4.9")), &v("9.4.11")).iter().map(|(v, _)| v.to_string()).collect::<Vec<_>>(), ["9.4.10"]);
        // Nothing after: nothing.
        assert!(between(&all, Some(&v("9.4.12")), &v("9.4.12")).is_empty());
        assert_eq!(between(&all, None, &v("9.4.9")).len(), 1);
    }

    #[test]
    fn changelog_lines_match_the_table_as_words() {
        assert_eq!(surfaces("Mended the usage limit notice showing twice"), ["usage-limit wording"]);
        assert_eq!(surfaces("Changed the PERMISSION PROMPT's layout"), ["permission prompts"], "any case");
        assert!(surfaces("Fixed `--resume` dropping the first message").contains(&"resume after an account move"));
        // A flag that only begins like one isn't it.
        assert!(surfaces("Added `--settings-file` for teams").is_empty());
        assert_eq!(surfaces("Fixed `--settings` ignored in teams"), ["flags kept on resume"]);
        assert!(!surfaces("Added `--modelling` support").contains(&"launch flags (towers)"));
        // A word inside another isn't it; a plural is.
        assert!(surfaces("Fixed a hookless mode").is_empty());
        assert_eq!(surfaces("Fixed two stop hooks racing"), ["hook events"]);
        assert!(surfaces("Fixed a hook firing twice on SessionEnd").contains(&"hook events"));
        assert!(surfaces("Added emoji to the welcome banner").is_empty());
        // Either apostrophe.
        assert!(surfaces("Changed \u{201c}You\u{2019}ve hit your limit\u{201d} to name the plan").contains(&"usage-limit wording"));
        assert!(surfaces("Changed \"You've hit your limit\" to name the plan").contains(&"usage-limit wording"));
        // A key hint's case is a change too.
        assert!(surfaces("Dialog footers now read \"esc to cancel\"").contains(&"dialog footers"));
        assert_eq!(surfaces("Added a dialog when you quit"), ["new or changed dialogs"]);
    }

    #[test]
    fn lines_about_another_surface_are_left_out() {
        let read = [(
            v("9.4.12"),
            vec![
                "[VSCode] Mended the usage limit notice".to_string(),
                "Windows: Mended the usage limit notice".to_string(),
                "Self-hosted runner: Fixed --resume".to_string(),
                "macOS: Mended the usage limit notice".to_string(),
                "Mended the usage limit notice".to_string(),
            ],
        )];
        let got: Vec<String> = changelog_changes(&read).into_iter().map(|c| c.text).collect();
        assert_eq!(got, ["macOS: Mended the usage limit notice", "Mended the usage limit notice"]);
    }

    #[test]
    fn every_pattern_is_what_its_file_reads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for t in TOUCH {
            assert!(!t.patterns.is_empty() || !t.words.is_empty(), "{}: nothing to match", t.surface);
            // (What the tower does itself is Claude Code's wording; a file outside this repo isn't here to read.)
            if !t.reads || !t.file.starts_with("src/") {
                continue;
            }
            let code = std::fs::read_to_string(root.join(t.file))
                .unwrap_or_else(|_| panic!("{}: no file {}", t.surface, t.file))
                .to_ascii_lowercase();
            for p in t.patterns {
                assert!(code.contains(&p.to_ascii_lowercase()), "{}: {} doesn't match {p:?}", t.surface, t.file);
            }
        }
    }

    /// An invented binary's text: lines of runs, strings one after another.
    const OLD_BIN: &str = "xYz123abcdefghijk\nmodalTitleEsc to cancel. Enter to selectsomethingElse\nYou have hit your plan limit for now.\nGarden mode is on for this view\n";

    #[test]
    fn a_binary_s_new_prose_that_touches_the_tower_and_nothing_else() {
        let new = "xYz123abcdefghijk\n^(?:one|two)$esc to cancelnot_yet Enter to selectsomethingElse\nYou have hit your plan limit for now.\nGarden mode is now on for each view\nresetStyleresetSheetx\nHold on, then continue automatically when the limit resets to keep going\nhook_event_name\n";
        let got = binary_changes(OLD_BIN, new, "9.4.12");
        let texts: Vec<&str> = got.iter().map(|c| c.text.as_str()).collect();
        // The footer's lower case is new; the limit wording was there already; the garden isn't the tower's.
        assert!(got.iter().any(|c| c.text.contains("esc to cancel") && c.surfaces == ["dialog footers"]), "{texts:?}");
        assert!(
            got.iter().any(|c| c.text.starts_with("Hold on, then continue automatically") && c.surfaces == ["auto-continue at a limit"]),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|t| t.contains("plan limit") || t.contains("Garden") || t.contains("resetStyle")), "{texts:?}");
        // A field name alone isn't prose, nor code that has spaces in it.
        assert!(!texts.iter().any(|t| t.contains("hook_event_name")), "{texts:?}");
        let code = "aaaaaaaaaaaaa\nx = { rate_limits } ) )___,B\n";
        assert!(binary_changes(OLD_BIN, code, "9.4.12").is_empty());
        assert_eq!(binary_changes(OLD_BIN, "aaaaaaaaaaaaa\nthe rate_limits are read again\n", "9.4.12").len(), 1, "its prose is");
        // Nor names that the changelog has when they change (hooks, flags):
        // a binary names them in prose about everything.
        assert!(binary_changes(OLD_BIN, "aaaaaaaaaaaaa\nThe --settings this thread started with is gone\n", "9.4.12").is_empty());
        assert!(binary_changes(OLD_BIN, "aaaaaaaaaaaaa\nA PreToolUse hook paused this one\n", "9.4.12").is_empty());
        assert_eq!(got.len(), 2, "{texts:?}");
        assert!(got.iter().all(|c| c.source == "binary" && c.version == "9.4.12"));
        // Nothing new: nothing.
        assert!(binary_changes(OLD_BIN, OLD_BIN, "9.4.12").is_empty());
    }

    #[test]
    fn the_binary_diff_keeps_case() {
        // Only the case of a key hint changed: that is the change.
        let old = "aaaaaaaaaaaaa\nPress Esc to cancel this one\n";
        let new = "aaaaaaaaaaaaa\nHit esc to cancel this one\n";
        let got = binary_changes(old, new, "9.4.12");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].text, "Hit esc to cancel this one");
    }

    #[test]
    fn strings_next_to_a_match_moving_is_no_change() {
        // The same footer, the strings a bundle keeps next to it moved.
        let old = "tableAlphaSearch the files.Esc to cancel, then retryBetaGamma\n";
        let new = "tableGammaDelta here.Esc to cancel, then retryAlphaBeta\n";
        assert!(binary_changes(old, new, "9.4.12").is_empty());
        // A lower-case string glued on after another isn't read as one of the tower's.
        assert!(binary_changes("aaaaaaaaaaaaa\n", "Searched forout of usage, so go on\n", "9.4.12").is_empty());
        // One string with an old match and a new one: the new one is the change.
        let old = "zzzzzzzzzzzzz\nPress Enter to select it now. Then you can go\n";
        let new = "zzzzzzzzzzzzz\nPress Enter to select it now. Then wait for the limit reset to go on\n";
        let got = binary_changes(old, new, "9.4.12");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].surfaces, ["auto-continue at a limit"]);
    }

    #[test]
    fn the_installed_versions_are_files_by_number_and_settled() {
        let dir = std::env::temp_dir().join(format!("tower-cc-installed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bundles/9.4.11")).unwrap();
        let old = |p: &Path| {
            std::fs::write(p, "bin").unwrap();
            let f = std::fs::File::options().write(true).open(p).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(7200)).unwrap();
        };
        old(&dir.join("9.4.9"));
        old(&dir.join("bundles/b8"));
        std::os::unix::fs::symlink(dir.join("bundles/b8"), dir.join("9.4.8")).unwrap();
        std::fs::write(dir.join("9.4.10"), "bin").unwrap();
        std::os::unix::fs::symlink(dir.join("bundles/9.4.11"), dir.join("9.4.11")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let names = |settle: Duration| -> Vec<String> { installed(&dir, settle).into_iter().map(|(v, _)| v.to_string()).collect() };
        // Files and links to them, by number; not a folder, nor a name that isn't a version.
        assert_eq!(names(Duration::ZERO), ["9.4.8", "9.4.9", "9.4.10"]);
        // One still being written (newer than `settle`) waits.
        assert_eq!(names(Duration::from_secs(3600)), ["9.4.8", "9.4.9"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_binary_s_text_is_its_printable_runs() {
        let dir = std::env::temp_dir().join(format!("tower-cc-text-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("bin");
        let mut bytes: Vec<u8> = vec![0, 1, 2];
        bytes.extend_from_slice(b"short\0");
        bytes.extend_from_slice(b"Do you want to go on with it?\x7fnext");
        bytes.extend_from_slice(&[0xe2, 0x80, 0x99]);
        bytes.extend_from_slice(b"\tTab to amend here\nsecond line long enough\x00");
        std::fs::write(&p, &bytes).unwrap();
        assert_eq!(text_of(&p).unwrap(), "Do you want to go on with it?\n\tTab to amend here\nsecond line long enough\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn world<'a>(
        installed: &[&str],
        log: &'a dyn Fn() -> Result<String>,
        text: &'a dyn Fn(&Path) -> Result<String>,
        now: u64,
    ) -> World<'a> {
        World { installed: installed.iter().map(|s| (v(s), PathBuf::from(format!("/v/{s}")))).collect(), changelog: log, text, now }
    }

    fn bin_text(p: &Path) -> Result<String> {
        Ok(match p.file_name().and_then(|n| n.to_str()) {
            Some("9.4.12") => "aaaaaaaaaaaaa\nHit esc to cancel this one\n".to_string(),
            _ => "aaaaaaaaaaaaa\nPress Esc to cancel this one\n".to_string(),
        })
    }

    #[test]
    fn the_first_look_records_the_version_and_raises_nothing() {
        let log = || -> Result<String> { panic!("the first look reads no changelog") };
        let text = |_: &Path| -> Result<String> { panic!("nor any binary") };
        let mut seen = Seen::default();
        assert_eq!(look(&mut seen, &world(&["9.4.9", "9.4.10"], &log, &text, 1000)), Found::First("9.4.10".into()));
        assert_eq!((seen.version.as_str(), seen.changelog.as_str(), seen.at_ms), ("9.4.10", "9.4.10", 1000));
        // Looked again, nothing newer: nothing, and nothing read.
        assert_eq!(look(&mut seen, &world(&["9.4.9", "9.4.10"], &log, &text, 2000)), Found::Nothing);
        // Gone back to an older one: noted, nothing read or said.
        assert_eq!(look(&mut seen, &world(&["9.4.9"], &log, &text, 3000)), Found::Nothing);
        assert_eq!(seen.version, "9.4.9");
        // Nothing installed: nothing recorded.
        let mut none = Seen::default();
        assert_eq!(look(&mut none, &world(&[], &log, &text, 1000)), Found::Nothing);
        assert_eq!(none, Seen::default());
    }

    #[test]
    fn an_update_reads_the_changelog_since_and_the_two_binaries() {
        let log = || Ok(LOG.to_string());
        let mut seen = Seen { version: "9.4.9".into(), changelog: "9.4.9".into(), ..Default::default() };
        let Found::Update(r) = look(&mut seen, &world(&["9.4.9", "9.4.12"], &log, &bin_text, 5000)) else { panic!("an update") };
        assert_eq!((r.since.as_str(), r.to.as_str()), ("9.4.9", "9.4.12"));
        assert_eq!(r.sections, ["9.4.10", "9.4.12"]);
        assert_eq!(r.binaries, Some(("9.4.9".into(), "9.4.12".into())));
        assert!(r.changes.iter().any(|c| c.source == "binary" && c.text.contains("esc to cancel")));
        assert!(r.changes.iter().any(|c| c.source == "changelog" && c.text.starts_with("Mended the usage limit notice")));
        assert!(!r.changes.iter().any(|c| c.text.contains("garden") || c.text.contains("emoji")));
        // Most important first: what can break most, the changelog's before a binary's.
        assert_eq!(r.changes[0].weight, 5);
        assert_eq!((seen.version.as_str(), seen.changelog.as_str()), ("9.4.12", "9.4.12"));
        assert_eq!(seen.report.as_ref(), Some(&r), "what its card lists");
    }

    #[test]
    fn a_lagging_changelog_is_read_again_and_its_lines_come_later() {
        // 9.4.13 is installed; the changelog has up to 9.4.12.
        let lagging = || Ok(LOG.to_string());
        let mut seen = Seen { version: "9.4.12".into(), changelog: "9.4.12".into(), ..Default::default() };
        let Found::Update(r) = look(&mut seen, &world(&["9.4.12", "9.4.13"], &lagging, &bin_text, 10)) else { panic!("an update") };
        assert!(r.notes.iter().any(|n| n.contains("9.4.13 isn't in it yet")), "{:?}", r.notes);
        assert_eq!(seen.changelog, "9.4.12", "read up to where it goes");
        // Too soon to fetch again: nothing.
        let never = || -> Result<String> { panic!("not fetched again yet") };
        assert_eq!(look(&mut seen, &world(&["9.4.12", "9.4.13"], &never, &bin_text, 10 + REFETCH_MS - 1)), Found::Nothing);
        // Later, the changelog has it: its lines, for the same version.
        let caught_up = || {
            Ok(format!(
                "# Changelog\n\n## 9.4.13\n\n- Fixed `--resume` under another account showing a dialog\n- Added a new theme\n\n{}",
                LOG.trim_start_matches("# Changelog\n\n")
            ))
        };
        let Found::Late(late) = look(&mut seen, &world(&["9.4.12", "9.4.13"], &caught_up, &bin_text, 10 + REFETCH_MS)) else {
            panic!("its late lines")
        };
        assert_eq!(late.sections, ["9.4.13"]);
        assert_eq!(late.changes.len(), 1);
        assert!(late.changes[0].text.contains("under another account"));
        assert_eq!(seen.changelog, "9.4.13");
        // The version's whole list has them now, and no longer says the changelog lags.
        let all = seen.report.clone().unwrap();
        assert_eq!(all.changes.len(), r.changes.len() + 1);
        assert!(all.notes.iter().all(|n| !n.contains("isn't in it yet")), "{:?}", all.notes);
        // Read through now: never again for it.
        assert_eq!(look(&mut seen, &world(&["9.4.12", "9.4.13"], &never, &bin_text, 10 + 3 * REFETCH_MS)), Found::Nothing);
    }

    #[test]
    fn a_failed_fetch_leaves_the_changelog_to_the_next_look() {
        let down = || -> Result<String> { bail!("offline") };
        let mut seen = Seen { version: "9.4.9".into(), changelog: "9.4.9".into(), ..Default::default() };
        let Found::Update(r) = look(&mut seen, &world(&["9.4.9", "9.4.12"], &down, &bin_text, 10)) else { panic!("an update") };
        assert!(r.notes.iter().any(|n| n.contains("the changelog wasn't read: offline")));
        assert_eq!(r.changes.len(), 1, "the binary's text all the same");
        assert_eq!((seen.version.as_str(), seen.changelog.as_str()), ("9.4.12", "9.4.9"));
    }

    #[test]
    fn the_card_says_how_many_and_lists_them() {
        let none = report(Some(&v("9.4.11")), &v("9.4.12"), Ok("## 9.4.12\n\n- Added a garden\n"), None, vec![]);
        assert_eq!(card(&none, false), None, "nothing matches: no card");
        let r = report(Some(&v("9.4.9")), &v("9.4.12"), Ok(LOG), Some((&v("9.4.9"), OLD_BIN, "Hit esc to cancel this one\n")), vec![]);
        let c = card(&r, false).expect("a card");
        assert_eq!(c.title, format!("Claude Code 9.4.12: {} changes may touch the tower", r.changes.len()));
        assert!(c.detail.starts_with("By what they touch: "), "{}", c.detail);
        assert!(c.detail.contains("touches: usage-limit wording (src/failover.rs)"), "{}", c.detail);
        assert_eq!(c.options.iter().map(|o| o.2.as_str()).collect::<Vec<_>>(), [LOOK, DISMISS]);
        assert!(c.options.iter().all(|o| !o.3), "never the tower's pick");
        // A breaking change comes first, whatever it touches.
        let mut b = r.clone();
        let line = "Changed (breaking) the transcript folder";
        b.changes.push(Change::of("changelog", "9.4.10", line, &changelog_hits(line)));
        rank(&mut b.changes);
        assert_eq!(b.changes[0].text, line);
        // A long list stops with how to see it all, within what a card keeps.
        let mut many = r.clone();
        many.changes = (0..200)
            .map(|i| Change::of("changelog", "9.4.12", &format!("Fixed usage limit case {i} with a long line of words that goes on"), &[3]))
            .collect();
        let c = card(&many, false).unwrap();
        assert!(c.detail.chars().count() <= crate::decisions::READ, "{}", c.detail.len());
        assert!(
            c.detail.ends_with("more: `tower claude-code changes --since 9.4.9 --to 9.4.12` lists them all."),
            "{}",
            &c.detail[c.detail.len() - 120..]
        );
    }

    #[test]
    fn look_into_it_files_one_finding_in_the_tower_s_repo_and_tells_the_tower() {
        let dir = std::env::temp_dir().join(format!("tower-cc-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let book = dir.join("findings.json");
        let told = std::sync::Mutex::new(vec![]);
        let note = |t: &str| -> Result<()> {
            told.lock().unwrap().push(t.to_string());
            Ok(())
        };
        let text = "By what they touch: dialog footers 1.\n\n1. 9.4.12 (binary text): \"Hit esc to cancel\"\n   touches: dialog footers (src/questions.rs)";
        // No repo: refused, nothing filed.
        assert!(look_into_at(&book, "9.4.12", text, None, |_| true, &note, 1).is_err());
        assert!(!book.exists());
        let v = look_into_at(&book, "9.4.12", text, Some("/repos/tower".into()), |_| true, &note, 1).unwrap();
        assert_eq!(v["filed"], "new");
        let b = crate::findings::load_from(&book);
        let f = &b.findings[0];
        assert_eq!((f.report.repo.as_str(), f.report.session.as_str(), f.report.space.as_str()), ("/repos/tower", "", ""));
        assert_eq!(f.report.places, ["src/questions.rs"]);
        assert!(f.report.what.contains("Hit esc to cancel"));
        let writeup = std::fs::read_to_string(v["writeup"].as_str().unwrap()).unwrap();
        assert!(writeup.contains("by the tower's Claude Code watch"), "{writeup}");
        assert!(!writeup.contains("in the space \"\""), "{writeup}");
        let told = told.lock().unwrap().clone();
        assert_eq!(told.len(), 1);
        assert!(told[0].starts_with("[claude-code] ") && told[0].contains(&format!("tower finding published {}", f.id)), "{}", told[0]);
        // The next version's: its own finding, not folded into this one.
        let v2 = look_into_at(&book, "9.4.13", text, Some("/repos/tower".into()), |_| true, &|_| Ok(()), 2).unwrap();
        assert_eq!(v2["filed"], "new");
        assert_ne!(v2["id"], v["id"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
