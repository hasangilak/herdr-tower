//! `tower progress <session> [question]`: how a session's turn is going,
//! asked of the session itself without interrupting it.
//!
//! A working Claude Code session is asked with its own `/btw` (a side
//! question it answers in a panel while its turn goes on; nothing of it
//! goes into its conversation). The tower types `/btw <question>` in its
//! terminal, reads the answer off its screen, and closes the panel
//! (`super::aside`). Anything else (a session that isn't working, another
//! agent, no answer in time) is answered from its transcript
//! (`crate::progress`), and says why.

use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::hc;
use crate::progress::{self, Progress};

/// What is asked when no question is given.
pub const DEFAULT_QUESTION: &str = "How is it going? In two or three short sentences: what is done so far in this turn, what you are doing now, and what is left.";

/// The overlay's last line, while it shows ("c to copy · f to fork · esc to
/// close"; up to Claude Code 2.1.325 "Esc to close").
fn footer(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("esc to close") || l.contains("esc to dismiss")
}

/// A side question's panel on a session's screen.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Panel {
    /// What it answers (the last one asked), as it shows it: a long one is cut with `…`.
    pub question: String,
    /// The answer so far, wrapped lines joined.
    pub answer: String,
    /// Something of the session's waits behind it, for the user to answer.
    pub request: bool,
}

/// The panel `screen` shows, if it shows one.
///
/// It takes the place of the input box: its footer is the last line on the
/// screen, and the questions stand right under its upper edge (`▔`), the one
/// it answers last. (Of those before it five at most, and above them a line
/// such as "(+2 earlier /btw)".) The same words anywhere else (a conversation
/// about it) are no panel: an Esc for them would stop the session's turn. The
/// answer is indented deeper than the questions; a line that isn't is the
/// panel's own word ("A request is waiting for your answer. …").
pub fn panel(screen: &str) -> Option<Panel> {
    let lines: Vec<&str> = screen.lines().collect();
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).filter(|i| footer(lines[*i]))?;
    let edge = lines[..end].iter().rposition(|l| l.trim_start().starts_with("▔▔▔"))?;
    let earlier = |l: &str| l.trim().starts_with("(+") && l.trim().ends_with("earlier /btw)");
    let top = edge + 1 + usize::from(earlier(lines[edge + 1]));
    let first = top + lines[top..end].iter().take_while(|l| l.trim_start().starts_with("/btw")).count();
    let asked = lines[top..first].last()?;
    let depth = |l: &str| l.len() - l.trim_start().len();
    let (mut answer, mut request, mut cut) = (String::new(), false, false);
    let mut new_paragraph = false;
    for l in &lines[first..end] {
        let t = l.trim();
        if t.is_empty() {
            new_paragraph = true;
        } else if depth(l) <= depth(asked) {
            request |= t.to_lowercase().contains("waiting for your answer");
        } else {
            // (`↓` at the end: it goes on below what the window shows.)
            let shown = t.trim_end_matches('↓').trim_end();
            cut |= shown.len() < t.len();
            if !answer.is_empty() {
                answer.push(if new_paragraph { '\n' } else { ' ' });
            }
            answer.push_str(shown);
            new_paragraph = false;
        }
    }
    if cut {
        answer.push_str(" …");
    }
    Some(Panel { question: asked.trim_start().trim_start_matches("/btw").trim().to_string(), answer, request })
}

/// Only the panel at work, no answer yet ("✻ Answering…", "· Thinking…").
pub fn at_work(answer: &str) -> bool {
    let a = answer.trim();
    a.is_empty() || (a.split_whitespace().count() <= 3 && a.ends_with('…') && a.chars().next().is_some_and(|c| !c.is_alphanumeric()))
}

/// hc, as the daemon itself (never as a session: from inside one, hc would
/// type the text as that session's message, `<hc from=…>`, and `/btw`
/// wouldn't be a command).
pub fn hc_plain(args: &[&str], limit: Duration) -> Result<hc::Output> {
    let mut cmd = Command::new(crate::config::hc_bin());
    cmd.args(args).env_remove("HC_TERMINAL_ID");
    hc::output_within(cmd, &format!("hc {}", args.first().copied().unwrap_or("")), limit)
}

/// What the transcript says of its turn, in a few sentences: the fallback.
pub fn from_transcript(name: &str, status: &str, p: Option<&Progress>, now: u64) -> String {
    let Some(p) = p else {
        return format!("{name} is {status}; the tower has read nothing of its turn yet.");
    };
    let mut out = vec![];
    if status == "working" {
        out.push(format!("{name} is working: {}.", progress::line(p, now)));
    } else {
        out.push(format!("{name} is {status}."));
    }
    if !p.items.is_empty() {
        let next: Vec<&str> = p.items.iter().filter(|i| i.status == "pending").map(|i| i.subject.as_str()).take(3).collect();
        let mut s = format!("Its task list: {} of {} done", p.done, p.items.len());
        if !next.is_empty() {
            s.push_str(&format!("; left: {}", next.join("; ")));
        }
        out.push(format!("{s}."));
    }
    if let Some(said) = &p.said {
        out.push(format!("Its latest words: \"{said}\""));
    }
    out.join(" ")
}

/// `tower progress <session> [question]`: asked aside, or read from its
/// transcript. `by`: who asks (user, brain, phone), kept with it. `from`:
/// the session it is asked in, for an answer that comes late.
pub fn ask(session: &str, question: &str, by: &str, from: Option<&str>) -> Result<Value> {
    let Some(t) = hc::get(session) else { bail!("no session {session}") };
    let address = t["address"].as_str().unwrap_or(session).to_string();
    let name = hc::spoken_name(&t);
    let status = hc::status_word(&t).unwrap_or_else(|| "starting".into());
    let app = hc::agent_app(&t).unwrap_or_default();
    let now = crate::history::now_ms();
    let question = Some(question.trim()).filter(|q| !q.is_empty()).unwrap_or(DEFAULT_QUESTION).to_string();
    let progress = super::running::progress_of(&address).or_else(|| super::running::reader_of(&address).and_then(|r| r.progress(None, now))).map(|mut p| {
        p.line = progress::line(&p, now);
        p
    });
    record(&address, &question, &format!("asked:{by}"));
    let (via, answer, why) = if status == "working" && app == "claude-code" {
        match super::aside::ask(&address, &question, from.filter(|f| *f != address)) {
            Ok(a) => ("btw", a, None),
            Err(why) => ("transcript", from_transcript(&name, &status, progress.as_ref(), now), Some(why)),
        }
    } else {
        let why = if status != "working" { format!("it isn't working ({status}): nothing to ask aside") } else { format!("it runs {}, which has no /btw", if app.is_empty() { "no agent the tower knows" } else { &app }) };
        ("transcript", from_transcript(&name, &status, progress.as_ref(), now), Some(why))
    };
    record(&address, &answer, via);
    eprintln!("[progress] {address} ({name}) asked by {by}, answered by {via}{}", why.as_ref().map(|w| format!(" ({w})")).unwrap_or_default());
    Ok(json!({
        "session": address, "name": name, "status": status, "asked": question,
        "via": via, "answer": answer, "why": why, "progress": progress,
    }))
}

/// Into the history, as the session's (`progress`): the question
/// (`asked:<by>`) and its answer (`btw` or `transcript`), shown in its thread.
pub fn record(address: &str, text: &str, status: &str) {
    if cfg!(test) {
        return;
    }
    crate::history::record_session_as("progress", address, text, Some(status), true);
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The answer of the panel on `screen`, if it shows one.
    fn btw_answer(screen: &str) -> Option<String> {
        panel(screen).map(|p| p.answer)
    }

    /// The overlay as a working session showed it (Claude Code 2.1.325, read through Herdr).
    const SCREEN: &str = "✽ Counting lines in src/browsers.rs… (30s · ↓ 2.8k tokens)
  ⎿  ✔ Count the Rust files in src
     ◼ Count the lines in src/browsers.rs
▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
    /btw how is it going? one line: which item are you on and what is left
      I'm on item 2: src/browsers.rs doesn't exist, so that line count failed. Item 1 is done (66 Rust files in src), and items 3–5 (build-cache wait, tests in src/brain.rs, one-line summary) are
      left; the harness also blocked the sleep 45 waits.
    ↑/↓ to scroll · c to copy · f to fork · Esc to close";

    #[test]
    fn the_btw_answer_is_read_off_the_overlay() {
        assert_eq!(
            btw_answer(SCREEN).as_deref(),
            Some("I'm on item 2: src/browsers.rs doesn't exist, so that line count failed. Item 1 is done (66 Rust files in src), and items 3–5 (build-cache wait, tests in src/brain.rs, one-line summary) are left; the harness also blocked the sleep 45 waits.")
        );
        // No overlay (closed, or never opened): nothing, and no Esc.
        assert_eq!(btw_answer("✽ Counting… (30s)\n❯ \n  ⏸ manual mode on"), None);
        // A /btw in its scrollback with no overlay under it isn't one.
        assert_eq!(btw_answer("❯ /btw old question\n⏺ an answer\n❯ "), None);
        // While it answers.
        assert!(at_work("✻ Answering…") && !at_work("I'm on item 2.") && !at_work("- Heron, blue - Tern, red …"));
        assert_eq!(btw_answer("▔▔▔▔▔▔\n    /btw how is it going?\n\n    ↑/↓ to scroll · Esc to close").as_deref(), Some(""));
    }

    /// The overlay as Claude Code 2.1.355 draws it: `footer` in small
    /// letters, the question cut at the edge, those asked before above it.
    pub fn drawn(before: &[&str], question: &str, body: &str, footer: &str) -> String {
        let before: String = before.iter().map(|q| format!("  /btw {q}\n")).collect();
        format!("❯ Paint the boat shed.\n\n  Ran 1 shell command\n\n✻ Painting… (12s · ↓ 86 tokens)\n▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n{before}  /btw {question}\n\n{body}\n\n  {footer}\n")
    }

    #[test]
    fn the_overlay_is_read_as_claude_code_draws_it_now() {
        let one = drawn(&[], "How is it going? In two or three short sen…", "    The doors are done, and the roof is drying.\n    The windows are left.", "c to copy · f to fork · esc to close");
        assert_eq!(btw_answer(&one).as_deref(), Some("The doors are done, and the roof is drying. The windows are left."));
        // Asked more than once: the last one is the one it answers.
        let two = drawn(&["is the roof tight?"], "and the doors?", "    Both hang.", "tab to browse · c to copy · f to fork · x to clear history · esc to close");
        assert_eq!(btw_answer(&two).as_deref(), Some("Both hang."));
        let writing = drawn(&["is the roof tight?"], "and the doors?", "    ✳ Answering…", "tab to browse · x to clear history · esc to close");
        assert!(at_work(&btw_answer(&writing).unwrap()));
    }

    /// From the seventh on, the questions before it are cut, and a line above
    /// them says how many.
    #[test]
    fn a_panel_is_read_however_many_were_asked_before() {
        let five = ["one?", "two?", "three?", "four?", "five?"];
        let shown = drawn(&five, "is the roof tight?", "    It is.", "c to copy · f to fork · esc to close");
        let cut = shown.replacen("  /btw one?\n", "  (+12 earlier /btw)\n  /btw one?\n", 1);
        assert_ne!(shown, cut);
        let read = Some(Panel { question: "is the roof tight?".into(), answer: "It is.".into(), request: false });
        assert_eq!((panel(&shown), panel(&cut)), (read.clone(), read));
        // Only that line, and only with a question under it.
        assert_eq!(panel(&shown.replacen("  /btw one?\n", "  Shortcuts\n  /btw one?\n", 1)), None);
        assert_eq!(panel("▔▔▔▔▔▔▔▔\n  (+12 earlier /btw)\n    It is.\n\n  esc to close"), None);
    }

    /// An Esc for an overlay that isn't there would stop the session's turn.
    #[test]
    fn words_about_the_overlay_are_no_overlay() {
        let shown = drawn(&[], "is the roof tight?", "    It is.", "c to copy · f to fork · esc to close");
        assert!(btw_answer(&shown).is_some());
        // The conversation quotes one, and the session works on under it.
        assert_eq!(btw_answer(&format!("{shown}\n✻ Painting… (30s)\n❯ \n  ⏵⏵ auto mode on · esc to interrupt")), None);
        // Its words without its edge, or an edge of another panel.
        assert_eq!(btw_answer("⏺ Type this:\n  /btw is the roof tight?\n    It is.\n  esc to close"), None);
        assert_eq!(btw_answer("  /btw is the roof tight?\n▔▔▔▔▔▔▔▔\n  Shortcuts\n    ? for help\n  esc to close"), None);
    }

    /// The panel's own words are no part of the answer: what waits behind it
    /// is said, and so is that the answer goes on below what the window shows.
    #[test]
    fn what_the_panel_says_itself_is_no_answer() {
        let behind = drawn(&[], "is the roof tight?", "    It is.\n    All of it.\n\n  A request is waiting for your answer. It shows once this panel closes.", "c to copy · f to fork · esc to close");
        assert_eq!(panel(&behind), Some(Panel { question: "is the roof tight?".into(), answer: "It is. All of it.".into(), request: true }));
        let long = drawn(&["and the doors?"], "name forty boats, one per line, each with its col…", "    1. Heron - blue\n\n    2. Tern - red                    ↓", "↑/↓ to scroll · c to copy · f to fork · esc to close");
        assert_eq!(panel(&long), Some(Panel { question: "name forty boats, one per line, each with its col…".into(), answer: "1. Heron - blue\n2. Tern - red …".into(), request: false }));
        // An answer that says such words itself asks nothing.
        let said = drawn(&[], "what now?", "    A request is waiting for your answer.", "esc to close");
        assert!(!panel(&said).unwrap().request);
    }

    #[test]
    fn the_fallback_says_the_line_the_list_and_its_words() {
        let mut r = crate::progress::Reader::default();
        let line = |v: Value| v.to_string();
        r.read(
            &[
                line(json!({"type":"user","timestamp":"2026-11-14T05:00:00.000Z","message":{"content":"go"}})),
                line(json!({"type":"assistant","timestamp":"2026-11-14T05:00:01.000Z","message":{"content":[{"type":"tool_use","id":"a","name":"TodoWrite","input":{"todos":[
                    {"content":"Read","status":"completed","activeForm":"Reading"},{"content":"Fix","status":"in_progress","activeForm":"Fixing"},{"content":"Test","status":"pending","activeForm":"Testing"}]}}]}})),
                line(json!({"type":"assistant","timestamp":"2026-11-14T05:00:02.000Z","message":{"content":[{"type":"text","text":"Fixing the parser now."}]}})),
            ]
            .join("\n"),
        );
        let now = crate::releases::ms_of_iso("2026-11-14T05:03:00Z").unwrap();
        let p = r.progress(None, now);
        assert_eq!(
            from_transcript("api", "working", p.as_ref(), now),
            "api is working: step 2 of 3: fixing · 3 min in · last update 2 min ago. Its task list: 1 of 3 done; left: Test. Its latest words: \"Fixing the parser now.\""
        );
        assert_eq!(from_transcript("api", "done", None, now), "api is done; the tower has read nothing of its turn yet.");
    }
}
