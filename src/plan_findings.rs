//! What becomes of a finding on a live plan (`crate::plans`): the rules,
//! without the daemon.
//!
//! - **Folded, not filed** (`read_line`): a line of a session's Handoff
//!   block that repeats a finding of the plan, or only points at one, goes
//!   to that finding (its words are kept there). In doubt it is filed: one
//!   finding too many costs less than one lost. `tower plan finding` is
//!   always filed: a session wrote it on purpose.
//! - **A planner takes them** (`waits`): a live plan with findings and no
//!   planner gets one, unless its space is muted, paused or closed, its
//!   account is near its limit, or the last planner failed a while ago.
//! - **Told once** (`summary`): what no planner took waits, and goes to the
//!   tower as one summary with the user's next request. A muted space's only
//!   with a request made in that space.
//! - **Urgent, at once** (`urgent`): harm to production, data being lost,
//!   a secret out, money going wrong.

use crate::missions::State;
use crate::plans::{Finding, Plan};

/// A line that opens with a finding's id lists that finding when it was
/// filed this shortly before: the same turn wrote both.
const SAME_TURN_MS: u64 = 30 * 60_000;
/// Such a line, at most: a longer one says more than which finding it is.
const POINTER_CHARS: usize = 240;
/// A planner isn't started on an account that has used this much (percent).
pub const NEAR_LIMIT: f64 = 90.0;
/// How long a plan waits for its next planner after one, two, … that failed.
const WAITS_MS: [u64; 3] = [3_600_000, 6 * 3_600_000, 24 * 3_600_000];
/// The findings a summary lists, at most: the rest is a number.
const LISTED: usize = 12;

// ---- 1: folded, not filed ----

/// What a line of a Handoff block is, beside what its plan has already.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// It says something new: a finding of its own.
    File(String),
    /// It repeats the finding `id`, or only points at it. `adds`: it has
    /// words that one doesn't.
    Fold { id: String, text: String, adds: bool },
}

/// "none", "none new", "nothing else": a line that says there is nothing.
pub fn says_none(v: &str) -> bool {
    let v = v.trim().trim_end_matches('.').to_lowercase();
    let mut w = v.split_whitespace();
    match (w.next(), w.next(), w.next()) {
        (None, ..) => true,
        (Some("none" | "nothing" | "n/a" | "-"), None, _) => true,
        (Some("none" | "nothing"), Some("new" | "else" | "more" | "further" | "yet"), None) => true,
        _ => false,
    }
}

/// A finding a session's Handoff lists for `p`, read beside those `p` has.
pub fn read_line(p: &Plan, text: &str, now: u64) -> Vec<Part> {
    match text.trim().strip_prefix("Uncertain:") {
        Some(doubts) => read_doubts(p, doubts),
        None => read_pointer(p, text.trim(), now).unwrap_or_else(|| vec![Part::File(text.trim().to_string())]),
    }
}

/// What a session is uncertain of, each doubt on its own: one an open
/// finding of the plan has in the same words is that one. The rest is filed.
fn read_doubts(p: &Plan, doubts: &str) -> Vec<Part> {
    let (mut out, mut left) = (vec![], vec![]);
    for d in doubts.split("; ").map(str::trim).filter(|d| !says_none(d)) {
        let same = p.findings.iter().rev().filter(|f| f.revision.is_none()).find(|f| f.text.strip_prefix("Uncertain:").is_some_and(|had| had.split("; ").any(|h| same_doubt(d, h))));
        match same {
            Some(f) => out.push(Part::Fold { id: f.id.clone(), text: d.to_string(), adds: false }),
            None => left.push(d),
        }
    }
    if !left.is_empty() {
        out.push(Part::File(format!("Uncertain: {}", left.join("; "))));
    }
    out
}

/// Two doubts in the same words, in their order. What the one had in
/// brackets may be left out of the other, never said differently.
fn same_doubt(new: &str, had: &str) -> bool {
    let words = |t: &str| -> Vec<String> { tokens(t).into_iter().filter(|w| !matches!(w.as_str(), "a" | "an" | "the" | "whether" | "that")).collect() };
    let (n, h) = (words(new), words(had));
    !n.is_empty() && (n == h || (!new.contains('(') && n == words(&without_brackets(had))))
}

fn without_brackets(t: &str) -> String {
    let mut depth = 0usize;
    t.chars()
        .filter(|c| match c {
            '(' => {
                depth += 1;
                false
            }
            ')' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

/// A line that opens with a finding's id (`f12, the queue drops …`): the
/// session lists what it filed. None: it says more than that.
fn read_pointer(p: &Plan, text: &str, now: u64) -> Option<Vec<Part>> {
    let said = sentences(text);
    let first = said.first()?.as_str();
    let id = tokens(first).first().filter(|w| is_ref(w, 'f'))?.clone();
    let about = p.findings.iter().find(|f| f.id == id)?;
    if first.chars().count() > POINTER_CHARS {
        return None;
    }
    // Everything it names is in the plan (a finding, a question), with its words.
    let mut named: Vec<(String, String)> = vec![];
    for w in tokens(first).into_iter().filter(|w| is_ref(w, 'f') || is_ref(w, 'q')) {
        let words = match p.findings.iter().find(|f| f.id == w) {
            Some(f) => f.text.clone(),
            None => p.questions.iter().find(|q| q.id == w).map(|q| format!("{} {} {}", q.text, q.why, q.answer))?,
        };
        if !named.iter().any(|(n, _)| *n == w) {
            named.push((w, words));
        }
    }
    let has: Vec<String> = named.iter().flat_map(|(_, t)| tokens(t)).map(stem).collect();
    // How two of them stand to each other is known when one names the other already.
    let linked = named.iter().any(|(n, _)| named.iter().any(|(m, t)| m != n && tokens(t).contains(n)));
    let covered = |s: &str| {
        tokens(s).into_iter().filter(|w| !is_ref(w, 'f') && !is_ref(w, 'q') && !SMALL.contains(&w.as_str())).all(|w| {
            let stands = RELATES.contains(&w.as_str());
            if stands && named.len() > 1 { linked } else { has.contains(&stem(w)) }
        })
    };
    let first_covered = covered(first);
    // One it says is wrong, settled or worse than was filed is news.
    let same_turn = about.revision.is_none() && now.saturating_sub(about.at_ms) <= SAME_TURN_MS;
    let turned = tokens(first).iter().any(|w| TURNS.contains(&w.as_str())) || (urgent(first).is_some() && urgent(&about.text).is_none());
    if turned || !(first_covered || same_turn) {
        return None;
    }
    let (rest_old, rest_new): (Vec<&String>, Vec<&String>) = said[1..].iter().partition(|s| covered(s));
    let mut kept = vec![first];
    kept.extend(rest_old.into_iter().map(String::as_str));
    let mut out = vec![Part::Fold { id: about.id.clone(), text: kept.join(" "), adds: !first_covered }];
    if !rest_new.is_empty() {
        out.push(Part::File(format!("About {}: {}", about.id, rest_new.into_iter().map(String::as_str).collect::<Vec<_>>().join(" "))));
    }
    Some(out)
}

/// Words that say nothing by themselves (never a "not", a "no", an "only").
const SMALL: &[&str] = &["a", "an", "the", "is", "are", "was", "were", "be", "been", "it", "its", "this", "that", "these", "those", "of", "in", "on", "at", "to", "for", "and", "or", "as", "by", "with", "from"];
/// How one finding stands to another.
const RELATES: &[&str] = &["replaces", "replaced", "overrides", "overridden", "supersedes", "superseded", "old", "earlier", "same"];
/// A line about a finding with one of these changes what it says.
const TURNS: &[&str] = &[
    "wrong", "not", "no", "never", "longer", "false", "incorrect", "mistaken", "withdrawn", "instead", "correction", "corrected", "corrects", "fixed", "solved", "resolved", "settled", "done", "but", "worse", "cannot", "can't", "isn't", "doesn't", "didn't", "wasn't",
    "aren't",
];

fn is_ref(w: &str, kind: char) -> bool {
    w.strip_prefix(kind).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn stem(w: String) -> String {
    if w.len() > 3 && !w.ends_with("ss") { w.strip_suffix('s').map(String::from).unwrap_or(w) } else { w }
}

/// Its words, lower-cased: a path or a number (`s5`, `4.6`, `a/b.rs`) is one.
fn tokens(t: &str) -> Vec<String> {
    t.replace('’', "'")
        .to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\'' | '%' | '€' | '$')))
        .map(|w| w.trim_matches(['.', '-', '/', '\'']).to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Its sentences: an end mark, then a space (`4.6` and `a.rs` have none).
fn sentences(t: &str) -> Vec<String> {
    let mut out = vec![];
    let mut at = String::new();
    let mut ended = false;
    for c in t.chars() {
        if c == '\n' || (ended && c.is_whitespace()) {
            out.push(std::mem::take(&mut at));
            ended = false;
            continue;
        }
        ended = matches!(c, '.' | '!' | '?' | ';');
        at.push(c);
    }
    out.push(at);
    out.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

// ---- urgent, at once ----

/// What must be named, and what must be happening to it in the same
/// sentence. The words alone are everyday ones in a finding ("production"
/// was in 70 % of one plan's).
type Harm = (&'static str, &'static [&'static str], &'static [&'static str]);
const HARMS: [Harm; 4] = [
    (
        "production is in trouble",
        &["production", "prod", "live customers"],
        &["down", "outage", "broken", "breaks", "crashes", "crashed", "crashing", "fails", "failed", "failing", "unreachable", "offline", "exposed", "corrupt", "corrupts", "corrupted", "wrong data"],
    ),
    (
        "data is lost",
        &["data", "database", "databases", "table", "tables", "row", "rows", "record", "records", "backup", "backups", "file", "files", "bucket", "buckets", "upload", "uploads", "analysis", "analyses", "copy", "copies", "history", "mail", "mails"],
        &[
            "delete", "deletes", "deleted", "deleting", "overwrite", "overwrites", "overwriting", "overwritten", "written over", "truncates", "truncated", "wipes", "wiped", "wiping", "purges", "purged", "destroys", "destroyed", "is lost", "are lost", "be lost", "gets lost", "was lost",
            "were lost", "loses", "irreversible", "irreversibly",
        ],
    ),
    (
        "a secret is out",
        &["secret", "secrets", "password", "passwords", "token", "tokens", "api key", "api keys", "access key", "access keys", "private key", "private keys", "credentials"],
        &["leak", "leaks", "leaked", "leaking", "exposed", "public", "committed", "printed", "logged", "in the log", "in the logs", "plain text", "visible", "readable by"],
    ),
    (
        "money goes wrong",
        &["charged", "charges", "charging", "billed", "billing", "bill", "bills", "invoice", "invoices", "payment", "payments", "refund", "refunds", "credits", "spend", "spends", "spending", "spent", "cost", "costs"],
        &["twice", "double", "wrong", "wrongly", "by mistake", "unexpected", "unexpectedly", "keeps running", "runs up", "over budget", "over the budget", "over the limit", "without asking", "not refunded"],
    ),
];

/// Why a finding can't wait for the user's next visit: production is in
/// trouble, data is lost, a secret is out, money goes wrong. Said to be so,
/// not asked, ruled out or supposed.
pub fn urgent(text: &str) -> Option<&'static str> {
    let calm = ["no", "not", "never", "none", "nothing", "neither", "without", "whether", "if", "0", "isn't", "aren't", "doesn't", "don't", "won't"];
    text.split(['\n', ':']).flat_map(sentences).find_map(|s| {
        let ws = tokens(&s);
        // Where the words of `ph` begin, the first place that counts.
        let at = |ph: &str| -> Vec<usize> {
            let p: Vec<&str> = ph.split(' ').collect();
            (0..ws.len()).filter(|&i| ws[i..].len() >= p.len() && p.iter().zip(&ws[i..]).all(|(a, b)| a == b)).collect()
        };
        HARMS.iter().find_map(|(why, what, how)| {
            let named = what.iter().any(|w| !at(w).is_empty());
            // ("a deleted record" is one that was deleted before: no harm done now.)
            let of_a_thing = |i: usize| i > 0 && matches!(ws[i - 1].as_str(), "a" | "an" | "the") && (ws[i].ends_with("ed") || ws[i].ends_with("en"));
            let harmed = || how.iter().flat_map(|h| at(h)).any(|i| !of_a_thing(i) && !ws[i.saturating_sub(4)..i].iter().any(|w| calm.contains(&w.as_str())));
            (named && harmed()).then_some(*why)
        })
    })
}

// ---- 4: a planner takes them ----

/// What says whether a live plan may have a planner started now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// Where its space stands (None: the tower doesn't have it).
    pub space: Option<State>,
    /// A close of it is under way.
    pub closing: bool,
    pub muted: bool,
    /// The account its planner would run on (None: no accounts are known).
    pub account: Option<String>,
    /// How much that one has used, in percent, of its fullest window.
    pub used: f64,
    /// It has no usage left.
    pub out: bool,
}

/// How a plan's planners went since one took its findings in.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Tries {
    /// Planners started since then.
    pub n: u32,
    /// When the last one was started.
    pub at_ms: u64,
    /// Why it couldn't.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Tries {
    pub fn is_none(&self) -> bool {
        self.n == 0
    }

    /// When the next one may be started.
    pub fn next_ms(&self) -> u64 {
        match self.n {
            0 => 0,
            n => self.at_ms + WAITS_MS[(n as usize - 1).min(WAITS_MS.len() - 1)],
        }
    }
}

/// Why no planner is started for `p` now (None: one may be).
pub fn waits(p: &Plan, f: &Facts, now: u64) -> Option<String> {
    match f.space {
        _ if f.closing => return Some("its space is being closed".into()),
        None | Some(State::Closed) => return Some("its space is closed".into()),
        Some(State::Quiet) => return Some("its space is quiet: no session works there".into()),
        Some(State::Open | State::Ready) => {}
    }
    if p.paused_ms.is_some() {
        return Some("the user paused it".into());
    }
    if f.muted {
        return Some("its space is muted".into());
    }
    if let Some(a) = &f.account
        && (f.out || f.used >= NEAR_LIMIT)
    {
        return Some(if f.out { format!("the {a} account has no usage left") } else { format!("the {a} account is near its limit ({:.0}% used)", f.used) });
    }
    if now < p.tries.next_ms() {
        let why = if p.tries.why.is_empty() { "it ended without taking them in".to_string() } else { p.tries.why.clone() };
        return Some(format!("its last planner didn't manage ({why}), the next one is tried later"));
    }
    None
}

// ---- 2 and 3: told once ----

/// What the tower is told at once of an urgent finding. A muted space's is
/// for the tower alone: like its cards, the user isn't told.
pub fn urgent_note(p: &Plan, f: &Finding, why: &str, muted: bool) -> String {
    let say = if muted {
        "Its space is muted: say nothing to the user, they find it when they open the space. If work under way there makes it worse, tell its session to hold that step. Change nothing yourself: production, data, secrets and money are the user's."
    } else {
        "Tell the user now, in a sentence. If work under way makes it worse, tell its session to hold that step. Change nothing yourself: production, data, secrets and money are the user's."
    };
    format!("[plan-finding] {} {} {}: urgent, {why}, and no planner can take it now. {say}", p.id, f.id, serde_json::to_string(f).unwrap_or_default())
}

/// The findings of `p` the user hasn't been told of, and no planner has:
/// those filed since the tower collects them (`from_ms`).
pub fn untold(p: &Plan, from_ms: u64) -> Vec<&Finding> {
    p.open_findings().filter(|f| f.at_ms >= from_ms && f.told_ms.is_none() && f.planner_ms.is_none()).collect()
}

/// One plan's findings that wait for the user, for the tower to tell with
/// its answer to what they just asked. `why`: why no planner took them.
pub fn summary(p: &Plan, waiting: &[&Finding], why: &str, tower: &str) -> String {
    let weight = |f: &Finding| match f.kind.as_str() {
        _ if urgent(&f.text).is_some() => 0,
        "assumption-wrong" => 1,
        "check-cant-run" | "split-pr" => 2,
        "scope" => 3,
        _ if f.text.starts_with("Uncertain:") => 5,
        _ => 4,
    };
    let mut list: Vec<&&Finding> = waiting.iter().collect();
    list.sort_by_key(|f| (weight(f), std::cmp::Reverse(f.at_ms)));
    let lines: Vec<String> = list.iter().take(LISTED).map(|f| format!("{} ({}): {}", f.id, f.kind, crate::launch::clip_words(&crate::plans::one_line(&f.text), 220))).collect();
    let more = waiting.len().saturating_sub(LISTED);
    let more = if more > 0 { format!(" And {more} more: `{tower} plan show {}`.", p.id) } else { String::new() };
    let of = p.launched.as_deref().map(|s| format!(" of {s}")).unwrap_or_default();
    let n = waiting.len();
    format!(
        "[plan-findings] The plan{of} ({}) has {n} finding{} the user wasn't told of; no planner took {} ({why}). {}.{more} After your answer, tell them once, in two or three sentences: how many, and what matters most. Not one by one.",
        p.id,
        if n == 1 { "" } else { "s" },
        if n == 1 { "it" } else { "them" },
        lines.join("; ").trim_end_matches('.')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plans::Question;

    const NOW: u64 = 1_800_000_000_000;

    /// A plan with these findings, each filed a minute after the one before, the last just now.
    fn plan(findings: &[(&str, &str)]) -> Plan {
        let n = findings.len() as u64;
        let of = |(i, (kind, text)): (usize, &(&str, &str))| Finding { id: format!("f{}", i + 1), at_ms: NOW - (n - i as u64 - 1) * 60_000, kind: kind.to_string(), text: text.to_string(), ..Default::default() };
        Plan { id: "p1".into(), launched: Some("recipe-search".into()), findings: findings.iter().enumerate().map(of).collect(), ..Default::default() }
    }

    fn file(t: &str) -> Vec<Part> {
        vec![Part::File(t.into())]
    }

    fn fold(id: &str, t: &str, adds: bool) -> Part {
        Part::Fold { id: id.into(), text: t.into(), adds }
    }

    #[test]
    fn a_doubt_said_again_is_the_same_finding_and_a_new_one_beside_it_is_filed() {
        let p = plan(&[("risk", "Uncertain: Whether the search index is built now; the importer against the real shop (never run)")]);
        let read = |t: &str| read_line(&p, t, NOW);
        assert_eq!(read("Uncertain: whether the search index is built now."), [fold("f1", "whether the search index is built now.", false)]);
        assert_eq!(read("Uncertain: The importer against the real shop"), [fold("f1", "The importer against the real shop", false)], "what was in brackets may be left out");
        assert_eq!(
            read("Uncertain: Whether the search index is built now; how many recipes have no photo."),
            [fold("f1", "Whether the search index is built now", false), Part::File("Uncertain: how many recipes have no photo.".into())]
        );
        // Another doubt in nearly the same words is its own.
        for t in ["Uncertain: Whether the search index is not built now", "Uncertain: the importer against the real shop (never run on Sundays)", "Uncertain: the importer", "Uncertain: the search index now"] {
            assert_eq!(read(t), file(t));
        }
        // One the plan took in, uncertain again: news.
        let mut taken = p.clone();
        taken.findings[0].revision = Some(2);
        assert_eq!(read_line(&taken, "Uncertain: Whether the search index is built now", NOW), file("Uncertain: Whether the search index is built now"));
    }

    #[test]
    fn a_line_that_lists_a_finding_just_filed_goes_to_it() {
        let p = plan(&[
            ("other", "s2: both kitchens go on the list, the user's decision."),
            ("other", "Replaces f1 and the commands in s2 p1. The script takes one kitchen by default and publishes the version."),
        ]);
        let read = |t: &str| read_line(&p, t, NOW);
        assert_eq!(read("f2 replaces f1, and the earlier commands of s2 p1."), [fold("f2", "f2 replaces f1, and the earlier commands of s2 p1.", false)]);
        assert_eq!(read("f2, the version goes out without a warning."), [fold("f2", "f2, the version goes out without a warning.", true)], "its words are kept, and said to be more");
        // A second sentence that says something else is filed, with what it is about.
        assert_eq!(
            read("f2 replaces the commands in s2 p1. The sample menu has no prices."),
            [fold("f2", "f2 replaces the commands in s2 p1.", false), Part::File("About f2: The sample menu has no prices.".into())]
        );
        // A finding the plan took in long ago, overridden by a question that names it: the plan knows.
        let mut q = p.clone();
        (q.findings[0].revision, q.findings[0].at_ms) = (Some(3), 1);
        assert_eq!(read_line(&q, "f1 (both kitchens) is overridden by q4.", NOW), file("f1 (both kitchens) is overridden by q4."), "the plan has no q4");
        q.questions = vec![Question { id: "q4".into(), text: "The session reports (f1) both: which?".into(), answer: "Only the first".into(), ..Default::default() }];
        assert_eq!(read_line(&q, "f1 (both kitchens) is overridden by q4.", NOW), [fold("f1", "f1 (both kitchens) is overridden by q4.", false)]);
    }

    #[test]
    fn in_doubt_a_line_is_filed() {
        let p = plan(&[("risk", "The importer drops recipes with no photo."), ("other", "The list is sorted by name.")]);
        for t in [
            // What it says of the finding is news.
            "f1 is wrong: they are kept.",
            "f1 is fixed in the second PR.",
            "f1 is not true of the shop's own.",
            "f1: the production import fails since then.",
            // It names something the plan doesn't have, or doesn't open with the finding.
            "f9 replaces f1.",
            "Replaces f1: the importer keeps them now.",
            "The importer also drops recipes with no photo in the app (see f1).",
            "Correction to f1: only two recipes are dropped.",
        ] {
            assert_eq!(read_line(&p, t, NOW), file(t));
        }
        // One filed long before is no list of this turn's: only what it covers folds.
        let later = NOW + SAME_TURN_MS + 1;
        assert_eq!(read_line(&p, "f2, and the shop's own come first.", later), file("f2, and the shop's own come first."));
        assert_eq!(read_line(&p, "f2, the list is sorted by name.", later), [fold("f2", "f2, the list is sorted by name.", false)]);
    }

    #[test]
    fn a_line_that_says_none_is_none() {
        for t in ["none", "None new.", "nothing", "nothing new", "Nothing else.", "n/a", "-", ""] {
            assert!(says_none(t), "{t}");
        }
        for t in ["none of the tests ran", "nothing new, but the import is slow", "no photo in 12 recipes"] {
            assert!(!says_none(t), "{t}");
        }
        assert_eq!(read_line(&plan(&[]), "Uncertain: none new", NOW), []);
    }

    #[test]
    fn harm_to_production_data_secrets_or_money_is_urgent_and_the_words_alone_are_not() {
        for (t, why) in [
            ("The recipe page is broken in production since noon.", "production is in trouble"),
            ("Production fails for every second import.", "production is in trouble"),
            ("The first file is lost as soon as a second one is saved: both use one name.", "data is lost"),
            ("The nightly job deletes the uploads after 7 days.", "data is lost"),
            ("The index and its files are overwritten when the run starts.", "data is lost"),
            ("The shop's token is printed in the build log.", "a secret is out"),
            ("Two customers were charged twice for one order.", "money goes wrong"),
            ("The payment was not refunded.", "money goes wrong"),
        ] {
            assert_eq!(urgent(t), Some(why), "{t}");
        }
        for t in [
            "In production no kitchen shares its shopping list yet.",
            "Uncertain: whether production deletes the uploads.",
            "The files are not overwritten when the run starts.",
            "The printer still prints the card of a deleted recipe.",
            "One pass costs 12% more time.",
            "The track has a lost stretch between two keyframes.",
            "The test users sign in with a random password.",
            "The page reads the table twice.",
            "No data is lost.",
        ] {
            assert_eq!(urgent(t), None, "{t}");
        }
    }

    fn open() -> Facts {
        Facts { space: Some(State::Open), account: Some("work".into()), used: 40.0, ..Default::default() }
    }

    #[test]
    fn a_planner_is_started_unless_the_space_or_the_account_says_no() {
        let p = plan(&[("risk", "The importer drops recipes with no photo.")]);
        let why = |f: Facts| waits(&p, &f, NOW);
        assert_eq!(why(open()), None);
        assert_eq!(why(Facts { space: Some(State::Ready), ..open() }), None);
        assert_eq!(why(Facts { account: None, used: 0.0, ..open() }), None, "no accounts known: the usual one");
        assert_eq!(why(Facts { muted: true, ..open() }).as_deref(), Some("its space is muted"));
        assert_eq!(why(Facts { space: Some(State::Closed), ..open() }).as_deref(), Some("its space is closed"));
        assert_eq!(why(Facts { space: None, ..open() }).as_deref(), Some("its space is closed"));
        assert_eq!(why(Facts { closing: true, ..open() }).as_deref(), Some("its space is being closed"));
        assert!(why(Facts { space: Some(State::Quiet), ..open() }).unwrap().starts_with("its space is quiet"));
        assert_eq!(why(Facts { used: 89.9, ..open() }), None);
        assert_eq!(why(Facts { used: 90.0, ..open() }).as_deref(), Some("the work account is near its limit (90% used)"));
        assert_eq!(why(Facts { out: true, ..open() }).as_deref(), Some("the work account has no usage left"));
        let paused = Plan { paused_ms: Some(1), ..p.clone() };
        assert_eq!(waits(&paused, &open(), NOW).as_deref(), Some("the user paused it"));
    }

    #[test]
    fn a_planner_that_failed_is_tried_again_ever_later() {
        let mut p = plan(&[("risk", "The importer drops recipes with no photo.")]);
        for (n, hours) in [(1, 1), (2, 6), (3, 24), (9, 24)] {
            p.tries = Tries { n, at_ms: NOW, why: "it didn't start".into() };
            let then = NOW + hours * 3_600_000;
            assert!(waits(&p, &open(), then - 1).unwrap().contains("(it didn't start)"), "{n}");
            assert_eq!(waits(&p, &open(), then), None, "{n}");
        }
    }

    #[test]
    fn a_plans_findings_are_one_summary_with_what_matters_first() {
        let mut p = plan(&[("other", "An old one."), ("risk", "Uncertain: the size of the index."), ("other", "The list is sorted by name."), ("assumption-wrong", "Recipes do have a language."), ("risk", "The nightly job deletes the uploads.")]);
        p.findings[0].at_ms = 5;
        p.findings[2].told_ms = Some(NOW);
        let list = untold(&p, 10);
        assert_eq!(list.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["f2", "f4", "f5"], "not one from before, nor one told");
        let s = summary(&p, &list, "its space is muted", "tower");
        assert!(s.starts_with("[plan-findings] The plan of recipe-search (p1) has 3 findings the user wasn't told of; no planner took them (its space is muted). f5 (risk): The nightly job deletes the uploads.; f4 ("), "{s}");
        assert!(s.find("f4 (").unwrap() < s.find("f2 (").unwrap() && !s.contains("more:") && s.contains("tell them once"), "{s}");
        // Many: the first dozen, and how many more.
        let many: Vec<(&str, String)> = (0..30).map(|i| ("other", format!("Thing number {i}"))).collect();
        let many = plan(&many.iter().map(|(k, t)| (*k, t.as_str())).collect::<Vec<_>>());
        let s = summary(&many, &untold(&many, 0), "its space is muted", "tower");
        assert!(s.contains("has 30 findings") && s.contains("And 18 more: `tower plan show p1`.") && s.matches("Thing number").count() == 12, "{s}");
        // With its planner, or in a revision: not the user's to hear.
        p.findings[1].planner_ms = Some(NOW);
        p.findings[3].revision = Some(1);
        assert_eq!(untold(&p, 10).len(), 1);
        // On one line, with the rest where it says it is.
        p.findings[4].text = "Two\nlines".into();
        p.findings[4].also = vec![crate::plans::Also { at_ms: 1, session: "t5".into(), text: "f5, and a third".into() }];
        assert!(summary(&p, &untold(&p, 10), "", "tower").contains("f5 (risk): Two lines"));
        let shown = crate::plans::said(&p.view());
        assert!(shown.contains("Findings no revision took in, newest first (4):\n    f5 (risk): Two lines\n      said again by t5: f5, and a third\n    f3 (other)"), "{shown}");
    }

    /// What these rules make of the findings a plan really had, from copies
    /// of the store (never from the repo: they are the user's):
    /// `HERDER_TOWER_REPLAY_PLANS=<plans.json> HERDER_TOWER_REPLAY_HISTORY=<history.jsonl>
    /// HERDER_TOWER_REPLAY_FROM=p7:f40 cargo test --release replay_a_plans_findings -- --ignored --nocapture`.
    /// Starts nothing. With its space muted, heard, and heard with no planner to be had.
    #[test]
    #[ignore = "reads copies of the user's own store"]
    fn replay_a_plans_findings() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let from = var("HERDER_TOWER_REPLAY_FROM");
        let (id, first) = from.split_once(":f").expect("p7:f40");
        let first: usize = first.parse().unwrap();
        let book: crate::plans::Book = serde_json::from_str(&std::fs::read_to_string(var("HERDER_TOWER_REPLAY_PLANS")).unwrap()).unwrap();
        let all = book.get(id).cloned().unwrap();
        let space = all.launched.clone().unwrap_or_default();
        let clock = |ms: u64| {
            let out = std::process::Command::new("date").args(["-r", &(ms / 1000).to_string(), "+%d %b %H:%M:%S"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let start = all.findings[first - 1].at_ms;
        // What the user asked since, and where.
        let asked: Vec<(u64, Option<String>)> = crate::history::load_from(std::path::Path::new(&var("HERDER_TOWER_REPLAY_HISTORY"))).into_iter().filter(|e| e.kind == "request" && e.at >= start).map(|e| (e.at, e.space)).collect();
        println!("{id}, {} findings from f{first} on, {} to {}; the user asked {} things since", all.findings.len() + 1 - first, clock(start), clock(all.findings.last().unwrap().at_ms), asked.len());
        for (muted, out, how) in [(true, false, "muted"), (false, false, "heard, a planner can run"), (false, true, "heard, its account has no usage left")] {
            println!("\n==== its space {how}");
            let mut p = all.clone();
            p.findings.truncate(first - 1);
            // (As they stood then: taken in only by a revision made before.)
            let made: Vec<(u32, u64)> = all.revisions.iter().map(|r| (r.n, r.at_ms)).collect();
            for f in &mut p.findings {
                f.revision = f.revision.filter(|n| made.iter().any(|(m, at)| m == n && *at < start));
            }
            let facts = Facts { space: Some(State::Open), muted, account: Some("work".into()), used: 0.0, out, ..Default::default() };
            let mut planner = false;
            let (mut filed, mut folded) = (0, 0);
            let mut visits = asked.iter().peekable();
            let tell = |p: &mut Plan, at: u64, by: &Option<String>| {
                let there = by.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&space));
                let ids: Vec<String> = untold(p, start).iter().map(|f| f.id.clone()).collect();
                if ids.is_empty() || (muted && !there) {
                    return;
                }
                println!("{} TOLD ONCE, with a request: {} findings ({})", clock(at), ids.len(), ids.join(", "));
                p.findings.iter_mut().filter(|f| ids.contains(&f.id)).for_each(|f| f.told_ms = Some(at));
            };
            for f in &all.findings[first - 1..] {
                while let Some((at, by)) = visits.next_if(|(at, _)| *at < f.at_ms) {
                    tell(&mut p, *at, by);
                }
                // (A Handoff's findings carry their session; one filed on purpose, by command, didn't.)
                let parts = if f.session.is_empty() { vec![Part::File(f.text.clone())] } else { read_line(&p, &f.text, f.at_ms) };
                for part in parts {
                    match part {
                        Part::Fold { id, adds, text } => {
                            folded += 1;
                            println!("{} {} goes to {id}{}: {text}", clock(f.at_ms), f.id, if adds { ", with its words" } else { "" });
                        }
                        Part::File(text) => {
                            filed += 1;
                            let one = Finding { text: text.clone(), revision: None, ..f.clone() };
                            p.findings.push(one.clone());
                            let short = crate::launch::clip_words(&text, 110);
                            if waits(&p, &facts, f.at_ms).is_none() {
                                println!("{} {} filed, {}: {short}", clock(f.at_ms), f.id, if planner { "to its planner" } else { "a planner is started for it" });
                                planner = true;
                                p.findings.iter_mut().for_each(|x| x.planner_ms = Some(f.at_ms));
                            } else if let Some(why) = urgent(&text) {
                                println!("{} {} filed, URGENT ({why}), a note to the tower at once{}: {short}", clock(f.at_ms), f.id, if muted { ", the user isn't told" } else { "" });
                                if !muted {
                                    p.findings.last_mut().unwrap().told_ms = Some(f.at_ms);
                                }
                            } else {
                                println!("{} {} filed, waits: {short}", clock(f.at_ms), f.id);
                            }
                        }
                    }
                }
            }
            for (at, by) in visits {
                tell(&mut p, *at, by);
            }
            let left = untold(&p, start);
            println!("-- {filed} filed, {folded} folded; {} wait for the user's next request{}", left.len(), if muted { " in that space" } else { "" });
            if !left.is_empty() {
                println!("-- as the tower would get it then:\n{}", summary(&p, &left, &waits(&p, &facts, start).unwrap_or_default(), "tower"));
            }
        }
    }

    #[test]
    fn an_urgent_finding_of_a_muted_space_is_for_the_tower_alone() {
        let p = plan(&[("risk", "The nightly job deletes the uploads.")]);
        let (loud, quiet) = (urgent_note(&p, &p.findings[0], "data is lost", false), urgent_note(&p, &p.findings[0], "data is lost", true));
        assert!(loud.starts_with("[plan-finding] p1 f1 {") && loud.contains("Tell the user now"));
        assert!(quiet.contains("say nothing to the user") && !quiet.contains("Tell the user"));
    }
}
