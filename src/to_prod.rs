//! What goes out with a release (`docs/quiet-tower.md`, "What goes out with
//! a release"): every change between prod and the head of a release PR,
//! whose it is, and what isn't in place yet. Its merge card says it, so the
//! user knows what else their one tap ships.
//!
//! It is read from two places only, never from what a session says of its
//! release:
//!
//! - **GitHub**: the commits between prod and the release's head, and for
//!   each commit on dev's own line the PR it is the merge of. (Not the
//!   commit's title: anybody can write "(#12)" into one.)
//! - **the tower's record** of that PR: who follows it, its review, its
//!   planned checks with their evidence, its flags and rulings.
//!
//! A change is **followed** when the user's own account opened its PR and a
//! session here has it. Everything else is somebody's the tower can't speak
//! for: another account's PR, one of the user's own that no session has, a
//! commit no PR explains. People share these repos, so that is common, and
//! it is the first thing the card says.
//!
//! A followed change is **in place** when nothing is `missing` (evidence, a
//! session's work) and none of it is the user's to decide (`risks`). That
//! asks more than a merge into dev does: a reviewer's "checked" or
//! "dev-only" lets a real change into dev, and says nothing of prod.
//!
//! The card has it short (`GoesOut::lines`); every change by name is under
//! its Details and in `tower releases of <pr>` (`GoesOut::each`).
//!
//! This file is the part without side effects; the daemon reads GitHub
//! (`daemon::releases`) and keeps the answer on the PR (`Pr::goes_out`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::into_dev::{self, Stand};
use crate::prod_ask::Asked;
use crate::prs::Pr;

/// A commit between prod and a release's head, as GitHub's compare lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub parents: Vec<String>,
    /// The first line of its message, to show; nothing is concluded from it.
    pub subject: String,
    /// The GitHub account it is from ("": none is known).
    pub author: String,
}

/// The PR a commit is the merge of, as GitHub says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Merge {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// The account that opened it.
    pub author: String,
    /// The branch it was merged into.
    pub base: String,
}

impl Merge {
    /// From `repos/<repo>/commits/<sha>/pulls`: the PR that `sha` is the
    /// merge commit of. One that only has the commit among its own isn't it.
    pub fn from_gh(pulls: &Value, sha: &str) -> Option<Merge> {
        let p = pulls.as_array()?.iter().find(|p| p["merged_at"].is_string() && p["merge_commit_sha"].as_str() == Some(sha))?;
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        Some(Merge { number: p["number"].as_u64()?, title: s(&p["title"]), url: s(&p["html_url"]), author: s(&p["user"]["login"]), base: s(&p["base"]["ref"]) })
    }
}

/// Everything between prod and a release's head (`repos/<repo>/compare/<prod>...<head>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Range {
    /// Prod's commit it was read against, and the release's head.
    pub prod: String,
    pub head: String,
    /// How many commits GitHub says there are; it lists them a page at a time.
    pub total: u64,
    pub commits: Vec<Commit>,
}

impl Range {
    /// Adds a page of the compare. How many commits were on it; None: it is no answer.
    pub fn add(&mut self, page: &Value) -> Option<usize> {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let prod = s(&page["base_commit"]["sha"]);
        let total = page["total_commits"].as_u64()?;
        // Prod moved between two pages: what is there already is of another range.
        if prod.is_empty() || (!self.prod.is_empty() && (self.prod != prod || self.total != total)) {
            return None;
        }
        (self.prod, self.total) = (prod, total);
        let list = page["commits"].as_array()?;
        for c in list {
            self.commits.push(Commit {
                sha: s(&c["sha"]),
                parents: c["parents"].as_array()?.iter().map(|p| s(&p["sha"])).collect(),
                subject: c["commit"]["message"].as_str().unwrap_or("").lines().next().unwrap_or("").chars().take(120).collect(),
                author: s(&c["author"]["login"]),
            });
        }
        Some(list.len())
    }

    /// Every commit GitHub counts is here, the head among them (or there is nothing between the two).
    pub fn whole(&self) -> bool {
        self.commits.len() as u64 == self.total && (self.total == 0 || self.commits.iter().any(|c| c.sha == self.head))
    }

    /// The commits of dev's own line, newest first: each PR's merge, and
    /// what was pushed without one. (Whom to ask GitHub about first.)
    pub fn line(&self) -> Vec<&Commit> {
        let by: BTreeMap<&str, &Commit> = self.commits.iter().map(|c| (c.sha.as_str(), c)).collect();
        let (mut out, mut at): (Vec<&Commit>, &str) = (vec![], &self.head);
        while let Some(c) = by.get(at) {
            out.push(c);
            at = c.parents.first().map(String::as_str).unwrap_or("");
        }
        out
    }

    /// Each change in it, newest first, with the PR it is the merge of.
    /// `of`: what GitHub says of a commit (Err: it couldn't). What a PR's
    /// merge brought is that PR's. A merge no PR explains brings changes of
    /// its own, so those are looked at one by one.
    pub fn changes(&self, of: &dyn Fn(&str) -> Result<Option<Merge>, String>) -> Result<Vec<(Commit, Option<Merge>)>, String> {
        if !self.whole() {
            return Err(format!("GitHub listed {} of {} commits", self.commits.len(), self.total));
        }
        let by: BTreeMap<&str, &Commit> = self.commits.iter().map(|c| (c.sha.as_str(), c)).collect();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut lines: VecDeque<&str> = VecDeque::from([self.head.as_str()]);
        let mut out = vec![];
        while let Some(mut at) = lines.pop_front() {
            while let Some(c) = by.get(at).filter(|c| seen.insert(c.sha.as_str())) {
                let pr = of(&c.sha)?;
                if pr.is_none() {
                    lines.extend(c.parents.iter().skip(1).map(String::as_str).filter(|p| by.contains_key(p)));
                }
                out.push(((*c).clone(), pr));
                at = c.parents.first().map(String::as_str).unwrap_or("");
            }
        }
        Ok(out)
    }

    /// A merge whose other side prod has already: prod merged back into dev.
    fn brings_prod_back(&self, c: &Commit) -> bool {
        c.parents.len() > 1 && c.parents[1..].iter().all(|p| !self.commits.iter().any(|x| x.sha == *p))
    }
}

/// `Out::whose`: a session here has it, and the user's account opened it.
pub const FOLLOWED: &str = "followed";
/// Another account opened it.
pub const OTHERS: &str = "others";
/// The user's account opened it (or nobody can tell whose), and no session here has it.
pub const UNFOLLOWED: &str = "unfollowed";
/// No merged PR explains the commit.
pub const NO_PR: &str = "no-pr";
/// Prod merged back into dev.
pub const BACK: &str = "back";

/// One change that goes out with a release.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Out {
    /// Its commit on dev.
    pub sha: String,
    /// Its PR (0: none).
    pub number: u64,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author: String,
    pub whose: String,
    /// What a followed one lacks: evidence somebody can still bring.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Point>,
    /// Its session was asked for that, and what came back (`crate::prod_ask`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// What of a followed one the user decides, whatever evidence there is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub yours: Vec<Point>,
}

/// Something that isn't in place of a change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    /// What kind of thing it is, in a few words: the card counts by these.
    pub kind: String,
    /// The whole of it ("": the kind says all).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub what: String,
}

impl Point {
    fn new(kind: &str, what: impl Into<String>) -> Point {
        Point { kind: kind.into(), what: what.into() }
    }

    pub fn whole(&self) -> &str {
        if self.what.is_empty() { &self.kind } else { &self.what }
    }
}

/// The kinds of `Out::missing`, as the card says them, worst first.
pub const FAILED: &str = "a check failed";
pub const REVIEW: &str = "no agreed review";
pub const UNSEEN: &str = "nobody has looked at what it changes";
pub const OPEN: &str = "planned checks aren't done";
pub const UNPLANNED: &str = "no checks were planned";
pub const ON_DEV: &str = "nothing checked on dev after the merge";
pub const EARLY: &str = "looked at before dev had it";
const MISSING: [&str; 7] = [FAILED, REVIEW, UNSEEN, OPEN, UNPLANNED, ON_DEV, EARLY];

impl Out {
    /// Followed, with nothing missing and nothing for the user to decide.
    pub fn in_place(&self) -> bool {
        self.whose == FOLLOWED && self.missing.is_empty() && self.yours.is_empty()
    }

    pub fn id(&self) -> String {
        if self.number > 0 { format!("#{}", self.number) } else { self.sha.chars().take(7).collect() }
    }

    /// "#12 “Faster search” (its author)", "a1b2c3d “hotfix”".
    pub fn named(&self, by: bool) -> String {
        let title: String = self.title.chars().take(70).collect();
        let cut = if self.title.chars().count() > 70 { "…" } else { "" };
        let id = self.id();
        let who = if by && !self.author.is_empty() { format!(" ({})", self.author) } else { String::new() };
        format!("{id} \u{201c}{}{cut}\u{201d}{who}", title.trim_end())
    }
}

/// What goes out with a release PR, as of its head and prod's commit then.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoesOut {
    /// The release's head it was read at: a push makes it out of date.
    pub sha: String,
    /// Prod's commit it was read against.
    pub prod: String,
    pub changes: Vec<Out>,
    /// Why it couldn't be read whole (empty: it was). What is there then isn't all.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unread: String,
}

/// How many lines the card has for it, and how many changes one of them names.
const LINES: usize = 6;
const NAMED: usize = 12;
/// How long the line about what was asked may be: a small card cuts it after three rows.
const ASKED_LINE: usize = 110;

/// "#12, #13 (teammate-a); #14 (teammate-b)": all of them, by who they are from, up to `NAMED`.
fn by_author(list: &[&Out]) -> String {
    let mut who: Vec<&str> = vec![];
    for o in list {
        if !who.contains(&o.author.as_str()) {
            who.push(&o.author);
        }
    }
    let mut left = NAMED;
    let mut out: Vec<String> = vec![];
    for w in who {
        let of: Vec<String> = list.iter().filter(|o| o.author == w).take(left).map(|o| o.id()).collect();
        left -= of.len();
        if !of.is_empty() {
            out.push(if w.is_empty() { of.join(", ") } else { format!("{} ({w})", of.join(", ")) });
        }
    }
    let more = if list.len() > NAMED { format!(", {} more", list.len() - NAMED) } else { String::new() };
    format!("{}{more}", out.join("; "))
}

/// A reason as the card has it: the whole of it is under Details.
fn short(text: &str) -> String {
    const MOST: usize = 140;
    if text.chars().count() <= MOST {
        return text.into();
    }
    let cut: String = text.chars().take(MOST).collect();
    format!("{}\u{2026}", cut.rsplit_once(' ').map_or(cut.as_str(), |(whole, _)| whole).trim_end_matches([',', ';', ':']))
}

fn changes(n: usize) -> String {
    if n == 1 { "1 change".into() } else { format!("{n} changes") }
}

impl GoesOut {
    /// It couldn't be read, and why.
    pub fn unread(sha: &str, why: &str) -> GoesOut {
        GoesOut { sha: sha.into(), unread: why.into(), ..Default::default() }
    }

    fn of(&self, whose: &str) -> Vec<&Out> {
        self.changes.iter().filter(|o| o.whose == whose).collect()
    }

    /// All of it was read, all of it is followed, and nothing speaks against any.
    pub fn in_place(&self) -> bool {
        self.unread.is_empty() && !self.changes.is_empty() && self.changes.iter().all(Out::in_place)
    }

    /// Why there is no list to show of the release at `head`, if there is none.
    fn no_list(&self, head: &str) -> Option<String> {
        if self.sha != head || self.sha.is_empty() {
            return Some("The tower is still reading what goes out with its latest commit.".into());
        }
        if !self.unread.is_empty() {
            return Some(format!("The tower couldn't read everything that goes out with it ({}): look at its commits on GitHub.", self.unread));
        }
        self.changes.is_empty().then(|| "Nothing goes out with it: prod has all of it already.".into())
    }

    /// What its merge card says of it, for the release at `head`: whose work
    /// goes out besides, by PR; what the user decides, by PR; what evidence
    /// is missing, a count for each kind; and the rest. Six lines at most.
    pub fn lines(&self, head: &str) -> Vec<String> {
        let (mind, ready) = self.said(head);
        mind.into_iter().chain(ready).collect()
    }

    /// The same: what to mind, and the line about what is in place.
    fn said(&self, head: &str) -> (Vec<String>, Option<String>) {
        if let Some(why) = self.no_list(head) {
            return (vec![why], None);
        }
        let mut out = vec![];
        let others = self.of(OTHERS);
        match others.as_slice() {
            [] => {}
            [o] => out.push(format!("Somebody else's change goes out with it: {}.", o.named(true))),
            many => out.push(format!("{} of others go out with it: {}.", changes(many.len()), by_author(many))),
        }
        let strays: Vec<&Out> = self.changes.iter().filter(|o| o.whose != FOLLOWED && o.whose != OTHERS).collect();
        match strays.as_slice() {
            [] => {}
            [o] if o.whose == UNFOLLOWED => out.push(format!("One change in it no session here has followed: {}.", o.named(false))),
            [o] if o.whose == BACK => out.push(format!("Prod was merged back into dev: {}.", o.named(false))),
            [o] => out.push(format!("A commit in it that no PR explains: {}.", o.named(true))),
            many => out.push(format!("{} in it no session here has followed: {}.", changes(many.len()), by_author(many))),
        }
        let yours: Vec<&Out> = self.changes.iter().filter(|o| !o.yours.is_empty()).collect();
        let kinds: Vec<(&str, usize)> = MISSING.iter().map(|k| (*k, self.changes.iter().filter(|o| o.missing.iter().any(|p| p.kind == *k)).count())).filter(|(_, n)| *n > 0).collect();
        let asked = self.asked();
        let ready = self.changes.iter().filter(|o| o.in_place()).count();
        // What comes after the lines of the user's own: the line of what was asked, and of what is in place.
        let last = usize::from(asked.is_some()) + usize::from(ready > 0);
        // One line for each change that is the user's, while that leaves room for the others.
        if out.len() + yours.len() + kinds.len() + last <= LINES {
            out.extend(yours.iter().map(|o| format!("Yours to decide: {}: {}.", o.named(false), short(&o.yours.iter().map(Point::whole).collect::<Vec<_>>().join("; ")))));
        } else if !yours.is_empty() {
            // Their numbers first: a line that is cut on a small card loses its end.
            let mut each: Vec<String> = yours.iter().take(NAMED).map(|o| o.id()).collect();
            if yours.len() > NAMED {
                each.push(format!("{} more", yours.len() - NAMED));
            }
            let mut what: Vec<&str> = vec![];
            for p in yours.iter().flat_map(|o| &o.yours) {
                if !what.contains(&p.kind.as_str()) {
                    what.push(&p.kind);
                }
            }
            out.push(format!("Yours to decide: {} ({}).", each.join(", "), what.join(", ")));
        }
        if out.len() + kinds.len() + last <= LINES {
            out.extend(kinds.iter().map(|(k, n)| format!("{}: {k}.", changes(*n))));
        } else {
            out.push(format!("Not in place yet: {}.", kinds.iter().map(|(k, n)| format!("{k} ({n})")).collect::<Vec<_>>().join(", ")));
        }
        out.extend(asked);
        let what = if out.is_empty() { "Everything in it is in place" } else { "Everything else in it is in place" };
        (out, (ready > 0).then(|| format!("{what}: {}, reviewed and checked on dev, nothing for you to decide.", changes(ready))))
    }

    /// Puts beside what is missing what became of asking for it. `ended`: the session of a PR is gone; `closed`: so is its space.
    pub fn with_asked(mut self, prs: &[Pr], repo: &str, ended: &dyn Fn(&Pr) -> bool, closed: &dyn Fn(&Pr) -> bool) -> GoesOut {
        // Each session is looked up once.
        let mut known: BTreeMap<String, bool> = BTreeMap::new();
        let mut ended = |p: &Pr| *known.entry(p.session.clone()).or_insert_with(|| ended(p));
        for o in self.changes.iter_mut().filter(|o| !o.missing.is_empty()) {
            o.asked = prs.iter().find(|p| p.repo == repo && p.number == o.number).and_then(|p| crate::prod_ask::asked(p, || ended(p), || closed(p)));
        }
        self
    }

    /// What became of asking for what is missing, in one line the card shows
    /// whole: with an answer in its own words, else which changes, else how many.
    fn asked(&self) -> Option<String> {
        use crate::prod_ask::{ANSWERED, ASKED, CLOSED, ENDED};
        let of = |state: &str| self.changes.iter().filter(|o| o.asked.as_ref().is_some_and(|a| a.state == state)).collect::<Vec<_>>();
        let which = |list: &[&Out]| list.iter().map(|o| o.id()).collect::<Vec<_>>().join(", ");
        let count = |list: &[&Out]| list.len().to_string();
        let line = |quote: bool, each: &dyn Fn(&[&Out]) -> String| {
            let kinds = [(ANSWERED, "not looked at", " (why: Details)"), (ASKED, "no answer yet", ""), (ENDED, "nobody left to ask", ""), (CLOSED, "not asked, space closed", "")];
            let one = |(state, words, more): (&str, &str, &str)| match of(state).as_slice() {
                [] => None,
                [o] if quote && state == ANSWERED => Some(format!("{} says \u{201c}{}\u{201d}", o.id(), o.asked.as_ref().map_or("", |a| a.said.as_str()))),
                list => Some(format!("{words}: {}{more}", each(list))),
            };
            kinds.into_iter().filter_map(one).collect::<Vec<_>>().join("; ")
        };
        let fits = |l: &String| l.chars().count() < ASKED_LINE;
        let line = Some(line(true, &which)).filter(fits).or_else(|| Some(line(false, &which)).filter(fits)).unwrap_or_else(|| line(false, &count));
        let first = line.chars().next()?;
        Some(format!("{}{}.", first.to_uppercase(), &line[first.len_utf8()..]))
    }

    /// How many changes of others go out with it, as of its head `head`.
    pub fn others(&self, head: &str) -> usize {
        if self.sha == head { self.of(OTHERS).len() } else { 0 }
    }

    /// Every change of it by name, a line each, in the card's order: what is
    /// under its Details, and `tower releases of <pr>`.
    pub fn each(&self, head: &str) -> Vec<String> {
        if let Some(why) = self.no_list(head) {
            return vec![why];
        }
        let place = |o: &Out| match o.whose.as_str() {
            OTHERS => 0,
            UNFOLLOWED | NO_PR | BACK => 1,
            _ if !o.yours.is_empty() => 2,
            _ if !o.missing.is_empty() => 3,
            _ => 4,
        };
        let mut all: Vec<&Out> = self.changes.iter().collect();
        all.sort_by_key(|o| place(o));
        let words = |list: &[Point]| list.iter().map(Point::whole).collect::<Vec<_>>().join("; ");
        all.iter()
            .map(|o| {
                let how = match o.whose.as_str() {
                    OTHERS => "somebody else's".to_string(),
                    UNFOLLOWED => "no session here has followed it".into(),
                    NO_PR => "no PR explains it".into(),
                    BACK => "prod merged back into dev".into(),
                    _ if o.in_place() => "in place".into(),
                    _ => {
                        let yours = (!o.yours.is_empty()).then(|| format!("yours to decide: {}", words(&o.yours)));
                        let missing = (!o.missing.is_empty()).then(|| format!("missing: {}{}", words(&o.missing), o.asked.as_ref().map(|a| format!(" ({})", a.words())).unwrap_or_default()));
                        yours.into_iter().chain(missing).collect::<Vec<_>>().join(". ")
                    }
                };
                format!("{}: {how}.", o.named(o.whose != FOLLOWED))
            })
            .collect()
    }
}

/// What the merge card of a release says of what goes out with it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    /// What to mind, a line each; or that it is still being read.
    pub mind: Vec<String>,
    /// The line about what is in place.
    pub ready: Option<String>,
    /// Under Details: every change by name.
    pub each: Vec<String>,
}

/// None: `pr` is no open release.
pub fn card(pr: &Pr) -> Option<Card> {
    if !pr.open() || !crate::releases::ReleasePr::is_release(&pr.head, &pr.base) {
        return None;
    }
    // Not read once yet: it says so, as it does after a push.
    let none = GoesOut::default();
    let o = pr.goes_out.as_ref().unwrap_or(&none);
    let (mind, ready) = o.said(&pr.head_sha);
    // Without a list the one line says it all.
    let each = if o.no_list(&pr.head_sha).is_some() { vec![] } else { o.each(&pr.head_sha) };
    Some(Card { mind, ready, each })
}

/// The open release PR that `text` names (`named`), and what goes out with it, as the tower last read it.
pub fn find<'a>(all: &'a [Pr], text: &str) -> Result<(&'a Pr, &'a GoesOut)> {
    let p = named(all, text)?;
    Ok((p, p.goes_out.as_ref().context("the tower hasn't read yet what goes out with it: ask again in two minutes")?))
}

/// The open release PR that `text` names: its key, its link, or "#12", which
/// means the one release that has that number.
pub fn named<'a>(all: &'a [Pr], text: &str) -> Result<&'a Pr> {
    let (repo, n) = crate::reviews::pr_of(text).context("give the release PR: its key (owner/repo#12), its link, or #12")?;
    let found: Vec<&Pr> = all.iter().filter(|p| p.number == n && repo.as_ref().is_none_or(|r| p.repo.eq_ignore_ascii_case(r))).collect();
    if found.is_empty() {
        bail!("the tower doesn't know that PR: {text}");
    }
    let open: Vec<&Pr> = found.into_iter().filter(|p| p.open() && crate::releases::ReleasePr::is_release(&p.head, &p.base)).collect();
    match open.as_slice() {
        [] => bail!("that is no open release PR (from a dev branch into a prod one): {text}"),
        [p] => Ok(p),
        many => bail!("more than one release has that number: {}", many.iter().map(|p| p.key()).collect::<Vec<_>>().join(", ")),
    }
}

/// What goes out with a release of `repo` from its branch `dev`: `changes`
/// (`Range::changes`), as the tower's record (`prs`) has them. `me`: the
/// user's own GitHub account ("": it couldn't be told, so nothing counts as
/// followed). A PR that was merged into another branch than `dev` was
/// reviewed and checked for that one.
pub fn goes_out(repo: &str, dev: &str, range: &Range, changes: &[(Commit, Option<Merge>)], prs: &[Pr], me: &str) -> GoesOut {
    let one = |(c, m): &(Commit, Option<Merge>)| {
        let Some(m) = m else {
            let whose = if range.brings_prod_back(c) { BACK } else { NO_PR };
            return Out { sha: c.sha.clone(), title: c.subject.clone(), author: c.author.clone(), whose: whose.into(), ..Default::default() };
        };
        // Its record, if that is of this very merge.
        let known = prs.iter().find(|p| p.repo == repo && p.number == m.number && (p.merge_commit.is_empty() || p.merge_commit == c.sha));
        let mine = !me.is_empty() && m.author.eq_ignore_ascii_case(me);
        let (whose, missing, yours) = match known {
            _ if !mine && !me.is_empty() && !m.author.is_empty() => (OTHERS, vec![], vec![]),
            Some(p) if mine && m.base == dev && !p.session.trim().is_empty() => (FOLLOWED, missing(p), risks(p)),
            _ => (UNFOLLOWED, vec![], vec![]),
        };
        Out { sha: c.sha.clone(), number: m.number, title: m.title.clone(), url: m.url.clone(), author: m.author.clone(), whose: whose.into(), missing, yours, asked: None }
    };
    GoesOut { sha: range.head.clone(), prod: range.prod.clone(), changes: changes.iter().map(one).collect(), unread: String::new() }
}

/// What a followed PR lacks before prod should have it. Empty: its review
/// agreed to the very commit that was merged, somebody looked at what it
/// changes, and each of its planned checks passed with evidence, one of them
/// on dev since the merge, or its session looked at it there once dev had it
/// (`crate::prod_ask`).
pub fn missing(pr: &Pr) -> Vec<Point> {
    let mut out: Vec<Point> = unreviewed(pr).map(|why| Point::new(REVIEW, why)).into_iter().collect();
    if pr.score.is_none() {
        out.push(Point::new(UNSEEN, ""));
    }
    let checks = pr.validation.as_ref().map(|v| v.checks.as_slice()).unwrap_or(&[]);
    let look = crate::prod_ask::look(pr);
    let broken = look.filter(|c| c.status == crate::prscore::FAILED);
    if let Some(c) = broken {
        out.push(Point::new(FAILED, format!("it failed on dev: {}", crate::agenda::clip(&c.proof, 200))));
    }
    let seen = crate::prod_ask::seen(pr);
    let early = crate::prod_ask::early(pr);
    if checks.is_empty() {
        if !seen && broken.is_none() {
            out.push(Point::new(if early { EARLY } else { UNPLANNED }, ""));
        }
        return out;
    }
    let names = |list: &[&crate::prscore::Check], how: bool| list.iter().map(|c| if how { format!("{} ({})", c.short(), c.status_word()) } else { c.short() }).collect::<Vec<_>>().join(", ");
    let (failed, open): (Vec<_>, Vec<_>) = checks.iter().filter(|c| !c.passed()).partition(|c| c.status == crate::prscore::FAILED);
    let bare: Vec<_> = checks.iter().filter(|c| c.passed() && c.proof.trim().is_empty()).collect();
    if !failed.is_empty() {
        out.push(Point::new(FAILED, format!("a planned check failed: {}", names(&failed, false))));
    }
    if !open.is_empty() {
        out.push(Point::new(OPEN, format!("checks that aren't done: {}", names(&open, true))));
    }
    if !bare.is_empty() {
        out.push(Point::new(OPEN, format!("checks without evidence: {}", names(&bare, false))));
    }
    // One that ran before the merge shows the PR's branch, not dev.
    let on_dev = |c: &crate::prscore::Check| c.on_dev() && c.passed() && c.at_ms.zip(pr.merged_ms).is_some_and(|(at, merged)| at >= merged);
    if failed.is_empty() && open.is_empty() && broken.is_none() && !seen && !checks.iter().any(on_dev) {
        out.push(Point::new(if early { EARLY } else { ON_DEV }, ""));
    }
    out
}

/// Why its review doesn't stand for its head commit; None: it does.
pub fn unreviewed(pr: &Pr) -> Option<&'static str> {
    match &pr.review {
        None => Some("nobody reviewed it"),
        Some(r) if r.status != "agreed" => Some("its reviewer didn't agree"),
        Some(r) if r.sha.is_empty() => Some("its review doesn't say which commit it agreed to"),
        Some(r) if r.sha != pr.head_sha => Some("commits came after its reviewer agreed"),
        Some(_) => None,
    }
}

/// What of it is the user's to decide before prod has it: what its reviewer
/// found real or never ruled on, also what they vouched for (that was for
/// dev alone), and each item of its plan's escalate list.
pub fn risks(pr: &Pr) -> Vec<Point> {
    let mut out: Vec<Point> = vec![];
    for (kind, stand) in into_dev::stands(pr).into_iter().filter(|(k, _)| k != "escalate") {
        let words = crate::prscore::kind_words(&kind);
        let what = match stand {
            Stand::Users(why) | Stand::Unruled(why) => why,
            Stand::With(prs, _) if prs.is_empty() => "a breaking change".into(),
            Stand::With(prs, _) => format!("a breaking change that {} {}", prs.join(" and "), if prs.len() == 1 { "adapts: prod needs that one too" } else { "adapt: prod needs those too" }),
            // It is there, and its reviewer vouched for its merge into dev.
            Stand::Free(why) if into_dev::ruling(pr, &kind).is_some_and(|r| r.real) => format!("{words} ({why})"),
            Stand::Free(_) => continue,
        };
        out.push(Point::new(&words, what));
    }
    let score = pr.score.as_ref();
    let items = score.map(|s| s.escalate.as_slice()).unwrap_or(&[]);
    if !items.is_empty() {
        out.push(Point::new(LEFT, format!("its plan leaves to you: {}", items.join("; "))));
    } else if let Some((_, reason)) = score.and_then(|s| s.flags.iter().zip(&s.reasons).find(|(k, _)| *k == "escalate")) {
        // From before the items were kept one by one.
        out.push(Point::new(LEFT, reason.clone()));
    }
    out
}

/// `Point::kind` of what a plan's escalate list says.
const LEFT: &str = "what its plan leaves to you";

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::into_dev::{Line, Ruling};
    use crate::prscore::{self, Check, Score, Validation};
    use crate::reviews::Brief;
    use serde_json::json;

    const MERGED: u64 = 1_000_000;

    /// A page of GitHub's compare: (sha, parents, title, author), oldest first as GitHub lists them.
    pub fn page(total: usize, commits: &[(&str, &[&str], &str, &str)]) -> Value {
        json!({
            "base_commit": { "sha": "prod0" }, "total_commits": total,
            "commits": commits.iter().map(|(sha, parents, title, who)| json!({
                "sha": sha, "parents": parents.iter().map(|p| json!({ "sha": p })).collect::<Vec<_>>(),
                "commit": { "message": format!("{title}\n\nmore") }, "author": { "login": who },
            })).collect::<Vec<_>>(),
        })
    }

    fn range(head: &str, commits: &[(&str, &[&str], &str, &str)]) -> Range {
        let mut r = Range { head: head.into(), ..Default::default() };
        assert_eq!(r.add(&page(commits.len(), commits)), Some(commits.len()));
        r
    }

    fn merge(number: u64, author: &str) -> Merge {
        Merge { number, title: format!("change {number}"), url: format!("u{number}"), author: author.into(), base: "dev".into() }
    }

    /// GitHub's answers: these commits are the merges of these PRs.
    fn says(list: Vec<(&'static str, Merge)>) -> impl Fn(&str) -> Result<Option<Merge>, String> {
        move |sha| Ok(list.iter().find(|(s, _)| *s == sha).map(|(_, m)| m.clone()))
    }

    /// All that speaks against it, whole: what is missing, then what is the user's.
    fn against(pr: &Pr) -> Vec<String> {
        missing(pr).iter().chain(&risks(pr)).map(|p| p.whole().to_string()).collect()
    }

    fn check(id: &str, when: &str, at: u64) -> Check {
        Check { id: id.into(), what: format!("shows {id}"), status: prscore::PASSED.into(), when: when.into(), proof: "the output".into(), by: "t1".into(), at_ms: Some(at), ..Default::default() }
    }

    /// A PR of a session here with everything in place: merged as `sha`.
    pub fn followed(number: u64, sha: &str) -> Pr {
        Pr {
            repo: "o/shop".into(),
            number,
            title: format!("change {number}"),
            base: "dev".into(),
            head_sha: format!("head{number}"),
            state: "merged".into(),
            session: "t1".into(),
            merge_commit: sha.into(),
            merged_ms: Some(MERGED),
            review: Some(Brief { status: "agreed".into(), sha: format!("head{number}"), base: "dev".into(), ..Default::default() }),
            validation: Some(Validation { checks: vec![check("c1", "", MERGED - 10), check("c2", prscore::AFTER, MERGED + 10)], ..Default::default() }),
            score: Some(Score::default()),
            ..Default::default()
        }
    }

    fn flagged(kind: &str, reason: &str, from: &str) -> Pr {
        let mut p = followed(1, "m1");
        p.score = Some(Score { needs_review: true, flags: vec![kind.into()], reasons: vec![reason.into()], from: [(kind.to_string(), from.to_string())].into(), ..Default::default() });
        p
    }

    fn ruled(mut p: Pr, kind: &str, real: bool, vouched: &str) -> Pr {
        p.rulings.push(Ruling { kind: kind.into(), real, vouched: vouched.into(), reason: "read in src/a.rs".into(), by: "t9".into(), sha: p.head_sha.clone(), ..Default::default() });
        p
    }

    #[test]
    fn a_followed_change_with_everything_in_place_has_nothing_against_it() {
        assert_eq!(against(&followed(1, "m1")), Vec::<String>::new());
        // A flag its reviewer cleared is no risk: only a word said so. Nor are new dependencies.
        assert_eq!(against(&ruled(flagged("infrastructure", "infrastructure (\"docker\")", "word"), "infrastructure", false, "")), Vec::<String>::new());
        assert_eq!(against(&flagged("dependencies", "new dependencies (Cargo.toml)", "path")), Vec::<String>::new());
    }

    #[test]
    fn each_thing_that_is_missing_speaks_against_it_alone() {
        let base = || followed(1, "m1");
        let review = |f: &dyn Fn(&mut Brief)| {
            let mut p = base();
            f(p.review.as_mut().unwrap());
            p
        };
        let checks = |f: &dyn Fn(&mut Vec<Check>)| {
            let mut p = base();
            f(&mut p.validation.as_mut().unwrap().checks);
            p
        };
        for (p, says) in [
            (Pr { review: None, ..base() }, "nobody reviewed it"),
            (review(&|r| r.status = "ended".into()), "didn't agree"),
            (review(&|r| r.sha = "older".into()), "commits came after"),
            (review(&|r| r.sha = String::new()), "doesn't say which commit"),
            (Pr { validation: None, ..base() }, "no checks were planned"),
            (checks(&|c| c.clear()), "no checks were planned"),
            (checks(&|c| c[0].status = prscore::FAILED.into()), "a planned check failed: c1 shows c1"),
            (checks(&|c| c[1].status = prscore::AFTER.into()), "c2 shows c2 (on dev after the merge)"),
            (checks(&|c| c[0].proof = " ".into()), "without evidence: c1"),
            // It ran, but not on dev; or it says dev, and ran before dev had it.
            (checks(&|c| c[1].when = String::new()), "nothing checked on dev"),
            (checks(&|c| c[1].at_ms = Some(MERGED - 1)), "nothing checked on dev"),
            (checks(&|c| c[1].at_ms = None), "nothing checked on dev"),
            (Pr { score: None, ..base() }, "nobody has looked at what it changes"),
        ] {
            let a = against(&p);
            assert!(a.len() == 1 && a[0].contains(says) && risks(&p).is_empty(), "{says}: {a:?}");
            assert!(missing(&p).iter().all(|m| MISSING.contains(&m.kind.as_str())), "the card counts it");
        }
    }

    #[test]
    fn what_a_reviewer_vouched_for_on_dev_counts_again_for_prod() {
        for (kind, vouched) in [("infrastructure", "dev-only"), ("deploy", "dev-only"), ("auth", "checked"), ("security", "checked")] {
            let p = ruled(flagged(kind, "it does that", "path"), kind, true, vouched);
            assert!(into_dev::stands(&p).iter().all(|(_, s)| matches!(s, Stand::Free(_))), "{kind}: it went into dev");
            assert_eq!(against(&p).len(), 1, "{kind}: {:?}", against(&p));
        }
        // Real, never ruled on, a migration, a break: each speaks against it too.
        for p in [
            ruled(flagged("money", "money (\"price\")", "word"), "money", true, ""),
            flagged("money", "money (\"price\")", "word"),
            ruled(flagged("migration", "a database migration (db/7.sql)", "path"), "migration", false, ""),
            flagged("breaking", "a breaking change", "word"),
        ] {
            assert_eq!((risks(&p).len(), missing(&p).len()), (1, 0), "{:?}", against(&p));
        }
    }

    #[test]
    fn every_item_of_the_escalate_list_counts_again_for_prod() {
        // Its reviewer let both into dev, with a line on each.
        let mut p = ruled(flagged("escalate", "on the escalate list", "plan"), "escalate", false, "");
        let items = ["the wording of the welcome mail", "a new font licence"];
        p.score.as_mut().unwrap().escalate = items.map(String::from).to_vec();
        p.rulings[0].lines = items.iter().map(|i| Line { item: i.to_string(), why: "nothing of money, customers or law in it".into() }).collect();
        let a = against(&p);
        assert!(a.len() == 1 && items.iter().all(|i| a[0].contains(i)), "{a:?}");
        // One from before the items were kept: its reason stands.
        p.score.as_mut().unwrap().escalate.clear();
        assert!(against(&p).iter().any(|a| a.contains("on the escalate list")), "{:?}", against(&p));
    }

    #[test]
    fn a_change_is_known_by_githubs_word_never_by_its_title() {
        let pulls = json!([
            { "number": 4, "merged_at": "2026-12-20T10:00:00Z", "merge_commit_sha": "other", "title": "has it among its commits", "user": { "login": "me" }, "base": { "ref": "dev" } },
            { "number": 5, "merged_at": null, "merge_commit_sha": "m1", "title": "closed unmerged", "user": { "login": "me" }, "base": { "ref": "dev" } },
            { "number": 6, "merged_at": "2026-12-20T10:00:00Z", "merge_commit_sha": "m1", "title": "its merge", "html_url": "u6", "user": { "login": "me" }, "base": { "ref": "dev" } },
        ]);
        assert_eq!(Merge::from_gh(&pulls, "m1").map(|m| (m.number, m.author, m.base)), Some((6, "me".into(), "dev".into())));
        assert_eq!(Merge::from_gh(&pulls, "m2"), None);
        assert_eq!(Merge::from_gh(&json!({ "message": "Not Found" }), "m1"), None);
        // A push that calls itself "(#1)", which a session here has: no PR explains it.
        let r = range("p1", &[("p1", &["prod0"], "a quick fix (#1)", "me")]);
        let c = r.changes(&says(vec![])).unwrap();
        let g = goes_out("o/shop", "dev", &r, &c, &[followed(1, "")], "me");
        assert_eq!((g.changes[0].whose.as_str(), g.changes[0].number, g.in_place()), (NO_PR, 0, false));
    }

    #[test]
    fn whose_each_change_is() {
        let r = range("m5", &[
            ("m1", &["prod0"], "one", "me"),
            ("m2", &["m1"], "two", "teammate-a"),
            ("m3", &["m2"], "three", "me"),
            ("m4", &["m3"], "four", "me"),
            ("m5", &["m4"], "five", "me"),
        ]);
        let mut astray = merge(4, "me");
        astray.base = "feature".into();
        let c = r.changes(&says(vec![("m1", merge(1, "Me")), ("m2", merge(2, "teammate-a")), ("m3", merge(3, "me")), ("m4", astray), ("m5", merge(5, "me"))])).unwrap();
        // A session here has names on #2, which another account opened, and on #4, merged into another
        // branch. #3 is in the record with no session; #5 with another merge than this one.
        let prs = [followed(1, "m1"), followed(2, "m2"), Pr { session: String::new(), ..followed(3, "m3") }, followed(4, "m4"), followed(5, "elsewhere")];
        let whose = |me: &str| goes_out("o/shop", "dev", &r, &c, &prs, me).changes.iter().rev().map(|o| o.whose.clone()).collect::<Vec<_>>();
        assert_eq!(whose("me"), [FOLLOWED, OTHERS, UNFOLLOWED, UNFOLLOWED, UNFOLLOWED]);
        // Whose account it is couldn't be told: nothing is followed.
        assert_eq!(whose(""), [UNFOLLOWED; 5]);
        // The same numbers in another repo's record are other PRs.
        assert!(goes_out("o/other", "dev", &r, &c, &prs, "me").changes.iter().all(|o| o.whose != FOLLOWED));
    }

    #[test]
    fn nothing_hides_behind_a_merge() {
        // dev was moved onto a feature branch that had merged dev: its own line now runs through the
        // feature, and #2 of teammate-a is on the other side of a merge no PR explains.
        let r = range("x2", &[
            ("m2", &["prod0"], "two", "teammate-a"),
            ("x1", &["prod0"], "feature work", "me"),
            ("x2", &["x1", "m2"], "Merge branch 'dev' into feature", "me"),
        ]);
        let c = r.changes(&says(vec![("m2", merge(2, "teammate-a"))])).unwrap();
        let g = goes_out("o/shop", "dev", &r, &c, &[], "me");
        let got: Vec<(&str, &str)> = g.changes.iter().map(|o| (o.sha.as_str(), o.whose.as_str())).collect();
        assert_eq!(got, [("x2", NO_PR), ("x1", NO_PR), ("m2", OTHERS)]);
        // What a PR's merge brought is that PR's, commit by commit it isn't named.
        let r = range("m1", &[("b1", &["prod0"], "work", "me"), ("b2", &["b1"], "more", "me"), ("m1", &["prod0", "b2"], "one", "me")]);
        let c = r.changes(&says(vec![("m1", merge(1, "me"))])).unwrap();
        assert_eq!(c.iter().map(|(c, _)| c.sha.as_str()).collect::<Vec<_>>(), ["m1"]);
        // Prod merged back into dev is said as that.
        let r = range("k", &[("k", &["prod0", "hotfix"], "Merge branch 'main' into dev", "me")]);
        let c = r.changes(&says(vec![])).unwrap();
        assert_eq!(goes_out("o/shop", "dev", &r, &c, &[], "me").changes[0].whose, BACK);
    }

    #[test]
    fn a_range_that_isnt_whole_is_no_list() {
        // GitHub counts 3 and listed 2; or listed all but the head.
        let mut r = Range { head: "m3".into(), ..Default::default() };
        r.add(&page(3, &[("m1", &["prod0"], "one", "me"), ("m2", &["m1"], "two", "me")]));
        assert!(!r.whole() && r.changes(&says(vec![])).unwrap_err().contains("2 of 3"));
        // The rest on the next page: whole.
        r.add(&page(3, &[("m3", &["m2"], "three", "me")]));
        assert!(r.whole() && r.line().len() == 3);
        let mut other = Range { head: "zz".into(), ..Default::default() };
        other.add(&page(1, &[("m1", &["prod0"], "one", "me")]));
        assert!(!other.whole(), "the head isn't among them");
        // Prod moved between two pages, or an error in place of an answer.
        let mut moved = page(3, &[("m3", &["m2"], "three", "me")]);
        moved["base_commit"]["sha"] = json!("prod1");
        assert_eq!(r.add(&moved), None);
        assert_eq!(Range::default().add(&json!({ "message": "Server Error" })), None);
        // One commit GitHub couldn't be asked about: no list either.
        assert_eq!(r.changes(&|_| Err("HTTP 502".into())), Err("HTTP 502".into()));
        // And nothing of an unread list is in place.
        let g = GoesOut::unread("m3", "HTTP 502");
        assert!(!g.in_place() && g.lines("m3")[0].contains("couldn't read everything") && g.lines("m3")[0].contains("HTTP 502"));
    }

    /// A followed change of a release, with what is missing and what is the user's.
    fn change(number: u64, missing: &[&str], yours: &[(&str, &str)]) -> Out {
        let (missing, yours) = (missing.iter().map(|k| Point::new(k, "")).collect(), yours.iter().map(|(k, w)| Point::new(k, *w)).collect());
        Out { sha: format!("m{number}"), number, title: format!("change {number}"), whose: FOLLOWED.into(), missing, yours, ..Default::default() }
    }

    fn whose(number: u64, whose: &str, author: &str) -> Out {
        Out { whose: whose.into(), author: author.into(), ..change(number, &[], &[]) }
    }

    fn release(changes: Vec<Out>) -> GoesOut {
        GoesOut { sha: "h".into(), prod: "p".into(), changes, unread: String::new() }
    }

    #[test]
    fn its_card_says_first_whose_work_goes_out_besides() {
        let r = range("m4", &[("m1", &["prod0"], "one", "me"), ("m2", &["m1"], "two", "teammate-a"), ("m3", &["m2"], "three", "me"), ("m4", &["m3"], "a hotfix", "teammate-c")]);
        let c = r.changes(&says(vec![("m1", merge(1, "me")), ("m2", merge(2, "teammate-a")), ("m3", merge(3, "me"))])).unwrap();
        let g = goes_out("o/shop", "dev", &r, &c, &[followed(1, "m1"), Pr { review: None, ..followed(3, "m3") }], "me");
        assert_eq!(g.lines("m4"), [
            "Somebody else's change goes out with it: #2 \u{201c}change 2\u{201d} (teammate-a).",
            "A commit in it that no PR explains: m4 \u{201c}a hotfix\u{201d} (teammate-c).",
            "1 change: no agreed review.",
            "Everything else in it is in place: 1 change, reviewed and checked on dev, nothing for you to decide.",
        ]);
        assert_eq!(g.each("m4"), [
            "#2 \u{201c}change 2\u{201d} (teammate-a): somebody else's.",
            "m4 \u{201c}a hotfix\u{201d} (teammate-c): no PR explains it.",
            "#3 \u{201c}change 3\u{201d}: missing: nobody reviewed it.",
            "#1 \u{201c}change 1\u{201d}: in place.",
        ]);
        assert!(!g.in_place());
        // Read at an earlier head: it says nothing about this one.
        assert!(g.lines("m5").len() == 1 && g.lines("m5")[0].contains("still reading") && g.each("m5") == g.lines("m5"));
        // Only followed work, all in place.
        let r = range("m1", &[("m1", &["prod0"], "one", "me")]);
        let c = r.changes(&says(vec![("m1", merge(1, "me"))])).unwrap();
        let g = goes_out("o/shop", "dev", &r, &c, &[followed(1, "m1")], "me");
        assert!(g.in_place());
        assert_eq!(g.lines("m1"), ["Everything in it is in place: 1 change, reviewed and checked on dev, nothing for you to decide."]);
        // Nothing between prod and it: nothing is in place either.
        let g = GoesOut { sha: "m1".into(), ..Default::default() };
        assert!(!g.in_place() && g.lines("m1")[0].starts_with("Nothing goes out"));
    }

    /// The order on the card: others' work, what the user decides, what is missing by kind, the rest.
    #[test]
    fn missing_evidence_is_counted_and_what_is_yours_is_named() {
        let mut all: Vec<Out> = (1..=5).map(|n| change(n, &[ON_DEV], &[])).collect();
        all.extend([change(6, &[OPEN, REVIEW], &[]), change(7, &[OPEN], &[("a database migration", "a database migration (db/7.sql)")]), change(8, &[], &[]), whose(9, OTHERS, "teammate-a"), whose(10, OTHERS, "teammate-b"), whose(11, OTHERS, "teammate-a")]);
        assert_eq!(release(all.clone()).lines("h"), [
            "3 changes of others go out with it: #9, #11 (teammate-a); #10 (teammate-b).",
            "Yours to decide: #7 \u{201c}change 7\u{201d}: a database migration (db/7.sql).",
            "1 change: no agreed review.",
            "2 changes: planned checks aren't done.",
            "5 changes: nothing checked on dev after the merge.",
            "Everything else in it is in place: 1 change, reviewed and checked on dev, nothing for you to decide.",
        ]);
        assert_eq!(release(all.clone()).each("h").len(), 11);
        // One more that is the user's: no line of its own any more, but still by its number and what it is.
        all.push(change(12, &[], &[("auth", "auth (src/login.ts)"), ("auth", "auth (src/token.ts)"), (LEFT, "its plan leaves to you: the font licence")]));
        let l = release(all).lines("h");
        assert_eq!((l.len(), l[1].as_str()), (6, "Yours to decide: #7, #12 (a database migration, auth, what its plan leaves to you)."));
        // A long reason is cut on the card, never under Details.
        let long = format!("money ({})", "a longer answer may cost more, ".repeat(20));
        let g = release(vec![change(1, &[], &[("money or billing", &long)])]);
        assert!(g.lines("h")[0].chars().count() < 200 && g.lines("h")[0].ends_with("\u{2026}.") && g.each("h")[0].contains(&long), "{:?}", g.lines("h"));
    }

    /// Under what is missing: that its sessions were asked, and what they said, in their words.
    #[test]
    fn the_card_says_what_became_of_asking() {
        let with = |n: u64, state: &str, said: &str| Out { asked: Some(Asked { state: state.into(), said: said.into() }), ..change(n, &[ON_DEV], &[]) };
        let g = release(vec![with(1, "answered", "no test account on dev"), with(2, "asked", ""), with(3, "asked", ""), with(4, "ended", ""), change(5, &[ON_DEV], &[]), change(6, &[], &[])]);
        let l = g.lines("h");
        assert_eq!(l[..2], ["5 changes: nothing checked on dev after the merge.", "#1 says \u{201c}no test account on dev\u{201d}; no answer yet: #2, #3; nobody left to ask: #4."]);
        assert!(l.len() == 3 && l[2].starts_with("Everything else in it is in place: 1 change"), "{l:?}");
        let d = g.each("h");
        assert!(d[0].ends_with("missing: nothing checked on dev after the merge (answered: \u{201c}no test account on dev\u{201d})."), "{d:?}");
        assert!(d[1].ends_with("(asked, no answer yet).") && d[3].ends_with("(its session has ended: nobody can bring it any more).") && d[4].ends_with("after the merge."), "{d:?}");
        // A release with a lot of it: how many of each.
        let long = |n: u64| with(n, ["answered", "asked", "ended"][n as usize % 3], &"a long reason ".repeat(9));
        assert_eq!(release((1..=40).map(long).collect()).lines("h")[1], "Not looked at: 13 (why: Details); no answer yet: 14; nobody left to ask: 13.");
        // Closed before anybody asked.
        let g = release(vec![with(1, "closed", ""), with(2, "ended", "")]);
        assert_eq!(g.lines("h")[1], "Nobody left to ask: #2; not asked, space closed: #1.");
        assert!(g.each("h")[0].ends_with("(not asked, its space was closed)."), "{:?}", g.each("h"));
        // One answer too long for the line: it is under Details.
        let l = release(vec![with(1, "answered", &"a long reason ".repeat(9)), with(2, "asked", "")]).lines("h");
        assert_eq!(l[1], "Not looked at: #1 (why: Details); no answer yet: #2.");
        // Many answers: which ones on the card, why under Details. Nothing asked: no line.
        let l = release((1..=3).map(|n| with(n, "answered", "no time")).collect()).lines("h");
        assert_eq!(l[1], "Not looked at: #1, #2, #3 (why: Details).");
        assert_eq!(release(vec![change(1, &[ON_DEV], &[])]).lines("h").len(), 1);
    }

    #[test]
    fn the_card_has_six_lines_at_most_whatever_is_in_the_release() {
        let every: Vec<&str> = MISSING.to_vec();
        for n in [0, 1, 2, 30] {
            for strays in [vec![], vec![UNFOLLOWED], vec![NO_PR], vec![BACK], vec![UNFOLLOWED, NO_PR, BACK]] {
                for kinds in 0..=every.len() {
                    let mut all: Vec<Out> = (0..n).map(|i| whose(100 + i, OTHERS, "teammate-a")).collect();
                    all.extend(strays.iter().enumerate().map(|(i, w)| whose(200 + i as u64, w, "")));
                    all.extend((0..n).map(|i| change(300 + i, &every[..kinds], &[("auth", "auth (src/login.ts)")])));
                    all.push(change(1, &[], &[]));
                    // Of each: a third said why not, a third hasn't answered, a third has ended.
                    let states = ["answered", "asked", "ended"];
                    for (i, o) in all.iter_mut().filter(|o| !o.missing.is_empty()).enumerate() {
                        o.asked = Some(Asked { state: states[i % 3].into(), said: "why ".repeat(i % 3 * 20) });
                    }
                    let g = release(all);
                    let asked = g.asked();
                    assert_eq!(asked.is_some(), n > 0 && kinds > 0);
                    let (l, whole) = (g.lines("h"), g.each("h"));
                    assert!((1..=LINES).contains(&l.len()), "{l:?}");
                    assert_eq!(whole.len(), g.changes.len());
                    assert!(asked.is_none_or(|a| l.contains(&a) && a.chars().count() <= ASKED_LINE), "{l:?}");
                    // Nothing of it is silent on the card, and each change is by name under Details.
                    assert_eq!(l[0].contains("of others go out") || l[0].contains("Somebody else's"), n > 0, "{l:?}");
                    assert_eq!(l.iter().any(|l| l.contains("Yours to decide")), n > 0, "{l:?}");
                    assert!(n == 0 || every[..kinds].iter().all(|k| l.iter().any(|l| l.contains(k))), "{l:?}");
                    assert!(g.changes.iter().all(|o| whole.iter().any(|w| w.starts_with(&format!("#{} ", o.number)))), "{whole:?}");
                    assert!(l.last().unwrap().contains("in place: 1 change"), "{l:?}");
                }
            }
        }
        // Of thirty changes of others the card names twelve, and says how many more there are.
        let l = release((1..=30).map(|n| whose(n, OTHERS, if n == 1 { "teammate-a" } else { "teammate-b" })).collect()).lines("h");
        assert!(l.len() == 1 && l[0].starts_with("30 changes of others go out with it: #1 (teammate-a); #2, ") && l[0].ends_with("#12 (teammate-b), 18 more."), "{l:?}");
    }

    #[test]
    fn a_release_is_named_by_its_key_or_its_number_alone() {
        let release = |repo: &str, n: u64, out: bool| Pr { repo: repo.into(), number: n, head: "dev".into(), base: "main".into(), state: "open".into(), goes_out: out.then(GoesOut::default), ..Default::default() };
        let all = [release("o/shop", 9, true), release("o/web", 9, true), release("o/shop", 12, true), release("o/shop", 13, false), followed(1, "m1")];
        let got = |text: &str| find(&all, text).map(|(p, _)| p.key()).map_err(|e| e.to_string());
        assert_eq!((got("o/shop#9"), got("#12")), (Ok("o/shop#9".into()), Ok("o/shop#12".into())));
        for (text, why) in [("#9", "more than one release"), ("#13", "hasn't read yet"), ("#1", "no open release PR"), ("#77", "doesn't know"), ("the release", "give the release PR")] {
            assert!(got(text).is_err_and(|e| e.contains(why)), "{text}: {:?}", got(text));
        }
    }

    /// What the card would have said of real releases, from GitHub's answers and the store, both read
    /// at run time: RELEASES_JSON (repo → landings, each with its commits and GitHub's answers),
    /// PRS_JSON, ME. The store is as it is today, so a check reported since counts.
    #[test]
    #[ignore = "reads real data"]
    fn real_releases() {
        let (prs, me) = real_landings(|_| {}, |repo, l, kind| println!("LANDING {}", json!({ "repo": repo, "at": l["at"], "kind": kind })), |repo, l, own, g, prs, me| {
            let known = prs.iter().any(|p| p.repo == repo && Some(p.number) == own["number"].as_u64());
            println!("\n{repo}#{} {}", own["number"], l["at"].as_str().unwrap_or(""));
            g.lines(&g.sha).iter().for_each(|l| println!("  {l}"));
            println!("LANDING {}", json!({ "lines": g.lines(&g.sha), "repo": repo, "at": l["at"], "kind": "release", "number": own["number"], "mine": own["author"] == me, "known": known, "in_place": g.in_place(), "goes_out": g }));
        });
        println!("{} PRs in the store of {me}", prs.len());
    }

    /// Each landing on prod in RELEASES_JSON, with the store as `change` leaves each PR of it: `other` gets the ones that are no release PR, `release`
    /// each release with its PR as GitHub has it, what went out with it, the store and whose it is.
    pub fn real_landings(change: impl Fn(&mut Pr), other: impl Fn(&str, &Value, &str), mut release: impl FnMut(&str, &Value, &Value, GoesOut, &[Pr], &str)) -> (Vec<Pr>, String) {
        let read = |k: &str| std::fs::read_to_string(std::env::var(k).unwrap()).unwrap();
        let (all, me): (Value, String) = (serde_json::from_str(&read("RELEASES_JSON")).unwrap(), std::env::var("ME").unwrap());
        let mut prs: Vec<Pr> = serde_json::from_value(serde_json::from_str::<Value>(&read("PRS_JSON")).unwrap()["prs"].clone()).unwrap();
        prs.iter_mut().for_each(change);
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let commit = |c: &Value| Commit { sha: s(&c["sha"]), parents: c["parents"].as_array().unwrap().iter().map(s).collect(), subject: s(&c["subject"]), author: s(&c["author"]) };
        for (repo, v) in all["repos"].as_object().unwrap() {
            for l in v["landings"].as_array().unwrap() {
                let own = l["prs"].as_array().into_iter().flatten().find(|p| p["is_merge"] == true);
                let (Some(own), Some(commits)) = (own, l["range"].as_array()) else {
                    other(repo, l, "straight push");
                    continue;
                };
                // As the card has it: only a PR from a dev branch is a release.
                if !crate::releases::ReleasePr::is_release(own["head"].as_str().unwrap(), own["base"].as_str().unwrap()) {
                    other(repo, l, "from another branch");
                    continue;
                }
                let r = Range { prod: s(&l["parents"][0]), head: s(&l["parents"][1]), total: commits.len() as u64, commits: commits.iter().map(commit).collect() };
                let of = |sha: &str| -> Result<Option<Merge>, String> {
                    let a = l["answers"][sha].as_array().ok_or(format!("no answer for {sha}"))?;
                    Ok(a.iter().find(|p| p["is_merge"] == true && p["merged"] == true).map(|p| Merge { number: p["number"].as_u64().unwrap(), title: s(&p["title"]), url: s(&p["url"]), author: s(&p["author"]), base: s(&p["base"]) }))
                };
                let g = match r.changes(&of) {
                    Ok(c) => goes_out(repo, own["head"].as_str().unwrap(), &r, &c, &prs, &me),
                    Err(e) => GoesOut::unread(&r.head, &e),
                };
                release(repo, l, own, g, &prs, &me);
            }
        }
        (prs, me)
    }
}
