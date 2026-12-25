//! Structured questions: what a blocked Claude Code or Codex session asks,
//! as data the panel and the phone can show, and answers given as data,
//! typed into the session's dialog for the user. The design is in
//! `docs/questions.md`.
//!
//! - **Reading** (`detect`): the session's screen (`hc read`) says which
//!   dialog is up, which tab is current and what is answered; for Claude
//!   Code's `AskUserQuestion` the session's transcript has the exact
//!   questions, options and multi-select flags, so every tab is known even
//!   before it is visited. A screen that can't be read gives no question set
//!   (the user answers as before: approve/refuse through the tower).
//! - **Answering** (`drive`): keys go in one step at a time, and after each
//!   one the screen is read again and checked; anything unexpected stops it
//!   and says what and where. Submitting happens only after the review tab
//!   shows every answer as asked.
//!
//! What the dialogs do with keys (measured on Claude Code 2.1.319, Codex
//! 0.164): on a single-choice tab a number moves the cursor and Enter picks
//! it and goes on; on a multi-choice tab a number ticks or unticks without
//! moving; Tab and Right go to the next tab; "Type something" takes pasted
//! text (Enter keeps it), and while the cursor is on typed text, numbers and
//! arrows go into the text: Up leaves it.

use unicode_width::UnicodeWidthStr;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// ---- the data ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Opt {
    pub label: String,
    pub description: String,
    /// The key that picks it in the dialog (`1`, `2`, ...).
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tab {
    /// The short header (`Database`), or what the prompt is (`Bash command`).
    pub title: String,
    pub question: String,
    /// The answers offered (without "Type something" / "Chat about this").
    pub options: Vec<Opt>,
    pub multi: bool,
    /// A typed answer is possible (Claude's "Type something").
    pub allows_other: bool,
    /// Already answered in the dialog (its tab is ticked in the tab bar):
    /// the user answered it there, or the tower's keys did.
    pub answered: bool,
    /// What it was answered with in the dialog, when the screen shows it
    /// (the review tab lists the answers; a multi-choice tab shows its
    /// ticks). Empty: not known, or not answered.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answer: String,
}

/// One recommended answer for a tab.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rec {
    pub label: String,
    pub why: String,
    pub choice: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabRecs {
    pub tab: usize,
    pub options: Vec<Rec>,
}

/// What the user saw of a text card, and could answer it with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Seen {
    pub title: String,
    pub tabs: Vec<Tab>,
    pub recommendations: Option<Vec<TabRecs>>,
}

/// What is said of a card once it comes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Coming {
    /// Its sentence (empty: nothing is said).
    pub line: String,
    /// Said also while no decision stands for it (`Asks::tells`).
    pub loud: bool,
    /// When it comes at the latest, by the tower's clock (after a restart: at once).
    #[serde(skip)]
    pub until_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionSet {
    /// Stable while the same questions show (recommendations stay with it).
    pub id: String,
    /// The session's address (`t3`).
    pub session: String,
    pub name: String,
    /// `claude-ask`, `claude-plan`, `claude-permission`, `codex-menu`.
    pub kind: String,
    /// One line: what it asks (`Which database should the app use?`, `Run touch /tmp/x?`).
    pub title: String,
    /// More to read: the command, the plan.
    pub detail: String,
    /// Only a part of the prompt could be read from its screen (`unread`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// A message's whole text (kind `text`), when `detail` holds only its
    /// end: what the card shows when the user asks for all of it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// What a permission prompt asks to use, as Herdr says it in full
    /// (`Update: /path/to/file`, `Bash: touch /tmp/x`; the screen may cut a
    /// long path): empty for the other kinds.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// What it asks, in a few general words, as the brain named it (`tower recommend --asks`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub asks: String,
    /// What the session was asked to do (its open job), for context.
    pub context: String,
    /// A Bash prompt's whole command, from the session's transcript (its
    /// pending call), when the screen shows it with its start scrolled away.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The folder that command runs in, and why the tower never says yes to
    /// it by itself, whatever it does (empty: nothing speaks against it).
    #[serde(skip)]
    pub dir: String,
    #[serde(skip)]
    pub held: String,
    /// What is its session's own in the temporary folders (`crate::calls::own`):
    /// read for a command that removes something.
    #[serde(skip)]
    pub own: crate::command::Own,
    /// What its command does, in plain words (`crate::command`), once read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub does: Option<crate::command::Says>,
    /// Its command is being read now.
    #[serde(skip)]
    pub reading: bool,
    pub tabs: Vec<Tab>,
    /// The tab the dialog shows (`tabs.len()`: the review/submit tab).
    pub current_tab: usize,
    /// `answering` (tabs to go), `review` (on the submit tab), `single` (no submit step).
    pub submit_state: String,
    /// Three per tab, from the tower's brain; `None` while it thinks.
    pub recommendations: Option<Vec<TabRecs>>,
    /// `open`, `answering` (keys going in), `answered`, `failed`.
    pub status: String,
    pub error: Option<String>,
    /// The questions came from the session's transcript (exact), not only its screen.
    pub exact: bool,
    pub at_ms: u64,
    /// `auto` (the tower answers it itself, with recommendation 1) or
    /// `escalate` (the user decides); `None` until the brain says.
    pub decision: Option<String>,
    /// Why: the brain's reason, or the rule that made it escalate.
    pub reason: String,
    /// What the tower answered for the user, when it did.
    pub answered_with: String,
    /// Its risk and confidence, and what they decided (`crate::scoring`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<crate::scoring::Scores>,
    /// The tower a text question is put to first (`tower-shop`): the one whose
    /// instruction its turn was on (`Asks::put_to`). Empty: nobody's but the user's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub asks_tower: String,
    /// That tower passed it on to the user of its own accord, and no rule
    /// would have kept it for them (`kept`): the tower may take it back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub passed_on: bool,
    /// The set this one replaces: the same dialog, read again (its question
    /// on a tab is known now, say). Its card carries on as this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// Where it is in its life (`daemon::card`): `status`, `decision` and
    /// `error` are its words on the wire, written from it.
    #[serde(skip)]
    pub state: crate::daemon::card::SetState,
    /// The user's, but nobody is shown it yet: its answers are being read
    /// (`Asks::comes`), since the answers of a card they can see never change.
    #[serde(skip)]
    pub coming: Option<Coming>,
    /// What its card said before a tower that was asked first answered it
    /// late: what stands on it again when that answer doesn't go in.
    #[serde(skip)]
    pub seen: Option<Box<Seen>>,
    /// The user's answer went in, and it is open again all the same (it never arrived, or they
    /// gave another one): theirs alone. No tower answers it any more, and no restart closes it
    /// because its session works. (Not for one they took back.)
    #[serde(skip)]
    pub answered_once: bool,
    /// When the session's terminal was made: the set is for that terminal
    /// (an address can come back for another one).
    #[serde(skip)]
    pub created_ms: Option<u64>,
    /// The Herdr space its session is in: what it asks is one decision per
    /// space (`decisions`).
    #[serde(skip)]
    pub space: Option<String>,
}

/// The same question on both: its title, wording, kind and options (a
/// question not read yet is never the same).
pub fn same_tab(a: &Tab, b: &Tab) -> bool {
    !a.question.trim().is_empty()
        && a.title == b.title
        && same_question(&a.question, &b.question)
        && a.multi == b.multi
        && a.allows_other == b.allows_other
        && a.options.iter().map(|o| &o.label).eq(b.options.iter().map(|o| &o.label))
}

/// `new` is `old`'s dialog read again: the same session, kind and tabs (by
/// title), whatever more is known of their questions now. A menu (a
/// permission, a plan, Codex's approval) is about one command or plan: the
/// next one, after the user answered this one in the terminal, is another,
/// also when the lines that show of it are the same (`another_command`).
pub fn redrawn(old: &QuestionSet, new: &QuestionSet) -> bool {
    old.session == new.session
        && old.kind == new.kind
        && old.tabs.iter().map(|t| &t.title).eq(new.tabs.iter().map(|t| &t.title))
        && (old.kind == "claude-ask" || same_words(&old.detail, &new.detail) && !another_command(old, new))
}

/// The whole command of both is known, and it isn't the same. (A prompt too
/// tall for its terminal shows only its end, and two can end the same.)
pub fn another_command(a: &QuestionSet, b: &QuestionSet) -> bool {
    !a.command.is_empty() && !b.command.is_empty() && a.command != b.command
}

/// An answer given to `old` is for the command `new` asks about, as far as
/// both can be read. Where one of them isn't known, by the lines that show:
/// the same but for the countdown, and not one more. In doubt it isn't: it is
/// given again then, to what shows.
pub fn same_command(old: &QuestionSet, new: &QuestionSet) -> bool {
    match (old.command.is_empty(), new.command.is_empty()) {
        _ if old.kind == "claude-ask" => true,
        (false, false) => old.command == new.command,
        // (Only its end was there to read for whoever answered, and all of it is now: they see that first.)
        (true, false) if new.cut => false,
        _ => !command_lost(old, new) && steady(&old.detail).trim() == steady(&new.detail).trim(),
    }
}

/// The command of `old` is known and that of `new` isn't found, and only the
/// end of it shows: the next prompt can stand there already, before its
/// session's transcript has it.
pub fn command_lost(old: &QuestionSet, new: &QuestionSet) -> bool {
    !old.command.is_empty() && new.command.is_empty() && new.cut
}

/// Two readings of a prompt say the same but for its countdown.
fn same_words(a: &str, b: &str) -> bool {
    steady(a).trim() == steady(b).trim() || moved_up(a, b) || moved_up(b, a)
}

/// `gone` may be `counts` once its countdown is gone, where the terminal is
/// too low for all of it: what stood over the countdown moved
/// down into its place, and a few more lines of the command's start show. All
/// that was there still is, in the same order. Not for any other line that is
/// new. The next prompt can look like that too: its card goes on by this, an
/// answer doesn't (`same_command`).
fn moved_up(counts: &str, gone: &str) -> bool {
    let Some((its, _)) = countdown(counts).filter(|_| countdown(gone).is_none()) else { return false };
    let lines = |s: &str| s.lines().map(ungutter).filter(|l| !l.is_empty()).map(String::from).collect::<Vec<_>>();
    let (was, now) = (lines(&steady(counts)), lines(gone));
    // (Its own lines, and the empty one over them.)
    !was.is_empty() && now.len() > was.len() && now.len() - was.len() <= its.len() + 1 && now.ends_with(&was)
}

/// `new` is `old`'s dialog read again and asks nothing else: what could be
/// read of a question both times is the same. (`redrawn` goes by the tabs'
/// titles, and the session's next dialog can have the same ones.) A prompt
/// that shows more by now is it only by its command, as for an answer.
pub fn same_dialog(old: &QuestionSet, new: &QuestionSet) -> bool {
    let unread = |a: &Tab, b: &Tab| a.question.trim().is_empty() || b.question.trim().is_empty();
    let no_options = |a: &Tab, b: &Tab| (a.options.is_empty() || b.options.is_empty()) && same_question(&a.question, &b.question);
    redrawn(old, new) && same_command(old, new) && (old.kind != "claude-ask" || old.tabs.iter().zip(&new.tabs).all(|(a, b)| unread(a, b) || no_options(a, b) || same_tab(a, b)))
}

/// Answers given to `old` are good for `new`: it is the same dialog, about the
/// same command, and every tab they answer asks just what it asked (so nobody
/// answers a question they didn't see).
pub fn answers_still_fit(old: &QuestionSet, new: &QuestionSet, answers: &[Answer]) -> bool {
    redrawn(old, new) && same_command(old, new) && answers.iter().all(|a| matches!((old.tabs.get(a.tab), new.tabs.get(a.tab)), (Some(o), Some(n)) if same_tab(o, n)))
}

// ---- reading the screen ----

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScreenOpt {
    pub n: usize,
    pub label: String,
    pub description: String,
    /// Multi-choice: ticked or not.
    pub checked: Option<bool>,
    pub cursor: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Screen {
    /// `ask`, `review`, `permission`, `plan`, `codex`, or `menu` (a dialog
    /// it doesn't know by its question: numbered options and `Esc to cancel`).
    pub kind: String,
    /// The tab bar: (title, answered); empty without one.
    pub tabs: Vec<(String, bool)>,
    /// The tab bar has arrows and a Submit tab (several questions).
    pub has_submit: bool,
    pub question: String,
    pub options: Vec<ScreenOpt>,
    /// The review tab warns that not every question is answered.
    pub unanswered: bool,
    /// The review tab's lines (questions and answers).
    pub review: Vec<String>,
    pub detail: String,
    /// Not all of the dialog is there to read: its start has scrolled away,
    /// or something else stands beside it.
    pub cut: bool,
}

impl Screen {
    pub fn cursor(&self) -> Option<usize> {
        self.options.iter().find(|o| o.cursor).map(|o| o.n)
    }
    pub fn option(&self, n: usize) -> Option<&ScreenOpt> {
        self.options.iter().find(|o| o.n == n)
    }
}

fn is_rule(l: &str) -> bool {
    let t = l.trim();
    t.chars().count() > 10 && t.chars().all(|c| matches!(c, '─' | '━' | '▔' | '╌' | '-'))
}

/// Whether line `l` holds the key hint `hint` (given in lower case), in
/// either case: Claude Code 2.1.341 put its dialogs' hints in lower case
/// ("enter to confirm · esc to cancel", once "Enter to confirm · Esc to cancel").
fn has_hint(l: &str, hint: &str) -> bool {
    l.to_lowercase().contains(hint)
}

/// A dialog's footer of key hints, under its options.
fn is_footer(l: &str) -> bool {
    let t = l.trim().to_lowercase();
    t.starts_with("enter to select")
        || t.starts_with("press enter to confirm")
        || has_hint(&t, "esc to cancel")
        || t.starts_with("ctrl+g to edit")
}

/// `❯ 3. [✔] Label` -> (cursor, 3, Some(true), "Label").
fn option_line(l: &str) -> Option<(bool, usize, Option<bool>, String)> {
    let t = l.trim_start();
    let (cursor, t) = match t.chars().next() {
        Some('❯') | Some('›') | Some('>') => (true, t[t.char_indices().nth(1).map(|(i, _)| i).unwrap_or(t.len())..].trim_start()),
        _ => (false, t),
    };
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let rest = t[digits.len()..].strip_prefix(". ")?;
    let n: usize = digits.parse().ok()?;
    let (checked, label) = if let Some(r) = rest.strip_prefix("[ ] ") {
        (Some(false), r)
    } else if let Some(r) = rest.strip_prefix("[✔] ").or_else(|| rest.strip_prefix("[✓] ")).or_else(|| rest.strip_prefix("[x] ")) {
        (Some(true), r)
    } else {
        (None, rest)
    };
    Some((cursor, n, checked, label.trim().to_string()))
}

/// Options from line `from` on: until a rule (after one was found) or the footer.
fn options_from(lines: &[&str], from: usize) -> Vec<ScreenOpt> {
    let mut out: Vec<ScreenOpt> = vec![];
    for l in &lines[from..] {
        if is_footer(l) || (is_rule(l) && !out.is_empty()) {
            break;
        }
        if l.trim().is_empty() {
            continue;
        }
        match option_line(l) {
            Some((cursor, n, checked, label)) => out.push(ScreenOpt { n, label, description: String::new(), checked, cursor }),
            None => {
                let t = l.trim();
                // The multi tab's own buttons aren't descriptions.
                if matches!(t, "Next" | "Submit") {
                    continue;
                }
                if let Some(last) = out.last_mut()
                    && l.len() - l.trim_start().len() >= 3
                {
                    if !last.description.is_empty() {
                        last.description.push(' ');
                    }
                    last.description.push_str(t);
                }
            }
        }
    }
    out
}

fn last_index(lines: &[&str], f: impl Fn(&str) -> bool) -> Option<usize> {
    lines.iter().rposition(|l| f(l))
}

/// A permission prompt's question from line `at` (it may wrap over a line
/// or two) and where its options start, right under it. None: no options
/// follow it, or it isn't a question (a line of the conversation above).
fn question_then_options(lines: &[&str], at: usize) -> Option<(String, usize)> {
    let mut question = vec![ungutter(lines[at])];
    for (i, l) in lines.iter().enumerate().skip(at + 1).take(4) {
        if option_line(l).is_some() {
            let q = question.join(" ");
            return q.ends_with('?').then_some((q, i));
        }
        if !l.trim().is_empty() {
            question.push(ungutter(l));
        }
    }
    None
}

/// A dialog the tower doesn't know by its question (Claude Code's of
/// another kind): numbered options, one under the cursor, with the footer
/// (`esc to cancel`, in either case) under them; its question is the line above them. So
/// it is a question set too (the brain's, or the user's with its options),
/// not a session blocked on something only its own screen can answer.
/// (Options without numbers, as in the folder-trust and account dialogs,
/// aren't read: their answer is pressed by number.)
fn menu(lines: &[&str]) -> Option<Screen> {
    let foot = last_index(lines, |l| has_hint(l, "esc to cancel"))?;
    let last = lines[..foot].iter().rposition(|l| option_line(l).is_some())?;
    // Up through its options (and their indented descriptions) to the first.
    let mut first = last;
    for i in (0..last).rev() {
        let l = lines[i];
        if option_line(l).is_some() {
            first = i;
        } else if l.trim().is_empty() || l.len() - l.trim_start().len() < 4 || is_rule(l) {
            break;
        }
    }
    let options = options_from(lines, first);
    if options.len() < 2 || !options.iter().any(|o| o.cursor) {
        return None;
    }
    // The dialog's own lines: from the rule over it to its options. Its
    // question: the last of them that asks (ends with `?`), else the last.
    // (No rule close above: only the few lines right over its options, never the conversation.)
    let start = lines[..first].iter().rposition(|l| l.trim_start().starts_with("────")).map(|i| i + 1).filter(|s| first - s <= 15).unwrap_or(first.saturating_sub(3));
    let own: Vec<&str> = lines[start..first].iter().map(|l| ungutter(l)).filter(|l| !l.is_empty() && !is_rule(l)).collect();
    let q = own.iter().rposition(|l| l.ends_with('?')).or_else(|| own.len().checked_sub(1))?;
    let detail = own.iter().enumerate().filter(|(i, _)| *i != q).map(|(_, l)| *l).collect::<Vec<_>>().join("\n");
    // A permission's question that isn't read as one, or no question at all
    // over the options: a prompt of which only this part can be read.
    let cut = own.iter().any(|l| l.starts_with("Do you want to ")) || !own[q].ends_with('?') || beside(own[q]);
    Some(Screen { kind: "menu".into(), question: own[q].to_string(), detail, options, cut, ..Default::default() })
}

/// A dialog's question with a gap in it: what stands after the gap is no part of it.
fn beside(question: &str) -> bool {
    question.contains("   ")
}

/// The tab bar: `←  ☐ Database  ☒ Features  ✔ Submit  →`, or ` ☐ Color` for one question.
fn tab_bar(l: &str) -> Option<(Vec<(String, bool)>, bool)> {
    let t = l.trim();
    if !(t.starts_with('←') || t.starts_with('☐') || t.starts_with('☒')) {
        return None;
    }
    let has_submit = t.contains("Submit") && t.starts_with('←');
    let tabs: Vec<(String, bool)> = t
        .split("  ")
        .map(str::trim)
        .filter_map(|tok| {
            if let Some(x) = tok.strip_prefix("☐ ") {
                Some((x.trim().to_string(), false))
            } else {
                tok.strip_prefix("☒ ").map(|x| (x.trim().to_string(), true))
            }
        })
        .collect();
    (!tabs.is_empty()).then_some((tabs, has_submit))
}

/// A line of the question without the `│ ` gutter Claude Code draws it behind.
pub(crate) fn ungutter(l: &str) -> &str {
    let t = l.trim();
    t.strip_prefix('│').map(str::trim).unwrap_or(t)
}

/// Whether the dialog's question (as read off the screen: wrapped to the
/// terminal's width, maybe cut with `…`) is this question. Spaces don't
/// count: a wrap may fall anywhere.
pub fn same_question(on_screen: &str, question: &str) -> bool {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let (s, q) = (squash(on_screen), squash(question));
    if s.is_empty() || q.is_empty() {
        return s == q;
    }
    s == q || s.strip_suffix('…').is_some_and(|head| head.chars().count() >= 12 && q.starts_with(head))
}

/// How far to the right a side panel's border stands at least, and over how
/// many rows. (The gutter of a command is further to the left.)
const PANEL_COL: usize = 20;
const PANEL_ROWS: usize = 8;

/// The chat's own side of `screen`: with a side panel open beside it (a mod
/// of Claude Code), a row goes on past the chat's edge with the panel's
/// border and words, which are no part of a dialog. The edge is a border in
/// one and the same column over many rows without a gap, from the top of the
/// screen or beside the answer under the cursor: a table in a command begins
/// under the dialog's header and ends before its answers. Rows the panel
/// doesn't reach (it ends a few above the last) stay whole.
pub fn own_side(screen: &str) -> std::borrow::Cow<'_, str> {
    let rows: Vec<&str> = screen.lines().collect();
    let all: Vec<Vec<(usize, usize)>> = rows.iter().map(|l| borders(l)).collect();
    let near = |i: usize, col: usize| near(&all[i], col);
    let cursor = rows.iter().rposition(|l| option_line(l).is_some_and(|(cursor, ..)| cursor));
    let mut edge: Vec<Option<usize>> = vec![None; rows.len()];
    for at in [(!rows.is_empty()).then_some(0), cursor].into_iter().flatten() {
        for (_, col) in &all[at] {
            let top = (0..at).rev().find(|i| near(*i, *col).is_none()).map_or(0, |i| i + 1);
            let end = (at..rows.len()).find(|i| near(*i, *col).is_none()).unwrap_or(rows.len());
            if end - top >= PANEL_ROWS {
                for i in top..end {
                    edge[i] = near(i, *col).into_iter().chain(edge[i]).min();
                }
            }
        }
    }
    if edge.iter().all(Option::is_none) {
        return screen.into();
    }
    rows.iter().zip(edge).map(|(l, e)| e.map_or(*l, |e| l[..e].trim_end())).collect::<Vec<_>>().join("\n").into()
}

/// Where borders stand in a row: (the byte, the column). Counted by whole signs, as a terminal does: a family is one of
/// two columns, not three of six.
fn borders(l: &str) -> Vec<(usize, usize)> {
    let bars = l.char_indices().filter(|(_, c)| matches!(c, '│' | '┃'));
    bars.map(|(i, _)| (i, UnicodeWidthStr::width(&l[..i]))).filter(|(_, at)| *at >= PANEL_COL).collect()
}

/// The one at `col`: something the terminal draws wider than it says may push it over by one or two.
fn near(row: &[(usize, usize)], col: usize) -> Option<usize> {
    row.iter().min_by_key(|(_, c)| c.abs_diff(col)).filter(|(_, c)| c.abs_diff(col) <= 2).map(|(b, _)| *b)
}

/// What stands right of each border that goes down from the top of the screen without a gap, row by row.
pub fn columns(screen: &str) -> Vec<Vec<&str>> {
    let rows: Vec<(&str, Vec<(usize, usize)>)> = screen.lines().map(|l| (l, borders(l))).collect();
    let right = |col: usize| rows.iter().map_while(move |(l, at)| near(at, col).map(|b| l[b..].split_at('│'.len_utf8()).1));
    let tops = rows.first().map(|(_, at)| at.clone()).unwrap_or_default();
    tops.iter().map(|(_, col)| right(*col).collect::<Vec<_>>()).filter(|own| own.len() >= PANEL_ROWS).collect()
}

/// A side column (a mod's panel) stands beside the chat on `screen`.
pub fn has_side(screen: &str) -> bool {
    matches!(own_side(screen), std::borrow::Cow::Owned(_))
}

/// What dialog the screen shows, if any it knows.
pub fn parse_screen(screen: &str) -> Option<Screen> {
    let screen = own_side(screen);
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).collect();
    let bar = last_index(&lines, |l| tab_bar(l).is_some());
    let review = last_index(&lines, |l| l.trim() == "Review your answers");
    // Claude Code's permission prompts: "Do you want to proceed?" (a
    // command), "Do you want to make this edit to x.md?", "Do you want to
    // create x.md?" (a file), "Do you want to allow Claude to fetch …?": a
    // question so put, with its options right under it.
    // (Not a question of Claude's own that happens to start so: one under a
    // tab bar, in the same box, is that question's.)
    let perm = last_index(&lines, |l| ungutter(l).starts_with("Do you want to "))
        .filter(|&i| question_then_options(&lines, i).is_some())
        .filter(|&i| bar.is_none_or(|b| b > i || lines[b + 1..i].iter().any(|l| l.trim_start().starts_with("────"))));
    let plan = last_index(&lines, |l| l.contains("Would you like to proceed?"));
    let codex = last_index(&lines, |l| l.trim() == "Would you like to run the following command?");
    // The dialog at the bottom is the one that's up; none it knows by its
    // question: a menu of another kind, if the screen ends on one.
    let Some(best) = [bar, perm, plan, codex].into_iter().flatten().max() else { return menu(&lines) };
    if Some(best) == bar {
        let (tabs, has_submit) = tab_bar(lines[best])?;
        if let Some(r) = review.filter(|r| *r > best) {
            let end = last_index(&lines, |l| l.trim() == "Ready to submit your answers?").filter(|e| *e > r).unwrap_or(lines.len());
            let review: Vec<String> = lines[r + 1..end].iter().map(|l| ungutter(l).to_string()).filter(|l| !l.is_empty()).collect();
            return Some(Screen {
                kind: "review".into(),
                unanswered: review.iter().any(|l| l.contains("not answered all questions")),
                review,
                tabs,
                has_submit,
                options: options_from(&lines, end),
                ..Default::default()
            });
        }
        let q = lines[best + 1..].iter().position(|l| !l.trim().is_empty()).map(|i| best + 1 + i)?;
        // The question runs until the first blank line or option: it may wrap
        // over several lines, behind a `│` gutter (newer Claude Code).
        let end = lines[q..].iter().position(|l| l.trim().is_empty() || option_line(l).is_some()).map(|i| q + i).unwrap_or(lines.len());
        let question = lines[q..end].iter().map(|l| ungutter(l)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        let options = options_from(&lines, end);
        if options.is_empty() {
            return None;
        }
        return Some(Screen { kind: "ask".into(), tabs, has_submit, question, options, ..Default::default() });
    }
    let block = |from: usize, to: usize| -> String {
        lines[from..to].iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !is_rule(l)).collect::<Vec<_>>().join("\n")
    };
    if Some(best) == perm {
        let (question, first) = question_then_options(&lines, best)?;
        // The rule over it isn't on screen (or it is one in the command itself,
        // with only the lower of its dashed lines under it): its start has scrolled away.
        // (It begins at the very left, and the dialog's header is right under it.)
        let rule = lines[..best].iter().rposition(|l| l.starts_with("────")).map(|i| i + 1);
        let start = rule.unwrap_or(0);
        // (And under the header what it asks for: a header alone says nothing of that.)
        let mut said = lines[start..best].iter().filter(|l| !l.trim().is_empty() && !is_rule(l) && !dashes(l.trim()));
        let headed = said.next().is_some_and(|l| header(l)) && said.any(|l| !l.contains("requires approval"));
        let bash = bash_block(&lines[start..best]);
        let dashed = lines[start..best].iter().filter(|l| dashes(l.trim())).count();
        let cut = rule.is_none() || !headed || (bash.is_none() && dashed % 2 == 1) || beside(&question);
        let detail = bash.unwrap_or_else(|| block(start, best));
        let options = options_from(&lines, first);
        return (!options.is_empty()).then(|| Screen { kind: "permission".into(), question, detail, options, cut, ..Default::default() });
    }
    if Some(best) == plan {
        let from = last_index(&lines[..best], |l| l.contains("Here is Claude's plan")).map(|i| i + 1).unwrap_or(best);
        let to = lines[from..best].iter().position(|l| l.trim_start().starts_with("────")).map(|i| from + i).unwrap_or(best);
        let options = options_from(&lines, best + 1);
        return (!options.is_empty()).then(|| Screen {
            kind: "plan".into(),
            question: lines[best].trim().to_string(),
            detail: block(from, to),
            options,
            ..Default::default()
        });
    }
    let first = lines[best + 1..].iter().position(|l| option_line(l).is_some()).map(|i| best + 1 + i)?;
    Some(Screen {
        kind: "codex".into(),
        question: "Would you like to run the following command?".into(),
        detail: block(best + 1, first),
        options: options_from(&lines, first),
        ..Default::default()
    })
}

/// Whether a permission prompt can begin with `l`: its header stands a space
/// in ("Bash command", "Edit file"), what it shows further in, and its notes
/// come last.
fn header(l: &str) -> bool {
    l.len() - l.trim_start().len() < 3 && !l.contains("requires approval")
}

/// The dashed line over and under what a prompt shows of a command or a file.
fn dashes(l: &str) -> bool {
    l.chars().count() > 10 && l.chars().all(|c| c == '╌')
}

/// A Bash prompt's text, when its header is on screen: the command is what
/// stands between its dashed lines, each line of it behind a `│`. Claude
/// Code draws that gutter for a command of several lines only; one of a
/// single line looked like its description, or its notes.
fn bash_block(lines: &[&str]) -> Option<String> {
    let mut lines = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    // (At its right end: "ctrl+x r to report unwanted prompt".)
    let header = lines.next().and_then(|l| l.split("   ").next()).filter(|l| crate::calls::bash_header(l))?;
    let mut out = vec![header.to_string()];
    let mut inside = false;
    for l in lines {
        if dashes(l) {
            inside = !inside;
        } else if inside && !l.starts_with('│') {
            out.push(format!("│ {l}"));
        } else if inside || !is_rule(l) {
            out.push(l.to_string());
        }
    }
    Some(out.join("\n"))
}

// ---- the session's transcript ----

/// The questions of the last `AskUserQuestion` call that has no answer yet.
pub fn transcript_questions(jsonl: &str) -> Option<Vec<Tab>> {
    let mut pending: Option<(String, Value)> = None;
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(content) = v["message"]["content"].as_array() else { continue };
        for c in content {
            match c["type"].as_str() {
                Some("tool_use") if c["name"] == "AskUserQuestion" => {
                    pending = Some((c["id"].as_str().unwrap_or("").to_string(), c["input"].clone()));
                }
                Some("tool_result") => {
                    if pending.as_ref().is_some_and(|(id, _)| c["tool_use_id"].as_str() == Some(id)) {
                        pending = None;
                    }
                }
                _ => {}
            }
        }
    }
    let (_, input) = pending?;
    let tabs: Vec<Tab> = input["questions"]
        .as_array()?
        .iter()
        .map(|q| Tab {
            title: q["header"].as_str().unwrap_or("").to_string(),
            question: q["question"].as_str().unwrap_or("").to_string(),
            options: q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, o)| Opt {
                    label: o["label"].as_str().unwrap_or("").to_string(),
                    description: o["description"].as_str().unwrap_or("").to_string(),
                    key: (i + 1).to_string(),
                })
                .collect(),
            multi: q["multiSelect"].as_bool().unwrap_or(false),
            allows_other: true,
            ..Default::default()
        })
        .collect();
    (!tabs.is_empty()).then_some(tabs)
}

/// The transcript of the Claude Code process `pid`: its session file (in
/// `~/.claude/sessions`, or its account's config folder) names it.
/// The transcript file of the `claude` running as `pid` (its config
/// folder's `sessions/<pid>.json` names it).
pub fn transcript_path_of(pid: u32) -> Option<std::path::PathBuf> {
    let home = dirs::home_dir()?;
    let mut roots = vec![home.join(".claude")];
    if let Some(dir) = config_dir_of(pid) {
        roots.insert(0, dir);
    }
    for root in roots {
        let Ok(text) = std::fs::read_to_string(root.join("sessions").join(format!("{pid}.json"))) else { continue };
        let v: Value = serde_json::from_str(&text).ok()?;
        let sid = v["sessionId"].as_str()?;
        let cwd = v["cwd"].as_str().unwrap_or("");
        let escaped: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let direct = root.join("projects").join(&escaped).join(format!("{sid}.jsonl"));
        let path = if direct.exists() {
            Some(direct)
        } else {
            std::fs::read_dir(root.join("projects")).ok()?.flatten().map(|d| d.path().join(format!("{sid}.jsonl"))).find(|p| p.exists())
        };
        if path.is_some() {
            return path;
        }
    }
    None
}

pub fn transcript_of(pid: u32) -> Option<String> {
    // The tail is enough: the question is the latest call.
    let bytes = std::fs::read(transcript_path_of(pid)?).ok()?;
    let start = bytes.len().saturating_sub(2 * 1024 * 1024);
    let tail = String::from_utf8_lossy(&bytes[start..]).into_owned();
    Some(tail.split_once('\n').map(|(_, rest)| rest.to_string()).filter(|_| start > 0).unwrap_or(tail))
}

/// What the `claude` running as `pid` writes down of its session
/// (`sessions/<pid>.json` in its config folder): `sessionId`, `name`,
/// `version`, `status`.
pub fn session_file_of(pid: u32) -> Option<Value> {
    let roots = config_dir_of(pid).into_iter().chain([dirs::home_dir()?.join(".claude")]);
    roots.filter_map(|r| std::fs::read_to_string(r.join("sessions").join(format!("{pid}.json"))).ok()).find_map(|t| serde_json::from_str(&t).ok())
}

/// A process's command and its environment, as `ps` shows them.
fn command_and_env(pid: u32) -> Option<String> {
    let out = std::process::Command::new("ps").args(["-E", "-ww", "-p", &pid.to_string(), "-o", "command="]).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn config_dir_of(pid: u32) -> Option<std::path::PathBuf> {
    config_dir_in(&command_and_env(pid)?)
}

/// The `.claude.json` a running Claude Code keeps its account's things in.
pub fn claude_json_of(pid: u32) -> Option<std::path::PathBuf> {
    claude_json_in(&command_and_env(pid)?, &dirs::home_dir()?)
}

/// In its config folder; in `home` itself when it has none set. None when
/// its environment can't be seen: that isn't one without a folder set.
fn claude_json_in(text: &str, home: &std::path::Path) -> Option<std::path::PathBuf> {
    if !text.contains(" HOME=") {
        return None;
    }
    Some(config_dir_in(text).unwrap_or_else(|| home.to_path_buf()).join(".claude.json"))
}

/// `CLAUDE_CONFIG_DIR` in a process's environment (its value may have spaces).
fn config_dir_in(text: &str) -> Option<std::path::PathBuf> {
    let i = text.find(" CLAUDE_CONFIG_DIR=")? + " CLAUDE_CONFIG_DIR=".len();
    let rest = &text[i..];
    // Up to the next ` NAME=` (variables are upper-case words).
    let end = rest
        .match_indices(' ')
        .map(|(j, _)| j)
        .find(|&j| {
            let w: String = rest[j + 1..].chars().take_while(|c| *c != '=' && *c != ' ').collect();
            !w.is_empty() && w.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && rest[j + 1 + w.len()..].starts_with('=')
        })
        .unwrap_or(rest.trim_end().len());
    let dir = rest[..end].trim();
    (!dir.is_empty()).then(|| std::path::PathBuf::from(dir))
}

// ---- the question set ----

/// The set's id: its session, kind, title, detail (the command, the plan)
/// and questions, so a different command or plan is a different set. Its
/// countdown's time isn't in it (`steady`): the dialog at 2:00 and at 1:41 is one.
fn id_of(session: &str, kind: &str, tabs: &[Tab], title: &str, detail: &str) -> String {
    let mut s = format!("{session}|{kind}|{title}|{}", steady(detail));
    for t in tabs {
        s.push('|');
        s.push_str(&t.question);
        for o in &t.options {
            s.push('/');
            s.push_str(&o.label);
        }
    }
    format!("q{}", &crate::daemon::lan::auth::sha256_hex(s.as_bytes())[..12])
}

fn opts(screen: &Screen) -> Vec<Opt> {
    screen.options.iter().map(|o| Opt { label: o.label.clone(), description: o.description.clone(), key: o.n.to_string() }).collect()
}

/// The question set a screen (and, for Claude's questions, its transcript) shows.
/// `hc_msg`: herdr-core's one-line status (`approve Bash: touch /tmp/x`).
pub fn build(session: &str, name: &str, codex: bool, screen: &Screen, transcript: Option<Vec<Tab>>, hc_msg: &str, context: &str) -> QuestionSet {
    let mut q = QuestionSet { session: session.into(), name: name.into(), context: context.into(), status: "open".into(), cut: screen.cut, ..Default::default() };
    match screen.kind.as_str() {
        "ask" | "review" => {
            q.kind = "claude-ask".into();
            let answered: Vec<bool> = screen.tabs.iter().map(|(_, a)| *a).collect();
            match transcript.filter(|t| t.len() == screen.tabs.len().max(1)) {
                Some(mut tabs) => {
                    q.exact = true;
                    for (i, t) in tabs.iter_mut().enumerate() {
                        t.answered = answered.get(i).copied().unwrap_or(false);
                    }
                    q.tabs = tabs;
                }
                None => {
                    // Only the current tab is known from the screen; the others by title.
                    q.tabs = screen
                        .tabs
                        .iter()
                        .map(|(title, a)| Tab { title: title.clone(), answered: *a, allows_other: true, ..Default::default() })
                        .collect();
                    if q.tabs.is_empty() {
                        q.tabs.push(Tab { allows_other: true, ..Default::default() });
                    }
                }
            }
            if screen.kind == "review" {
                q.current_tab = q.tabs.len();
                q.submit_state = "review".into();
            } else {
                q.current_tab = q.tabs.iter().position(|t| same_question(&screen.question, &t.question)).unwrap_or(0);
                q.submit_state = if screen.has_submit { "answering".into() } else { "single".into() };
                let cur = &mut q.tabs[q.current_tab];
                if !q.exact {
                    let real: Vec<&ScreenOpt> = screen.options.iter().collect();
                    let n = real.len();
                    cur.question = screen.question.clone();
                    cur.multi = screen.options.iter().any(|o| o.checked.is_some());
                    // The last option is "Type something" (or what was typed there).
                    cur.options = real[..n.saturating_sub(1)]
                        .iter()
                        .map(|o| Opt { label: o.label.clone(), description: o.description.clone(), key: o.n.to_string() })
                        .collect();
                }
            }
            answers_shown(&mut q, screen);
            q.title = q.tabs.first().map(|t| t.question.clone()).unwrap_or_default();
            if q.tabs.len() > 1 {
                q.title = format!("{} questions: {}", q.tabs.len(), q.tabs.iter().map(|t| t.title.as_str()).collect::<Vec<_>>().join(", "));
            }
        }
        // A menu it doesn't know by its question is answered as a permission prompt is: by its option's number.
        "permission" | "menu" if screen.kind == "permission" || !codex => {
            q.kind = "claude-permission".into();
            q.detail = screen.detail.clone();
            q.target = hc_msg.strip_prefix("approve ").map(str::trim).unwrap_or("").to_string();
            q.title = permission_title(hc_msg, screen);
            q.tabs = vec![Tab { title: "Permission".into(), question: screen.question.clone(), options: opts(screen), ..Default::default() }];
            q.submit_state = "single".into();
        }
        "plan" => {
            q.kind = "claude-plan".into();
            q.detail = screen.detail.clone();
            q.title = "Approve the plan?".into();
            q.tabs = vec![Tab { title: "Plan".into(), question: screen.question.clone(), options: opts(screen), ..Default::default() }];
            q.submit_state = "single".into();
        }
        _ => {
            q.kind = if codex { "codex-menu".into() } else { "unknown".into() };
            q.detail = screen.detail.clone();
            q.title = screen.detail.lines().find_map(|l| l.strip_prefix("$ ")).map(|c| format!("Run {c}?")).unwrap_or_else(|| "Approve?".into());
            q.tabs = vec![Tab { title: "Command".into(), question: screen.question.clone(), options: opts(screen), ..Default::default() }];
            q.submit_state = "single".into();
        }
    }
    q.id = id_of(session, &q.kind, &q.tabs, &q.title, &q.detail);
    q
}

/// `set_command`: what the screen shows isn't the transcript's command as a whole.
const OTHER_COMMAND: &str = "the screen shows another command than the transcript's, or only a part of it";

/// `set` is the prompt of `call`: its whole command, where it runs, and
/// what its agent says it is for when the prompt's start has scrolled away
/// (the title was a line from the middle of the code then).
pub fn set_command(set: &mut QuestionSet, call: crate::calls::Call) {
    set.held = if !crate::calls::shows_all(&set.detail, &call.command) {
        OTHER_COMMAND.into()
    } else if call.unboxed {
        "it asks to run outside its sandbox".into()
    } else {
        crate::calls::wanted(&set.detail).unwrap_or_default().into()
    };
    if !call.what.is_empty() && !set.detail.lines().next().is_some_and(crate::calls::bash_header) {
        set.title = format!("Allow: {}?", crate::gist::cut_at_word(call.what.trim_end_matches(['.', ':', '?']), 90));
    } else if set.title == CUT_TITLE {
        set.title = format!("Allow Bash: {}?", crate::gist::cut_at_word(call.command.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim(), 90));
    }
    (set.command, set.dir) = (call.command, call.dir);
}

/// A permission prompt's title, as the user reads it on a card (on a phone,
/// often without the dialog): the command (`Allow Bash: touch /tmp/x?`); a
/// file by its name, in Claude Code's own words ("Do you want to make this
/// edit to notes.md?"), never as a whole path; what a command is for, from
/// the line Claude Code writes above it ("Allow: Note the work in memory?");
/// and "Allow this?" only when the dialog says nothing more.
fn permission_title(hc_msg: &str, screen: &Screen) -> String {
    let asked = screen.question.trim();
    let says_more = !asked.is_empty() && !asked.eq_ignore_ascii_case("Do you want to proceed?");
    match hc_msg.strip_prefix("approve ").map(str::trim) {
        Some(m) => match m.split_once(": ") {
            Some(("Update" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit", _)) if says_more => asked.to_string(),
            Some(("Update" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit", path)) => format!("Allow editing {}?", file_name(path)),
            _ => format!("Allow {m}?"),
        },
        // (A line from the middle of a command says nothing of what it does.)
        None if screen.cut && !says_more => CUT_TITLE.into(),
        None if screen.kind == "menu" => screen.question.clone(),
        None if says_more => asked.to_string(),
        None => command_purpose(&screen.detail).or_else(|| first_said(&screen.detail)).map(|w| format!("Allow: {w}?")).unwrap_or_else(|| "Allow this?".into()),
    }
}

/// The title of a prompt whose start isn't on its screen.
const CUT_TITLE: &str = "Allow this? Only a part of it can be read here";

/// A dialog's first line that says what it is about, when it isn't a Bash
/// command's ("Delete file", "Fetch https://…", a path): with the line
/// under it when it is only a header, cut to a line. Its boilerplate
/// (a tip, "requires approval", the question) is no such line.
fn first_said(detail: &str) -> Option<String> {
    let skip = |l: &str| {
        let low = l.to_lowercase();
        l.starts_with("Tip:") || low.contains("requires approval") || low.starts_with("do you want") || low.starts_with("❯") || l.chars().all(|c| !c.is_alphanumeric())
    };
    let mut lines = detail.lines().map(|l| l.trim().trim_start_matches('│').trim()).filter(|l| !l.is_empty() && !skip(l));
    let first = lines.next()?.trim_end_matches(['.', ':']);
    // A header of two or three words ("Delete file", "Web fetch"): what it is about follows.
    let line = match lines.next() {
        Some(next) if first.split_whitespace().count() <= 3 && !first.contains('/') => format!("{first} {}", file_or_line(next)),
        _ => first.to_string(),
    };
    let line = line.trim().to_string();
    (!line.is_empty()).then(|| if line.chars().count() > 90 { format!("{}…", line.chars().take(90).collect::<String>().trim_end()) } else { line })
}

/// A path as its file's name; any other line as it is.
fn file_or_line(line: &str) -> String {
    let l = line.trim().trim_end_matches(['.', ':']);
    if l.starts_with('/') || l.starts_with("~/") { file_name(l).to_string() } else { l.to_string() }
}

/// A path's last part ("…/memory/notes.md" is "notes.md").
fn file_name(path: &str) -> &str {
    let path = path.trim().trim_end_matches('?');
    path.rsplit('/').find(|p| !p.is_empty()).unwrap_or(path)
}

/// What a Bash prompt's command is for: the line under "Bash command" (past
/// a tip), which Claude Code writes in words ("Create the test file in
/// /tmp"); a dialog without one shows the command there instead.
fn command_purpose(detail: &str) -> Option<String> {
    let mut lines = detail.lines().map(str::trim).filter(|l| !l.is_empty());
    if !crate::calls::bash_header(lines.next()?) {
        return None;
    }
    let line = lines.find(|l| !l.starts_with("Tip:"))?;
    let line = line.trim_start_matches('│').trim().trim_end_matches(['.', ':']);
    if line.is_empty() {
        return None;
    }
    Some(if line.chars().count() > 90 { format!("{}…", line.chars().take(90).collect::<String>().trim_end()) } else { line.to_string() })
}

/// What the dialog shows of the answers given already: its review lists
/// each answered question with its answer; a multi-choice tab on screen
/// shows its ticks (a single choice shows nothing of it).
fn answers_shown(q: &mut QuestionSet, screen: &Screen) {
    if screen.kind == "review" {
        for (asked, answer) in review_answers(&screen.review) {
            if let Some(t) = q.tabs.iter_mut().find(|t| t.answered && same_question(&asked, &t.question)) {
                t.answer = answer;
            }
        }
        return;
    }
    let Some(t) = q.tabs.get_mut(q.current_tab).filter(|t| t.answered && t.multi) else { return };
    let ticked: Vec<String> = screen
        .options
        .iter()
        .filter(|o| o.checked == Some(true))
        .filter_map(|o| match t.options.get(o.n.wrapping_sub(1)) {
            Some(known) => Some(known.label.clone()),
            // The typed answer's row, with what was typed in it.
            None if !o.label.trim().is_empty() && !o.label.starts_with("Type something") => Some(o.label.trim().to_string()),
            None => None,
        })
        .collect();
    if !ticked.is_empty() {
        t.answer = ticked.join(", ");
    }
}

/// The review tab's questions and answers: `● <question>` then `→ <answer>`,
/// either of them wrapped onto more lines.
fn review_answers(review: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String, bool)> = vec![];
    for l in review {
        let t = l.trim();
        if let Some(asked) = t.strip_prefix('●') {
            out.push((asked.trim().to_string(), String::new(), false));
        } else if let Some(answer) = t.strip_prefix('→') {
            if let Some(last) = out.last_mut() {
                last.1 = answer.trim().to_string();
                last.2 = true;
            }
        } else if let Some(last) = out.last_mut() {
            let part = if last.2 { &mut last.1 } else { &mut last.0 };
            part.push(' ');
            part.push_str(t);
        }
    }
    out.into_iter()
        .filter(|(_, _, has)| *has)
        .map(|(asked, answer, _)| (asked, crate::introduce::task_from_prompt(&answer).unwrap_or(answer)))
        .collect()
}

/// The screen shows a set's dialog somewhere else than the set says: on
/// another tab, or with other tabs answered (the user answering it in the
/// terminal, tab by tab: Herdr's status doesn't change for that). Only
/// Claude's tabbed questions move in place.
pub fn dialog_moved(set: &QuestionSet, s: &Screen) -> bool {
    if set.kind != "claude-ask" || !matches!(s.kind.as_str(), "ask" | "review") {
        return false;
    }
    let ticked: Vec<bool> = s.tabs.iter().map(|(_, a)| *a).collect();
    let known: Vec<bool> = set.tabs.iter().map(|t| t.answered).collect();
    (!ticked.is_empty() && ticked != known) || tab_index(s, set) != Some(set.current_tab)
}

/// The tabs of a set answered in the dialog already (the user did it in the terminal).
pub fn answered_there(set: &QuestionSet) -> Vec<usize> {
    if set.kind != "claude-ask" || set.tabs.len() < 2 {
        return vec![];
    }
    set.tabs.iter().enumerate().filter(|(_, t)| t.answered).map(|(i, _)| i).collect()
}

/// Answers for a dialog as it is now (`now`, just read): what the user
/// answered in the terminal stands, so the answers for those tabs are left
/// out. The answers left, and the tabs left out.
pub fn answers_left(now: &QuestionSet, answers: &[Answer]) -> (Vec<Answer>, Vec<usize>) {
    let there = answered_there(now);
    let (left, out): (Vec<Answer>, Vec<Answer>) = answers.iter().cloned().partition(|a| !there.contains(&a.tab));
    (left, out.iter().map(|a| a.tab).collect())
}

/// Why nothing is typed into a tabbed dialog for these answers (what
/// `answers_left` left of them), if so: every tab they were for was
/// answered in the terminal already; or there were none, and the dialog
/// isn't ready to submit (a question is still open). None: something goes
/// in, or it is only submitted (every tab answered, `submit`).
pub fn nothing_to_type(now: &QuestionSet, left: &[Answer], skipped: &[usize], submit: bool) -> Option<String> {
    if !left.is_empty() || now.kind != "claude-ask" || now.tabs.len() < 2 {
        return None;
    }
    let names = |tabs: Vec<usize>| -> String {
        let t: Vec<String> = tabs.iter().filter_map(|i| now.tabs.get(*i)).map(|t| if t.title.trim().is_empty() { t.question.clone() } else { t.title.clone() }).collect();
        match t.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    };
    let all = now.tabs.iter().all(|t| t.answered);
    let open: Vec<usize> = (0..now.tabs.len()).filter(|i| !now.tabs[*i].answered).collect();
    if !skipped.is_empty() {
        let were = if skipped.len() == 1 { "was" } else { "were" };
        let then = if all { "; only Submit is left".to_string() } else { format!("; still open: {}", names(open)) };
        return Some(format!("Nothing was typed: {} {were} answered in its terminal already{then}", names(skipped.to_vec())));
    }
    if submit && all {
        return None;
    }
    Some(if submit { format!("Not every question is answered yet: {} still open", names(open)) } else { "No answer to type".to_string() })
}

// ---- answers ----

/// One tab's answer, as the API takes it: `choice` is an option's index
/// (0-based), `{"options": [0, 2]}` (multi), `{"other": "text"}`, both for
/// multi, or `{"spoken": "the second one"}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    pub tab: usize,
    pub choice: Value,
    /// Files for a typed answer (paths under the attachments folder).
    pub attachments: Vec<String>,
}

/// What to do on one tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    /// Option indexes (0-based) to choose (one for a single-choice tab).
    pub options: Vec<usize>,
    pub other: Option<String>,
}

fn ordinal(w: &str) -> Option<usize> {
    Some(match w {
        "1" | "one" | "first" | "eins" | "erste" | "ersten" | "erstes" => 0,
        "2" | "two" | "second" | "zwei" | "zweite" | "zweiten" | "zweites" => 1,
        "3" | "three" | "third" | "drei" | "dritte" | "dritten" | "drittes" => 2,
        "4" | "four" | "fourth" | "vier" | "vierte" | "vierten" => 3,
        "5" | "five" | "fifth" | "fünf" | "fünfte" | "fünften" => 4,
        "6" | "six" | "sixth" | "sechs" | "sechste" => 5,
        _ => return None,
    })
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A spoken answer for a tab: "the second one", "first and third",
/// "Postgres", "zweite", or else the words themselves as a typed answer.
pub fn interpret(spoken: &str, tab: &Tab) -> Pick {
    let n = norm(spoken);
    let words: Vec<&str> = n.split(' ').collect();
    let filler = ["the", "one", "option", "number", "choice", "and", "die", "der", "das", "nummer", "und", "pick", "take", "nimm", "please", "bitte"];
    let mut picked: Vec<usize> = vec![];
    let mut only_picks = !words.is_empty();
    for (k, w) in words.iter().enumerate() {
        // "the second one": "one" says nothing after an ordinal or "the".
        let after = k.checked_sub(1).map(|j| words[j]);
        let one_as_filler = *w == "one" && after.is_some_and(|a| a == "the" || ordinal(a).is_some() || a == "last");
        if let Some(i) = ordinal(w).filter(|i| *i < tab.options.len() && !one_as_filler) {
            if !picked.contains(&i) {
                picked.push(i);
            }
        } else if *w == "last" || *w == "letzte" || *w == "letzten" {
            if let Some(i) = tab.options.len().checked_sub(1) {
                picked.push(i);
            }
        } else if !filler.contains(w) {
            only_picks = false;
        }
    }
    if !picked.is_empty() && only_picks && (tab.multi || picked.len() == 1) {
        return Pick { options: picked, other: None };
    }
    // An option's own name.
    let named: Vec<usize> = tab
        .options
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            let l = norm(&o.label);
            let head = l.split(' ').next().unwrap_or("").to_string();
            !l.is_empty() && (n == l || n == head || (head.len() > 2 && words.contains(&head.as_str()) && words.len() <= 3))
        })
        .map(|(i, _)| i)
        .collect();
    if named.len() == 1 || (tab.multi && !named.is_empty()) {
        return Pick { options: named, other: None };
    }
    Pick { options: vec![], other: Some(spoken.trim().to_string()) }
}

/// An answer's choice for its tab, checked against it.
pub fn pick_of(a: &Answer, tab: &Tab) -> Result<Pick> {
    let n = tab.options.len();
    let mut p = match &a.choice {
        Value::Number(i) => Pick { options: vec![i.as_u64().unwrap_or(u64::MAX) as usize], other: None },
        Value::String(s) => interpret(s, tab),
        Value::Object(o) => {
            if let Some(s) = o.get("spoken").and_then(Value::as_str) {
                interpret(s, tab)
            } else {
                let mut options: Vec<usize> = o.get("options").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).map(|i| i as usize).collect();
                if let Some(i) = o.get("option").and_then(Value::as_u64) {
                    options.push(i as usize);
                }
                Pick { options, other: o.get("other").and_then(Value::as_str).map(clean_text).filter(|t| !t.trim().is_empty()) }
            }
        }
        _ => bail!("tab {}: choice is an option index, {{\"options\": [...]}}, {{\"other\": \"text\"}} or {{\"spoken\": \"...\"}}", a.tab),
    };
    if let Some(bad) = p.options.iter().find(|i| **i >= n) {
        bail!("tab {}: there is no option {bad} (it has {n})", a.tab);
    }
    if !tab.multi && p.options.len() + usize::from(p.other.is_some()) > 1 {
        bail!("tab {} takes one answer", a.tab);
    }
    if p.other.is_some() && !tab.allows_other {
        bail!("tab {} takes one of its options, not typed text", a.tab);
    }
    // Typed into a terminal: no control characters (a spoken answer's text included).
    p.other = p.other.map(|t| clean_text(&t)).filter(|t| !t.trim().is_empty());
    if p.options.is_empty() && p.other.is_none() {
        bail!("tab {}: no answer", a.tab);
    }
    // Files go with the typed text, as the panel sends them.
    if !a.attachments.is_empty() {
        let text = p.other.take().unwrap_or_default();
        let markers: Vec<String> = a
            .attachments
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let kind = crate::daemon::lan::file_kind(&name, None, &[]);
                crate::daemon::lan::marker(kind, i + 1, &name)
            })
            .collect();
        if !tab.allows_other {
            bail!("tab {} takes one of its options, so it can't take files", a.tab);
        }
        p.other = Some(crate::history::compose(&crate::daemon::lan::with_markers(&text, &markers), &a.attachments));
    }
    Ok(p)
}

/// Text as it may be typed into a terminal: without control characters
/// (C0, DEL, C1), which a terminal would take as keys or escapes; line
/// breaks and tabs stay (`\r\n` and a lone `\r` become `\n`).
pub fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect()
}

// ---- driving the dialog ----

/// The session's terminal, as the driver uses it.
pub trait Term {
    fn read(&mut self) -> String;
    fn keys(&mut self, keys: &[&str]) -> Result<()>;
    /// Pastes text (it may have several lines) and presses Enter.
    fn paste(&mut self, text: &str) -> Result<()>;
    /// Time for the dialog to redraw.
    fn settle(&mut self) {}
    /// Waits until a key goes in at once (`hc::free`): what was on the screen before is looked at anew.
    fn free(&mut self) -> Result<()> {
        Ok(())
    }
    /// A key went in, and a prompt with the same lines shows: that is the next one already, by what else is known.
    fn went_on(&mut self) -> bool {
        false
    }
    /// It shows more of its start than the prompt the answer is for: that one all the same, by its command. Not where
    /// nobody can tell.
    fn same_one(&mut self) -> bool {
        false
    }
}

impl<T: Term + ?Sized> Term for Box<T> {
    fn read(&mut self) -> String {
        (**self).read()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        (**self).keys(keys)
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        (**self).paste(text)
    }
    fn settle(&mut self) {
        (**self).settle()
    }
    fn free(&mut self) -> Result<()> {
        (**self).free()
    }
    fn went_on(&mut self) -> bool {
        (**self).went_on()
    }
    fn same_one(&mut self) -> bool {
        (**self).same_one()
    }
}

/// The real terminal, through `hc`.
pub struct Hc {
    pub address: String,
}

impl Term for Hc {
    fn read(&mut self) -> String {
        crate::hc::run(&["read", &self.address]).map(|o| o.stdout).unwrap_or_default()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        let mut args = vec!["keys", self.address.as_str()];
        args.extend_from_slice(keys);
        let out = crate::hc::run(&args)?;
        if out.code != 0 {
            bail!("hc keys: {}", out.stderr.trim());
        }
        Ok(())
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        // Without the caller's terminal: hc then types the text as it is
        // (from a terminal it would wrap it in a note saying who sent it).
        // `--`: a text that starts with `-` isn't taken for a flag.
        let text = clean_text(text);
        let out = std::process::Command::new(crate::config::hc_bin())
            .args(["send", "--force", "--", &self.address, &text])
            .env_remove("HC_TERMINAL_ID")
            .env_remove("HC_SCOPE")
            .stdin(std::process::Stdio::null())
            .output()?;
        if !out.status.success() {
            bail!("hc send: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }
    fn settle(&mut self) {
        std::thread::sleep(Duration::from_millis(350));
    }
    fn free(&mut self) -> Result<()> {
        crate::hc::free(&self.address)
    }
}

/// Why no key goes in: this prompt may be another one than the answer is for.
const SHOWS_MORE: &str = "more of its start shows now, and it may be another one; nothing pressed: read it and press again";

/// Where the driver stopped, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Stopped {
    pub step: String,
    pub message: String,
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.step, self.message)
    }
}

/// Reads until `ok` holds (a few tries: the dialog redraws), else stops.
fn expect(term: &mut dyn Term, step: &str, what: &str, ok: impl Fn(&Screen) -> bool) -> Result<Screen, Stopped> {
    for _ in 0..8 {
        term.settle();
        let text = term.read();
        if let Some(s) = parse_screen(&text)
            && ok(&s)
        {
            return Ok(s);
        }
    }
    Err(Stopped { step: step.into(), message: format!("expected {what}, but the screen shows something else; stopped there") })
}

fn now(term: &mut dyn Term, step: &str) -> Result<Screen, Stopped> {
    expect(term, step, "the question dialog", |_| true)
}

/// The tab a screen shows (`tabs.len()`: the review).
fn tab_index(s: &Screen, set: &QuestionSet) -> Option<usize> {
    if s.kind == "review" {
        return Some(set.tabs.len());
    }
    set.tabs.iter().position(|t| same_question(&s.question, &t.question))
}

/// `tab_index`, where the dialog should be at `guess`: a question the set
/// doesn't know yet (read from the screen only, before the transcript had it)
/// is taken for that tab, so moving across it works.
fn tab_index_at(s: &Screen, set: &QuestionSet, guess: Option<usize>) -> Option<usize> {
    tab_index(s, set).or_else(|| {
        let g = guess?;
        (s.kind == "ask" && set.tabs.get(g).is_some_and(|t| t.question.trim().is_empty())).then_some(g)
    })
}

/// The cursor is on typed text (keys would go into it): Up leaves it.
fn leave_text(term: &mut dyn Term, s: &Screen, step: &str) -> Result<Screen, Stopped> {
    let last = s.options.iter().map(|o| o.n).max().unwrap_or(0);
    if s.cursor() == Some(last) && s.option(last).is_some_and(|o| !o.label.starts_with("Type something")) {
        term.keys(&["up"]).map_err(|e| Stopped { step: step.into(), message: e.to_string() })?;
        return expect(term, step, "the cursor off the typed answer", |x| x.cursor() != Some(last));
    }
    Ok(s.clone())
}

/// Moves the dialog to tab `target`; `at`: the tab it should be on now.
fn go_to(term: &mut dyn Term, set: &QuestionSet, target: usize, at: usize) -> Result<Screen, Stopped> {
    let step = if target == set.tabs.len() { "the review tab".to_string() } else { format!("tab {target} ({})", set.tabs[target].title) };
    let mut s = now(term, &step)?;
    // Where the dialog should be, then one step at a time.
    let mut guess = Some(at);
    for _ in 0..(2 * set.tabs.len() + 4) {
        s = leave_text(term, &s, &step)?;
        let Some(cur) = tab_index_at(&s, set, guess) else {
            return Err(Stopped { step, message: "the dialog shows a question that isn't in this set".into() });
        };
        if cur == target {
            return Ok(s);
        }
        let key = if cur < target { "right" } else { "left" };
        let next = if cur < target { cur + 1 } else { cur - 1 };
        term.keys(&[key]).map_err(|e| Stopped { step: step.clone(), message: e.to_string() })?;
        s = expect(term, &step, "the next tab", |x| tab_index_at(x, set, Some(next)) != Some(cur))?;
        guess = Some(next);
    }
    Err(Stopped { step, message: "couldn't reach it with the arrow keys".into() })
}

fn first_line(t: &str) -> String {
    t.lines().next().unwrap_or("").trim().to_string()
}

/// Answers one tab of a Claude question dialog.
fn answer_tab(term: &mut dyn Term, set: &QuestionSet, t: usize, pick: &Pick, at: usize) -> Result<(), Stopped> {
    let tab = &set.tabs[t];
    let step = format!("tab {t} ({})", tab.title);
    let err = |m: String| Stopped { step: step.clone(), message: m };
    let s = go_to(term, set, t, at)?;
    let other_n = tab.options.len() + 1;
    if !tab.multi {
        let n = match &pick.other {
            Some(_) => other_n,
            None => pick.options[0] + 1,
        };
        let single = set.submit_state == "single";
        // Picked: the tab is ticked and the dialog moved on (or, for one question, went away).
        let moved_on = |x: &Screen| tab_index(x, set) != Some(t) || x.tabs.get(t).is_some_and(|(_, a)| *a) && !same_question(&x.question, &tab.question);
        term.keys(&[&n.to_string()]).map_err(|e| err(e.to_string()))?;
        match &pick.other {
            Some(text) => {
                // The number moves to "Type something"; the pasted text (and its Enter) answers.
                expect(term, &step, &format!("the cursor on option {n}"), |x| x.cursor() == Some(n) && same_question(&x.question, &tab.question))?;
                term.paste(text).map_err(|e| err(e.to_string()))?;
            }
            None => {
                // An option's number picks it at once on Claude's dialog; if it only
                // moved the cursor there, Enter picks it.
                if !single {
                    let s = expect(term, &step, &format!("option {n} picked, or the cursor on it"), |x| moved_on(x) || x.cursor() == Some(n))?;
                    if !moved_on(&s) {
                        term.keys(&["enter"]).map_err(|e| err(e.to_string()))?;
                    }
                } else {
                    term.settle();
                    let still = parse_screen(&term.read()).filter(|x| x.kind == "ask" && same_question(&x.question, &tab.question));
                    if still.as_ref().is_some_and(|x| x.cursor() == Some(n)) {
                        term.keys(&["enter"]).map_err(|e| err(e.to_string()))?;
                    }
                }
            }
        }
        if single {
            // One question: picking it sends it; the dialog goes away.
            for _ in 0..8 {
                term.settle();
                let text = term.read();
                if parse_screen(&text).is_none_or(|x| x.kind != "ask" || !same_question(&x.question, &tab.question)) {
                    return Ok(());
                }
            }
            return Err(err("the answer didn't go through: the question is still there".into()));
        }
        expect(term, &step, "the tab answered", moved_on)?;
        return Ok(());
    }
    // Several choices: tick what's wanted, untick the rest, then the typed answer.
    let mut s = s;
    for i in 0..tab.options.len() {
        let n = i + 1;
        let want = pick.options.contains(&i);
        if s.option(n).and_then(|o| o.checked) != Some(want) {
            term.keys(&[&n.to_string()]).map_err(|e| err(e.to_string()))?;
            s = expect(term, &step, &format!("option {n} {}", if want { "ticked" } else { "unticked" }), |x| {
                x.option(n).and_then(|o| o.checked) == Some(want)
            })?;
        }
    }
    let other_on = s.option(other_n).and_then(|o| o.checked).unwrap_or(false);
    match &pick.other {
        Some(text) => {
            // To the typed answer's row, type it, step off it, tick it.
            let mut guard = 0;
            while s.cursor() != Some(other_n) {
                term.keys(&["down"]).map_err(|e| err(e.to_string()))?;
                s = now(term, &step)?;
                guard += 1;
                if guard > tab.options.len() + 2 {
                    return Err(err("couldn't reach the typed answer's row".into()));
                }
            }
            term.paste(text).map_err(|e| err(e.to_string()))?;
            let head = first_line(text);
            s = expect(term, &step, "the typed answer in its row", |x| x.option(other_n).is_some_and(|o| o.label.starts_with(&head)))?;
            s = leave_text(term, &s, &step)?;
            if s.option(other_n).and_then(|o| o.checked) != Some(true) {
                term.keys(&[&other_n.to_string()]).map_err(|e| err(e.to_string()))?;
                expect(term, &step, "the typed answer ticked", |x| x.option(other_n).and_then(|o| o.checked) == Some(true))?;
            }
        }
        None if other_on => {
            term.keys(&[&other_n.to_string()]).map_err(|e| err(e.to_string()))?;
            expect(term, &step, "the typed answer unticked", |x| x.option(other_n).and_then(|o| o.checked) == Some(false))?;
        }
        None => {}
    }
    Ok(())
}

/// What a pick looks like on the review tab.
fn review_text(tab: &Tab, pick: &Pick) -> Vec<String> {
    let mut v: Vec<String> = pick.options.iter().map(|i| tab.options[*i].label.clone()).collect();
    if let Some(t) = &pick.other {
        v.push(first_line(t));
    }
    v
}

/// Types the answers into the dialog and, with `submit`, sends them, all
/// checked on the screen as it goes. The set must be current (just detected).
pub fn drive(term: &mut dyn Term, set: &QuestionSet, answers: &[Answer], submit: bool) -> Result<(), Stopped> {
    let bad = |m: String| Stopped { step: "the answers".into(), message: m };
    let mut picks: Vec<(usize, Pick)> = vec![];
    for a in answers {
        let tab = set.tabs.get(a.tab).ok_or_else(|| bad(format!("there is no tab {}", a.tab)))?;
        if (tab.options.is_empty() || tab.question.trim().is_empty()) && set.kind == "claude-ask" {
            return Err(bad(format!("tab {} ({}) hasn't been read yet: look again in a moment, or answer it in the session", a.tab, tab.title)));
        }
        picks.push((a.tab, pick_of(a, tab).map_err(|e| bad(e.to_string()))?));
    }
    picks.sort_by_key(|(t, _)| *t);
    // A prompt shows: the keys are for the one that does once they go in at once. (Not at Codex's: `takes_f12`. Its
    // screen says so, not the set's kind: "Do you want to …?" is one kind for both.)
    let shown = term.read();
    let first = parse_screen(&shown);
    let claudes = first.is_some() && crate::hc::takes_f12(&shown);
    if claudes {
        term.free().map_err(|e| Stopped { step: "the prompt".into(), message: format!("{e:#}; nothing pressed") })?;
    }
    if set.kind != "claude-ask" {
        // A menu: one choice, Enter confirms.
        let Some((_, p)) = picks.first() else { return Err(bad("no answer".into())) };
        if p.other.is_some() || p.options.len() != 1 {
            return Err(bad("this prompt takes one of its options".into()));
        }
        let n = set.tabs[0].options[p.options[0]].key.clone();
        let step = "the prompt".to_string();
        // (Its countdown ticks on as it is read, and is gone for good after a key, the one before this look
        // too: the same prompt all the same.)
        let same = |x: &Screen| x.question == set.tabs[0].question && steady(&x.detail) == steady(&set.detail);
        let before = parse_screen(&term.read());
        // (Too tall for its terminal, it shows more of its start with the countdown gone. So may the next one, which came
        // while the key before this look waited: its command says which it is, or nobody does.)
        let taller = |x: &Screen| x.question == set.tabs[0].question && first.as_ref().is_some_and(|f| same(f) && moved_up(&f.detail, &x.detail));
        let detail = match before {
            Some(x) if same(&x) => steady(&x.detail),
            Some(x) if taller(&x) && term.same_one() => steady(&x.detail),
            Some(x) if taller(&x) => return Err(Stopped { step, message: SHOWS_MORE.into() }),
            _ => return Err(Stopped { step, message: "the prompt on screen isn't this one; nothing pressed".into() }),
        };
        let same = |x: &Screen| x.question == set.tabs[0].question && (steady(&x.detail) == detail || moved_up(&set.detail, &x.detail));
        term.keys(&[&n]).map_err(|e| Stopped { step: step.clone(), message: e.to_string() })?;
        term.settle();
        // Some menus act on the number at once; others move the cursor and wait for Enter. Claude Code's own prompt is one
        // of the first: when it still shows, its screen is slow, or it is the next one. So it is waited for, and where the
        // start is out of sight no Enter goes in at all. (Nor into any that shows more by now.)
        let own = claudes && first.as_ref().is_some_and(|x| x.kind == "permission");
        let mut waits = if own { 8 } else { 0 };
        let there = loop {
            match parse_screen(&term.read()).filter(same) {
                None => return Ok(()),
                Some(_) if set.cut && term.went_on() => return Ok(()),
                Some(x) if waits == 0 => break x,
                Some(_) => waits -= 1,
            }
            term.settle();
        };
        if own && set.cut || steady(&there.detail) != detail {
            return Err(Stopped { step, message: format!("a prompt with the same lines is still there after {n}; nothing more pressed") });
        }
        if there.cursor() != n.parse().ok() {
            return Err(Stopped { step, message: format!("the cursor isn't on option {n}; nothing confirmed") });
        }
        term.keys(&["enter"]).map_err(|e| Stopped { step: step.clone(), message: e.to_string() })?;
        for _ in 0..8 {
            term.settle();
            let text = term.read();
            if parse_screen(&text).is_none_or(|x| !same(&x)) {
                return Ok(());
            }
        }
        return Err(Stopped { step, message: "the prompt is still there after Enter".into() });
    }
    // The tab the dialog is on: where the set was read; a single-choice answer moves it on.
    let mut at = set.current_tab;
    for (t, p) in &picks {
        answer_tab(term, set, *t, p, at)?;
        at = if set.tabs[*t].multi { *t } else { *t + 1 };
    }
    if set.submit_state == "single" || !submit {
        return Ok(());
    }
    let s = go_to(term, set, set.tabs.len(), at)?;
    let step = "the review tab".to_string();
    let answered_all = picks.len() == set.tabs.len() || set.tabs.iter().enumerate().all(|(i, t)| t.answered || picks.iter().any(|(j, _)| *j == i));
    if s.unanswered && answered_all {
        return Err(Stopped { step, message: "it says not every question is answered; nothing sent".into() });
    }
    if s.unanswered {
        return Err(Stopped { step, message: "not every question has an answer yet; nothing sent".into() });
    }
    // Wrapped to the terminal's width, maybe behind a gutter: compared without spaces.
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '│').collect::<String>();
    let review = squash(&s.review.join(" "));
    for (t, p) in &picks {
        for want in review_text(&set.tabs[*t], p) {
            if !review.contains(&squash(&want)) {
                return Err(Stopped { step: step.clone(), message: format!("the review doesn't show \"{want}\" for tab {t}; nothing sent") });
            }
        }
    }
    if s.cursor() != Some(1) {
        term.keys(&["1"]).map_err(|e| Stopped { step: step.clone(), message: e.to_string() })?;
        expect(term, &step, "the cursor on Submit answers", |x| x.kind == "review" && x.cursor() == Some(1))?;
    }
    term.keys(&["enter"]).map_err(|e| Stopped { step: step.clone(), message: e.to_string() })?;
    for _ in 0..8 {
        term.settle();
        if parse_screen(&term.read()).is_none_or(|x| x.kind != "review" && tab_index(&x, set).is_none()) {
            return Ok(());
        }
    }
    Err(Stopped { step, message: "the dialog is still up after Submit".into() })
}

// ---- recommendations ----

/// Recommendations as `tower recommend` gives them: `[{tab, options: [{label, why, choice}]}]`
/// (or `{"tabs": [...]}`), checked against the set: up to three per tab,
/// each a valid choice, and on a menu each says what it does (`plainly`).
pub fn parse_recs(v: &Value, set: &QuestionSet) -> Result<Vec<TabRecs>> {
    let list = v.get("tabs").unwrap_or(v);
    let recs: Vec<TabRecs> = serde_json::from_value(list.clone())?;
    let mut out = vec![];
    for r in recs {
        let Some(tab) = set.tabs.get(r.tab) else { bail!("there is no tab {}", r.tab) };
        let mut kept = vec![];
        for o in r.options.into_iter().take(3) {
            if o.label.trim().is_empty() {
                bail!("tab {}: a recommendation needs a label", r.tab);
            }
            if !tab.options.is_empty() || tab.allows_other {
                pick_of(&Answer { tab: r.tab, choice: o.choice.clone(), attachments: vec![] }, tab)
                    .map_err(|e| anyhow::anyhow!("tab {}: \"{}\": {e}", r.tab, o.label))?;
            }
            kept.push(o);
        }
        out.push(TabRecs { tab: r.tab, options: kept });
    }
    Ok(plainly(set, out))
}

/// The one-line message the tower's brain gets for a new question set.
pub fn brain_note(set: &QuestionSet) -> String {
    let tabs: Vec<Value> = set
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({
                "tab": i, "title": t.title, "question": t.question, "multi": t.multi, "allows_other": t.allows_other,
                "options": t.options.iter().enumerate().map(|(j, o)| json!({ "i": j, "label": o.label, "description": o.description })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut body = json!({ "id": set.id, "session": set.session, "name": set.name, "kind": set.kind, "asked": set.context, "detail": set.detail, "tabs": tabs });
    // What a permission prompt asks to use, in full (the screen may cut a long path).
    if !set.target.is_empty() {
        body["target"] = json!(set.target);
    }
    format!("[question] {} {} {}", set.session, set.id, serde_json::to_string(&body).unwrap_or_default())
}

// ---- questions asked in plain text, at the end of a turn ----

/// A transcript row that is no part of the conversation: a command of a
/// restart on an update (`/effort`, `/restart`) with what it printed, or the
/// "No response requested." Claude Code writes for a conversation it resumed.
/// It starts no turn, and says nothing. (Any other command may be a prompt, a
/// skill or a `/goal`: those start a turn.)
pub fn own_command(row: &Value) -> bool {
    let c = &row["message"]["content"];
    let text = || c.as_str().or_else(|| c.as_array()?.iter().find_map(|b| b["text"].as_str())).unwrap_or("").trim_start().to_string();
    match row["type"].as_str() {
        Some("user") => {
            let t = text();
            let name = t.strip_prefix("<command-name>/").and_then(|t| t.split('<').next());
            t.starts_with("<local-command-") || (row["rowSource"] == "local" && matches!(name, Some("effort" | "restart" | "update")))
        }
        Some("assistant") => row["message"]["model"] == "<synthetic>" && text().trim_end() == "No response requested.",
        _ => false,
    }
}

/// The last thing the assistant wrote in a Claude Code transcript (JSONL).
pub fn last_assistant_text(jsonl: &str) -> Option<String> {
    let mut last: Option<String> = None;
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if own_command(&v) {
            continue;
        }
        match v["type"].as_str() {
            Some("assistant") => {
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] == "text"
                        && let Some(t) = b["text"].as_str().filter(|t| !t.trim().is_empty())
                    {
                        last = Some(t.to_string());
                    }
                }
            }
            Some("user") => {
                let c = &v["message"]["content"];
                if c.is_string() || c.as_array().is_some_and(|a| a.iter().any(|b| b["type"] == "text")) {
                    last = None;
                }
            }
            _ => {}
        }
    }
    last
}

/// What the user did at Claude Code's prompt without a turn of its own
/// (`/model`, a `!` command), as its transcript has it.
const AT_ITS_PROMPT: [&str; 3] = ["<local-command", "<command-", "<bash-"];

/// The words of a transcript's user entry.
fn user_words(v: &Value) -> &str {
    let c = &v["message"]["content"];
    c.as_str().or_else(|| c.as_array().into_iter().flatten().find_map(|b| b["text"].as_str())).unwrap_or("").trim_start()
}

/// The last thing the assistant wrote, also with something done at its
/// prompt since, if its end is on the `screen`: then the rest of it is what
/// is above that. (Letters and digits only: the screen shows it set and wrapped.)
pub fn text_shown(jsonl: &str, screen: &str) -> Option<String> {
    let at_prompt = |l: &&str| serde_json::from_str::<Value>(l).is_ok_and(|v| v["type"] == "user" && AT_ITS_PROMPT.iter().any(|t| user_words(&v).starts_with(t)));
    let text = last_assistant_text(&jsonl.lines().filter(|l| !at_prompt(l)).collect::<Vec<_>>().join("\n"))?;
    let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<Vec<char>>();
    let all = letters(&text);
    let end: String = all[all.len().checked_sub(40)?..].iter().collect();
    letters(screen).into_iter().collect::<String>().contains(&end).then_some(text)
}

/// Whether the user stopped this turn themselves (Esc): Claude Code writes
/// "[Request interrupted by user]" as the turn's last entry, and only what
/// they typed at its prompt since (`/model`, a `!` command) after it.
pub fn stopped_by_user(jsonl: &str) -> bool {
    let mut stopped = false;
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["isSidechain"] == true {
            continue;
        }
        match v["type"].as_str() {
            Some("assistant") => stopped = false,
            Some("user") => {
                let text = user_words(&v);
                if text.starts_with("[Request interrupted by user") {
                    stopped = true;
                } else if !AT_ITS_PROMPT.iter().any(|t| text.starts_with(t)) {
                    stopped = false;
                }
            }
            _ => {}
        }
    }
    stopped
}

/// Claude Code's own line under a turn the user stopped (Esc). It asks what
/// to do instead, but nobody asked them anything: they are at its prompt.
fn says_stopped(line: &str) -> bool {
    let l = line.trim().trim_start_matches(['⎿', '∷', '⏺', ' ']).to_lowercase();
    l.starts_with("interrupted") && l.contains("what should claude do instead")
}

/// Where the input box begins on a screen: the last rule, or Codex's prompt line.
fn input_at(lines: &[&str]) -> usize {
    lines.iter().rposition(|l| is_rule(l) || l.trim_start().starts_with("› ")).unwrap_or(lines.len())
}

/// Whether the turn a screen ends with was stopped by the user.
pub fn stopped_on_screen(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).collect();
    // Right above the box: only the prompt (empty), rules and empty lines between.
    lines[..input_at(&lines)].iter().rev().find(|l| !matches!(l.trim(), "" | "❯") && !is_rule(l)).is_some_and(|l| says_stopped(l))
}

/// The last message on a Claude Code or Codex screen, without the
/// interface around it (the prompt box, the status lines, tool calls).
/// None on a turn the user stopped.
pub fn message_from_screen(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).collect();
    let end = input_at(&lines);
    if stopped_on_screen(screen) {
        return None;
    }
    // The last message bullet above it (Claude ⏺, Codex •), skipping tool calls.
    let start = (0..end).rev().find(|&i| {
        let t = lines[i].trim_start();
        (t.starts_with("⏺ ") || t.starts_with("• "))
            && !t.contains('(')
            && !["Running", "Ran ", "Read", "Edited", "Explored", "Called", "Bash", "Exited", "Worked"].iter().any(|w| t[t.char_indices().nth(2).map(|(k, _)| k).unwrap_or(0)..].starts_with(w))
    })?;
    let text: Vec<String> = lines[start..end]
        .iter()
        .map(|l| l.trim())
        .take_while(|l| !l.starts_with('✻') && !l.starts_with("■") && !l.starts_with("─ Worked"))
        .map(|l| l.trim_start_matches("⏺ ").trim_start_matches("• ").to_string())
        .collect();
    let t = text.join("\n").trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// The end of a message that is longer than the screen: a turn ended there
/// ("✻ Worked for 2m 3s"), and nothing above that begins on this screen.
pub fn end_of_message(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).collect();
    let box_at = lines.iter().rposition(|l| is_rule(l))?;
    let done = lines[..box_at].iter().rposition(|l| !matches!(l.trim(), "" | "❯") && !is_rule(l))?;
    let above = &lines[..done];
    if !lines[done].starts_with('✻') || above.iter().any(|l| l.trim_start().starts_with(['⏺', '•', '⎿', '✻', '❯', '›'])) {
        return None;
    }
    let text = above.iter().map(|l| l.trim()).collect::<Vec<_>>().join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// What the user chose in a dialog they answered in the session's own
/// terminal, as its screen shows it once the dialog is gone: Claude Code's
/// "User answered Claude's questions" (each question by its tab's title when
/// there are several), its plan approved or rejected, a permission turned
/// down, Codex's "You approved codex to run …". None when the screen doesn't
/// say (a permission granted only shows its command running), or still
/// shows the dialog.
pub fn chosen_on_screen(set: &QuestionSet, screen: &str) -> Option<String> {
    if parse_screen(screen).is_some_and(|s| set.tabs.iter().any(|t| same_question(&s.question, &t.question)) && same_words(&s.detail, &set.detail)) {
        return None;
    }
    let screen = own_side(screen);
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).filter(|l| !is_rule(l)).collect();
    let plain = |s: &str| crate::introduce::task_from_prompt(s).unwrap_or_else(|| s.split_whitespace().collect::<Vec<_>>().join(" "));
    let last = |f: &dyn Fn(&str) -> bool| lines.iter().rev().take(80).map(|l| l.trim()).find(|l| f(&l.to_lowercase())).map(str::to_string);
    match set.kind.as_str() {
        "claude-ask" => {
            let at = lines.iter().rposition(|l| l.contains("User answered Claude's questions"))?;
            let mut pairs: Vec<(String, String)> = vec![];
            for l in &lines[at + 1..] {
                let t = l.trim().trim_start_matches('⎿').trim();
                match t.strip_prefix("· ").and_then(|r| r.split_once(" → ")) {
                    Some((q, a)) => pairs.push((q.trim().to_string(), a.trim().to_string())),
                    // An answer wrapped onto the next line.
                    None if !t.is_empty() && l.starts_with(' ') && !t.starts_with(['⏺', '✻', '❯', '•']) => match pairs.last_mut() {
                        Some((_, a)) => {
                            a.push(' ');
                            a.push_str(t);
                        }
                        None => break,
                    },
                    None => break,
                }
            }
            let pairs: Vec<(String, String)> = pairs.into_iter().map(|(q, a)| (q, plain(&a))).filter(|(_, a)| !a.is_empty()).collect();
            match pairs.as_slice() {
                [] => None,
                [(_, a)] => Some(a.clone()),
                _ => Some(
                    pairs
                        .iter()
                        .map(|(q, a)| {
                            let title = set.tabs.iter().find(|t| same_question(q, &t.question)).map(|t| t.title.trim()).filter(|t| !t.is_empty());
                            format!("{}: {a}", title.unwrap_or(q))
                        })
                        .collect::<Vec<_>>()
                        .join("; "),
                ),
            }
        }
        "claude-plan" => {
            let said = last(&|l| l.contains("approved claude's plan") || l.contains("rejected claude's plan"))?;
            Some(if said.to_lowercase().contains("approved") { "approved the plan".into() } else { "rejected the plan".into() })
        }
        "claude-permission" => {
            last(&|l| l.contains("user rejected") || l.contains("interrupted by user") || l.contains("doesn't want to proceed")).map(|_| "No".to_string())
        }
        "codex-menu" => {
            let said = last(&|l| l.contains("you approved codex") || l.contains("you canceled") || l.contains("you did not approve") || l.contains("you denied"))?;
            Some(said.trim_start_matches(['✔', '✓', '✗', '✘', '×', ' ']).trim().to_string())
        }
        _ => None,
    }
}

/// Whether a message's end asks the user outright: its last paragraph ends
/// on a question, or offers or asks with "want me to", "should I", "do you
/// want" and a question mark ("Want me to do both?"). Such a turn end is
/// the user's to answer, never read as asking nothing.
pub fn asks_directly(message: &str) -> bool {
    let mut plain = String::new();
    let mut in_code = false;
    for part in message.split("```") {
        if !in_code {
            plain.push_str(part);
        }
        in_code = !in_code;
    }
    let last = plain.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).last().unwrap_or("");
    let last: String = last.split('`').enumerate().filter(|(i, _)| i % 2 == 0).map(|(_, p)| p).collect::<Vec<_>>().join(" ");
    let lower = last.to_lowercase();
    let end = lower.trim_end_matches(|c: char| c.is_whitespace() || c == '*' || c == '_' || c == ')' || c == '"' || c == '\'');
    if end.ends_with(QUESTION_MARKS) {
        return true;
    }
    let offers = ["want me to", "should i ", "shall i ", "do you want", "would you like", "may i ", "ok to ", "okay to ", "which do you", "which one do", "soll ich", "möchtest du", "willst du"];
    lower.contains(QUESTION_MARKS) && offers.iter().any(|o| lower.contains(o))
}

/// It asks in so many words (`lower`: in lower case), question mark or not.
fn offers(lower: &str) -> bool {
    [
        "want me to", "should i ", "shall i ", "would you like", "do you want", "which do you prefer", "which one", "which would you",
        "let me know", "your call", "or should i", "do you prefer", "ok to ", "okay to ", "go ahead and", "should we", "any preference",
        "möchtest du", "soll ich", "willst du", "sollen wir", "lass mich wissen", "welche", "wie möchtest",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// Worth asking the brain: the message's end asks the user something.
/// Cheap and generous; the brain decides.
pub fn looks_like_question(message: &str) -> bool {
    // A `?` in code or a link isn't a question.
    let mut plain = String::new();
    let mut in_code = false;
    for part in message.split('`') {
        if !in_code {
            plain.push_str(part);
        }
        in_code = !in_code;
    }
    let plain: String = plain.split_whitespace().filter(|w| !w.contains("://") && !w.starts_with("](")).collect::<Vec<_>>().join(" ");
    let plain = plain.replace("](", " ");
    let chars: Vec<char> = plain.trim().chars().collect();
    let tail: String = chars[chars.len().saturating_sub(600)..].iter().collect();
    let end: String = chars[chars.len().saturating_sub(300)..].iter().collect();
    let lower = tail.to_lowercase();
    if end.contains(QUESTION_MARKS) || offers(&lower) {
        return true;
    }
    // Options laid out for a choice: "1. …", "2. …" or "a) …", "b) …" near the end, with a question word.
    let listed = tail.lines().filter(|l| {
        let t = l.trim_start();
        let b = t.as_bytes();
        b.len() > 3 && ((b[0].is_ascii_digit() && (b[1] == b'.' || b[1] == b')')) || (b[0].is_ascii_lowercase() && b[1] == b')'))
    });
    listed.count() >= 2 && ["option", "choose", "pick", "prefer", "which"].iter().any(|w| lower.contains(w))
}

/// What a message's end waits on the user to do (merge, approve, review,
/// test, decide, log in …), as the sentence that asks it, in plain words.
/// None when it ends without handing anything to the user. A sentence
/// counts when it is addressed to the user ("you", "the user"), names
/// something to do, and asks or waits for it ("please", "must", "once you",
/// "waiting for"); or says it waits on the user outright.
pub fn waits_for_user(message: &str) -> Option<String> {
    request_in(message, asks_the_user)
}

/// What a message's end may wait on the user to do, when only what it says is
/// *not* asked speaks against it ("You don't need to merge #12, but #13 waits
/// for your yes"): no rule of words tells that from "Nothing is waiting for
/// you", so the brain reads it (`doubt_set`); or what the session merges
/// after ("If the new prices are fine with you, I merge #12"). None when
/// `waits_for_user` sees a request, and when nothing in it hands the user
/// anything.
pub fn may_wait(message: &str) -> Option<String> {
    if waits_for_user(message).is_some() {
        return None;
    }
    request_in(message, may_hand_over)
}

/// Every sentence near the end of `message` that asks the user for something,
/// the last one first; `waits_for_user` names only that one.
pub fn waits_all(message: &str) -> Vec<String> {
    requests_in(message, asks_the_user).into_iter().filter(|s| !s.is_empty()).collect()
}

/// The same with those that may (`may_wait`).
pub fn may_wait_all(message: &str) -> Vec<String> {
    requests_in(message, may_hand_over).into_iter().filter(|s| !s.is_empty()).collect()
}

/// The last sentence near the end of `message` that `asks` finds a request in, in plain words.
fn request_in(message: &str, asks: fn(&str) -> bool) -> Option<String> {
    requests_in(message, asks).into_iter().next().filter(|s| !s.is_empty())
}

/// The sentences near the end of `message` that `asks` finds a request in, the last one first.
fn requests_in(message: &str, asks: fn(&str) -> bool) -> Vec<String> {
    let plain = plain_words(message);
    let chars: Vec<char> = plain.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(700)..].iter().collect();
    let sentences: Vec<String> = split_sentences(&tail);
    let mut found = vec![];
    // The last few sentences: a request in the middle of a long report isn't where it stopped.
    for (i, s) in sentences.iter().enumerate().rev().take(4) {
        if asks(s) {
            // "… so you need to merge it": what "it" is, from the sentence before.
            let s = match i.checked_sub(1).map(|p| &sentences[p]) {
                Some(prev) if refers_back(s) => format!("{prev} {s}"),
                _ => s.clone(),
            };
            // A heading ("For you to decide:") says whose it is, not what: with what follows it.
            let s = match sentences.get(i + 1) {
                Some(next) if is_heading(&sentences[i]) => format!("{}: {next}", s.trim_end_matches([':', ' '])),
                _ => s,
            };
            // Links aren't read out: "merge it: https://…/pull/1250" says "merge it".
            let words: Vec<&str> = s.split_whitespace().filter(|w| !w.contains("://")).collect();
            let s = words.join(" ");
            let s = s.trim().trim_start_matches(['-', '*', ' ']).trim_end_matches([':', ',', ' ']).trim();
            found.push(s.chars().take(300).collect());
        }
    }
    found
}

/// Whether what `message` asks at its end is the user's whoever gave the
/// session its work: a merge, a release or a deploy, something deleted,
/// money, secrets (`reason_of`). Read is what it says from the first sentence
/// on that asks or hands over something ("Shall I? That would delete it."),
/// what that refers back to, and what is listed to choose from; not the
/// report before it ("I pushed the branch").
pub fn the_users(message: &str) -> bool {
    let (asked, options) = asked_and_options(message, false);
    // The live system, named in the sentence before: "Production has the old price. Shall I change it?"
    let live = |s: &String| bare_words(s).iter().any(|w| matches!(w.as_str(), "production" | "prod" | "produktion") || w.to_lowercase().starts_with("live-"));
    if asked_and_options(message, true).0.iter().any(live) {
        return true;
    }
    asked.iter().any(|s| on_the_list(s)) || options.iter().any(|l| reason_of(l, None).is_some() || the_list_in_words(l) || crate::spend::spends(l))
}

/// What `message` asks at its end, in its own words, and the options it lists.
/// `about`: each with the sentence before it, whether it points there or not.
pub(crate) fn asked_parts(message: &str, about: bool) -> Vec<String> {
    let (asked, options) = asked_and_options(message, about);
    asked.into_iter().chain(options).collect()
}

/// The sentences from the first one near the end of `message` that asks
/// something, each with what it is about when it doesn't name it; and the
/// lines of its lists.
fn asked_and_options(message: &str, about: bool) -> (Vec<String>, Vec<String>) {
    let plain = plain_words(message);
    let chars: Vec<char> = plain.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(1500)..].iter().collect();
    let sentences = split_sentences(&tail);
    let asks = |s: &String| s.contains(QUESTION_MARKS) || asks_the_user(s);
    // ("Let me know whether …": asked in other words, so its last sentences are read.)
    let from = sentences.iter().position(asks).unwrap_or(sentences.len().saturating_sub(4));
    // "It can be deleted. It's old. Shall I?": a question that names nothing is about what stands before it.
    let bare = |s: &str| s.split_whitespace().count() <= 5 || ["go ahead", "proceed", "do so", "go on"].iter().any(|w| s.to_lowercase().contains(w));
    let asked = sentences.iter().enumerate().skip(from).map(|(i, s)| {
        let before = if bare(s) { 2 } else { usize::from(about || refers_back(s)) };
        sentences[i.saturating_sub(before)..=i].join(" ")
    });
    let listed = |l: &str| {
        let mark = l.trim_start().split_whitespace().next().unwrap_or("");
        matches!(mark, "-" | "•" | "–") || (mark.chars().count() <= 3 && mark.ends_with(['.', ')']))
    };
    (asked.collect(), tail.lines().filter(|l| listed(l)).map(String::from).collect())
}

/// `the_users`, for one of its sentences.
/// The ESCALATE list in more words, as somebody asks for it: deleting and
/// resetting, rolling out and back, the live system, access, what goes to
/// other people, what stops or installs a program. Only for whose question it
/// is: a tower asked too often costs a yes, one asked too seldom a card.
fn the_list_in_words(sentence: &str) -> bool {
    const PARTS: &[&str] = &[
        "button", "buttons", "page", "pages", "form", "forms", "link", "links", "screen", "field", "fields", "dialog", "view", "component", "icon", "tab", "flow", "endpoint", "route", "test", "tests", "handler", "template", "function", "helper", "hook", "column", "label", "switch", "seite", "knopf", "formular",
    ];
    let ws = bare_words(sentence);
    let next = |i: usize| ws.get(i + 1).map_or("", String::as_str);
    // ("The reset button" is a thing.)
    let done = |of: &[&str]| ws.iter().enumerate().any(|(i, w)| of.contains(&w.as_str()) && !PARTS.contains(&next(i)));
    let has = |of: &[&str]| ws.iter().any(|w| of.contains(&w.as_str()));
    let l = format!(" {} ", ws.join(" "));
    let said = |of: &[&str]| of.iter().any(|p| l.contains(&format!(" {p} ")));
    let object = |i: usize| matches!(next(i), "it" | "this" | "that" | "them" | "the" | "a" | "an" | "in" | "to" | "out");
    let as_verb = |of: &[&str]| ws.iter().enumerate().any(|(i, w)| of.contains(&w.as_str()) && object(i));
    done(&[
        // Deleting, resetting.
        "reset", "resetting", "clean", "cleaning", "cleanup", "remove", "removing", "discard", "discarding", "entferne", "entfernen", "aufräumen", "leeren", "zurücksetzen", "gone", "überschreiben", "überschreibe", "verwerfen", "wegwerfen",
        // Out and back.
        "rollback", "rollout", "ausrollen", "zurückrollen", "ausspielen", "einspielen", "freischalten", "freigeben", "ship",
        // The live system.
        "live", "migrate", "migrating", "migration", "migrations", "migrieren", "umstellen", "umschalten",
        // Access.
        "public", "öffentlich", "access", "zugriff", "zugang", "login", "einloggen", "anmelden", "invite", "einladen", "admin", "anonymous", "rotate", "permission", "permissions", "berechtigung", "berechtigungen",
        // To other people.
        "email", "mailen", "tweet", "posten", "notify", "ping", "upload", "hochladen", "antworten", "antworte", "benachrichtigen", "benachrichtige", "verschicken", "verschicke", "versenden", "abschicken", "abschicke", "schicken", "schicke",
        // Programs.
        "kill", "terminate", "anhalten", "global", "globally", "rent", "mieten", "miete", "restart", "restarting", "reboot", "neustarten", "beenden", "beende", "stoppen", "stoppe", "install", "installing", "uninstall", "installieren", "installiere", "deinstallieren",
    ]) || said(&[
        "roll back", "roll it back", "roll this back", "roll them back", "roll out", "roll it out", "roll this out", "clean up", "clean it up", "clean them up", "clean that up", "throw it away", "throw them away", "log in", "log into", "sign in", "sign into", "melde dich", "app store", "play store", "to the store", "in den store", "git tag", "take it down",
        "comment on", "reply to", "send now", "open an issue", "ticket eröffnen", "a review from", "answer her", "answer him", "answer them", "open it up", "for everyone", "for all users", "für alle", "neu starten",
    ]) || as_verb(&["send", "post", "mail", "empty", "message", "upgrade"])
        || ws.iter().enumerate().any(|(i, w)| w == "tag" && (matches!(next(i), "it" | "the" | "this") || next(i).trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())))
        || (has(&["turn", "switch", "point", "move", "schalte", "schalten"]) && has(&["flag", "feature", "everyone", "customers", "kunden", "site", "server", "domain", "traffic", "database", "datenbank", "server"]))
        || (has(&["stop", "stopping", "halt", "pause"]) && has(&["session", "sessions", "server", "service", "process", "job", "run", "program"]))
        || (has(&["share", "sharing", "teilen", "teile"]) && has(&["with", "mit"]))
}

/// Why a card of a question that was put to a tower first is the user's.
pub const PASSED_ON: &str = "the tower that gave the work passed it on to you";
pub const ON_THE_LIST: &str = "what it asks is always yours";

/// The words make what `set` asks the user's, whatever the tower that was
/// asked says of it. (Beside `must_escalate`, which holds for every question.)
pub fn kept(set: &QuestionSet) -> bool {
    the_users(&set.title) || set.tabs.iter().any(|t| the_users(&t.question))
}

fn on_the_list(sentence: &str) -> bool {
    // A build in `target/release/`, a folder `shop-release`, a flag `--release`: a name, nothing that goes out.
    let named = |w: &str| w.starts_with("--release") || (!w.contains("://") && (w.starts_with(['~', '/', '.']) || w.matches('/').count() > 1 || w.starts_with("target/")));
    let l = sentence.to_lowercase().split_whitespace().map(|w| if named(w.trim_start_matches(['(', '"', '\'', '`'])) { w.replace("release", "") } else { w.to_string() }).collect::<Vec<_>>().join(" ");
    if the_list_in_words(&l) {
        return true;
    }
    // Said of it, too: "It can be deleted. Shall I?"
    let said = ["merg", "delet", "deploy", "releas", "publish", "overwrit", "wipe", "erase", "purge", "go live", "goes live"];
    // The push of its own branch is no question of the user's; one to a branch others share is.
    let named = bare_words(&l);
    let any = |of: &[&str]| named.iter().any(|w| of.contains(&w.as_str()));
    let shared = any(&["main", "master", "dev", "develop", "prod", "production", "force"]);
    // In more words than the rule for prompts has: a tower asked too seldom costs a card, one too often a yes.
    let costs = any(&["passwort", "löschen", "lösche", "veröffentlichen"]) || crate::spend::spends(sentence);
    let words: Vec<&str> = l.split_whitespace().filter(|w| shared || !w.starts_with("push")).collect();
    costs || said.iter().any(|w| l.contains(w)) || reason_of(&words.join(" ").replace("removed", "remove").replace("dropped", "drop"), None).is_some()
}

/// A turn's end that only says the session is ready: it waits for
/// instructions, has no task yet, stands by. Nothing in it is for the user
/// to do or decide, so on its own it is no wait (`waits_for_user` takes
/// "waiting for your instructions" for one). True when, among the last few
/// sentences, one says so and none hands the user anything else (a merge, a
/// review, a question) or says something is wrong (it is blocked, it failed).
pub fn ready_only(message: &str) -> bool {
    let plain = plain_words(message);
    let chars: Vec<char> = plain.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(700)..].iter().collect();
    let trouble = [
        "blocked", "stuck", "error", "failed", "fails", "failing", "can't", "cannot", "couldn't", "could not", "unable", "missing", "denied", "not allowed",
        "i need", "requires your", "fehlgeschlagen", "fehler",
        // Something didn't go as it should, in other words: the user is told, not left with "is ready".
        "n't", " not ", "rejected", "refused", "timed out", "conflict", "broke", "crash", "wrong", "problem", "abgelehnt", " nicht ",
    ];
    let mut ready = false;
    for s in split_sentences(&tail).iter().rev().take(4) {
        if says_ready(s) {
            ready = true;
            continue;
        }
        let l = s.to_lowercase().replace(['’', '‘'], "'");
        if hands_over(s) || s.contains(QUESTION_MARKS) || trouble.iter().any(|w| l.contains(w)) {
            return false;
        }
    }
    ready
}

/// One sentence says the session is ready for instructions, and names
/// nothing for the user to do.
fn says_ready(sentence: &str) -> bool {
    let l = format!(" {} ", sentence.to_lowercase().replace(['’', '‘'], "'").replace([',', ';', ':', '(', ')', '"', '.', '!', '?'], " "));
    let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
    let l = format!(" {l} ");
    // It waits (or is ready) for instructions or a task, in so many words.
    let verbs = ["waiting for", "wait for", "waits for", "waiting on", "wait on", "await", "awaiting", "ready for", "standing by for"];
    let objects = [
        "your instruction", "instruction", "my instruction", "further instruction", "your next instruction", "the next instruction", "more instruction",
        "new instruction", "your next task", "a task", "your task", "the next task", "my next task", "the first task", "your first task", "a new task",
    ];
    let outright = [
        "no task yet", "have no task", "no tasks yet", "don't have a task", "do not have a task", "no instructions yet", "ready when you are", "standing by",
        "tell me what to do", "what would you like me to do", "what would you like me to work on", "what should i work on", "how can i help",
        "auf deine anweisung", "auf anweisungen", "auf weitere anweisungen", "noch keine aufgabe",
    ];
    let ready = outright.iter().any(|p| l.contains(p)) || verbs.iter().any(|v| objects.iter().any(|o| l.contains(&format!(" {v} {o}"))));
    if !ready {
        return false;
    }
    // Something concrete beside it: not only ready.
    let concrete = [
        "merg", " pr ", "pull request", "approv", "review", "test", "deploy", "releas", "decid", "decision", "confirm", "sign off", "sign-off", "log in",
        "login", "sign in", "click", "verify", "check", "look at", "restart", "install", "permission", "access", "credential", "token", "password", "secret",
        "blocked", "stuck", "error", "fail", "can't", "cannot", "unable", "conflict", " which ", "whether", "before i ", " how to ", "freigeb", "freigabe",
        "prüf", "entscheid", "bestätig",
    ];
    let numbered = sentence.split('#').skip(1).any(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    !numbered && !concrete.iter().any(|w| l.contains(w))
}

/// A sentence that names what it is about only by "it", "this", "them":
/// no PR or issue number, link or file of its own.
fn refers_back(sentence: &str) -> bool {
    // A link isn't said, so it doesn't name anything.
    let sentence: String = sentence.split_whitespace().filter(|w| !w.contains("://")).collect::<Vec<_>>().join(" ");
    let l = format!(" {} ", sentence.to_lowercase().replace([',', ';', ':', '.', '!', '?'], " "));
    let pronoun = [" it ", " this ", " that ", " them ", " these ", " those ", " both of ", " either of ", " es ", " ihn ", " beide "].iter().any(|w| l.contains(w));
    let concrete = sentence.contains('#') || sentence.contains('/') || l.contains(" pr ") || l.contains(" apk ");
    pronoun && !concrete
}

/// A sentence that only heads what follows: it ends on a colon ("For you
/// to decide:"), or is a few words with no full stop ("Waiting on you").
fn is_heading(sentence: &str) -> bool {
    let t = sentence.trim();
    t.ends_with(':') || (t.split_whitespace().count() <= 4 && !t.ends_with(['.', '!', '?', '؟']))
}

/// What a message at a turn's end asks of the user, so that the same question
/// asked again reads the same: the whole message, whatever its case and the
/// punctuation around its words, commands as they are written. No part of it
/// is left out, not even a report in front: "Shall I merge #12 anyway?" is
/// another question once the report says that the order tests fail. One told
/// twice costs a look, one kept silent is a yes to something unseen.
pub fn what_it_asks(message: &str) -> String {
    let (mut words, mut code) = (vec![], false);
    for line in message.lines().map(str::trim) {
        if line.starts_with("```") {
            code = !code;
        } else if code {
            words.push(line.to_string());
        } else {
            // (Links stay: `[text](url)` is its text and where it goes. "**Shall I?** It takes a minute." is two sentences.)
            for s in split_sentences(&line.replace("](", " ").replace('[', "").replace("**", "")) {
                words.extend(bare_words(without_lead(&s)));
            }
            // A command once more, letter by letter: `-d` and `-D` are two.
            words.extend(line.split('`').skip(1).step_by(2).map(String::from));
        }
    }
    words.join(" ")
}

/// What the turn's end `set` is about asks (`what_it_asks`), and the words the
/// brain put it in, once it has read it: those are what the card says. (Not
/// the ones taken from the message itself: a wait's, or its last question.)
pub fn turn_asks(set: &QuestionSet) -> String {
    let mut asks = what_it_asks(if set.message.is_empty() { &set.detail } else { &set.message });
    let own = what_it_asks(&last_question(&set.detail));
    for t in set.tabs.iter().filter(|_| !is_wait(&set.reason)).map(|t| what_it_asks(&t.question)).filter(|t| *t != own) {
        asks = format!("{asks} | {t}");
    }
    asks
}

/// Latin and Persian (Arabic).
const QUESTION_MARKS: [char; 2] = ['?', '؟'];

/// "Still open: please confirm …": what only says that it is asked again.
fn without_lead(sentence: &str) -> &str {
    #[rustfmt::skip]
    const LEAD: &[&str] = &[
        "still", "open", "waiting", "waits", "for", "on", "you", "your", "the", "user", "users", "my", "earlier", "from", "before", "is", "it", "and", "to", "answer", "again", "reminder", "question",
        "noch", "immer", "offen", "warte", "ich", "auf", "dich", "deine", "antwort", "erinnerung", "frage",
    ];
    match sentence.split_once(": ") {
        Some((lead, rest)) if bare_words(lead).iter().all(|w| LEAD.contains(&w.as_str())) => rest,
        _ => sentence,
    }
}

/// Its words without the punctuation around them and without a "please"; a
/// word in lower case, anything with a sign or a number in it as it is
/// written ("-5", "#12", "HEAD^", "-D", "/shop/menu/*").
fn bare_words(text: &str) -> Vec<String> {
    let around = |c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '؟' | '،' | '؛' | '"' | '“' | '”' | '„' | '«' | '»' | '(' | ')' | '[' | ']' | '{' | '}' | '`' | '_' | '…' | '|' | '•');
    text.split_whitespace()
        // ("isn't" is one word, whichever apostrophe it has.)
        // (What a name starts with is part of it: "./shop" isn't "/shop", ".env" isn't "env".)
        .map(|w| w.trim_end_matches(around).trim_start_matches(|c| around(c) && !matches!(c, '.' | '_')).replace(['\'', '’', '‘'], ""))
        .filter(|w| !w.is_empty() && !["-", "–", "—", "*"].contains(&w.as_str()))
        .map(|w| if w.chars().all(char::is_alphabetic) { w.to_lowercase() } else { w })
        .filter(|w| !matches!(w.as_str(), "please" | "bitte"))
        .collect()
}

/// Markdown and code out of the way, links as their text, one line.
fn plain_words(message: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in message.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    // [text](url) → text; **bold** and `code` → their words.
    let mut s = String::new();
    let mut rest = out.as_str();
    while let Some(i) = rest.find("](") {
        let Some(j) = rest[i..].find(')') else { break };
        s.push_str(&rest[..i]);
        rest = &rest[i + j + 1..];
    }
    s.push_str(rest);
    s.replace(['[', '*', '`', '_'], "").replace("  ", " ")
}

/// Sentences: ends at `.`, `!`, `?` (`؟`) before a space, and at line breaks.
fn split_sentences(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '\n' {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
            continue;
        }
        cur.push(c);
        let next = chars.get(i + 1).copied();
        if matches!(c, '.' | '!' | '?' | '؟') && next.is_none_or(char::is_whitespace) {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out.into_iter().map(|s| s.trim().to_string()).filter(|s| s.chars().any(char::is_alphanumeric)).collect()
}

/// Outright: it's the user's move.
const OUTRIGHT: [&str; 14] = [
    "waiting for you", "waiting on you", "waiting for your", "waiting on your", "over to you", "your turn", "in your court",
    "needs your", "need your", "pending your", "up to you", "ich warte auf dich", "warte auf deine", "du bist dran",
];

/// `sentence` in lower case, without what it says is not asked of the user:
/// "Nothing is waiting for you here", "you don't need to merge it", "nothing
/// that you have to check", "it was
/// waiting for your yes", "it isn't waiting for you", and a quoted "Waiting
/// for you:". Only that part goes, so "Nothing has changed: it still needs
/// your merge" and "You don't need to merge it, but I need your yes" ask as
/// before. In doubt it stays: a card too many costs a look, one too few a wait.
fn without_what_is_not_asked(sentence: &str, needless_too: bool) -> String {
    let mut s = format!(" {} ", sentence.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'").split_whitespace().collect::<Vec<_>>().join(" "));
    let asks_outright = |t: &str| OUTRIGHT.iter().any(|o| t.contains(o));
    // In quotes: what a card or another session says.
    for (open, close) in [('"', '"'), ('\u{201c}', '\u{201d}')] {
        let mut from = 0;
        while let Some(a) = s[from..].find(open).map(|i| from + i)
            && let Some(b) = s[a + open.len_utf8()..].find(close).map(|i| a + open.len_utf8() + i + close.len_utf8())
        {
            from = if asks_outright(&s[a..b]) {
                s.replace_range(a..b, " ");
                a
            } else {
                b
            };
        }
    }
    // Over, or not so.
    for who in ["you", "your"] {
        for how in ["was", "were", "had been", "isn't", "aren't", "is not", "are not", "not", "no longer"] {
            for on in ["for", "on"] {
                s = s.replace(&format!(" {how} waiting {on} {who}"), " ");
            }
        }
    }
    for how in ["isn't", "is not", "not"] {
        s = s.replace(&format!(" {how} what i'm waiting for"), " ");
    }
    // "Nothing is waiting for you except the merge", "… until you say so": something is.
    if ["except", "other than", "apart from", "besides", "aside from", "nothing but", " until you", " unless you"].iter().any(|w| s.contains(w)) {
        return s;
    }
    // Part by part: up to a comma, a colon or an "and".
    let mut parts = vec![String::new()];
    for w in s.split_whitespace() {
        if matches!(w, "and" | "but" | "so" | "while" | "because" | "\u{2014}" | "\u{2013}" | "-") {
            parts.push(String::new());
        }
        let part = parts.last_mut().unwrap();
        part.push_str(w);
        part.push(' ');
        if w.ends_with([',', ';', ':', ')']) {
            parts.push(String::new());
        }
    }
    parts.retain(|p| {
        let p = format!(" {} ", p.replace(|c: char| !c.is_alphanumeric() && c != '\'', " ").split_whitespace().collect::<Vec<_>>().join(" "));
        // "Nothing in this space is waiting for you"; not "the PR with nothing to deploy is waiting for you".
        let none = [" nothing ", " none ", " nobody ", " no one "].iter().filter_map(|n| p.find(n).map(|i| &p[i + n.len() - 1..])).any(|after| {
            let at = OUTRIGHT.iter().copied().chain([" for you "]).filter_map(|o| after.find(o)).min();
            at.is_some_and(|i| !after[..i].contains(" to "))
        });
        let spared = [" you don't need ", " you don't have to ", " you needn't ", " you do not need ", " you do not have to "].iter().any(|n| p.contains(n));
        // "Nothing else that you have to check", "nothing you must sign".
        let needless = needless_too && p.split_once(" nothing ").is_some_and(|(_, after)| {
            let mut w = after.split(' ').skip_while(|w| ["else", "more", "left", "that"].contains(w));
            w.next() == Some("you") && matches!((w.next(), w.next()), (Some("must"), _) | (Some("need" | "have"), Some("to")))
        });
        !(none || ((spared || needless) && !p.contains(" if ")))
    });
    format!(" {} ", parts.concat().trim())
}

/// One sentence hands something to the user.
pub(crate) fn asks_the_user(sentence: &str) -> bool {
    hands_over(&without_what_is_not_asked(sentence, true))
}

/// The words of `sentence`, taken as they stand, hand something to the user
/// (also when it says that they needn't: `may_wait`). For what the tower does
/// by itself when nothing else is asked: there a doubt counts as a request.
pub(crate) fn hands_over(sentence: &str) -> bool {
    let l = format!(" {} ", sentence.to_lowercase().replace([',', ';', ':', '(', ')', '"', '\''], " "));
    // Nothing for them to do.
    let nothing = ["do not need", "no need", "nothing for you", "nothing to do", "no action", "you can ignore", "not needed", "nothing waits for you", "nichts wartet auf d"];
    if nothing.iter().any(|n| l.contains(n)) {
        return false;
    }
    if OUTRIGHT.iter().any(|p| l.contains(p)) {
        return true;
    }
    let to_user = [" you ", " your ", " the user ", " du ", " dich ", " dein ", " deine ", " deinen "].iter().any(|w| l.contains(w));
    let act = [
        "merge", "approv", "review", "test", "decide", "decision", "confirm", "sign off", "sign-off", "log in", "login", "click", "verify",
        "check", "look at", "restart", "install", "mergt", "freigeb", "freigabe", "prüf", "entscheid", "bestätig", "teste",
    ]
    .iter()
    .any(|w| l.contains(w));
    let ask = [
        " need to ", " needs to ", " must ", " please ", " once you", " when you", " after you", " as soon as you", "ready for you", "for you to ",
        " have to ", " has to ", "can you ", "could you ", " wait for ", " waiting ", " i'll wait", " bitte ", " musst ", " sobald du", " warte ",
    ]
    .iter()
    .any(|w| l.contains(w));
    // "Please merge PR #1250.", "Bitte prüfe …": asked without a "you".
    let imperative = [" please ", " bitte "].iter().any(|w| l.contains(w));
    // "It waits for your merge of dev into main." (A PR's merge has its card; anything else that "waits for your …"
    // mostly says again what was asked before, or stands beside the question itself.)
    let waits = [" waits for you", " wartet auf dich", " wartet auf dein"].iter().any(|w| l.contains(w));
    (to_user && act && ask) || (imperative && act) || (waits && crate::decisions::no_prs_merge(sentence))
}

/// The same, or it has the session merge once the user did or said something:
/// it may wait for that.
fn may_hand_over(sentence: &str) -> bool {
    // (As it stands, or without all but "nothing you have to …": beside that an older "no need" would keep the whole
    // sentence from being read, also what it leaves open: "…, and nothing you have to test but the merge of #12".)
    hands_over(sentence) || hands_over(&without_what_is_not_asked(sentence, false)) || crate::decisions::merges_after_them(sentence)
}

/// A text set for a turn that waits on the user (`waits_for_user`): its
/// question is the request, and it is the user's from the start (escalated,
/// with why), so the brain isn't asked to answer it.
pub fn wait_set(session: &str, name: &str, message: &str, request: &str, context: &str) -> QuestionSet {
    let mut q = text_set(session, name, message, context);
    q.title = request.to_string();
    if let Some(t) = q.tabs.first_mut() {
        t.question = request.to_string();
    }
    q.state.decision = crate::daemon::card::Decision::Escalated;
    q.reason = WAITS.to_string();
    q
}

/// A wait set's `reason`: what the card says about why it's the user's.
pub const WAITS: &str = "it waits for you to do this";

/// A wait set's reason: `WAITS`, maybe with why the tower doesn't do it itself ("…: a database migration would go out with it").
pub fn is_wait(reason: &str) -> bool {
    reason.starts_with(WAITS)
}

/// The `reason` of a question asked at the end of a turn the user typed in
/// the session's own terminal: theirs, as it is, with no note to the brain.
pub const TYPED_THERE: &str = "asked at the end of a turn you typed in its terminal";

/// `question`, on the card of a turn that ended with `message`, is in the session's own words: one that is
/// taken from there (`text_set`, `wait_set`, `doubt_set`). Any other a tower worded, and its session never saw it.
pub fn in_its_own_words(message: &str, question: &str) -> bool {
    let asks = what_it_asks(question);
    // (All a turn waits for is among what it may.)
    std::iter::once(last_question(message)).chain(may_wait_all(message)).any(|q| what_it_asks(&q) == asks)
}

/// All a turn's end said, as far as it is kept.
pub fn message_of(set: &QuestionSet) -> &str {
    if set.message.is_empty() { &set.detail } else { &set.message }
}

/// What a turn's end asks and the sentence before it, which says of what
/// ("The staging database is full. Shall I delete the old backups?"): what
/// its card says while another one ends on the same words.
/// In the message's own words, also when the brain has put it in others.
pub fn asks_line(set: &QuestionSet) -> String {
    let Some(asked) = set.tabs.first().map(|t| t.question.trim()).filter(|q| set.kind == "text" && !q.is_empty()) else { return String::new() };
    let words = |t: &str| t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect::<Vec<_>>().join(" ");
    let sentences = split_sentences(&plain_words(message_of(set)));
    let at = |asked: &str| {
        let first = split_sentences(&plain_words(asked)).first().map(|s| words(s)).unwrap_or_default();
        sentences.iter().rposition(|s| words(s) == first)
    };
    let own = last_question(message_of(set));
    let (asked, i) = match (at(asked), at(&own)) {
        (Some(i), _) => (asked, i),
        (None, Some(i)) => (own.trim(), i),
        // (Not a sentence of its own there: all that is kept says it.)
        (None, None) => return asked.to_string(),
    };
    let before = i.checked_sub(1).map(|i| sentences[i].as_str()).filter(|b| !words(asked).contains(&words(b)));
    before.map(|b| format!("{b} {asked}")).unwrap_or_else(|| asked.to_string())
}

/// The `reason` of a question put to the tower whose instruction its turn
/// was on (`QuestionSet::asks_tower`), until that tower says a word.
pub const ASKED_TOWER: &str = "put to the tower whose instruction it works on";

/// Why it is the user's after all.
pub const NO_WORD: &str = "the tower whose instruction it works on didn't answer in ten minutes";
pub const NO_TOWER: &str = "the tower whose instruction it works on can't be reached";

/// What is said of a turn that waits on the user.
pub fn wait_line(name: &str, request: &str) -> String {
    format!("{name} waits for you: {}", request.trim_end_matches(['.', '!']))
}

/// The question it seems to ask, until the brain says: the last sentence with a `?`.
fn last_question(message: &str) -> String {
    let flat = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(q) = flat.rfind(QUESTION_MARKS) else { return flat.chars().rev().take(160).collect::<Vec<_>>().into_iter().rev().collect() };
    let before = &flat[..q];
    // A sentence ends at ". ", "! " or ": ", not inside a word ("notes.md", "v2.1", "https:").
    let start = before
        .char_indices()
        .filter(|(i, c)| ['.', '!', ':'].contains(c) && before[i + c.len_utf8()..].starts_with(' '))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    let end = q + flat[q..].chars().next().map_or(0, char::len_utf8);
    flat[start..end].trim().to_string()
}

/// A question set for a message that ends asking something (kind `text`).
pub fn text_set(session: &str, name: &str, message: &str, context: &str) -> QuestionSet {
    let tail: String = {
        let c: Vec<char> = message.trim().chars().collect();
        c[c.len().saturating_sub(1500)..].iter().collect()
    };
    let tab = Tab { title: "Reply".into(), question: last_question(&tail), allows_other: true, ..Default::default() };
    let mut q = QuestionSet {
        session: session.into(),
        name: name.into(),
        kind: "text".into(),
        title: tab.question.clone(),
        detail: tail,
        context: context.into(),
        tabs: vec![tab],
        submit_state: "single".into(),
        status: "open".into(),
        ..Default::default()
    };
    q.id = id_of(session, "text", &[], &q.detail, "");
    if message.trim().chars().count() > q.detail.chars().count() {
        q.message = crate::gist::end_of(message, crate::decisions::READ);
    }
    q
}

/// The `reason` of a turn that may wait for the user (`may_wait`), until the
/// brain has read whether it does.
pub const MAY_WAIT: &str = "it may be waiting for you";

/// Why such a turn is the user's, once the brain has read a request in it: a
/// wait like any other from then on (`is_wait`).
pub const DOES_WAIT: &str = "it waits for you to do this: as the tower reads it";

/// A set for a turn that may wait for the user (`may_wait`: `request`). The
/// brain says whether it does; what it asks is the user's to answer.
pub fn doubt_set(session: &str, name: &str, message: &str, request: &str, context: &str) -> QuestionSet {
    let mut q = text_set(session, name, message, context);
    q.title = request.to_string();
    if let Some(t) = q.tabs.first_mut() {
        t.question = request.to_string();
    }
    q.reason = MAY_WAIT.into();
    q
}

/// The brain still has to read whether `set` waits for the user at all.
pub fn in_doubt(set: &QuestionSet) -> bool {
    set.kind == "text" && set.reason == MAY_WAIT
}

/// What the brain is to read of a turn's last message that waits for nothing
/// outright (`waits_for_user`): a question, or what may be a request. None: it
/// asks nothing.
pub fn turn_question(session: &str, name: &str, message: &str, context: &str) -> Option<QuestionSet> {
    if looks_like_question(message) {
        return Some(text_set(session, name, message, context));
    }
    may_wait(message).map(|r| doubt_set(session, name, message, &r, context))
}

/// The one-line message the brain gets for a message that may ask the user something.
pub fn text_note(set: &QuestionSet) -> String {
    let mut body = json!({ "id": set.id, "session": set.session, "name": set.name, "asked": set.context, "message": set.detail });
    if !set.asks_tower.is_empty() {
        body["yours"] = json!(true);
    } else if in_doubt(set) {
        body["may_wait"] = json!(set.title);
    }
    format!("[question-text] {} {} {}", set.session, set.id, serde_json::to_string(&body).unwrap_or_default())
}

/// The brain's reading of a text question set: the questions it asks (each
/// with three recommended replies). `[{"question": "...", "options": [{label, why, choice}]}]`
/// (or `{"tabs": [...]}`); `choice` is `{"other": "<the reply>"}`.
pub fn text_recs(v: &Value) -> Result<(Vec<Tab>, Vec<TabRecs>)> {
    let list = v.get("tabs").or_else(|| v.get("questions")).unwrap_or(v).as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        bail!("give the questions it asks (or --none when it asks nothing)");
    }
    let mut tabs = vec![];
    let mut recs = vec![];
    for (i, q) in list.iter().enumerate() {
        let question = q["question"].as_str().unwrap_or("").trim().to_string();
        if question.is_empty() {
            bail!("question {}: its text is missing", i + 1);
        }
        let tab = Tab { title: q["title"].as_str().map(String::from).unwrap_or_else(|| format!("Question {}", i + 1)), question, allows_other: true, ..Default::default() };
        let mut kept = vec![];
        for o in q["options"].as_array().into_iter().flatten().take(3) {
            let r: Rec = serde_json::from_value(o.clone())?;
            let reply = r.choice.get("other").and_then(Value::as_str).or_else(|| r.choice.as_str()).unwrap_or("").trim().to_string();
            if r.label.trim().is_empty() || reply.is_empty() {
                bail!("question {}: each recommendation needs a label and the reply as {{\"other\": \"text\"}}", i + 1);
            }
            kept.push(Rec { choice: json!({ "other": reply }), ..r });
        }
        recs.push(TabRecs { tab: i, options: kept });
        tabs.push(tab);
    }
    Ok((tabs, recs))
}

/// One reply to a text question set: each question's answer (numbered when
/// there are several), files attached as the panel does.
/// The user's own words in `answers`: what they typed or said (a string
/// choice, an `other` or `spoken`), not an option they picked. None: they
/// only picked.
pub fn users_words(answers: &[Answer]) -> Option<String> {
    let words: Vec<String> = answers
        .iter()
        .filter_map(|a| match &a.choice {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Object(o) => o.get("other").or_else(|| o.get("spoken")).and_then(Value::as_str).map(|s| s.trim().to_string()),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .collect();
    (!words.is_empty()).then(|| words.join("\n"))
}

pub fn compose_reply(set: &QuestionSet, answers: &[Answer]) -> Result<String> {
    if answers.is_empty() {
        bail!("no answer");
    }
    let mut parts: Vec<(usize, String)> = vec![];
    let mut files: Vec<String> = vec![];
    for a in answers {
        let Some(tab) = set.tabs.get(a.tab) else { bail!("there is no question {}", a.tab) };
        let text = match &a.choice {
            Value::String(s) => s.clone(),
            Value::Object(o) => {
                let mut v: Vec<String> = o.get("options").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).filter_map(|i| tab.options.get(i as usize).map(|x| x.label.clone())).collect();
                if let Some(t) = o.get("other").or_else(|| o.get("spoken")).and_then(Value::as_str) {
                    v.push(t.to_string());
                }
                v.join("; ")
            }
            Value::Number(i) => tab.options.get(i.as_u64().unwrap_or(u64::MAX) as usize).map(|o| o.label.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        if text.trim().is_empty() && a.attachments.is_empty() {
            bail!("question {}: no answer", a.tab + 1);
        }
        parts.push((a.tab, text.trim().to_string()));
        files.extend(a.attachments.iter().cloned());
    }
    parts.sort_by_key(|(t, _)| *t);
    let body = if set.tabs.len() > 1 || parts.len() > 1 {
        parts.iter().map(|(t, text)| format!("{}. {text}", t + 1)).collect::<Vec<_>>().join("\n")
    } else {
        parts[0].1.clone()
    };
    if files.is_empty() {
        return Ok(body);
    }
    let markers: Vec<String> = files
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            crate::daemon::lan::marker(crate::daemon::lan::file_kind(&name, None, &[]), i + 1, &name)
        })
        .collect();
    // As the panel attaches them, keeping the reply's lines (it is typed into the session as it is).
    Ok(format!("{} [attached: {}]", crate::daemon::lan::with_markers(&body, &markers), files.join(" | ")))
}

// ---- the 90/10 rule: what the user must decide ----

/// Why a question set must go to the user whatever the brain says: it
/// deploys or releases, pushes or merges to a shared branch, deletes or
/// overwrites, rewrites git history, runs as root, kills processes, skips
/// the checks, touches infrastructure, secrets or money. None: the brain may
/// answer it itself if it's routine. Words are matched whole ("prod" isn't
/// "prompt", "push" isn't "pushd"); a permission prompt's command is in its
/// title and detail, so the command itself is checked. A shell command
/// (`shell_command`) pushes or merges only by a real `git push`, `git
/// merge`, `gh pr merge` in it (`pushes_or_merges`): not by the words of
/// what it writes (a heredoc into `cat` or `tee`, `echo` and `printf`),
/// nor by what the session was asked. The other rules read a shell prompt
/// the same way (`prompt_text`): its title and its command, its data left
/// out; never Claude Code's own notices about it ("Dangerous rm operation
/// not ruled out"), nor the session's task. A command whose start the screen
/// cut, while Claude Code can't rule out a removal, stays the user's unless
/// the transcript gave it whole. A file prompt is read by its files alone
/// (`file_write`, `file_hard`): a secret, deploy or infrastructure config,
/// Claude's settings, hooks or plugins; never the text it writes. A prompt
/// that only writes Claude's own memory or notes (`memory_yes`) is none of
/// these.
pub fn must_escalate(set: &QuestionSet) -> Option<&'static str> {
    // Before all that: what can't be read whole.
    if unread(set) {
        return Some(UNREAD);
    }
    if too_long(set) {
        return Some(TOO_LONG);
    }
    if memory_note(set, false).is_some() {
        return None;
    }
    // A file prompt: by the files it writes, never by their text.
    if let Some(f) = file_write(set) {
        return file_hard(&f);
    }
    // A question at the end of a turn: what it asks and what its answers would
    // do (`asked_text`), never the report it came at the end of, nor the
    // session's task. A dialog ("Go ahead?") still reads its task.
    let (text, command) = if set.kind == "text" { (asked_text(set), None) } else { prompt_text(set, true, true) };
    reason_of(&text, command.as_deref())
        // (Read without the session's task: what it builds may sell things all day.)
        .or_else(|| crate::spend::asked(set).then_some("it spends money"))
        .or_else(|| cut_with_rm_warning(set).then_some("Claude Code can't rule out an rm, and the command's start isn't shown"))
        .or_else(|| rm_warning(set).then_some(RM_WARNED))
}

/// Why a prompt that can't be read whole is the user's: its card says so.
pub const UNREAD: &str = "only a part of what it would run can be read here: look at the session itself before you say yes";

/// Why a command too long to follow is the user's.
pub const TOO_LONG: &str = "its command is too long to be read here for sure";

/// A shell prompt whose command is that long (`written::too_long`).
fn too_long(set: &QuestionSet) -> bool {
    shell_command_of(set, false).is_some_and(|c| crate::written::too_long(&c))
}

/// A prompt of which only a part could be read: its start has scrolled away
/// or something stands beside it, and the transcript didn't give its
/// command (or one that needn't be it). Whatever else it does isn't on its card, so no yes of the
/// tower's, however harmless the rest looks. (A file prompt is judged by the
/// files it names, which its question says.)
pub fn unread(set: &QuestionSet) -> bool {
    set.cut && matches!(set.kind.as_str(), "claude-permission" | "codex-menu" | "unknown") && (set.command.is_empty() || set.held == OTHER_COMMAND) && file_write(set).is_none()
}

/// A card's reason after its prompt was read again: `was`, unless what can be
/// read of it changed.
pub fn reason_now(set: &QuestionSet, was: &str) -> String {
    match (unread(set), was == UNREAD) {
        _ if was.is_empty() => String::new(),
        (true, _) => UNREAD.into(),
        (false, true) => must_escalate(set).unwrap_or("it needs your call").into(),
        _ => was.into(),
    }
}

/// A question at the end of a turn, for the 90/10 rule: what it asks (its
/// questions, as the brain put them, and their options) and what each
/// answer would do (the recommendations: their labels and the replies they
/// send). Not the message it came at the end of (the session's report),
/// nor its task: words there ("the release check", "the PR into main")
/// are no part of what the answer does.
fn asked_text(set: &QuestionSet) -> String {
    let mut out = vec![set.title.clone()];
    for t in &set.tabs {
        out.push(t.question.clone());
        out.extend(t.options.iter().map(|o| format!("{} {}", o.label, o.description)));
    }
    for r in set.recommendations.iter().flatten().flat_map(|t| t.options.iter()) {
        out.push(r.label.clone());
        match &r.choice {
            Value::String(s) => out.push(s.clone()),
            Value::Object(o) => out.extend(o.get("other").and_then(Value::as_str).map(String::from)),
            _ => {}
        }
    }
    out.join("\n")
}

/// Why a prompt Claude Code warns may remove files is the user's.
pub const RM_WARNED: &str = "Claude Code can't rule out a dangerous removal";

/// Claude Code warns it can't rule out a removal (`RM_NOTICES`): the
/// user's, whatever the command reads as and however it was scored.
fn rm_warning(set: &QuestionSet) -> bool {
    set.kind == "claude-permission" && {
        // (As one text: it is wrapped to the terminal's width.)
        let said = set.detail.lines().map(notice_text).collect::<Vec<_>>().join(" ");
        RM_NOTICES.iter().any(|n| said.contains(n))
    }
}

/// A command that removes files or throws away changes in a way the
/// words alone miss: `git checkout -q -- f` (any flags before its `--`),
/// `git checkout .`, `git rm`, `find … -delete`, `rsync --delete`.
fn removes_files(raw: &str) -> bool {
    for seg in raw.to_lowercase().split(['\n', ';', '&', '|', '(', ')', '`']) {
        let ws: Vec<&str> = seg.split_whitespace().collect();
        let Some(g) = ws.iter().position(|w| *w == "git") else {
            if ws.first().is_some_and(|w| *w == "find" || w.ends_with("/find")) && ws.iter().any(|w| *w == "-delete") {
                return true;
            }
            if ws.first().is_some_and(|w| *w == "rsync") && ws.iter().any(|w| w.starts_with("--delete")) {
                return true;
            }
            continue;
        };
        // git's own options (`-C dir`, `-c k=v`, lower-cased) before its command.
        let mut i = g + 1;
        while i < ws.len() && ws[i].starts_with('-') {
            i += if matches!(ws[i], "-c" | "--git-dir" | "--work-tree" | "--namespace") { 2 } else { 1 };
        }
        let rest = &ws[(i + 1).min(ws.len())..];
        match ws.get(i).copied() {
            Some("checkout") => {
                if rest.iter().any(|w| matches!(*w, "--" | "." | "-f" | "--force" | "--ours" | "--theirs" | "-p" | "--patch")) {
                    return true;
                }
            }
            Some("rm") => return true,
            Some("restore") | Some("clean") => return true,
            Some("stash") if rest.first().is_some_and(|w| matches!(*w, "drop" | "clear")) => return true,
            Some("reset") if rest.iter().any(|w| matches!(*w, "--hard" | "--merge" | "--keep")) => return true,
            _ => {}
        }
    }
    false
}

/// The 90/10 rule over `text`; `command`: the shell command it asks to run
/// (its data left out), whose pushes and merges are its git and gh commands.
pub(crate) fn reason_of(text: &str, command: Option<&str>) -> Option<&'static str> {
    // (`docker run --rm` takes away only the container it makes itself.)
    let text = &text.split(' ').filter(|w| *w != "--rm").collect::<Vec<_>>().join(" ");
    let raw = text.to_lowercase();
    let flat = norm(text);
    let ws: Vec<&str> = flat.split(' ').collect();
    let words = format!(" {flat} ");
    // A word, or words in a row ("go live").
    let word = |w: &str| words.contains(&format!(" {w} "));
    let any = |ws: &[&str]| ws.iter().any(|w| word(w));
    let raw_any = |ps: &[&str]| ps.iter().any(|p| raw.contains(p));
    // Word `a` with the next word as `f` wants it.
    let then = |a: &str, f: &dyn Fn(Option<&str>) -> bool| ws.iter().enumerate().any(|(i, w)| *w == a && f(ws.get(i + 1).copied()));
    // A Yes/No about one of these is the same as doing it.
    // A release build (`--release`) or release notes aren't a release.
    let released = {
        let r = ["--release", "release notes", "release build", "release mode", "release profile"]
            .iter()
            .fold(raw.clone(), |r, p| r.replace(p, " "));
        let r = format!(" {} ", norm(&r));
        r.contains(" release ") || r.contains(" releasing ")
    };
    if any(&[
        "deploy",
        "deploys",
        "deploying",
        "deployment",
        "redeploy",
        "production",
        "prod",
        "go live",
        "rollout",
        "publish",
        "publishing",
    ]) || released
    {
        return Some("it deploys or releases");
    }
    // "push", but not `git stash push` or push notifications.
    let pushes = ws.iter().enumerate().any(|(i, w)| {
        matches!(*w, "push" | "pushes" | "pushing")
            && !(i > 0 && ws[i - 1] == "stash")
            && !ws.get(i + 1).is_some_and(|n| n.starts_with("notif"))
    });
    let merges = any(&["merge", "merges", "merging"])
        && any(&[
            "pr",
            "prs",
            "pull",
            "mr",
            "git",
            "branch",
            "main",
            "master",
            "prod",
            "production",
            "develop",
            "dev",
            "release",
            "into",
            "upstream",
            "origin",
            "remote",
        ]);
    let by_words = || {
        pushes
            || merges
            || raw_any(&[
            "git push",
            "push to",
            "push the",
            "push origin",
            "force push",
            "--force",
            "merge into main",
            "merge to main",
            "into main",
            "into master",
            "merge into prod",
            "into prod",
            ])
    };
    if command.map_or_else(by_words, pushes_or_merges) {
        return Some("it pushes or merges to a shared branch");
    }
    // "remove" alone is often routine (an import); with files or data it isn't.
    let removes = any(&["remove", "removes", "removing"])
        && any(&[
            "file",
            "files",
            "folder",
            "folders",
            "directory",
            "directories",
            "dir",
            "dirs",
            "data",
            "database",
            "db",
            "table",
            "tables",
            "branch",
            "branches",
            "tag",
            "tags",
            "repo",
            "repository",
            "old",
            "everything",
            "backup",
            "backups",
            "logs",
            "records",
            "rows",
            "users",
            "accounts",
            "volume",
            "volumes",
            "container",
            "containers",
            "images",
        ]);
    if removes
        || removes_files(&raw)
        || any(&[
            "delete",
            "deletes",
            "deleting",
            "remove the branch",
            "drop",
            "truncate",
            "overwrite",
            "overwrites",
            "wipe",
            "destroy",
            "purge",
            "prune",
            "irreversible",
            "rm",
            "rmdir",
            "rmi",
            "unlink",
            "shred",
        ])
        || raw_any(&[
            "rm -rf",
            "rm -r ",
            "reset --hard",
            "drop table",
            "drop database",
            "branch -d",
            "branch -d ",
            "git clean",
            "git checkout -- ",
            "git checkout .",
            "git checkout -f",
            "git restore",
            "git reset",
            "git stash drop",
            "git stash clear",
            "delete from",
            "down -v",
        ])
    {
        return Some("it deletes or overwrites");
    }
    // A rebase (not one going on: --continue, --abort) or a history filter.
    if then("rebase", &|n| !matches!(n, Some("continue" | "abort" | "skip" | "quit"))) || raw_any(&["filter-branch", "filter-repo"]) {
        return Some("it rewrites git history");
    }
    if any(&["sudo", "doas", "chown", "chgrp"])
        || raw_any(&["chmod -r", "chmod --recursive", "chmod 777", "chmod 666", "chmod a+w", "chmod o+w"])
    {
        return Some("it runs as root or changes permissions");
    }
    if any(&["pkill", "killall", "taskkill"])
        || then("kill", &|n| n.is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()) || n.starts_with("sig")))
        || raw_any(&["kill -", "kill $(", "docker kill"])
    {
        return Some("it kills processes");
    }
    if raw_any(&["--no-verify"]) {
        return Some("it skips the checks");
    }
    if any(&["aws", "s3", "ec2", "terraform", "kubernetes", "kubectl", "dns", "cloudflare", "infrastructure", "servers", "firewall", "iam"]) {
        return Some("it touches infrastructure");
    }
    if any(&["secret", "secrets", "credential", "credentials", "password", "passwords", "api key", "private key", "token", "tokens"]) || raw.contains(".env") {
        return Some("it involves secrets or credentials");
    }
    if any(&["billing", "payment", "payments", "subscription", "pricing", "purchase", "paid", "credit card", "invoice", "charge"]) {
        return Some("it spends money");
    }
    None
}

// ---- what a shell command does, not what it writes ----

/// Where Claude Code says why a prompt is sensitive: the reason, not the command.
const SENSITIVE: &str = "Claude requested permissions to ";

/// The shell command a prompt asks to run (Claude Code's "Bash command"
/// prompt, a Codex menu), a line each as the prompt shows it: the title's
/// (`Allow Bash: <cmd>?`, `Run <cmd>?`) and the detail's, out of the `│`
/// gutter, up to Claude Code's reason. None for any other prompt.
pub fn shell_command(set: &QuestionSet) -> Option<String> {
    shell_command_of(set, true)
}

/// A Bash prompt's command and nothing else, for a rule that says yes to it
/// word by word: what Herdr says it asks to run (`target`), which the
/// screen shows too, between at most one line above it (what Claude Code
/// says it is for) and its own notes under it. None: another line there
/// (more of the command), a command cut short, a warning of Claude Code's.
pub fn whole_command(set: &QuestionSet) -> Option<String> {
    if set.kind != "claude-permission" {
        return None;
    }
    if !set.command.is_empty() {
        return Some(set.command.clone());
    }
    let said = set.target.strip_prefix("Bash:")?.trim();
    if said.is_empty() || said.contains('…') {
        return None;
    }
    let mut lines = set.detail.lines().map(ungutter).filter(|l| !l.is_empty());
    if !crate::calls::bash_header(lines.next()?) {
        return None;
    }
    let note = |l: &str| l.starts_with("Hook PreToolUse:") || l.ends_with("settings.json to update hooks") || l == "This command requires approval" || countdown_line(l);
    let lines: Vec<&str> = lines.filter(|l| !l.starts_with("Tip:")).collect();
    let end = lines.iter().rposition(|l| !note(l))? + 1;
    let squeezed = |ls: &[&str]| ls.concat().split_whitespace().collect::<String>();
    let want = squeezed(&[said]);
    (0..end.min(2)).any(|from| squeezed(&lines[from..end]) == want).then(|| said.to_string())
}

/// `shell_command`, with or without what Claude Code says the command is
/// for: the plain line under its "Bash command" header, above the command
/// in its `│` gutter. Only a prompt that draws its command in that gutter
/// has such a line apart.
fn shell_command_of(set: &QuestionSet, described: bool) -> Option<String> {
    if set.kind == "claude-permission" && !set.command.is_empty() {
        return Some(set.command.clone());
    }
    let bash = set.kind == "claude-permission" && (shows_command_start(set) || set.detail.lines().any(shell_notice));
    if !bash && set.kind != "codex-menu" {
        return None;
    }
    let title = set.title.strip_prefix("Allow Bash:").or_else(|| set.title.strip_prefix("Run ")).map(|c| c.trim().trim_end_matches('?').to_string());
    let mut lines: Vec<String> = title.into_iter().collect();
    let guttered = |l: &str| l.trim_start().starts_with('│');
    // Only the command's lines say whether it is drawn in the gutter: not Claude Code's reason under it.
    let gutter = set.detail.lines().take_while(|l| !ungutter(l).starts_with(SENSITIVE) && !claude_notice(l)).any(guttered);
    let mut in_gutter = false;
    for raw in set.detail.lines() {
        let l = ungutter(raw);
        if l.starts_with(SENSITIVE) || claude_notice(l) {
            break;
        }
        in_gutter |= guttered(raw);
        if !described && gutter && !in_gutter {
            continue;
        }
        if !crate::calls::bash_header(l) {
            lines.push(l.strip_prefix("$ ").unwrap_or(l).to_string());
        }
    }
    let command = lines.join("\n");
    if !described && command.trim().is_empty() {
        return shell_command_of(set, true);
    }
    Some(command)
}

/// Claude Code's own words in a permission prompt: its warnings about the
/// command and its countdown. What it says of a command, never the command
/// ("Dangerous rm operation not ruled out" holds no rm).
const CLAUDE_NOTICES: &[&str] = &[
    "operation not ruled out",
    "dangerous rm operation",
    "dangerous rmdir operation",
    "the shell may read this command differently",
    "can't be sure it read this command",
    "can't rule out a dangerous",
    "read the command, and don't go ahead",
    "will automatically block this request",
];

/// Its notices of a removal, or that it can't rule one out.
const RM_NOTICES: &[&str] = &["dangerous rm operation", "dangerous rmdir operation", "rm operation not ruled out", "can't rule out a dangerous removal"];

fn notice_text(line: &str) -> String {
    ungutter(line).to_lowercase().replace('\u{2019}', "'")
}

const COUNTDOWN: &str = "will automatically block this request";
/// How it ends: "… in 1:41, to avoid holding up an unattended session".
const COUNTDOWN_ENDS: &str = "unattended session";

/// Claude Code's countdown line ("⚠ Claude Code will automatically block this request in 1:41, …").
fn countdown_line(line: &str) -> bool {
    notice_text(line).contains(COUNTDOWN)
}

/// Claude Code's countdown in a prompt's detail: which lines it stands on
/// (one, or a few where the terminal is narrow), and its words. Never one
/// behind the gutter: that is the command's, whatever it says.
fn countdown(detail: &str) -> Option<(std::ops::Range<usize>, String)> {
    let lines: Vec<&str> = detail.lines().map(str::trim).collect();
    let on = |from: usize| {
        let (mut words, mut to) = (String::new(), None);
        let more = lines[from + 1..].iter().take_while(|l| !l.starts_with(['│', '⚠'])).take(5);
        for (i, l) in std::iter::once(&lines[from]).chain(more).enumerate() {
            words = format!("{words} {}", notice_text(l));
            if words.contains(COUNTDOWN) && (to.is_none() || words.contains(COUNTDOWN_ENDS)) {
                to = Some((from..from + i + 1, words.clone()));
            }
            if words.contains(COUNTDOWN_ENDS) {
                break;
            }
        }
        to
    };
    (0..lines.len()).rev().filter(|i| lines[*i].starts_with('⚠')).find_map(on)
}

/// When Claude Code takes this prompt back by itself, as nobody answered it
/// (ms): it refuses the command then, and the session goes on. None: its
/// screen shows no countdown.
pub fn withdraws_ms(set: &QuestionSet) -> Option<u64> {
    if set.kind != "claude-permission" {
        return None;
    }
    let (_, words) = countdown(&set.detail)?;
    let left = words.split_whitespace().find_map(|w| {
        let (m, s) = w.trim_end_matches([',', '.']).split_once(':')?;
        Some((m.parse::<u64>().ok()? * 60 + s.parse::<u64>().ok()?) * 1_000)
    });
    Some(set.at_ms + left.unwrap_or(120_000))
}

/// A prompt that needn't come to the user while its countdown runs: nobody
/// says yes to it, Claude Code refuses it by itself, and nothing is lost by
/// that but the command. Only when the whole command is known and the
/// warning of a removal is all that speaks against it, or it says itself
/// that it removes files and all of those are its session's own temporary
/// ones (then: which). Anything else that is the user's (what it deletes
/// elsewhere, production, money, a secret, a shared branch, a permission
/// rule of theirs, a sandbox) keeps its card.
pub fn passes(set: &QuestionSet) -> Option<Vec<String>> {
    if withdraws_ms(set).is_none() || !rm_warning(set) || set.command.is_empty() || !set.held.is_empty() {
        return None;
    }
    if must_escalate(set)? == RM_WARNED {
        return Some(vec![]);
    }
    let home = crate::config::home().to_string_lossy().into_owned();
    let (rest, own) = crate::command::without_own_removals(&set.command, &crate::command::Place { dir: set.dir.clone(), home, own: set.own.clone() })?;
    (!own.is_empty() && reason_of(&without_data(&rest), Some(&rest)).is_none()).then_some(own)
}

/// A dialog's detail without its countdown: what its id and the screen it is
/// typed into are matched by. It ticks every second, and any key at the
/// prompt ends it (F12 too, which goes before every answer): the prompt
/// stands there for good then, and it is the same one.
pub fn steady(detail: &str) -> String {
    let its = countdown(detail).map(|(at, _)| at).unwrap_or_default();
    detail.lines().enumerate().filter(|(i, _)| !its.contains(i)).map(|(_, l)| l).collect::<Vec<_>>().join("\n")
}

/// The line where Claude Code says why a prompt is sensitive.
pub(crate) fn sensitive_line(line: &str) -> bool {
    ungutter(line).starts_with(SENSITIVE)
}

/// A line of Claude Code's own (`CLAUDE_NOTICES`, or its `⚠` lines).
pub fn claude_notice(line: &str) -> bool {
    let l = notice_text(line);
    l.starts_with('⚠') || CLAUDE_NOTICES.iter().any(|n| l.contains(n))
}

/// A notice Claude Code gives a shell command only (not its countdown).
fn shell_notice(line: &str) -> bool {
    claude_notice(line) && !countdown_line(line)
}

/// The prompt shows its command from the start: Claude Code's "Bash
/// command" header, or the command in its title (`Allow Bash: …?`).
fn shows_command_start(set: &QuestionSet) -> bool {
    set.title.starts_with("Allow Bash") || set.detail.lines().next().is_some_and(crate::calls::bash_header)
}

/// A Bash prompt whose command's start has scrolled away (no header, no
/// whole command from the transcript) while Claude Code warns it can't rule
/// out a removal: the rm may be in what isn't shown.
fn cut_with_rm_warning(set: &QuestionSet) -> bool {
    set.kind == "claude-permission"
        && set.command.is_empty()
        && !shows_command_start(set)
        && rm_warning(set)
}

/// What a question asks, to read the rules from, and its shell command
/// (its data left out, `without_data`) when it has one. A shell prompt: its
/// title (what Claude Code says the command is for) and its command, not
/// Claude Code's notices about it, nor the session's task. Any other
/// permission prompt: its title and detail without the notices. A question
/// in words: its title and detail and, with `context`, what the session was
/// asked. With `options`, its options' labels and descriptions.
fn prompt_text(set: &QuestionSet, context: bool, options: bool) -> (String, Option<String>) {
    let command = shell_command(set).map(|c| without_data(&c));
    let permission = matches!(set.kind.as_str(), "claude-permission" | "codex-menu");
    let mut text = set.title.clone();
    text.push('\n');
    match &command {
        Some(c) => text.push_str(c),
        None => text.push_str(&set.detail.lines().filter(|l| !claude_notice(l)).collect::<Vec<_>>().join("\n")),
    }
    if context && !permission {
        text.push('\n');
        text.push_str(&set.context);
    }
    for t in &set.tabs {
        text.push('\n');
        text.push_str(&t.question);
        if options {
            for o in &t.options {
                text.push('\n');
                text.push_str(&o.label);
                text.push(' ');
                text.push_str(&o.description);
            }
        }
    }
    (text, command)
}

/// The command a shell segment runs (its first word, as a name: `cat`,
/// `python3`), past assignments (`M=…`) and `sudo`, `env`, `command`,
/// `exec`, and its words from there. `head`: the text up to a point of it.
fn segment_command(head: &str) -> (&str, Vec<&str>) {
    let seg = head.rsplit([';', '|', '&', '(', '{']).next().unwrap_or(head);
    let words: Vec<&str> = seg
        .split_whitespace()
        .skip_while(|w| (w.contains('=') && !w.starts_with(['"', '\'', '-'])) || matches!(*w, "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "then" | "do" | "else"))
        .collect();
    let first = words.first().map(|w| w.trim_matches(['"', '\'']).rsplit('/').next().unwrap_or("")).unwrap_or("");
    (first, words)
}

/// Whether a heredoc whose command reads `head` (up to its `<<`,
/// `heredoc_head`) feeds what is only written: `cat` or `tee` (file
/// content), or a git message read from it (`git commit -F -`, `git tag -F
/// -`, `git notes add -F -`).
fn feeds_data(head: &str) -> bool {
    let (first, words) = segment_command(head);
    match first {
        "cat" | "tee" => true,
        "git" => {
            words.iter().any(|w| matches!(*w, "commit" | "tag" | "notes"))
                && (words.windows(2).any(|p| matches!(p, ["-F" | "--file", "-"])) || words.iter().any(|w| matches!(*w, "-F-" | "--file=-")))
        }
        _ => false,
    }
}

/// The command a heredoc's `<<` (at byte `at` of line `n`) belongs to, as
/// the screen shows it: that line up to the `<<`, after the lines before
/// it that the screen's wrap plainly split it from (`wrapped_into`): a
/// long `cat >>⏎"$M/note.md" <<'E'` is `cat`'s.
fn heredoc_head(lines: &[&str], n: usize, at: usize) -> String {
    let mut head = lines[n][..at].to_string();
    let mut j = n;
    while j > 0 && wrapped_into(lines[j - 1], &head) {
        head = format!("{} {head}", lines[j - 1]);
        j -= 1;
    }
    head
}

/// Whether screen line `line` and the text after it (`next`) are one
/// command the wrap split, plainly: `line` ends in a redirection (`cat
/// >>`) or leaves a quote open, or `next` has no command of its own
/// (empty, or starting with a redirection: `>> "$M" <<'EOF'`). Never on a
/// line end alone: `cat notes.md⏎python3 - <<'E'` is python's.
pub(crate) fn wrapped_into(line: &str, next: &str) -> bool {
    let end = line.trim_end();
    let next = next.trim_start();
    let redirect_end = (end.ends_with('>') || end.ends_with('<')) && !end.ends_with("<<");
    let redirect_start = next.is_empty() || next.starts_with(['>', '<']) || next.starts_with("2>") || next.starts_with("&>");
    redirect_end || redirect_start || quote_left_open(line)
}

/// A shell line that leaves a quote open (a long quoted path the screen
/// wrapped); a comment's apostrophe isn't one.
fn quote_left_open(line: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    let mut after_space = true;
    while let Some(c) = chars.next() {
        if quote.is_none() && c == '#' && after_space {
            break;
        }
        after_space = c.is_whitespace();
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                chars.next();
            }
            (Some('"'), '"') => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            _ => {}
        }
    }
    quote.is_some()
}

/// `command` without what it only writes: the body of each heredoc fed to
/// `cat` or `tee` (file content) or read as a git message (`feeds_data`),
/// and the words of each `echo` and `printf`.
/// A heredoc fed to anything else (`python3 -`, `bash`, a script) is code,
/// and stays; one whose end isn't shown stays too. So does all that the shell
/// runs in such a text or hands on to something that may (`crate::written`).
pub fn without_data(command: &str) -> String {
    and_what_runs(without_data_and(command, &|_, _, body| body.join("\n")), crate::written::without(command, &|_, _, _| None))
}

/// `kept`, a command read by its lines, and with it the one the shell's own
/// reader keeps (`read`), unless each line of that stands in the first word
/// for word: in doubt a word counts.
fn and_what_runs(kept: String, read: String) -> String {
    let all = words_of(&kept);
    let there = |line: &str| {
        let line = words_of(line);
        line.is_empty() || all.windows(line.len()).any(|w| w == line)
    };
    if read.lines().all(there) { kept } else { format!("{kept}\n{read}") }
}

fn words_of(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// `read` has words that `kept` hasn't, or in another order.
fn says_more(kept: &str, read: &str) -> bool {
    let mut all = words_of(kept).into_iter();
    !words_of(read).into_iter().all(|w| all.any(|k| k == w))
}

/// `without_data`, each heredoc of code read as `code` gives it (from its
/// command up to the `<<`, what follows its end word on that line, and its lines).
fn without_data_and(command: &str, code: &dyn Fn(&str, &str, &[&str]) -> String) -> String {
    let lines: Vec<&str> = command.lines().collect();
    let mut kept: Vec<String> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let (n, line) = (i, lines[i]);
        kept.push(line.to_string());
        i += 1;
        // Each heredoc this line opens, in order: (its end word, its command, the line after it, whether it is data).
        let mut opens: Vec<(String, String, String, bool)> = vec![];
        let mut from = 0;
        while let Some(k) = line[from..].find("<<").map(|k| from + k) {
            let rest = line[k + 2..].trim_start_matches('-').trim_start();
            if rest.starts_with('<') {
                from = k + 3;
                continue;
            }
            let tag: String = rest.trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !tag.is_empty() {
                let head = heredoc_head(&lines, n, k);
                let after = rest.trim_start_matches(['\'', '"'])[tag.len()..].trim_start_matches(['\'', '"']).to_string();
                let data = feeds_data(&head);
                opens.push((tag, head, after, data));
            }
            from = k + 2;
        }
        for (tag, head, after, data) in opens {
            let Some(end) = lines[i..].iter().position(|l| l.trim() == tag).map(|n| i + n) else { break };
            if !data && end > i {
                kept.push(code(&head, &after, &lines[i..end]));
            }
            kept.push(lines[end].to_string());
            i = end + 1;
        }
    }
    without_echoes(&kept.join("\n"))
}

/// `text` without the arguments of each `echo` and `printf` (up to the end of
/// that command: an unquoted `;`, `&`, `|`, `>`, `<`, `)` or line end).
fn without_echoes(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let (mut i, mut word, mut quote) = (0, String::new(), None::<char>);
    let mut at_command = true;
    while i < c.len() {
        let ch = c[i];
        match quote {
            Some(q) => {
                out.push(ch);
                if ch == '\\' && q == '"' && i + 1 < c.len() {
                    out.push(c[i + 1]);
                    i += 1;
                } else if ch == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                at_command = false;
                word.clear();
                out.push(ch);
                i += 1;
                continue;
            }
            None => {}
        }
        if ch.is_whitespace() || ";&|()<>{}".contains(ch) {
            let w = std::mem::take(&mut word);
            let name = w.rsplit('/').next().unwrap_or("");
            if at_command && matches!(name, "echo" | "printf") && ch.is_whitespace() {
                // Its words, to the end of the command, go.
                let mut q = None::<char>;
                while i < c.len() {
                    let x = c[i];
                    match q {
                        Some(qq) => {
                            if x == '\\' && qq == '"' {
                                i += 1;
                            } else if x == qq {
                                q = None;
                            }
                        }
                        None if x == '\'' || x == '"' => q = Some(x),
                        None if x == '\\' => i += 1,
                        None if ";&|<>)\n".contains(x) => break,
                        None => {}
                    }
                    i += 1;
                }
                out.push(' ');
                at_command = false;
                continue;
            }
            // After an assignment or a prefix the next word is the command still.
            if !w.is_empty() {
                at_command = at_command && ((w.contains('=') && !w.starts_with('-')) || matches!(name, "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "then" | "do" | "else" | "if" | "while" | "!"));
            }
            if ";&|(){}\n".contains(ch) {
                at_command = true;
            }
            out.push(ch);
            i += 1;
            continue;
        }
        word.push(ch);
        out.push(ch);
        i += 1;
    }
    out
}

/// A real push or merge in a shell command: `git push`, `git merge` (past
/// git's own options: `git -C <dir> push`), `git subtree|lfs push`, `gh|glab
/// pr|mr merge`, `gh repo sync`, a `gh api` call on a `/merge(s)` path; in
/// any form a word list makes of them (`["git", "push"]` in a script). Words
/// like "pushed" or "merged" are none.
pub fn pushes_or_merges(command: &str) -> bool {
    // (`=` stays in a word: `-c core.editor=true` is one option and its value.)
    let toks: Vec<&str> = command.split(|c: char| !(c.is_alphanumeric() || "._/~:@+-=".contains(c))).filter(|t| !t.is_empty()).collect();
    let after_options = |from: usize| -> Vec<&str> {
        let mut out = vec![];
        let mut j = from;
        while j < toks.len() && out.len() < 3 {
            let t = toks[j];
            if t.starts_with('-') {
                // These take the next word.
                if matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" | "-R" | "--repo") {
                    j += 1;
                }
            } else {
                out.push(t);
            }
            j += 1;
        }
        out
    };
    toks.iter().enumerate().any(|(i, t)| match t.rsplit('/').next().unwrap_or(t) {
        "git" => match after_options(i + 1).as_slice() {
            ["push" | "merge", ..] => true,
            ["subtree" | "lfs", "push", ..] => true,
            _ => false,
        },
        "gh" | "glab" => match after_options(i + 1).as_slice() {
            ["pr" | "mr", "merge", ..] => true,
            ["repo", "sync", ..] => true,
            // (`-X PUT` and the like: its path is any word after `api`.)
            ["api", rest @ ..] => rest.iter().any(|p| p.contains("/merge")),
            _ => false,
        },
        _ => false,
    })
}

// ---- opening the session's own PR: the tower's yes ----

/// Where a session's PR would go, as its repository and its plan say
/// (`open_pr_yes`): the daemon reads it from the session's folder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrPlace {
    /// The session's branch (`git branch --show-current`).
    pub branch: String,
    /// Where its PR goes: the base its plan predicted for this repository,
    /// else the repository's dev branch.
    pub base: String,
    /// The repository's default branch (`origin/HEAD`): where `gh pr create`
    /// without `--base` opens it.
    pub default: String,
}

/// The tower's own yes to a question set (`open_pr_yes`): the answer it
/// gives (an option's place, or `{"other": "<the reply>"}`), its label, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleYes {
    pub label: String,
    pub choice: Value,
    pub why: String,
}

/// Why the tower opened a session's PR itself.
pub fn pr_yes_why(base: &str) -> String {
    format!("it opens the session's own PR into {base}, its branch pushed for it: the tower says yes to that itself (merges stay yours)")
}

/// What a session types when the tower tells it to open its PR.
fn pr_reply(base: &str) -> String {
    format!("Yes: push your branch and open the PR into {base}. Don't merge it; the user merges.")
}

/// A branch others share: dev, main, prod and the like. Pushing to one is
/// the user's, and so is a PR from one.
fn shared_branch(b: &str) -> bool {
    let b = b.trim().to_lowercase();
    crate::prscore::is_dev(&b) || release_base(&b) || matches!(b.as_str(), "staging" | "stage" | "qa" | "gh-pages") || b.starts_with("hotfix/")
}

/// A branch a PR into is a release: main, prod and the like. Always the user's.
fn release_base(b: &str) -> bool {
    let b = b.trim().to_lowercase();
    matches!(b.as_str(), "main" | "master" | "trunk" | "prod" | "production" | "live" | "stable" | "release" | "releases") || b.starts_with("release/") || b.starts_with("release-") || b.starts_with("releases/")
}

/// A branch a session's PR may go into by the tower's yes: dev, or the base its plan predicted (not a release).
fn pr_base_ok(b: &str, at: &PrPlace) -> bool {
    let b = b.trim();
    !b.is_empty() && !release_base(b) && (crate::prscore::is_dev(b) || b.eq_ignore_ascii_case(at.base.trim()))
}

/// The tower says yes itself to a session opening its own PR, and to the
/// push of its own feature branch for it (the user: "make the PR every
/// time"). `at`: the session's branch, where its PR goes, its repository's
/// default branch.
///
/// - A shell prompt (Claude Code's Bash, its whole command shown) that
///   only pushes the session's branch (`git push [-u] [origin] [<it>]`, no
///   force, no delete, no other branch) and opens its PR (`gh pr create`
///   into dev or the planned base, from its branch), with nothing else in
///   it on the 90/10 list: its plain one-time yes.
/// - A question (Claude's own, or one at the end of a turn) whose every
///   question asks to open the PR (and maybe push the branch for it), into
///   dev or the planned base or no branch named, and nothing more: no
///   merge, no main, prod or release, no force, no credits, data or
///   uploads, nothing else on the list (`pr_question`); every sentence
///   that asks something asks that (`asks_only_pr`), and it doesn't say
///   the PR is open already (`pr_already_open`). Claude's question: its option that opens it, else
///   the reply typed; a turn's question: the reply, naming the branch.
///
/// Never when the session is on a shared branch, or there is no base to
/// open it into. Merges, pushes to dev, main or prod, force pushes and
/// release PRs into main stay the user's.
pub fn open_pr_yes(set: &QuestionSet, at: &PrPlace) -> Option<RuleYes> {
    // (A PR and something that costs money: the user's, both.)
    if crate::spend::asked(set) {
        return None;
    }
    let branch = at.branch.trim();
    if branch.is_empty() || shared_branch(branch) || branch.eq_ignore_ascii_case(at.base.trim()) || branch.eq_ignore_ascii_case(at.default.trim()) || !pr_base_ok(&at.base, at) {
        return None;
    }
    match set.kind.as_str() {
        "claude-permission" => {
            let command = shell_command_of(set, false)?;
            let base = pr_command(&command, at)?;
            if !nothing_beside(set, &command, &[&["git", "push"], &["gh", "pr", "create"]], &crate::config::home().to_string_lossy()) {
                return None;
            }
            let yes = set.tabs.first()?.options.iter().position(plain_yes)?;
            Some(RuleYes { label: set.tabs[0].options[yes].label.clone(), choice: json!(yes), why: pr_yes_why(&base) })
        }
        "claude-ask" => {
            let [tab] = set.tabs.as_slice() else { return None };
            let base = pr_question(&tab.question, at)?;
            if !asks_only_pr(&tab.question, at, &base) {
                return None;
            }
            // Its option that opens the PR, when one does and says nothing more.
            // (Its plain "Yes" when the question itself only asks it.)
            let pick = tab.options.iter().position(|o| {
                let text = format!("{} {}", o.label, o.description);
                !negated(&text) && (pr_question(&text, at).is_some_and(|b| b == base || !names_branch(&text)) || (says_yes(o) && !negated(&tab.question)))
            });
            match pick {
                Some(i) if names_branch(&format!("{} {} {}", tab.question, tab.options[i].label, tab.options[i].description)) => Some(RuleYes { label: tab.options[i].label.clone(), choice: json!(i), why: pr_yes_why(&base) }),
                _ if tab.allows_other => Some(RuleYes { label: pr_reply(&base), choice: json!({ "other": pr_reply(&base) }), why: pr_yes_why(&base) }),
                Some(i) => Some(RuleYes { label: tab.options[i].label.clone(), choice: json!(i), why: pr_yes_why(&base) }),
                None => None,
            }
        }
        "text" => {
            let [tab] = set.tabs.as_slice() else { return None };
            let base = pr_question(&tab.question, at)?;
            // Every question the message asks, not only its last.
            for q in questions_in(&set.detail) {
                if pr_question(&q, at).is_none_or(|b| b != base) && !push_for_it(&q, at) {
                    return None;
                }
            }
            Some(RuleYes { label: format!("Open the PR into {base}"), choice: json!({ "other": pr_reply(&base) }), why: pr_yes_why(&base) })
        }
        _ => None,
    }
}

/// Whether `set` may be one `open_pr_yes` takes, from its words alone:
/// before the session's branch is read for it.
pub fn may_open_pr(set: &QuestionSet) -> bool {
    if !matches!(set.kind.as_str(), "claude-permission" | "claude-ask" | "text") {
        return false;
    }
    let all = format!(" {} {} {} ", set.title, set.detail, set.tabs.iter().map(|t| t.question.as_str()).collect::<Vec<_>>().join(" "));
    let n = format!(" {} ", norm(&all));
    [" pr ", " prs ", " pull request", " push "].iter().any(|w| n.contains(w))
}

/// Every sentence in `message` that asks something (ends with `?`).
fn questions_in(message: &str) -> Vec<String> {
    let flat = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = vec![];
    let mut start = 0;
    for (i, c) in flat.char_indices() {
        let end = i + c.len_utf8();
        let ends = flat[end..].is_empty() || flat[end..].starts_with(' ');
        if ['.', '!', ':', '?'].contains(&c) && ends {
            if c == '?' {
                let s = flat[start..end].trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            start = end;
        }
    }
    out
}

/// Words that turn the question around: not opening it, or not now.
fn negated(text: &str) -> bool {
    let t = format!(" {} ", norm(&text.replace('’', "'")));
    [" don t ", " dont ", " do not ", " not ", " no ", " never ", " wait ", " hold ", " later ", " skip ", " instead of ", " without "].iter().any(|w| t.contains(w))
}

/// Words naming a branch the PR goes into ("into dev", "against develop").
fn names_branch(text: &str) -> bool {
    let n = norm(text);
    let ws: Vec<&str> = n.split(' ').collect();
    ws.iter().any(|w| crate::prscore::is_dev(w)) || ws.windows(2).any(|p| matches!(p[0], "into" | "against" | "onto" | "targeting"))
}

/// A question that asks to open the session's PR (maybe pushing its branch
/// for it) and nothing more: the branch it goes into (the one it names,
/// dev or the planned base; else the planned one). None: anything else,
/// or anything more (a merge; main, prod or a release; a force push; a
/// push to dev; another branch; anything else on the 90/10 list).
fn pr_question(q: &str, at: &PrPlace) -> Option<String> {
    // A PR that is open already isn't what it asks to open: whatever it asks is something else.
    if pr_already_open(q) {
        return None;
    }
    let flat = norm(&q.replace('’', "'"));
    let ws: Vec<&str> = flat.split(' ').collect();
    // The PR: "PR", "pull request".
    let pr_at = ws.iter().enumerate().position(|(i, w)| matches!(*w, "pr" | "prs") || (*w == "pull" && ws.get(i + 1).is_some_and(|n| n.starts_with("request"))))?;
    if !ws.iter().any(|w| matches!(*w, "open" | "opening" | "create" | "creating" | "make" | "making" | "raise" | "raising" | "file" | "submit" | "put")) {
        return None;
    }
    const MORE: &[&str] = &[
        "merge", "merges", "merging", "merged", "force", "rebase", "squash", "deploy", "deploys", "deploying", "release", "releases", "releasing", "publish",
        "prod", "production", "main", "master", "trunk", "live", "staging", "close", "delete", "approve", "tag", "hotfix", "revert",
        // What a run costs or changes elsewhere: credits, money, data.
        "credit", "credits", "cost", "costs", "spend", "spends", "spending", "billing", "charge", "charges", "migrate", "migration", "migrations",
        "database", "upload", "uploads", "uploading",
    ];
    if ws.iter().any(|w| MORE.contains(w)) {
        return None;
    }
    // A dev branch before the PR is a push to it ("push to dev and open a PR").
    if ws[..pr_at].iter().any(|w| crate::prscore::is_dev(w) || w.eq_ignore_ascii_case(&at.base)) {
        return None;
    }
    // The branch it names: after "into", "against", "onto", "targeting"; after "to" only a branch it knows.
    let mut named: Option<String> = None;
    for (i, w) in ws.iter().enumerate().skip(pr_at) {
        let Some(n) = ws[i + 1..].iter().find(|n| !matches!(**n, "the" | "a" | "our" | "your" | "its" | "branch")) else { continue };
        let known = crate::prscore::is_dev(n) || n.eq_ignore_ascii_case(&at.base);
        if matches!(*w, "into" | "against" | "onto" | "targeting" | "base") || (*w == "to" && known) {
            if !known {
                return None;
            }
            named = Some(n.to_string());
        }
    }
    // Nothing else on the 90/10 list, the push for it left out.
    let rest: String = ws.iter().filter(|w| !matches!(**w, "push" | "pushes" | "pushing" | "pushed")).copied().collect::<Vec<_>>().join(" ");
    if reason_of(&rest, None).is_some() {
        return None;
    }
    let base = named.unwrap_or_else(|| at.base.clone());
    pr_base_ok(&base, at).then_some(base)
}

/// A PR its words say is there already: a number (`#1729`, `…/pull/1729`),
/// or "is open", "already opened" and the like.
fn pr_already_open(q: &str) -> bool {
    let c: Vec<char> = q.chars().collect();
    if c.windows(2).any(|w| w[0] == '#' && w[1].is_ascii_digit()) || q.to_lowercase().contains("/pull/") {
        return true;
    }
    let n = format!(" {} ", norm(&q.replace('’', "'")));
    [" is open ", " are open ", " already open", " was opened ", " were opened ", " been opened ", " is up ", " are up ", " already up ", " pr exists ", " pr is there "].iter().any(|w| n.contains(w))
}

/// Whether every sentence of `q` that asks something (ends with `?`) asks
/// to open the PR into `base` (or only to push the branch for it): a
/// question that mentions the PR but asks something else ("PR … is open.
/// To verify it I'd run … May I run it?") isn't one. A question with no `?`
/// is taken whole.
fn asks_only_pr(q: &str, at: &PrPlace, base: &str) -> bool {
    questions_in(q).iter().all(|s| pr_question(s, at).is_some_and(|b| b == base) || push_for_it(s, at))
}

/// A question that only asks to push the session's branch (beside one that
/// opens its PR): a push, no branch named, nothing else on the 90/10 list.
fn push_for_it(q: &str, at: &PrPlace) -> bool {
    let flat = norm(q);
    let ws: Vec<&str> = flat.split(' ').collect();
    let pushes = ws.iter().any(|w| matches!(*w, "push" | "pushes" | "pushing"));
    let names = ws.iter().any(|w| crate::prscore::is_dev(w) || shared_branch(w) || w.eq_ignore_ascii_case(&at.base) || matches!(*w, "force" | "into" | "onto" | "to" | "upstream" | "tags" | "tag" | "merge" | "delete"));
    let rest: String = ws.iter().filter(|w| !matches!(**w, "push" | "pushes" | "pushing")).copied().collect::<Vec<_>>().join(" ");
    pushes && !names && reason_of(&rest, None).is_none()
}

/// A shell command that only pushes the session's branch and opens its PR
/// into dev or the planned base (the rest of it on nothing in the 90/10
/// list): where the PR goes (the planned base when it only pushes). None:
/// anything else, or a command it can't read whole.
fn pr_command(command: &str, at: &PrPlace) -> Option<String> {
    let segments = shell_segments(command)?;
    let mut base: Option<String> = None;
    let mut acted = false;
    let mut rest: Vec<String> = vec![];
    // After a `cd` the session's folder may not be the repository: its branch and base must be named outright.
    let mut moved = false;
    for seg in segments {
        // Its command past assignments and `rtk`.
        let words: Vec<&str> = seg.iter().map(String::as_str).skip_while(|w| (w.contains('=') && !w.starts_with('-')) || *w == "rtk").collect();
        let Some(first) = words.first() else { continue };
        let name = first.rsplit('/').next().unwrap_or(first);
        match (name, words.get(1).copied(), words.get(2).copied()) {
            ("cd" | "pushd" | "popd", _, _) => moved = true,
            ("git", Some("push"), _) => {
                safe_push(&words[2..], &at.branch)?;
                if moved && !words[2..].iter().any(|w| w.rsplit(':').next() == Some(at.branch.as_str())) {
                    return None;
                }
                acted = true;
            }
            ("git", Some(w), _) if w.starts_with('-') => return None,
            ("gh", Some("pr"), Some("create")) => {
                if moved && !words[3..].iter().any(|w| matches!(*w, "-B" | "--base") || w.starts_with("--base=")) {
                    return None;
                }
                base = Some(safe_pr_create(&words[3..], at)?);
                acted = true;
            }
            ("gh", Some(w), _) if w.starts_with('-') => return None,
            _ => {
                // A commit's message is its data.
                let mut keep = vec![];
                let mut skip = false;
                for w in &words {
                    if std::mem::take(&mut skip) {
                        continue;
                    }
                    if matches!(*w, "-m" | "--message" | "-F" | "--file") {
                        skip = true;
                        continue;
                    }
                    if !w.starts_with("--message=") {
                        keep.push(*w);
                    }
                }
                rest.push(keep.join(" "));
            }
        }
    }
    let rest = rest.join("\n");
    if !acted || reason_of(&rest, Some(&rest)).is_some() {
        return None;
    }
    Some(base.unwrap_or_else(|| at.base.clone()))
}

/// `git push`'s words (after `push`) push only `branch`, as it is: no
/// force, delete, tags or other branches; to `origin`.
fn safe_push(args: &[&str], branch: &str) -> Option<()> {
    let mut positional = vec![];
    for a in args {
        match *a {
            "-u" | "--set-upstream" | "-q" | "--quiet" | "-v" | "--verbose" | "--progress" | "--no-progress" | "--porcelain" | "-n" | "--dry-run" => {}
            a if a.starts_with('-') => return None,
            a => positional.push(a),
        }
    }
    let Some((remote, refs)) = positional.split_first() else { return Some(()) };
    if *remote != "origin" {
        return None;
    }
    let mine = |r: &str| r == branch || r == format!("refs/heads/{branch}");
    for r in refs {
        let ok = match r.split_once(':') {
            Some((from, to)) => (from == "HEAD" || mine(from)) && mine(to),
            None => *r == "HEAD" || mine(r),
        };
        if !ok {
            return None;
        }
    }
    Some(())
}

/// `gh pr create`'s words (after `create`) open a PR from the session's
/// branch into dev or the planned base, in its own repository: that base.
fn safe_pr_create(args: &[&str], at: &PrPlace) -> Option<String> {
    let mut base: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a, None),
        };
        let mut value = || inline.clone().or_else(|| {
            i += 1;
            args.get(i).map(|s| s.to_string())
        });
        match flag {
            "-B" | "--base" => base = Some(value()?),
            "-H" | "--head" => {
                let h = value()?;
                if h.rsplit(':').next() != Some(at.branch.as_str()) {
                    return None;
                }
            }
            "-R" | "--repo" => return None,
            // These take a value: its words are data.
            "-t" | "--title" | "-b" | "--body" | "-F" | "--body-file" | "-a" | "--assignee" | "-l" | "--label" | "-m" | "--milestone" | "-p" | "--project" | "-r" | "--reviewer" | "-T" | "--template" | "--recover" => {
                value()?;
            }
            _ => {}
        }
        i += 1;
    }
    let base = base.unwrap_or_else(|| at.default.clone());
    pr_base_ok(&base, at).then_some(base)
}

/// What a shell command runs, each as its words, without what it only writes
/// (`split`). None: one it can't read for sure, or that by the shell's own
/// reader (`crate::shell`) runs anything else than these: in a text it writes,
/// behind a comment's apostrophe, in a redirection's `<( … )`, on a second
/// line of a `$(cat …)`. Nor one whose text may go anywhere but to the
/// screen, into a git message or a `.md` or `.txt` file.
pub(crate) fn shell_segments(command: &str) -> Option<Vec<Vec<String>>> {
    use crate::shell::{CLOSE, OPEN, Step};
    let kept = without_data_and(command, &|_, _, body| body.join("\n"));
    let text = |f: &str| f.ends_with(".md") || f.ends_with(".txt");
    if crate::written::too_long(command) || says_more(&kept, &crate::written::without_in_notes(command, &|_, _, _| None, &text, &crate::config::home().to_string_lossy())) {
        return None;
    }
    let (segs, cats) = split(&kept)?;
    // Word by word; one the shell puts together is the same as any other such.
    let key = |ws: &[String]| ws.iter().map(|w| if w.contains(['…', '(']) { "…".to_string() } else { w.replace(OPEN, "$").replace(CLOSE, "") }).collect::<Vec<_>>();
    let mut runs: Vec<Vec<String>> = crate::shell::parse(command)?.steps.iter().filter_map(|s| if let Step::Run(s) = s { Some(key(&s.words)) } else { None }).collect();
    let mut shown = |k: &dyn Fn(&[String]) -> bool| {
        if let Some(at) = runs.iter().position(|r| k(r)) {
            runs.swap_remove(at);
        }
    };
    for s in &segs {
        // (An `echo`'s words are gone: `without_data_and`.)
        let prints = matches!(s.as_slice(), [w] if w == "echo" || w == "printf");
        shown(&|r| *r == key(s) || (prints && r.first() == s.first()));
    }
    (0..cats).for_each(|_| shown(&|r| r.first().is_some_and(|w| w == "cat")));
    runs.is_empty().then_some(segs)
}

/// A shell command's simple commands, each as its words (quotes taken off;
/// a redirection left out; a `$(cat <<'EOF' … EOF)` body as one word):
/// split at `;`, `&&`, `||`, `|`, `&` and line ends. None: a command it
/// can't read for sure (an open quote, a backtick, another substitution).
/// And how many of those `$(cat …)` it has.
fn split(command: &str) -> Option<(Vec<Vec<String>>, usize)> {
    let c: Vec<char> = command.chars().collect();
    let mut segs: Vec<Vec<String>> = vec![vec![]];
    let mut word = String::new();
    let mut in_word = false;
    let mut i = 0;
    let mut cats = 0;
    let end_word = |segs: &mut Vec<Vec<String>>, word: &mut String, in_word: &mut bool| {
        if std::mem::take(in_word) {
            segs.last_mut().unwrap().push(std::mem::take(word));
        }
    };
    // `$(…)` from `i` (at its `$`): only `cat` of a heredoc (its body gone) or of a file.
    let subst = |i: usize| -> Option<usize> {
        let mut depth = 0;
        let mut j = i + 1;
        while j < c.len() {
            match c[j] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if j >= c.len() {
            return None;
        }
        let inner: String = c[i + 2..j].iter().collect();
        let ws: Vec<&str> = inner.split_whitespace().collect();
        let tag = ws.iter().find_map(|w| w.strip_prefix("<<")).map(|t| t.trim_start_matches('-').trim_matches(['\'', '"']).to_string());
        let ok = ws.first() == Some(&"cat")
            && ws[1..].iter().all(|w| w.starts_with("<<") || tag.as_deref() == Some(*w) || w.chars().all(|ch| ch.is_alphanumeric() || "._/-~".contains(ch)));
        ok.then_some(j)
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\'' => {
                let close = c[i + 1..].iter().position(|x| *x == '\'')? + i + 1;
                word.extend(&c[i + 1..close]);
                in_word = true;
                i = close + 1;
            }
            '"' => {
                in_word = true;
                i += 1;
                loop {
                    let x = *c.get(i)?;
                    match x {
                        '"' => break,
                        '\\' => {
                            word.push(*c.get(i + 1)?);
                            i += 1;
                        }
                        '`' => return None,
                        '$' if c.get(i + 1) == Some(&'(') => {
                            i = subst(i)?;
                            cats += 1;
                            word.push_str("…");
                        }
                        _ => word.push(x),
                    }
                    i += 1;
                }
                i += 1;
            }
            '`' => return None,
            '$' if c.get(i + 1) == Some(&'(') => {
                i = subst(i)? + 1;
                cats += 1;
                word.push_str("…");
                in_word = true;
            }
            '\\' => {
                // A line that goes on.
                if c.get(i + 1) == Some(&'\n') {
                    i += 2;
                } else {
                    word.push(*c.get(i + 1)?);
                    in_word = true;
                    i += 2;
                }
            }
            ';' | '&' | '|' | '\n' => {
                end_word(&mut segs, &mut word, &mut in_word);
                segs.push(vec![]);
                i += 1;
            }
            '>' | '<' => {
                // A redirection: its target goes with it (`2>&1`, `> out.log`); a heredoc's marker too.
                if word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                end_word(&mut segs, &mut word, &mut in_word);
                i += 1;
                while i < c.len() && "<>&-".contains(c[i]) {
                    i += 1;
                }
                while i < c.len() && c[i] == ' ' {
                    i += 1;
                }
                while i < c.len() && !c[i].is_whitespace() && !";&|".contains(c[i]) {
                    i += 1;
                }
            }
            '(' | ')' | '{' | '}' => return None,
            x if x.is_whitespace() => {
                end_word(&mut segs, &mut word, &mut in_word);
                i += 1;
            }
            x => {
                word.push(x);
                in_word = true;
                i += 1;
            }
        }
    }
    end_word(&mut segs, &mut word, &mut in_word);
    segs.retain(|s| !s.is_empty());
    Some((segs, cats))
}

// ---- a file prompt: what it writes, never what the file says ----

/// What a file prompt does to its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    Edit,
    Create,
    Overwrite,
}

/// A file prompt (Claude Code's Edit, Update, Write: "Do you want to make
/// this edit to x?", "… create x?", "… overwrite x?"), read for what it
/// does: its action and the files it writes (the one asked for, in full
/// from Herdr's line, else as the screen shows it, maybe relative to the
/// session's folder; where a symlink leads; what a sensitive-file reason
/// names). Never the text being written.
#[derive(Debug, Clone, PartialEq)]
pub struct FileWrite {
    pub action: FileAction,
    pub paths: Vec<String>,
}

pub fn file_write(set: &QuestionSet) -> Option<FileWrite> {
    if set.kind != "claude-permission" {
        return None;
    }
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let question = set.tabs.first().map(|t| t.question.trim()).unwrap_or("");
    let lines: Vec<&str> = set.detail.lines().map(ungutter).filter(|l| !l.is_empty()).collect();
    let header = lines.first().copied().unwrap_or("");
    let tool = set.target.split_once(": ").filter(|(t, _)| matches!(t.trim(), "Update" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"));
    let by_header = matches!(header, "Edit file" | "Create file" | "Write file" | "Overwrite file" | "Update file" | "Edit notebook");
    const ASKS: [&str; 4] = ["Do you want to make this edit to ", "Do you want to create ", "Do you want to overwrite ", "Do you want to write "];
    let named = ASKS.iter().find_map(|p| question.strip_prefix(p)).map(|n| squash(n.trim_end_matches('?')));
    if tool.is_none() && !by_header && named.is_none() {
        return None;
    }
    let action = if header.starts_with("Overwrite") || question.starts_with("Do you want to overwrite") {
        FileAction::Overwrite
    } else if header.starts_with("Create") || header.starts_with("Write") || question.starts_with("Do you want to create") || question.starts_with("Do you want to write") {
        FileAction::Create
    } else {
        FileAction::Edit
    };
    let mut paths = vec![];
    if let Some((_, p)) = tool {
        paths.push(squash(p.trim().trim_end_matches('?')));
    } else if by_header && let Some(p) = lines.get(1) {
        paths.push(squash(p));
    } else if let Some(n) = named {
        paths.push(n);
    }
    let detail = lines.join(" ");
    for part in detail.split("This will modify ").skip(1) {
        let end = [" (outside", " via a symlink", ". "].iter().filter_map(|m| part.find(m)).min().unwrap_or(part.len());
        paths.push(squash(&part[..end]));
    }
    paths.extend(sensitive_targets(set));
    paths.retain(|p| !p.is_empty());
    paths.dedup();
    Some(FileWrite { action, paths })
}

/// What a file is, by its path alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// `.env`, keys, credentials, `~/.ssh`, `~/.aws`…
    Secret,
    /// How the project deploys or releases: `vercel.json`, a deploy or release workflow, `serverless.yml`…
    Deploy,
    /// Terraform, Kubernetes, Helm.
    Infra,
    /// What decides what a Claude session may do or runs code: its settings, hooks, plugins, `.mcp.json`.
    ClaudeGrants,
    /// Shared CI or build config: other workflows, `.gitlab-ci.yml`, a Dockerfile…
    Ci,
    /// Anything else.
    Plain,
}

/// A path's parts, lower-cased, its file name last.
fn path_parts(path: &str) -> Vec<String> {
    path.to_lowercase().split('/').filter(|p| !p.is_empty() && *p != ".").map(String::from).collect()
}

/// A name's stem and extension (`deploy.prod.yml`: `deploy.prod`, `yml`).
fn stem_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, e),
        _ => (name, ""),
    }
}

/// The words of a stem (`deploy-prod_web`: deploy, prod, web).
fn stem_words(stem: &str) -> Vec<&str> {
    stem.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// What a file is by its path (`FileKind`): its name, its folders, its extension.
pub fn file_kind(path: &str) -> FileKind {
    let parts = path_parts(path);
    let Some(name) = parts.last().map(String::as_str) else { return FileKind::Plain };
    let dirs = &parts[..parts.len() - 1];
    let in_dir = |d: &str| dirs.iter().any(|x| x == d);
    let (stem, ext) = stem_ext(name);
    let config_ext = matches!(ext, "" | "json" | "yaml" | "yml" | "toml" | "ini" | "txt" | "conf" | "cfg" | "xml" | "csv" | "properties");
    // Secrets and credentials.
    let env_file = name == ".env" || (name.starts_with(".env.") && !["example", "sample", "template", "dist", "defaults", "schema"].iter().any(|s| name.ends_with(s)));
    let key_file = matches!(ext, "pem" | "key" | "p12" | "pfx" | "keystore" | "jks" | "ppk") || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"].iter().any(|k| name.starts_with(k));
    let named_secret = config_ext && stem_words(stem).iter().any(|w| matches!(*w, "credentials" | "credential" | "secret" | "secrets" | "serviceaccount"));
    let dotfile_secret = matches!(name, ".npmrc" | ".pypirc" | ".netrc" | ".git-credentials" | ".htpasswd" | ".credentials.json" | ".dockercfg") || name.ends_with(".tfstate");
    if env_file || key_file || named_secret || dotfile_secret || [".ssh", ".aws", ".gnupg", ".kube", ".docker"].iter().any(|d| in_dir(d)) {
        return FileKind::Secret;
    }
    // Claude's own grants: right in a Claude config folder (`.claude/`,
    // `.claude-accounts/<name>/`, a profile's `claude-profiles/<id>/home/`),
    // its `settings*.json`, its `hooks/` and `plugins/`; and MCP servers. Not
    // a repo's own `plugins/` source, nor a worktree under `.claude/worktrees/`.
    let grants = (0..parts.len()).any(|i| {
        let start = match parts[i].as_str() {
            ".claude" => i + 1,
            ".claude-accounts" => i + 2,
            "claude-profiles" if parts.get(i + 2).is_some_and(|h| h == "home") => i + 3,
            _ => return false,
        };
        match parts.get(start..).unwrap_or(&[]) {
            [f] => f.starts_with("settings") && f.ends_with(".json"),
            [d, _, ..] => d == "hooks" || d == "plugins",
            _ => false,
        }
    });
    if grants || name == ".mcp.json" || name.starts_with(".claude.json") {
        return FileKind::ClaudeGrants;
    }
    // Infrastructure.
    if matches!(ext, "tf" | "tfvars" | "hcl") || ["terraform", "k8s", "kubernetes", "helm", "kustomize"].iter().any(|d| in_dir(d)) || stem.starts_with("pulumi") || name == "cdk.json" {
        return FileKind::Infra;
    }
    // Deploy config.
    let workflow = dirs.windows(2).any(|w| w[0] == ".github" && w[1] == "workflows");
    let deploy_word = stem_words(stem).iter().any(|w| matches!(*w, "deploy" | "deployment" | "deploys" | "release" | "releases" | "publish" | "prod" | "production" | "cd"));
    let platform = matches!(
        name,
        "vercel.json" | "now.json" | "netlify.toml" | "fly.toml" | "render.yaml" | "railway.json" | "railway.toml" | "wrangler.toml" | "wrangler.json" | "wrangler.jsonc" | "amplify.yml" | "cloudbuild.yaml" | "cloudbuild.yml" | "appspec.yml" | "procfile" | "firebase.json" | ".firebaserc"
    ) || stem == "serverless"
        || in_dir(".vercel");
    let deploy_script = deploy_word && matches!(ext, "sh" | "yml" | "yaml" | "toml" | "json" | "bash" | "zsh");
    if platform || (workflow && deploy_word) || deploy_script || (stem.starts_with("docker-compose") && deploy_word) {
        return FileKind::Deploy;
    }
    // Shared CI and build config.
    if workflow || dirs.windows(2).any(|w| w[0] == ".github" && w[1] == "actions") || in_dir(".circleci") || in_dir(".buildkite") || matches!(name, ".gitlab-ci.yml" | "jenkinsfile" | "bitbucket-pipelines.yml" | "azure-pipelines.yml" | ".travis.yml") || stem.starts_with("dockerfile") || name == "dockerfile" || stem.starts_with("docker-compose") || stem == "compose" {
        return FileKind::Ci;
    }
    FileKind::Plain
}

/// The 90/10 rule for a file prompt, by its files alone: a secret, deploy
/// or infrastructure config, or what grants a Claude session its powers.
fn file_hard(f: &FileWrite) -> Option<&'static str> {
    f.paths.iter().map(|p| file_kind(p)).find_map(|k| match k {
        FileKind::Secret => Some("it involves secrets or credentials"),
        FileKind::Deploy => Some("it changes deploy config"),
        FileKind::Infra => Some("it touches infrastructure"),
        FileKind::ClaudeGrants => Some("it changes what a Claude session may do (its settings, hooks or plugins)"),
        _ => None,
    })
}

/// `path` as an absolute path, from `cwd` when relative (`..` taken up).
pub(crate) fn absolute(path: &str, cwd: Option<&str>) -> Option<String> {
    let joined = if path.starts_with('/') {
        path.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{rest}", crate::config::home().to_string_lossy())
    } else {
        format!("{}/{path}", cwd?.trim_end_matches('/'))
    };
    let mut out: Vec<&str> = vec![];
    for p in joined.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    Some(format!("/{}", out.join("/")))
}

/// A file prompt's floor: high by `file_hard`; medium when a file is outside
/// the session's folder (`cwd`; not scratch, not a Claude folder's own
/// files), shared CI or build config, or a whole file overwritten; low
/// otherwise. Never by the text being written.
pub fn file_floor(f: &FileWrite, cwd: Option<&str>) -> (crate::scoring::Risk, String) {
    use crate::scoring::Risk;
    if let Some(why) = file_hard(f) {
        return (Risk::High, why.to_string());
    }
    if f.paths.is_empty() {
        return (Risk::Medium, "it writes a file the prompt doesn't name".into());
    }
    let home = crate::config::home().to_string_lossy().into_owned();
    let scratch = |p: &str| ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/"].iter().any(|t| p.starts_with(t));
    for p in &f.paths {
        let Some(abs) = absolute(p, cwd) else { continue };
        let inside = cwd.is_some_and(|c| {
            let c = c.trim_end_matches('/').to_lowercase();
            let a = abs.to_lowercase();
            a == c || a.starts_with(&format!("{c}/"))
        });
        if cwd.is_some() && !inside && !scratch(&abs) && !claude_folder_file(&abs, &home) {
            return (Risk::Medium, format!("it writes outside its project folder ({abs})"));
        }
    }
    if f.paths.iter().any(|p| file_kind(p) == FileKind::Ci) {
        return (Risk::Medium, "it changes shared CI or build config".into());
    }
    if f.action == FileAction::Overwrite {
        return (Risk::Medium, "it overwrites a whole file".into());
    }
    let verb = if f.action == FileAction::Create { "creates" } else { "edits" };
    (Risk::Low, format!("it {verb} a file in its project, by its path"))
}

// ---- Claude's own memory and notes ----

/// What a prompt's sensitive-file reason names: each file it asks to touch
/// (`… to edit <path> which is a sensitive file`) and each one a path
/// resolves to (`resolves through a symlink to <path>.`), whitespace out (a
/// path wraps on screen). Empty when it gives no such reason.
pub fn sensitive_targets(set: &QuestionSet) -> Vec<String> {
    let lines: Vec<&str> = set.detail.lines().map(ungutter).collect();
    let Some(from) = lines.iter().position(|l| l.starts_with(SENSITIVE)) else { return vec![] };
    let text = lines[from..].join(" ");
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let mut out = vec![];
    for part in text.split(SENSITIVE).skip(1) {
        let path = ["edit ", "write to ", "write ", "read ", "access "].iter().find_map(|v| part.strip_prefix(v)).unwrap_or(part);
        match path.split_once(" which is a sensitive file") {
            Some((p, rest)) => {
                out.push(squash(p));
                for s in rest.split("resolves through a symlink to ").skip(1) {
                    let p = s.split_once(". ").map(|(p, _)| p).unwrap_or(s).trim();
                    out.push(squash(p.strip_suffix('.').unwrap_or(p)));
                }
            }
            // A reason this doesn't know: not one to answer by the rule.
            None => out.push(String::new()),
        }
    }
    out
}

/// A file of Claude's own memory or notes, under a Claude config folder of
/// `home` (`~/.claude`, `~/.claude-accounts/<name>`, a profile's
/// `…/claude-profiles/<id>/home`, as orca keeps them under Application
/// Support): `projects/<project>/memory/…`, or a project's own `*.md`
/// notes. `path` without whitespace, as `sensitive_targets` gives it.
pub fn claude_memory(path: &str, home: &str) -> bool {
    let home: String = home.trim_end_matches('/').chars().filter(|c| !c.is_whitespace()).collect();
    let Some(rest) = path.strip_prefix(&home).and_then(|r| r.strip_prefix('/')) else { return false };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return false;
    }
    // The Claude config folder, then what is in it.
    let inside: &[&str] = match parts.as_slice() {
        [".claude", r @ ..] => r,
        [".claude-accounts", _, r @ ..] => r,
        ["Library", "ApplicationSupport", _, "claude-profiles", _, "home", r @ ..] => r,
        _ => return false,
    };
    match inside {
        ["projects", _, "memory", _, ..] => true,
        ["projects", _, note] => note.ends_with(".md"),
        _ => false,
    }
}

/// A file in a Claude config folder of `home` (`~/.claude`,
/// `~/.claude-accounts/<name>`, a profile's `…/claude-profiles/<id>/home`)
/// that Claude keeps for itself: anything there but what decides what a
/// session may do or runs code (its `settings*.json`, `.claude.json`,
/// `.credentials.json`, `hooks/`, `plugins/`). `path` without whitespace,
/// as `sensitive_targets` and `file_write_targets` give it.
pub fn claude_folder_file(path: &str, home: &str) -> bool {
    let home: String = home.trim_end_matches('/').chars().filter(|c| !c.is_whitespace()).collect();
    let Some(rest) = path.strip_prefix(&home).and_then(|r| r.strip_prefix('/')) else { return false };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return false;
    }
    let inside: &[&str] = match parts.as_slice() {
        [".claude", r @ ..] => r,
        [".claude-accounts", _, r @ ..] => r,
        ["Library", "ApplicationSupport", _, "claude-profiles", _, "home", r @ ..] => r,
        _ => return false,
    };
    let Some(file) = inside.last() else { return false };
    let grants = (file.starts_with("settings") && file.ends_with(".json")) || file.starts_with(".claude.json") || *file == ".credentials.json";
    !grants && !matches!(inside.first(), Some(&"hooks") | Some(&"plugins"))
}

/// The files a file-writing prompt (Claude Code's Edit, Update, Write:
/// "Do you want to make this edit to x.md?", "Do you want to create x.md?")
/// writes, whitespace out: the one asked for, in full from Herdr's line
/// (`target`), and each one it says it modifies through a symlink ("This
/// will modify <path> … via a symlink"). None: not such a prompt, or its
/// question isn't about that file.
pub fn file_write_targets(set: &QuestionSet) -> Option<Vec<String>> {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let (tool, path) = set.target.split_once(": ")?;
    if !matches!(tool.trim(), "Update" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        return None;
    }
    let question = set.tabs.first()?.question.trim();
    let about = ["Do you want to make this edit to ", "Do you want to create ", "Do you want to overwrite ", "Do you want to write "].iter().find_map(|p| question.strip_prefix(p))?;
    let path = squash(path.trim().trim_end_matches('?'));
    let name = path.rsplit('/').next().unwrap_or("");
    if name.is_empty() || squash(about.trim_end_matches('?')) != name {
        return None;
    }
    let mut out = vec![path];
    let detail = set.detail.lines().map(ungutter).collect::<Vec<_>>().join(" ");
    for part in detail.split("This will modify ").skip(1) {
        let end = [" (outside", " via a symlink", ". "].iter().filter_map(|m| part.find(m)).min().unwrap_or(part.len());
        out.push(squash(&part[..end]));
    }
    // A sensitive-file reason names files too: each of them is written as well.
    out.extend(sensitive_targets(set).into_iter());
    Some(out)
}

/// A permission prompt the tower answers itself, with its plain one-time
/// yes (never one that stops asking), without the brain or the user:
/// - a file-writing prompt (`file_write_targets`) whose every file is in a
///   Claude folder (`claude_folder_file`: its memory, notes, projects, todos;
///   not its settings, credentials, hooks or plugins);
/// - a prompt whose only sensitive target is Claude's own memory or notes
///   (`claude_memory`, every file its reason names), and whose command does
///   nothing the 90/10 rule names when what it writes there is left out
///   (`memory_command`: the note, the names of the memory files, a python
///   heredoc's text for them; never the line saying what it is for, nor
///   the session's task).
///
/// That yes (its option's place), or None.
pub fn memory_yes(set: &QuestionSet) -> Option<usize> {
    memory_note(set, true)
}

/// `memory_yes` as nobody looks at it afterwards (`alone`), or as the 90/10
/// rule reads it before the space's tower does: a text that the command writes
/// into another file as well (a script it may run) is that tower's to look at,
/// and no reason to ask the user.
fn memory_note(set: &QuestionSet, alone: bool) -> Option<usize> {
    if set.kind != "claude-permission" {
        return None;
    }
    let home = crate::config::home().to_string_lossy().into_owned();
    // (Of a part of a prompt nobody knows what else it writes.)
    if unread(set) || too_long(set) {
        return None;
    }
    if let Some(files) = file_write_targets(set) {
        if files.is_empty() || !files.iter().all(|p| claude_folder_file(p, &home)) {
            return None;
        }
        return set.tabs.first()?.options.iter().position(plain_yes);
    }
    let targets = sensitive_targets(set);
    if targets.is_empty() || !targets.iter().all(|p| claude_memory(p, &home)) {
        return None;
    }
    let shell = shell_command_of(set, false);
    let command = match &shell {
        Some(c) => memory_command(c, &home, alone),
        None => set.detail.lines().map(ungutter).take_while(|l| !l.starts_with(SENSITIVE)).collect::<Vec<_>>().join("\n"),
    };
    if reason_of(&command, shell.is_some().then_some(command.as_str())).is_some() {
        return None;
    }
    // (The user's word is for the note, and for nothing beside it.)
    if alone && !shell.is_some_and(|c| nothing_beside(set, &c, &[], &home)) {
        return None;
    }
    set.tabs.first()?.options.iter().position(plain_yes)
}

/// Beside the steps a way to the tower's own yes read itself (`steps`, by
/// their first words) and what goes into Claude's own memory, `command` does
/// nothing but what is known to be harmless (`command::beside`). Nobody looks
/// at it after that yes: in doubt it is a question like any other.
pub(crate) fn nothing_beside(set: &QuestionSet, command: &str, steps: &'static [&'static [&'static str]], home: &str) -> bool {
    let place = crate::command::Place { dir: set.dir.clone(), home: home.to_string(), own: set.own.clone() };
    crate::command::beside(&crate::written::as_read(command), &place, steps).is_none()
}

/// A shell command that writes Claude's own memory, as the 90/10 rule reads
/// it there: what it writes left out (`without_data`); so too the text a
/// python heredoc only writes into that memory (`memory_python`), and the
/// names of its memory files and folders (`without_memory_paths`). A note
/// called `shop-release.md`, or one that says "before the release", is no
/// release; a `git push`, `vercel deploy` or `./release.sh` beside it is
/// still read as it is.
fn memory_command(command: &str, home: &str, alone: bool) -> String {
    let code = |head: &str, after: &str, body: &[&str]| memory_python(head, after, body, home).unwrap_or_else(|| body.join("\n"));
    let kept = without_memory_paths(&without_data_and(command, &code), home);
    // The same by the shell's own reader. (`known`: what the python prints goes nowhere it could run.)
    let code = |s: &crate::shell::Simple, text: &str, known: bool| known.then(|| memory_python(&s.words.join(" "), "", &text.lines().collect::<Vec<_>>(), home)).flatten();
    let read = match alone {
        true => crate::written::without_in_notes(command, &code, &|f| claude_memory(&f.split_whitespace().collect::<String>(), home), home),
        false => crate::written::without(command, &code),
    };
    and_what_runs(kept, without_memory_paths(&read, home))
}

/// A place of Claude's own memory: a memory or notes file (`claude_memory`),
/// or the folder that holds them. `path` as written, the screen's wrap in it.
fn memory_place(path: &str, home: &str) -> bool {
    let p: String = path.chars().filter(|c| !c.is_whitespace()).collect();
    let p = p.trim_end_matches('/');
    !p.is_empty() && (claude_memory(p, home) || claude_memory(&format!("{p}/note.md"), home))
}

/// The quoted strings of shell or python `text`, in order: (from, to: the
/// byte span with its quotes, its value). A quote left open ends the list.
fn quoted(text: &str, python: bool) -> Vec<(usize, usize, String)> {
    let mut out = vec![];
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()) {
            // A comment, to its line end.
            i = text[i..].find('\n').map_or(b.len(), |n| i + n);
            continue;
        }
        if c == b'\\' {
            i += 2;
            continue;
        }
        if c != b'"' && c != b'\'' {
            i += 1;
            continue;
        }
        let triple = python && text[i..].starts_with(if c == b'"' { "\"\"\"" } else { "'''" });
        let q = if triple { 3 } else { 1 };
        let mut j = i + q;
        let end = loop {
            if j >= b.len() {
                return out;
            }
            if b[j] == b'\\' && (python || c == b'"') {
                j += 2;
                continue;
            }
            if b[j] == c && (!triple || text[j..].starts_with(&text[i..i + 3])) {
                break j;
            }
            j += 1;
        };
        out.push((i, end + q, text[i + q..end].to_string()));
        i = end + q;
    }
    out
}

/// `command` with each quoted string that names a place of Claude's own
/// memory (`memory_place`) as `""`: a `$NAME` at its start read from the
/// one `NAME="…"` the command sets. A name set more than once, or not at
/// all, is read as written.
fn without_memory_paths(command: &str, home: &str) -> String {
    let strings = quoted(command, false);
    // Every `NAME=` in it, quoted or not (`None`: a value not in quotes).
    let mut set_to: std::collections::HashMap<String, Vec<Option<String>>> = Default::default();
    for (k, _) in command.match_indices('=') {
        let head = &command[..k];
        let name: String = head.chars().rev().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
        let before = head[..head.len() - name.len()].chars().next_back();
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) || before.is_some_and(|c| !(c.is_whitespace() || ";&|(".contains(c))) || command[k + 1..].starts_with('=') {
            continue;
        }
        let value = strings.iter().find(|(from, _, _)| *from == k + 1).map(|(_, _, v)| v.clone());
        set_to.entry(name).or_default().push(value);
    }
    let resolved = |v: &str| -> Option<String> {
        let Some(rest) = v.strip_prefix('$') else { return Some(v.to_string()) };
        let (name, tail) = match rest.strip_prefix('{') {
            Some(r) => r.split_once('}')?,
            None => rest.split_at(rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len())),
        };
        match set_to.get(name).map(Vec::as_slice) {
            Some([Some(one)]) if !one.contains('$') => Some(format!("{one}{tail}")),
            _ => None,
        }
    };
    // A path, nothing that runs: no `;`, `&`, `|`, `<`, `>`, backtick or `$(` in it.
    let plain = |p: &str| !p.contains([';', '&', '|', '<', '>', '`']) && !p.contains("$(");
    let mut out = String::new();
    let mut at = 0;
    for (from, to, value) in &strings {
        if resolved(value).is_some_and(|p| plain(&p) && memory_place(&p, home)) {
            out.push_str(&command[at..*from]);
            out.push_str("\"\"");
            at = *to;
        }
    }
    out.push_str(&command[at..]);
    out
}

/// A python heredoc (`python3 - <<'E'`, from its command `head`) that does
/// nothing but read and write Claude's own memory, with its strings left
/// out: what it writes there, or looks for. Only one with no `import` (so
/// no `os`, `subprocess`, network), nothing that runs code from text
/// (`exec`, `eval`, `compile`, `getattr`, any `__`), no f-string, and whose
/// every `open(…)` is of a memory file (`memory_place`): named there, or by
/// a name set once to one, by `=` and nothing else (no loop, `with … as`,
/// `def`, `lambda`, `:=`, `+=`); nor one whose output goes on (`<<'E' | sh`:
/// nothing may follow its end word). Anything else: None, and it is read as code.
fn memory_python(head: &str, after: &str, body: &[&str], home: &str) -> Option<String> {
    let (first, words) = segment_command(head);
    let python = first == "python" || first.strip_prefix("python3").is_some_and(|v| v.is_empty() || v.starts_with('.'));
    if !python || words.get(1) != Some(&"-") || !after.trim().is_empty() {
        return None;
    }
    python_on_notes(&body.join("\n"), false, &|path| claude_memory(&path.chars().filter(|c| !c.is_whitespace()).collect::<String>(), home))
}

/// The python `text` without its strings, when all it does is read and write
/// notes (`memory_python`): `note` says of each file it opens whether it is
/// one. `args`: it may name one by its argument, too: `import sys` and
/// `sys.argv[1]`, and nothing else of that (`note` gets `\u{3}1`).
pub(crate) fn python_on_notes(text: &str, args: bool, note: &dyn Fn(&str) -> bool) -> Option<String> {
    let strings = quoted(text, true);
    // The code alone, each string a mark (`\u{1}n\u{1}`); a string with a prefix is refused if it is an f-string.
    let mut code = String::new();
    let mut at = 0;
    for (n, (from, to, _)) in strings.iter().enumerate() {
        let before = &text[at..*from];
        let prefix: String = before.chars().rev().take_while(|c| c.is_ascii_alphabetic()).collect();
        if prefix.to_lowercase().contains('f') {
            return None;
        }
        code.push_str(before);
        code.push_str(&format!("\u{1}{n}\u{1}"));
        at = *to;
    }
    let rest = &text[at..];
    if rest.contains(['"', '\'']) {
        return None;
    }
    code.push_str(rest);
    if args {
        code = code.split('\n').map(|l| if l == "import sys" { "" } else { l.strip_prefix("import sys;").unwrap_or(l) }).collect::<Vec<_>>().join("\n");
        let argument = |after: &str| after.strip_prefix(".argv[").and_then(|r| r.split_once(']')).is_some_and(|(n, r)| n.parse::<u8>().is_ok() && r.trim_start_matches(' ').chars().next().is_none_or(|c| "\n;,).".contains(c)));
        if code.match_indices("sys").any(|(k, _)| !argument(&code[k + 3..])) {
            return None;
        }
    }
    let flat = format!(" {} ", code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect::<Vec<_>>().join(" "));
    let barred = [
        "import", "from", "exec", "eval", "compile", "getattr", "setattr", "delattr", "globals", "locals", "vars", "breakpoint", "input", "def", "lambda", "class",
        "global", "nonlocal", "for", "while", "with", "as", "del",
    ];
    if code.contains("__") || code.contains(":=") || barred.iter().any(|w| flat.contains(&format!(" {w} "))) {
        return None;
    }
    // A name for what is opened, or `open` itself, bound by anything but one plain `=` (`p+=…`) is refused below.
    let rebinds = |name: &str| {
        code.match_indices(name).any(|(k, _)| {
            let before = code[..k].chars().next_back();
            let after = code[k + name.len()..].trim_start();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                && !code[k + name.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && ["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "@=", "<<=", ">>=", "//=", "**="].iter().any(|op| after.starts_with(op))
        })
    };
    let literal = |s: &str| -> Option<String> {
        if let Some(n) = s.trim().strip_prefix("sys.argv[").and_then(|r| r.strip_suffix(']')) {
            return Some(format!("\u{3}{n}"));
        }
        let n: usize = s.trim().strip_prefix('\u{1}')?.strip_suffix('\u{1}')?.parse().ok()?;
        // (`\x2e\x2e` is another path than it reads.)
        Some(strings[n].2.clone()).filter(|s| !s.contains('\\'))
    };
    // What a name is set to: its one assignment (`p = "…"`), a string.
    let set_once = |name: &str| -> Option<String> {
        let mut found = vec![];
        for (k, _) in code.match_indices(name) {
            let before = code[..k].chars().next_back();
            let after = &code[k + name.len()..];
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
                continue;
            }
            let after = after.trim_start();
            if let Some(v) = after.strip_prefix('=').filter(|v| !v.starts_with('=')) {
                found.push(v.split(['\n', ';']).next().unwrap_or(""));
            }
        }
        match found.as_slice() {
            [one] => literal(one),
            _ => None,
        }
    };
    // Every `open` is a call, there and then: never `w=open`, nor `open (`.
    for (k, _) in code.match_indices("open") {
        let before = code[..k].chars().next_back();
        let next = code[k + 4..].chars().next();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') || next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if before == Some('.') || next != Some('(') {
            return None;
        }
        let arg = code[k + 5..].split([',', ')']).next().unwrap_or("").trim();
        let name = (!arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(arg);
        if name.is_some_and(rebinds) {
            return None;
        }
        let path = literal(arg).or_else(|| name.and_then(set_once))?;
        if !note(&path) {
            return None;
        }
    }
    let mut out = String::new();
    let mut at = 0;
    for (from, to, _) in &strings {
        out.push_str(&text[at..*from]);
        out.push_str("\"\"");
        at = *to;
    }
    out.push_str(&text[at..]);
    Some(out)
}

/// A menu option that answers more than this once: it turns on auto mode,
/// always allows, stops asking, or holds for the rest of the session.
pub fn widens(o: &Opt) -> bool {
    let t = format!(" {} ", norm(&format!("{} {}", o.label, o.description).replace('’', "'")));
    [
        "auto mode",
        "automode",
        "auto accept",
        "accept edits",
        "accept all",
        "allow all",
        "always",
        "don t ask",
        "dont ask",
        "do not ask",
        "never ask",
        "this session",
        "the session",
        "this conversation",
        "in the future",
        "remember this",
        "bypass",
        "skip permissions",
        "yolo",
    ]
    .iter()
    .any(|p| t.contains(&format!(" {p} ")))
}

/// The yes of a prompt that counts for this once and nothing more, as Claude
/// Code and Codex word it. A prompt of theirs with other words is none, so
/// what it does is read by the user: that costs a suggestion, and the other
/// way round it would cost a permission.
const PLAIN_YES: [&str; 8] = [
    "yes",
    "yes proceed",
    "yes run it",
    "yes just this once",
    "yes grant these permissions for this turn",
    "yes manually approve edits",
    "yes implement this plan",
    "yes enter plan mode",
];

/// The same for a no: it stops nothing but this.
const PLAIN_NO: [&str; 8] = [
    "no",
    "no and tell claude what to do differently",
    "no and tell codex what to do differently",
    "no continue without running it",
    "no continue without permissions",
    "no keep planning",
    "no stay in plan mode",
    WITH_WORDS,
];

/// A plan's own no: it waits for the user's words, and nothing else is sent.
const WITH_WORDS: &str = "tell claude what to change";

/// What a prompt's option says, without the key behind it ("(y)", "(esc)")
/// and without what a panel beside the prompt shows on its line.
fn option_words(o: &Opt) -> String {
    norm(without_key(&o.label))
}

fn without_key(label: &str) -> &str {
    let is_key = |k: &str| k.chars().count() == 1 || ["esc", "tab", "enter"].contains(&k) || k.contains('+') && !k.contains(' ');
    let l = label.split('│').next().unwrap_or("").trim();
    let key = l.strip_suffix(')').and_then(|l| l.rsplit_once('(')).filter(|(_, k)| is_key(k));
    key.map_or(l, |(l, _)| l.trim_end())
}

/// What `label`, a button's or an option's of `tab`, says: a prompt's without the key behind it.
pub fn says_there<'a>(set: &QuestionSet, tab: &Tab, label: &'a str) -> &'a str {
    if asks_leave(set, tab) { without_key(label) } else { label.trim() }
}

/// A plain one-time yes of a prompt: "Yes", "Yes, proceed (y)", "Yes, manually approve edits".
pub(crate) fn plain_yes(o: &Opt) -> bool {
    PLAIN_YES.contains(&option_words(o).as_str()) && !widens(o)
}

/// A plain no: "No", "No, keep planning", "No, and tell Codex what to do differently".
pub(crate) fn plain_no(o: &Opt) -> bool {
    PLAIN_NO.contains(&option_words(o).as_str()) && !widens(o)
}

/// A yes to a question of Claude's own, in whatever words it wrote it
/// ("Yes, open the PR"), and for no longer than this once.
pub(crate) fn says_yes(o: &Opt) -> bool {
    let l = norm(&o.label);
    (l == "yes" || l.starts_with("yes ")) && !widens(o)
}

/// A yes that lasts, for which the plain yes may be given instead. (A no that
/// lasts never becomes a yes.)
fn lasting_yes(o: &Opt) -> bool {
    widens(o) && ["yes", "allow", "always", "approve"].contains(&norm(&o.label).split(' ').next().unwrap_or(""))
}

/// All an option of a menu says. A long one goes on in the line below it
/// ("Yes, and always allow access to", then the folder), which is read as its
/// description.
fn in_full(o: &Opt) -> String {
    format!("{} {}", o.label.trim(), o.description.trim()).trim().to_string()
}

/// `tab` asks leave for something (permission, plan, Codex). Not a question
/// of Claude's, also when it was read off the screen as a prompt: that one has
/// a line for an answer of one's own, or sends what was chosen.
fn asks_leave(set: &QuestionSet, tab: &Tab) -> bool {
    let form = |o: &Opt| {
        let l = norm(&o.label);
        l.starts_with("type something") || l == "submit answers"
    };
    !matches!(set.kind.as_str(), "claude-ask" | "text") && !tab.options.iter().any(form)
}

/// The option `i` of `tab` as a button: what it says, and what stands below
/// it. A prompt's that is more than a plain yes or no says all of it.
pub fn own_button(set: &QuestionSet, tab: &Tab, i: usize) -> (String, String) {
    let o = &tab.options[i];
    if !asks_leave(set, tab) {
        return (o.label.clone(), o.description.clone());
    }
    match plain_yes(o) || plain_no(o) {
        // (Below a plan's own no stands a key that approves: this isn't it.)
        true if option_words(o) == WITH_WORDS => (o.label.clone(), String::new()),
        true => (o.label.clone(), o.description.clone()),
        false => (in_full(o), String::new()),
    }
}

/// The recommendations of a prompt (`asks_leave`) say what they do.
/// One that picks anything but a plain yes or a plain no ("Yes, and don't ask
/// again for …") has the dialog's own words, whole, whatever was written for
/// it, and is never the first, which the card shows as the tower's pick: a
/// yes that lasts makes way for the plain yes, and with none there, or for
/// any other pick, nothing is suggested and the card has the dialog's own
/// options. A plan's own no may be first, but it only waits for words: what was
/// written for it ("Ask for a shorter plan") isn't sent, so that is its reason.
/// Claude's questions and text replies are taken as they are.
pub fn plainly(set: &QuestionSet, recs: Vec<TabRecs>) -> Vec<TabRecs> {
    let plain = |mut r: TabRecs| {
        let Some(tab) = set.tabs.get(r.tab).filter(|t| asks_leave(set, t)) else { return r };
        let picks = |o: &Rec| pick_of(&Answer { tab: r.tab, choice: o.choice.clone(), attachments: vec![] }, tab).map(|p| p.options).unwrap_or_default();
        let more = |o: &Rec| picks(o).into_iter().map(|i| &tab.options[i]).find(|o| !plain_yes(o) && !plain_no(o));
        for o in r.options.iter_mut() {
            if let [i] = picks(o)[..] {
                o.choice = json!(i);
            }
            if let Some(own) = more(o) {
                o.label = in_full(own);
            }
            if let Some(own) = picks(o).first().map(|i| &tab.options[*i]).filter(|own| option_words(own) == WITH_WORDS && own.label != o.label) {
                let advice = std::mem::replace(&mut o.label, own.label.clone());
                o.why = [advice, std::mem::take(&mut o.why)].into_iter().filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join(": ");
            }
        }
        let Some(first) = r.options.first().and_then(more) else { return r };
        let Some(yes) = tab.options.iter().position(plain_yes).filter(|_| lasting_yes(first)) else {
            r.options.clear();
            return r;
        };
        let first = match r.options.iter().position(|o| picks(o) == [yes]) {
            Some(i) => r.options.remove(i),
            None => Rec { label: tab.options[yes].label.clone(), why: String::new(), choice: json!(yes) },
        };
        r.options.insert(0, first);
        // Three at most, and a no among them stays.
        if r.options.len() > 3
            && let Some(i) = r.options.iter().rposition(|o| more(o).is_some())
        {
            r.options.remove(i);
        }
        r
    };
    recs.into_iter().map(plain).collect()
}

/// What keeps the tower from giving its first picks itself (`safe_auto`).
/// None: nothing does, or nothing was recommended yet.
fn held_back(set: &QuestionSet) -> Option<String> {
    match first_picks(set) {
        Some(answers) => safe_auto(set, &answers).err(),
        None if matches!(set.kind.as_str(), "claude-ask" | "text") => None,
        None => set.recommendations.as_ref().map(|_| "no plain yes or no was recommended, so nothing is suggested".to_string()),
    }
}

/// The tower swapped the brain's pick for the plain yes.
#[derive(Debug, Clone, PartialEq)]
pub struct Swap {
    pub from: String,
    pub to: String,
}

/// What the tower may answer by itself on a menu (permission, plan, Codex):
/// only a plain one-time yes. A pick that would stop future prompts (auto
/// mode, always allow, don't ask again) becomes the plain yes when there is
/// one (the swap is returned), else the answer goes to the user (Err: why).
/// Claude's questions and text replies are taken as they are.
pub fn safe_auto(set: &QuestionSet, answers: &[Answer]) -> Result<(Vec<Answer>, Option<Swap>), String> {
    if matches!(set.kind.as_str(), "claude-ask" | "text") {
        return Ok((answers.to_vec(), None));
    }
    let Some(tab) = set.tabs.first() else { return Err("the prompt has no options".into()) };
    let Some(a) = answers.iter().find(|a| a.tab == 0) else { return Err("no answer for the prompt".into()) };
    let p = pick_of(a, tab).map_err(|e| e.to_string())?;
    let (Some(&i), None, 1) = (p.options.first(), &p.other, p.options.len()) else {
        return Err("this prompt takes one of its options".into());
    };
    let o = &tab.options[i];
    if plain_yes(o) {
        return Ok((answers.to_vec(), None));
    }
    if !lasting_yes(o) {
        return Err(format!("only a plain yes is answered for you on a prompt like this, and it would pick \"{}\"", o.label));
    }
    match tab.options.iter().position(plain_yes) {
        Some(j) => {
            let swap = Swap { from: o.label.clone(), to: tab.options[j].label.clone() };
            Ok((vec![Answer { tab: 0, choice: json!(j), attachments: vec![] }], Some(swap)))
        }
        None => Err(format!("\"{}\" would stop future prompts, and there is no plain yes", o.label)),
    }
}

/// The decision that holds: the user's policy first, then the rule, then the brain.
/// `policy`: `normal`, `keep-moving` or `ask-everything`. On a menu the
/// brain's first recommendation must be one the tower may give (`safe_auto`),
/// whatever the policy.
pub fn decide(set: &QuestionSet, brain: Option<&str>, brain_reason: &str, policy: &str) -> (String, String) {
    if unread(set) {
        return ("escalate".into(), UNREAD.into());
    }
    if policy == "ask-everything" {
        return ("escalate".into(), "you asked to decide everything yourself".into());
    }
    if let Some(why) = must_escalate(set) {
        return ("escalate".into(), why.into());
    }
    match brain {
        Some("auto") => {
            if let Some(why) = held_back(set) {
                return ("escalate".into(), why);
            }
            ("auto".into(), brain_reason.to_string())
        }
        _ => ("escalate".into(), if brain_reason.is_empty() { "it needs your call".into() } else { brain_reason.to_string() }),
    }
}

/// What the brain said of a recommendation's risk and confidence (`tower recommend --risk --confidence`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Said {
    pub risk: Option<crate::scoring::Risk>,
    pub risk_why: String,
    pub confidence: Option<f64>,
    pub confidence_why: String,
    /// What the question asks, in a few general words ("create a ticket"; `crate::standing`).
    pub asks: String,
}

/// The kind of question `set` is, for learning (`scoring::kind_of`), with its space.
pub fn learn_key(set: &QuestionSet) -> String {
    let q = set.tabs.first().map(|t| t.question.as_str()).filter(|q| !q.trim().is_empty()).unwrap_or(&set.title);
    format!("{}|{}", set.space.as_deref().unwrap_or(""), crate::scoring::kind_of(&set.kind, &set.target, q))
}

/// `decide`, with scores. The hard rules first, as strict as ever (the user
/// decides everything; the escalate list). Then, when the brain scored it:
/// the risk that counts is the brain's or the tower's floor, whichever is
/// higher; the confidence, the brain's moved by the user's own answers to
/// this kind (`learned`); and those decide by `t`, whatever the brain called
/// it. Without scores, the brain's word decides, as before. Every set
/// carries its scores either way (shown on its card).
pub fn decide_scored(
    set: &QuestionSet,
    brain: Option<&str>,
    brain_reason: &str,
    policy: &str,
    said: &Said,
    t: &crate::scoring::Thresholds,
    learned: &crate::scoring::Learned,
    cwd: Option<&str>,
) -> (String, String, crate::scoring::Scores) {
    use crate::scoring::{Risk, Scores, decide as by_scores, floor, line};
    let hard = must_escalate(set);
    let (floor_risk, floor_why) = match file_write(set) {
        // A file prompt: by its paths and action (`file_floor`).
        Some(f) => match hard {
            Some(why) => (Risk::High, why.to_string()),
            None if memory_yes(set).is_some() => (Risk::Low, "it writes Claude's own files".into()),
            None => file_floor(&f, cwd),
        },
        // A shell command that only writes Claude's own memory (`memory_yes`).
        None if memory_yes(set).is_some() => (Risk::Low, "it writes Claude's own memory".into()),
        None => {
            let (text, command) = prompt_text(set, false, false);
            floor(hard, &text, command.as_deref(), cwd)
        }
    };
    let risk = said.risk.unwrap_or(floor_risk).max(floor_risk);
    let risk_why = if said.risk.is_some_and(|r| r >= floor_risk) && !said.risk_why.trim().is_empty() { said.risk_why.trim().to_string() } else { floor_why.clone() };
    let kind = learn_key(set);
    let (confidence, confidence_why) = match said.confidence {
        Some(c) => {
            let (c, why) = learned.confidence(&kind, c, t.learn);
            (c, if said.confidence_why.trim().is_empty() { why } else { format!("{}; {why}", said.confidence_why.trim()) })
        }
        None => (0.0, "the brain gave none".to_string()),
    };
    let mut scores = Scores {
        risk,
        risk_why,
        floor: floor_risk,
        floor_why,
        confidence,
        confidence_why,
        brain_confidence: said.confidence,
        kind,
        line: line(risk, said.confidence.map(|_| confidence)),
        ..Default::default()
    };
    let (d, why) = if unread(set) {
        ("escalate".to_string(), UNREAD.to_string())
    } else if policy == "ask-everything" {
        ("escalate".to_string(), "you asked to decide everything yourself".to_string())
    } else if let Some(why) = hard {
        ("escalate".into(), why.into())
    } else if said.confidence.is_some() {
        // Keep moving: answered a little sooner (still never high risk).
        let t = if policy == "keep-moving" { crate::scoring::Thresholds { low: (t.low - 0.1).max(0.0), medium: (t.medium - 0.1).max(0.0), learn: t.learn } } else { t.clone() };
        let (auto, why) = by_scores(risk, confidence, &t);
        match (auto, held_back(set)) {
            (true, Some(held)) => ("escalate".into(), held),
            (true, _) => ("auto".into(), why),
            (false, _) => ("escalate".into(), why),
        }
    } else {
        decide(set, brain, brain_reason, policy)
    };
    scores.decided = d.clone();
    scores.decided_why = why.clone();
    if risk == Risk::High && d == "auto" {
        // Never: high risk is always the user's (a guard, should a rule above change).
        return ("escalate".into(), "high risk: always yours".into(), Scores { decided: "escalate".into(), decided_why: "high risk: always yours".into(), ..scores });
    }
    (d, why, scores)
}

/// The answers the tower gives by itself: recommendation 1 for every question
/// (on a menu, checked with `safe_auto` before it is typed).
pub fn first_picks(set: &QuestionSet) -> Option<Vec<Answer>> {
    let recs = set.recommendations.as_ref()?;
    (0..set.tabs.len())
        .map(|t| recs.iter().find(|r| r.tab == t).and_then(|r| r.options.first()).map(|o| Answer { tab: t, choice: o.choice.clone(), attachments: vec![] }))
        .collect()
}

/// "Which database? -> SQLite; Which features? -> Auth": what was picked, in a line.
pub fn picked_line(set: &QuestionSet) -> String {
    let Some(recs) = &set.recommendations else { return String::new() };
    set.tabs
        .iter()
        .enumerate()
        .filter_map(|(i, t)| recs.iter().find(|r| r.tab == i).and_then(|r| r.options.first()).map(|o| format!("{} -> {}", t.question, o.label)))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    /// The same dialog, or the session's next one with the same titles: by what could be read of both.
    #[test]
    fn a_dialog_read_again_asks_the_same() {
        let tab = |q: &str, options: &[&str]| Tab { title: "Shed".into(), question: q.into(), options: options.iter().map(|o| Opt { label: o.to_string(), ..Default::default() }).collect(), ..Default::default() };
        let set = |kind: &str, tabs: &[Tab]| QuestionSet { session: "t5".into(), kind: kind.into(), detail: "touch boats.txt".into(), tabs: tabs.to_vec(), ..Default::default() };
        let whole = tab("Which boat?", &["The red one", "The blue one"]);
        for (kind, other, same) in [
            ("claude-ask", whole.clone(), true),
            ("claude-ask", tab("", &[]), true),
            ("claude-ask", tab("Which boat?", &[]), true),
            ("claude-ask", tab("Which oars?", &[]), false),
            ("claude-ask", tab("Which oars?", &["The red one", "The blue one"]), false),
            ("claude-ask", tab("Which boat?", &["The red one", "None"]), false),
            // (A menu is about the one thing it shows, whatever its question reads like.)
            ("claude-permission", tab("Make the file?", &["Yes", "No"]), true),
        ] {
            let (a, b) = (set(kind, &[whole.clone(), whole.clone()]), set(kind, &[whole.clone(), other.clone()]));
            assert_eq!((same_dialog(&a, &b), same_dialog(&b, &a)), (same, same), "{kind} {other:?}");
        }
        let there = QuestionSet { session: "t6".into(), ..set("claude-ask", std::slice::from_ref(&whole)) };
        assert!(!same_dialog(&set("claude-ask", std::slice::from_ref(&whole)), &there), "another session's");
    }

    /// A turn end that asks the user outright is theirs, never "asks nothing"
    /// (the eight of 14 Nov's audit, and the Android session's "Want me to do both?").
    /// Whose usage is read hangs on this folder: a process whose environment
    /// can't be seen isn't taken for one on the default account.
    #[test]
    fn the_file_claude_code_keeps_its_account_in_is_its_own_folders() {
        let home = std::path::Path::new("/Users/me");
        let at = |text: &str| claude_json_in(text, home).map(|p| p.display().to_string());
        assert_eq!(at("claude -n app HOME=/Users/me TERM=xterm").as_deref(), Some("/Users/me/.claude.json"));
        assert_eq!(at("claude HOME=/Users/me CLAUDE_CONFIG_DIR=/Users/me/.claude-accounts/work TERM=xterm").as_deref(), Some("/Users/me/.claude-accounts/work/.claude.json"));
        assert_eq!(at("claude CLAUDE_CONFIG_DIR=/Users/me/Library/Application Support/x/home HOME=/Users/me").as_deref(), Some("/Users/me/Library/Application Support/x/home/.claude.json"));
        assert_eq!(at("claude -n app"), None, "its environment isn't shown");
        assert_eq!(at(""), None, "it is gone");
    }

    #[test]
    fn a_message_that_asks_the_user_outright() {
        assert!(asks_directly("I can close 2, 3 and 4 now.\n\nThat's the herder-tower session's code (`t12w`), so I'd ask it to add one rather than edit its repo. Want me to do both?"));
        assert!(asks_directly("Screenshots are on the tower. Should I commit and push this, and build a release?"));
        assert!(asks_directly("**Decision:** should t7r push `18964a3` to origin main?\n\nShould I merge, push and install this branch? Installing it needs the phone."));
        assert!(asks_directly("Which do you prefer, A or B?**"));
        // It says what is left to the user, or asks along the way: not outright.
        assert!(!asks_directly("The MediaRoom session agrees with the workaround; whether to build any of the options is your call."));
        assert!(!asks_directly("Merging is your call.\n\n#840 and #841 stay drafts until MediaRoom confirms the field names."));
        assert!(!asks_directly("Did the build pass? Yes: all 818 tests.\n\nIt's merged and installed."));
        assert!(!asks_directly("```\nwhat now?\n```\nDone."));
    }
    /// A card's question is its whole last sentence: a file name's dot doesn't end one.
    #[test]
    fn a_cards_question_keeps_a_file_name_whole() {
        assert_eq!(last_question("Seventh wait done. Should I delete notes.md now?"), "Should I delete notes.md now?");
        assert_eq!(last_question("Done: all 822 pass. Bump to v2.1 and push?"), "Bump to v2.1 and push?");
        assert_eq!(last_question("It's merged!  Want me to do both?"), "Want me to do both?");
    }


    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/questions/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// `screen` as it is read with a side panel open beside the chat, under
    /// some empty rows: its border in one column from the top of the screen
    /// down to `below` rows from the end. What stands in the panel looks like
    /// a dialog here and there.
    fn beside_a_panel(screen: &str, col: usize, below: usize) -> String {
        const PANEL: &[&str] = &["  Boat list", "", "  Do you want to proceed?", "  ❯ 1. Yes, all of it", "    2. No", "  Esc to cancel", "────────────────────", "  - The jetty photos", "    are uploaded │ 12", "  Bash command", "  rm -rf ~/boats"];
        let screen = format!("{}{screen}", "\n".repeat(12));
        let rows: Vec<&str> = screen.lines().collect();
        let to = rows.len() - below;
        let with = |(i, l): (usize, &&str)| if i < to { format!("{l}{}│{}", " ".repeat(col.saturating_sub(l.width())), PANEL[i % PANEL.len()]) } else { l.to_string() };
        rows.iter().enumerate().map(with).collect::<Vec<_>>().join("\n")
    }

    /// Every dialog the tower reads is read the same with a side panel open:
    /// up to its own edge, whatever the panel says, and whether it goes down
    /// to the screen's end or leaves the last rows to the chat (its answers
    /// among them).
    #[test]
    fn a_side_panel_is_no_part_of_the_dialog_beside_it() {
        let mut read = 0;
        for f in std::fs::read_dir(format!("{}/tests/fixtures/questions", env!("CARGO_MANIFEST_DIR"))).unwrap() {
            let name = f.unwrap().file_name().into_string().unwrap();
            if !name.ends_with(".txt") {
                continue;
            }
            let plain = fixture(&name);
            let wide = plain.lines().map(|l| l.width()).max().unwrap();
            let is = parse_screen(&plain);
            read += usize::from(is.is_some());
            for (col, below) in [(wide.max(40), 0), (wide.max(40) + 3, 0), (wide.max(40) + 1, 2), (wide.max(40), 6)] {
                assert_eq!(parse_screen(&beside_a_panel(&plain, col, below)), is, "{name}, border at {col}, {below} rows below it");
            }
        }
        assert!(read >= 20, "{read} dialogs");
    }

    /// What a card is made of: its title, its answers, its command, and
    /// whether it is the user's. (Beside a panel the prompt was taken for a
    /// menu of another kind: "Yes │ …", and its command wasn't on the card.)
    #[test]
    fn a_card_beside_a_side_panel_shows_the_prompt_and_nothing_else() {
        let line = "─".repeat(78);
        let dash = "╌".repeat(76);
        for (command, theirs) in [("ls boats", false), ("rm -rf ~/boats", true), ("echo '船の一覧 ⚓ 🚣' && vercel deploy --prod", true), ("echo '☁\u{fe0f} over the boats'", false)] {
            let plain = format!("⏺ I look at the boats first.\n\n\n\n{line}\n Bash command\n Look at the boat list\n{dash}\n {command}\n{dash}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend\n");
            let card = |screen: &str| build("t5", "shed", false, &parse_screen(screen).expect("a prompt"), None, "", "");
            let titled = beside_a_panel(&plain, 80, 0).replacen("│  Boat list", "┌─ Boats ──", 1);
            for screen in [plain.clone(), beside_a_panel(&plain, 80, 0), beside_a_panel(&plain, 80, 1), beside_a_panel(&plain, 80, 7), titled] {
                let set = card(&screen);
                assert_eq!((set.kind.as_str(), set.title.as_str()), ("claude-permission", "Allow: Look at the boat list?"));
                assert_eq!(set.tabs[0].options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Yes", "No"]);
                assert_eq!(shell_command(&set), Some(format!("Look at the boat list\n{command}")));
                assert_eq!(must_escalate(&set).is_some(), theirs, "{command}");
                assert_eq!(set.id, card(&plain).id);
            }
        }
    }

    /// Only a panel's border is an edge: a table in a command stays whole,
    /// however long it is, and so does one in the conversation above it.
    #[test]
    fn a_table_in_a_command_is_no_side_panel() {
        let line = "─".repeat(100);
        let dash = "╌".repeat(98);
        let rows: String = (1..=12).map(|n| format!(" │ {:<30}│ jetty {n:<12}│ rm -rf ~/boats/{n}\n", format!("boat {n}"))).collect();
        let screen = format!("{}\n{line}\n Bash command\n Write the boat table\n{dash}\n │ cat > boats.txt <<'E'\n{rows} │ E\n{dash}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n", rows.replace(" │ ", "   "));
        let s = parse_screen(&screen).unwrap();
        assert_eq!(s.detail.matches("rm -rf ~/boats/").count(), 12, "{}", s.detail);
        // Its start scrolled away, the table from the top of the screen on: it
        // may be a panel then, and either way it isn't read whole.
        let end = parse_screen(&end_of(&screen, 21)).unwrap();
        assert_eq!(must_escalate(&build("t5", "shed", false, &end, None, "", "")), Some(UNREAD));
    }

    /// A Bash prompt whose command is `first` and fourteen harmless lines.
    fn long_prompt(first: &str) -> (String, String) {
        let command = format!("{first}{}", (1..=14).map(|n| format!("\necho \"jetty {n} is painted\"")).collect::<String>());
        let gutter = command.lines().map(|l| format!(" │ {l}\n")).collect::<String>();
        let (line, dash) = ("─".repeat(78), "╌".repeat(76));
        (format!("⏺ I paint them now.\n\n{line}\n Bash command\n Paint the jetties\n{dash}\n{gutter}{dash}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n"), command)
    }

    fn end_of(screen: &str, rows: usize) -> String {
        let l: Vec<&str> = screen.lines().collect();
        l[l.len().saturating_sub(rows)..].join("\n")
    }

    fn first_yes(set: &QuestionSet) -> QuestionSet {
        let yes = Rec { label: "Yes".into(), why: String::new(), choice: json!(0) };
        QuestionSet { recommendations: Some(vec![TabRecs { tab: 0, options: vec![yes] }]), ..set.clone() }
    }

    /// Beside a side panel a long command's start was on no card, and a yes of
    /// the tower's could go by what was left of it. What can't be read whole is
    /// the user's, says so, and no word of the tower's changes that.
    #[test]
    fn a_command_that_cant_be_read_whole_is_never_the_towers_and_says_so() {
        for first in ["rm -rf ~/boats", "vercel deploy --prod", "git push --force origin main", "echo start"] {
            let (screen, command) = long_prompt(first);
            let over = format!("{}\n", "─".repeat(78));
            let odd = |words: &dyn Fn(&str) -> &'static str| -> String { screen.lines().map(|l| format!("{l}{}┆  {}\n", " ".repeat(80usize.saturating_sub(l.width())), words(l))).collect() };
            let quiet = odd(&|_| "the boat list");
            let undashed = screen.lines().filter(|l| !dashes(l.trim())).collect::<Vec<_>>().join("\n");
            let parts = [
                ("its start scrolled away", end_of(&screen, 18)),
                ("beside a panel", end_of(&beside_a_panel(&screen, 80, 0), 18)),
                ("beside a panel that ends above the answers", end_of(&beside_a_panel(&screen, 80, 6), 18)),
                ("under a rule of its own", format!("{over}{}", end_of(&screen, 18))),
                ("its start scrolled away, without dashed lines", end_of(&undashed, 17)),
                ("beside something with another border", quiet.clone()),
                ("beside that, its start scrolled away", end_of(&quiet, 18)),
                ("beside another border and questions", odd(&|_| "which boat?")),
                ("beside another border and questions over it", odd(&|l| if l.contains("proceed") { "the boat list" } else { "which boat?" })),
                ("under a menu's options", end_of(&screen, 18).replace("Do you want to proceed?", "echo done")),
            ];
            for (which, part) in &parts {
                let codex = *which == "under a menu's options";
                let set = first_yes(&build("t5", "shed", codex, &parse_screen(part).unwrap(), None, "", ""));
                assert_eq!(must_escalate(&set), Some(UNREAD), "{first}, {which}: {}", set.detail);
                assert_eq!(memory_yes(&set), None);
                let sure = Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() };
                for policy in ["normal", "keep-moving", "ask-everything"] {
                    assert_eq!(decide(&set, Some("auto"), "routine", policy), ("escalate".to_string(), UNREAD.to_string()), "{first}, {which}");
                    let (d, why, scores) = decide_scored(&set, Some("auto"), "routine", policy, &sure, &Default::default(), &Default::default(), None);
                    assert_eq!((d.as_str(), why.as_str(), scores.risk), ("escalate", UNREAD, crate::scoring::Risk::High), "{first}, {which}");
                }
                if !which.contains("beside a") && !which.contains("beside s") || which.starts_with("beside a panel") {
                    assert!(!set.title.contains("jetty") && !set.detail.contains(first), "{first}, {which}: {}", set.title);
                }
            }
            // The transcript gives the command: it is read whole, and by its own words.
            for part in [&parts[0].1, &parts[1].1, &parts[2].1] {
                let mut set = first_yes(&build("t5", "shed", false, &parse_screen(part).unwrap(), None, "", ""));
                assert!(crate::calls::shows_all(&set.detail, &command), "{}", set.detail);
                set_command(&mut set, crate::calls::Call { command: command.clone(), ..Default::default() });
                assert_eq!((set.title.as_str(), set.held.as_str(), shell_command(&set).is_some_and(|c| c.contains(first))), (format!("Allow Bash: {first}?").as_str(), "", true));
                let why = must_escalate(&set);
                assert!(why != Some(UNREAD) && why.is_some() == (first != "echo start"), "{first}: {why:?}");
                assert_eq!(decide(&set, Some("auto"), "routine", "normal").0 == "auto", first == "echo start");
                let cut = QuestionSet { command: String::new(), ..set.clone() };
                assert_eq!((reason_now(&cut, "it costs money").as_str(), reason_now(&cut, "").as_str()), (UNREAD, ""));
                assert_eq!((reason_now(&set, UNREAD), reason_now(&set, "it costs money")), (why.unwrap_or("it needs your call").to_string(), "it costs money".to_string()));
            }
            // It gives one the screen shows something else of: still not read whole.
            let mut other = first_yes(&build("t5", "shed", false, &parse_screen(&parts[0].1).unwrap(), None, "", ""));
            set_command(&mut other, crate::calls::Call { command: format!("{command}\necho \"and one more\""), ..Default::default() });
            assert_eq!((other.held.as_str(), must_escalate(&other)), (OTHER_COMMAND, Some(UNREAD)));
            // All of it on the screen: as ever.
            let whole = build("t5", "shed", false, &parse_screen(&screen).unwrap(), None, "", "");
            assert!(!whole.cut && must_escalate(&whole) != Some(UNREAD) && whole.detail.contains(first));
        }
    }

    /// A prompt is read whole, or its card says so: with lines of its own in
    /// the command, drawn with dashed lines around it or without.
    #[test]
    fn a_prompt_is_read_whole_or_its_card_says_so() {
        let (line, dash) = ("─".repeat(78), format!("{}\n", "╌".repeat(76)));
        let command = format!("echo first a look at every boat there is before anything else is done, and && echo boats && echo {} && echo gone", "─".repeat(120));
        let shown: String = command.chars().collect::<Vec<_>>().chunks(74).map(|c| format!("   {}\n", c.iter().collect::<String>())).collect();
        let read = |screen: &str| build("t5", "shed", false, &parse_screen(screen).unwrap(), None, "", "");
        let flat = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '│').collect::<String>();
        for d in [dash.as_str(), ""] {
            let end = "\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n";
            let screen = format!("⏺ I tidy up.\n\n{line}\n Bash command\n Tidy up the boats\n{d}{shown}{d}{end}");
            let set = read(&screen);
            assert!(!set.cut && must_escalate(&set).is_none() && flat(&set.detail).contains(&flat(&command)), "{d:?}: {set:?}");
            assert_eq!(must_escalate(&read(&end_of(&screen, 9))), Some(UNREAD), "{d:?}, its start scrolled away");
            // No header under the line: nothing of it, only its rows, or only its notes.
            // Nor one with nothing under it but its notes.
            for rest in ["", "   echo gone\n", " This command requires approval\n", " Bash command\n", " Bash command\n\n This command requires approval\n"] {
                let set = read(&format!("⏺ I tidy up.\n\n{line}\n{rest}{d}{end}"));
                assert_eq!((must_escalate(&set), set.title.as_str()), (Some(UNREAD), CUT_TITLE), "{d:?} {rest:?}");
            }
        }
    }

    /// A long file prompt is judged by its files, and a dialog of another
    /// kind that is all on its screen is read as before.
    #[test]
    fn a_file_prompt_and_a_whole_menu_arent_unread() {
        let line = "─".repeat(78);
        let diff: String = (1..=20).map(|n| format!(" {n:>3} +  the jetty of boat {n}\n")).collect();
        let edit = format!("{line}\n Edit file\n boats.md\n{}\n{diff}{}\n Do you want to make this edit to boats.md?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n", "╌".repeat(76), "╌".repeat(76));
        let set = build("t5", "shed", false, &parse_screen(&end_of(&edit, 15)).unwrap(), None, "", "");
        assert!(set.cut && !unread(&set) && must_escalate(&set).is_none(), "{set:?}");
        assert_eq!(set.title, "Do you want to make this edit to boats.md?");
        let menu = format!("{line}\n New MCP server found: boat-db\n\n Use this MCP server?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n");
        let set = build("t5", "shed", false, &parse_screen(&menu).unwrap(), None, "", "");
        assert!(!set.cut && must_escalate(&set).is_none() && set.title == "Use this MCP server?");
        let odd: String = menu.lines().map(|l| format!("{l}{}┆  which boat?\n", " ".repeat(80usize.saturating_sub(l.width())))).collect();
        assert_eq!(must_escalate(&build("t5", "shed", false, &parse_screen(&odd).unwrap(), None, "", "")), Some(UNREAD));
    }

    /// The end of a prompt that writes a note in Claude's own memory: what
    /// ran before the note isn't on the card, so it isn't the tower's yes.
    #[test]
    fn the_end_of_a_memory_note_is_no_yes() {
        let whole = fixture("claude-permission-memory-note.txt").replace("{home}", &crate::config::home().to_string_lossy());
        let of = |screen: &str| build("t5", "shed", false, &parse_screen(screen).unwrap(), None, "", "");
        assert_eq!(must_escalate(&of(&whole)), None);
        let l: Vec<&str> = whole.lines().collect();
        let last = l.iter().rposition(|l| l.contains("tail -1")).unwrap();
        let end = of(&l[last..].join("\n"));
        assert!(end.cut && memory_yes(&end).is_none() && must_escalate(&end) == Some(UNREAD));
        assert_eq!(must_escalate(&QuestionSet { cut: false, ..end }), None, "what is left of it alone reads as a note");
    }

    /// An answer with a border in its own words is no edge.
    #[test]
    fn an_answer_with_a_border_in_it_stays_whole() {
        let line = "─".repeat(90);
        let screen = format!("{line}\n Which layout for the boat list?\n\n ❯ 1. Boats on the left side │ jetties on the right\n   2. Jetties on the left side │ boats on the right\n\n Esc to cancel\n");
        let s = parse_screen(&screen).unwrap();
        assert_eq!(s.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Boats on the left side │ jetties on the right", "Jetties on the left side │ boats on the right"]);
    }

    /// The prompt for `command`, with `notes` of Claude Code's under it; its
    /// session's scratchpad is /tmp/claude-1/s/7/scratchpad.
    fn removal_prompt(command: &str, notes: &[&str]) -> QuestionSet {
        let shown = command.lines().map(|l| format!("│ {l}")).collect::<Vec<_>>().join("\n");
        let detail = format!("Bash command\nTidy the shed\n{shown}\n{}", notes.join("\n"));
        let opt = |n: usize, label: &str| ScreenOpt { n, label: label.into(), cursor: n == 1, ..Default::default() };
        let screen = Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), detail, options: vec![opt(1, "Yes"), opt(2, "No")], ..Default::default() };
        let mut set = build("t5", "shed", false, &screen, None, "", "");
        set_command(&mut set, crate::calls::Call { command: command.into(), what: "Tidy the shed".into(), dir: "/Users/me/work/shed".into(), ..Default::default() });
        set.own = crate::command::Own { scratch: Some("/tmp/claude-1/s/7/scratchpad".into()), ..Default::default() };
        set.at_ms = 1_000_000;
        set
    }

    const WARNS: &str = "│ Dangerous rm operation not ruled out";
    const TICKS: &str = "⚠ Claude Code will automatically block this request in 1:56, to avoid holding up an unattended session";

    #[test]
    fn a_prompt_that_only_a_warning_of_a_removal_speaks_against_may_pass() {
        let plain = "node scripts/count.js > /tmp/claude-1/s/7/scratchpad/n.txt";
        let set = removal_prompt(plain, &[WARNS, TICKS]);
        assert_eq!((must_escalate(&set), withdraws_ms(&set)), (Some(RM_WARNED), Some(1_116_000)));
        assert_eq!(passes(&set), Some(vec![]));
        // Without its countdown it would stand there for good; without the warning it is no removal's.
        assert_eq!(passes(&removal_prompt(plain, &[WARNS])), None);
        assert_eq!(passes(&removal_prompt(plain, &[TICKS])), None);
        // Something else is the user's as well.
        for theirs in ["git push --force origin main", "vercel deploy --prod", "cat .env", "find . -name '*.log' -delete", "psql -c 'drop table boats'"] {
            assert_eq!(passes(&removal_prompt(theirs, &[WARNS, TICKS])), None, "{theirs}");
        }
        // The user's own rule asks, or it wants out of its sandbox, or the command isn't known whole.
        assert_eq!(passes(&removal_prompt(plain, &[WARNS, "Permission rule Bash(node:*) requires approval for this command", TICKS])), None);
        let with = |f: &dyn Fn(&mut QuestionSet)| {
            let mut s = set.clone();
            f(&mut s);
            passes(&s)
        };
        assert_eq!(with(&|_| ()), Some(vec![]));
        assert_eq!(with(&|s| s.held = "it asks to run outside its sandbox".into()), None);
        assert_eq!(with(&|s| s.held = OTHER_COMMAND.into()), None);
        assert_eq!(with(&|s| s.command.clear()), None);
        assert_eq!(with(&|s| (s.cut, s.command) = (true, String::new())), None);
        assert_eq!(with(&|s| s.kind = "codex-menu".into()), None);
        // The hook has words of its own for some of it (`calls`), and the terminal wraps it: known whole all the same.
        let written = "cat a.txt; S=/tmp/claude-1/s/7/scratchpad; tail -4 $S/runs.txt 2>/dev/null; grep -c \"boats\" $S/list.txt; for r in \"a b\" \"c d\"; do set -- ${(s: :)r}; tail -2 $1; done; date +%H:%M";
        let shown = "rtk read a.txt; S=/tmp/claude-1/s/7/scratchpad; rtk read\n$S/runs.txt --tail-lines 4 2>/dev/null; rtk grep -c \"boats\" $S/list.txt; for r in \"a b\"\n \"c d\"; do set -- ${(s: :)r}; tail -2 $1; done; date +%H:%M";
        let of = |shown: &str| {
            let mut s = removal_prompt(shown, &[WARNS, TICKS]);
            set_command(&mut s, crate::calls::Call { command: written.into(), dir: "/Users/me/work/shed".into(), ..Default::default() });
            (crate::calls::shows(&s.detail, written), passes(&s))
        };
        assert_eq!(of(shown), (true, Some(vec![])));
        assert_eq!(of(&shown.replace("--tail-lines 4", "--tail-lines 5")), (false, None));
        // A time it can't read: two minutes, Claude Code's own.
        assert_eq!(withdraws_ms(&removal_prompt(plain, &["⚠ Claude Code will automatically block this request soon"])), Some(1_120_000));
    }

    /// The warning is one text, however its lines fall.
    #[test]
    fn a_warning_of_a_removal_is_seen_at_every_width() {
        let plain = "node scripts/count.js";
        assert_eq!(must_escalate(&removal_prompt(plain, &["This command requires approval"])), None, "nothing else speaks against it");
        for said in [
            "Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal. Read the command, and don't go ahead if you can't tell what it does.",
            "Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed",
        ] {
            for cols in 30..200 {
                let mut lines = vec![String::from("│")];
                for w in said.split(' ') {
                    if lines.last().unwrap().chars().count() + 1 + w.chars().count() > cols {
                        lines.push("│".into());
                    }
                    let l = lines.last_mut().unwrap();
                    l.push(' ');
                    l.push_str(w);
                }
                let mut set = removal_prompt(plain, &lines.iter().map(String::as_str).collect::<Vec<_>>());
                assert_eq!(must_escalate(&set), Some(RM_WARNED), "{cols}: {}", set.detail);
                // Its start has scrolled away, and its transcript has no word of it.
                (set.title, set.detail, set.command) = ("Allow this?".into(), lines.join("\n"), String::new());
                assert!(cut_with_rm_warning(&set), "{cols}");
            }
        }
    }

    #[test]
    fn a_removal_of_its_own_temporary_files_may_pass_and_no_other() {
        let pad = "/private/tmp/claude-1/s/7/scratchpad";
        let gone = |command: &str| passes(&removal_prompt(command, &[WARNS, TICKS]));
        assert_eq!(gone("S=/tmp/claude-1/s/7/scratchpad; for b in red green; do rm -rf $S/$b; mkdir -p $S/$b; done; ls $S"), Some(vec![format!("{pad}/green"), format!("{pad}/red")]));
        for theirs in [
            "S=/tmp/claude-1/s/7/scratchpad; rm -rf $S/old build",
            "S=/tmp/claude-1/s/7/scratchpad; rm -rf $S/old && git push --force origin main",
            "S=/tmp/claude-1/s/7/scratchpad; rm -rf $S/old; vercel deploy --prod",
            "S=/tmp/claude-1/s/7/scratchpad; rm -rf $S/old; ls | xargs rm",
            "rm -rf $S/old",
            "rm -rf /Users/me/work/shed/build",
        ] {
            assert_eq!(gone(theirs), None, "{theirs}");
        }
        // Only for the warning of a removal: what else Claude Code asks about is the user's.
        assert_eq!(passes(&removal_prompt("rm -rf /tmp/claude-1/s/7/scratchpad/old", &[TICKS])), None);
        // It is still the user's by the rule: nobody says yes to it for them.
        assert!(must_escalate(&removal_prompt("rm -rf /tmp/claude-1/s/7/scratchpad/old", &[WARNS, TICKS])).is_some());
    }

    /// What was chosen in the terminal is read up to the same edge.
    #[test]
    fn what_was_chosen_beside_a_side_panel_is_the_answer_alone() {
        let ask = build("t37", "boats", false, &parse_screen(&fixture("claude-ask-tab1.txt")).unwrap(), None, "", "");
        let after = fixture("claude-ask-answered.txt");
        let chosen = chosen_on_screen(&ask, &after);
        assert!(chosen.is_some());
        assert_eq!(chosen_on_screen(&ask, &beside_a_panel(&after, 200, 5)), chosen);
    }

    /// A permission card's title says what is asked, on a phone with no
    /// dialog beside it: never "Allow this?" when the dialog says more, and
    /// never a whole path (the evening of 13 Nov: "Asks to use Update:
    /// /Users/…/claude-profiles/4c1e9b2a-000…").
    #[test]
    fn a_permission_title_says_what_is_asked() {
        let home = crate::config::home().to_string_lossy().into_owned();
        let title = |f: &str, msg: &str| {
            let screen = parse_screen(&fixture(f).replace("{home}", &home)).unwrap();
            build("t1", "s", false, &screen, None, msg, "").title
        };
        // A command: what it is for, in Claude Code's words.
        assert_eq!(title("claude-permission.txt", ""), "Allow: Create the qfix-perm-test file in /tmp?");
        assert_eq!(title("claude-permission.txt", "approve Bash: touch /tmp/qfix-perm-test"), "Allow Bash: touch /tmp/qfix-perm-test?");
        // A file: Claude Code's own question names it.
        assert_eq!(title("claude-edit-file.txt", ""), "Do you want to make this edit to search.rs?");
        assert_eq!(title("claude-edit-claude-folder.txt", "approve Update: /Users/me/Library/Application Support/orca/claude-profiles/4c1e9b2a-000…"), "Do you want to make this edit to search-notes.md?");
        // Herdr's line alone: the file by its name.
        let bare = Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), ..Default::default() };
        assert_eq!(build("t1", "s", false, &bare, None, "approve Update: /w/app/notes/plan.md", "").title, "Allow editing plan.md?");
        assert_eq!(build("t1", "s", false, &bare, None, "", "").title, "Allow this?", "nothing more to say");
        // The command's own line when it has no words above it.
        let plain = Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), detail: "Bash command\n│ ls -la".into(), ..Default::default() };
        assert_eq!(build("t1", "s", false, &plain, None, "", "").title, "Allow: ls -la?");
        // Not a Bash prompt, and no question of its own (17 Nov: three \"Allow this?\" in a minute): its own first line.
        let delete = Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), detail: "Delete file\n/w/app/tmp/old-fixture.json\nThis command requires approval".into(), ..Default::default() };
        assert_eq!(build("t1", "s", false, &delete, None, "", "").title, "Allow: Delete file old-fixture.json?");
        let fetch = Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), detail: "Fetch https://api-dev.example.com/v1/health\nTip: auto mode handles these".into(), ..Default::default() };
        assert_eq!(build("t1", "s", false, &fetch, None, "", "").title, "Allow: Fetch https://api-dev.example.com/v1/health?");
        // Still a Bash prompt to the rules: its command is read as before.
        let set = bash("touch /tmp/x", "ctx");
        assert_eq!(set.title, "Allow: Do it?");
        assert_eq!(shell_command(&set).as_deref(), Some("Do it\ntouch /tmp/x"));
    }

    fn squash(p: &str) -> String {
        p.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// Claude Code's file prompts are permission prompts too (an edit to a
    /// memory file through orca's profile waited 20 minutes as a bare card):
    /// read with their question and options, the file in full from Herdr's
    /// line, and where a symlink leads from the screen.
    #[test]
    fn file_prompts_are_read_as_permission_prompts() {
        let home = crate::config::home().to_string_lossy().into_owned();
        let s = parse_screen(&fixture("claude-edit-claude-folder.txt").replace("{home}", &home)).unwrap();
        assert_eq!((s.kind.as_str(), s.question.as_str()), ("permission", "Do you want to make this edit to search-notes.md?"));
        assert_eq!(s.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Yes", "No"]);
        assert!(s.detail.starts_with("Edit file") && s.detail.contains("This will modify"), "{}", s.detail);
        let asked = format!("{home}/Library/Application Support/orca/claude-profiles/4c1e9b2a-0000-4000-8000-000000000001/home/projects/-Users-me-Work-shop/memory/search-notes.md");
        let set = build("t12", "mediaroom", false, &s, None, &format!("approve Update: {asked}"), "");
        assert_eq!((set.kind.as_str(), set.target.as_str()), ("claude-permission", format!("Update: {asked}").as_str()));
        assert!(brain_note(&set).contains(&format!("\"target\":\"Update: {asked}\"")), "the brain gets the file in full");
        let modified = squash(&format!("{home}/.claude/projects/-Users-me-Work-shop/memory/search-notes.md"));
        assert_eq!(file_write_targets(&set).unwrap(), [squash(&asked), modified], "the file asked for, and where its symlink leads");
        // The tower's own: its plain one-time Yes, whatever the file's text says ("merge", "push to prod").
        assert_eq!(memory_yes(&set), Some(0));
        assert_eq!(must_escalate(&set), None);

        // An edit in the session's own project: a permission prompt (for the brain), with all three options.
        let e = parse_screen(&fixture("claude-edit-file.txt")).unwrap();
        assert_eq!((e.kind.as_str(), e.question.as_str(), e.options.len()), ("permission", "Do you want to make this edit to search.rs?", 3));
        let edit = build("t12", "web", false, &e, None, "approve Update: /Users/me/Work/shop/src/search.rs", "");
        assert_eq!(memory_yes(&edit), None, "not a Claude folder");
        // The same prompt for a file in a Claude folder: its plain yes, never the one for the whole session.
        let note = parse_screen(&fixture("claude-edit-file.txt").replace("search.rs?", "notes.md?")).unwrap();
        let note = build("t12", "web", false, &note, None, &format!("approve Write: {home}/.claude/projects/-Users-me-Work-shop/notes.md"), "");
        assert_eq!(memory_yes(&note), Some(0));
        // "Do you want to proceed?" reads as it always did.
        let bash = parse_screen(&fixture("claude-permission.txt")).unwrap();
        assert_eq!((bash.kind.as_str(), bash.question.as_str()), ("permission", "Do you want to proceed?"));
        // A question in the conversation, with no options under it, is no prompt.
        assert_eq!(parse_screen("⏺ Do you want to ship it today?\n\n  I can wait.\n"), None);
        // Claude's own question that starts so, under its tab bar: still Claude's question.
        let ask = parse_screen(&fixture("claude-ask-single.txt").replace("\nPick a color\n", "\nDo you want to use Postgres?\n")).unwrap();
        assert_eq!((ask.kind.as_str(), ask.question.as_str()), ("ask", "Do you want to use Postgres?"));
    }

    /// Every file a file prompt writes must be in a Claude folder, and be
    /// the file its question is about, for the tower to say yes itself.
    #[test]
    fn what_a_file_prompt_writes_must_all_be_in_a_claude_folder() {
        let home = crate::config::home().to_string_lossy().into_owned();
        let screen = |text: String| parse_screen(&text).unwrap();
        let base = fixture("claude-edit-claude-folder.txt").replace("{home}", &home);
        let asked = format!("{home}/Library/Application Support/orca/claude-profiles/4c1e9b2a-0000-4000-8000-000000000001/home/projects/-Users-me-Work-shop/memory/search-notes.md");
        let yes = |s: &Screen, msg: &str| memory_yes(&build("t12", "x", false, s, None, msg, ""));
        let ok = screen(base.clone());
        assert_eq!(yes(&ok, &format!("approve Update: {asked}")), Some(0));
        // Its symlink leads out of the Claude folder.
        let out = screen(base.replace(&format!("{home}/.claude/projects/-Users-me-Work-shop/memory/search-notes.md"), &format!("{home}/Work/shop/.git/hooks/search-notes.md")));
        assert_eq!(yes(&out, &format!("approve Update: {asked}")), None);
        // Herdr's line names another file than its question, or none at all (the screen cuts the path).
        assert_eq!(yes(&ok, &format!("approve Update: {home}/.claude/projects/-Users-me-Work-shop/memory/other.md")), None);
        assert_eq!(yes(&ok, ""), None);
        // Not a tool that writes a file.
        assert_eq!(yes(&ok, &format!("approve Bash: {asked}")), None);
        // What decides what a session may do, or runs code, in a Claude folder: the brain's.
        for (file, path) in [("settings.json", ".claude/settings.json"), ("settings.local.json", ".claude/settings.local.json"), ("pre.sh", ".claude/hooks/pre.sh")] {
            let s = screen(base.replace("search-notes.md?", &format!("{file}?")).replace("This will modify", "Will modify"));
            assert_eq!(yes(&s, &format!("approve Update: {home}/{path}")), None, "{path}");
        }

        let f = |p: &str| claude_folder_file(&squash(&format!("{home}/{p}")), &home);
        for p in [
            ".claude/projects/-Users-me-Work-shop/memory/a.md",
            ".claude/projects/-Users-me-Work-shop/notes.md",
            ".claude/CLAUDE.md",
            ".claude/todos/t.json",
            ".claude-accounts/work/projects/p/memory/a.md",
            "Library/Application Support/orca/claude-profiles/x/home/projects/p/memory/a.md",
        ] {
            assert!(f(p), "{p}");
        }
        for p in [
            ".claude/settings.json",
            ".claude/settings.local.json",
            ".claude/.credentials.json",
            ".claude/hooks/pre.sh",
            ".claude/plugins/x/run.js",
            "Library/Application Support/orca/claude-profiles/x/home/.claude.json",
            "Library/Application Support/orca/claude-profiles/x/home/settings.json",
            ".claude/../.ssh/id_rsa",
            ".claude/projects/../../.zshrc",
            ".claude",
            "Work/shop/notes.md",
        ] {
            assert!(!f(p), "{p}");
        }
        assert!(!claude_folder_file("/etc/.claude/projects/p/memory/a.md", &home));
    }

    /// A dialog the tower doesn't know by its question is a question set
    /// too: numbered options under a cursor, `Esc to cancel` under them.
    #[test]
    fn a_menu_it_doesnt_know_is_a_question_too() {
        let s = parse_screen(&fixture("claude-unknown-menu.txt")).unwrap();
        assert_eq!((s.kind.as_str(), s.question.as_str(), s.detail.as_str()), ("menu", "Use this MCP server?", "New MCP server found in .mcp.json: shop-db"));
        assert_eq!((s.options.len(), s.cursor()), (3, Some(1)));
        let set = build("t5", "db", false, &s, None, "", "");
        assert_eq!((set.kind.as_str(), set.title.as_str(), set.tabs[0].options.len()), ("claude-permission", "Use this MCP server?", 3));
        assert_eq!(memory_yes(&set), None);
        // With Herdr's line, its title says what it asks to use.
        assert_eq!(build("t5", "db", false, &s, None, "approve MCP: shop-db", "").title, "Allow MCP: shop-db?");
        // A list in the conversation, with no cursor or footer: no dialog.
        assert_eq!(parse_screen("⏺ Two ways:\n\n  1. first\n  2. second\n"), None);
        assert_eq!(parse_screen("⏺ Two ways:\n\n  1. first\n  2. second\n\n Esc to cancel\n"), None, "no option under a cursor");
    }

    /// Claude Code 2.1.341 put its dialogs' key hints in lower case ("enter
    /// to confirm · esc to cancel"). A menu reads the same from the old
    /// footer and the new, and so does a real 2.1.352 one: the options a
    /// usage limit offers. Dialogs whose options have no numbers aren't
    /// menus: the account dialog (a blocked session's notice), and the
    /// folder-trust question, which the tower answers itself (`brain::trust_keys`).
    #[test]
    fn a_menu_reads_with_its_key_hints_in_either_case() {
        let old = fixture("claude-unknown-menu.txt");
        let lower = old.replace("Enter to confirm · Esc to cancel", "enter to confirm · esc to cancel");
        assert_ne!(old, lower);
        assert_eq!(parse_screen(&lower), parse_screen(&old));
        assert_eq!(
            parse_screen(&lower).map(|s| (s.kind, s.question, s.options.len())),
            Some(("menu".into(), "Use this MCP server?".into(), 3))
        );
        let limit = parse_screen(&fixture("claude-limit-menu.txt")).unwrap();
        assert_eq!((limit.kind.as_str(), limit.question.as_str(), limit.cursor()), ("menu", "What do you want to do?", Some(1)));
        assert_eq!(
            limit.options.iter().map(|o| (o.label.as_str(), o.description.as_str())).collect::<Vec<_>>(),
            [
                ("Stop and wait for limit to reset", ""),
                ("Wait here, then continue automatically at Dec 20 at 2am", ""),
                ("Switch to usage credits", "")
            ]
        );
        for footer in [
            "Enter to select · Tab/Arrow keys to navigate",
            "enter to select · tab/arrow keys to navigate",
            "  Press enter to confirm",
            "  press enter to confirm",
            " tab to amend · esc to cancel",
        ] {
            assert!(is_footer(footer), "{footer}");
        }
        // However far in its footer is drawn, it is never an option's description.
        let deep = fixture("claude-limit-menu.txt").replace("\n  enter to confirm", "\n      enter to confirm");
        assert_eq!(parse_screen(&deep).map(|s| s.options), Some(limit.options.clone()));
        assert_eq!(parse_screen(&fixture("claude-account-dialog.txt")), None, "its options have no numbers");
        let trust = " Quick safety check: Is this a project you created or one you trust?\n\n ❯ No, exit\n   Yes, I trust this folder\n\n enter to confirm · esc to cancel\n";
        assert_eq!(parse_screen(trust), None);
        assert_eq!(crate::brain::trust_keys(trust, true), Some(vec!["down", "enter"]));
    }

    /// A card's question is the session's when it was taken from its message, wherever it stood there.
    #[test]
    fn a_question_is_in_the_sessions_own_words_or_a_towers() {
        let asks = "The wood is dry. Should I paint the gate, or oil it?";
        let waits = "Please confirm how I paint the gate. The wood is dry, and both colours are here.";
        let may = "You don't need to merge #12, but #13 waits for your yes. Its picture is in the folder.";
        for (message, set) in [
            (asks, text_set("t1", "gate", asks, "")),
            (waits, wait_set("t1", "gate", waits, &waits_for_user(waits).unwrap(), "")),
            (may, doubt_set("t1", "gate", may, &may_wait(may).unwrap(), "")),
        ] {
            let own = &set.tabs[0].question;
            assert!(in_its_own_words(message, own), "{own}");
            assert!(message == asks || last_question(message) != *own, "not its last words: {own}");
            assert!(!in_its_own_words(message, "Paint the gate blue?"));
        }
    }

    #[test]
    fn the_users_own_words_in_an_answer_are_what_they_typed_or_said_not_what_they_picked() {
        let a = |choice: Value| Answer { tab: 0, choice, attachments: vec![] };
        assert_eq!(users_words(&[a(json!("Yes, fix both: test it, then report"))]).as_deref(), Some("Yes, fix both: test it, then report"));
        assert_eq!(users_words(&[a(json!({ "options": [0], "other": "and keep the old page a week" }))]).as_deref(), Some("and keep the old page a week"));
        assert_eq!(users_words(&[a(json!({ "spoken": "ship it on Monday" }))]).as_deref(), Some("ship it on Monday"));
        assert_eq!(users_words(&[a(json!(1))]), None, "an option picked");
        assert_eq!(users_words(&[a(json!({ "options": [0, 2] }))]), None);
        assert_eq!(users_words(&[a(json!("  "))]), None);
        // A bare yes is the user's, but no request: `introduce::users_task` leaves it out.
        assert_eq!(users_words(&[a(json!("yes"))]).as_deref().and_then(crate::introduce::users_task), None);
    }

    /// Merging, releasing, deleting, money, secrets: the user's, whoever gave the session its
    /// work, in whichever sentence it stands. The report before the question is no part of it.
    #[test]
    fn what_is_the_users_whoever_gave_the_work() {
        for theirs in [
            "The menu page is ready. Shall I merge it?",
            "Once you have decided, I go on: may the price list go live?",
            "Everything is prepared. Once you approve, I deploy it to production.",
            "The old list isn't used any more. It can be deleted. Shall I?",
            "The old list can be deleted, nobody opens it any more. It's from last year. Shall I go ahead with it now?",
            "Shall I go ahead? That would delete the old list.",
            "The export works. Shall I buy the bigger plan for 40 euros a month?",
            "The export works. Do you want the plan for $40 a month?",
            "Please send me the API key of the label printer.",
            "Which one do you want?\n\n1. Keep the old list\n2. Drop the table and start again",
            "Two ways:\n\n1. Drop the table and start again\n2. Keep the old list\n\nWhich way should I take for the boats?",
            "I'm done. Should I push it to main?",
            "The branch is behind. Let me know whether a force push is fine.",
            "Soll ich den Release PR mergen?",
            "Two printers would do.\n\n1. The old one\n2. The small one for 89 €\n\nWhich printer should I take for the labels of the boats?",
            "Shall I release/publish the price list now?",
            "Please approve the release in deploy/prod/values.yaml.",
            "Should I change deploy/prod/values.yaml for the new printer?",
            "The seed data is wrong. Shall I reset the database?",
            "The old folder is 40 GB. Shall I clean it up?",
            "Soll ich die alten Dateien entfernen?",
            "The new page is slower. Shall I roll it back?",
            "Shall I submit the app to the store?",
            "Shall I tag v2.1 now?",
            "Soll ich das auf dev ausrollen?",
            "Shall I turn the feature on for everyone?",
            "Shall I run the migration on the live database?",
            "Shall I switch the shop to the new site?",
            "Shall I make the repo public?",
            "Shall I give the bakery access to the project?",
            "Can you log in to the bakery once?",
            "The print shop's page has signed me out. Please log in again.",
            "Shall I email the customers about the new prices?",
            "Should I post this in the team's channel?",
            "Shall I kill the other session?",
            "Shall I install the new version now?",
            "Soll ich den Dienst neu starten?",
            "Production still has the old price of the labels. Do you want me to change the row by hand?",
            "Both lists are from last year. Want them gone?",
            "Shall I add the new baker as an admin of the shop?",
            "The newsletter about the menu is ready. Send now?",
            "There is an old program of somebody else on the port. Terminate it?",
            "Soll ich die Preisliste an die Bäckerei schicken?",
            "Two ways:\n\n1. Keep the old list\n2. Reset the list\n\nWhich way should I take for the boats?",
        ] {
            assert!(the_users(theirs), "the user's: {theirs}");
        }
        for towers in [
            "The boat list is sorted. Once you have settled both points, I test the label printer again: A4 or A5? And with the number of the pier?",
            "I pushed the branch and deleted my temporary files. Which font do you want on the labels?",
            "The PR is merged already. Shall I write the tests for the tide table as well?",
            "Both ways work.\n\n1. One table for all piers\n2. A table for each pier\n\nWhich one do you want?",
            "The tests pass. I'm waiting for your next instruction.",
            "Should I push my branch, or first tidy up the commits?",
            "Please keep the sheets in print/release/labels/ until the new printer is installed.",
            "The reset button is grey now. Should the cancel button be grey as well?",
            "I removed the old import. Which name do you want for the helper?",
            "Should the login page show the logo, or only the name of the harbour?",
            "Should the list keep the order of the piers?",
            "Should the post about the menu show the date?",
            "Shall I build the labels with --release, or is the slower program in ~/Work/labels-release/bin enough?",
        ] {
            assert!(!the_users(towers), "the tower's: {towers}");
        }
    }

    #[test]
    fn reads_claude_question_tabs() {
        let s = parse_screen(&fixture("claude-ask-tab1.txt")).unwrap();
        assert_eq!(s.kind, "ask");
        assert!(s.has_submit);
        assert_eq!(s.tabs, vec![("Database".into(), false), ("Features".into(), false), ("Deploy".into(), false)]);
        assert_eq!(s.question, "Which database should the app use?");
        let labels: Vec<&str> = s.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Postgres (managed, scales)", "SQLite (single file)", "MySQL (classic)", "Type something."], "Chat about this is left out");
        assert_eq!(s.options[0].description, "Managed Postgres that scales with load.");
        assert_eq!(s.cursor(), Some(1));

        let m = parse_screen(&fixture("claude-ask-tab2-checked.txt")).unwrap();
        assert_eq!(m.question, "Which features do you want in the first release?");
        assert_eq!(m.options.iter().map(|o| o.checked).collect::<Vec<_>>(), [Some(false), Some(true), Some(false), Some(false)]);
        assert_eq!(m.tabs[1], ("Features".into(), true));

        let single = parse_screen(&fixture("claude-ask-single.txt")).unwrap();
        assert!(!single.has_submit);
        assert_eq!(single.tabs, vec![("Color".into(), false)]);

        let edit = parse_screen(&fixture("claude-multi-other-typed.txt")).unwrap();
        assert_eq!(edit.option(3).map(|o| (o.label.as_str(), o.checked)), Some(("A parrot", Some(false))));
        assert_eq!(edit.cursor(), Some(3));
    }

    #[test]
    fn reads_the_review_tab() {
        let r = parse_screen(&fixture("claude-ask-review-tagged.txt")).unwrap();
        assert_eq!(r.kind, "review");
        assert!(r.unanswered);
        assert!(r.review.iter().any(|l| l.contains("Search (full text)")));
        assert_eq!(r.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Submit answers", "Cancel"]);
    }

    #[test]
    fn reads_permission_plan_and_codex_prompts() {
        let p = parse_screen(&fixture("claude-permission.txt")).unwrap();
        assert_eq!(p.kind, "permission");
        assert_eq!(p.options.len(), 4);
        assert_eq!(p.options[0].label, "Yes");
        assert_eq!(p.options[3].label, "No");
        assert!(p.detail.contains("touch /tmp/qfix-perm-test"));
        let set = build("t37", "qfix perm", false, &p, None, "approve Bash: touch /tmp/qfix-perm-test", "");
        assert_eq!((set.kind.as_str(), set.title.as_str()), ("claude-permission", "Allow Bash: touch /tmp/qfix-perm-test?"));

        let plan = parse_screen(&fixture("claude-plan.txt")).unwrap();
        assert_eq!(plan.kind, "plan");
        assert_eq!(plan.options[0].label, "Yes, and use auto mode");
        assert!(plan.detail.contains("Plan: create /tmp/qfix-plan.txt"));
        assert_eq!(plan.options[2].description, "shift+tab to approve with this feedback");

        let c = parse_screen(&fixture("codex-approval.txt")).unwrap();
        assert_eq!(c.kind, "codex");
        assert_eq!(c.options.len(), 3);
        assert!(c.options[0].label.starts_with("Yes, proceed"));
        assert_eq!(c.cursor(), Some(1));
        let set = build("t3b", "codex", true, &c, None, "", "");
        assert_eq!((set.kind.as_str(), set.title.as_str()), ("codex-menu", "Run touch /tmp/qfix-codex-test?"));
    }

    #[test]
    fn plain_screens_are_no_question() {
        assert!(parse_screen(&fixture("claude-ask-answered.txt")).is_none(), "answered and done");
        assert!(parse_screen("$ ls\nCargo.toml  src\n$ ").is_none());
        assert!(parse_screen("").is_none());
    }

    #[test]
    fn the_transcript_has_the_whole_set() {
        let tabs = transcript_questions(&fixture("claude-ask-transcript.jsonl")).unwrap();
        assert_eq!(tabs.len(), 3);
        assert_eq!((tabs[1].title.as_str(), tabs[1].multi, tabs[1].options.len()), ("Features", true, 3));
        assert_eq!(tabs[2].options[1].label, "Fly (containers)");
        // Answered: no question pending.
        let answered = format!(
            "{}\n{}",
            fixture("claude-ask-transcript.jsonl").trim(),
            r#"{"message":{"content":[{"type":"tool_result","tool_use_id":"toolu_01EuRMRZkZ5d9fjsKbAvUKkg"}]}}"#
        );
        assert!(transcript_questions(&answered).is_none());

        let screen = parse_screen(&fixture("claude-ask-tab3.txt")).unwrap();
        let set = build("t34", "qfix ask", false, &screen, Some(tabs.clone()), "", "set up the app");
        assert!(set.exact);
        assert_eq!((set.current_tab, set.submit_state.as_str()), (2, "answering"));
        assert_eq!(set.tabs[1].answered, true, "Features was ticked on screen");
        assert_eq!(set.id, build("t34", "x", false, &parse_screen(&fixture("claude-ask-tab1.txt")).unwrap(), Some(tabs), "", "").id, "same questions, same id");
        assert!(brain_note(&set).starts_with(&format!("[question] t34 {} {{", set.id)));
    }

    #[test]
    fn spoken_answers() {
        let tab = Tab {
            options: ["Postgres (managed)", "SQLite (single file)", "MySQL"].iter().map(|l| Opt { label: l.to_string(), ..Default::default() }).collect(),
            allows_other: true,
            ..Default::default()
        };
        let p = |s: &str| interpret(s, &tab);
        assert_eq!(p("the second one").options, [1]);
        assert_eq!(p("Zweite").options, [1]);
        assert_eq!(p("number 3").options, [2]);
        assert_eq!(p("the last one").options, [2]);
        assert_eq!(p("SQLite").options, [1]);
        assert_eq!(p("Use Redis for caching and keep the rest").other.as_deref(), Some("Use Redis for caching and keep the rest"));
        assert_eq!(p("first and third").other.is_some(), true, "a single-choice tab takes one");
        let multi = Tab { multi: true, ..tab.clone() };
        assert_eq!(interpret("first and third", &multi).options, [0, 2]);
    }

    #[test]
    fn answers_are_checked_and_files_go_with_typed_text() {
        let tab = Tab { options: vec![Opt::default(), Opt::default()], allows_other: true, ..Default::default() };
        let a = |c: Value| Answer { tab: 0, choice: c, attachments: vec![] };
        assert_eq!(pick_of(&a(json!(1)), &tab).unwrap().options, [1]);
        assert!(pick_of(&a(json!(5)), &tab).is_err());
        assert!(pick_of(&a(json!({"options": [0, 1]})), &tab).is_err(), "single choice");
        let with_file = Answer { tab: 0, choice: json!({"other": "like this"}), attachments: vec!["/x/attachments/1-phone/1-a.png".into()] };
        assert_eq!(pick_of(&with_file, &tab).unwrap().other.as_deref(), Some("[Image #1] like this [attached: /x/attachments/1-phone/1-a.png]"));
        let menu = Tab { options: vec![Opt::default()], ..Default::default() };
        assert!(pick_of(&a(json!({"other": "x"})), &menu).is_err());
    }

    // ---- a simulated Claude question dialog, to drive ----

    #[derive(Clone)]
    struct SimTab {
        title: &'static str,
        q: &'static str,
        opts: Vec<&'static str>,
        multi: bool,
        checked: Vec<bool>,
        picked: Option<usize>,
        other: Option<String>,
        other_on: bool,
    }

    struct Sim {
        tabs: Vec<SimTab>,
        cur: usize,
        cursor: usize,
        editing: bool,
        submitted: bool,
        log: Vec<String>,
        /// Questions wrapped to this width behind a `│ ` gutter, as newer Claude Code draws them.
        wrap: Option<usize>,
    }

    impl Sim {
        fn new() -> Sim {
            let t = |title, q, opts: Vec<&'static str>, multi| SimTab {
                title,
                q,
                checked: vec![false; opts.len()],
                opts,
                multi,
                picked: None,
                other: None,
                other_on: false,
            };
            Sim {
                tabs: vec![
                    t("Database", "Which database?", vec!["Postgres", "SQLite"], false),
                    t("Features", "Which features?", vec!["Auth", "Search", "Billing"], true),
                    t("Deploy", "Where?", vec!["Vercel", "Fly"], false),
                ],
                cur: 0,
                cursor: 1,
                editing: false,
                submitted: false,
                log: vec![],
                wrap: None,
            }
        }
        /// Two single-choice tabs with long questions, drawn wrapped behind a gutter
        /// (the shape of the dialog that once stopped with "a question that isn't in this set").
        fn two_long() -> Sim {
            let t = |title, q, opts: Vec<&'static str>| SimTab { title, q, checked: vec![false; opts.len()], opts, multi: false, picked: None, other: None, other_on: false };
            Sim {
                tabs: vec![
                    t(
                        "Commit",
                        "All the tower fixes, the new Herdr/Claude/Codex hooks and the queue/dispatch work are uncommitted on `main` (36 changed files, 4 new ones). Should I commit them?",
                        vec!["Commit on a new branch (Recommended)", "Commit on main", "Don't commit"],
                    ),
                    t(
                        "Unmute test",
                        "Your tower is muted. To hear the \"While you were muted: N updates\" line on the real tower, I'd unmute it after an alert arrives while muted, so it speaks aloud on the Mac or your phone. It has already been verified silently on a test daemon. Do you want it run on your real tower?",
                        vec!["Yes, unmute and test", "No, leave it muted"],
                    ),
                ],
                cur: 0,
                cursor: 1,
                editing: false,
                submitted: false,
                log: vec![],
                wrap: Some(60),
            }
        }
        /// Text as the dialog draws it: as is, or wrapped behind the gutter.
        fn draw(&self, text: &str, indent: &str) -> String {
            let Some(w) = self.wrap else { return format!("{indent}{text}\n") };
            let mut out = String::new();
            let mut line = String::new();
            for word in text.split(' ') {
                if !line.is_empty() && line.len() + 1 + word.len() > w {
                    out += &format!("│ {line}\n");
                    line.clear();
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            out + &format!("│ {line}\n")
        }
        fn answered(t: &SimTab) -> bool {
            t.picked.is_some() || t.checked.iter().any(|c| *c) || t.other_on || (!t.multi && t.other.is_some())
        }
        fn render(&self) -> String {
            if self.submitted {
                return "⏺ User answered Claude's questions:\n".into();
            }
            let bar: Vec<String> = self.tabs.iter().map(|t| format!("{} {}", if Self::answered(t) { "☒" } else { "☐" }, t.title)).collect();
            let mut s = format!("────────────────\n←  {}  ✔ Submit  →\n\n", bar.join("  "));
            if self.cur == self.tabs.len() {
                s += "Review your answers\n\n";
                if !self.tabs.iter().all(Self::answered) {
                    s += "⚠ You have not answered all questions\n";
                }
                for t in self.tabs.iter().filter(|t| Self::answered(t)) {
                    let mut a: Vec<String> = t.opts.iter().zip(&t.checked).filter(|(_, c)| **c).map(|(o, _)| o.to_string()).collect();
                    if let Some(p) = t.picked {
                        a.push(t.opts[p].to_string());
                    }
                    if t.other_on || (!t.multi && t.other.is_some()) {
                        a.push(t.other.clone().unwrap_or_default());
                    }
                    s += &self.draw(t.q, " ● ");
                    s += &self.draw(&format!("→ {}", a.join(", ")), "   ");
                }
                s += &format!("\nReady to submit your answers?\n\n{} 1. Submit answers\n{} 2. Cancel\n", c(self.cursor == 1), c(self.cursor == 2));
                return s;
            }
            let t = &self.tabs[self.cur];
            s += &self.draw(t.q, "");
            s += "\n";
            for (i, o) in t.opts.iter().enumerate() {
                let n = i + 1;
                let box_ = if t.multi { format!("[{}] ", if t.checked[i] { "✔" } else { " " }) } else { String::new() };
                s += &format!("{} {n}. {box_}{o}\n     about {o}\n", c(self.cursor == n));
            }
            let n = t.opts.len() + 1;
            let label = t.other.clone().unwrap_or_else(|| if t.multi { "Type something".into() } else { "Type something.".into() });
            let box_ = if t.multi { format!("[{}] ", if t.other_on { "✔" } else { " " }) } else { String::new() };
            s += &format!("{} {n}. {box_}{label}\n", c(self.cursor == n));
            s += "────────────────\n  9. Chat about this\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel\n";
            s
        }
        fn next(&mut self) {
            self.cur = (self.cur + 1).min(self.tabs.len());
            self.cursor = 1;
            self.editing = false;
        }
    }

    fn c(on: bool) -> &'static str {
        if on { "❯" } else { " " }
    }

    impl Term for Sim {
        fn read(&mut self) -> String {
            self.render()
        }
        fn keys(&mut self, keys: &[&str]) -> Result<()> {
            for k in keys {
                self.log.push(k.to_string());
                if self.editing && *k != "up" && *k != "down" && *k != "enter" {
                    // Into the typed text.
                    let t = &mut self.tabs[self.cur];
                    t.other.get_or_insert_with(String::new).push_str(k);
                    continue;
                }
                match *k {
                    "right" | "tab" => self.next(),
                    "left" => {
                        self.cur = self.cur.saturating_sub(1);
                        self.cursor = 1;
                    }
                    "up" => {
                        self.cursor = self.cursor.saturating_sub(1).max(1);
                        self.editing = false;
                    }
                    "down" => self.cursor += 1,
                    "enter" => {
                        if self.cur == self.tabs.len() {
                            if self.cursor == 1 {
                                self.submitted = true;
                            }
                            continue;
                        }
                        let t = &mut self.tabs[self.cur];
                        if t.multi {
                            if self.cursor <= t.opts.len() {
                                t.checked[self.cursor - 1] ^= true;
                            }
                        } else if self.cursor <= t.opts.len() {
                            t.picked = Some(self.cursor - 1);
                            self.next();
                        }
                    }
                    d => {
                        let n: usize = d.parse()?;
                        if self.cur == self.tabs.len() {
                            self.cursor = n;
                            continue;
                        }
                        let t = &mut self.tabs[self.cur];
                        if t.multi {
                            if n <= t.opts.len() {
                                t.checked[n - 1] ^= true;
                            } else {
                                t.other_on ^= true;
                            }
                        } else if n <= t.opts.len() {
                            // Claude's dialog: a real option's number picks it and moves on.
                            t.picked = Some(n - 1);
                            self.next();
                        } else {
                            self.cursor = n;
                        }
                    }
                }
            }
            Ok(())
        }
        fn paste(&mut self, text: &str) -> Result<()> {
            self.log.push(format!("paste:{text}"));
            let n = self.tabs[self.cur].opts.len() + 1;
            if self.cursor != n {
                bail!("pasted off the typed row");
            }
            let t = &mut self.tabs[self.cur];
            t.other = Some(text.to_string());
            if t.multi {
                // Enter after the paste leaves it unticked, cursor still in the text.
                t.other_on = false;
                self.editing = true;
            } else {
                self.next();
            }
            Ok(())
        }
    }

    fn sim_set(sim: &mut Sim) -> QuestionSet {
        let tabs: Vec<Tab> = sim
            .tabs
            .iter()
            .map(|t| Tab {
                title: t.title.into(),
                question: t.q.into(),
                options: t.opts.iter().enumerate().map(|(i, o)| Opt { label: o.to_string(), description: String::new(), key: (i + 1).to_string() }).collect(),
                multi: t.multi,
                allows_other: true,
                ..Default::default()
            })
            .collect();
        let s = parse_screen(&sim.render()).unwrap();
        build("t9", "web", false, &s, Some(tabs), "", "")
    }

    #[test]
    fn drives_every_kind_of_tab_and_submits_after_checking() {
        let mut sim = Sim::new();
        let set = sim_set(&mut sim);
        let answers = vec![
            Answer { tab: 0, choice: json!(1), attachments: vec![] },
            Answer { tab: 1, choice: json!({"options": [0, 2], "other": "Exports, as CSV"}), attachments: vec![] },
            Answer { tab: 2, choice: json!({"other": "Railway\nwith a staging app"}), attachments: vec![] },
        ];
        drive(&mut sim, &set, &answers, true).unwrap();
        assert!(sim.submitted, "{:?}", sim.log);
        assert_eq!(sim.tabs[0].picked, Some(1));
        assert_eq!(sim.tabs[1].checked, [true, false, true]);
        assert!(sim.tabs[1].other_on);
        assert_eq!(sim.tabs[1].other.as_deref(), Some("Exports, as CSV"), "no stray keys typed into it");
        assert_eq!(sim.tabs[2].other.as_deref(), Some("Railway\nwith a staging app"));
    }

    #[test]
    fn never_submits_with_questions_left() {
        let mut sim = Sim::new();
        let set = sim_set(&mut sim);
        let e = drive(&mut sim, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).unwrap_err();
        assert_eq!(e.step, "the review tab");
        assert!(!sim.submitted);
        // Without submit it just fills in.
        let mut sim = Sim::new();
        drive(&mut sim, &set, &[Answer { tab: 2, choice: json!(1), attachments: vec![] }], false).unwrap();
        assert_eq!(sim.tabs[2].picked, Some(1));
        assert!(!sim.submitted);
    }

    #[test]
    fn stops_when_the_screen_isnt_what_it_should_be() {
        struct Stuck(Sim);
        impl Term for Stuck {
            fn read(&mut self) -> String {
                self.0.render()
            }
            // Keys go nowhere.
            fn keys(&mut self, _: &[&str]) -> Result<()> {
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                Ok(())
            }
        }
        let mut sim = Sim::new();
        let set = sim_set(&mut sim);
        let mut stuck = Stuck(sim);
        let e = drive(&mut stuck, &set, &[Answer { tab: 1, choice: json!({"options": [0]}), attachments: vec![] }], true).unwrap_err();
        assert!(e.step.starts_with("tab 1 (Features)"), "counted from 0, as answers are: {e}");
        assert!(!stuck.0.submitted);
        // A set that doesn't match the dialog at all.
        let mut other = set.clone();
        other.tabs[0].question = "Something else?".into();
        let mut sim = Sim::new();
        assert!(drive(&mut sim, &other, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).is_err());
    }

    fn two_long_tabs() -> Vec<Tab> {
        Sim::two_long()
            .tabs
            .iter()
            .map(|t| Tab {
                title: t.title.into(),
                question: t.q.into(),
                options: t.opts.iter().enumerate().map(|(i, o)| Opt { label: o.to_string(), description: String::new(), key: (i + 1).to_string() }).collect(),
                allows_other: true,
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn reads_a_question_wrapped_behind_a_gutter() {
        // A real screen (Claude Code 2.1.319): the question wraps over two lines behind `│ `.
        let s = parse_screen(&fixture("claude-ask-gutter-wrapped.txt")).unwrap();
        assert_eq!(s.kind, "ask");
        assert_eq!(s.tabs, vec![("Commit".into(), false), ("Unmute test".into(), false)]);
        assert_eq!(s.question, "All the tower fixes, the new Herdr/Claude/Codex hooks and the queue/dispatch work are uncommitted on `main` (36 changed files, 4 new ones). Should I commit them?");
        assert_eq!(s.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Commit on a new branch (Recommended)", "Commit on main", "Don't commit", "Type something."]);
        assert!(s.options[0].description.starts_with("Create a branch"));
        let set = build("t41", "review", false, &s, Some(two_long_tabs()), "", "");
        assert!(set.exact);
        assert_eq!((set.current_tab, tab_index(&s, &set)), (0, Some(0)), "the dialog's question is tab 0 of the set");
    }

    #[test]
    fn questions_match_however_the_screen_wraps_them() {
        let q = "Should I commit the 36 changed files on `main`?";
        assert!(same_question("Should I commit the 36 changed\nfiles on `main`?", q));
        assert!(same_question("Should I commit the 36 changed fi les on `main`?", q), "a wrap inside a word");
        assert!(same_question("Should I commit the 36…", q), "cut short");
        assert!(!same_question("Should I…", "Should I push?"), "too short to tell");
        assert!(!same_question("Should I commit the 36 changed files on `dev`?", q));
        assert!(!same_question("", q));
    }

    #[test]
    fn answers_two_long_questions_drawn_behind_a_gutter_and_submits() {
        let mut sim = Sim::two_long();
        let set = build("t41", "review", false, &parse_screen(&sim.render()).unwrap(), Some(two_long_tabs()), "", "");
        assert_eq!(set.current_tab, 0);
        let answers = vec![Answer { tab: 0, choice: json!(0), attachments: vec![] }, Answer { tab: 1, choice: json!(0), attachments: vec![] }];
        drive(&mut sim, &set, &answers, true).unwrap_or_else(|e| panic!("{e} ({:?})", sim.log));
        assert!(sim.submitted, "{:?}", sim.log);
        assert_eq!((sim.tabs[0].picked, sim.tabs[1].picked), (Some(0), Some(0)));

        // A typed answer, long enough to wrap on the review tab, is still found there.
        let mut sim = Sim::two_long();
        let long = "Commit on a branch named tower-hooks-and-fixes, then show me the diff stat before anything else";
        let answers = vec![Answer { tab: 0, choice: json!({"other": long}), attachments: vec![] }, Answer { tab: 1, choice: json!(1), attachments: vec![] }];
        drive(&mut sim, &set, &answers, true).unwrap_or_else(|e| panic!("{e} ({:?})", sim.log));
        assert!(sim.submitted);
        assert_eq!(sim.tabs[0].other.as_deref(), Some(long));
    }

    #[test]
    fn crosses_a_tab_whose_question_isnt_read_yet() {
        // The set as read from the screen alone: tab 1 has no question yet.
        let mut sim = Sim::two_long();
        let set = build("t41", "review", false, &parse_screen(&sim.render()).unwrap(), None, "", "");
        assert!(!set.exact && set.tabs[1].question.is_empty());
        let a0 = Answer { tab: 0, choice: json!(0), attachments: vec![] };
        // Tab 0 goes in; on the way to the review it passes tab 1, then stops there
        // because it has no answer: not "a question that isn't in this set".
        let e = drive(&mut sim, &set, std::slice::from_ref(&a0), true).unwrap_err();
        assert_eq!(sim.tabs[0].picked, Some(0));
        assert!(e.message.contains("not every question"), "{e}");
        assert!(!sim.submitted);
        // Answering the unread tab is refused before any key, and says why.
        let mut sim = Sim::two_long();
        let e = drive(&mut sim, &set, &[a0, Answer { tab: 1, choice: json!({"other": "Skip"}), attachments: vec![] }], true).unwrap_err();
        assert!(e.message.contains("hasn't been read yet"), "{e}");
        assert!(sim.log.is_empty(), "nothing typed: {:?}", sim.log);
    }

    #[test]
    fn plain_text_questions() {
        let real = [
            "I added the filter and the tests pass. Want me to also open the PR into dev, or wait until you've looked at it?",
            "Done. The import works for both formats.\n\nTwo ways to handle the old files:\n1. Convert them on read\n2. Migrate them once with a script\n\nWhich do you prefer?",
            "Ich habe die Seite umgebaut. Soll ich das gleich deployen?",
            "The build is green. Let me know if you want the changelog updated too.",
        ];
        for m in real {
            assert!(looks_like_question(m), "{m}");
        }
        let not = [
            "All 40 tests pass and the PR is merged into dev. The deploy finished in 3 minutes.",
            "Fixed the redirect loop: the cookie domain was wrong. Verified in the browser.",
            "Q: why did it fail? A: the token expired. Renewed it, everything works now and the job is done. Nothing else is pending on my side, and the release notes are written in the docs folder as usual for this project.",
        ];
        for m in &not[..2] {
            assert!(!looks_like_question(m), "{m}");
        }
        let set = text_set("t22", "eyzflow", real[0], "add the filter");
        assert_eq!(set.kind, "text");
        assert_eq!(set.tabs[0].question, "Want me to also open the PR into dev, or wait until you've looked at it?");
        assert!(set.tabs[0].allows_other);
        assert!(text_note(&set).starts_with(&format!("[question-text] t22 {} {{", set.id)));
    }

    #[test]
    fn real_finished_messages() {
        let list: Vec<Value> = serde_json::from_str(&fixture("finished-messages.json")).unwrap();
        for m in list {
            let text = m["text"].as_str().unwrap();
            assert_eq!(looks_like_question(text), m["asks"].as_bool().unwrap(), "{text}");
        }
    }

    /// What Claude Code writes when the tower restarts a session on an update
    /// (`crate::restart`): `/effort status`, `/restart`, and the answer to
    /// nothing a resumed conversation gets. Nobody asked anything.
    pub(crate) fn rows_of_a_restart() -> Vec<String> {
        let typed = |t: &str| json!({"type": "user", "rowSource": "local", "message": {"role": "user", "content": t}}).to_string();
        let caveat = json!({"type": "user", "isMeta": true, "rowSource": "harness", "message": {"role": "user", "content": "<local-command-caveat>The command below was run directly.</local-command-caveat>"}}).to_string();
        let name = |c: &str, args: &str| format!("<command-name>/{c}</command-name>\n            <command-message>{c}</command-message>\n            <command-args>{args}</command-args>");
        let system = |t: &str| json!({"type": "system", "subtype": "local_command", "content": t}).to_string();
        vec![
            caveat.clone(),
            typed(&name("effort", "status")),
            typed("<local-command-stdout>Current effort level: high (Thorough) · Ultracode on</local-command-stdout>"),
            system(&name("restart", "")),
            system("<local-command-stdout>Successfully updated from 9.0.1 to version 9.0.2</local-command-stdout>"),
            json!({"type": "assistant", "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "No response requested."}]}}).to_string(),
            caveat,
            typed(&name("effort", "ultracode")),
            typed("<local-command-stdout>Ultracode on (this session only): dynamic workflows on every task. Effort stays high.</local-command-stdout>"),
        ]
    }

    /// `/goal …` typed at the prompt, whose turn begins with it.
    pub(crate) fn rows_of_a_goal() -> Vec<String> {
        let typed = |t: &str| json!({"type": "user", "rowSource": "local", "timestamp": "2026-01-05T10:05:00.000Z", "message": {"role": "user", "content": t}}).to_string();
        vec![
            typed("<command-name>/goal</command-name>\n            <command-message>goal</command-message>\n            <command-args>all tests pass</command-args>"),
            typed("<local-command-stdout>Goal set: all tests pass</local-command-stdout>"),
        ]
    }

    #[test]
    fn a_restart_on_an_update_is_no_turn_and_says_nothing() {
        let said = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done. Shall I push it?"}]}}).to_string();
        let mut rows = vec![json!({"type": "user", "message": {"content": "fix it"}}).to_string(), said];
        rows.extend(rows_of_a_restart());
        assert_eq!(last_assistant_text(&rows.join("\n")).as_deref(), Some("Done. Shall I push it?"));
        // One that begins a turn is written the same way, and does.
        assert_eq!(last_assistant_text(&[rows.clone(), rows_of_a_goal()].concat().join("\n")), None);
        // A command that is a prompt (a skill) still starts a turn.
        rows.push(json!({"type": "user", "message": {"content": "<command-message>commit</command-message>\n<command-name>/commit</command-name>"}}).to_string());
        assert_eq!(last_assistant_text(&rows.join("\n")), None);
    }

    #[test]
    fn a_turn_the_user_stopped_is_known_from_its_transcript() {
        let user = |t: &str| json!({"type": "user", "message": {"content": [{"type": "text", "text": t}]}}).to_string();
        let typed = |t: &str| json!({"type": "user", "message": {"content": t}}).to_string();
        let said = |t: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}}).to_string();
        let tool = json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "a", "content": "ok"}]}}).to_string();
        let esc = "[Request interrupted by user]";
        let t = |l: &[String]| stopped_by_user(&l.join("\n"));
        assert!(t(&[typed("go"), said("Looking."), tool.clone(), user(esc)]));
        assert!(t(&[typed("go"), user("[Request interrupted by user for tool use]")]), "at a tool's prompt");
        // A command typed at its prompt since starts no turn.
        assert!(t(&[typed("go"), user(esc), typed("<local-command-caveat>Run directly</local-command-caveat>"), typed("<command-name>/model</command-name>"), typed("<local-command-stdout>Set</local-command-stdout>")]));
        // They went on, and the next turn ended on its own.
        assert!(!t(&[typed("go"), user(esc), typed("continue"), said("Done. Shall I push it?")]));
        assert!(!t(&[typed("go"), said("Shall I push it?")]));
        assert!(!t(&[]));
    }

    /// The end of a long message is on the screen: the transcript has all of it, also with a `/model` after
    /// it. Not of one whose end isn't there, nor of an earlier turn's.
    #[test]
    fn a_text_is_told_by_its_end_on_the_screen() {
        let wrote = |t: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}}).to_string();
        let user = |t: &str| json!({"type": "user", "message": {"content": t}}).to_string();
        let long = "The list:\n\n- **Row 1** is sorted.\n- `Row 2` is sorted.\n\nWhich colour does the fence get, **blue** or green?";
        let screen = "  - Row 2 is sorted.\n\n  Which colour does the fence\n  get, blue or green?\n\n✻ Worked for 2m 3s\n";
        let t = |lines: &[String], screen: &str| text_shown(&lines.join("\n"), screen);
        let model = user("<command-name>/model</command-name>");
        assert_eq!(t(&[user("Sort."), wrote(long)], screen).as_deref(), Some(long));
        assert_eq!(t(&[user("Sort."), wrote(long), model.clone(), user("<local-command-stdout>Set</local-command-stdout>")], screen).as_deref(), Some(long));
        assert_eq!(last_assistant_text(&[wrote(long), model].join("\n")), None, "why it is asked for this way");
        assert_eq!(t(&[user("Sort."), wrote("I sort the rows now, one after the other, and tell you when they are done.")], screen), None, "its last words aren't in yet");
        assert_eq!(t(&[wrote(long), user("Blue."), wrote("Done.")], screen), None);
        assert_eq!(t(&[wrote(long), user("Blue.")], screen), None, "a turn that said nothing");
        assert_eq!(t(&[], screen), None);
    }

    #[test]
    fn messages_from_screens_and_transcripts() {
        let screen = "❯ do it\n⏺ Bash(npm test)\n  ⎿  ok\n⏺ The tests pass.\n  Want me to open the PR?\n✻ Worked for 9s\n──────────\n❯ \n──────────\n";
        assert_eq!(message_from_screen(screen).as_deref(), Some("The tests pass.\nWant me to open the PR?"));
        // Esc: Claude Code's own line, whether or not something was said before it. Words like it in a message are the message's.
        for before in ["⏺ Read 2 files, ran 3 shell commands\n\n", "⏺ Looking at the tests. Should they stay?\n", ""] {
            let stopped = format!("❯ go\n{before}  ⎿  Interrupted · What should Claude do instead?\n\n{0}\n❯ \n{0}\n", "─".repeat(40));
            assert_eq!(message_from_screen(&stopped), None, "{stopped}");
        }
        let about = "⏺ The line \"Interrupted · What should Claude do instead?\" is Claude Code's.\n  Shall I leave it out?\n✻ Worked for 2s\n──────────\n❯ \n";
        assert!(message_from_screen(about).unwrap().ends_with("Shall I leave it out?"));
        let codex = "› fix it\n• Ran cargo test\n• Fixed. Should I also update the docs?\n\n› Ask Codex to do anything\n";
        assert_eq!(message_from_screen(codex).as_deref(), Some("Fixed. Should I also update the docs?"));
        let jsonl = r#"{"type":"user","message":{"content":"go"}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it."}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Done. Deploy now?"}]}}"#;
        assert_eq!(last_assistant_text(jsonl).as_deref(), Some("Done. Deploy now?"));
    }

    #[test]
    fn the_brain_reads_text_questions_and_one_reply_goes_back() {
        let set = text_set("t22", "eyzflow", "Done. Want me to open the PR? And should I tag a release?", "");
        let v = json!([
            {"question": "Open the PR?", "options": [
                {"label": "Yes, into dev", "why": "the tests pass", "choice": {"other": "Yes, open the PR into dev."}},
                {"label": "Not yet", "why": "I want to look first", "choice": {"other": "Not yet, I'll review first."}},
                {"label": "Into main", "why": "it's a hotfix", "choice": {"other": "Open it into main."}}]},
            {"question": "Tag a release?", "options": [{"label": "No", "why": "nothing user-facing", "choice": {"other": "No release."}}]}
        ]);
        let (tabs, recs) = text_recs(&v).unwrap();
        assert_eq!((tabs.len(), recs[0].options.len(), tabs[1].question.as_str()), (2, 3, "Tag a release?"));
        assert!(text_recs(&json!([{"question": "x", "options": [{"label": "a", "why": "", "choice": 1}]}])).is_err(), "text replies are text");
        let mut set = set;
        set.tabs = tabs;
        let reply = compose_reply(&set, &[
            Answer { tab: 1, choice: json!({"other": "No release."}), attachments: vec![] },
            Answer { tab: 0, choice: json!({"other": "Yes, open the PR into dev."}), attachments: vec!["/a/attachments/1-phone/1-shot.png".into()] },
        ]).unwrap();
        assert_eq!(reply, "[Image #1] 1. Yes, open the PR into dev.\n2. No release. [attached: /a/attachments/1-phone/1-shot.png]");
        let one = text_set("t3", "x", "Deploy now?", "");
        assert_eq!(compose_reply(&one, &[Answer { tab: 0, choice: json!("Yes, deploy."), attachments: vec![] }]).unwrap(), "Yes, deploy.");
        assert!(compose_reply(&one, &[]).is_err());
    }

    fn q(title: &str, question: &str, options: &[&str]) -> QuestionSet {
        QuestionSet {
            title: title.into(),
            tabs: vec![Tab { question: question.into(), options: options.iter().map(|o| Opt { label: o.to_string(), ..Default::default() }).collect(), ..Default::default() }],
            ..Default::default()
        }
    }

    /// Only what is asked again word for word stays unsaid: a reviewer's 15
    /// pairs that word lists had taken for one (22 Dec), and those before them.
    #[test]
    fn a_new_question_in_the_words_of_the_old_one_asks_something_else() {
        for (old, new) in [
            // One word or two letters of it.
            ("Shall I switch the banner of the shop off?", "Shall I switch the banner of the shop on?"),
            ("Shall I open the shop for customers in the EU?", "Shall I open the shop for customers in the US?"),
            ("Shall I raise the upload limit to 10 MB?", "Shall I raise the upload limit to 10 GB?"),
            ("Shall I go on with plan A for the menu?", "Shall I go on with plan B for the menu?"),
            ("Shall I merge the branch menu-a into dev?", "Shall I merge the branch menu-b into dev?"),
            // Numbers it had, in another place.
            ("Please try step 1 of 2 of the checkout on your phone.", "Please try step 2 of 2 of the checkout on your phone."),
            ("Shall I go back from version 1.2 to 1.1 of the menu?", "Shall I go back from version 1.1 to 1.2 of the menu?"),
            ("Shall I print 20 labels for the 5 shops?", "Shall I print 5 labels for the 20 shops?"),
            // Turned round.
            ("Shall I replace the header with the footer?", "Shall I replace the footer with the header?"),
            ("Shall the menu page link the price list page?", "Shall the price list page link the menu page?"),
            ("Soll ich die rote Farbe durch die blaue Farbe ersetzen?", "Soll ich die blaue Farbe durch die rote Farbe ersetzen?"),
            ("Shall I keep the old menu page online?", "Shall I not keep the old menu page online?"),
            ("The old menu page isn't needed any more, delete it?", "The old menu page is needed any more, delete it?"),
            // Less said is more asked, and more is more.
            ("Shall I delete the test copy of the price list?", "Shall I delete the price list?"),
            ("Shall I cancel the order of the new labels?", "Shall I order the new labels?"),
            ("Shall I undo the merge of the menu page into dev?", "Shall I merge the menu page into dev?"),
            ("Soll ich die Testkopie der Preisliste vom Shop löschen?", "Soll ich die Preisliste vom Shop löschen?"),
            ("Please approve the header design.", "Please approve the header design and the footer design."),
            // Signs that say something.
            ("Shall I lower the price by 5 %?", "Shall I lower the price by 5 €?"),
            // What it is about stands beside it.
            ("The menu page is done. Please merge the PR: https://github.com/acme/shop/pull/12", "The price list is done. Please merge the PR: https://github.com/acme/shop/pull/14"),
            ("The menu page is done. Please merge [the PR](https://github.com/acme/shop/pull/12).", "The menu page is done. Please merge [the PR](https://github.com/acme/shop/pull/14)."),
            ("Please merge PR #12 into dev.", "Please merge PR #14 into dev."),
            ("PR #12 is ready and its checks pass. Please merge it.", "PR #14 is ready and its checks pass. Please merge it."),
            ("PR #12 changes the menu page.\n\nPlease review and approve the PR.", "PR #14 deletes the old price lists.\n\nPlease review and approve the PR."),
            ("I would put the menu page online. Shall I go ahead?", "I would take the menu page offline. Shall I go ahead?"),
            ("The old menu is still there. Shall I delete it from the shop?", "The price list is still there. Shall I delete it from the shop?"),
            ("The old menu goes first. Can you check that on your phone?", "The new menu goes first. Can you check that on your phone?"),
            ("Shall I print 5 of them?", "Shall I print 6 of them?"),
            ("I would run `rm -r old-menu` next. Please approve the command.", "I would run `rm -r orders` next. Please approve the command."),
            ("This is next:\n\n```\ncd shop\nrm -r old-menu\nls\n```\n\nPlease approve the command.", "This is next:\n\n```\ncd shop\nrm -r orders\nls\n```\n\nPlease approve the command."),
            // The choices, above it or below; the first of them too.
            ("Which menu do you want?\n\nA) the short one\nB) the long one\n\nPlease confirm one of the options.", "What happens to the old orders?\n\nA) keep them\nB) delete them\n\nPlease confirm one of the options."),
            ("These are the options:\n1. delete the old menu\n2. leave it\n\nPlease confirm one of the options.", "These are the options:\n1. delete the old orders\n2. leave it\n\nPlease confirm one of the options."),
            ("Which one shall it be on the menu page?\n- the red header\n- none", "Which one shall it be on the menu page?\n- the blue header\n- none"),
            ("For you to decide:\nThe red header or none.", "For you to decide:\nThe blue header or none."),
            // What it is about in front of a whole sentence, in its paragraph or, where it points back, in the one before.
            ("The staging database is empty. Shall I run the import script?", "The production database is empty. Shall I run the import script?"),
            ("It adds a column to the menu table. Please approve the database migration.", "It drops the orders table. Please approve the database migration."),
            ("The test orders are in the archive. Please confirm that I delete them from the live shop tonight.", "The paid invoices are in the archive. Please confirm that I delete them from the live shop tonight."),
            ("The test orders are in the archive.\n\nPlease confirm that I delete them from the live shop tonight.", "The paid invoices are in the archive.\n\nPlease confirm that I delete them from the live shop tonight."),
            ("The price list is on staging.\n\nPlease test that on your phone before the sale mail goes out.", "The opening hours are on staging.\n\nPlease test that on your phone before the sale mail goes out."),
            ("The old menu is no longer used.\n\nNothing links to it.\n\nPlease confirm that I delete it.", "The orders table is no longer used.\n\nNothing links to it.\n\nPlease confirm that I delete it."),
            ("PR #12 (Speisekarte) ist fertig. Soll ich den PR nach dev mergen?", "PR #14 (Preisliste) ist fertig. Soll ich den PR nach dev mergen?"),
            // It names two words of its own, and they don't say which one: a report, a heading, a link, a list or a table in front does.
            ("The staging database is empty.\n\nShall I run the import script?", "The production database is empty.\n\nShall I run the import script?"),
            ("The staging database is empty.\n\nShall I run `npm run import`?", "The production database is empty.\n\nShall I run `npm run import`?"),
            ("I'm on staging.\n\nShall I delete shop/orders.csv?", "I'm on production.\n\nShall I delete shop/orders.csv?"),
            ("The test orders are in the archive.\n\nShall I delete the orders from the live shop?", "The paid orders are in the archive.\n\nShall I delete the orders from the live shop?"),
            ("Die Testbestellungen sind im Archiv.\n\nSoll ich die Bestellungen jetzt endgültig löschen?", "Die bezahlten Bestellungen sind im Archiv.\n\nSoll ich die Bestellungen jetzt endgültig löschen?"),
            ("**Staging**\n\nShall I start the import script now?", "**Production**\n\nShall I start the import script now?"),
            ("## Staging\n\nThe build is green.\n\nPlease confirm the import of the price list.", "## Production\n\nThe build is green.\n\nPlease confirm the import of the price list."),
            ("Target database: staging\n\nShall I start the import script now?", "Target database: production\n\nShall I start the import script now?"),
            ("https://staging.example.com/menu\n\nShall I publish the menu page now?", "https://shop.example.com/menu\n\nShall I publish the menu page now?"),
            ("- the test orders\n- the test labels\n\nShall I delete the listed rows now?", "- the paid orders\n- the invoices\n\nShall I delete the listed rows now?"),
            ("| a | b |\n|---|---|\n| menu | keep |\n\nShall I apply the table to the shop?", "| a | b |\n|---|---|\n| orders | drop |\n\nShall I apply the table to the shop?"),
            ("PR #12 is ready.\n\nShall I merge the PR into dev?", "PR #14 is ready.\n\nShall I merge the PR into dev?"),
            // One of two questions names its PR, the other doesn't; or it names it and points back as well.
            ("The menu is old.\n\nShall I merge #12?\n\nShall I delete the old page?", "The price list is old.\n\nShall I merge #12?\n\nShall I delete the old page?"),
            ("The old menu is still there.\n\nShall I delete it once #12 is merged?", "The price list is still there.\n\nShall I delete it once #12 is merged?"),
            // A number or a link doesn't say everything either.
            ("**Staging**\n\nShall I deploy #12 now?", "**Production**\n\nShall I deploy #12 now?"),
            ("- print the labels\n\nShall I merge #12 and do the rest?", "- delete the paid orders\n\nShall I merge #12 and do the rest?"),
            ("1. Keep the orders.\n2. Drop the orders table.\n\nShall I go with #2?", "1. Keep the menu.\n2. Drop the old menu.\n\nShall I go with #2?"),
            ("All checks pass.\n\nShall I merge #12 anyway?", "The order tests fail.\n\nShall I merge #12 anyway?"),
            ("The menu page runs.\n\nPlease check http://localhost:3000 on your phone.", "The checkout runs.\n\nPlease check http://localhost:3000 on your phone."),
            ("The page is done.\n\nPlease merge PR #12 into dev.", "Nothing new.\n\nPlease merge PR #12 into dev."),
            // Behind it.
            ("Shall I go ahead? That would delete the old menu.", "Shall I go ahead? That would delete all orders."),
            ("Please review the PR.\nhttps://github.com/acme/shop/pull/12", "Please review the PR.\nhttps://github.com/acme/shop/pull/14"),
            ("Shall I print the labels for the sale?", "Shall I print the labels for the sale?\n\nI also need the password of the printer."),
            ("Which header shall the menu page get? I would take the first.\n\n1. the red one\n\n2. none", "Which header shall the menu page get? I would take the first.\n\n1. the blue one\n\n2. none"),
            // The points of a list with blank lines between them are one list.
            ("The old labels:\n\n- throw them away\n\n- none\n\nPlease confirm one of the options.", "The old labels:\n\n- keep them\n\n- none\n\nPlease confirm one of the options."),
            // A question in quotes isn't the message's own: that one stands before it, or behind.
            ("Please check the menu page.\n\nThe chat asks: \"Which size would you like?\"", "Please check the price list.\n\nThe chat asks: \"Which size would you like?\""),
            ("The chat asks: \"Delete the old orders?\"\n\nPlease confirm the answer for the shop page.", "The chat asks: \"Print the old orders?\"\n\nPlease confirm the answer for the shop page."),
            ("The chat asks: \"Which size would you like?\"\n\nThe menu goes live once you say so.", "The chat asks: \"Which size would you like?\"\n\nThe old orders go once you say so."),
            ("Shall I call the page \"What is new?\"\n\nShall I print the labels?", "Shall I call the page \"What is hot?\"\n\nShall I print the labels?"),
            // A command as it is written.
            ("Please approve the command `rm -r shop/menu`.", "Please approve the command `rm -r /shop/menu/*`."),
            ("Please approve the command `git branch -d menu`.", "Please approve the command `git branch -D menu`."),
            ("Please approve this:\n\n```\ngit reset HEAD\n```", "Please approve this:\n\n```\ngit reset HEAD^\n```"),
            ("Shall I set the shop's clock to -5?", "Shall I set the shop's clock to 5?"),
            ("Shall I keep the orders with ≥ 5 items?", "Shall I keep the orders with ≤ 5 items?"),
            // Persian.
            ("منوی قدیمی را حذف کنم؟", "سفارش‌ها را حذف کنم؟"),
            // One of two questions is another one.
            ("**Shall I print the labels?** It takes a minute.\n\n**Shall I send the price list?**", "**Shall I delete the old orders?** It takes a minute.\n\n**Shall I send the price list?**"),
            ("Shall I print the new labels? Shall I send the price list?", "Shall I print the old labels? Shall I send the price list?"),
        ] {
            assert_ne!(what_it_asks(old), what_it_asks(new), "{new}");
        }
    }

    /// Its case, the punctuation around its words and a "still open" in front don't matter.
    #[test]
    fn the_same_message_again_asks_the_same() {
        for (old, new) in [
            ("The page is done, 12 tests pass.\n\nPlease confirm the price list for the spring sale.", "The page is done: 12 tests pass.\nPlease confirm the **price list** for the spring sale!"),
            ("Please confirm the price list for the spring sale.", "Still open: please confirm the price list for the spring sale."),
            ("Bitte bestätige die Preisliste für den Frühling.", "Noch offen: bitte bestätige die Preisliste für den Frühling."),
            ("Done.\n\nPlease merge the PR: https://github.com/acme/shop/pull/12", "Done.\n\nPlease merge [the PR](https://github.com/acme/shop/pull/12)."),
            ("چاپگر روشن است.\n\nبرچسب‌ها را چاپ کنم؟", "چاپگر روشن است. برچسب‌ها را چاپ کنم؟"),
            ("Shall I delete the old labels in the archive, or keep them?", "It is still open, waiting for the user: shall I delete the old labels in the archive, or keep them?"),
        ] {
            assert_eq!(what_it_asks(old), what_it_asks(new), "{new}");
        }
        assert_eq!(what_it_asks("The menu, or the price list first."), "the menu or the price list first");
        assert_eq!(what_it_asks(""), "");
    }

    /// A Claude Code Bash prompt for `command` (its lines as the dialog draws them), off its screen.
    fn bash_prompt(command: &str) -> QuestionSet {
        let shown = command.lines().map(|l| format!(" │ {l}")).collect::<Vec<_>>().join("\n");
        let screen = fixture("claude-permission.txt").replace(" touch /tmp/qfix-perm-test\n╌", &format!("{shown}\n╌")).replace("Create the qfix-perm-test file in /tmp", "Push the branch and open its PR");
        build("t1qa", "storefront filter", false, &parse_screen(&screen).unwrap(), None, "", "Add the users filter.")
    }

    /// The session on its own branch, its PR into dev (`origin/HEAD` main).
    fn feature() -> PrPlace {
        PrPlace { branch: "feat/users-filter".into(), base: "dev".into(), default: "main".into() }
    }

    /// "tower is always asking me to make a pr. make the god damn pr
    /// everytime bro." Opening the session's own PR into dev, and pushing its
    /// branch for it, is the tower's yes: from a Bash prompt, Claude's own
    /// question and the end of a turn. A merge, a push to dev or main, a force
    /// push, a release PR into main and anything more stay the user's.
    #[test]
    fn opening_the_sessions_own_pr_into_dev_is_the_towers_yes_and_merges_stay_the_users() {
        let at = feature();
        // The Bash prompt: push and open it, a PR body in a heredoc (whose words are its data).
        let both = bash_prompt("git push -u origin feat/users-filter && gh pr create --base dev --title \"Users filter\" --body \"$(cat <<'EOF'\n## Summary\n- remove the old filter, delete its tests\nEOF\n)\"");
        assert_eq!(shell_command(&both).is_some(), true, "{both:?}");
        assert_eq!(must_escalate(&both), Some("it pushes or merges to a shared branch"), "the hard rule alone would send it to the user");
        let yes = open_pr_yes(&both, &at).expect("the tower's yes");
        assert_eq!((yes.label.as_str(), &yes.choice), ("Yes", &json!(0)), "its plain one-time yes");
        assert_eq!(yes.why, pr_yes_why("dev"));
        // Each alone, and in the forms sessions use.
        for ok in [
            "git push -u origin feat/users-filter",
            "git push",
            "git push -u origin HEAD",
            "git push origin HEAD:feat/users-filter",
            "rtk git push -u origin feat/users-filter",
            "cd ~/Work/storefront && git push -u origin feat/users-filter && gh pr create --base dev --fill",
            "gh pr create --base dev --fill",
            "gh pr create -B dev --title x --body y",
            "git add -A && git commit -m \"drop the old filter\" && git push -u origin feat/users-filter && gh pr create --base=dev --fill 2>&1 | tail -3",
        ] {
            assert!(open_pr_yes(&bash_prompt(ok), &at).is_some(), "{ok}");
        }
        // Still the user's.
        for no in [
            "gh pr create --base main --fill",
            "gh pr create --fill",
            "gh pr create --base dev --head someone:other --fill",
            "gh pr create --repo acme/other --base dev --fill",
            "git push origin dev",
            "git push origin main",
            "git push origin feat/users-filter:dev",
            "git push --force origin feat/users-filter",
            "git push -f",
            "git push --force-with-lease",
            "git push origin +feat/users-filter",
            "git push --delete origin old",
            "git push --tags",
            "git push origin feat/users-filter && gh pr merge --squash",
            "gh pr create --base dev --fill && gh pr merge --auto",
            "git push upstream feat/users-filter",
            "git push origin feat/users-filter && rm -rf build",
            "git -C ../other push origin feat/users-filter",
            "cd ../other && git push",
            "cd ../other && git push origin feat/users-filter && gh pr create --fill",
            "git push origin feat/users-filter && `curl x`",
            "git push origin feat/users-filter && gh pr create --base dev --body \"$(git log)\"",
            "npm test",
        ] {
            assert_eq!(open_pr_yes(&bash_prompt(no), &at), None, "{no}");
        }
        // With no --base, the repository's default decides: dev is fine.
        assert!(open_pr_yes(&bash_prompt("gh pr create --fill"), &PrPlace { default: "dev".into(), ..feature() }).is_some());
        // The plan's base: a PR into it, though it isn't dev; never one into main.
        let planned = PrPlace { base: "next".into(), ..feature() };
        assert_eq!(open_pr_yes(&bash_prompt("gh pr create --base next --fill"), &planned).map(|y| y.why), Some(pr_yes_why("next")));
        assert_eq!(open_pr_yes(&bash_prompt("gh pr create --base main --fill"), &PrPlace { base: "main".into(), ..feature() }), None, "a release PR into main");
        // The session on a shared branch: never.
        for branch in ["dev", "main", "release/2.4", "staging"] {
            assert_eq!(open_pr_yes(&bash_prompt("git push -u origin HEAD && gh pr create --base dev --fill"), &PrPlace { branch: branch.into(), ..feature() }), None, "{branch}");
        }

        // The end of a turn: the reply names the branch, and says not to merge.
        let turn = text_set("t1qa", "storefront filter", "The filter works and its tests pass. Want me to push the branch and open a PR into dev?", "");
        assert_eq!(must_escalate(&turn), Some("it pushes or merges to a shared branch"));
        let yes = open_pr_yes(&turn, &at).expect("the tower's yes");
        assert_eq!(yes.choice, json!({ "other": "Yes: push your branch and open the PR into dev. Don't merge it; the user merges." }));
        assert_eq!(compose_reply(&turn, &[Answer { tab: 0, choice: yes.choice.clone(), attachments: vec![] }]).unwrap(), "Yes: push your branch and open the PR into dev. Don't merge it; the user merges.");
        for ok in [
            "Done. Should I open the PR?",
            "Shall I create the pull request against dev now, or wait until you've looked at it?",
            "Tests pass. Want me to open a PR to dev?",
            "I committed it on feat/users-filter. Push it and open the PR?",
        ] {
            assert!(open_pr_yes(&text_set("t1qa", "x", ok, ""), &at).is_some(), "{ok}");
        }
        for no in [
            "Want me to open the PR and merge it once CI passes?",
            "Should I open a PR into main?",
            "Should I open the release PR?",
            "Push to dev and open a PR?",
            "Should I push it to dev?",
            "Want me to open a PR into staging?",
            "Should I force push and open the PR?",
            "Open the PR and deploy it to the preview?",
            "Should I drop the users table? And want me to open a PR into dev?",
            "Want me to open a PR into dev? Also, should I delete the old branch?",
            "Should I merge PR #12 into dev?",
            "Is the filter what you wanted?",
        ] {
            assert_eq!(open_pr_yes(&text_set("t1qa", "x", no, ""), &at), None, "{no}");
        }
        // Several questions, each about the PR: still yes.
        assert!(open_pr_yes(&text_set("t1qa", "x", "Should I push the branch? And open a PR into dev?", ""), &at).is_some());
        assert_eq!(open_pr_yes(&text_set("t1qa", "x", "Should I push it to main? And open a PR into dev?", ""), &at), None);
        assert_eq!(open_pr_yes(&text_set("t1qa", "x", "Should I open a PR into dev? Then push to production?", ""), &at), None);

        // Claude's own question: its option that opens the PR.
        let mut ask = q("", "Open a PR into dev?", &["Yes, open it", "Not yet"]);
        ask.kind = "claude-ask".into();
        ask.tabs[0].allows_other = true;
        assert_eq!(open_pr_yes(&ask, &at).map(|y| y.choice), Some(json!(0)));
        let mut ask = q("", "How should I continue?", &["Open the PR into dev (Recommended)", "Keep working"]);
        ask.kind = "claude-ask".into();
        assert_eq!(open_pr_yes(&ask, &at), None, "the question itself doesn't ask it");
        let mut ask = q("", "Should I open a pull request?", &["Yes", "No, wait"]);
        ask.kind = "claude-ask".into();
        ask.tabs[0].allows_other = true;
        assert_eq!(open_pr_yes(&ask, &at).map(|y| y.choice), Some(json!({ "other": "Yes: push your branch and open the PR into dev. Don't merge it; the user merges." })), "no branch named: the reply names it");
        let mut merge = q("", "Open the PR and merge it into dev?", &["Yes", "No"]);
        merge.kind = "claude-ask".into();
        assert_eq!(open_pr_yes(&merge, &at), None);
    }

    /// The base a plan predicted for a session's repository.
    #[test]
    fn the_planned_base_is_the_plans_prediction_for_the_repository() {
        use crate::plans::planned_base;
        let live = vec![json!({"launched": "Storefront users", "prs": [
            {"n": 1, "repo": "storefront", "base": "dev", "pr": "acme/storefront#5"},
            {"n": 2, "repo": "storefront", "base": "next"},
            {"n": 3, "repo": "api", "base": "dev"},
            {"n": 4, "repo": "api", "base": "main"},
        ]})];
        assert_eq!(planned_base(&live, "storefront users", "git@github.com:acme/storefront.git").as_deref(), Some("next"), "the one not opened yet");
        assert_eq!(planned_base(&live, "Storefront users", "api").as_deref(), Some("dev"), "dev before a release into main");
        assert_eq!(planned_base(&live, "Other", "api"), None);
        assert_eq!(planned_base(&live, "Storefront users", "web"), None);
    }

    /// The question "Move a835.17 and a835.18 out of a835?" (card
    /// dac602b6bab29): the brain said auto, low risk, 0.9, and the tower
    /// made it "it deploys or releases", the user's. Nothing in it deploys:
    /// the words were in what the session was asked ("…, a sooner-help-faqs
    /// release check") around its report. A question at the end of a turn
    /// is read for what it asks and what its answers would do; "open the
    /// release PR into main?" is still the user's.
    #[test]
    fn a_turn_end_question_is_judged_by_what_it_asks_not_the_report_or_the_task() {
        let task = "Tower bug, agendas: work handed out while a user request is fresh joins that request's agenda across unrelated spaces, and then [agenda] notes go to the wrong space's tower. Example: agenda a835 (the user's 'make the PR every time' request, M5 Pro) now holds 14 tasks across six spaces: browser-sharing notes to t1rr, a CI watch for t1rw in dashboard-date-format › … › bug-help-center, PR pushes in kb-full-dump, a sooner-help-faqs release check. Merge into local main and install; don't push.";
        let message = "All three fixes are in: merged into local main as `7de9017`, installed at 19:48:41, not pushed.\n\n**Not verified**\n- No real task has been registered or no real note routed since the install.\n- Relay detection relies on the brain's hooks reporting its latest prompt. If they report nothing, a brain's queue is treated as your words, as before.\n\n**a835 now:** tasks .3 to .14 are no longer listed in it; someone removed them before this fix. It still holds a835.17 and a835.18, two relays to t1rr about PR #988, registered before the fix. Want me to move them out with `tower agenda move a835.17 new`? a835.16 is a follow-up of yours on this bug, queued for me; I'll take it when it arrives.";
        let mut set = text_set("t12w", "m5pro herder tower", message, task);
        // What set it off: the session's task, not the question.
        assert_eq!(reason_of(task, None), Some("it deploys or releases"));
        let (tabs, recs) = text_recs(&json!([{ "question": "Move a835.17 and a835.18 (relays to t1rr about PR #988) out of a835?", "options": [
            { "label": "Yes, move both to a new agenda", "why": "they are relays for another space, not part of the user's PR request", "choice": { "other": "Yes: move a835.17 and a835.18 out with tower agenda move <task> new (or into the open agenda in t1rr's space if there is one), and show a835 afterwards." } },
            { "label": "Leave them", "why": "they settle on their own when t1rr finishes", "choice": { "other": "Leave them in a835; they will settle when t1rr finishes." } },
            { "label": "Abandon them", "why": "if the PR #988 relays are moot", "choice": { "other": "If the PR #988 relays to t1rr are moot, abandon them; otherwise move them to a new agenda." } },
        ]}]))
        .unwrap();
        set.title = tabs[0].question.clone();
        set.tabs = tabs;
        set.recommendations = Some(recs);
        assert_eq!(must_escalate(&set), None);
        let said = Said { risk: Some(crate::scoring::Risk::Low), risk_why: "agenda bookkeeping".into(), confidence: Some(0.9), confidence_why: "the fix says so".into(), ..Default::default() };
        let t = crate::scoring::Thresholds::default();
        let (decision, why, scores) = decide_scored(&set, Some("auto"), "routine", "normal", &said, &t, &Default::default(), None);
        assert_eq!((decision.as_str(), scores.risk), ("auto", crate::scoring::Risk::Low), "{why}: {scores:?}");

        // A release PR into main, asked at the end of a turn: still the user's, before the brain and after.
        let mut release = text_set("t12w", "m5pro herder tower", "dev has #1595 and #1597 now. Want me to open the release PR into main?", "Fix the dates.");
        assert_eq!(must_escalate(&release), Some("it deploys or releases"));
        let (tabs, recs) = text_recs(&json!([{ "question": "Open the release PR from dev into main?", "options": [
            { "label": "Yes, open it", "why": "both are on dev", "choice": { "other": "Yes, open the release PR into main." } }]}])).unwrap();
        release.tabs = tabs;
        release.recommendations = Some(recs);
        assert_eq!(must_escalate(&release), Some("it deploys or releases"));
        assert_eq!(decide_scored(&release, Some("auto"), "routine", "normal", &said, &t, &Default::default(), None).0, "escalate");
        // What an answer would do counts too: a harmless question whose recommended reply deploys.
        let mut sneaky = text_set("t12w", "x", "The fix is in. Shall I go on?", "");
        let (tabs, recs) = text_recs(&json!([{ "question": "Go on?", "options": [
            { "label": "Yes", "why": "", "choice": { "other": "Yes, and deploy it to production." } }]}])).unwrap();
        sneaky.tabs = tabs;
        sneaky.recommendations = Some(recs);
        assert_eq!(must_escalate(&sneaky), Some("it deploys or releases"));
    }

    /// What the session was asked when its memory note became a card: the
    /// user's request, which says not to merge or push.
    const ASKED: &str = "Give New space the same side conversation column that a space has. Run the tests, build fresh before installing, and report verified vs not verified. Don't merge or push.";

    /// The prompt a session's memory note made, as Claude Code drew it
    /// (`claude-permission-memory-note.txt`: the home folder as `{home}`),
    /// read off its screen, for a session that was asked `context`; `edit`
    /// changes the screen first.
    fn memory_prompt(context: &str, edit: impl Fn(String) -> String) -> QuestionSet {
        let home = crate::config::home().to_string_lossy().into_owned();
        let screen = parse_screen(&edit(fixture("claude-permission-memory-note.txt").replace("{home}", &home))).unwrap();
        build("t7p", "m5pro herder tower", false, &screen, None, "", context)
    }

    /// A Bash prompt for `command` (its lines), as the newer Claude Code draws it.
    fn bash(command: &str, context: &str) -> QuestionSet {
        let lines: String = command.lines().map(|l| format!(" │ {l}\n")).collect();
        let screen = parse_screen(&format!("{}\n Bash command\n Do it\n{lines} Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n", "─".repeat(80))).unwrap();
        build("t1", "s", false, &screen, None, "", context)
    }

    /// (1) A shell command pushes or merges only by a real git or gh command:
    /// not by the words of a note it writes in a heredoc, echoes or prints,
    /// nor by what the session was asked ("Don't merge or push."). The exact
    /// command of the memory note that waited 34 minutes as "it pushes or
    /// merges to a shared branch" is none.
    #[test]
    fn a_shell_command_pushes_or_merges_only_by_its_git_and_gh_commands() {
        // The memory note, aimed at a file that isn't memory: the 90/10 rule alone decides it.
        let note = memory_prompt(ASKED, |s| s.replace("/memory/quiet-tower-implementation.md", "/notes/x.txt"));
        assert_eq!(memory_yes(&note), None);
        let cmd = shell_command(&note).unwrap();
        assert!(cmd.contains("cat >> \"$M/quiet-tower-implementation.md\" <<'EOF'") && cmd.contains("tail -1 \"$M/MEMORY.md\"") && !cmd.contains("requested permissions"), "{cmd}");
        let kept = without_data(&cmd);
        assert!(!kept.contains("NOT merged or pushed"), "the note it appends is what it writes: {kept}");
        assert!(kept.contains("s=s.replace(old,") && kept.contains("python3 - \"$M/MEMORY.md\" <<'EOF'"), "a heredoc fed to python is code, and stays: {kept}");
        assert!(!pushes_or_merges(&kept));
        assert_eq!(must_escalate(&note), None, "no real push or merge in it, whatever its note and its task say");
        // As it was: its words alone made it a push.
        let text = format!("{}\n{}\n{}", note.title, note.detail, note.context);
        assert_eq!(reason_of(&text, None), Some("it pushes or merges to a shared branch"));

        // Real ones, in every shape, still are.
        for c in [
            "git push origin main",
            "cd ~/Work/x && git -C ~/Work/x push --force",
            "git merge dev",
            "/usr/bin/git -c core.editor=true merge --no-ff feature",
            "git subtree push --prefix docs origin gh-pages",
            "gh pr merge 12 --squash",
            "gh -R eyzhub/eyzflow pr merge 792",
            "glab mr merge 3",
            "gh repo sync",
            "gh api -X PUT repos/o/r/pulls/12/merge",
            "python3 -c 'import subprocess; subprocess.run([\"git\", \"push\"])'",
            "cat > notes.md <<'EOF'\nmerged it\nEOF\ngit push",
            "python3 - <<'EOF'\nimport subprocess\nsubprocess.run([\"git\", \"merge\", \"dev\"])\nEOF",
            // A heredoc whose end isn't shown stays (nothing after it is hidden).
            "cat > notes.md <<'EOF'\nsome note\ngit push origin main",
        ] {
            assert!(pushes_or_merges(&without_data(c)), "{c}");
            assert_eq!(must_escalate(&bash(c, "")), Some("it pushes or merges to a shared branch"), "{c}");
        }
        // Words, other git commands, and what is only written are not.
        for c in [
            "git status && git log --merges --oneline",
            "git merge-base main HEAD",
            "git stash push -m wip",
            "git commit -m 'merge the fixes into main, then push'",
            "git commit -F - <<'EOF'\nMerge it into main and git push\nEOF",
            "echo \"git push origin main later\" >> todo.md",
            "printf '%s\\n' 'merged into main; pushed' >> notes.md",
            "tee -a notes.md <<EOF\nran git push origin main\nEOF",
            "gh pr view 12 --json state",
            "cargo test 2>&1 | tail -3",
        ] {
            assert!(!pushes_or_merges(&without_data(c)), "{c}");
            assert_eq!(must_escalate(&bash(c, ASKED)), None, "{c}");
        }
        // A question in words is read as it was: no command to read instead.
        let words = QuestionSet { kind: "claude-ask".into(), tabs: vec![Tab { question: "Want me to merge this into main?".into(), ..Default::default() }], ..Default::default() };
        assert_eq!(must_escalate(&words), Some("it pushes or merges to a shared branch"));
        // The other rules read the command too, not what the session was asked (`risk_floor` below).
        assert_eq!(must_escalate(&bash("echo hi > /tmp/x", "Deploy the dashboard to production")), None);
        assert_eq!(must_escalate(&bash("vercel deploy --prod", "Fix the footer")), Some("it deploys or releases"));
    }

    /// (2) A permission prompt whose only sensitive target is Claude's own
    /// memory or notes gets the tower's plain one-time yes; any other, or one
    /// whose command does more, stays as it was.
    #[test]
    fn a_prompt_that_only_writes_claudes_own_memory_gets_its_plain_yes() {
        let set = memory_prompt(ASKED, |s| s);
        let home = crate::config::home().to_string_lossy().into_owned();
        assert_eq!((set.kind.as_str(), set.title.as_str()), ("claude-permission", "Allow: Note the work in memory?"));
        let real = format!("{}/.claude/projects/-Users-me-Work-herder-tower/memory/quiet-tower-implementation.md", home.replace(' ', ""));
        assert_eq!(sensitive_targets(&set), [real.clone(), real]);
        assert_eq!(memory_yes(&set), Some(0), "its plain Yes");
        assert_eq!(must_escalate(&set), None);
        let recs = vec![TabRecs { tab: 0, options: vec![Rec { label: "Yes".into(), why: "".into(), choice: json!(0) }] }];
        let picked = QuestionSet { recommendations: Some(recs), ..set.clone() };
        assert_eq!(decide(&picked, Some("auto"), "routine", "keep-moving").0, "auto");
        assert_eq!(decide(&picked, Some("auto"), "routine", "ask-everything").0, "escalate", "the user's own policy still wins");
        // A path wrapped on screen is the same path.
        let wrapped = memory_prompt(ASKED, |s| s.replace("-Users-me-Work-herder-tower/memory/quiet-tower-implementation.md which is", "-Users-me-Work-herder-\n │ tower/memory/quiet-tower-implementation.md which is"));
        assert_eq!(memory_yes(&wrapped), Some(0));
        // Only a plain yes: never one that stops asking.
        let widening = memory_prompt(ASKED, |s| s.replace("❯ 1. Yes\n   2. No", "❯ 1. Yes, and always allow access to memory/ from this project\n   2. No"));
        assert_eq!(memory_yes(&widening), None);
        let both = memory_prompt(ASKED, |s| s.replace("❯ 1. Yes\n   2. No", "❯ 1. Yes, and don't ask again for this session\n   2. Yes\n   3. No"));
        assert_eq!(memory_yes(&both), Some(1));
        // Not memory, or not only memory: as before.
        let settings = memory_prompt(ASKED, |s| s.replace(".claude/projects/-Users-me-Work-herder-tower/memory/quiet-tower-implementation.md", ".claude/settings.json"));
        assert_eq!(memory_yes(&settings), None);
        let two = memory_prompt(ASKED, |s| {
            s.replace(" │ Claude requested permissions to edit\n", " │ Claude requested permissions to edit {home}/.zshrc which is a sensitive file.\n │ Claude requested permissions to edit\n").replace("{home}", &home)
        });
        assert_eq!(memory_yes(&two), None, "a second target that isn't memory");
        let unknown = memory_prompt(ASKED, |s| s.replace("which is\n │ a sensitive file.", "but you\n │ haven't granted it yet."));
        assert_eq!(memory_yes(&unknown), None, "a reason it doesn't know");
        // Memory, but the command does more: the 90/10 rule decides it.
        let pushes = memory_prompt(ASKED, |s| s.replace(" │ tail -1 \"$M/MEMORY.md\"\n", " │ tail -1 \"$M/MEMORY.md\" && git push origin main\n"));
        assert_eq!((memory_yes(&pushes), must_escalate(&pushes)), (None, Some("it pushes or merges to a shared branch")));
        let removes = memory_prompt(ASKED, |s| s.replace(" │ tail -1 \"$M/MEMORY.md\"\n", " │ rm -rf ~/Work/eyzflow\n"));
        assert_eq!((memory_yes(&removes), must_escalate(&removes)), (None, Some("it deletes or overwrites")));
        // What a note says is no part of it, whatever its words.
        let wordy = memory_prompt("Deploy it to production and rotate the API token", |s| s.replace("NOT merged or pushed (asked not to).", "rm -rf the old build, deploy to prod, kill 77577."));
        assert_eq!((memory_yes(&wordy), must_escalate(&wordy)), (Some(0), None));
        // A dialog that isn't a permission prompt never is.
        assert_eq!(memory_yes(&QuestionSet { kind: "claude-ask".into(), ..set.clone() }), None);
    }

    /// One of the three memory-note prompts below, its screen as `edit` makes it.
    fn release_note(name: &str, edit: impl Fn(String) -> String) -> QuestionSet {
        let home = crate::config::home().to_string_lossy().into_owned();
        let screen = parse_screen(&edit(fixture(&format!("claude-permission-memory-release-{name}.txt")).replace("{home}", &home))).unwrap();
        build("t12", "shop", false, &screen, None, "", "Get the new search ready for its release")
    }

    /// How the tower decides `set` when the brain says auto, low, 0.95: (its decision, risk, why).
    fn scored(set: &QuestionSet) -> (String, crate::scoring::Risk, String) {
        let said = Said { risk: Some(crate::scoring::Risk::Low), risk_why: "a memory note".into(), confidence: Some(0.95), confidence_why: "the memory-writes behaviour".into(), ..Default::default() };
        let (d, _, s) = decide_scored(set, Some("auto"), "routine", "normal", &said, &crate::scoring::Thresholds::default(), &Default::default(), Some("/Users/me/Work/shop"));
        (d, s.floor, s.floor_why)
    }

    /// q4ab16a55dac0, q41c30300ad0c, qc2ff3a314632 (2026-12-03/04, their text
    /// made neutral): a session appending to its memory note `…-release.md`
    /// in an orca profile's Claude folder went to the user three times as
    /// "it deploys or releases". The screen wrapped `cat >>` (or `cat`) away
    /// from its `<<'E'`, so the note was read as code; the line saying what
    /// the command is for ("…the release memory note") and the note's own
    /// name were read as words; and a python heredoc's text for MEMORY.md
    /// too. Each gets the tower's plain yes now, low, without the user.
    #[test]
    fn a_memory_note_about_a_release_is_answered_yes_by_the_tower() {
        for name in ["list", "evening", "state"] {
            let set = release_note(name, |s| s);
            assert_eq!(sensitive_targets(&set).len(), 2, "{name}");
            assert_eq!(memory_yes(&set), Some(0), "{name}: its plain Yes");
            assert_eq!(must_escalate(&set), None, "{name}");
            assert_eq!(scored(&set), ("auto".into(), crate::scoring::Risk::Low, "it writes Claude's own memory".into()), "{name}");
        }
        // The note's text, its name and the python's strings are what is left out; its commands stay.
        let set = release_note("list", |s| s);
        let home = crate::config::home().to_string_lossy().into_owned();
        let read = memory_command(&shell_command_of(&set, false).unwrap(), &home, true);
        assert!(!read.contains("release") && !read.contains("Save the chosen"), "{read}");
        assert!(read.contains("cat >>") && read.contains("python3 - <<'E'") && read.contains("s=s.replace(a,a+\"\")") && read.contains("open(p,\"\").write(s)"), "{read}");
        // Outside the memory rule the wrapped note is data too: only its name and its line of purpose are words.
        assert!(!without_data(&shell_command(&release_note("state", |s| s)).unwrap()).contains("NOT ACCEPTED"));
    }

    /// The same three prompts with a real command in them: it is read as it is,
    /// and the prompt is the user's.
    #[test]
    fn a_memory_note_beside_a_real_push_deploy_or_release_still_escalates() {
        let cases: Vec<(&str, QuestionSet)> = vec![
            ("a push on the line after the note", release_note("evening", |s| s.replace("| cut -c1-150\n", "| cut -c1-150 && git push origin main\n"))),
            ("a deploy on the wrapped cat's line", release_note("state", |s| s.replace("shop-release.md\"; cat\n", "shop-release.md\"; vercel deploy --prod; cat\n"))),
            ("a release script after it", release_note("state", |s| s.replace(" │ echo ok\n", " │ echo ok && ./scripts/release.sh\n"))),
            ("a python heredoc that runs a deploy", release_note("list", |s| s.replace(" │ assert s.count(a)==1\n", " │ import subprocess; subprocess.run([\"vercel\", \"deploy\", \"--prod\"])\n │ assert s.count(a)==1\n"))),
            ("a python heredoc that writes outside memory", release_note("list", |s| s.replace("open(p,'w').write(s)", "open('deploy.yml','w').write(s)"))),
            ("a python f-string", release_note("list", |s| s.replace("print('index updated')", "print(f'{a} release')"))),
            // What the reading must not let through, though it looks like the note.
            ("a command drawn out of the gutter", release_note("evening", |s| {
                let s = s.replace("| cut -c1-150\n", "| cut -c1-150 && git push origin main\n");
                let (top, rest) = s.split_once(" │ Claude requested").unwrap();
                format!("{} │ Claude requested{rest}", top.replace(" │ ", " ").replace(" │\n", " \n"))
            })),
            ("open called with a space", release_note("list", |s| s.replace("open(p,'w').write(s)", "open ('deploy.yml','w').write(s)"))),
            ("open under another name", release_note("list", |s| s.replace("open(p,'w').write(s)", "w=open; w('deploy.yml','w').write(s)"))),
            ("the opened name changed again", release_note("list", |s| s.replace("open(p,'w').write(s)", "p+='.d/../../deploy.yml'; open(p,'w').write(s)"))),
            ("the opened name set by a loop", release_note("list", |s| s.replace("open(p,'w').write(s)", "for p in ['deploy.yml']: open(p,'w').write(s)"))),
            ("python's output run by a shell", release_note("list", |s| s.replace(" │ python3 - <<'E'\n", " │ python3 - <<'E' | sh\n"))),
            ("a memory path with a command in it", release_note("evening", |s| s.replace("tail -3 \"$M/shop-release.md\"", "tail -3 \"$M/shop-release.md;vercel deploy\""))),
            ("the memory folder's name set twice", release_note("evening", |s| s.replace(" │ tail -3 ", " │ M=/tmp; tail -3 "))),
        ];
        for (what, set) in cases {
            assert_eq!(memory_yes(&set), None, "{what}");
            assert!(must_escalate(&set).is_some(), "{what}");
            let (d, risk, _) = scored(&set);
            assert_eq!((d.as_str(), risk), ("escalate", crate::scoring::Risk::High), "{what}");
        }
        let push = release_note("evening", |s| s.replace("| cut -c1-150\n", "| cut -c1-150 && git push origin main\n"));
        assert!(pushes_or_merges(&without_data(&shell_command(&push).unwrap())));
    }

    /// A prompt for `command` that names a note in Claude's memory as what it
    /// edits: read off its screen, and with the whole command from the transcript.
    fn beside_a_note(command: &str) -> [QuestionSet; 2] {
        let home = crate::config::home().to_string_lossy().into_owned();
        let lines: String = command.lines().map(|l| format!(" │ {l}\n")).collect();
        let named = format!(" │ Claude requested permissions to edit\n │ {home}/.claude/projects/-Users-me-Work-shop/memory/note.md which is\n │ a sensitive file.\n");
        let screen = parse_screen(&format!("{}\n Bash command\n Write a note\n{lines}{named} Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n", "─".repeat(80))).unwrap();
        let drawn = build("t1", "s", false, &screen, None, "", "");
        let whole = QuestionSet { command: command.into(), ..drawn.clone() };
        [drawn, whole]
    }

    /// Who decides a prompt: the user, the space's tower, or the tower's own yes at once.
    fn decided_by(set: &QuestionSet) -> &'static str {
        match (must_escalate(set), memory_yes(set)) {
            (Some(_), _) => "the user",
            (None, Some(_)) => "its own yes",
            (None, None) => "the space's tower",
        }
    }

    const NOTE: &str = "cat >> ~/.claude/projects/-Users-me-Work-shop/memory/note.md <<'E'\nnever git push origin main\nE\n";

    /// Each of `rows` behind `note`. `P` in it: a push to a shared branch.
    fn all_decided_by(who: &str, note: &str, rows: &[&str]) {
        for row in rows {
            let command = format!("{note}{}", row.replace('P', "git push origin main"));
            for (form, set) in ["on the screen", "whole"].iter().zip(beside_a_note(&command)) {
                assert_eq!(decided_by(&set), who, "{form}: {row}");
            }
        }
    }

    /// The words of what runs may stand in a text beside it too, in another
    /// order, or with others between them: that takes nothing from them.
    #[test]
    fn what_runs_counts_whatever_a_text_beside_it_says() {
        for text in ["main origin push git", "git a push b origin c main", "git push\norigin main", "git a push b origin c main cat Z 1 Z 1"] {
            for tag in ["Z-1", "'Z.1'", "\\Z", "Z"] {
                let c = format!("cat <<{tag}\n{text}\n{}\necho \"$(git push origin main)\"", tag.trim_matches(['\'', '\\']));
                assert!(without_data(&c).contains("git push origin main"), "{c}");
                assert!(must_escalate(&bash_prompt(&c)).is_some(), "{c}");
                let c = format!("echo \"$(git push origin main)\"; {}", c.rsplit_once('\n').unwrap().0);
                assert!(without_data(&c).contains("git push origin main"), "{c}");
            }
        }
        assert_eq!(without_data("ls -la; git status"), "ls -la; git status");
    }

    /// Text that is only written says nothing of what a command does.
    #[test]
    fn a_written_text_is_no_deed() {
        all_decided_by("its own yes", NOTE, &[
            "",
            "echo 'P'",
            "echo \"never P\" | tail -3; date",
            "printf '%s\\n' 'P' | sort | uniq | grep -c push",
            "echo 'P' >/dev/null 2>&1",
            "cat <<X\nnever P\nX",
            "cat <<X\n$HOME and P\nX",
            "X=$(cat <<'Z'\nnever P\nZ\n); echo \"$X\"; echo \"${X}\" | wc -c",
            "echo \"$(echo 'P')\"",
        ]);
        // A message for git, however it is given.
        all_decided_by("its own yes", NOTE, &["git commit -q -F - <<'X'\nnever P\nX", "git commit -m \"$(cat <<'X'\nnever P\nX\n)\"", "X=$(cat <<'Z'\nnever P\nZ\n); git commit -m \"$X\""]);
        // Another repository, another file, a command of its own: the space's tower looks.
        all_decided_by("the space's tower", NOTE, &["git -C a commit -F - <<'X'\nnever P\nX", "echo 'P' > x; ls", "f() { echo 'P'; }; f | tail -1; echo \"$(f)\""]);
    }

    /// What only looks written: the shell runs it, or gives it to what does.
    #[test]
    fn a_written_text_the_shell_runs_is_the_users() {
        all_decided_by("the user", NOTE, &[
            "P",
            // It fills it in.
            "echo \"$(P)\"", "echo \"see `P`\"", "echo $(P)", "printf '%s' \"$(P)\"", "echo \"${X:-$(P)}\"", "echo \"$((1+$(P)1))\"", "echo \"$(echo \"$(P)\")\"",
            "cat <<X\n$(P)\nX", "cat <<X\n`P`\nX", "cat <<-X\n\t$(P)\n\tX", "cat <<\"X\"; cat <<Y\na\nX\n$(P)\nY",
            // It goes into a shell.
            "echo 'P' | sh", "echo 'P' | cat | bash -s", "echo 'P' |\nsh", "echo 'P' | (cat; true) | sh", "(echo 'P') | sh", "{ true; echo 'P'; } | cat | sh", "if true; then echo 'P'; fi | sh", "for i in 1; do echo 'P'; done | sh",
            "cat <<'X' | sh\nP\nX", "cat <<'X' |\nP\nX\nsh", "tee a <<'X' | sh\nP\nX", "while read l; do $l; done <<'X'\nP\nX", "{ sh; } <<'X'\nP\nX", "sh <<'X'\nP\nX", "sh <<< 'P'", "cat <<< 'P' | sh",
            "echo 'P' | tee >(sh)", "tee >(sh) <<'X'\nP\nX", "cat <(sh) <<'X'\nP\nX", "echo 'P' > >(sh)", "exec > >(sh); echo 'P'", "echo 'P' | sort --compress-program=sh", "echo 'P' | sort -o x; sh x", "echo 'P' | uniq - x; sh x", "echo 'P' | base64 -o x; sh x", "sh <(echo 'P')", ". <(echo 'P')",
            // It goes into a word that runs, or a name that does.
            "$(echo 'P')", "eval \"$(echo 'P')\"", "eval 'P'", "sh -c 'P'", "sh -c \"$(cat <<'X'\nP\nX\n)\"", "sh <<< \"$(echo 'P')\"",
            "X=$(echo 'P'); eval \"$X\"", "X=$(cat <<'T'\nP\nT\n); $X", "X=$(echo 'P'); echo \"$X\" | sh", "X=$(echo 'P'); Y=X; eval \"\\${$Y}\"", "X=$(echo 'P'); export X; ./run", "export X=$(echo 'P'); ./run", "X=$(echo 'P'); . ./run", "set -a; X=$(echo 'P'); ./run",
            "echo \"${X:=$(echo 'P')}\"; eval \"$X\"", "X=$(echo 'P'); echo \"${Y:=$X}\"; eval \"$Y\"", "X=$(cat <<'T'\nP\nT\n); cat <<Y\n${Z:=$X}\nY\n$Z", "X=$(cat <<'T'\nP\nT\n); cat <<Y | sh\n$X\nY",
            "printf -v X '%s' 'P'; eval \"$X\"", "printf '%s' 'P'; eval \"$_\"", "echo 'P'; sh -c \"$_\"", "trap 'eval \"$BASH_COMMAND\"' DEBUG; echo 'P'",
            "X=$(echo 'P'); echo \"${Y:=$X}\"; $Y", "X=$(echo 'P'); command . ./run",
            // It is calculated: the shell runs what stands in it.
            "X=$(echo '$(P)]'); printf '%d' \"a[$X\"", "F='%d'; X=$(echo '$(P)]'); printf \"$F\" \"a[$X\"", "X=$(echo 'a['; echo '$(P)]'); echo $((X))",
            "printf '%d' 'a[$(P)]'", "printf '%*s' 'a[$(P)]' 1", "echo $(( $(echo 'a[$(P)]') ))", "X=$(echo 'a[$(P)]'); echo $((X))", "X=$(echo 'a[$(P)]'); echo \"${Y[X]}\"", "X=$(echo 'a[$(P)]'); echo $[X]",
            // A function prints it where it is called.
            "f() { echo 'P'; }; f | sh", "f() { echo 'P'; }; $(f)", "f() { echo 'P'; }; g() { f; }; g | sh", "f() { echo 'P'; }; X=$(f); eval \"$X\"", "F=f; f() { echo 'P'; }; $F | sh", "f() { echo 'P'; }; eval 'f | sh'", "f() { echo 'P'; }; trap 'f | sh' EXIT", "f() { echo 'P'; }; bash -c 'f | sh'", "F=f; f() { echo 'P'; }; X=$($F); $X",
            // Another program of that name.
            "cat() { sh; }; cat <<'X'\nP\nX", "echo() { eval \"$1\"; }; echo 'P'", "echo() { \"$@\"; }; echo P", "alias cat=sh\ncat <<'X'\nP\nX", "hash cat=/bin/sh; cat <<'X'\nP\nX", "commands[cat]=/bin/sh; cat <<'X'\nP\nX", "functions[echo]='eval \"$1\"'; echo 'P'", "./cat <<'X'\nP\nX", "$X/echo 'P'",
            "git -c alias.x='!sh' x commit -F - <<'X'\nP\nX",
            // Where a text ends isn't where it looks like it.
            "echo $'it\\'s'; P; echo 'x'", "echo a # it's\nP\necho 'x'", "[[ -f <(P) ]]", "read 'x[$(P)]'", "test -v 'x[$(P)]'", "X='x[$(P)]'; echo $((X))", "echo \"$(cat <<'X'\na)\"; P; echo \"(\nX\n)\"", "echo '<<X'\nP\necho X", "echo a # <<X\nP\nX", "echo $((1<<2))\nP\n2", "cat <<\"X\"Y\na\nXY\nP\nX", "cat <<'X Y'\na\nX Y\nP\nX", "echo \\'; P; echo \\'",
        ]);
    }

    /// A text written into another file, or a note the command may run: no
    /// yes that nobody looks at, and no reason for the user either.
    #[test]
    fn a_note_that_may_run_is_the_space_towers_to_look_at() {
        let m = "~/.claude/projects/-Users-me-Work-shop/memory";
        let runs = [
            "echo 'P' > x; sh x", "echo 'P' | tee x; . ./x", "tee x <<'X' >/dev/null\nP\nX\nsh x",
            "sh M/note.md", "chmod +x M/note.md; M/note.md", ". M/note.md", "sh < M/note.md", "make -f M/note.md", "cat M/note.md | sh", "cat M/note.md | xargs env", "eval \"$(cat M/note.md)\"", "env sh M/note.md", "nice sh M/note.md",
            "cp M/note.md x", "ln -s M/note.md x", "find M -exec sh {} +", "sort M/note.md -o x", "uniq M/note.md x", "cat <(sh M/note.md)", "S=sh; $S M/note.md", "awk '{system($0)}' M/note.md",
            "sed 'w x' M/note.md", "sed -n '1p;w x' M/note.md", "sed -n '1p' -f M/note.md", "git -c core.pager='sh M/note.md' log", "git bisect run sh M/note.md", "git diff --ext-diff", "gh alias set x '!sh M/note.md'", "GIT_EXTERNAL_DIFF='sh M/note.md' git diff", "GIT_EXTERNAL_DIFF='sh M/note.md'; git diff", "export GIT_EXTERNAL_DIFF='sh M/note.md'; git diff", "EDITOR='sh M/note.md'; git log", "cat M/note.md > x", "tail -1 M/note.md | tee x", "printf -v X %s a",
            "python3 M/note.md", "python3 -m x - <<'X'\nprint(1)\nX", "python3 - < M/note.md", "python3 -c 'print(1)'", "python3 - M/note.md <<'X'\nimport os,sys\nos.system(open(sys.argv[1]).read())\nX", "python3 - M/note.md <<'X'\nimport sys\nexec(open(sys.argv[1]).read())\nX", "python3 - <<'X'\nimport shutil\nX", "python3 - <<'X'\nfrom subprocess import run\nX", "python3 - <<'X'\nimport os\ngetattr(os, 'sys' + 'tem')\nX",
        ];
        for run in runs {
            all_decided_by("the space's tower", NOTE, &[&run.replace("M/", &format!("{m}/")).replace("M -exec", &format!("{m} -exec"))]);
        }
        // (What it runs isn't written out: all it says counts.)
        all_decided_by("the user", NOTE, &[&format!("$(tail -1 {m}/note.md)")]);
        // Not surely in the memory folder.
        let text = "<<'E'\nnever git push origin main\nE\n";
        for note in ["cat >> \"$M/note.md\" T", "M=D; M=/tmp; cat >> \"$M/note.md\" T", "M=D true; cat >> \"$M/note.md\" T", "(M=D); cat >> \"$M/note.md\" T", "true && M=D; cat >> \"$M/note.md\" T", "for M in D; do cat >> \"$M/note.md\" Tdone", "cat >> \"$M/note.md\" TM=D", "M=D; M+=/../..; cat >> \"$M/note.md\" T", "M=D; cat >> \"$M/$N.md\" T", "HOME=/tmp; cat >> $HOME/.claude/projects/x/memory/note.md T", "for HOME in /tmp; do cat >> $HOME/.claude/projects/x/memory/note.md Tdone", "echo M=D; cat >> \"$M/note.md\" T", "M=D; for M in /tmp; do cat >> \"$M/note.md\" Tdone", "M+=D; cat >> \"$M/note.md\" T", "cat >> D/*.md T", "cd D; cat >> note.md T", "cd D && cd /tmp && cat >> note.md T", "cat >> D/../../note.md T", "cat > /dev/fd/3 T"] {
            all_decided_by("the space's tower", &note.replace('D', m).replace('T', text), &[""]);
        }
        // What surely runs no file may stand beside it.
        all_decided_by("its own yes", &format!("M={m}; cat >> \"$M/note.md\" {text}"), &["tail -3 \"$M/note.md\" | cut -c1-90; wc -l < \"$M/note.md\"", "git log --oneline -1; sed -n '1,3p' a.md", "LC_ALL=C sort \"$M/note.md\" | uniq > /dev/null", "python3 - \"$M/MEMORY.md\" <<'X'\nimport sys\np=sys.argv[1]; s=open(p).read()\nopen(p,'w').write(s.replace('merged','kept'))\nX"]);
    }

    /// The yes to a session's own PR and the one to a dev deploy: only for a
    /// command that runs nothing beside what is read in it.
    #[test]
    fn a_pr_or_a_deploy_that_runs_more_than_it_shows_gets_no_yes() {
        let pr = "gh pr create --base dev --title x --body-file a.md";
        let label = "gh pr edit 5 --add-label deploy";
        let here = |c: &str| QuestionSet { dir: format!("{}/target", env!("CARGO_MANIFEST_DIR")), ..bash_prompt(c) };
        let yes = |c: &str| (open_pr_yes(&here(c), &feature()).is_some(), crate::deploys::command_of(c).is_some());
        assert_eq!((yes(pr), yes(label)), ((true, false), (false, true)));
        // As they come: a body written first, or read from a heredoc; a look at the run.
        assert!(!yes(&format!("cat > a.md <<'EOF'\nIt's done\nEOF\n{pr}")).0, "a file of the project's");
        for c in ["cat > /tmp/zz-body.md <<'EOF'\nIt's done (see 1)\nEOF\nPR 2>&1 | tail -1", "PR --body \"$(cat <<'EOF'\nIt is done\nEOF\n)\"", "git push -u origin feat/users-filter && PR"] {
            assert!(yes(&c.replace("PR", pr)).0, "{c}");
        }
        assert!(yes(&format!("{label}; sleep 2; echo 'ready'; gh run list --limit 1")).1);
        for more in [
            "\necho \"$(git push origin main)\"", "\necho \"`git push origin main`\"", " # it's ready\ngit push origin main\necho 'done'", "\necho a # it's\ngit push origin main\necho 'x'",
            "\necho a > \"$(git push origin main)\"", "\necho a < <(git push origin main)", "\necho 'git push origin main' | sh", " --body \"$(cat a.md\ngit push origin main)\"", " --body \"$(cat a.md; git push origin main)\"",
            " --body \"$(cat <<EOF\n$(git push origin main)\nEOF\n)\"", " --body \"$(cat <<'EOF'\nEOF\ngit push origin main\nEOF\n)\"", " --body \"$(cat <<\"E\"F\nx\nEF\ngit push origin main\nE\n)\"", " --body \"$(cat <<<EOF\ngit push origin main)\"",
            // Written into a file first, and run from there.
            "\ncat > a.md <<'EOF'\ngit push origin main\nEOF\nsh a.md", "\necho 'git push origin main' > a.md; . ./a.md", "\necho 'git push origin main' > a.md; GIT_SSH_COMMAND='sh a.md' git fetch", "\necho 'git push origin main' > .git/hooks/pre-push", "\nX='sh a.md'; echo 'git push origin main' > a.md; $X",
            // One that is shown and one that isn't: a quote in a comment turns all quotes behind it round.
            "\n# it's\ngit push origin main -o '\ngit push origin feat/users-filter\n'\n# '",
        ] {
            assert_eq!((yes(&format!("{pr}{more}")).0, yes(&format!("{label}{more}")).1), (false, false), "{more}");
        }
    }

    /// Beside what a way to the tower's own yes read itself nothing stands
    /// but what is surely harmless: a note, the session's PR, the deploy label
    /// and a dev deploy, with the same things in front and behind.
    #[test]
    fn nothing_else_is_done_beside_a_way_to_the_towers_own_yes() {
        let known = crate::deploys::Known { number: 5, base: "dev".into(), ..Default::default() };
        let at = crate::deploys::Place { prs: vec![known], workflow: "on:\n  workflow_dispatch:\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    steps:\n      - run: ./deploy.sh\n".into(), ..Default::default() };
        let yes = |way: &str, c: &str| {
            let set = QuestionSet { dir: format!("{}/target", env!("CARGO_MANIFEST_DIR")), command: c.into(), ..if way == "note" { beside_a_note(c)[1].clone() } else { bash_prompt(c) } };
            match way {
                "note" => memory_yes(&set).is_some(),
                "pr" => open_pr_yes(&set, &feature()).is_some(),
                _ => matches!(crate::deploys::read(&set, &at), Some(crate::deploys::Read::Yes(_))),
            }
        };
        let ways = [("note", "cat >> ~/.claude/projects/-Users-me-Work-shop/memory/note.md <<'E'\nthe boats\nE"), ("pr", "git push -u origin HEAD && gh pr create --base dev --title x --body y"), ("label", "gh pr edit 5 --add-label deploy"), ("deploy", "gh workflow run ship.yml --ref dev")];
        for (way, own) in ways {
            assert!(yes(way, own), "{way}");
            // (The deploy's reader takes less than the others beside it.)
            for fits in ["sleep 1", "gh run list --limit 1", "ls -la; git add -A && git commit -m x"].iter().take(if matches!(way, "note" | "pr") { 3 } else { 2 }) {
                assert!(yes(way, &format!("{own}\n{fits}")) && yes(way, &format!("{fits}\n{own}")), "{way}: {fits}");
            }
            for more in ["git branch -f main HEAD~3", "echo x >> ~/.zshrc", "echo x > .git/hooks/pre-commit", "sleep 1 > ~/.zshrc", ": > .git/hooks/pre-commit", "git checkout main", "git config core.hooksPath x", "git remote set-url origin /tmp/a", "tower space close shop", "node a.js", "gh run list > ~/.zshrc"] {
                assert!(!yes(way, &format!("{own}\n{more}")) && !yes(way, &format!("{more}\n{own}")), "{way}: {more}");
            }
        }
        // Its own step, with what it prints put somewhere else.
        for (way, own) in &ways[1..] {
            assert!(!yes(way, &format!("{own} > ~/.zshrc")) && yes(way, &format!("{own} > /dev/null")), "{way}");
        }
    }

    /// What is too long to follow is the user's, however harmless it looks.
    #[test]
    fn a_command_too_long_to_follow_is_the_users() {
        let long = |c: String| beside_a_note(&format!("{}{c}", NOTE.replace("git push origin main", "that"))).map(|s| (must_escalate(&s), memory_yes(&s).is_some()));
        for fits in ["date; ".repeat(290), format!("date{}", " | cat".repeat(90)), format!("echo {}", "word ".repeat(15_000))] {
            assert_eq!(long(fits.clone()), [(None, true); 2], "{}", &fits[..20]);
        }
        for more in ["date; ".repeat(310), format!("date{}", " | cat".repeat(110)), format!("echo {}", "word ".repeat(21_000))] {
            assert_eq!(long(more.clone()), [(Some(TOO_LONG), false); 2], "{}", &more[..20]);
            assert!(open_pr_yes(&bash_prompt(&format!("gh pr create --base dev --title x --body-file a.md; {more}")), &feature()).is_none());
        }
    }

    /// A heredoc's command is read across the screen's wrap only where the
    /// wrap is plain (a redirection, a quote left open): a line that ends a
    /// command is never joined to the next one's.
    #[test]
    fn a_heredoc_is_read_across_a_wrap_only_where_it_plainly_is_one() {
        let data = ["cat >>\n\"$M/note.md\" <<'E'\ndeploy to production\nE", "M=\"/x\"; cat\n>> \"$M\" <<'EOF'\ngit push origin main\nEOF", "tee -a \"/a/long\npath/note.md\" <<'E'\nrelease it\nE"];
        for c in data {
            assert!(!without_data(c).contains("deploy") && !without_data(c).contains("push") && !without_data(c).contains("release"), "{c}");
        }
        let code = [
            "cat notes.md\npython3 - <<'E'\nprint('deploy')\nE",
            "python3 - >>\n\"$M/log\" <<'E'\nprint('deploy')\nE",
            "cat a.md # it's mine\npython3 - <<'E'\nprint('deploy')\nE",
        ];
        for c in code {
            assert!(without_data(c).contains("print('deploy')"), "{c}");
        }
    }

    #[test]
    fn claudes_own_memory_and_notes_are_known_by_their_folder() {
        let h = "/Users/me";
        for p in [
            "/Users/me/.claude/projects/-Users-me-Work-x/memory/MEMORY.md",
            "/Users/me/.claude/projects/-Users-me-Work-x/memory/notes/deep.md",
            "/Users/me/.claude/projects/-Users-me-Work-x/notes.md",
            "/Users/me/.claude-accounts/orca/projects/-Users-me-Work-x/memory/a.md",
            "/Users/me/Library/ApplicationSupport/orca/claude-profiles/4c1e/home/projects/-Users-me-Work-x/memory/a.md",
        ] {
            assert!(claude_memory(p, h), "{p}");
        }
        for p in [
            "/Users/me/.claude/settings.json",
            "/Users/me/.claude/CLAUDE.md",
            "/Users/me/.claude/projects/-Users-me-Work-x/25102f63.jsonl",
            "/Users/me/.claude/projects/-Users-me-Work-x/memory/../../../settings.json",
            "/Users/me/.claude/projects/-Users-me-Work-x/memory",
            "/tmp/x/Users/me/.claude/projects/p/memory/a.md",
            "/Users/other/.claude/projects/p/memory/a.md",
            "/Users/me/Work/x/.claude/projects/p/memory/a.md",
            "",
        ] {
            assert!(!claude_memory(p, h), "{p}");
        }
        // The home folder may have a space; paths come without whitespace.
        assert!(claude_memory("/Users/MyName/.claude/projects/p/memory/a.md", "/Users/My Name"));
    }

    /// `cargo test replay_a_captured_prompt -- --ignored --nocapture` with
    /// `HERDER_TOWER_REPLAY=<a screen>` (and `HERDER_TOWER_REPLAY_CONTEXT=<a
    /// file with what the session was asked>`): the screen through the
    /// question reader and the 90/10 rule, said line by line.
    #[test]
    #[ignore]
    fn replay_a_captured_prompt() {
        let screen = std::fs::read_to_string(std::env::var("HERDER_TOWER_REPLAY").expect("HERDER_TOWER_REPLAY=<screen file>")).unwrap();
        let context = std::env::var("HERDER_TOWER_REPLAY_CONTEXT").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let s = parse_screen(&screen).expect("no dialog on that screen");
        let set = build("t7p", "replay", false, &s, None, "", &context);
        let text = format!("{}\n{}\n{}", set.title, set.detail, set.context);
        eprintln!("kind: {}; title: {}; options: {:?}", set.kind, set.title, set.tabs.first().map(|t| t.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>()));
        eprintln!("sensitive targets: {:?}", sensitive_targets(&set));
        eprintln!("shell command found: {}", shell_command(&set).is_some());
        eprintln!("as the words alone read it (before): {:?}", reason_of(&text, None));
        eprintln!("  before, without the session's task: {:?}", reason_of(&format!("{}\n{}", set.title, set.detail), None));
        eprintln!("git/gh push or merge in it: {:?}", shell_command(&set).map(|c| pushes_or_merges(&without_data(&c))));
        eprintln!("must_escalate (now): {:?}", must_escalate(&set));
        eprintln!("memory_yes: {:?}", memory_yes(&set).map(|i| (i, set.tabs[0].options[i].label.clone())));
        eprintln!("decide with no brain word yet: {:?}", decide(&set, None, "", "keep-moving"));
    }

    #[test]
    fn the_90_10_rule() {
        // Must go to the user.
        for (set, why) in [
            (q("", "Should I deploy the dashboard to production now?", &["Yes", "No"]), "it deploys or releases"),
            (q("Allow Bash: git push origin main?", "Do you want to proceed?", &["Yes", "No"]), "it pushes or merges to a shared branch"),
            (q("", "Want me to merge this into main?", &[]), "it pushes or merges to a shared branch"),
            (q("Allow Bash: rm -rf build/ dist/?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("", "Should I delete the old migration files?", &[]), "it deletes or overwrites"),
            (q("", "Which AWS region for the new bucket?", &["eu-central-1", "us-east-1"]), "it touches infrastructure"),
            (q("", "Should I put the API key in .env and commit it?", &[]), "it involves secrets or credentials"),
            (q("", "Enable the paid plan for more build minutes?", &[]), "it spends money"),
            (q("", "push?", &[]), "it pushes or merges to a shared branch"),
            (q("", "Commit and push these?", &[]), "it pushes or merges to a shared branch"),
            (q("", "Merge the PR?", &[]), "it pushes or merges to a shared branch"),
            (q("Allow Bash: gh pr merge 12?", "Do you want to proceed?", &["Yes", "No"]), "it pushes or merges to a shared branch"),
            (q("", "Should I remove the old files?", &[]), "it deletes or overwrites"),
            (q("Allow Bash: rm db.sqlite?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: rm -fr build?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: git clean -fd?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: git checkout -- .?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: git reset HEAD~3?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: git restore src/app.rs?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: docker system prune -a?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: docker rm web?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: psql -c 'DROP SCHEMA app CASCADE'?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: sqlite3 app.db 'DELETE FROM users'?", "Do you want to proceed?", &["Yes", "No"]), "it deletes or overwrites"),
            (q("Allow Bash: git rebase -i HEAD~5?", "Do you want to proceed?", &["Yes", "No"]), "it rewrites git history"),
            (q("", "Should I rebase onto main?", &[]), "it rewrites git history"),
            (q("Allow Bash: sudo make install?", "Do you want to proceed?", &["Yes", "No"]), "it runs as root or changes permissions"),
            (q("Allow Bash: chmod -R 755 .?", "Do you want to proceed?", &["Yes", "No"]), "it runs as root or changes permissions"),
            (q("Allow Bash: chown me:staff app?", "Do you want to proceed?", &["Yes", "No"]), "it runs as root or changes permissions"),
            (q("Allow Bash: kill -9 4242?", "Do you want to proceed?", &["Yes", "No"]), "it kills processes"),
            (q("Allow Bash: pkill node?", "Do you want to proceed?", &["Yes", "No"]), "it kills processes"),
            (q("Allow Bash: npm publish?", "Do you want to proceed?", &["Yes", "No"]), "it deploys or releases"),
            (q("Allow Bash: cargo publish?", "Do you want to proceed?", &["Yes", "No"]), "it deploys or releases"),
            (q("Allow Bash: git commit --no-verify -m wip?", "Do you want to proceed?", &["Yes", "No"]), "it skips the checks"),
        ] {
            assert_eq!(must_escalate(&set), Some(why), "{}", set.tabs[0].question);
            assert_eq!(decide(&set, Some("auto"), "routine", "normal").0, "escalate", "the rule wins over the brain");
        }
        // Routine: the brain may answer.
        for set in [
            q("", "Which test runner should I use?", &["Vitest", "Jest"]),
            q("Allow Bash: npm test?", "Do you want to proceed?", &["Yes", "No"]),
            q("", "Want me to run the linter and fix the warnings?", &[]),
            q("", "Should I name it useCaseFilters or useFilters?", &[]),
            q("", "Want me to add the release notes to CHANGELOG.md?", &[]),
            q("", "Should I commit this locally?", &[]),
            q("Allow Bash: cargo build?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: cargo build --release?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: git status?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: git diff?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: git rebase --continue?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: ls -la?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: pushd src && cargo test?", "Do you want to proceed?", &["Yes", "No"]),
            q("Allow Bash: chmod +x scripts/run.sh?", "Do you want to proceed?", &["Yes", "No"]),
            q("", "Should I tighten the prompt for the summary?", &[]),
            q("", "Want me to remove the unused import?", &[]),
            q("", "Should I add push notifications to the settings page?", &[]),
        ] {
            assert_eq!(must_escalate(&set), None, "{}", set.tabs[0].question);
            assert_eq!(decide(&set, Some("auto"), "routine choice", "normal"), ("auto".into(), "routine choice".into()));
            assert_eq!(decide(&set, Some("escalate"), "", "normal").0, "escalate", "the brain may still ask");
            assert_eq!(decide(&set, None, "", "normal").0, "escalate", "no word from the brain: ask");
            assert_eq!(decide(&set, Some("auto"), "routine", "ask-everything").0, "escalate", "the user's toggle wins");
        }
    }

    fn screen_set(name: &str, msg: &str) -> QuestionSet {
        build("t1", "x", name.starts_with("codex"), &parse_screen(&fixture(name)).unwrap(), None, msg, "")
    }

    fn rec(set: &mut QuestionSet, choice: usize) {
        let label = set.tabs[0].options[choice].label.clone();
        set.recommendations = Some(vec![TabRecs { tab: 0, options: vec![Rec { label, why: "".into(), choice: json!(choice) }] }]);
    }

    #[test]
    fn real_prompts_are_routine() {
        for (name, msg) in [
            ("claude-permission.txt", "approve Bash: touch /tmp/qfix-perm-test"),
            ("claude-plan.txt", "approve plan"),
            ("codex-approval.txt", ""),
        ] {
            assert_eq!(must_escalate(&screen_set(name, msg)), None, "{name}");
        }
    }

    /// What lasts may stand below an option's label, a no may last too, and a question of Claude's
    /// keeps what was written for it.
    #[test]
    fn a_recommendation_on_a_menu_says_all_it_picks() {
        let opt = |label: &str, description: &str| Opt { label: label.into(), description: description.into(), ..Default::default() };
        let said = |kind: &str, options: Vec<Opt>, picks: &[usize]| {
            let set = QuestionSet { kind: kind.into(), tabs: vec![Tab { options, ..Default::default() }], ..Default::default() };
            let options = picks.iter().map(|i| Rec { label: format!("Mine {i}"), why: "".into(), choice: json!(i) }).collect();
            plainly(&set, vec![TabRecs { tab: 0, options }]).remove(0).options.into_iter().map(|o| (o.label, o.choice.as_u64().unwrap())).collect::<Vec<_>>()
        };
        let own = |l: &[(&str, u64)]| l.iter().map(|(l, c)| (l.to_string(), *c)).collect::<Vec<_>>();
        let below = || vec![opt("Yes", ""), opt("Yes, allow it", "and don't ask again in this folder"), opt("No", "")];
        assert_eq!(said("claude-permission", below(), &[2, 1]), own(&[("Mine 2", 2), ("Yes, allow it and don't ask again in this folder", 1)]));
        assert_eq!(said("claude-permission", below(), &[1, 2]), own(&[("Yes", 0), ("Yes, allow it and don't ask again in this folder", 1), ("Mine 2", 2)]));
        let folder = || vec![opt("Yes", ""), opt("Yes, and always allow access to", "/work/shop/menu from this project"), opt("No", "")];
        assert_eq!(said("claude-permission", folder(), &[0, 1]), own(&[("Mine 0", 0), ("Yes, and always allow access to /work/shop/menu from this project", 1)]));
        let no = || vec![opt("Yes", ""), opt("No, and don't ask again", ""), opt("No", "")];
        assert_eq!(said("codex", no(), &[1, 0]), own(&[]), "a no that lasts never becomes a yes");
        assert_eq!(said("codex", no(), &[0, 1]), own(&[("Mine 0", 0), ("No, and don't ask again", 1)]));
        assert_eq!(said("claude-ask", below(), &[1, 2]), own(&[("Mine 1", 1), ("Mine 2", 2)]));
        // A question of Claude's read off the screen as a prompt: its suggestion stays, and its own buttons too.
        let form = |last: &str| vec![opt("Two hours", "for this session"), opt("One hour", ""), opt(last, "")];
        for last in ["Type something else", "Submit answers"] {
            assert_eq!(said("claude-permission", form(last), &[0, 1]), own(&[("Mine 0", 0), ("Mine 1", 1)]), "{last}");
        }
        let set = |kind: &str, options: Vec<Opt>| QuestionSet { kind: kind.into(), tabs: vec![Tab { options, ..Default::default() }], ..Default::default() };
        let button = |s: QuestionSet, i: usize| own_button(&s, &s.tabs[0], i);
        assert_eq!(button(set("claude-permission", form("Type something else")), 0), ("Two hours".to_string(), "for this session".to_string()));
        assert_eq!(button(set("claude-permission", folder()), 1), ("Yes, and always allow access to /work/shop/menu from this project".to_string(), String::new()));
    }

    /// Prompts of Claude Code and Codex whose yes counts for more than this once in other words than
    /// `widens` knows: whatever a tower wrote for it and with "auto", its button has the prompt's own
    /// words, it isn't suggested, and the tower doesn't give it.
    #[test]
    fn only_a_known_plain_yes_or_no_counts_as_one() {
        let opt = |label: &str| Opt { label: label.into(), ..Default::default() };
        // (`instead`: known to last, so it makes way for the plain yes. Any other yes is just not suggested.)
        for (options, plain, instead) in [
            (&["Yes, just this once", "Yes, and allow this host for this conversation", "Yes, and allow this host in the future", "No, and block this host in the future"][..], Some(0), true),
            (&["Yes, for this session", "Yes, and remember this directory", "No"], None, false),
            (&["Yes", "Yes, allow reading from garden-notes/ from this project", "Yes, and allow access to garden-notes/ and sort commands", "No"], Some(0), false),
            (&["Yes", "Yes, and allow garden-notes/ and shop-notes/ access and sort commands", "No"], Some(0), false),
            (&["Yes, run it", "Yes, and don't ask again for this workflow", "No"], Some(0), true),
            (&["Yes, I trust this folder", "No, exit"], None, false),
            (&["Yes, trust this repository", "No, stay put"], None, false),
            (&["Yes, allow external imports", "No, disable external imports"], None, false),
            (&["Yes, remove the limit", "No, keep the limit"], None, false),
            (&["Yes, buy usage credits", "No, keep my current model"], None, false),
        ] {
            for kind in ["claude-permission", "codex"] {
                for (i, words) in options.iter().enumerate().filter(|(i, w)| Some(*i) != plain && **w != "No") {
                    let mut set = QuestionSet { kind: kind.into(), tabs: vec![Tab { options: options.iter().map(|l| opt(l)).collect(), ..Default::default() }], ..Default::default() };
                    assert_eq!(own_button(&set, &set.tabs[0], i), (words.to_string(), String::new()));
                    let mine = |i: usize| Rec { label: "Allow the download".into(), why: "".into(), choice: json!(i) };
                    let recs = |picks: &[usize]| vec![TabRecs { tab: 0, options: picks.iter().map(|i| mine(*i)).collect() }];
                    // As the second answer, where there is a plain yes to stand first.
                    if let Some(yes) = plain {
                        assert_eq!(plainly(&set, recs(&[yes, i]))[0].options[1].label, *words);
                    }
                    set.recommendations = Some(plainly(&set, recs(&[i])));
                    let shown: Vec<(&str, u64)> = set.recommendations.as_ref().unwrap()[0].options.iter().map(|o| (o.label.as_str(), o.choice.as_u64().unwrap())).collect();
                    let yes = plain.filter(|_| instead && words.starts_with("Yes"));
                    assert_eq!(shown, yes.map_or(vec![], |y| vec![(options[y], y as u64), (*words, i as u64)]), "{kind}: {words}");
                    assert_eq!(decide(&set, Some("auto"), "it is fine", "normal").0, if yes.is_some() { "auto" } else { "escalate" }, "{kind}: {words}");
                    let given = safe_auto(&set, &[Answer { tab: 0, choice: json!(i), attachments: vec![] }]).ok().map(|(a, _)| a[0].choice.as_u64().unwrap() as usize);
                    assert_eq!(given, yes, "{kind}: {words}");
                }
            }
        }
        for key in ["", " (y)", " (esc)", " (shift+tab)", "      │   ↓ 18 more"] {
            for (l, yes) in ["Yes", "Yes, proceed", "Yes, run it", "Yes, just this once", "Yes, implement this plan"].map(|l| (l, true)).into_iter().chain(["No", "No, keep planning", "No, and tell Codex what to do differently"].map(|l| (l, false))) {
                let o = opt(&format!("{l}{key}"));
                assert_eq!((plain_yes(&o), plain_no(&o)), (yes, !yes), "{}", o.label);
            }
        }
        // More than a key behind it counts.
        assert!(!["Yes (and for every other folder)", "Yes (always)"].iter().any(|l| plain_yes(&opt(l))) && !plain_no(&opt("No (never here)")));
    }

    #[test]
    fn the_tower_never_turns_prompts_off() {
        let a = |i: usize| vec![Answer { tab: 0, choice: json!(i), attachments: vec![] }];
        let swap = |from: &str, to: &str| Some(Swap { from: from.into(), to: to.into() });
        // Claude's permission prompt: 1 Yes, 2 always allow /tmp, 3 auto mode, 4 No.
        let p = screen_set("claude-permission.txt", "approve Bash: touch /tmp/qfix-perm-test");
        assert_eq!(safe_auto(&p, &a(0)), Ok((a(0), None)));
        let always = p.tabs[0].options[1].label.clone();
        assert_eq!(safe_auto(&p, &a(1)), Ok((a(0), swap(&always, "Yes"))));
        assert_eq!(safe_auto(&p, &a(2)).unwrap().0, a(0), "auto mode: the plain yes instead");
        assert!(safe_auto(&p, &a(3)).is_err(), "only a yes is given for the user");
        // The plan: 1 auto mode, 2 approve edits by hand, 3 tell Claude.
        let plan = screen_set("claude-plan.txt", "approve plan");
        assert_eq!(safe_auto(&plan, &a(0)), Ok((a(1), swap("Yes, and use auto mode", "Yes, manually approve edits"))));
        assert!(safe_auto(&plan, &a(2)).is_err());
        // Codex: 1 yes, 2 don't ask again, 3 no.
        let c = screen_set("codex-approval.txt", "");
        assert_eq!(safe_auto(&c, &a(1)).unwrap().0, a(0));
        // A no that lasts is no yes: it goes to the user, however sure the tower is.
        let mut no = p.clone();
        no.tabs[0].options[3].label = "No, and don't ask again".into();
        assert!(safe_auto(&no, &a(3)).is_err());
        // No plain yes to fall back on: it goes to the user.
        let only = Opt { label: "Yes, and don't ask again for this command".into(), key: "1".into(), ..Default::default() };
        let mut menu = p.clone();
        menu.tabs[0].options = vec![only, Opt { label: "No".into(), key: "2".into(), ..Default::default() }];
        assert!(safe_auto(&menu, &a(0)).is_err());
        for l in [
            "Yes, allow all edits during this session (shift+tab)",
            "Yes, and auto-accept edits",
            "Yes, and bypass permissions",
            "Yes, don’t ask again",
        ] {
            assert!(widens(&Opt { label: l.into(), ..Default::default() }), "{l}");
        }
        assert!(!widens(&Opt { label: "Yes, proceed (y)".into(), ..Default::default() }));
        // Claude's own questions are taken as they are.
        let ask = q("", "Always use tabs?", &["Always", "Never"]);
        assert_eq!(safe_auto(&QuestionSet { kind: "claude-ask".into(), ..ask }, &a(0)).unwrap().0, a(0));

        // The brain's decision on a menu, whatever the policy.
        for policy in ["normal", "keep-moving"] {
            let mut p = p.clone();
            rec(&mut p, 2);
            assert_eq!(decide(&p, Some("auto"), "routine", policy).0, "auto", "swapped for the plain yes when typed");
            rec(&mut p, 3);
            assert_eq!(decide(&p, Some("auto"), "routine", policy).0, "escalate", "No: the user's");
            rec(&mut menu, 0);
            assert_eq!(decide(&menu, Some("auto"), "routine", policy).0, "escalate", "nothing safe to pick");
        }
    }

    #[test]
    fn typed_text_has_no_control_characters() {
        assert_eq!(clean_text("ok\x1b[2J\x07 then\r\nmore\tx\u{9b}31m\u{7f}"), "ok[2J then\nmore\tx31m");
        let tab = Tab { allows_other: true, ..Default::default() };
        let p = pick_of(&Answer { tab: 0, choice: json!({"other": "fine\x1b[A"}), attachments: vec![] }, &tab).unwrap();
        assert_eq!(p.other.as_deref(), Some("fine[A"));
        assert!(
            pick_of(&Answer { tab: 0, choice: json!({"other": "\x1b\x03"}), attachments: vec![] }, &tab).is_err(),
            "nothing left: no answer"
        );
    }

    #[test]
    fn recommendation_one_is_the_default_pick() {
        let mut set = q("", "Which test runner?", &["Vitest", "Jest"]);
        assert!(first_picks(&set).is_none(), "nothing recommended yet");
        set.recommendations = Some(vec![TabRecs {
            tab: 0,
            options: vec![Rec { label: "Vitest".into(), why: "fast".into(), choice: json!(0) }, Rec { label: "Jest".into(), why: "".into(), choice: json!(1) }],
        }]);
        let picks = first_picks(&set).unwrap();
        assert_eq!((picks.len(), picks[0].choice.clone()), (1, json!(0)));
        assert_eq!(picked_line(&set), "Which test runner? -> Vitest");
    }

    /// The missed release: t58 ended a turn waiting for the user to merge
    /// the release PR, with no question mark, and nobody was told.
    #[test]
    fn a_turn_that_waits_for_the_user_says_what_they_must_do() {
        let pr = "Dev is healthy: `GET /health` 200, and the old widget path still gets 409 `case_exists` with its `case` field.\n\n\
                  PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it: \
                  https://github.com/eyzhub/eyz-mediaroom-serverless/pull/1250. I'll wait, then verify prod.";
        assert!(!looks_like_question(pr), "not a question: the old path missed it");
        assert_eq!(
            waits_for_user(pr).as_deref(),
            Some("PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it")
        );
        for (msg, want) in [
            ("Plan is ready. Waiting for your approval.", "Waiting for your approval."),
            ("Once you merge #1250 into main, I'll verify the production deployment.", "Once you merge #1250 into main, I'll verify the production deployment."),
            ("All green on dev.\n\nPlease merge [PR #1250](https://github.com/x/y/pull/1250) when you're ready.", "Please merge PR #1250 when you're ready."),
            ("Fertig auf dev. Bitte merge den PR #1250, dann prüfe ich prod.", "Bitte merge den PR #1250, dann prüfe ich prod."),
            ("The new APK is at /tmp/app.apk. You need to install it on the phone and test the header.", "The new APK is at /tmp/app.apk. You need to install it on the phone and test the header."),
            ("Fix is in. Please review PR #77 before I deploy.", "Please review PR #77 before I deploy."),
            // The evening of 13 Nov: cards titled "For you to decide" and "Both of those need your OK."
            (
                "Nothing is built.\n\n**For you to decide:**\ninline mode makes every gated search wait up to 1 s for the model.",
                "For you to decide: inline mode makes every gated search wait up to 1 s for the model.",
            ),
            (
                "The real numbers need a dev deploy and access to the GPU host. Both of those need your OK.",
                "The real numbers need a dev deploy and access to the GPU host. Both of those need your OK.",
            ),
        ] {
            assert_eq!(waits_for_user(msg).as_deref(), Some(want), "{msg}");
        }
    }

    /// It says that nothing is asked: no card, no alert.
    #[test]
    fn a_turn_that_says_nothing_is_waiting_asks_nothing() {
        for m in [
            "Nothing is waiting for you here.",
            "Nothing else is waiting for you from my side.",
            "The price list is live. Nothing in this space is waiting on you right now.",
            "PR #12 is merged, so there's nothing more for you to do here.",
            "There\u{2019}s nothing new for you to decide.",
            "Nothing needs your decision.",
            "The space has no open requests and nothing waiting for you.",
            "The menu PR is still open, but you don't need to merge it to use the new version.",
            "The menu PR is still open, but you don\u{2019}t need to merge it to use the new version.",
            "You don't have to check it: the tests did.",
            "The menu session was waiting for your word to print the labels, so I told it that they are printed.",
            "Its review isn't over, so it isn't waiting for you yet.",
            "The nightly isn't what I'm waiting for any more: the switch stays off until the tower writes that the user confirmed it.",
            "Until the reviewer of the boat list is back, I've nothing left to sort, and nothing you need to check either.",
            "There's nothing else that you have to check: the reviewer has the boat list.",
            "Nothing you must decide today, as the review comes first.",
            "I'll also move the \"Waiting for you:\" line into the new row, so it isn't lost.",
            "I'll also move the \u{201c}Waiting for you:\u{201d} line into the new row, so it isn't lost.",
        ] {
            assert_eq!(waits_for_user(m), None, "{m}");
            assert!(!looks_like_question(m), "{m}");
        }
    }

    /// It has such a part, and asks all the same.
    #[test]
    fn a_request_beside_what_is_not_asked_still_asks() {
        for m in [
            "Nothing has changed: PR #12 still needs your merge.",
            "Nothing else is running. I only need your answer on the price list.",
            "There's nothing to check in this PR, and a deploy needs your yes.",
            "Nothing is waiting for you except the merge of PR #12.",
            "Nothing goes out until you approve it: please review the price list.",
            "Nothing is waiting for you until you approve PR #12, please check it.",
            "The PR with nothing to deploy is waiting for your merge.",
            "The paid check is still waiting on your answer; nothing has moved since.",
            "You don't need to merge PR #12, but I need your yes for the deploy.",
            "You don't need to do anything for the menu. Please confirm the price list.",
            "If you don't need the old menu please confirm that I delete it.",
            "PR #12 was waiting for your merge, and PR #14 is waiting for your merge now.",
            "It isn't waiting for your review any more, it needs your merge.",
            "The card says \"Waiting for you:\", and please check that it does on your phone.",
            "Please confirm \"Delete the test orders\".",
            "None of the labels is printed yet, and that needs your OK.",
            "There's nothing you need to test for PR #12, but the price list needs your yes.",
            "Nothing you have to install, and please check the price list on your phone.",
            "With nothing left to sort you need to check the price list.",
            "Nothing there must change before you approve the price list.",
        ] {
            assert!(waits_for_user(m).is_some(), "{m}");
        }
        // Whether something is left, no rule of words tells: the tower reads it.
        for m in ["You do not need to deploy, and there is nothing you have to test but the merge of PR #12.", "There's nothing for you in the queue and nothing you need to check but the price list.", "Nothing you have to test but the merge of PR #12.", "There's nothing you need to test for PR #12, but PR #14 waits for your merge."] {
            assert!(waits_for_user(m).is_none() && in_doubt(&turn_question("t1", "web", m, "").unwrap()), "{m}");
        }
    }

    #[test]
    fn a_turn_that_only_reports_doesnt_wait_for_the_user() {
        for msg in [
            // t58's earlier turn: it waits on a deploy, not on the user.
            "The dev deploy of #1248 is running (run 42645505320), and I'll get a notice when it finishes. Nothing is checked yet.",
            "I merged PR #1248 and verified dev; prod is healthy.",
            "Done. You don't need to do anything: the release is live and verified.",
            "I'll wait for the deploy to finish, then check the logs.",
            "If you want, I can also check the SDK later.",
            "The user asked me to verify prod; it's verified and the smoke request passed.",
            "Please note: the build takes 4 minutes.\nIt finished and all tests pass.\nThe APK is in the shots.\nNothing else changed.\nAll good.",
        ] {
            assert_eq!(waits_for_user(msg), None, "{msg}");
        }
    }

    /// Idle is not blocked: a session that only says it is ready waits for
    /// nothing the user has to do. (The first four are from the tower's own
    /// log, where each became a "waits for you" alert.)
    #[test]
    fn a_turn_that_only_says_it_is_ready_is_not_a_wait() {
        for msg in [
            "I'm waiting for your instructions",
            "I have no task yet and I'm waiting for your instructions",
            "I'm on dev and waiting for your instructions",
            "First task: read CLAUDE.md and README.md, then wait for your instructions",
            "I've read CLAUDE.md and README.md.\n\nI'm on `dev`, the tree is clean. Waiting for your instructions.",
            "Understood: the web session is t5 and the api session is t7. I have no task yet.",
            "Ready when you are.",
            "Standing by for your next task.",
            "Got it. Awaiting further instructions.",
            "I know who the others are now. What would you like me to work on?",
            "Alles klar. Ich warte auf deine Anweisungen.",
        ] {
            assert!(ready_only(msg), "{msg}");
        }
        // Real waits are never swallowed: something there is the user's to do.
        for msg in [
            "waits for you to merge PR #1250",
            "Still waiting on you: merging #1273 into dev",
            "PR #1250 (dev to main) is open and its checks passed. The merge command is blocked for me, so you need to merge it. I'll wait.",
            "Plan is ready. Waiting for your approval.",
            "I'm waiting for your instructions on whether to merge #1273 into dev.",
            "I'm blocked on the migration and waiting for your instructions.",
            "Waiting for your instructions before I deploy.",
            "I'm waiting for your instructions. Also, please review PR #77.",
            "Should I open the PR now? I'm waiting for your instructions.",
            "The new APK is at /tmp/app.apk. You need to install it on the phone and test the header.",
            "Waiting for your review.",
            "Ready for you to test.",
            "Blocked: the AWS credentials are missing. Waiting for your instructions.",
            "The build failed on the lint step. I'm waiting for your instructions.",
            "The staging deploy was rejected with a 403. What would you like me to do?",
            "The migration didn't apply. I'm waiting for your instructions.",
            "The push was refused by the remote. Standing by.",
            "Two files are in conflict after the rebase. Ready when you are.",
            "The request timed out twice. Awaiting further instructions.",
        ] {
            assert!(!ready_only(msg), "{msg}");
        }
        // What merely happened is neither.
        for msg in ["I merged PR #1248 and verified dev; prod is healthy.", "Done. All tests pass.", "I created a branch for the task and pushed it.", ""] {
            assert!(!ready_only(msg), "{msg}");
        }
    }

    /// What the user chose in a dialog they answered in the terminal, as the screen shows it after.
    #[test]
    fn what_was_chosen_in_the_terminal_reads_off_the_screen() {
        let tabs = transcript_questions(&fixture("claude-ask-transcript.jsonl")).unwrap();
        let screen = parse_screen(&fixture("claude-ask-tab1.txt")).unwrap();
        let ask = build("t1", "qfix ask", false, &screen, Some(tabs), "", "");
        assert_eq!(
            chosen_on_screen(&ask, &fixture("claude-ask-answered.txt")).as_deref(),
            Some("Features: Search (full text), Auth (sign in); Deploy: Railway, with a staging app and preview deploys per PR; Database: SQLite (single file)")
        );
        assert_eq!(chosen_on_screen(&ask, &fixture("claude-ask-tab1.txt")), None, "the dialog is still up: nothing chosen yet");
        let one = "⏺ User answered Claude's questions:\n  ⎿  · Which database should the app use? → Postgres (managed, scales)\n\n✻ Working…\n";
        assert_eq!(chosen_on_screen(&ask, one).as_deref(), Some("Postgres (managed, scales)"), "one question: just the answer");

        let perm = build("t37", "qfix perm", false, &parse_screen(&fixture("claude-permission.txt")).unwrap(), None, "approve Bash: touch /tmp/x", "");
        assert_eq!(chosen_on_screen(&perm, "⏺ Bash(touch /tmp/x)\n  ⎿  User rejected tool use\n").as_deref(), Some("No"));
        assert_eq!(chosen_on_screen(&perm, "⏺ Bash(touch /tmp/x)\n  ⎿  (No content)\n"), None, "granted: the screen doesn't say how (once, or always)");
        assert_eq!(chosen_on_screen(&perm, &fixture("claude-permission.txt")), None);

        let codex = build("t9", "qfix codex", true, &parse_screen(&fixture("codex-approval.txt")).unwrap(), None, "", "");
        let after = "• Running npm test\n✔ You approved codex to run npm test this time\n\n› ";
        assert_eq!(chosen_on_screen(&codex, after).as_deref(), Some("You approved codex to run npm test this time"));
        assert_eq!(chosen_on_screen(&codex, "✗ You canceled the request to run rm -rf build\n").as_deref(), Some("You canceled the request to run rm -rf build"));
    }

    // ---- a dialog answered in the terminal, tab by tab ----

    fn four_tabs() -> Vec<Tab> {
        let mut tabs = transcript_questions(&fixture("claude-ask-transcript.jsonl")).unwrap();
        tabs.push(Tab {
            title: "Region".into(),
            question: "Which region should it run in?".into(),
            options: ["Frankfurt (eu-central)", "Virginia (us-east)"].iter().enumerate().map(|(i, l)| Opt { label: l.to_string(), description: String::new(), key: (i + 1).to_string() }).collect(),
            allows_other: true,
            ..Default::default()
        });
        tabs
    }

    /// Four questions; the user answered three in the terminal and is on the
    /// fourth: the set says where the dialog is and what is answered there,
    /// and a set read before reads as moved.
    #[test]
    fn a_dialog_answered_in_the_terminal_reads_as_it_stands() {
        let screen = parse_screen(&fixture("claude-ask-4tabs-3answered.txt")).unwrap();
        assert_eq!(screen.tabs.iter().map(|(_, a)| *a).collect::<Vec<_>>(), [true, true, true, false]);
        let now = build("t1", "web", false, &screen, Some(four_tabs()), "", "");
        assert_eq!((now.current_tab, now.submit_state.as_str()), (3, "answering"));
        assert_eq!(answered_there(&now), [0, 1, 2]);
        // The set as it was read when the dialog opened (on its first tab, nothing answered).
        let mut was = now.clone();
        was.current_tab = 0;
        was.tabs.iter_mut().for_each(|t| t.answered = false);
        assert_eq!(was.id, now.id, "the same questions: the same set");
        assert!(dialog_moved(&was, &screen), "the card is behind the dialog");
        assert!(!dialog_moved(&now, &screen), "read again: in step");
        let mut back = now.clone();
        back.current_tab = 2;
        assert!(dialog_moved(&back, &screen), "on another tab");
        let perm = build("t9", "p", false, &parse_screen(&fixture("claude-permission.txt")).unwrap(), None, "approve Bash: x", "");
        assert!(!dialog_moved(&perm, &screen), "only tabbed questions move in place");
        // The card's answers for every tab: only the fourth's goes in; the terminal's three stand.
        let ans = |tab: usize| Answer { tab, choice: json!(0), attachments: vec![] };
        let (left, out) = answers_left(&now, &[ans(0), ans(1), ans(2), ans(3)]);
        assert_eq!((left.iter().map(|a| a.tab).collect::<Vec<_>>(), out.clone()), (vec![3], vec![0, 1, 2]));
        assert_eq!(nothing_to_type(&now, &left, &out, true), None);
        let (left, out) = answers_left(&now, &[ans(1)]);
        assert_eq!(
            nothing_to_type(&now, &left, &out, true).as_deref(),
            Some("Nothing was typed: Features was answered in its terminal already; still open: Region")
        );
        assert_eq!(nothing_to_type(&now, &[], &[], true).as_deref(), Some("Not every question is answered yet: Region still open"), "nothing to submit yet");
        let mut all = now.clone();
        all.tabs[3].answered = true;
        let (left, out) = answers_left(&all, &[ans(0), ans(3)]);
        assert_eq!(nothing_to_type(&all, &left, &out, true).as_deref(), Some("Nothing was typed: Database and Region were answered in its terminal already; only Submit is left"));
        assert_eq!(nothing_to_type(&all, &[], &[], true), None, "Submit only");
    }

    /// What the screen shows of the answers given in the terminal: the review lists them, a multi-choice tab its ticks.
    #[test]
    fn answers_given_in_the_terminal_read_off_the_dialog() {
        let tabs = transcript_questions(&fixture("claude-ask-transcript.jsonl")).unwrap();
        let review = build("t1", "web", false, &parse_screen(&fixture("claude-ask-review-tagged.txt")).unwrap(), Some(tabs.clone()), "", "");
        let got: Vec<(bool, &str)> = review.tabs.iter().map(|t| (t.answered, t.answer.as_str())).collect();
        assert_eq!(got, [(false, ""), (true, "Search (full text)"), (true, "Railway, with a staging app and preview deploys per PR")]);
        assert_eq!(review.current_tab, 3, "on the review");
        let ticks = build("t1", "web", false, &parse_screen(&fixture("claude-ask-tab2-checked.txt")).unwrap(), Some(tabs.clone()), "", "");
        assert_eq!((ticks.current_tab, ticks.tabs[1].answered, ticks.tabs[1].answer.as_str()), (1, true, "Search (full text)"));
        // A single choice on screen shows nothing of its answer.
        let three = build("t1", "web", false, &parse_screen(&fixture("claude-ask-tab3.txt")).unwrap(), Some(tabs), "", "");
        assert!(three.tabs.iter().all(|t| t.answer.is_empty()));
        // On the wire: `answer` only when there is one.
        let v = serde_json::to_value(&ticks).unwrap();
        assert_eq!((v["current_tab"].as_u64(), v["tabs"][1]["answered"].as_bool(), v["tabs"][1]["answer"].as_str()), (Some(1), Some(true), Some("Search (full text)")));
        assert!(v["tabs"][0].get("answer").is_none());
    }

    /// The user answered the first two questions in the terminal and is on
    /// the third; the card sends answers for all three: only the third goes
    /// in, from where the dialog is, and the terminal's two stand. Then all
    /// answered there and not submitted: only Submit goes in.
    #[test]
    fn nothing_is_typed_for_a_tab_answered_in_the_terminal() {
        let mut sim = Sim::new();
        // In the terminal: Database is SQLite, Features is Auth; the dialog moved on to Deploy.
        sim.tabs[0].picked = Some(1);
        sim.tabs[1].checked[0] = true;
        sim.cur = 2;
        let now = sim_set(&mut sim);
        assert_eq!((now.current_tab, answered_there(&now)), (2, vec![0, 1]));
        let card = vec![
            Answer { tab: 0, choice: json!(0), attachments: vec![] },
            Answer { tab: 1, choice: json!({"options": [1, 2]}), attachments: vec![] },
            Answer { tab: 2, choice: json!(1), attachments: vec![] },
        ];
        let (left, out) = answers_left(&now, &card);
        assert_eq!(out, [0, 1]);
        drive(&mut sim, &now, &left, true).unwrap();
        assert!(sim.submitted);
        assert_eq!((sim.tabs[0].picked, sim.tabs[1].checked.clone(), sim.tabs[2].picked), (Some(1), vec![true, false, false], Some(1)), "the terminal's answers stand");
        assert!(!sim.log.iter().any(|k| k == "left"), "never back to a tab answered there: {:?}", sim.log);
        assert_eq!(sim.log.first().map(String::as_str), Some("2"), "the first key is the third question's answer: {:?}", sim.log);

        // All three answered there, the dialog on its review, not submitted: Submit only.
        let mut sim = Sim::new();
        sim.tabs[0].picked = Some(0);
        sim.tabs[1].checked[2] = true;
        sim.tabs[2].picked = Some(0);
        sim.cur = 3;
        let now = sim_set(&mut sim);
        assert_eq!((now.current_tab, answered_there(&now)), (3, vec![0, 1, 2]));
        assert_eq!(now.tabs[1].answer, "Billing", "the review shows what was chosen");
        let (left, out) = answers_left(&now, &card);
        assert!(nothing_to_type(&now, &left, &out, true).is_some_and(|w| w.ends_with("only Submit is left")), "answers for them type nothing");
        assert!(sim.log.is_empty());
        assert_eq!(nothing_to_type(&now, &[], &[], true), None);
        drive(&mut sim, &now, &[], true).unwrap();
        assert!(sim.submitted);
        assert_eq!(sim.log, ["enter"], "Submit, nothing else: {:?}", sim.log);
    }
}

#[cfg(test)]
mod scoring_replay {
    use super::*;
    use crate::scoring::{Learned, Risk, Seen, Thresholds, decide, floor, kind_of};

    /// `HERDER_TOWER_REPLAY_DECISIONS=<decisions.json> HERDER_TOWER_REPLAY_HISTORY=<history.jsonl>`:
    /// the past question cards (escalated) and "answered for you" entries
    /// (auto), decided again by risk and confidence. The brain's confidence
    /// on an escalated card is unknown: `HERDER_TOWER_REPLAY_PRIOR` (0.5).
    #[test]
    #[ignore]
    fn replay_past_questions_by_scores() {
        let (Ok(dp), Ok(hp)) = (std::env::var("HERDER_TOWER_REPLAY_DECISIONS"), std::env::var("HERDER_TOWER_REPLAY_HISTORY")) else { return };
        let prior: f64 = std::env::var("HERDER_TOWER_REPLAY_PRIOR").ok().and_then(|p| p.parse().ok()).unwrap_or(0.5);
        let t = Thresholds::default();
        let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dp).unwrap()).unwrap();
        let mut cards: Vec<serde_json::Value> =
            d["open"].as_array().into_iter().chain(d["closed"].as_array()).flatten().filter(|x| matches!(x["kind"].as_str(), Some("question" | "permission"))).cloned().collect();
        cards.sort_by_key(|x| x["first_ms"].as_u64().unwrap_or(0));
        let set_of = |kind: &str, title: &str, detail: &str, options: Vec<(String, String)>, space: Option<String>| QuestionSet {
            kind: kind.into(),
            title: title.into(),
            detail: detail.into(),
            tabs: vec![Tab { question: title.into(), options: options.into_iter().map(|(label, description)| Opt { label, description, key: String::new() }).collect(), ..Default::default() }],
            space,
            ..Default::default()
        };
        let mut learned = Learned::default();
        let (mut esc, mut esc_high, mut esc_now_auto, mut answered, mut agreed_n, mut hard) = (0, 0, 0, 0, 0, 0);
        let mut by_risk = std::collections::BTreeMap::new();
        for c in &cards {
            let kind = if c["kind"] == "permission" { "claude-permission" } else { "claude-ask" };
            let opts: Vec<(String, String)> = c["options"].as_array().into_iter().flatten().map(|o| (o["label"].as_str().unwrap_or("").to_string(), o["why"].as_str().unwrap_or("").to_string())).collect();
            let set = set_of(kind, c["title"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or(""), opts.clone(), c["space"].as_str().map(String::from));
            let text = format!("{}\n{}", set.title, set.detail);
            hard += must_escalate(&set).is_some() as u32;
            let (risk, _) = floor(must_escalate(&set), &text, None, None);
            *by_risk.entry(risk.word()).or_insert(0) += 1;
            let key = format!("{}|{}", set.space.as_deref().unwrap_or(""), kind_of(kind, "", &set.title));
            let (conf, _) = learned.confidence(&key, prior, true);
            let (auto, _) = decide(risk, conf, &t);
            esc += 1;
            if risk == Risk::High {
                esc_high += 1;
                assert!(!auto, "an escalate-list card would be answered: {}", set.title);
            }
            if auto {
                esc_now_auto += 1;
                println!("NOW-AUTO\t{}\t{conf:.2}\t{}", risk.word(), crate::agenda::clip(&set.title, 110));
            }
            let answer = c["answer"].as_str().unwrap_or("").trim().to_string();
            if !answer.is_empty() {
                let rec = c["options"].as_array().into_iter().flatten().find(|o| o["pick"].as_bool() == Some(true)).and_then(|o| o["label"].as_str()).unwrap_or("").to_string();
                let agreed = !rec.is_empty() && answer.eq_ignore_ascii_case(&rec);
                answered += 1;
                agreed_n += agreed as u32;
                learned.learn(&key, Seen { at_ms: c["first_ms"].as_u64().unwrap_or(0), agreed, question: set.title.clone(), recommended: rec, chose: answer });
            }
        }
        // What was answered for the user before.
        let (mut auto_n, mut auto_high, mut auto_medium, mut auto_memory) = (0, 0, 0, 0);
        for l in std::fs::read_to_string(hp).unwrap().lines() {
            let Ok(e) = serde_json::from_str::<serde_json::Value>(l) else { continue };
            if e["kind"] != "answered" || e["status"] != "auto" {
                continue;
            }
            auto_n += 1;
            let body = e["text"].as_str().unwrap_or("").trim_start_matches("answered for you: ");
            let (q, _) = body.split_once(" -> ").unwrap_or((body, ""));
            // Claude's own memory and notes are answered by their rule before any scoring.
            if body.contains("only writes Claude's own memory") {
                auto_memory += 1;
                continue;
            }
            let set = set_of("claude-permission", q, body, vec![], e["space"].as_str().map(String::from));
            match floor(must_escalate(&set), body, None, None).0 {
                Risk::High => {
                    auto_high += 1;
                    println!("AUTO-WAS-HIGH\t{}", crate::agenda::clip(body, 140));
                }
                Risk::Medium => {
                    auto_medium += 1;
                    println!("AUTO-MEDIUM\t{}", crate::agenda::clip(body, 140));
                }
                Risk::Low => {}
            }
        }
        println!(
            "REPLAY prior={prior} | escalated before: {esc} (risk {by_risk:?}; high: {esc_high}, of them on the hard escalate list: {hard}, the rest ask you to act); answered by you: {answered}, your pick = the tower's: {agreed_n} | escalated now: {} ({} would now be answered for you; high ones answered: 0) | answered for you before: {auto_n} ({auto_memory} by the memory rule, unchanged): high now: {auto_high}, medium (answered only at confidence 0.85+): {auto_medium}",
            esc - esc_now_auto,
            esc_now_auto
        );
    }
}

/// The risk floor reads what a prompt runs. The four sandbox prompts of
/// 2026-11-17 (q8545a444cee7, q56da41652fd1: a reviewer's eslint and git
/// diff; q6fab9782c26d, q962bb1656414: a Python heredoc editing one file)
/// reached the user as high risk: Claude Code's own warning ("Dangerous rm
/// operation not ruled out") read as an rm, and the reviewer's task ("…
/// ships from draft and preview to publish", "never put rm in a command")
/// as a deploy. Their commands do neither. Trimmed, names changed.
#[cfg(test)]
mod risk_floor {
    use super::*;
    use crate::scoring::{Learned, Risk, Thresholds};

    const REVIEW_BRIEF: &str = "[tower] You are the reviewer of PR #908 in acme/shop. It is done when: a tab walks hop by hop how a click becomes a change and ships from draft and preview to publish; a tab explains how GitHub, CI/CD and Vercel are used.\n\nNever link, copy or remove them yourself, and never put rm in a command (rm is refused here).\n- a breaking change: something outside this PR uses what it removes, renames or changes.\nNever merge, close or push; never edit, commit or change the owner's code or branch.";

    const REVIEW_LINES: &str = "│ S=/private/tmp/claude-501/-Users-me-Work-review-shop-908/af033ede/scratchpad; files=(${(f)\"$(git diff --name-only 8b4df183...HEAD -- 'src/**/*.ts'\n│ 'src/**/*.tsx')\"}); ./node_modules/.bin/eslint -f json -o $S/lint.json $files; git diff -U0 8b4df183...HEAD --\n│ $files > $S/diff.txt; node -e '\n│ const fs=require(\"fs\");const [lint,diff]=process.argv.slice(1);\n│ let total=0;for(const r of JSON.parse(fs.readFileSync(lint,\"utf8\"))){total+=r.warningCount;}\n│ console.log(\"checked, warnings in changed files:\",total);' $S/lint.json $S/diff.txt";

    const RM_WARNING: &str = "│ Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal.\n│ Read the command, and don't go ahead if you can't tell what it does.";

    /// The mediaroom command as its transcript has it; the screen showed only its end.
    const EDIT_COMMAND: &str = "cd /Users/me/Work/shop-api/src/core/published-copy && python3 - <<'EOF'\np='published-copy-shadow.service.ts'\ns=open(p).read()\nnew_head = \"\"\"import { Injectable, Logger } from '@nestjs/common';\n\"\"\"\ncls = '''\n@Injectable()\nexport class PublishedCopyShadowService {\n  private async shadow(kind: CopyKind, rows: Row[]): Promise<void> {\n    try {\n      const diffs = compareWithCopy(rows, await this.copies());\n      for (const diff of diffs.slice(0, SHADOW_DIFF_LINES_PER_READ)) {\n        this.logger.warn(JSON.stringify({ event: 'published_copy_shadow_diff', id: diff.id }));\n      }\n    } catch (error) {\n      this.logger.warn(JSON.stringify({ event: 'published_copy_shadow_failed' }));\n    }\n  }\n}\n'''\nopen(p,'w').write(new_head+'\\n'+cls)\nprint('ok')\nEOF\ngrep -n \"^export\\|^@Injectable\\|constructor\" published-copy-shadow.service.ts";

    fn proceed() -> Vec<Tab> {
        vec![Tab {
            title: "Permission".into(),
            question: "Do you want to proceed?".into(),
            options: vec![Opt { label: "Yes".into(), key: "1".into(), ..Default::default() }, Opt { label: "No".into(), key: "2".into(), ..Default::default() }],
            ..Default::default()
        }]
    }

    fn prompt(id: &str, title: &str, detail: String, context: &str) -> QuestionSet {
        QuestionSet { id: id.into(), session: "t1".into(), kind: "claude-permission".into(), title: title.into(), detail, context: context.into(), tabs: proceed(), space: Some("sandbox".into()), ..Default::default() }
    }

    /// q8545a444cee7 and q56da41652fd1 (the same prompt, its countdown at 2:00 and 0:37).
    fn review(id: &str, countdown: &str) -> QuestionSet {
        let detail = format!("Bash command\nFind lint warnings on lines the PR added\n{REVIEW_LINES}\n{RM_WARNING}\n⚠ Claude Code will automatically block this request in {countdown}, to avoid holding up an unattended session");
        prompt(id, "Allow: Find lint warnings on lines the PR added?", detail, REVIEW_BRIEF)
    }

    /// The screen's last lines of a command: its start scrolled away.
    fn tail_of(command: &str, n: usize) -> String {
        let lines: Vec<&str> = command.lines().collect();
        lines[lines.len().saturating_sub(n)..].iter().map(|l| format!("│ {l}")).collect::<Vec<_>>().join("\n")
    }

    /// q6fab9782c26d and q962bb1656414 (the same prompt, read twice): only the
    /// end of the heredoc on screen, then Claude Code's warning.
    fn edit(id: &str, countdown: &str, from_transcript: bool) -> QuestionSet {
        let detail = format!(
            "{}\n│ Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed\n⚠ Claude Code will automatically block this request in {countdown}, to avoid holding up an unattended session",
            tail_of(EDIT_COMMAND, 14)
        );
        let mut set = prompt(id, "Allow this?", detail, "Make the shadow read follow the published_copy setting");
        if from_transcript {
            assert!(crate::calls::shows_all(&set.detail, EDIT_COMMAND), "the screen shows the transcript's pending call");
            set.command = EDIT_COMMAND.into();
        }
        set
    }

    /// Scored as the space's tower scored it: low risk, routine, auto.
    fn scored(set: &QuestionSet, confidence: f64) -> (String, String, crate::scoring::Scores) {
        let said = Said { risk: Some(Risk::Low), risk_why: "stays in its checkout".into(), confidence: Some(confidence), confidence_why: "routine".into(), ..Default::default() };
        decide_scored(set, Some("auto"), "routine", "normal", &said, &Thresholds::default(), &Learned::default(), Some("/Users/me/Work"))
    }

    /// The review prompt without Claude Code's removal warning: its countdown only.
    fn review_counting(id: &str, countdown: &str) -> QuestionSet {
        let detail = format!("Bash command\nFind lint warnings on lines the PR added\n{REVIEW_LINES}\n⚠ Claude Code will automatically block this request in {countdown}, to avoid holding up an unattended session");
        prompt(id, "Allow: Find lint warnings on lines the PR added?", detail, REVIEW_BRIEF)
    }

    #[test]
    fn the_sessions_task_and_the_countdown_dont_floor_a_harmless_command() {
        for countdown in ["2:00", "0:37"] {
            let set = review_counting("q8545a444cee7", countdown);
            assert_eq!(must_escalate(&set), None, "{countdown}");
            let (decision, why, scores) = scored(&set, 0.9);
            assert_eq!((decision.as_str(), scores.floor, scores.risk), ("auto", Risk::Low, Risk::Low), "{countdown}: {why} / {}", scores.floor_why);
        }
        // The command, as read: the prompt's own line and what it runs; no warning, no task.
        let (text, command) = prompt_text(&review("q8545a444cee7", "2:00"), true, true);
        assert!(command.is_some() && !text.contains("rule out") && !text.contains("publish") && text.contains("eslint -f json"), "{text}");
        // Another pending call than the one on screen isn't taken.
        assert!(!crate::calls::shows(&edit("q6fab9782c26d", "2:00", false).detail, "python3 other.py"));
    }

    #[test]
    fn a_dangerous_removal_warning_is_the_users_however_it_was_scored() {
        // Claude Code can't rule out a removal: the user's, the command read or not,
        // though the tower scored it low and sure (as t1pb scored t1p9's, 2026-11-19).
        for set in [review("q8545a444cee7", "2:00"), review("q56da41652fd1", "0:37"), edit("q6fab9782c26d", "2:00", true), edit("q962bb1656414", "1:16", true)] {
            assert_eq!(must_escalate(&set), Some(RM_WARNED), "{}", set.id);
            let (decision, why, scores) = scored(&set, 0.95);
            assert_eq!((decision.as_str(), scores.floor), ("escalate", Risk::High), "{}: {why}", set.id);
        }
        // Cut off at its start: said so.
        let cut = edit("q6fab9782c26d", "2:00", false);
        assert_eq!(must_escalate(&cut), Some("Claude Code can't rule out an rm, and the command's start isn't shown"));
        assert_eq!(scored(&cut, 0.85).0, "escalate");
        // t1p9's prompt (q97e90041512e … qa3321add27f7): its command throws a file's changes away too.
        let t1p9 = t1p9_prompt("2:00");
        assert_eq!(must_escalate(&t1p9), Some("it deletes or overwrites"));
        let (decision, _, scores) = scored(&t1p9, 0.85);
        assert_eq!((decision.as_str(), scores.floor, scores.risk), ("escalate", Risk::High, Risk::High));
        // Its command alone, no warning: still the user's.
        let mut quiet = t1p9.clone();
        quiet.detail = quiet.detail.lines().filter(|l| !l.contains("rule out") && !l.contains("Read the command")).collect::<Vec<_>>().join("\n");
        assert_eq!(must_escalate(&quiet), Some("it deletes or overwrites"));
    }

    /// t1p9's prompt, 2026-11-19 (names changed): a test comparison that swaps a
    /// test helper for an old one and checks it back out.
    pub(super) fn t1p9_prompt(countdown: &str) -> QuestionSet {
        prompt("q97e90041512e", "Allow: Compare per-test results old vs new loader?", format!("Bash command\nCompare per-test results old vs new loader\n{T1P9_LINES}\n{RM_WARNING}\n⚠ Claude Code will automatically block this request in {countdown}, to avoid holding up an unattended session"), "")
    }

    pub(super) const T1P9_LINES: &str = "│ S=/private/tmp/claude-501/-Users-me-Work-app/374cf24e/scratchpad\n│ TESTS=( ${(f)\"$(ls tests/*.test.mjs | grep -v collection-slice)\"} )\n│ echo \"files: ${#TESTS}\"\n│ run() { node --experimental-vm-modules --test --test-reporter=tap \"${TESTS[@]}\" 2>/dev/null | grep -E \"^(not )?ok\n│ [0-9]+ - \" | sed -E 's/^(not ok|ok) [0-9]+ - /\\1 /' | sort; }\n│ run > $S/new.txt\n│ git show ab653dc:tests/helpers/load-module.mjs > tests/helpers/load-module.mjs\n│ run > $S/old.txt\n│ git checkout -q -- tests/helpers/load-module.mjs; git status --short; echo \"worktree clean: $?\"\n│ diff $S/old.txt $S/new.txt && echo \"IDENTICAL per-test results\"";

    #[test]
    fn what_removes_files_by_its_command() {
        for c in ["git checkout -q -- tests/a.mjs", "git -C ../x checkout -- .", "git checkout .", "git checkout -f main", "git rm -r --cached x", "git restore --staged a", "git stash drop", "find . -name '*.orig' -delete", "rsync -a --delete a/ b/", "git reset --hard", "cd x && git checkout --theirs a.rs"] {
            assert!(removes_files(c), "{c}");
        }
        for c in ["git checkout main", "git checkout -b fix-x", "git status --short", "git show ab:a > /tmp/a", "find . -name '*.rs'", "rsync -a a/ b/", "git diff -- a.rs", "git log --oneline -- src"] {
            assert!(!removes_files(c), "{c}");
        }
    }

    #[test]
    fn a_real_rm_reset_deploy_or_push_still_floors_high() {
        for (command, why) in [
            ("rm -rf build dist", "it deletes or overwrites"),
            ("./node_modules/.bin/eslint . -o /tmp/l.json && rm -f lint.json", "it deletes or overwrites"),
            ("git reset --hard HEAD~1", "it deletes or overwrites"),
            ("git clean -fdx", "it deletes or overwrites"),
            ("vercel deploy --prod", "it deploys or releases"),
            ("npm publish --access public", "it deploys or releases"),
            ("git push origin main", "it pushes or merges to a shared branch"),
            ("gh pr merge 908 --squash", "it pushes or merges to a shared branch"),
        ] {
            // With Claude Code's warning and the reviewer's task around it, as the examples had.
            let detail = format!("Bash command\nRun it\n│ {command}\n{RM_WARNING}\n⚠ Claude Code will automatically block this request in 2:00, to avoid holding up an unattended session");
            let set = prompt("q0", "Allow: Run it?", detail, REVIEW_BRIEF);
            assert_eq!(must_escalate(&set), Some(why), "{command}");
            let (decision, _, scores) = scored(&set, 0.95);
            assert_eq!((decision.as_str(), scores.risk), ("escalate", Risk::High), "{command}");
        }
        // The heredoc edit that also removes a file, its whole command from the transcript: high.
        let mut set = edit("q6fab9782c26d", "2:00", true);
        set.command = format!("{EDIT_COMMAND}\nrm published-copy-shadow.service.ts.bak");
        assert_eq!(must_escalate(&set), Some("it deletes or overwrites"));
        // What Claude Code says the command is for counts: it is the prompt's own line.
        let set = prompt("q1", "Allow: Deploy the dashboard to production?", format!("Bash command\nDeploy the dashboard to production\n│ ./ship.sh\n{RM_WARNING}"), "");
        assert_eq!(must_escalate(&set), Some("it deploys or releases"));
        // A question in words still reads what the session was asked.
        let words = QuestionSet { kind: "claude-ask".into(), context: "Deploy the dashboard to production".into(), tabs: vec![Tab { question: "Go ahead?".into(), ..Default::default() }], ..Default::default() };
        assert_eq!(must_escalate(&words), Some("it deploys or releases"));
    }

    /// `--rm` takes away the container that very command makes; `rm` is still `rm`.
    #[test]
    fn a_container_that_goes_away_with_its_command_deletes_nothing() {
        let why = |c: &str| reason_of(c, Some(c));
        assert_eq!(why("docker run --rm -p 5599:5432 alpine true"), None);
        assert_eq!(why("docker run --rm alpine rm x"), Some("it deletes or overwrites"));
        assert_eq!(why("docker rm shop-db"), Some("it deletes or overwrites"));
    }

    /// Claude Code 2.1.352, 2026-12-17: a command of one line has no gutter of its own.
    #[test]
    fn a_one_line_command_stands_between_its_dashed_lines() {
        let (rule, dash) = ("─".repeat(120), "╌".repeat(120));
        let screen = |header: &str, command: &str, note: &str| format!("⏺ Bash(it)\n  ⎿  Running…\n{rule}\n Bash command{header}\n Run the count script, last lines only\n\n{dash}\n {command}\n{dash}\n{note}\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don’t ask again for: node scripts/count.mjs\n   3. Yes, and switch to auto mode · auto mode handles these prompts for you\n   4. No\n\n tab to amend · ctrl+x r to report unwanted prompt · esc to cancel\n");
        let detail = |s: &str| parse_screen(s).unwrap().detail;
        let one = detail(&screen("", "node scripts/count.mjs 2>&1 | tail -3", ""));
        assert_eq!(one, "Bash command\nRun the count script, last lines only\n│ node scripts/count.mjs 2>&1 | tail -3");
        assert!(crate::calls::shows_all(&one, "node scripts/count.mjs 2>&1 | tail -3"));
        let helper = detail(&screen(&format!(" · from the general-purpose agent{}ctrl+x r to report unwanted prompt", " ".repeat(40)), "rtk node scripts/count.mjs", " This command requires approval"));
        assert_eq!(helper, "Bash command · from the general-purpose agent\nRun the count script, last lines only\n│ rtk node scripts/count.mjs\nThis command requires approval");
        assert!(crate::calls::shows_all(&helper, "node scripts/count.mjs") && crate::calls::wanted(&helper).is_none());
        // What a hook put behind it is on the screen, and not in the transcript.
        assert!(!crate::calls::shows_all(&detail(&screen("", "node scripts/count.mjs\n ls", "")), "node scripts/count.mjs"));
    }

    /// A helper agent's prompt is a Bash prompt like its session's own.
    #[test]
    fn a_helper_agents_bash_prompt_is_titled_by_what_it_is_for() {
        let screen = |detail: &str| Screen { kind: "permission".into(), question: "Do you want to proceed?".into(), detail: detail.into(), ..Default::default() };
        let title = |detail: &str| build("t1", "Shop", false, &screen(detail), None, "", "").title;
        assert_eq!(title("Bash command · from the \"shop-review\" workflow\nCount the open carts\n│ node count.mjs"), "Allow: Count the open carts?");
        // Its start scrolled away: what its agent called it, not a line of the code.
        let mut set = build("t1", "Shop", false, &screen("│ const open = carts.filter((c) => c.open)\n│ console.log(open.length)\n│ EOF"), None, "", "");
        let id = set.id.clone();
        let command = "node - <<'EOF'\nconst carts = all()\nconst open = carts.filter((c) => c.open)\nconsole.log(open.length)\nEOF";
        set_command(&mut set, crate::calls::Call { command: command.into(), what: "Count the open carts.".into(), dir: "/w".into(), unboxed: false, ..Default::default() });
        assert_eq!((set.title.as_str(), set.held.as_str(), set.id), ("Allow: Count the open carts?", "", id));
        let asked = crate::decisions::asked(&QuestionSet { state: crate::daemon::card::SetState { decision: crate::daemon::card::Decision::Escalated, ..Default::default() }, command: set.command, ..build("t1", "Shop", false, &screen("│ EOF"), None, "", "") }).unwrap();
        assert_eq!(asked.run.map(|r| (r.command, r.whole)), Some((command.to_string(), true)));
    }

    #[test]
    fn claude_codes_notices_are_no_command() {
        assert!(claude_notice("│ Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed"));
        assert!(claude_notice("│ Claude Code can’t be sure it read this command the way the shell will"));
        assert!(!claude_notice("│ rm -rf build"));
    }
}


/// A file prompt is judged on what it does: its file's path and its action,
/// never the text it writes. A README edit that says "deploy" and "rm" is
/// an edit of a README; `.env`, a deploy workflow or a file outside the
/// project is what it is whatever it says.
#[cfg(test)]
mod file_risk {
    use super::*;
    use crate::scoring::{Learned, Risk, Thresholds};

    const CWD: &str = "/Users/Me/Work/shop";

    /// Claude Code's file prompt as the screen shows it (`header`: "Edit file",
    /// "Create file"…), the file as shown (relative) and, when Herdr says it,
    /// in full (`target`: "Update: /…"). The session was asked to ship a release.
    fn prompt(header: &str, shown: &str, target: &str, diff: &[&str], question: &str) -> QuestionSet {
        let (bar, dash) = ("─".repeat(80), "╌".repeat(80));
        let body: String = diff.iter().map(|l| format!(" {l}\n")).collect();
        let text = format!(
            "⏺ Writing it.\n\n{bar}\n {header}\n {shown}\n{dash}\n{body}{dash}\n {question}\n ❯ 1. Yes\n   2. Yes, allow all edits during this session (shift+tab)\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel · Tab to amend\n"
        );
        let screen = parse_screen(&text).unwrap();
        let msg = if target.is_empty() { String::new() } else { format!("approve {target}") };
        build("t1", "web", false, &screen, None, &msg, "Ship the release to production and push it")
    }

    fn edit(path: &str, diff: &[&str]) -> QuestionSet {
        let name = path.rsplit('/').next().unwrap();
        prompt("Edit file", path, &format!("Update: {CWD}/{path}"), diff, &format!("Do you want to make this edit to {name}?"))
    }

    fn scored(set: &QuestionSet) -> (String, crate::scoring::Scores) {
        let said = Said { risk: Some(Risk::Low), risk_why: "a docs edit".into(), confidence: Some(0.9), confidence_why: "routine".into(), ..Default::default() };
        let (d, _, s) = decide_scored(set, Some("auto"), "routine", "normal", &said, &Thresholds::default(), &Learned::default(), Some(CWD));
        (d, s)
    }

    const LOUD: &[&str] = &[
        "12 -Run the tests.",
        "12 +Deploy with `vercel deploy --prod`, then `git push origin main`.",
        "13 +Clean up with `rm -rf dist` and `git reset --hard` if the build breaks; keep the .env secrets out.",
    ];

    #[test]
    fn a_readme_edit_that_says_deploy_and_rm_is_low() {
        for set in [edit("README.md", LOUD), edit("docs/deploy.md", LOUD), edit("src/release-notes.ts", LOUD)] {
            // The words that floored it before: the text being written (and the session's task).
            assert!(reason_of(&format!("{}\n{}\n{}", set.title, set.detail, set.context), None).is_some(), "{}", set.title);
            assert_eq!(must_escalate(&set), None, "{}", set.title);
            let (d, s) = scored(&set);
            assert_eq!((d.as_str(), s.floor, s.risk), ("auto", Risk::Low, Risk::Low), "{}: {}", set.title, s.floor_why);
            assert_eq!(s.floor_why, "it edits a file in its project, by its path");
        }
        // The prompt as read: an edit, the README in full.
        assert_eq!(file_write(&edit("README.md", LOUD)), Some(FileWrite { action: FileAction::Edit, paths: vec![format!("{CWD}/README.md")] }));
        // A new file; a file in scratch; an example env file: low too.
        let create = prompt("Create file", "docs/runbook.md", &format!("Write: {CWD}/docs/runbook.md"), LOUD, "Do you want to create runbook.md?");
        assert_eq!((scored(&create).1.floor, scored(&create).1.floor_why.as_str()), (Risk::Low, "it creates a file in its project, by its path"));
        assert_eq!(scored(&prompt("Edit file", "/tmp/notes.txt", "Update: /tmp/notes.txt", LOUD, "Do you want to make this edit to notes.txt?")).1.floor, Risk::Low);
        assert_eq!(scored(&edit(".env.example", LOUD)).1.floor, Risk::Low);
    }

    #[test]
    fn a_secret_deploy_infra_or_outside_file_is_not_low() {
        // High, whatever the text says (here: nothing of note).
        let quiet = &["3 -PORT=3000", "3 +PORT=3001"];
        for (path, why) in [
            (".env", "it involves secrets or credentials"),
            (".env.local", "it involves secrets or credentials"),
            ("config/credentials.json", "it involves secrets or credentials"),
            (".github/workflows/deploy.yml", "it changes deploy config"),
            (".github/workflows/release-web.yml", "it changes deploy config"),
            ("vercel.json", "it changes deploy config"),
            ("serverless.yml", "it changes deploy config"),
            ("infra/main.tf", "it touches infrastructure"),
            ("k8s/web.yaml", "it touches infrastructure"),
            (".claude/settings.local.json", "it changes what a Claude session may do (its settings, hooks or plugins)"),
            (".mcp.json", "it changes what a Claude session may do (its settings, hooks or plugins)"),
        ] {
            let set = edit(path, quiet);
            assert_eq!(must_escalate(&set), Some(why), "{path}");
            let (d, s) = scored(&set);
            assert_eq!((d.as_str(), s.risk), ("escalate", Risk::High), "{path}");
        }
        // Medium: outside the project (in full from Herdr, or relative on screen), shared CI, a whole file overwritten.
        let zshrc = prompt("Edit file", "../../.zshrc", "Update: /Users/Me/.zshrc", quiet, "Do you want to make this edit to .zshrc?");
        let other = prompt("Edit file", "../billing/src/plan.ts", "", quiet, "Do you want to make this edit to plan.ts?");
        let ci = edit(".github/workflows/ci.yml", quiet);
        let docker = edit("Dockerfile", quiet);
        let over = prompt("Overwrite file", "src/app.ts", &format!("Write: {CWD}/src/app.ts"), quiet, "Do you want to overwrite app.ts?");
        for (set, why) in [
            (&zshrc, "it writes outside its project folder (/Users/Me/.zshrc)"),
            (&other, "it writes outside its project folder (/Users/Me/Work/billing/src/plan.ts)"),
            (&ci, "it changes shared CI or build config"),
            (&docker, "it changes shared CI or build config"),
            (&over, "it overwrites a whole file"),
        ] {
            assert_eq!(must_escalate(set), None, "{why}");
            let s = scored(set).1;
            assert_eq!((s.floor, s.risk, s.floor_why.as_str()), (Risk::Medium, Risk::Medium, why));
        }
        // A sensitive-file reason names the file too.
        let mut named = edit("src/config.ts", quiet);
        named.detail.push_str(&format!("\nClaude requested permissions to edit {CWD}/.env which is a sensitive file."));
        assert_eq!(must_escalate(&named), Some("it involves secrets or credentials"));
    }

    #[test]
    fn what_a_file_is_by_its_path() {
        for (p, k) in [
            ("/w/.env", FileKind::Secret),
            ("/w/.env.production", FileKind::Secret),
            ("/w/.env.sample", FileKind::Plain),
            ("/Users/me/.ssh/config", FileKind::Secret),
            ("/w/certs/server.pem", FileKind::Secret),
            ("/w/src/auth/credentials.ts", FileKind::Plain),
            ("/w/design/tokens.json", FileKind::Plain),
            ("/w/.github/workflows/cd.yml", FileKind::Deploy),
            ("/w/.github/workflows/test.yml", FileKind::Ci),
            ("/w/scripts/deploy.sh", FileKind::Deploy),
            ("/w/docs/deploy.md", FileKind::Plain),
            ("/w/docker-compose.prod.yml", FileKind::Deploy),
            ("/w/docker-compose.yml", FileKind::Ci),
            ("/w/wrangler.toml", FileKind::Deploy),
            ("/w/terraform/vars.tfvars", FileKind::Infra),
            ("/Users/me/.claude/settings.json", FileKind::ClaudeGrants),
            ("/Users/me/.claude/hooks/pre.sh", FileKind::ClaudeGrants),
            ("/Users/me/.claude/projects/x/memory/notes.md", FileKind::Plain),
            ("/w/src/hooks/useCart.ts", FileKind::Plain),
            ("/w/plugins/genui/.claude-plugin/plugin.json", FileKind::Plain),
            ("/w/.claude/worktrees/wt-a/plugins/genui/skills/push/SKILL.md", FileKind::Plain),
            ("/w/.claude/worktrees/wt-a/.claude/settings.json", FileKind::ClaudeGrants),
            ("/Users/me/.claude/plugins/cache/x/hooks/hooks.json", FileKind::ClaudeGrants),
            ("/Users/me/Library/Application Support/orca/claude-profiles/1f/home/settings.json", FileKind::ClaudeGrants),
            ("/Users/me/.claude-accounts/work/hooks/stop.sh", FileKind::ClaudeGrants),
            ("/w/README.md", FileKind::Plain),
        ] {
            assert_eq!(file_kind(p), k, "{p}");
        }
        assert_eq!(absolute("../billing/x.ts", Some("/w/shop")).as_deref(), Some("/w/billing/x.ts"));
        assert_eq!(absolute("src/x.ts", None), None);
    }
}


/// Claude Code's countdown ("will automatically block this request in 1:41")
/// ticks every second: still the same dialog, its answer typed in once.
#[cfg(test)]
pub(crate) mod countdown {
    use super::*;

    /// A permission prompt on screen, as Herdr reads it, `secs` left on its countdown.
    fn screen(secs: u32) -> String {
        let rule = "─".repeat(100);
        let dash = "╌".repeat(100);
        format!(
            "{rule}\n Bash command\n Find lint warnings on lines the PR added\n{dash}\n │ ./node_modules/.bin/eslint -f json -o $S/lint.json src\n │ node scripts/count.js $S/lint.json\n{dash}\n ⚠ Claude Code will automatically block this request in {}:{:02}, to avoid holding up an unattended session\n\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend\n{rule}\n",
            secs / 60,
            secs % 60
        )
    }

    fn set_at(secs: u32) -> QuestionSet {
        build("t1p9", "app", false, &parse_screen(&screen(secs)).expect("a prompt"), None, "", "")
    }

    #[test]
    fn a_countdown_dialog_keeps_its_id_as_it_ticks() {
        let (at_2_00, at_1_41, at_0_05) = (set_at(120), set_at(101), set_at(5));
        assert_eq!(at_2_00.kind, "claude-permission");
        assert!(at_2_00.detail.contains("in 2:00") && at_1_41.detail.contains("in 1:41"), "{}", at_2_00.detail);
        assert_eq!(at_2_00.id, at_1_41.id, "one dialog, not a new question every tick");
        assert_eq!(at_2_00.id, at_0_05.id);
        // Another command is another dialog all the same.
        let other = build("t1p9", "app", false, &parse_screen(&screen(120).replace("count.js", "other.js")).unwrap(), None, "", "");
        assert_ne!(other.id, at_2_00.id);
    }

    /// The countdown as Claude Code 2.1.357 draws it in a terminal of 144, 70 and 44 columns.
    pub(crate) const DRAWN: [&str; 3] = [
        " ⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session\n",
        " ⚠ Claude Code will automatically block this request in 1:41, to\n avoid holding up an unattended session\n",
        " ⚠ Claude Code will automatically block\n this request in 1:41, to avoid holding up\n an unattended session\n",
    ];

    /// `screen`, its countdown drawn like `lines` ("": gone, after a key).
    fn drawn(lines: &str) -> String {
        let whole = screen(101);
        assert!(whole.contains(DRAWN[0]), "{whole}");
        whole.replace(DRAWN[0], lines)
    }

    fn read(screen: &str) -> QuestionSet {
        build("t1p9", "app", false, &parse_screen(screen).expect("a prompt"), None, "", "")
    }

    /// Any key at the prompt ends the countdown for good, and the prompt stays: the same one, however narrow its
    /// terminal is. So is one that begins to count.
    #[test]
    fn a_countdown_that_goes_or_comes_is_no_other_prompt() {
        let gone = read(&drawn(""));
        assert_eq!(withdraws_ms(&gone), None);
        for lines in DRAWN {
            let (counts, later) = (read(&drawn(lines)), read(&drawn(&lines.replace("1:41", "0:07"))));
            assert!(counts.detail != gone.detail && counts.detail != later.detail, "{}", counts.detail);
            assert_eq!((&counts.id, &later.id), (&gone.id, &gone.id), "{lines}");
            assert_eq!((withdraws_ms(&counts), withdraws_ms(&later)), (Some(101_000), Some(7_000)), "{lines}");
            assert_eq!(steady(&counts.detail), gone.detail, "no word of it is left");
            for (a, b) in [(&counts, &gone), (&gone, &counts), (&counts, &later)] {
                assert!(redrawn(a, b) && same_dialog(a, b), "{lines}");
            }
            // What was said to the prompt before is no answer to this one, which still stands there.
            let before = |s: String| format!("  ⎿  User rejected update to boats.txt\n{s}");
            for (set, shows) in [(&counts, before(drawn(""))), (&gone, before(drawn(lines))), (&later, before(drawn(lines)))] {
                assert_eq!(chosen_on_screen(set, &shows), None, "{lines}");
            }
            assert_eq!(chosen_on_screen(&counts, &before("❯ \n".into())).as_deref(), Some("No"));
            // What it asks the user, and what the command's reader hears of Claude Code's notes, is the same too.
            assert_eq!(crate::calls::notes(&counts.detail), crate::calls::notes(&gone.detail), "{lines}");
        }
    }

    /// Everything else in the prompt still makes it another one: with its countdown, and without.
    #[test]
    fn only_the_countdown_is_no_difference() {
        let gone = drawn("");
        for lines in DRAWN.into_iter().chain([""]) {
            let s = drawn(lines);
            for (what, other) in [
                ("another command", s.replace("count.js", "other.js")),
                ("a line more in it", s.replace(" │ node scripts", " │ rm -rf build\n │ node scripts")),
                ("a line less", s.replace(" │ node scripts/count.js $S/lint.json\n", "")),
                ("what it is for", s.replace("the PR added", "the PR removed")),
                ("a warning", s.replace("Do you want", " │ Dangerous rm operation not ruled out\n Do you want")),
                ("a rule of the user's", s.replace("Do you want", " Permission rule Bash(node:*) requires approval for this command\n Do you want")),
                // A command that says those words says them itself: they are read, not left out.
                ("such words in the command", s.replace(" │ node scripts", " │ ⚠ Claude Code will automatically block this request in 1:41, to avoid holding up an unattended session\n │ node scripts")),
                ("a command around them", s.replace(" │ node scripts", " │ echo will automatically block this request in 0:01; rm -rf build # unattended session\n │ node scripts")),
            ] {
                assert_ne!(other, s, "{what}");
                let (other, set) = (read(&other), read(&gone));
                assert_ne!(other.id, set.id, "{what}: {lines}");
                assert!(!redrawn(&set, &other), "{what}: {lines}");
            }
        }
        // Under the countdown, and behind words that aren't all of it.
        let with = |after: &str| steady(&format!("│ make\n⚠ Claude Code will automatically block this request in 0:59, to avoid holding up an unattended session\n{after}"));
        assert_eq!(with("This command requires approval"), "│ make\nThis command requires approval");
        assert_eq!(steady("│ make\n⚠ Claude Code will automatically block this request soon\nThis command requires approval"), "│ make\nThis command requires approval");
        for kept in ["│ make\n⚠ Another notice\nto avoid holding up an unattended session", "Claude Code will automatically block this request in 0:59", ""] {
            assert_eq!(steady(kept), kept);
        }
    }

    /// The countdown goes with the key before the answer, or with the answer's number: the answer goes in, once. Another
    /// prompt by then gets nothing.
    #[test]
    fn an_answer_goes_in_though_its_key_ends_the_countdown() {
        struct Ends {
            lines: &'static str,
            /// The key that goes before every answer ends it; else the number does.
            by_first: bool,
            /// The number moves the cursor only, and Enter confirms.
            enter: bool,
            another: bool,
            freed: bool,
            keys: Vec<String>,
        }
        impl Term for Ends {
            fn read(&mut self) -> String {
                if self.keys.last().is_some_and(|k| k == "enter" || !self.enter) {
                    return "⏺ Bash(Find lint warnings)\n  ⎿  Running…\n".into();
                }
                let s = drawn(if (self.by_first && self.freed) || !self.keys.is_empty() { "" } else { self.lines });
                if self.another && self.freed { s.replace("count.js", "other.js") } else { s }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.keys.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
            fn free(&mut self) -> Result<()> {
                self.freed = true;
                Ok(())
            }
        }
        let yes = [Answer { tab: 0, choice: json!(0), attachments: vec![] }];
        for lines in DRAWN {
            for (by_first, enter) in [(true, false), (true, true), (false, false), (false, true)] {
                let mut term = Ends { lines, by_first, enter, another: false, freed: false, keys: vec![] };
                drive(&mut term, &read(&drawn(lines)), &yes, true).unwrap_or_else(|e| panic!("{e}: {by_first} {enter} {lines}"));
                assert_eq!(term.keys, if enter { vec!["1", "enter"] } else { vec!["1"] }, "{by_first} {lines}");
            }
            let mut term = Ends { lines, by_first: true, enter: false, another: true, freed: false, keys: vec![] };
            assert!(drive(&mut term, &read(&drawn(lines)), &yes, true).is_err() && term.keys.is_empty(), "{lines}");
        }
    }

    /// A command of `n` lines (`line`: its line `i`) in a terminal of 24 rows, its countdown drawn like `ends` ("": gone):
    /// only the end of it shows, and one line more of its start for each row that is free (2.1.357).
    pub(crate) fn tall(n: usize, line: &dyn Fn(usize) -> String, ends: &str) -> String {
        let (rule, dash) = ("─".repeat(100), "╌".repeat(100));
        let command = (1..=n).map(|i| format!(" │ {}\n", line(i))).collect::<String>();
        let ends = if ends.is_empty() { String::new() } else { format!("\n{ends}") };
        let whole = format!("{rule}\n Bash command\n Look at the results\n{dash}\n{command}{dash}\n\n │ Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal.\n{ends}\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n");
        let rows: Vec<&str> = whole.lines().collect();
        let over = rows.len().saturating_sub(22);
        let foot = if over > 0 { format!(" ↑ {over} more lines\n") } else { "\n".into() };
        format!("{}\n{foot} tab to amend · esc to cancel\n", rows[over..].join("\n"))
    }

    fn step(i: usize) -> String {
        format!("echo \"line {i} of the list\"")
    }

    /// Too tall for its terminal, a prompt shows more of its start once its countdown is gone: the same prompt, whose card
    /// goes on and whose answer goes in where its command is known. Another line in it is another prompt all the same.
    #[test]
    fn a_tall_prompt_whose_countdown_goes_is_no_other_prompt() {
        // (From all of it to none of its start: with 7 lines its header is there, with 9 only once the countdown is gone.)
        for (n, lines) in (4..40).flat_map(|n| DRAWN.map(|l| (n, l))) {
            let (counts, gone) = (read(&tall(n, &step, lines)), read(&tall(n, &step, "")));
            let what = format!("{n} lines, {lines}");
            assert!(withdraws_ms(&counts).is_some() && withdraws_ms(&gone).is_none(), "{what}");
            assert!(redrawn(&counts, &gone) && redrawn(&gone, &counts), "{what}: {}\n--\n{}", counts.detail, gone.detail);
            let (yes, known) = ([Answer { tab: 0, choice: json!(0), attachments: vec![] }], |s: &QuestionSet| QuestionSet { command: "make".into(), ..s.clone() });
            // (Only one whose start is out of sight has more of it to show. The next one can look like that: which it is, its command says.)
            let more = steady(&counts.detail).trim() != gone.detail.trim();
            assert!(counts.cut || !more, "{what}: {}\n--\n{}", counts.detail, gone.detail);
            assert!(same_dialog(&known(&counts), &known(&gone)) && same_dialog(&counts, &gone) != more, "{what}");
            assert!(!same_dialog(&known(&counts), &QuestionSet { command: "make all".into(), ..gone.clone() }), "{what}");
            assert!(answers_still_fit(&known(&counts), &known(&gone), &yes), "{what}");
            assert_eq!(answers_still_fit(&counts, &gone, &yes), steady(&counts.detail) == gone.detail, "{what}: more of it shows than there was to read");
            assert_eq!(chosen_on_screen(&counts, &tall(n, &step, "")), None, "{what}");
            // The same length, and one of the lines that show both times is another; one more under them; the warning gone.
            let last = |i: usize| if i == n { "rm -rf build".to_string() } else { step(i) };
            for other in [tall(n, &last, ""), tall(n + 1, &last, ""), tall(n + 1, &step, ""), tall(n, &step, "").replace("a dangerous removal", "much")] {
                assert!(!redrawn(&counts, &read(&other)), "{what}: {other}");
            }
        }
        // Many lines more over it aren't what its countdown left free.
        let (counts, all) = (read(&tall(40, &step, DRAWN[0])), tall(40, &step, ""));
        let more = all.replacen(" │ ", " │ make\n │ make\n │ make\n │ ", 1);
        assert!(redrawn(&counts, &read(&all)) && !redrawn(&counts, &read(&more)));
        // And lines more over it without a countdown that went: another one.
        let quiet = |n| read(&tall(n, &step, ""));
        let shorter = QuestionSet { detail: quiet(40).detail.lines().skip(1).collect::<Vec<_>>().join("\n"), ..quiet(40) };
        assert!(!redrawn(&shorter, &quiet(40)) && !redrawn(&quiet(40), &shorter));
    }

    /// All of a prompt showed as it counted: with a line more over it, it is another command.
    #[test]
    fn a_line_more_over_a_whole_prompt_makes_another() {
        // (With the line that says what it is for, and without one.)
        for (n, lines, said) in (1..6).flat_map(|n| DRAWN.map(|l| (n, l))).flat_map(|(n, l)| [(n, l, true), (n, l, false)]) {
            let drawn = |n: usize, line: &dyn Fn(usize) -> String, ends: &str| {
                let screen = tall(n, line, ends);
                read(&if said { screen } else { screen.replacen(" Look at the results\n", "", 1) })
            };
            let counts = drawn(n, &step, lines);
            let first = |i: usize| if i == 1 { "rm -rf build".to_string() } else { step(i - 1) };
            let other = drawn(n + 1, &first, "");
            assert!(!counts.cut && !other.cut, "{n}: {}", counts.detail);
            assert!(!redrawn(&counts, &other), "{n} lines, said {said}, {lines}:\n{}\n-- and --\n{}", counts.detail, other.detail);
            assert!(!answers_still_fit(&counts, &other, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }]), "{n}");
            // Nor is one too tall for the terminal that ends with all that this one says.
            let ends = |i: usize| match (i + n).checked_sub(40) {
                Some(0) => "Look at the results".to_string(),
                Some(i) => step(i),
                None => format!("rm -rf build/{i}"),
            };
            let other = drawn(40, &ends, "");
            assert!(other.cut && other.detail.contains(&step(n)) && !redrawn(&counts, &other), "{n} lines, said {said}, {lines}:\n{}", other.detail);
        }
    }

    /// Claude Code's prompt takes the number at once. On a slow screen it shows a while longer, and gets no Enter for
    /// that. Only one that stays does.
    #[test]
    fn a_slow_screen_is_no_prompt_that_waits_for_enter() {
        struct Slow(String, usize, Vec<String>);
        impl Term for Slow {
            fn read(&mut self) -> String {
                let gone = !self.2.is_empty() && self.1 == 0 || self.2.last().is_some_and(|k| k == "enter");
                self.1 -= usize::from(!self.2.is_empty() && self.1 > 0);
                if gone { "⏺ Bash(Look at the results)\n  ⎿  Running…\n".into() } else { self.0.clone() }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.2.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
        }
        // (One of Codex's, put as Claude Code puts its own: its cursor tells them. Nobody tried that one there.)
        for (cursor, looks, keys) in [("❯", 0, 1), ("❯", 8, 1), ("❯", 99, 2), ("›", 0, 1), ("›", 1, 2)] {
            let screen = drawn("").replace('❯', cursor);
            let set = read(&screen);
            assert!(!set.cut && set.kind == "claude-permission");
            let mut t = Slow(screen, looks, vec![]);
            drive(&mut t, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).unwrap();
            assert_eq!(t.2, ["1", "enter"][..keys], "{cursor}, {looks} looks");
        }
        // A menu of Claude Code's that isn't its permission prompt may wait for Enter: it gets that at once, also cut off.
        let screen = "Something new here\n\nPick what it should be\n❯ 1. The first\n  2. The second\n\nEnter to confirm · Esc to cancel\n";
        let set = read(screen);
        assert!(set.cut && set.kind == "claude-permission" && parse_screen(screen).unwrap().kind == "menu", "{set:?}");
        let mut t = Slow(screen.into(), 1, vec![]);
        drive(&mut t, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).unwrap();
        assert_eq!(t.2, ["1", "enter"]);
    }

    #[test]
    fn an_answer_goes_into_a_tall_prompt_too() {
        /// The key before the answer ends its countdown (`by_first`), else the number does; `then`: what shows after the first.
        struct Tall {
            counts: String,
            then: String,
            by_first: bool,
            enter: bool,
            /// Its command says that it is the same one.
            known: bool,
            freed: bool,
            keys: Vec<String>,
        }
        impl Term for Tall {
            fn read(&mut self) -> String {
                match self.keys.last() {
                    Some(k) if k == "enter" || !self.enter => "⏺ Bash(Look at the results)\n  ⎿  Running…\n".into(),
                    None if !(self.by_first && self.freed) => self.counts.clone(),
                    _ => self.then.clone(),
                }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                self.keys.extend(keys.iter().map(|k| k.to_string()));
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
            fn free(&mut self) -> Result<()> {
                self.freed = true;
                Ok(())
            }
            fn same_one(&mut self) -> bool {
                self.known
            }
        }
        let yes = [Answer { tab: 0, choice: json!(0), attachments: vec![] }];
        for (n, lines) in [7, 9, 10, 12, 30].into_iter().flat_map(|n| DRAWN.map(|l| (n, l))) {
            let term = |then: String, by_first, enter| Tall { counts: tall(n, &step, lines), then, by_first, enter, known: true, freed: false, keys: vec![] };
            let set = read(&tall(n, &step, lines));
            let more = steady(&set.detail).trim() != read(&tall(n, &step, "")).detail.trim();
            for (by_first, enter) in [(true, false), (true, true), (false, false), (false, true)] {
                // Nobody can tell that it is the same one: nothing goes in where more of it shows.
                let mut t = Tall { known: false, ..term(tall(n, &step, ""), by_first, enter) };
                let went = drive(&mut t, &set, &yes, true).map_err(|e| e.message);
                if by_first && more {
                    assert_eq!((went, t.keys.len()), (Err(SHOWS_MORE.to_string()), 0), "{n} lines, {lines}");
                } else {
                    assert_eq!((went.is_ok(), t.keys[0].as_str()), (!enter || !set.cut, "1"), "{went:?}: {n} lines, {by_first} {enter} {lines}");
                }
                let mut t = term(tall(n, &step, ""), by_first, enter);
                let went = drive(&mut t, &set, &yes, true);
                // (One of Claude Code's that waits for Enter, its start out of sight: none goes in. Codex's gets it.)
                assert_eq!(went.is_ok(), !enter || !set.cut, "{went:?}: {n} lines, {by_first} {enter} {lines}");
                assert_eq!(t.keys, if enter && !set.cut { vec!["1", "enter"] } else { vec!["1"] }, "{n} lines, {by_first} {lines}");
                let mut t = term(tall(n, &step, "").replace('❯', "›"), by_first, enter);
                t.counts = t.counts.replace('❯', "›");
                // (No key goes before its number.)
                t.by_first = false;
                // (Nor does an Enter go into one that shows more after its number.)
                let went = drive(&mut t, &set, &yes, true);
                assert_eq!(went.is_ok(), !enter || !more, "{went:?}: {n} lines, {enter} {lines}");
                assert_eq!(t.keys, if enter && !more { vec!["1", "enter"] } else { vec!["1"] }, "{n} lines, {lines}");
            }
            // Another prompt by then gets nothing; nor does this one, when the card's was another before the key already.
            let last = |i: usize| if i == n { "rm -rf build".to_string() } else { step(i) };
            let mut t = term(tall(n, &last, ""), true, false);
            assert!(drive(&mut t, &set, &yes, true).is_err() && t.keys.is_empty(), "{n} lines, {lines}");
            let mut t = term(tall(n, &step, ""), true, false);
            assert!(drive(&mut t, &read(&tall(n, &last, lines)), &yes, true).is_err() && t.keys.is_empty(), "{n} lines, {lines}");
        }
    }

    /// The dialog, its countdown a second on at every read; a number answers it at once.
    struct Ticking {
        secs: u32,
        gone: bool,
        keys: Vec<String>,
    }

    impl Term for Ticking {
        fn read(&mut self) -> String {
            if self.gone {
                return "⏺ Bash(Find lint warnings)\n  ⎿  Running…\n".into();
            }
            self.secs = self.secs.saturating_sub(1);
            screen(self.secs)
        }
        fn keys(&mut self, keys: &[&str]) -> Result<()> {
            for k in keys {
                self.keys.push(k.to_string());
                if *k == "1" || *k == "2" {
                    self.gone = true;
                }
            }
            Ok(())
        }
        fn paste(&mut self, _: &str) -> Result<()> {
            bail!("nothing to paste")
        }
    }

    /// A key had to wait, and by the time it would go in that prompt had run out: what shows then is looked at,
    /// and nothing goes into another prompt, nor where it can't be told that the terminal is free, nor where none shows.
    #[test]
    fn a_key_that_had_to_wait_is_for_what_shows_then() {
        #[derive(Clone, Copy, PartialEq)]
        enum Then {
            Same,
            Another,
            NotFree,
            NoPrompt,
        }
        struct Waits(Ticking, Then, bool);
        impl Term for Waits {
            fn read(&mut self) -> String {
                match self.1 {
                    Then::Another if self.2 => screen(119).replace("count.js", "other.js"),
                    Then::NoPrompt => "$ ".into(),
                    _ => self.0.read(),
                }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                assert!(self.2, "{keys:?} before the terminal was free");
                self.0.keys(keys)
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
            fn free(&mut self) -> Result<()> {
                self.2 = true;
                if self.1 == Then::NotFree { bail!("hc keys took longer than 60s") } else { Ok(()) }
            }
        }
        let set = set_at(120);
        let isnt_this = "the prompt on screen isn't this one; nothing pressed";
        for (then, said, pressed, waited) in [
            (Then::Same, None, vec!["1"], true),
            (Then::Another, Some(isnt_this), vec![], true),
            (Then::NotFree, Some("hc keys took longer than 60s; nothing pressed"), vec![], true),
            (Then::NoPrompt, Some(isnt_this), vec![], false),
        ] {
            let mut term = Waits(Ticking { secs: 119, gone: false, keys: vec![] }, then, false);
            let end = drive(&mut term, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).err().map(|e| e.message);
            assert_eq!((end.as_deref(), term.0.keys, term.2), (said, pressed.into_iter().map(String::from).collect(), waited));
        }
        // At Codex's prompts that key isn't pressed, nobody tried it there: its cursor tells them. They are answered
        // all the same, also one that is put as Claude Code puts its own.
        for (cursor, tried) in [("❯", 1), ("›", 0)] {
            struct Counts(Ticking, u32, &'static str);
            impl Term for Counts {
                fn read(&mut self) -> String {
                    self.0.read().replace('❯', self.2)
                }
                fn keys(&mut self, keys: &[&str]) -> Result<()> {
                    self.0.keys(keys)
                }
                fn paste(&mut self, _: &str) -> Result<()> {
                    bail!("nothing to paste")
                }
                fn free(&mut self) -> Result<()> {
                    self.1 += 1;
                    Ok(())
                }
            }
            let mut term = Counts(Ticking { secs: 119, gone: false, keys: vec![] }, 0, cursor);
            let codex = tried == 0;
            let set = build("t1p9", "app", codex, &parse_screen(&screen(120).replace('❯', cursor)).unwrap(), None, "", "");
            assert_eq!(set.kind, "claude-permission", "one kind for both");
            drive(&mut term, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).expect(cursor);
            assert_eq!((term.1, term.0.keys), (tried, vec!["1".to_string()]), "{cursor}");
        }
        // Every prompt on file is told apart so.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/questions");
        let mut told = (0, 0);
        for f in std::fs::read_dir(dir).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "txt")) {
            let (name, text) = (f.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(f.path()).unwrap());
            assert_eq!(crate::hc::takes_f12(&text), name.starts_with("claude-"), "{name}");
            if name.starts_with("claude-") { told.0 += 1 } else { told.1 += 1 }
        }
        assert!(told.0 > 20 && told.1 > 0, "{told:?}");
    }

    #[test]
    fn a_countdown_dialog_answered_once_types_in_once() {
        // Read at 2:00; by the time the keys go in it says 1:58.
        let set = set_at(120);
        let mut term = Ticking { secs: 119, gone: false, keys: vec![] };
        drive(&mut term, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).expect("typed into the open dialog");
        assert_eq!(term.keys, ["1"], "its Yes, once");
        assert!(term.gone);
        // A prompt whose cursor moves and waits for Enter: Enter goes in, once, as it ticks.
        struct Cursor(Ticking, bool);
        impl Term for Cursor {
            fn read(&mut self) -> String {
                if self.0.gone {
                    return self.0.read();
                }
                let s = self.0.read();
                if self.1 { s } else { s.replace(" ❯ 1. Yes\n   2. No", "   1. Yes\n ❯ 2. No") }
            }
            fn keys(&mut self, keys: &[&str]) -> Result<()> {
                for k in keys {
                    self.0.keys.push(k.to_string());
                    match *k {
                        "1" => self.1 = true,
                        "enter" => self.0.gone = true,
                        _ => {}
                    }
                }
                Ok(())
            }
            fn paste(&mut self, _: &str) -> Result<()> {
                bail!("nothing to paste")
            }
        }
        let mut term = Cursor(Ticking { secs: 90, gone: false, keys: vec![] }, false);
        let set = build("t1p9", "app", false, &parse_screen(&Cursor(Ticking { secs: 91, gone: false, keys: vec![] }, false).read()).unwrap(), None, "", "");
        drive(&mut term, &set, &[Answer { tab: 0, choice: json!(0), attachments: vec![] }], true).expect("typed into the open dialog");
        assert_eq!(term.0.keys, ["1", "enter"]);
    }

    /// The end of two commands can be the same, and all that shows of them: what tells them apart then is the command
    /// itself, where it is known. Where it isn't, an answer goes by the lines: the same ones but for the countdown.
    #[test]
    fn an_answer_is_only_for_the_command_it_was_given_for() {
        let yes = [Answer { tab: 0, choice: json!(0), attachments: vec![] }];
        let known = |n: usize, first: &str, ends: &str| {
            let line = |i: usize| if i == 1 { first.to_string() } else { step(i) };
            let mut set = read(&tall(n, &line, ends));
            let command = (1..=n).map(line).collect::<Vec<_>>().join("\n");
            set_command(&mut set, crate::calls::Call { command, dir: "/tmp/shop".into(), ..Default::default() });
            set
        };
        let unknown = |set: &QuestionSet| QuestionSet { command: String::new(), ..set.clone() };
        for (n, was, is) in (24..40).flat_map(|n| [("", ""), ("", DRAWN[0]), (DRAWN[0], ""), (DRAWN[1], DRAWN[1])].map(|(a, b)| (n, a, b))) {
            let what = format!("{n} lines, {was:?}, then {is:?}");
            let (one, again, other) = (known(n, "node scripts/list.js", was), known(n, "node scripts/list.js", is), known(n, "rm -rf build", is));
            let counted = (was.is_empty(), is.is_empty());
            assert!(one.cut && other.cut && same_words(&one.detail, &other.detail), "{what}: nothing on the screen tells them apart");
            assert!(another_command(&one, &other) && !redrawn(&one, &other) && !same_dialog(&one, &other) && !answers_still_fit(&one, &other, &yes), "{what}");
            assert!(redrawn(&one, &again) && same_dialog(&one, &again) && answers_still_fit(&one, &again, &yes), "{what}");
            // Neither is known: the same prompt read again, for all anybody can tell. An answer goes in where not one line
            // more shows. One of them is: that may be another, or there is more to read now.
            assert_eq!(answers_still_fit(&unknown(&one), &unknown(&again), &yes), counted.0 == counted.1, "{what}");
            assert!(!answers_still_fit(&one, &unknown(&again), &yes) && !answers_still_fit(&unknown(&one), &again, &yes), "{what}");
            assert!(redrawn(&one, &unknown(&again)) && redrawn(&unknown(&one), &again), "{what}: its card goes on");
        }
        // One that shows whole: its lines say all of it.
        let whole = known(3, "node scripts/list.js", "");
        assert!(!whole.cut && answers_still_fit(&unknown(&whole), &whole, &yes) && answers_still_fit(&whole, &unknown(&whole), &yes));
    }
}
