//! What a card of the user's is about, short enough to read at a glance and
//! never cut off (a merge card's PRs have `crate::describe`).
//!
//! A question's text is the end of a session's message: markdown, often a
//! page of it, and the question itself can run over several lines. The card
//! used to show the first lines of that, cut where the box ended. Now:
//!
//! - **A summary** (`Gist::summary`), one or two plain sentences: what it
//!   is about, what a yes does, and any risk (`make`: one headless call, as
//!   `covered::ask` makes them, in `daemon::gist`). For a question too long
//!   for a headline, the question in one short line too (`Gist::ask`).
//!   Kept with the decision, for the words it was made from (`hash`).
//! - **Until it is there**, or when it can't be made: whole sentences of
//!   the text itself (`opening`), its markdown marks left out.
//! - **The whole text** (`Decision::read`) on request, never cut.
//!
//! For what is written in prose: a question, and what the tower raises
//! (`prose`). And for a shell command a session wants to run
//! (`Decision::run`): it is code, which says little to who reads the card,
//! so the card says what it will do (`crate::command`) and has the command
//! on request. A plan to approve and a file's new text are shown as they
//! are: the user approves exactly those words.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::decisions::{Decision, Kind, TITLE_CHARS};

/// A text this short is its own summary.
pub const SHORT: usize = 280;
/// How long a question's short line is asked to be. One up to `TITLE_CHARS`
/// is taken (the model counts roughly), a longer one isn't.
const ASK: usize = 90;

/// A card's words in short, and of which text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gist {
    /// The question in one short line; empty when its own words are short enough.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ask: String,
    /// One or two plain sentences: what it is about, what a yes does, any risk.
    pub summary: String,
    /// The words it was made from (`hash`).
    pub of: u64,
}

/// Its text is prose the session or the tower wrote for the user to read.
/// The tower's own cards (what a restart closed, the accounts, Herdr, a
/// plan's questions, a Claude Code update's changes) are written short
/// and shown as they are: no model call is made for them.
pub fn prose(d: &Decision) -> bool {
    use crate::decisions::{ACCOUNTS_KEY, HERDR_KEY, PLAN_KEY, REOPEN_KEY};
    matches!(d.kind, Kind::Question | Kind::Choice | Kind::Raised)
        && ![ACCOUNTS_KEY, HERDR_KEY, REOPEN_KEY].contains(&d.key.as_str())
        && !d.key.starts_with(PLAN_KEY)
        && !d.key.starts_with(crate::decisions::CLAUDE_CODE_KEY)
}

/// The fingerprint of what a card asks and says (FNV-1a). Not of Claude
/// Code's countdown, which ticks on a prompt shown as it is.
pub fn hash(d: &Decision) -> u64 {
    crate::describe::hash(&format!("{}\n{}", d.title.trim(), crate::questions::steady(d.read().trim())))
}

/// The gist made of the words the card has now.
pub fn of(d: &Decision) -> Option<&Gist> {
    d.gist.as_ref().filter(|g| g.of == hash(d) && !g.summary.is_empty())
}

/// It has more to say than a glance takes, and nothing short made of it
/// yet. A command always has (its own reader may be at it: `reading`).
pub fn needed(d: &Decision) -> bool {
    if d.run.is_some() {
        return !d.reading && of(d).is_none();
    }
    let long = d.title.trim().chars().count() > TITLE_CHARS || plain(d.read()).chars().count() > SHORT;
    prose(d) && (long || crate::codes::first(&d.title).is_some()) && of(d).is_none()
}

/// What the card says under its question, whole: the summary, else whole
/// sentences of its text. Empty when the text says nothing more, or isn't
/// prose; a command's, until it is read.
pub fn summary(d: &Decision) -> String {
    if d.run.is_some() {
        return of(d).map(|g| g.summary.clone()).unwrap_or_default();
    }
    if !prose(d) {
        return String::new();
    }
    match of(d) {
        Some(g) => g.summary.clone(),
        None => opening(d.read(), &d.title, d.kind == Kind::Question),
    }
}

/// The question as the card's headline: the short line made of it, when its
/// own words are too long for one, or carry a code the line does without
/// (`crate::codes`); a command's always (what it will do).
pub fn ask(d: &Decision) -> Option<String> {
    let line = of(d).map(|g| g.ask.trim()).filter(|a| !a.is_empty() && a.chars().count() <= TITLE_CHARS)?;
    let long = d.run.is_some() || d.title.trim().chars().count() > TITLE_CHARS;
    (long || crate::codes::first(&d.title).is_some() && crate::codes::first(line).is_none()).then(|| line.to_string())
}

/// The text to read whole, on request: empty when the card shows all of it
/// already (a permission's: when `detail` holds all of it). A command's,
/// once the card says what it does instead.
pub fn more(d: &Decision) -> String {
    let text = d.read().trim();
    if d.run.is_some() && of(d).is_some() {
        return text.to_string();
    }
    let all_shown = match prose(d) {
        false => text == d.detail.trim(),
        // The question and the summary, in either order, say every word of it (its marks aside).
        true => {
            let (asked, shown, all) = (words(&d.title), words(&summary(d)), words(text));
            all == shown || all == [asked.clone(), shown.clone()].concat() || all == [shown, asked].concat()
        }
    };
    if all_shown { String::new() } else { text.to_string() }
}

/// The words of a text, without marks or case: the same ones say the same.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whole sentences of `text`, `SHORT` characters at most, its markdown
/// marks left out: its last ones for a question (`end`: a message asks at
/// its end), else its first. The card's own question isn't said twice.
pub fn opening(text: &str, title: &str, end: bool) -> String {
    let same = |a: &str, b: &str| crate::decisions::normalise(a) == crate::decisions::normalise(b);
    let all: Vec<String> = sentences(text).into_iter().filter(|s| !same(s, title)).collect();
    let mut took: Vec<&str> = vec![];
    let mut n = 0;
    let mut left: Box<dyn Iterator<Item = &String>> = if end { Box::new(all.iter().rev()) } else { Box::new(all.iter()) };
    for s in &mut left {
        let len = s.chars().count() + usize::from(n > 0);
        if n + len > SHORT {
            break;
        }
        n += len;
        took.push(s);
    }
    if end {
        took.reverse();
    }
    // One sentence longer than all of it: its words up to there.
    match (took.is_empty(), if end { all.last() } else { all.first() }) {
        (true, Some(long)) => cut_at_word(long, SHORT),
        _ => took.join(" "),
    }
}

/// A markdown text in plain words on one line.
fn plain(text: &str) -> String {
    sentences(text).join(" ")
}

/// The sentences of a markdown text, in plain words: its headings, tables
/// and code blocks left out (they are read in the whole text), a wrapped
/// line joined to its sentence, a list item one of its own.
pub fn sentences(text: &str) -> Vec<String> {
    let mut blocks: Vec<String> = vec![];
    let (mut code, mut joins) = (false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            code = !code;
            joins = false;
            continue;
        }
        if code || t.is_empty() || t.starts_with('#') || t.starts_with('|') || (t.len() >= 3 && t.chars().all(|c| c == '-' || c == '*' || c == '_')) {
            joins = false;
            continue;
        }
        let item = crate::describe::listed(t);
        let words = crate::describe::plain(t);
        if words.is_empty() {
            continue;
        }
        match blocks.last_mut() {
            Some(b) if joins && !item => {
                b.push(' ');
                b.push_str(&words);
            }
            _ => blocks.push(words),
        }
        joins = true;
    }
    blocks.iter().flat_map(|b| split(b)).collect()
}

/// A paragraph's sentences: it ends at `.`, `!` or `?` before a space and a
/// new sentence's first letter ("v2.1", "notes.md" and "e.g. this" go on).
fn split(p: &str) -> Vec<String> {
    let mut out = vec![];
    let mut start = 0;
    let chars: Vec<(usize, char)> = p.char_indices().collect();
    for (k, (i, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?') || chars.get(k + 1).is_none_or(|(_, n)| *n != ' ') {
            continue;
        }
        let next = chars.get(k + 2).map(|(_, n)| *n);
        if next.is_some_and(|n| n.is_lowercase()) {
            continue;
        }
        out.push(p[start..i + c.len_utf8()].trim().to_string());
        start = i + c.len_utf8();
    }
    out.push(p[start..].trim().to_string());
    out.retain(|s| !s.is_empty());
    out
}

/// The first `n` characters, ending at a word.
pub fn cut_at_word(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let head: String = s.chars().take(n.saturating_sub(1)).collect();
    let end = head.rfind(' ').filter(|i| *i > head.len() / 2).unwrap_or(head.len());
    format!("{}…", head[..end].trim_end_matches([',', ';', ':', ' ', '(', '-']))
}

/// The last `n` characters of a message, from where a line or a sentence
/// starts (`…` in front): never from the middle of a word.
pub fn end_of(s: &str, n: usize) -> String {
    let s = s.trim();
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    let at = s.char_indices().nth(count - n).map_or(0, |(i, _)| i);
    let tail = &s[at..];
    // A line's start in its first half, else a sentence's, else a word's.
    let near = tail.len() / 2;
    let from = tail
        .find('\n')
        .map(|i| i + 1)
        .filter(|i| *i < near)
        .or_else(|| tail.find(". ").map(|i| i + 2).filter(|i| *i < near))
        .or_else(|| tail.find(' ').map(|i| i + 1))
        .unwrap_or(0);
    format!("…\n{}", tail[from..].trim_start())
}

/// The card's words in short, by the tower's model. Err: it couldn't be
/// asked, or said nothing usable.
pub fn make(d: &Decision) -> Result<Gist> {
    let of = hash(d);
    if let Some(r) = &d.run {
        let says = crate::command::parse(&crate::covered::ask(&crate::command::question(&r.command, r.whole, &r.dir, "", &Default::default()).1)?)?;
        return Ok(Gist { ask: says.ask, summary: says.summary, of });
    }
    let (ask, summary) = parse(&crate::covered::ask(&prompt(d))?)?;
    Ok(Gist { ask, summary, of })
}

/// What the model is asked.
fn prompt(d: &Decision) -> String {
    format!(
        "A coding agent's session asks the person it works for to decide something. They see a card, and read it at a glance; they are not \
         reading the code. Write the card's words, plain and short, in the language of the question:\n\
         - \"ask\": the question in one line, {ASK} characters at most, ending with a question mark. It names exactly what they would \
         approve or choose, nothing wider. When it asks several things that don't all fit, it says what they are about \
         (\"Two choices for the checkout: the gift note, and who gets the price fix?\").\n\
         - \"summary\": one or two short sentences, 40 words at most: what it is about, and what happens if they say yes. Say it when it \
         touches production, data, money, secrets or somebody else's work, when it can't be undone, or when something isn't checked yet. \
         Don't repeat the question, don't recommend an answer.\n\
         No markdown, no lists, no file paths or commit ids. They don't know the letters and numbers the session gives its own points \
         and steps (\"(b)\", \"S2-04\", \"f412\"): say in words what each stands for, and leave the code out. PR numbers and ticket ids \
         may stay. Use only the facts given; never make one up.\n\n\
         <question>{}</question>\n<message>{}</message>\n\n\
         Answer with JSON only, no other words: {{\"ask\": \"…\", \"summary\": \"…\"}}",
        d.title.trim(),
        end_of(d.read(), 6000),
    )
}

/// The question's short line (empty when it isn't short after all) and the summary of the model's answer.
fn parse(out: &str) -> Result<(String, String)> {
    let v = crate::ticket::parse_reply(out)?;
    let line = |k: &str| v[k].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    let (ask, summary) = (line("ask"), line("summary"));
    if summary.is_empty() {
        bail!("the answer has no \"summary\"");
    }
    let ask = if ask.chars().count() <= TITLE_CHARS { ask } else { String::new() };
    Ok((ask, cut_at_sentence(&summary, 320)))
}

/// A summary that ran on ends at its last whole sentence, else at a word.
pub fn cut_at_sentence(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out = String::new();
    for x in split(s) {
        if out.chars().count() + x.chars().count() + 1 > n {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&x);
    }
    if out.is_empty() { cut_at_word(s, n) } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: &str = "The release is ready. Dev has three changes that production\ndoesn't have yet:\n\n- **#407:** the new `cache`, behind a switch.\n- **#406:** adds four empty columns.\n\n| Step | Who |\n|---|---|\n| 1 | nobody |\n\n```\nnpm run check -- v2.1\n```\n\nMerging it deploys production at once, so the merge is yours.\n\nMay I open the release PR from dev into main now? It would carry one database migration, and I would leave the merge to you.";

    fn ask_card(title: &str, full: &str) -> Decision {
        let mut d = Decision { kind: Kind::Question, key: "ask:x".into(), title: title.into(), ..Default::default() };
        d.set_detail(full, true);
        d
    }

    #[test]
    fn the_words_of_a_markdown_message_are_whole_plain_sentences() {
        let s = sentences(MESSAGE);
        assert_eq!(s[1], "Dev has three changes that production doesn't have yet:", "a wrapped line goes on");
        assert_eq!(s[2], "#407: the new cache, behind a switch.");
        assert!(s.iter().all(|x| !x.contains(['|', '`', '*'])), "no table, code or marks: {s:?}");
        assert_eq!(split("It is v2.1 now, e.g. the notes.md file. Is it? Yes!"), ["It is v2.1 now, e.g. the notes.md file.", "Is it?", "Yes!"]);
    }

    #[test]
    fn until_the_summary_is_made_a_question_shows_its_messages_last_whole_sentences() {
        let d = ask_card("May I open the release PR from dev into main now?", MESSAGE);
        let s = summary(&d);
        assert!(s.ends_with("I would leave the merge to you.") && !s.contains('…'), "{s}");
        assert!(s.contains("Merging it deploys production at once"), "{s}");
        assert!(!s.contains("May I open the release PR"), "the question is the card's headline already: {s}");
        assert!(s.chars().count() <= SHORT);
        assert_eq!(more(&d), MESSAGE, "the whole message on request");
        // What the tower raises says it first.
        let r = Decision { kind: Kind::Raised, title: "Two ways".into(), detail: "The first matters most. ".to_string() + &"More words follow here. ".repeat(20), ..Default::default() };
        assert!(summary(&r).starts_with("The first matters most. More words") && summary(&r).ends_with("here."), "{}", summary(&r));
        // One sentence longer than that: cut at a word, and said so.
        let long = opening(&"word ".repeat(100), "", true);
        assert!(long.ends_with("word…") && long.chars().count() <= SHORT, "{long}");
    }

    /// A command is code: never shown as if it were words, and always told in some.
    #[test]
    fn a_command_is_told_in_words_and_shown_on_request() {
        let run = |command: &str| Some(crate::decisions::Run { command: command.into(), ..Default::default() });
        let mut d = Decision { kind: Kind::Permission, title: "Run make?".into(), detail: "$ make".into(), run: run("make"), ..Default::default() };
        assert_eq!((summary(&d).as_str(), ask(&d), needed(&d)), ("", None, true), "until it is read: as it is");
        d.reading = true;
        assert!(!needed(&d), "its session's prompt has it read already");
        d.gist = Some(Gist { ask: "Build the app?".into(), summary: "Builds it in its folder.".into(), of: hash(&d) });
        assert_eq!((summary(&d).as_str(), ask(&d).as_deref(), more(&d).as_str(), needed(&d)), ("Builds it in its folder.", Some("Build the app?"), "$ make", false));
        // Another command: those words are no longer its own.
        d.set_detail("$ make clean", false);
        assert_eq!((summary(&d).as_str(), ask(&d)), ("", None));
        // Claude Code's countdown ticks: the same prompt, not told again each second.
        let at = |time: &str| Decision { detail: format!("│ make\n⚠ Claude Code will automatically block this request in {time}, to avoid holding up an unattended session"), ..d.clone() };
        assert_eq!(hash(&at("2:00")), hash(&at("1:41")));
        // A plan is what the user approves, word for word.
        let plan = Decision { run: None, reading: false, title: "Approve the plan?".into(), ..d };
        assert_eq!((summary(&plan).as_str(), needed(&plan)), ("", false));
    }

    #[test]
    fn a_short_text_is_shown_whole_with_nothing_more_to_open() {
        let d = ask_card("Ship it?", "The **flag** is in. The eval isn't done yet.");
        assert_eq!((summary(&d).as_str(), more(&d).as_str(), needed(&d)), ("The flag is in. The eval isn't done yet.", "", false));
        assert_eq!(summary(&ask_card("Ship it?", "Ship it?")), "", "nothing but the question");
        // Nothing is left to read: the message was the question, with or without the words around it.
        assert_eq!(more(&ask_card("Ship it?", "Ship it?")), "");
        assert_eq!(more(&ask_card("Ship it?", "The **flag** is in.\n\nShip it?")), "");
        assert_eq!(more(&ask_card("Ship it?", "Ship it? The flag is in.")), "");
        // A table the summary leaves out is something to read.
        assert!(more(&ask_card("Ship it?", "The flag is in.\n\n| a | b |\n|---|---|\n| 1 | 2 |")).contains("| 1 | 2 |"));
    }

    #[test]
    fn a_summary_counts_for_the_words_it_was_made_from() {
        let mut d = ask_card(&format!("May I open the release PR now, {}?", "carrying this and that ".repeat(6).trim()), MESSAGE);
        assert!(needed(&d));
        d.gist = Some(Gist { ask: "Open the release PR now?".into(), summary: "It carries one migration.".into(), of: hash(&d) });
        assert!(!needed(&d));
        assert_eq!((ask(&d).as_deref(), summary(&d).as_str()), (Some("Open the release PR now?"), "It carries one migration."));
        // The session says something else: it is read again.
        d.set_detail("Something else. ".repeat(40).as_str(), true);
        assert!(needed(&d) && ask(&d).is_none() && summary(&d).starts_with("Something else."));
        // A question short enough keeps its own words.
        let mut s = ask_card("Open it now?", MESSAGE);
        s.gist = Some(Gist { ask: "Other words?".into(), summary: "x".into(), of: hash(&s) });
        assert_eq!(ask(&s), None);
    }

    #[test]
    fn a_command_to_approve_is_never_retold() {
        let mut d = Decision { kind: Kind::Permission, title: "Run a script?".into(), ..Default::default() };
        d.set_detail(&"rm -rf build && npm run deploy -- --prod\n".repeat(30), false);
        assert!(!prose(&d) && !needed(&d));
        assert_eq!(summary(&d), "");
        assert!(d.detail.ends_with('…') && more(&d).ends_with("--prod"), "all of it can be read");
        // The tower's own cards are short as they are written.
        assert!(!prose(&Decision { kind: Kind::Choice, key: "reopen".into(), ..Default::default() }));
        assert!(!prose(&Decision { kind: Kind::Choice, key: "plan:p1:q2".into(), ..Default::default() }));
    }

    #[test]
    fn the_models_words_are_kept_short_and_whole() {
        let out = r#"{"type":"result","result":"{\"ask\": \"Open the release PR?\", \"summary\": \"It carries one\\n migration.  Merging deploys.\"}"}"#;
        assert_eq!(parse(out).unwrap(), ("Open the release PR?".into(), "It carries one migration. Merging deploys.".into()));
        assert!(parse(r#"{"ask": "x?"}"#).is_err());
        let (ask, s) = parse(&format!(r#"{{"ask": "{}", "summary": "{}"}}"#, "long ".repeat(40), "One whole sentence here. ".repeat(20))).unwrap();
        assert_eq!(ask, "", "not a short line: the question's own words stay");
        assert!(s.ends_with("here.") && s.chars().count() <= 320, "{s}");
        let p = prompt(&ask_card("Open it?", MESSAGE));
        assert!(p.contains("<question>Open it?</question>") && p.contains("leave the merge to you.</message>"));
    }

    /// "Wait for the f412 fix and then run it once?" was a card's headline:
    /// short enough to stand by itself, and it said nothing.
    #[test]
    fn a_short_title_with_a_code_gets_a_headline_in_words() {
        let mut d = ask_card("S2-04 for everyone (b), or members only (d)?", "Either works.");
        assert!(needed(&d), "short, but nobody knows what S2-04 is");
        d.gist = Some(Gist { ask: "Offer the gift note to everyone, or to members only?".into(), summary: "The checkout's gift note.".into(), of: hash(&d) });
        assert_eq!(ask(&d).as_deref(), Some("Offer the gift note to everyone, or to members only?"));
        assert!(!needed(&d));
        let v = d.view(false);
        assert_eq!((v["title"].as_str(), v["title_full"].as_str()), (Some("Offer the gift note to everyone, or to members only?"), Some("S2-04 for everyone (b), or members only (d)?")));
        assert!(v["detail"].as_str().unwrap().starts_with("S2-04 for everyone"), "its own words are still there: {v}");
        // A line that has the code as well is no better than the title.
        d.gist = Some(Gist { ask: "S2-04: everyone or members only?".into(), summary: "The checkout's gift note.".into(), of: hash(&d) });
        assert_eq!(ask(&d), None);
        // Short and plain: its own words, and no model call.
        assert!(!needed(&ask_card("Offer the gift note to everyone?", "Either works.")));
    }

    #[test]
    fn a_long_messages_end_starts_at_a_line_or_a_sentence() {
        let t = format!("{}\nThe last part. It asks?", "First words of it. ".repeat(50));
        assert_eq!(end_of(&t, 30), "…\nThe last part. It asks?");
        assert!(end_of(&"abcdef ghi. Jkl mno ".repeat(20), 100).starts_with("…\nJkl mno"));
        assert_eq!(end_of(" short ", 100), "short");
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// One real call (`cargo test live_gist -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn live_gist() {
        let title = "May the backend session open the release PR from dev into main now, carrying #407 (the cache switch, off until each step is approved) plus two analytics changes with one database migration, leaving the merge to you?";
        let message = "The release is ready to go. Dev has three changes that production doesn't have yet:\n\n- **#407:** the new cache, behind a switch. It stays off until you approve each step.\n- **#405 and #406:** two analytics changes by Robin, on dev since this morning.\n- **One database migration, from #406:** it adds four empty columns to the `subscriptions` table and changes no existing data.\n\nMerging the release PR deploys production at once, so the merge is yours. After that deploy, I'll ask you about the first cache step.\n\nMay I open the release PR from dev into main now? It would contain #407 and also Robin's #405 and #406 with one database migration, and I would leave the merge to you.";
        let mut d = Decision { kind: Kind::Question, key: "ask:x".into(), title: title.into(), ..Default::default() };
        d.set_detail(message, true);
        let started = std::time::Instant::now();
        let g = make(&d).unwrap();
        eprintln!("{} ms\nask ({}): {}\nsummary ({}): {}", started.elapsed().as_millis(), g.ask.chars().count(), g.ask, g.summary.chars().count(), g.summary);
        assert!(!g.summary.is_empty() && g.ask.ends_with('?'));
    }

    /// One real call on words full of a session's own codes.
    #[test]
    #[ignore]
    fn live_gist_without_codes() {
        let mut d = Decision { kind: Kind::Question, key: "ask:x".into(), title: "S2-04 as (b) or (d); f412 first, or with S2-05?".into(), ..Default::default() };
        let message = "S2-03 is merged. Two things are open before I go on:\n\n- **S2-04, the gift note at checkout:** (b) offers it to everyone; (d) only to signed-in members.\n- **f412:** prices over 1,000 lose their last digit in the order mail. I can fix it first, or together with S2-05, the new order mail.\n\nS2-04 as (b) or (d)? And f412 first, or with S2-05?";
        d.set_detail(message, true);
        let g = make(&d).unwrap();
        eprintln!("ask: {}\nsummary: {}", g.ask, g.summary);
        assert_eq!((crate::codes::first(&g.ask), crate::codes::first(&g.summary)), (None, None));
    }
}
