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

/// Where what is typed at a session's terminal goes while its side chat stands there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Typing {
    /// Into the session, as if no chat stood there.
    Session,
    /// Into the chat: the session never gets it.
    Chat,
    /// Its footer isn't one that is known, or its box says something else: nobody can tell.
    Unknown,
}

/// A session's side chat: where Claude Code has it (from 2.1.353 on, not for
/// everybody), `/btw` is asked and answered in it instead of a panel. A
/// session has one, every question goes into the same, and it stays until
/// somebody closes it. The typing stays in it as well after a question.
///
/// Esc never closes it. While the typing goes to the session, an Esc stops
/// its turn; so nothing here is ever a reason for one.
#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    /// Each question that shows, and its answer so far. (No question: it is scrolled away over its answer.)
    pub said: Vec<(String, String)>,
    /// So many rows are scrolled away over what shows, and under it.
    pub over: usize,
    pub under: usize,
    /// An answer is being written.
    pub coming: bool,
    pub typing: Typing,
    /// Something is half typed in its own box.
    pub draft: bool,
    /// Something of the session's waits behind that, and doesn't show before the typing is given back.
    pub request: bool,
}

/// What its box says while nothing is typed in it.
const EMPTY_BOX: &str = "Ask a side question";

/// The side chat `screen` shows, if it shows one.
///
/// It stands right of the session behind a border that begins in the first
/// row, or, in a narrow window, in a frame over the input box. Its own box
/// (`❯` under a rule) is the last thing in it, with one line under that. A
/// column without such a box (a plan's, a mod's) is none.
pub fn chat(screen: &str) -> Option<Chat> {
    let own = crate::questions::own_side(screen);
    let last: Vec<&str> = own.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let rows: Vec<&str> = screen.lines().collect();
    let framed = frame(&rows).map(|at| within(&rows, &at));
    let mut chat = crate::questions::columns(screen).into_iter().chain(framed).find_map(|rows| in_chat(&rows)).or_else(|| its_last_line(&rows))?;
    chat.request = chat.typing != Typing::Session && last.iter().rev().take(6).any(|l| l.starts_with("Waiting for your answer"));
    Some(chat)
}

/// `screen` without the side chat on it, whose typing goes to the session (`chat`): the session's own rows.
pub fn without_chat(screen: &str) -> String {
    let own = crate::questions::own_side(screen);
    let rows: Vec<&str> = own.lines().collect();
    let away = frame(&rows).filter(|at| in_chat(&within(&rows, at)).is_some()).unwrap_or_default();
    rows.iter().enumerate().filter(|(i, _)| !away.contains(i)).map(|(_, l)| *l).collect::<Vec<_>>().join("\n")
}

/// A chat's last line behind a border low on the screen, and no chat that can be made out around it (a window too low
/// for one, another frame under it): there is one, and nobody can tell what takes the typing. Never "no chat".
fn its_last_line(rows: &[&str]) -> Option<Chat> {
    let its = |l: &str| l.trim_end().trim_end_matches('│').rsplit_once('│').is_some_and(|(_, l)| of_a_chat(l));
    rows.iter().rev().filter(|l| !l.trim().is_empty()).take(12).any(|l| its(l)).then(unclear)
}

/// The rows of the last frame that begins at the screen's left edge, both edges with it. (What a session prints is
/// further in. In a narrow window the chat's stands over the input box.)
fn frame(rows: &[&str]) -> Option<std::ops::Range<usize>> {
    let edge = |l: &str, from: char, to: char| l.starts_with(from) && l.trim_end().ends_with(to);
    let end = rows.iter().rposition(|l| edge(l, '╰', '╯'))?;
    let top = rows[..end].iter().rposition(|l| !edge(l, '│', '│')).filter(|i| edge(rows[*i], '╭', '╮'))?;
    Some(top..end + 1)
}

/// What stands in the frame at `at`, without its borders.
fn within<'a>(rows: &[&'a str], at: &std::ops::Range<usize>) -> Vec<&'a str> {
    let inside = |l: &'a str| l.trim_end().strip_prefix('│').and_then(|l| l.strip_suffix('│')).unwrap_or(l);
    rows[at.start + 1..at.end - 1].iter().map(|l| inside(l)).collect()
}

/// How a chat's last line begins, and what else it says.
const FOR_SESSION: &str = "ctrl+x tab to type here";
const GO_BACK: &str = "esc to go back";
const STOP: &str = "esc to stop";
const OF_SESSION: [&str; 1] = ["/btw to hide"];
const OF_CHAT: [&str; 2] = ["ctrl+x c/f/s to copy/fork/send", "ctrl+x x to close"];

/// `l` says something that only a chat's last line says.
fn of_a_chat(l: &str) -> bool {
    let its = |p: &str| matches!(p, FOR_SESSION | GO_BACK | STOP) || OF_SESSION.contains(&p) || OF_CHAT.contains(&p);
    l.split('·').map(str::trim).any(its)
}

/// A chat of which nobody can tell what is in it, nor what takes the typing.
fn unclear() -> Chat {
    Chat { said: vec![], over: 0, under: 0, coming: false, typing: Typing::Unknown, draft: false, request: false }
}

/// Where the typing goes by a chat's `footer`, and whether an answer is being written.
fn footed(footer: &str) -> (Typing, bool) {
    let mut parts = footer.split('·').map(str::trim);
    let first = parts.next().unwrap_or("");
    let mut known = |all: &[&str]| parts.all(|p| all.contains(&p));
    match first {
        FOR_SESSION if known(&OF_SESSION) => (Typing::Session, false),
        GO_BACK if known(&OF_CHAT) => (Typing::Chat, false),
        STOP if known(&OF_CHAT) => (Typing::Chat, true),
        _ => (Typing::Unknown, false),
    }
}

/// "↑ 1 more · ↓ 6 more": so many rows over what shows, and under it. A number that can't be read ("1.2k") is a lot.
fn scrolled(l: &str) -> Option<(usize, usize)> {
    let (mut over, mut under) = (0, 0);
    for part in l.split('·').map(str::trim) {
        let n = |arrow: char| {
            let n = part.strip_prefix(arrow)?.trim().split_once(" more")?.0;
            n.starts_with(|c: char| c.is_ascii_digit()).then(|| n.replace(',', "").parse::<usize>().unwrap_or(A_LOT))
        };
        match (n('↑'), n('↓')) {
            (Some(n), _) => over = n,
            (_, Some(n)) => under = n,
            _ => return None,
        }
    }
    Some((over, under))
}

/// The chat in `rows` (without their border), if it is one.
fn in_chat(rows: &[&str]) -> Option<Chat> {
    let end = rows.iter().rposition(|l| !l.trim().is_empty())?;
    let rule = |l: &str| l.trim().chars().count() >= 10 && l.trim().chars().all(|c| c == '─');
    let Some(at) = rows[..end].iter().rposition(|l| l.trim_start().starts_with('❯')).filter(|i| *i > 0 && rule(rows[i - 1])) else {
        // (Its last line, and no box that is known over it: nobody can tell what takes the typing. Never "no chat".)
        return of_a_chat(rows[end]).then(unclear);
    };
    // (All rows of its box, down to a rule under it: the first one can be empty with words under it. The mark of the
    // one that takes the typing stands at the end of any.)
    let mut here = false;
    let mut words = vec![];
    for (i, l) in rows[at..end].iter().take_while(|l| !rule(l)).enumerate() {
        let l = if i == 0 { l.trim().trim_start_matches('❯') } else { l.trim() };
        let l = l.strip_suffix('⏎').inspect(|_| here = true).unwrap_or(l).trim();
        if !l.is_empty() {
            words.push(l);
        }
    }
    let typed = words.join(" ");
    let (says, mut coming) = footed(rows[end].trim());
    let typing = if (says == Typing::Chat) == here { says } else { Typing::Unknown };
    let (mut said, mut over, mut under): (Vec<(String, String)>, usize, usize) = (vec![], 0, 0);
    // What the last row belongs to: a question, an answer, or neither (a tool's line).
    enum On {
        Question,
        Answer,
        Else,
    }
    let (mut on, mut gap) = (On::Answer, false);
    for l in &rows[..at - 1] {
        let t = l.trim();
        // (Its cross stands in the first row.)
        if t.is_empty() || t == "✕" {
            gap = true;
            continue;
        }
        if let Some((o, u)) = scrolled(t) {
            (over, under) = (o, u);
            continue;
        }
        if l.len() - l.trim_start().len() <= 1 {
            if let Some(q) = t.strip_prefix('❯') {
                said.push((q.trim().to_string(), String::new()));
                on = On::Question;
            } else if let Some(a) = t.strip_prefix('⏺').map(str::trim).filter(|a| !a_call(a)) {
                // (What it wrote before it used a tool is no answer yet: the last one counts.)
                match said.last_mut() {
                    Some(last) => last.1 = a.to_string(),
                    None => said.push((String::new(), a.to_string())),
                }
                on = On::Answer;
            } else {
                coming |= at_work(t);
                on = On::Else;
            }
        } else {
            if said.is_empty() {
                said.push(Default::default());
            }
            let last = said.last_mut()?;
            match on {
                On::Question => last.0.extend([" ", t]),
                On::Answer => {
                    if !last.1.is_empty() {
                        last.1.push(if gap || an_item(t) { '\n' } else { ' ' });
                    }
                    last.1.push_str(t);
                }
                On::Else => {}
            }
        }
        gap = false;
    }
    Some(Chat { said, over, under, coming, typing, draft: !typed.is_empty() && typed != EMPTY_BOX, request: false })
}

/// "Read(shed.md)": a tool it used on its way to the answer.
fn a_call(l: &str) -> bool {
    l.ends_with(')') && l.split_once('(').is_some_and(|(name, _)| name.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// A list's next line: one of its own, also when no empty one stands over it.
fn an_item(l: &str) -> bool {
    let number = l.trim_start_matches(|c: char| c.is_ascii_digit());
    l.starts_with("- ") || l.starts_with("• ") || number.len() < l.len() && number.starts_with(". ")
}

/// More rows than anybody counts.
const A_LOT: usize = 100_000;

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

    pub const IN_SESSION: &str = "ctrl+x tab to type here · /btw to hide";
    pub const IN_CHAT: &str = "esc to go back · ctrl+x c/f/s to copy/fork/send";
    pub const COMING: &str = "esc to stop · ctrl+x x to close";

    /// A session at rest with its side chat right of it, as Claude Code 2.1.357 draws both at 144 columns: `rows` over
    /// the chat's own box, and what stands in that (`None`: nothing). `left`: the session's own rows over its input box.
    pub fn beside(left: &[&str], rows: &[&str], typed: Option<&str>, footer: &str) -> String {
        let rule = "─".repeat(63);
        let mark = if footer.starts_with("esc to") { " ⏎" } else { "" };
        let mut right = vec![format!("{}✕", " ".repeat(61))];
        right.extend(rows.iter().map(|r| r.to_string()));
        right.resize(right.len().max(16), String::new());
        right.extend([rule.clone(), format!(" ❯ {}{mark}", typed.unwrap_or("Ask a side question")), rule, format!("   {footer}")]);
        let own = |i: usize| left.get(i).copied().unwrap_or("");
        let wide = "─".repeat(144);
        let column: String = right.iter().enumerate().map(|(i, r)| format!("{}{}│{r}\n", own(i), " ".repeat(80 - own(i).chars().count()))).collect();
        format!("{column}{wide}\n❯ \n{wide}\n  ⏸ manual mode on · ? for shortcuts · ← for agents\n")
    }

    /// The same in a window of 90 columns: the chat stands in a frame over the input box.
    pub fn framed(left: &[&str], rows: &[&str], typed: Option<&str>, footer: &str) -> String {
        let mark = if footer.starts_with("esc to") { " ⏎" } else { "" };
        let mut inside: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        inside.extend([format!(" {}", "─".repeat(86)), format!(" ❯ {}{mark}", typed.unwrap_or("Ask a side question")), format!("   {footer}")]);
        let own: String = left.iter().map(|l| format!("{l}\n")).collect();
        let framed: String = inside.iter().map(|l| format!("│{l}{}│\n", " ".repeat(88 - l.chars().count()))).collect();
        let wide = "─".repeat(90);
        format!("{own}\n╭{}✕─╮\n{framed}╰{}╯\n\n{wide}\n❯ \n{wide}\n  ⏸ manual mode on · ? for shortcuts\n", "─".repeat(86), "─".repeat(88))
    }

    /// `shown` with `words` half typed in the session's own box.
    pub fn half_typed(shown: &str, words: &str) -> String {
        let at = shown.rfind("\n❯ \n").expect("its own box");
        format!("{}\n❯ {words}\n{}", &shown[..at], &shown[at + "\n❯ \n".len()..])
    }

    /// Signs that a terminal draws two columns wide, whatever their parts add up to, stand in the session's rows: the
    /// chat beside them is seen all the same.
    #[test]
    fn a_side_chat_is_seen_beside_signs_of_several_parts() {
        for (sign, n) in [("👨‍👩‍👧", 1), ("👍🏽", 2), ("⚠️", 3), ("1️⃣", 3), ("✅", 3)] {
            let plain = "x".repeat(2 * n);
            let shown = beside(&["❯ paint the shed", "", "", "", "", "", "", "", "", "", &plain], &ROOF, None, IN_CHAT).replace(&plain, &sign.repeat(n));
            let c = chat(&shown).unwrap_or_else(|| panic!("{sign} {n}: no chat"));
            assert_eq!((c.typing, c.said.len()), (Typing::Chat, 1), "{sign} {n}");
        }
    }

    /// A chat that can't be made out is never none: a window too low for one, another frame under it. Words about one
    /// further up are none.
    #[test]
    fn a_side_chat_that_cant_be_made_out_is_there_all_the_same() {
        let all = beside(&[], &ROOF, None, IN_CHAT);
        let lines: Vec<&str> = all.lines().collect();
        let end = lines.iter().position(|l| l.starts_with("────")).unwrap();
        for rows in [2, 4, 7] {
            assert_eq!(chat(&lines[end - rows..].join("\n")).map(|c| c.typing), Some(Typing::Unknown), "{rows} rows");
        }
        assert_eq!(chat(&lines[end - 9..].join("\n")).map(|c| c.typing), Some(Typing::Chat));
        for footer in [IN_CHAT, IN_SESSION, "esc to go back · something new"] {
            let one = framed(&[], &ROOF, None, footer);
            let wide = "─".repeat(90);
            let at = one[..one.rfind(&wide).unwrap()].rfind(&wide).unwrap();
            let under = format!("╭{0}╮\n│ a tip{1}│\n╰{0}╯\n", "─".repeat(88), " ".repeat(82));
            assert_eq!(chat(&format!("{}{under}{}", &one[..at], &one[at..])).map(|c| c.typing), Some(Typing::Unknown), "{footer}");
        }
        let far = format!("│ key │ {IN_CHAT} │\n{}", (0..12).map(|i| format!("row {i}\n")).collect::<String>());
        assert_eq!(chat(&far), None);
        assert_eq!(chat(&format!("The line says \"{IN_CHAT}\".\n")), None, "behind no border");
    }

    /// All rows of the chat's box count, the first one empty or not, and the mark at the end of any.
    #[test]
    fn what_is_typed_in_a_side_chat_is_read_in_all_its_rows() {
        for (rows, typing) in [
            (" ❯ ⏎\n   and the door", Typing::Chat),
            (" ❯ \n   and the door ⏎", Typing::Chat),
            (" ❯ \n\n   and the door ⏎", Typing::Chat),
            (" ❯ is the door shut and ⏎\n   who has the key", Typing::Chat),
            (" ❯ is the door shut and\n   who has the key ⏎", Typing::Chat),
            (" ❯ is the door shut and\n   who has the key", Typing::Unknown),
        ] {
            let one = framed(&[], &ROOF, None, IN_CHAT);
            let row = one.lines().find(|l| l.contains("Ask a side question")).unwrap();
            let more: String = rows.lines().map(|r| format!("│{r}{}│\n", " ".repeat(88 - r.chars().count()))).collect();
            let c = chat(&one.replace(&format!("{row}\n"), &more)).unwrap();
            assert_eq!((c.typing, c.draft, c.said.len()), (typing, true, 1), "{rows}");
        }
        let c = chat(&beside(&[], &ROOF, None, IN_CHAT)).unwrap();
        assert!(!c.draft, "the rule under it isn't typed");
    }

    #[test]
    fn rows_out_of_sight_are_counted_or_a_lot() {
        for (says, is) in [
            ("↑ 24 more", Some((24, 0))),
            ("↑ 1,204 more · ↓ 3 more", Some((1204, 3))),
            ("↑ 1.2k more", Some((A_LOT, 0))),
            ("↓ 2k more", Some((0, A_LOT))),
            ("↑ 24 more lines", Some((24, 0))),
            ("↑ and more", None),
            ("the tide is ↑ 3 more", None),
        ] {
            assert_eq!(scrolled(says), is, "{says}");
        }
    }

    pub const ROOF: [&str; 5] = ["", " ❯ is the roof tight?", "", " ⏺ The roof is tight. The doors hang, and the windows are", "   left."];

    /// Both layouts of the side chat, and every footer it was seen with: who gets what is typed. One that isn't known,
    /// or whose box says something else, is a chat all the same.
    #[test]
    fn a_side_chat_says_who_gets_what_is_typed() {
        use Typing::*;
        let known = [
            (IN_SESSION, Session, false),
            ("ctrl+x tab to type here", Session, false),
            (IN_CHAT, Chat, false),
            ("esc to go back · ctrl+x x to close", Chat, false),
            ("esc to go back · ctrl+x c/f/s to copy/fork/send · ctrl+x x to close", Chat, false),
            (COMING, Chat, true),
            ("esc to stop · ctrl+x c/f/s to copy/fork/send", Chat, true),
            ("esc to leave it · ctrl+x x to close", Unknown, false),
            ("ctrl+x tab to type here · enter to send it to both", Unknown, false),
            ("tab to type here", Unknown, false),
        ];
        for draw in [beside, framed] {
            for (footer, typing, coming) in known {
                let c = chat(&draw(&["❯ paint the shed"], &ROOF, None, footer)).unwrap_or_else(|| panic!("{footer}"));
                assert_eq!((c.typing, c.coming, c.draft, c.request), (typing, coming, false, false), "{footer}");
                assert_eq!(c.said, [("is the roof tight?".to_string(), "The roof is tight. The doors hang, and the windows are left.".to_string())], "{footer}");
                assert!(chat(&draw(&[], &ROOF, Some("and the door"), footer)).unwrap().draft, "{footer}");
            }
            // The mark in its box says where the typing goes as well.
            let other = draw(&[], &ROOF, None, IN_CHAT).replace(" ⏎", "  ");
            assert_eq!(chat(&other).unwrap().typing, Unknown);
            let other = draw(&[], &ROOF, None, IN_SESSION).replace("a side question", "a side question ⏎");
            assert_eq!(chat(&other).unwrap().typing, Unknown);
            // Its last line without a box that is known: nobody can tell either, and it isn't "no chat".
            for footer in [IN_CHAT, IN_SESSION, COMING] {
                let c = chat(&draw(&[], &ROOF, None, footer).replace(" ❯ Ask a side question", " > Ask a side question")).unwrap_or_else(|| panic!("{footer}"));
                assert_eq!((c.typing, c.said.len()), (Unknown, 0), "{footer}");
            }
        }
    }

    #[test]
    fn a_side_chat_is_read_with_all_that_shows_of_it() {
        let said = |rows: &[&str]| chat(&beside(&["❯ paint the shed", "│ a │ b │"], rows, None, IN_CHAT)).unwrap();
        let of = |c: &Chat| c.said.iter().map(|(q, a)| format!("{q} = {a}")).collect::<Vec<_>>();
        // A long question, a tool on the way, paragraphs, a list and a table of the chat's own.
        let c = said(&[
            "", " ❯ and how is it going? In two or three short sentences:", "   what is done so far.", "", " ⏺ Let me look.", " ⏺ Read(shed.md)", " ✘ Bash(ls) · failed", "", " ⏺ The doors hang.", "",
            "   The windows are left:", "   - north", "   - south", "", " ❯ /btw and the gate?", "", " ⏺ Sometimes.",
        ]);
        assert_eq!(of(&c), ["and how is it going? In two or three short sentences: what is done so far. = The doors hang.\nThe windows are left:\n- north\n- south", "/btw and the gate? = Sometimes."]);
        assert_eq!((c.over, c.under), (0, 0));
        // Scrolled: how much of it is away. An answer whose question is.
        let c = said(&[" ❯ name forty boats", "", " ⏺ 1. Heron", "   2. Tern", " ↑ 5 more · ↓ 14 more"]);
        assert_eq!((of(&c), c.over, c.under), (vec!["name forty boats = 1. Heron\n2. Tern".to_string()], 5, 14));
        let c = said(&["   3. Gull", " ❯ is that all?", " ⏺ Yes.", " ↑ 23 more"]);
        assert_eq!((of(&c), c.over, c.under), (vec![" = 3. Gull".to_string(), "is that all? = Yes.".to_string()], 23, 0));
        // Being answered.
        let c = said(&["", " ❯ is the roof tight?", "", " ✳ Answering…"]);
        assert!(c.coming && c.said[0].1.is_empty());
        assert!(!said(&["", " ❯ is the roof tight?", "", " ✘ Side chats are off for this session. /btw still works."]).coming);
    }

    /// What only looks like one: a plan beside the chat, a mod's column, words about it, and the panel of `/btw`.
    #[test]
    fn a_column_without_a_box_of_its_own_is_no_side_chat() {
        let with_box = beside(&[], &ROOF, None, IN_SESSION);
        let plan: String = with_box.replace(" ❯ Ask a side question", "   I need from you    ").replace(IN_SESSION, "→ to comment                          ");
        assert!(crate::questions::has_side(&plan) && chat(&plan).is_none(), "{plan}");
        let words = format!("⏺ Its last line says\n  {IN_CHAT}\n  ❯ Ask a side question ⏎\n{}\n❯ \n{}\n", "─".repeat(90), "─".repeat(90));
        assert!(chat(&words).is_none() && panel(&with_box).is_none());
        assert_eq!(chat(SCREEN), None);
        // The panel of `/btw` under a chat beside it: that is in front.
        let both = beside(&["· Painting… (7s)"], &ROOF, None, "ctrl+x tab to type here");
        let both = format!("{}{}\n  /btw is the door shut?\n    It is.\n\n  c to copy · f to fork · esc to close\n", both.split_once(&"─".repeat(144)).unwrap().0, "▔".repeat(144));
        assert_eq!(panel(&both).unwrap().answer, "It is.");
    }

    /// A prompt that comes up while something is half typed in the chat doesn't show.
    #[test]
    fn a_request_behind_a_half_typed_line_is_seen() {
        let waits = ["❯ paint the shed", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "  Waiting for your answer… · esc to go back"];
        assert!(chat(&beside(&waits, &ROOF, Some("and the door"), "esc to go back · ctrl+x x to close")).unwrap().request);
        assert!(!chat(&beside(&["❯ paint the shed"], &ROOF, Some("and the door"), IN_CHAT)).unwrap().request);
        // (The words alone, further up in the conversation, are none.)
        let said = ["Waiting for your answer is all that is left.", "", "", "", "", "", "", "", "a", "b", "c", "d", "e"];
        assert!(!chat(&beside(&said, &ROOF, None, IN_CHAT)).unwrap().request);
    }

    #[test]
    fn a_session_is_read_without_its_side_chat() {
        for draw in [beside, framed] {
            let own = without_chat(&draw(&["❯ paint the shed", "⏺ It is blue."], &ROOF, None, IN_SESSION));
            assert!(own.contains("❯ paint the shed\n⏺ It is blue.") && own.contains("⏸ manual mode on"), "{own}");
            assert!(!["roof", "✕", "ctrl+x", "╭", "╰", "Ask a side"].iter().any(|w| own.contains(w)), "{own}");
        }
    }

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
