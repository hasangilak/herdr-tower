//! Whether the tower could take a release (dev into prod) to prod by itself,
//! or it stays the user's, and why, in a sentence they can judge.
//!
//! **This only answers.** Nothing here opens, merges, reverts or switches
//! anything, and nothing that does asks it yet: every release is the user's
//! on its merge card. `tower releases would <pr>` says the answer.
//!
//! Everything comes from GitHub and the tower's record as they are at that
//! moment (`daemon::own_release` reads them), never from who asks or what a
//! session says of its release. What can't be read counts against it.
//!
//! Always the user's, however well the rest stands (`yours`):
//!
//! - a database migration; deleting or changing customers' data; anything
//!   about personal data or the law; downtime; secrets; a new or higher
//!   cost; a break for others;
//! - somebody else's work, or any change the tower didn't follow;
//! - no known way back;
//! - a change customers notice without a flag, and one whose flag is on on
//!   prod: switching it on for them is the user's word.
//!
//! What no word or file name shows (downtime, a cost, what customers notice)
//! the release's own reviewer says, a line for each (`SHEET`). A line that is
//! missing is no "none".

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::into_dev::{self, Ruling};
use crate::prs::Pr;
use crate::prscore::Check;
use crate::to_prod::{self, BACK, FOLLOWED, GoesOut, NO_PR, OTHERS, Out};

/// `[to_prod]` in config.toml: how the tower reads prod, by repo. It switches nothing on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// By `owner/name`.
    pub repos: BTreeMap<String, Reads>,
}

/// `[to_prod.repos."owner/name"]`: a command each, run by `sh`. Empty: it can't be read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reads {
    /// Prints how many errors prod had in the last hour, a number and nothing else.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub errors: String,
    /// Prints `on` or `off`: how the flag `$FLAG` stands for customers on prod.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub flags: String,
}

impl Settings {
    pub fn of(&self, repo: &str) -> Reads {
        self.repos.iter().find(|(k, _)| k.eq_ignore_ascii_case(repo)).map(|(_, r)| r.clone()).unwrap_or_default()
    }
}

/// How dev is.
#[derive(Debug, Clone, PartialEq)]
pub enum Health {
    /// Its own checks passed at the release's commit, and none fails.
    Works,
    /// What fails there.
    Broken(String),
    /// No check of its own at that commit was seen.
    Unknown,
}

/// What can be read of prod itself. None: it can't, and that counts against
/// the release. Another source of errors or flags is another one of these.
pub trait Prod {
    /// How many errors it had in the last hour.
    fn errors(&self) -> Option<u64>;
    /// Whether the flag is on there for customers.
    fn flag(&self, name: &str) -> Option<bool>;
}

/// Everything `answer` looks at.
pub struct Facts<'a> {
    /// The release PR as GitHub has it now, with the record's review and rulings.
    pub pr: &'a Pr,
    /// What goes out with it, read now. Err: why it can't be told.
    pub out: std::result::Result<GoesOut, String>,
    /// The PRs of the tower's record.
    pub all: &'a [Pr],
    /// How GitHub shows that a merge like this one gets to prod. Err: why it doesn't.
    pub ships: std::result::Result<String, String>,
    /// Dev's latest deploy has the release's head. None: that can't be seen.
    pub on_dev: Option<bool>,
    pub dev: Health,
    /// The user's word to wait with deploys, when one covers something of it.
    pub wait: Option<String>,
    pub prod: &'a dyn Prod,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Answer {
    /// Why it stays the user's, the weightiest first. Empty: it doesn't.
    pub yours: Vec<String>,
    /// What comes by itself and isn't there yet.
    pub waits: Vec<String>,
}

impl Answer {
    pub fn goes(&self) -> bool {
        self.yours.is_empty() && self.waits.is_empty()
    }

    /// "It stays yours, because …": one reason, the weightiest.
    pub fn words(&self) -> String {
        match (self.yours.first(), self.waits.first()) {
            (Some(why), _) => format!("It stays yours, because {}.", why.trim_end_matches('.')),
            (None, Some(what)) => format!("It would go by itself once {what}."),
            (None, None) => "It would go by itself.".into(),
        }
    }

    /// The other reasons, a line each.
    pub fn more(&self) -> Vec<String> {
        let rest = |list: &[String], from: usize| list.iter().skip(from).cloned().collect::<Vec<_>>();
        [rest(&self.yours, 1), rest(&self.waits, usize::from(self.yours.is_empty())).into_iter().map(|w| format!("not yet: {w}")).collect()].concat()
    }
}

/// The ruling of the release's reviewer with a line for each of `ASKED` and for each change.
pub const SHEET: &str = "release";

/// What it says of the whole release: the item, and as a card asks it. Its
/// line begins with "none", or it is the user's.
const ASKED: [(&str, &str); 5] = [("data", "deletes or changes customers' data"), ("privacy", "changes what happens to personal data, or anything legal"), ("downtime", "causes downtime"), ("cost", "costs more than before"), ("breaks", "breaks anything others use")];

/// What it says of undoing it: its line begins with "revert".
const WAY_BACK: &str = "way back";

/// What a change's line says when customers don't see it.
const UNNOTICED: &str = "nobody notices it";

/// What the release's reviewer has yet to say of it: each item, with what its line begins with.
pub fn unsaid(pr: &Pr, o: &GoesOut) -> Vec<(String, String)> {
    let all = ASKED.iter().map(|(item, _)| (item.to_string(), "none".to_string()));
    let back = (WAY_BACK.to_string(), "revert".to_string());
    let each = o.changes.iter().filter(|c| c.whose == FOLLOWED).map(|c| (format!("#{}", c.number), format!("{UNNOTICED}, or: flag <name>")));
    all.chain([back]).chain(each).filter(|(item, _)| line(pr, item).is_none()).collect()
}

/// How its reviewer says that; empty: all is said.
pub fn how(pr: &Pr, o: &GoesOut) -> String {
    let left = unsaid(pr, o);
    if left.is_empty() {
        return String::new();
    }
    let lines = left.iter().map(|(item, starts)| format!("{item}: {starts}, <why, from the diff>")).collect::<Vec<_>>().join(" | ");
    format!("tower review release {} \"{lines}\" (what it does do, say in plain words instead: that makes it the user's)", pr.key())
}

/// Reads lines of its reviewer ("cost: none, it only sorts the list | #12: …")
/// onto those said at this head already.
pub fn read_sheet(pr: &Pr, text: &str, by: &str, now: u64) -> Result<Ruling> {
    let key = pr.key();
    if !pr.open() || !crate::releases::ReleasePr::is_release(&pr.head, &pr.base) {
        bail!("{key} is no open release PR (from a dev branch into a prod one)");
    }
    let out = pr.goes_out.as_ref().filter(|o| o.sha == pr.head_sha && !o.sha.is_empty() && o.unread.is_empty());
    let Some(out) = out else { bail!("the tower hasn't read yet what goes out with {key} at its latest commit: ask again in two minutes") };
    // Every item there is, said already or not.
    let mut items: Vec<String> = unsaid(&Pr { rulings: vec![], ..pr.clone() }, out).into_iter().map(|(i, _)| i).collect();
    let (lines, missing) = into_dev::split_lines(&items.iter().map(String::as_str).collect::<Vec<_>>(), text);
    if lines.is_empty() {
        bail!("no line in that. Still to say: {}", how(&Pr { rulings: vec![], ..pr.clone() }, out));
    }
    for l in &lines {
        if l.why.split_whitespace().count() < 4 || l.why.contains("<why") {
            bail!("the line on \u{201c}{}\u{201d} doesn't say why, from the diff", l.item);
        }
        if let Some(w) = into_dev::doubt(&l.why) {
            bail!("the line on \u{201c}{}\u{201d} says {w:?}: say what you found, or what it does in plain words, and the user decides", l.item);
        }
    }
    items.retain(|i| missing.contains(i));
    let before = into_dev::ruling(pr, SHEET).map(|r| r.lines.clone()).unwrap_or_default();
    let lines: Vec<_> = before.into_iter().filter(|l| items.contains(&l.item)).chain(lines).collect();
    let reason = lines.iter().map(|l| format!("{}: {}", l.item, l.why)).collect::<Vec<_>>().join("; ");
    Ok(Ruling { kind: SHEET.into(), reason, lines, by: by.into(), sha: pr.head_sha.clone(), at_ms: now, ..Default::default() })
}

pub fn answer(f: &Facts) -> Answer {
    Answer { yours: yours(f), waits: waits(f) }
}

fn yours(f: &Facts) -> Vec<String> {
    let pr = f.pr;
    let mut out: Vec<String> = vec![];
    // What the user said.
    out.extend(pr.held.as_ref().map(|h| h.line()));
    out.extend(f.wait.clone());
    // What goes out.
    match &f.out {
        Err(why) => out.push(format!("what goes out with it couldn't be read ({why})")),
        Ok(o) if !o.unread.is_empty() => out.push(format!("what goes out with it couldn't be read ({})", o.unread)),
        Ok(o) if o.changes.is_empty() => out.push("nothing goes out with it".into()),
        Ok(o) => {
            out.extend(risks(pr, o));
            out.extend(sheet(pr));
            out.extend(not_followed(o));
            out.extend(o.changes.iter().filter(|c| c.whose == FOLLOWED).filter_map(|c| noticed(f, c)));
            out.extend(o.changes.iter().filter(|c| c.whose == FOLLOWED).filter_map(|c| not_in_place(f.all, pr, c)));
        }
    }
    // The way there and back.
    if let Err(why) = &f.ships {
        out.push(format!("how this repo gets to prod isn't clear: {why}"));
    }
    if f.prod.errors().is_none() {
        out.push("the tower can't read prod's errors, so it wouldn't notice when the release breaks something".into());
    }
    // The release PR itself.
    if !pr.open() || pr.draft || !crate::releases::ReleasePr::is_release(&pr.head, &pr.base) {
        out.push("it isn't an open release PR that is ready to merge".into());
    }
    if pr.head_sha.is_empty() || pr.score.as_ref().is_none_or(|s| s.sha != pr.head_sha) {
        out.push("nobody has looked at what its latest commit changes".into());
    }
    out.extend(to_prod::unreviewed(pr).map(|why| format!("the release itself has no agreed review: {why}")));
    match pr.checks.state.as_str() {
        "passing" | "pending" => {}
        "failing" => out.push(format!("its checks fail: {}", pr.checks.failing.join(", "))),
        _ => out.push("no checks ran on it".into()),
    }
    if let Some(h) = pr.had.as_ref().filter(|h| h.sha == pr.head_sha && !h.gone.is_empty()) {
        out.push(format!("a check it had is gone: {}", h.gone.join(", ")));
    }
    if pr.mergeable == "conflicting" {
        out.push(format!("it conflicts with {}", pr.base));
    }
    // (Never got around: not with admin rights, nor by approving it itself.)
    if matches!(pr.merge_state.as_str(), "blocked" | "behind") {
        out.push("GitHub wants an approval or a step from you first".into());
    }
    if f.on_dev.is_none() {
        out.push("the tower can't see whether dev runs this very commit".into());
    }
    if f.dev == Health::Unknown {
        out.push("the tower saw no check of dev's own at this commit".into());
    }
    out
}

/// What of it needs the user's word: of the release's own diff and of each
/// change, the weightiest first.
fn risks(pr: &Pr, o: &GoesOut) -> Vec<String> {
    let its = |c: &Out| c.yours.iter().map(|p| (p.clone(), name(c))).collect::<Vec<_>>();
    let mut all: Vec<_> = o.changes.iter().flat_map(its).collect();
    // The release's diff is all of theirs together: only what none of them says.
    let more: Vec<_> = to_prod::risks(pr).into_iter().filter(|p| !all.iter().any(|(q, _)| q.kind == p.kind)).map(|p| (p, "the release".to_string())).collect();
    all.extend(more);
    let weight = |kind: &str| ["migration", "data", "secrets", "money", "breaking"].iter().position(|k| crate::prscore::kind_words(k) == kind).unwrap_or(9);
    all.sort_by_key(|(p, _)| weight(&p.kind));
    all.into_iter().map(|(p, whose)| format!("{whose} needs your word: {}", p.whole())).collect()
}

/// What the release's reviewer says of the whole of it.
fn sheet(pr: &Pr) -> Vec<String> {
    let line = |item: &str| line(pr, item);
    let mut out: Vec<String> = ASKED.iter().filter_map(|(item, _)| line(item).filter(|w| !begins(w, "none")).map(|w| format!("its reviewer says of {item}: {w}"))).collect();
    let unsaid: Vec<&str> = ASKED.iter().filter(|(item, _)| line(item).is_none()).map(|(_, q)| *q).collect();
    if let Some((last, first)) = unsaid.split_last() {
        let list = if first.is_empty() { last.to_string() } else { format!("{} or {last}", first.join(", ")) };
        out.push(format!("nobody has said whether it {list}"));
    }
    match line(WAY_BACK) {
        Some(w) if begins(&w, "revert") => {}
        Some(w) => out.push(format!("reverting it isn't enough to undo it: {w}")),
        None => out.push("nobody has said whether reverting it undoes it".into()),
    }
    out
}

/// The line of the release's reviewer on `item`, at its head.
fn line(pr: &Pr, item: &str) -> Option<String> {
    let r = into_dev::ruling(pr, SHEET)?;
    let l = r.lines.iter().find(|l| l.item.trim().eq_ignore_ascii_case(item))?;
    Some(l.why.trim().to_string()).filter(|w| !w.is_empty())
}

/// `text` begins with the word `word`.
fn begins(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).next().is_some_and(|w| w.eq_ignore_ascii_case(word))
}

/// Somebody else's work, and what no session here followed.
fn not_followed(o: &GoesOut) -> Vec<String> {
    let ids = |list: &[&Out]| list.iter().map(|c| c.id()).collect::<Vec<_>>().join(", ");
    let mut out = vec![];
    let others: Vec<&Out> = o.changes.iter().filter(|c| c.whose == OTHERS).collect();
    if !others.is_empty() {
        let mut who: Vec<&str> = others.iter().map(|c| c.author.as_str()).filter(|a| !a.is_empty()).collect();
        who.sort();
        who.dedup();
        let who = if who.is_empty() { "somebody else".into() } else { who.join(" and ") };
        out.push(format!("work of {who} goes out with it that the tower didn't follow: {}", ids(&others)));
    }
    let of = |whose: &str| o.changes.iter().filter(|c| c.whose == whose).collect::<Vec<_>>();
    for (whose, what) in [(NO_PR, "no PR explains"), (BACK, "prod was merged back into dev, and nobody followed that")] {
        if let list @ [_, ..] = of(whose).as_slice() {
            out.push(format!("{what}: {}", ids(list)));
        }
    }
    let known = [FOLLOWED, OTHERS, NO_PR, BACK];
    let rest: Vec<&Out> = o.changes.iter().filter(|c| !known.contains(&c.whose.as_str())).collect();
    if !rest.is_empty() {
        out.push(format!("no session here followed {}", ids(&rest)));
    }
    out
}

/// "#12 “Faster search”".
fn name(c: &Out) -> String {
    c.named(false)
}

/// Why `c` isn't something the tower may show customers: what they notice
/// needs a flag that is off for them, and that was tested both ways.
fn noticed(f: &Facts, c: &Out) -> Option<String> {
    let name = name(c);
    let Some(said) = line(f.pr, &format!("#{}", c.number)) else { return Some(format!("nobody has said whether customers notice {name}")) };
    if said.to_lowercase().starts_with(UNNOTICED) {
        return None;
    }
    let Some(flag) = flag_of(&said) else { return Some(format!("customers notice {name}, and it has no flag: {said}")) };
    if !f.all.iter().any(|p| p.repo == f.pr.repo && p.number == c.number && both_tested(p, flag)) {
        return Some(format!("{name} is behind the flag {flag}, and no check shows it both off and on"));
    }
    match f.prod.flag(flag) {
        Some(false) => None,
        Some(true) => Some(format!("customers would see {name} at once: its flag {flag} is on on prod")),
        None => Some(format!("{name} is behind the flag {flag}, and the tower can't read whether that is off on prod")),
    }
}

/// The flag that "flag new_cart: the new cart" names.
fn flag_of(said: &str) -> Option<&str> {
    if !begins(said, "flag") {
        return None;
    }
    let rest = said[4..].trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '`' | '"' | '\''));
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))).unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches('.')).filter(|f| !f.is_empty())
}

/// Both states of `flag` were tested: passed checks of the PR, with
/// evidence, that name it and say off, and on.
fn both_tested(pr: &Pr, flag: &str) -> bool {
    let flag = flag.to_lowercase();
    let words = |c: &Check| format!("{} {}", c.what, c.how).to_lowercase();
    let of_it: Vec<String> = pr.validation.iter().flat_map(|v| &v.checks).filter(|c| c.passed() && !c.proof.trim().is_empty()).map(words).filter(|t| t.contains(&flag)).collect();
    // (The flag's own name aside: "checkout_on" says nothing of a state.)
    let says = |w: &str| of_it.iter().any(|t| t.replace(&flag, " ").split(|c: char| !c.is_alphanumeric()).any(|x| x == w));
    says("off") && says("on")
}

/// What a followed change lacks. Stricter than its card: what was seen on
/// dev counts from the first deploy the tower saw with it, and where it saw
/// none, nothing does.
fn not_in_place(all: &[Pr], release: &Pr, c: &Out) -> Option<String> {
    if !c.missing.is_empty() {
        return Some(format!("{} isn't in place yet: {}", name(c), c.missing.iter().map(|p| p.whole()).collect::<Vec<_>>().join("; ")));
    }
    let its = all.iter().find(|p| p.repo == release.repo && p.number == c.number);
    let Some(p) = its else { return Some(format!("the tower has no record of {}", name(c))) };
    // (`missing` says it too. A look on dev alone is never enough: its reviewer agreed to the very commit that was merged.)
    if let Some(why) = to_prod::unreviewed(p) {
        return Some(format!("{} has no agreed review: {why}", name(c)));
    }
    (!seen_on_dev(p)).then(|| format!("nobody has seen {} on dev since it was deployed there", name(c)))
}

fn seen_on_dev(p: &Pr) -> bool {
    let Some(since) = p.for_prod.as_ref().map(|f| f.dev_ms).filter(|ms| *ms > 0) else { return false };
    let shows = |c: &Check| c.passed() && !c.proof.trim().is_empty() && c.at_ms.is_some_and(|at| at >= since);
    crate::prod_ask::look(p).is_some_and(shows) || p.validation.iter().flat_map(|v| &v.checks).any(|c| c.on_dev() && shows(c))
}

/// What isn't there yet and comes without anybody's word.
fn waits(f: &Facts) -> Vec<String> {
    let mut out = vec![];
    if f.pr.checks.state == "pending" {
        out.push(format!("its checks are through ({})", f.pr.checks.pending.join(", ")));
    }
    if !matches!(f.pr.mergeable.as_str(), "mergeable" | "conflicting") {
        out.push("GitHub says that it merges cleanly".into());
    }
    if f.on_dev == Some(false) {
        out.push("dev runs this very commit".into());
    }
    if let Health::Broken(what) = &f.dev {
        out.push(format!("dev works again ({what})"));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::into_dev::{Held, Line};
    use crate::prod_ask::ForProd;
    use crate::prs::{Checks, Had};
    use crate::prscore::Score;
    use crate::reviews::Brief;
    use crate::to_prod::Point;
    use crate::to_prod::tests::followed;

    /// Prod as a test has it: its errors, and the flags it says something of.
    pub struct Known(pub Option<u64>, pub Vec<(&'static str, bool)>);

    impl Prod for Known {
        fn errors(&self) -> Option<u64> {
            self.0
        }
        fn flag(&self, name: &str) -> Option<bool> {
            self.1.iter().find(|(n, _)| *n == name).map(|(_, on)| *on)
        }
    }

    /// A release with everything in place; each test takes one thing away.
    struct Case {
        pr: Pr,
        out: std::result::Result<GoesOut, String>,
        all: Vec<Pr>,
        ships: std::result::Result<String, String>,
        on_dev: Option<bool>,
        dev: Health,
        wait: Option<String>,
        prod: Known,
    }

    const SAID: &[(&str, &str)] = &[
        ("data", "none, it only reads the orders"),
        ("privacy", "none, it stores and shows nothing personal"),
        ("downtime", "none, both versions run side by side"),
        ("cost", "none, no new service and no more calls"),
        ("breaks", "none, the API answers as before"),
        ("way back", "revert is enough, it writes nothing new"),
        ("#1", "nobody notices it: only a log line"),
        ("#2", "flag new_cart: the new cart"),
    ];

    fn says(lines: &[(&str, &str)]) -> Ruling {
        Ruling { kind: SHEET.into(), sha: "m2".into(), by: "t9".into(), lines: lines.iter().map(|(i, w)| Line { item: i.to_string(), why: w.to_string() }).collect(), ..Default::default() }
    }

    /// SAID, with other words on one item ("": no line on it).
    fn but(item: &str, words: &str) -> Vec<Ruling> {
        vec![says(&SAID.iter().map(|(i, w)| (*i, if *i == item { words } else { *w })).filter(|(_, w)| !w.is_empty()).collect::<Vec<_>>())]
    }

    /// The release PR of the tests, with everything in place.
    pub fn release() -> Pr {
        Pr {
            repo: "o/shop".into(),
            number: 9,
            title: "release".into(),
            head: "dev".into(),
            base: "main".into(),
            head_sha: "m2".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            merge_state: "clean".into(),
            checks: Checks { state: "passing".into(), passed: 2, total: 2, ..Default::default() },
            review: Some(Brief { status: "agreed".into(), sha: "m2".into(), ..Default::default() }),
            score: Some(Score { sha: "m2".into(), ..Default::default() }),
            rulings: vec![says(SAID)],
            ..Default::default()
        }
    }

    /// The two changes in it: followed, reviewed, seen on dev after its deploy; #2 behind a flag tested both ways.
    pub fn changes() -> Vec<Pr> {
        let [one, mut two] = [1, 2].map(|n| {
            let mut p = followed(n, &format!("m{n}"));
            let at = p.validation.as_ref().unwrap().checks[1].at_ms.unwrap();
            p.for_prod = Some(ForProd { dev_ms: at - 1, ..Default::default() });
            p
        });
        two.validation.as_mut().unwrap().checks[1].what = "with new_cart off the page is as before, with new_cart on it shows the new cart".into();
        vec![one, two]
    }

    impl Case {
        fn new() -> Case {
            let change = |n: u64| Out { sha: format!("m{n}"), number: n, title: format!("change {n}"), whose: FOLLOWED.into(), ..Default::default() };
            Case {
                pr: release(),
                out: Ok(GoesOut { sha: "m2".into(), prod: "p0".into(), changes: vec![change(2), change(1)], unread: String::new() }),
                all: changes(),
                ships: Ok("Deploy had #8 on main 6 minutes after its merge".into()),
                on_dev: Some(true),
                dev: Health::Works,
                wait: None,
                prod: Known(Some(3), vec![("new_cart", false)]),
            }
        }

        fn with(f: impl FnOnce(&mut Case)) -> Case {
            let mut c = Case::new();
            f(&mut c);
            c
        }

        fn answer(&self) -> Answer {
            answer(&Facts { pr: &self.pr, out: self.out.clone(), all: &self.all, ships: self.ships.clone(), on_dev: self.on_dev, dev: self.dev.clone(), wait: self.wait.clone(), prod: &self.prod })
        }
    }

    #[test]
    fn with_everything_in_place_it_would_go_by_itself() {
        let a = Case::new().answer();
        assert_eq!(a, Answer::default());
        assert!(a.goes() && a.words() == "It would go by itself." && a.more().is_empty());
    }

    /// Each thing alone keeps it the user's, with its reason, and nothing else is said.
    #[test]
    fn each_thing_alone_keeps_it_the_users_with_its_reason() {
        let out = |c: &mut Case, f: fn(&mut GoesOut)| f(c.out.as_mut().unwrap());
        let flag = |c: &mut Case, kind: &str, from: &str| c.pr.score = Some(Score { sha: "m2".into(), flags: vec![kind.into()], reasons: vec![format!("it has {kind}")], from: [(kind.to_string(), from.to_string())].into(), needs_review: true, ..Default::default() });
        let check = |c: &mut Case, f: fn(&mut Check)| f(&mut c.all[1].validation.as_mut().unwrap().checks[1]);
        let cases: Vec<(Case, &str)> = vec![
            // Their own word.
            (Case::with(|c| c.pr.held = Some(Held { words: "after lunch".into(), by: "mac".into(), ..Default::default() })), "after lunch"),
            (Case::with(|c| c.wait = Some("you said to wait with deploys".into())), "you said to wait with deploys"),
            // What the diff, its plan or a reviewer shows.
            (Case::with(|c| flag(c, "migration", "path")), "the release needs your word: it has migration"),
            (Case::with(|c| flag(c, "secrets", "word")), "it has secrets"),
            (Case::with(|c| flag(c, "money", "word")), "it has money"),
            (Case::with(|c| flag(c, "data", "word")), "it has data"),
            (Case::with(|c| flag(c, "breaking", "word")), "it has breaking"),
            (Case::with(|c| c.pr.score.as_mut().unwrap().escalate = vec!["a new font licence".into()]), "a new font licence"),
            (Case::with(|c| out(c, |o| o.changes[0].yours = vec![Point { kind: "a database migration".into(), what: "a database migration (db/7.sql)".into() }])), "#2 \u{201c}change 2\u{201d} needs your word: a database migration (db/7.sql)"),
            (Case::with(|c| c.pr.score = None), "nobody has looked at what its latest commit changes"),
            (Case::with(|c| c.pr.score.as_mut().unwrap().sha = "older".into()), "nobody has looked at what its latest commit changes"),
            // What only somebody who read it can say.
            (Case::with(|c| c.pr.rulings = but("data", "it deletes the old carts")), "its reviewer says of data: it deletes the old carts"),
            (Case::with(|c| c.pr.rulings = but("privacy", "the order list shows addresses now")), "of privacy: the order list shows addresses"),
            (Case::with(|c| c.pr.rulings = but("privacy", "")), "nobody has said whether it changes what happens to personal data, or anything legal"),
            (Case::with(|c| c.pr.rulings = but("downtime", "the shop is closed for a minute")), "of downtime: the shop is closed"),
            (Case::with(|c| c.pr.rulings = but("cost", "a second server runs from then on")), "of cost: a second server"),
            (Case::with(|c| c.pr.rulings = but("breaks", "the old app can't log in any more")), "of breaks: the old app"),
            (Case::with(|c| c.pr.rulings = but("cost", "")), "nobody has said whether it costs more than before"),
            (Case::with(|c| c.pr.rulings = but("way back", "the orders it wrote have to be changed by hand")), "reverting it isn't enough to undo it: the orders"),
            (Case::with(|c| c.pr.rulings = but("way back", "")), "nobody has said whether reverting it undoes it"),
            // Whose work it is.
            (Case::with(|c| out(c, |o| (o.changes[1].whose, o.changes[1].author) = (OTHERS.into(), "teammate-a".into()))), "work of teammate-a goes out with it that the tower didn't follow: #1"),
            (Case::with(|c| out(c, |o| o.changes[1].whose = to_prod::UNFOLLOWED.into())), "no session here followed #1"),
            (Case::with(|c| out(c, |o| o.changes[1].whose = String::new())), "no session here followed #1"),
            (Case::with(|c| out(c, |o| (o.changes[1].whose, o.changes[1].number) = (NO_PR.into(), 0))), "no PR explains: m1"),
            (Case::with(|c| out(c, |o| (o.changes[1].whose, o.changes[1].number) = (BACK.into(), 0))), "prod was merged back into dev, and nobody followed that: m1"),
            (Case::with(|c| c.out = Err("GitHub didn't answer".into())), "couldn't be read (GitHub didn't answer)"),
            (Case::with(|c| out(c, |o| o.unread = "HTTP 502".into())), "couldn't be read (HTTP 502)"),
            (Case::with(|c| out(c, |o| o.changes.clear())), "nothing goes out with it"),
            // What customers would notice.
            (Case::with(|c| c.pr.rulings = but("#1", "")), "nobody has said whether customers notice #1"),
            (Case::with(|c| c.pr.rulings = but("#1", "customers see a new button")), "customers notice #1 \u{201c}change 1\u{201d}, and it has no flag: customers see a new button"),
            (Case::with(|c| c.pr.rulings = but("#1", "flags aren't needed here")), "and it has no flag"),
            (Case::with(|c| check(c, |k| k.what = "with new_cart on it shows the new cart".into())), "no check shows it both off and on"),
            (Case::with(|c| check(c, |k| k.what = "with new_cart off the page is as before".into())), "no check shows it both off and on"),
            (Case::with(|c| check(c, |k| k.what = "the page works with the switch on and off".into())), "no check shows it both off and on"),
            // (A flag whose name says "on" shows nothing of a state.)
            (
                Case::with(|c| {
                    (c.pr.rulings, c.prod.1) = (but("#2", "flag cart_on: the new cart"), vec![("cart_on", false)]);
                    check(c, |k| k.what = "with cart_on off the page is as before".into());
                }),
                "no check shows it both off and on",
            ),
            // (Another repo's PR of that number was tested.)
            (
                Case::with(|c| {
                    let other = Pr { repo: "o/other".into(), ..c.all[1].clone() };
                    c.all.push(other);
                    check(c, |k| k.what = "the page shows the cart".into());
                }),
                "no check shows it both off and on",
            ),
            (Case::with(|c| c.prod.1 = vec![("new_cart", true)]), "customers would see #2 \u{201c}change 2\u{201d} at once: its flag new_cart is on on prod"),
            (Case::with(|c| c.prod.1.clear()), "can't read whether that is off on prod"),
            // What a change lacks.
            (Case::with(|c| out(c, |o| o.changes[1].missing = vec![Point { kind: to_prod::OPEN.into(), ..Default::default() }])), "#1 \u{201c}change 1\u{201d} isn't in place yet: planned checks aren't done"),
            (Case::with(|c| c.all[0].number = 77), "the tower has no record of #1"),
            (Case::with(|c| c.all[0].repo = "o/other".into()), "the tower has no record of #1"),
            (Case::with(|c| c.all[0].review = None), "#1 \u{201c}change 1\u{201d} has no agreed review: nobody reviewed it"),
            (Case::with(|c| c.all[0].review.as_mut().unwrap().sha = "older".into()), "commits came after"),
            (Case::with(|c| c.all[0].for_prod = None), "nobody has seen #1"),
            (Case::with(|c| c.all[0].for_prod.as_mut().unwrap().dev_ms = 0), "nobody has seen #1"),
            // It was looked at before dev had it.
            (Case::with(|c| c.all[0].for_prod.as_mut().unwrap().dev_ms += 2), "nobody has seen #1"),
            (Case::with(|c| c.all[0].validation.as_mut().unwrap().checks[1].proof = " ".into()), "nobody has seen #1"),
            // A check run elsewhere, whenever that was, is none on dev.
            (
                Case::with(|c| {
                    let checks = &mut c.all[0].validation.as_mut().unwrap().checks;
                    checks[0].at_ms = checks[1].at_ms;
                    checks[1].proof.clear();
                }),
                "nobody has seen #1",
            ),
            // The way there and back, and the watch.
            (Case::with(|c| c.ships = Err("a script somebody runs".into())), "how this repo gets to prod isn't clear: a script somebody runs"),
            (Case::with(|c| c.prod.0 = None), "can't read prod's errors"),
            (Case::with(|c| c.on_dev = None), "can't see whether dev runs this very commit"),
            (Case::with(|c| c.dev = Health::Unknown), "saw no check of dev's own"),
            // The release PR itself.
            (Case::with(|c| c.pr.draft = true), "isn't an open release PR"),
            (Case::with(|c| c.pr.state = "merged".into()), "isn't an open release PR"),
            (Case::with(|c| c.pr.head = "release/cart".into()), "isn't an open release PR"),
            (Case::with(|c| c.pr.base = "dev".into()), "isn't an open release PR"),
            (Case::with(|c| c.pr.review = None), "the release itself has no agreed review: nobody reviewed it"),
            (Case::with(|c| c.pr.review.as_mut().unwrap().sha = "older".into()), "commits came after its reviewer agreed"),
            (Case::with(|c| c.pr.checks = Checks { state: "none".into(), ..Default::default() }), "no checks ran on it"),
            (Case::with(|c| (c.pr.checks.state, c.pr.checks.failing) = ("failing".into(), vec!["e2e".into()])), "its checks fail: e2e"),
            (Case::with(|c| c.pr.had = Some(Had { sha: "m2".into(), gone: vec!["e2e".into()], ..Default::default() })), "a check it had is gone: e2e"),
            (Case::with(|c| c.pr.mergeable = "conflicting".into()), "it conflicts with main"),
            (Case::with(|c| c.pr.merge_state = "blocked".into()), "GitHub wants an approval"),
            (Case::with(|c| c.pr.merge_state = "behind".into()), "GitHub wants an approval"),
        ];
        for (c, why) in &cases {
            let a = c.answer();
            assert!(a.yours.len() == 1 && a.waits.is_empty() && a.yours[0].contains(why), "{why}: {a:?}");
            assert!(!a.goes() && a.words() == format!("It stays yours, because {}.", a.yours[0]), "{}", a.words());
        }
        // Said at another commit, everything is unsaid again: one line for the whole of it, one for the way back, one a change.
        let a = Case::with(|c| c.pr.rulings[0].sha = "older".into()).answer();
        assert_eq!(a.yours[0], "nobody has said whether it deletes or changes customers' data, changes what happens to personal data, or anything legal, causes downtime, costs more than before or breaks anything others use");
        assert_eq!(a.yours.len(), 4, "{a:?}");
    }

    #[test]
    fn what_comes_by_itself_is_waited_for() {
        let cases: Vec<(Case, &str)> = vec![
            (Case::with(|c| (c.pr.checks.state, c.pr.checks.pending) = ("pending".into(), vec!["e2e".into()])), "its checks are through (e2e)"),
            (Case::with(|c| c.pr.mergeable = "unknown".into()), "GitHub says that it merges cleanly"),
            (Case::with(|c| c.pr.mergeable.clear()), "GitHub says that it merges cleanly"),
            (Case::with(|c| c.on_dev = Some(false)), "dev runs this very commit"),
            (Case::with(|c| c.dev = Health::Broken("e2e fails".into())), "dev works again (e2e fails)"),
        ];
        for (c, what) in &cases {
            let a = c.answer();
            assert!(!a.goes() && a.yours.is_empty() && a.waits == [*what], "{what}: {a:?}");
            assert_eq!(a.words(), format!("It would go by itself once {what}."));
        }
    }

    /// One reason first, the weightiest, and the others under it.
    #[test]
    fn one_reason_comes_first() {
        let a = Case::with(|c| {
            (c.on_dev, c.pr.review) = (Some(false), None);
            c.pr.mergeable = "unknown".into();
            let o = c.out.as_mut().unwrap();
            o.changes[0].yours = vec![Point { kind: "secrets or credentials".into(), what: "secrets (deploy.env)".into() }];
            o.changes[1].yours = vec![Point { kind: "a database migration".into(), what: "a migration (db/7.sql)".into() }];
        })
        .answer();
        assert_eq!(a.words(), "It stays yours, because #1 \u{201c}change 1\u{201d} needs your word: a migration (db/7.sql).");
        assert_eq!(a.more(), ["#2 \u{201c}change 2\u{201d} needs your word: secrets (deploy.env)", "the release itself has no agreed review: nobody reviewed it", "not yet: GitHub says that it merges cleanly", "not yet: dev runs this very commit"]);
        let a = Case::with(|c| (c.on_dev, c.pr.mergeable) = (Some(false), String::new())).answer();
        assert_eq!((a.words().as_str(), a.more()), ("It would go by itself once GitHub says that it merges cleanly.", vec!["not yet: dev runs this very commit".to_string()]));
        // The release's own diff shows what a change of it does: said once, of the change.
        let a = Case::with(|c| {
            c.pr.score = Some(Score { sha: "m2".into(), flags: vec!["migration".into()], reasons: vec!["db/7.sql".into()], from: [("migration".to_string(), "path".to_string())].into(), ..Default::default() });
            c.out.as_mut().unwrap().changes[1].yours = vec![Point { kind: "a database migration".into(), what: "a migration (db/7.sql)".into() }];
        })
        .answer();
        assert_eq!(a.yours.len(), 1, "{a:?}");
    }

    #[test]
    fn a_look_on_dev_after_its_deploy_counts_as_seen() {
        let mut p = changes().remove(0);
        p.validation = None;
        assert!(!seen_on_dev(&p));
        let f = p.for_prod.as_mut().unwrap();
        let mut look = Check { status: "passed".into(), proof: "the list shows 3 rows".into(), at_ms: Some(f.dev_ms), ..Default::default() };
        f.look = Some(look.clone());
        assert!(seen_on_dev(&p));
        for f in [(|c: &mut Check| c.at_ms = c.at_ms.map(|a| a - 1)) as fn(&mut Check), |c| c.at_ms = None, |c| c.status = "failed".into(), |c| c.proof.clear()] {
            let was = look.clone();
            f(&mut look);
            p.for_prod.as_mut().unwrap().look = Some(std::mem::replace(&mut look, was));
            assert!(!seen_on_dev(&p));
        }
    }

    #[test]
    fn a_flag_is_named_right_after_the_word() {
        for (said, flag) in [("flag new_cart: the new cart", Some("new_cart")), ("Flag: `new-cart`, the new cart", Some("new-cart")), ("flag shop.cart/new. The cart", Some("shop.cart/new")), ("flag", None), ("flag $(x) y", None), ("flags new_cart", None), ("behind the flag new_cart", None)] {
            assert_eq!(flag_of(said), flag, "{said}");
        }
    }

    /// Its reviewer says it line by line, in as many goes as it likes.
    #[test]
    fn the_reviewer_says_what_no_diff_shows() {
        let mut pr = Pr { rulings: vec![], goes_out: Case::new().out.ok(), ..release() };
        let o = pr.goes_out.clone().unwrap();
        assert_eq!(unsaid(&pr, &o).iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>(), ["data", "privacy", "downtime", "cost", "breaks", "way back", "#2", "#1"]);
        assert!(how(&pr, &o).starts_with("tower review release o/shop#9 \"data: none, <why, from the diff> | "), "{}", how(&pr, &o));
        for (text, why) in [
            ("", "no line in that"),
            ("all good", "no line in that"),
            ("cost: none", "doesn't say why"),
            ("cost: none, <why, from the diff>", "doesn't say why"),
            ("cost: none, probably no more calls than before", "probably"),
        ] {
            let e = read_sheet(&pr, text, "t9", 1).unwrap_err().to_string();
            assert!(e.contains(why), "{text}: {e}");
        }
        let first = SAID[..5].iter().map(|(i, w)| format!("{i}: {w}")).collect::<Vec<_>>().join(" | ");
        pr.rulings.push(read_sheet(&pr, &first, "t9", 1).unwrap());
        assert_eq!(unsaid(&pr, &o).len(), 3);
        // Step 1 of its text is no change #1.
        let more = "way back: revert is enough, see step 1: nothing is written | #2: flag new_cart: the new cart | #1: nobody notices it, only a log line";
        pr.rulings = vec![read_sheet(&pr, more, "t9", 2).unwrap()];
        assert_eq!((unsaid(&pr, &o), how(&pr, &o)), (vec![], String::new()));
        assert_eq!(line(&pr, "#1").unwrap(), "nobody notices it, only a log line");
        assert_eq!(line(&pr, "way back").unwrap(), "revert is enough, see step 1: nothing is written");
        assert!(Case::with(|c| c.pr.rulings = pr.rulings.clone()).answer().goes());
        // Said again: the later word counts. At another commit none of it does.
        pr.rulings.push(read_sheet(&pr, "cost: a second server runs from now on", "t9", 3).unwrap());
        assert!(line(&pr, "cost").unwrap().starts_with("a second server") && unsaid(&pr, &o).is_empty());
        pr.head_sha = "m3".into();
        assert!(read_sheet(&pr, &first, "t9", 4).unwrap_err().to_string().contains("hasn't read yet"));
        pr.goes_out.as_mut().unwrap().sha = "m3".into();
        assert_eq!(unsaid(&pr, &o).len(), 8);
        assert_eq!(read_sheet(&pr, &first, "t9", 4).unwrap().lines.len(), 5, "nothing of the older commit is taken over");
        // Only of a release. And what its reviewer says there decides nothing else.
        assert!(read_sheet(&Pr { base: "dev".into(), ..pr.clone() }, &first, "t9", 4).is_err());
        assert!(to_prod::risks(&release()).is_empty() && into_dev::to_rule(&release()).is_empty());
    }

    /// What the tower would have said of real releases (`to_prod::tests::real_landings`: data given at run
    /// time). The release PR itself is taken as perfect, its reviewer's lines too, so what is left are the
    /// changes in it: as the record has them, and as if somebody had looked at each on dev.
    #[test]
    #[ignore = "reads real data"]
    fn real_releases() {
        let looked = |p: &mut Pr| {
            let at = p.merged_ms.unwrap_or(1);
            p.for_prod = Some(ForProd { dev_ms: at, look: Some(Check { id: crate::prod_ask::LOOK.into(), status: "passed".into(), proof: "it shows the 3 rows".into(), at_ms: Some(at), ..Default::default() }), ..Default::default() });
        };
        for (tag, change) in [("as it was", &(|_: &mut Pr| {}) as &dyn Fn(&mut Pr)), ("looked at on dev", &looked)] {
            crate::to_prod::tests::real_landings(change, |_, _, _| {}, |repo, l, own, g, prs, _| {
                let lines = ASKED.iter().map(|(i, _)| (i.to_string(), "none, as the replay has it".to_string())).chain([(WAY_BACK.to_string(), "revert is enough".to_string())]).chain(g.changes.iter().map(|c| (format!("#{}", c.number), UNNOTICED.to_string())));
                let mut pr = Pr { repo: repo.into(), head_sha: g.sha.clone(), ..release() };
                (pr.score.as_mut().unwrap().sha, pr.review.as_mut().unwrap().sha) = (g.sha.clone(), g.sha.clone());
                pr.rulings = vec![Ruling { sha: g.sha.clone(), lines: lines.map(|(item, why)| Line { item, why }).collect(), ..says(&[]) }];
                let a = answer(&Facts { pr: &pr, out: Ok(g.clone()), all: prs, ships: Ok("".into()), on_dev: Some(true), dev: Health::Works, wait: None, prod: &Known(Some(0), vec![]) });
                println!("LANDING {}", serde_json::json!({ "case": tag, "repo": repo, "at": l["at"], "number": own["number"], "changes": g.changes.len(), "words": a.words(), "more": a.more() }));
            });
        }
    }

    /// config.toml only says how prod is read; it can't switch releases on.
    #[test]
    fn the_settings_say_how_prod_is_read_and_nothing_else() {
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
        let s: Settings = toml::from_str("enabled = true\n[repos.\"o/shop\"]\nenabled = true\nerrors = \"echo 3\"\n").unwrap();
        assert_eq!(s.of("O/Shop"), Reads { errors: "echo 3".into(), flags: String::new() });
        assert_eq!(s.of("o/other"), Reads::default());
        assert!(!toml::to_string(&s).unwrap().contains("enabled"));
    }
}
