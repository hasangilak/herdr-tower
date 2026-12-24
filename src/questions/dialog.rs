//! Claude Code's question dialog (`AskUserQuestion`) as it looks since
//! 2.1.355. No arrows and no boxes any more:
//!
//! ```text
//! ────────────────────────────────────────
//!   Ask  Paint ✔   Tools   Submit
//!
//!   Which tools go into the shed?
//!   ❯ 1. [✔] Rake
//!            For the leaves.
//!     2. [ ] Type something else
//!        Next
//!
//!   ↑/↓ to navigate · ←/→ to switch · space to toggle · esc to cancel
//! ```
//!
//! One question alone has `Ask · Paint` for its tabs, its review lists
//! `Paint:  Green` for each tab. In a narrow window the tabs and the footer
//! wrap, in a low one options (`↓ 2.`, `+2 more options`) and the start of a
//! long question (`↑ 3 more lines`), its tabs with it, are out of sight.
//!
//! What is asked comes from the session's transcript (`asked_on`): the
//! screen says where the dialog stands, and that it is still that one.

use super::{Screen, ScreenOpt, Tab, is_rule, option_line, own_side, parse_screen, same_question, ungutter};

/// The words of the last option while nothing is typed there.
const OWN: &str = "Type something else";
/// How far in an option's further lines and the button under them stand.
const UNDER: usize = 7;

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !c.is_control() && *c != '\u{fffd}').collect()
}

/// A rule over the whole width: over a dialog, never one in its words.
fn roof(l: &str) -> bool {
    l.starts_with('─') && is_rule(l)
}

/// `  ❯ 3. [✔] Label`: an option, by where its number stands. An arrow
/// there says that more of them are out of sight.
fn option(l: &str) -> Option<ScreenOpt> {
    let rest = l.strip_prefix("  ")?;
    let mark = rest.chars().next().filter(|c| matches!(c, '❯' | '↑' | '↓' | ' '))?;
    let rest = rest[mark.len_utf8()..].strip_prefix(' ').filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))?;
    let (_, n, checked, label) = option_line(rest)?;
    let (label, picked) = match label.strip_suffix('✔') {
        Some(l) if checked.is_none() => (l.trim_end().to_string(), true),
        _ => (label, false),
    };
    Some(ScreenOpt { n, label, checked, cursor: mark == '❯', picked, ..Default::default() })
}

/// `Next` or `Submit` under the options of a multiple choice: whether the cursor is on it, and whether it submits.
fn button(l: &str, multi: bool) -> Option<(bool, bool)> {
    let on = l.strip_prefix("  ❯  ").map(str::trim);
    let word = on.or_else(|| Some(l.trim()).filter(|_| indent(l) == UNDER)).filter(|w| multi && matches!(*w, "Next" | "Submit"))?;
    Some((on.is_some(), word == "Submit"))
}

/// The key hints under a dialog, from their first line on: narrow windows wrap them.
fn footer(lines: &[&str]) -> bool {
    indent(lines[0]) == 2 && squash(&lines.iter().take_while(|l| !l.trim().is_empty()).copied().collect::<String>()).to_lowercase().contains("esctocancel")
}

/// All under a question: its options, its button, and what is out of sight.
#[derive(Default)]
struct Rows {
    options: Vec<ScreenOpt>,
    on_button: bool,
    submits: bool,
    /// `↑ 3 more lines`: the dialog's start is.
    scrolled: bool,
}

/// From its first option down to its key hints. None: something else stands there, or another dialog is under it.
fn rows(lines: &[&str], first: usize) -> Option<Rows> {
    let mut r = Rows::default();
    for (i, l) in lines.iter().enumerate().skip(first) {
        let t = l.trim();
        let multi = r.options.last().is_some_and(|o| o.checked.is_some());
        if t.is_empty() {
            continue;
        }
        if let Some(o) = option(l) {
            r.options.push(o);
        } else if let Some((on, submits)) = button(l, multi) {
            (r.on_button, r.submits) = (on, submits);
        } else if t.starts_with(['+', '↑', '↓']) && (t.contains(" more line") || t.contains(" more option")) {
            r.scrolled |= t.contains(" more line");
        } else if footer(&lines[i..]) {
            let under = lines[i..].iter().skip(1);
            return (!under.clone().any(|l| roof(l) || option_line(l).is_some())).then_some(r);
        } else if indent(l) >= UNDER {
            let d = &mut r.options.last_mut()?.description;
            if !d.is_empty() {
                d.push(' ');
            }
            d.push_str(t);
        } else {
            return None;
        }
    }
    None
}

/// The tabs in the line `at` (each with its tick), whether they are several, and where they end.
fn tabs(lines: &[&str], at: usize) -> Option<(Vec<(String, bool)>, bool, usize)> {
    if let Some(title) = lines[at].strip_prefix("  Ask · ") {
        return Some((vec![(title.trim().to_string(), false)], false, at + 1));
    }
    let first = lines[at].strip_prefix("  Ask  ")?;
    let end = lines[at..].iter().position(|l| l.trim().is_empty()).map(|n| at + n)?;
    let mut words: Vec<&str> = std::iter::once(first).chain(lines[at + 1..end].iter().copied()).flat_map(|l| l.split("  ")).map(str::trim).filter(|w| !w.is_empty()).collect();
    words.pop().filter(|w| *w == "Submit")?;
    let tabs: Vec<(String, bool)> = words.iter().map(|w| w.strip_suffix('✔').map_or((w.to_string(), false), |t| (t.trim_end().to_string(), true))).collect();
    (!tabs.is_empty()).then_some((tabs, true, end))
}

/// A tab's title as the dialog shows it (a long one ends with `…`) is this one.
fn titled(shown: &str, title: &str) -> bool {
    let (shown, title) = (squash(shown), squash(title));
    shown == title || shown.strip_suffix('…').is_some_and(|head| title.starts_with(head))
}

/// What the review lists for each of `tabs`, in their order: `  Paint:  Green`, a long answer on more lines under it
/// (in a very narrow window all of it stands under `  Paint:`).
fn reviewed(lines: &[&str], tabs: &[(String, bool)]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in lines.iter().filter(|l| !l.trim().is_empty()) {
        let next = l.split_once(":  ").or_else(|| l.strip_suffix(':').map(|t| (t, ""))).filter(|(title, _)| indent(l) == 2 && tabs.get(out.len()).is_some_and(|(t, _)| titled(t, title)));
        match (next, out.last_mut()) {
            (Some((_, answer)), _) => out.push(answer.trim().to_string()),
            (None, Some(last)) => *last = format!("{last} {}", l.trim()).trim_start().to_string(),
            (None, None) => {}
        }
    }
    out
}

/// Whether the dialog of this look stands at the end of `lines`, by its tabs under a rule: `Some(None)` when it does and
/// can't be read. (It is no other kind of dialog then, whatever its words are.)
pub(super) fn read(lines: &[&str]) -> Option<Option<Screen>> {
    let at = lines.iter().rposition(|l| l.starts_with("  Ask  ") || l.starts_with("  Ask · "))?;
    let (tabs, many, next) = tabs(lines, at)?;
    // (Of two prompts the lower one is up. What stands over this one is a rule, or out of sight.)
    let roofed = lines[..at].last().is_none_or(|l| roof(l)) || lines[..at].iter().all(|l| l.trim().is_empty());
    let under = lines[next..].iter().position(|l| roof(l)).map_or(lines.len(), |n| next + n);
    let own = |first: usize| rows(lines, first).filter(|r| roofed || r.scrolled);
    let first = (next..under).find(|i| option(lines[*i]).is_some());
    let Some((first, rows)) = first.and_then(|f| Some((f, own(f)?))) else {
        return (roofed && under == lines.len()).then_some(None);
    };
    let over = &lines[next..first];
    let labels: Vec<&str> = rows.options.iter().map(|o| o.label.as_str()).collect();
    if many && labels == ["Submit answers", "Cancel"] {
        let unanswered = tabs.iter().any(|(_, a)| !a);
        return Some(Some(Screen { kind: "review".into(), fresh: true, unanswered, review: reviewed(over, &tabs), tabs, has_submit: true, options: rows.options, ..Default::default() }));
    }
    let question = over.iter().map(|l| ungutter(l)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    if question.is_empty() {
        return Some(None);
    }
    Some(Some(Screen {
        kind: "ask".into(),
        fresh: true,
        tabs,
        has_submit: many || rows.submits,
        question,
        options: rows.options,
        on_button: rows.on_button,
        ..Default::default()
    }))
}

/// The options on screen are those of `tab`, as many of them as show: each by its number and the start of its words
/// (its label may wrap, and runs into its description then), the one after them for words of one's own.
fn fits(options: &[ScreenOpt], tab: &Tab) -> bool {
    let bare = |s: &str| squash(s).trim_end_matches('✔').to_string();
    options.iter().any(|o| o.n <= tab.options.len())
        && options.iter().all(|o| match tab.options.get(o.n.wrapping_sub(1)) {
            Some(known) => o.checked.is_some() == tab.multi && squash(&format!("{}{}", o.label, o.description)).starts_with(&bare(&known.label)),
            None => o.n == tab.options.len() + 1,
        })
}

/// The question on screen is `tab`'s: its words, or at least all its letters (a sign may be drawn as another one).
fn asks(on_screen: &str, tab: &Tab) -> bool {
    let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    same_question(on_screen, &tab.question) || (letters(on_screen).chars().count() >= 8 && letters(on_screen) == letters(&tab.question))
}

/// Whether `question`, as a screen shows it, is one of `asked`.
pub fn one_of_them(question: &str, asked: &[Tab]) -> bool {
    asked.iter().any(|t| asks(question, t))
}

/// A long question of which only the end shows, its tabs out of sight with its start: found by that end and its
/// options, when they are of one tab only.
fn end_of(lines: &[&str], asked: &[Tab]) -> Option<Screen> {
    let last = lines.iter().rposition(|l| option(l).is_some())?;
    let first = (0..=last).rev().take_while(|i| option(lines[*i]).is_some() || indent(lines[*i]) >= UNDER).filter(|i| option(lines[*i]).is_some()).last()?;
    let rows = rows(lines, first).filter(|r| r.scrolled)?;
    let mut over: Vec<&str> = lines[..first].iter().rev().take_while(|l| l.starts_with("  │")).map(|l| ungutter(l)).collect();
    over.reverse();
    let end = squash(&over.concat());
    let mut its = asked.iter().filter(|t| end.chars().count() >= 12 && squash(&t.question).ends_with(&end) && fits(&rows.options, t));
    let tab = its.next().filter(|_| its.next().is_none())?;
    Some(Screen {
        kind: "ask".into(),
        fresh: true,
        scrolled: true,
        has_submit: asked.len() > 1 || rows.submits,
        question: tab.question.clone(),
        options: rows.options,
        on_button: rows.on_button,
        ..Default::default()
    })
}

/// The dialog in which a session asks `asked` (the questions of its open `AskUserQuestion` call), as `screen` shows it:
/// which of them, and where it stands. None: the screen shows something else, or a look the tower doesn't know.
pub fn asked_on(screen: &str, asked: &[Tab]) -> Option<Screen> {
    let mut s = match parse_screen(screen) {
        // (The look before: by how many tabs it has.)
        Some(s) if !s.fresh && matches!(s.kind.as_str(), "ask" | "review") => return (s.tabs.len().max(1) == asked.len()).then_some(s),
        Some(s) if s.fresh => s,
        _ => {
            let own = own_side(screen);
            let lines: Vec<&str> = own.lines().map(|l| l.trim_end()).collect();
            return read(&lines).is_none().then(|| end_of(&lines, asked)).flatten().map(|s| ticked(s, asked));
        }
    };
    if s.tabs.len() != asked.len() || !s.tabs.iter().zip(asked).all(|((shown, _), t)| titled(shown, &t.title)) {
        return None;
    }
    if s.kind == "review" {
        return (s.review.len() == asked.len()).then_some(s);
    }
    s.question = asked.iter().find(|t| asks(&s.question, t) && fits(&s.options, t))?.question.clone();
    Some(ticked(s, asked))
}

/// The tick behind an option chosen before stands after its label, and that may run on into its next line.
fn ticked(mut s: Screen, asked: &[Tab]) -> Screen {
    if let Some(t) = asked.iter().find(|t| same_question(&s.question, &t.question)).filter(|t| !t.multi) {
        for o in &mut s.options {
            let words = squash(&format!("{}{}", o.label, o.description));
            o.picked |= t.options.get(o.n.wrapping_sub(1)).is_some_and(|known| words.strip_prefix(&squash(&known.label)).is_some_and(|rest| rest.starts_with('✔')));
        }
    }
    s
}

/// The screen can't be matched to what a session asks: its dialog all the same, with every question, to be answered there.
pub fn unmatched(asked: &[Tab]) -> Screen {
    Screen { kind: "ask".into(), fresh: true, scrolled: true, cut: true, has_submit: asked.len() > 1 || asked.iter().any(|t| t.multi), ..Default::default() }
}

/// All that stands in an option's row, its further lines too.
pub(super) fn words(o: &ScreenOpt) -> String {
    format!("{} {}", o.label, o.description).trim().to_string()
}

/// Nothing is typed in the row for words of one's own. (Any other words there may be the user's.)
pub(super) fn empty(o: &ScreenOpt) -> bool {
    squash(&words(o)) == squash(OWN)
}

#[cfg(test)]
pub(crate) mod tests;
