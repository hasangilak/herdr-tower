//! Which shell command a Claude Code permission prompt is about: the
//! pending Bash call of the session's transcript, or of one of its helper
//! agents' (subagents and workflows write their own), that the prompt shows
//! on screen. The screen alone holds a long command's end only, wrapped.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::questions::{claude_notice, countdown_line, sensitive_line, ungutter};

/// A helper agent's transcript nobody wrote to in this long asks nothing.
const HELPER_AGE: Duration = Duration::from_secs(3 * 3600);
/// The end of one that is read: its pending call is in the last lines.
const HELPER_TAIL: u64 = 1024 * 1024;
const HELPERS: usize = 60;

/// A Bash call a transcript has no result of yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub command: String,
    /// What the agent said it is for, in a few words.
    pub what: String,
    /// The folder it runs in.
    pub dir: String,
    /// It asks to run outside the agent's sandbox.
    pub unboxed: bool,
}

/// The Bash calls of a transcript's last step that have no result yet (an
/// agent can make several at once).
pub fn pending(jsonl: &str) -> Vec<Call> {
    let mut step = String::new();
    let mut open: Vec<(String, Option<Call>)> = vec![];
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(content) = v["message"]["content"].as_array() else { continue };
        for c in content {
            match c["type"].as_str() {
                Some("tool_use") => {
                    // The next step: what went before is over, with a result or without.
                    let of = v["message"]["id"].as_str().unwrap_or("").to_string();
                    if of.is_empty() || of != step {
                        open.clear();
                        step = of;
                    }
                    let input = &c["input"];
                    let text = |k: &str| input[k].as_str().unwrap_or("").to_string();
                    let call = (c["name"] == "Bash").then(|| Call {
                        command: text("command"),
                        what: text("description").split_whitespace().collect::<Vec<_>>().join(" "),
                        dir: v["cwd"].as_str().unwrap_or("").to_string(),
                        unboxed: input["dangerouslyDisableSandbox"] == true,
                    });
                    open.push((c["id"].as_str().unwrap_or("").to_string(), call));
                }
                Some("tool_result") => open.retain(|(id, _)| c["tool_use_id"].as_str() != Some(id)),
                _ => {}
            }
        }
    }
    open.into_iter().filter_map(|(_, c)| c).filter(|c| !c.command.is_empty()).collect()
}

/// The call the prompt `detail` shows, of the session whose transcript is at
/// `path`. None: none of them, or more than one it could be.
pub fn asked(path: &Path, detail: &str) -> Option<Call> {
    let own = std::fs::read(path).map(|b| String::from_utf8_lossy(&b[b.len().saturating_sub(2 * HELPER_TAIL as usize)..]).into_owned()).unwrap_or_default();
    if let Some(c) = one_of(pending(&own), detail) {
        return Some(c);
    }
    one_of(helpers(&path.with_extension("").join("subagents")).iter().filter_map(|p| tail(p)).flat_map(|t| pending(&t)).collect(), detail)
}

/// The one call of `calls` that `detail` shows: all of it, else a part that is no other's.
fn one_of(calls: Vec<Call>, detail: &str) -> Option<Call> {
    let one = |of: Vec<&Call>| of.first().filter(|f| of.iter().all(|c| c.command == f.command && c.dir == f.dir)).map(|c| (*c).clone());
    let shown: Vec<&Call> = calls.iter().filter(|c| shows(detail, &c.command)).collect();
    one(shown.iter().copied().filter(|c| shows_all(detail, &c.command)).collect()).or_else(|| one(shown))
}

/// The transcripts of a session's helper agents that may wait now, the latest first.
fn helpers(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = vec![];
    let mut dirs = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
            if meta.is_dir() {
                if depth < 3 {
                    dirs.push((path, depth + 1));
                }
            } else if path.extension().is_some_and(|x| x == "jsonl")
                && let Ok(at) = meta.modified()
                && at.elapsed().unwrap_or_default() < HELPER_AGE
            {
                found.push((at, path));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(HELPERS).map(|(_, p)| p).collect()
}

/// A file's end (its first line there may be cut: no JSON, so left out).
fn tail(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(HELPER_TAIL))).ok()?;
    let mut b = vec![];
    f.read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

// ---- the command on screen ----

/// Its words without the spaces (the screen wraps where it likes), as it
/// was before a hook put `rtk` in front of its programs (`rtk read` is `cat`).
fn flat(s: &str) -> String {
    let mut out = String::new();
    let mut words = s.split_whitespace().peekable();
    while let Some(w) = words.next() {
        match w.strip_suffix("rtk") {
            Some(before) if !before.ends_with(|c: char| c.is_alphanumeric() || "/._-'\"$=".contains(c)) && words.peek().is_some() => {
                out.push_str(before);
                if words.next_if_eq(&"read").is_some() {
                    out.push_str("cat");
                }
            }
            _ => out.push_str(w),
        }
    }
    out
}

/// The command's lines on screen, out of their gutter, up to Claude Code's own words.
fn lines(detail: &str) -> Vec<&str> {
    detail.lines().take_while(|l| !claude_notice(l) && !sensitive_line(l)).filter(|l| l.trim_start().starts_with('│')).map(ungutter).filter(|l| !l.is_empty()).collect()
}

/// The transcript's `command` is the one a prompt's detail shows: each
/// command line on screen (wrapped, so spaces don't count; a cut `…` taken
/// off) is in it.
pub fn shows(detail: &str, command: &str) -> bool {
    let whole = flat(command);
    let shown: Vec<String> = lines(detail).iter().map(|l| flat(l.trim_end_matches('…'))).filter(|l| !l.is_empty()).collect();
    !shown.is_empty() && shown.iter().all(|l| whole.contains(l.as_str()))
}

/// The prompt shows `command` and nothing else: all of it, or, when its
/// start has scrolled away, its end. What the tower says yes to itself is
/// this command, not one that only has the same lines in it.
pub fn shows_all(detail: &str, command: &str) -> bool {
    let (whole, shown) = (flat(command), flat(&lines(detail).join("\n")));
    let from_the_start = detail.lines().next().is_some_and(bash_header);
    match from_the_start {
        true => whole == shown,
        false => shown.chars().count() >= 20 && whole.ends_with(&shown),
    }
}

/// Claude Code's header of a Bash prompt: alone, or with which helper agent
/// asks (`Bash command · from the "…" workflow`).
pub fn bash_header(line: &str) -> bool {
    line.trim().strip_prefix("Bash command").is_some_and(|r| r.is_empty() || r.starts_with(" · "))
}

/// What Claude Code wrote under the command, its countdown left out.
pub fn notes(detail: &str) -> String {
    let all: Vec<&str> = detail.lines().collect();
    // (Its notices can stand in the gutter too, over several lines.)
    let end = all.iter().position(|l| claude_notice(l)).unwrap_or(usize::MAX).min(all.iter().rposition(|l| l.trim_start().starts_with('│')).map_or(0, |i| i + 1));
    all[end..].iter().filter(|l| !countdown_line(l)).map(|l| ungutter(l)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// Claude Code asks because somebody wants to be asked about such a command
/// (a permission rule, an organization's policy, a guard, a hook), or because it
/// writes to a place it guards itself: never the tower's to wave through.
pub fn wanted(detail: &str) -> Option<&'static str> {
    const WANTED: &[&str] = &["permission rule", "update rules", "organization", "organisation", "guard", "monitor", "policy", "the setting", "hook pretooluse", "requested permissions to", "outside of the sandbox"];
    let notes = format!(" {} ", notes(detail).to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "));
    WANTED.iter().any(|w| notes.contains(w)).then_some("Claude Code says a rule wants it asked about")
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPORTS: &str = "grep -n \"^export\" cart-totals-by-region.ts";

    fn line(id: &str, dir: &str, content: &str) -> String {
        format!(r#"{{"cwd":"{dir}","message":{{"id":"{id}","content":[{content}]}}}}"#)
    }

    fn bash(id: &str, command: &str, what: &str) -> String {
        serde_json::json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command, "description": what } }).to_string()
    }

    fn result(id: &str) -> String {
        format!(r#"{{"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"x"}}]}}}}"#)
    }

    fn commands(jsonl: &[String]) -> Vec<String> {
        pending(&jsonl.join("\n")).into_iter().map(|c| c.command).collect()
    }

    #[test]
    fn the_calls_without_a_result_are_the_pending_ones() {
        let mut t = vec![line("m1", "/w", &bash("a", "ls", "List it")), result("a"), line("m2", "/w/shop", &bash("b", "python3 - <<'EOF'\nprint(1)\nEOF", " Count \n it "))];
        assert_eq!(pending(&t.join("\n")), [Call { command: "python3 - <<'EOF'\nprint(1)\nEOF".into(), what: "Count it".into(), dir: "/w/shop".into(), unboxed: false }]);
        // Several at once, a line each; a step later only its own count.
        t.push(line("m2", "/w/shop", &bash("c", "make", "")));
        assert_eq!(commands(&t).len(), 2);
        t.push(result("b"));
        assert_eq!(commands(&t), ["make"]);
        t.push(line("m3", "/w", r#"{"type":"tool_use","id":"d","name":"Read","input":{"file_path":"/x"}}"#));
        assert!(commands(&t).is_empty());
    }

    #[test]
    fn a_prompt_shows_its_command_however_it_is_wrapped_or_rewritten() {
        assert!(shows("│ grep -n \"^export\" cart-totals-\n│ by-region.ts\n│ Dangerous rm operation not ruled out", EXPORTS));
        for (screen, command) in [
            ("Bash command\nFind it\n│ grep -n \"^export\" cart-totals-\n│ by-region.ts", EXPORTS),
            ("Bash command · from the \"shop-review\" workflow\nLook\n│ cd /w && rtk git log -3; (rtk ls)", "cd /w && git log -3; (ls)"),
            ("Bash command\nLook\n│ rtk read a.txt | rtk grep x\nThis command requires approval", "cat a.txt | grep x"),
            // Only its end is left on screen.
            ("│ console.log(rows.map((r) => r.total))\n│ EOF\n│ Dangerous rm operation not ruled out", "cd /w\nnode - <<'EOF'\nconst rows = all()\nconsole.log(rows.map((r) => r.total))\nEOF"),
        ] {
            assert!(shows(screen, command) && shows_all(screen, command), "{screen}");
        }
        for (screen, command) in [
            // Lines of it, and not all: another command may have them too.
            ("Bash command\nFind it\n│ grep -n \"^export\" cart-totals-", EXPORTS),
            ("Bash command\nFind it\n│ by-region.ts", EXPORTS),
            ("│ EOF", "cat <<'EOF'\nx\nEOF"),
            // A program of that name is no prefix.
            ("Bash command\nRun\n│ ./rtk git status", "./git status"),
        ] {
            assert!(!shows_all(screen, command), "{screen}");
        }
        assert!(!shows("Bash command\nFind it\n│ rm x", EXPORTS) && !shows("Bash command\nFind it", EXPORTS));
    }

    #[test]
    fn a_helper_agents_call_is_in_its_own_transcript() {
        let dir = std::env::temp_dir().join(format!("tower-calls-{}", std::process::id()));
        let deep = dir.join("s1/subagents/workflows/w1");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(dir.join("s1.jsonl"), line("m1", "/w", &bash("a", "npm test", "Test"))).unwrap();
        std::fs::write(deep.join("agent-1.jsonl"), line("m1", "/w/a", &bash("a", "node scripts/count.mjs", "Count the rows"))).unwrap();
        std::fs::write(deep.join("agent-2.jsonl"), line("m1", "/w/b", &bash("a", "node scripts/sum.mjs", "Sum the rows"))).unwrap();
        let ask = |shown: &str| asked(&dir.join("s1.jsonl"), &format!("Bash command · from the \"rows\" workflow\nIt\n│ {shown}")).map(|c| (c.command, c.dir));
        assert_eq!(ask("rtk node scripts/sum.mjs"), Some(("node scripts/sum.mjs".into(), "/w/b".into())));
        assert_eq!(ask("npm test"), Some(("npm test".into(), "/w".into())));
        assert_eq!(ask("node scripts/"), None, "two it could be");
        assert_eq!(ask("node scripts/gone.mjs"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_claude_code_says_under_a_command_is_read_apart_from_it() {
        let detail = |under: &str| format!("Bash command\nCheck the policy text\n│ grep -c policy docs/guard.md\n{under}");
        let plain = detail("│ Dangerous rm operation not ruled out\nThis command requires approval\n⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session");
        assert_eq!(notes(&plain), "Dangerous rm operation not ruled out\nThis command requires approval");
        assert_eq!(wanted(&plain), None, "words of the command are no rule");
        // A warning wrapped over two lines: no part of it is the command.
        let wrapped = detail("│ Dangerous rm operation on possibly-empty variable path: \"$OUT/a\" in `rm \"$OUT/a\"` (rewrite it as\n│ \"${OUT:?}/a\" or use a literal path)");
        assert!(shows_all(&wrapped, "grep -c policy docs/guard.md") && notes(&wrapped).ends_with("\"${OUT:?}/a\" or use a literal path)") && notes(&wrapped).starts_with("Dangerous rm operation on"));
        for under in ["Permission rule Bash(grep:*) requires approval for this command\n\n/permissions to update rules", "Your organization\nrequires approval for this tool", "Hook PreToolUse:Bash requires confirmation for this command: look first", "Claude requested permissions to write to /w/.git/config, which is a sensitive file."] {
            assert!(wanted(&detail(under)).is_some(), "{under}");
        }
    }
}
