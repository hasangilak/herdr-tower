//! What a change still lacks before prod should have it, asked of its session
//! (`docs/quiet-tower.md`, "What goes out with a release").
//!
//! A release's card says what is missing (`crate::to_prod::missing`). Most of
//! that its session can bring: a look on dev, a planned check nobody ran. It
//! is asked as soon as its change is on dev (`due`), while it still knows the
//! work, and not when the release comes: the card never waits for an answer.
//!
//! - **Once per change** (`ForProd::asked_ms`), several of one session in one
//!   note. What its session was asked to run on dev already
//!   (`into_dev::step`) isn't asked again.
//! - **Any answer is one.** "I didn't check that" (`not-run`, with why) is
//!   shown on the card just so, and asked no more. As evidence counts what
//!   says what was seen; a bare yes is refused (`shows`).
//! - **A look on dev** (`ForProd::look`) is no planned check: those may all
//!   have run before the merge, which says nothing of dev, and one that wasn't
//!   done holds neither a plan's stage nor its space.
//!
//! This file is the part without side effects; `daemon::prod_ask` sends it.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::into_dev::{self, Follow, OnDev};
use crate::prs::Pr;
use crate::prscore::{self, Check};
use crate::to_prod::{self, ON_DEV, OPEN, UNPLANNED};

/// The look on dev after the merge, as `tower validate <pr> dev …` names it.
pub const LOOK: &str = "dev";
/// Begins the queue's key of such a note; whom it is for and when it was queued follow.
pub const KEY: &str = "for-prod:";
/// Asked at most this long after its merge. (Later only while an open release has it.)
pub const WITHIN_MS: u64 = 24 * 60 * 60_000;
/// How long after its merge a bug space stays open for the look on dev.
pub const STAYS_MS: u64 = 45 * 60_000;

/// What the tower asked about a merged PR on its way to prod, and what came back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForProd {
    /// When its session was asked (0: it wasn't), and the note that did (the
    /// queue's key: one that has to be sent again asks for the same).
    pub asked_ms: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The look on dev, as it was last reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look: Option<Check>,
}

/// What became of asking, for a change that still lacks something.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// `asked` (no answer yet), `answered` (`said`), or `ended`: its session
    /// is gone, and nobody can bring it any more.
    pub state: String,
    /// What was said instead of evidence, in its words.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub said: String,
}

impl Asked {
    /// Beside what is missing, under the card's Details.
    pub fn words(&self) -> String {
        match self.state.as_str() {
            ANSWERED => format!("its session: \u{201c}{}\u{201d}", self.said),
            ENDED => "its session has ended: nobody can bring it any more".into(),
            _ => "asked, no answer yet".into(),
        }
    }
}

pub const ASKED: &str = "asked";
pub const ANSWERED: &str = "answered";
pub const ENDED: &str = "ended";

/// Where a merged PR is, as the release track has it (`daemon::prod_ask`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub on_dev: OnDev,
    /// Its repo has releases: from a dev branch into a prod one.
    pub ships: bool,
    /// An open one has it.
    pub going: bool,
    /// Prod has it.
    pub released: bool,
    /// Its dev is broken: what is seen there says nothing of it.
    pub broken: bool,
}

fn merged(pr: &Pr) -> Option<u64> {
    pr.merged_ms.filter(|_| pr.state == "merged" && prscore::is_dev(&pr.base))
}

pub fn look(pr: &Pr) -> Option<&Check> {
    pr.for_prod.as_ref()?.look.as_ref()
}

/// Its look on dev showed that it works.
pub fn seen(pr: &Pr) -> bool {
    look(pr).is_some_and(|c| c.passed() && !c.proof.trim().is_empty())
}

/// Nobody has said anything of it: planned, or marked not run by the tower
/// itself when its session's turn on the PR ended (`Validation::finished`: by nobody).
fn unsaid(c: &Check) -> bool {
    c.status == prscore::PLANNED || c.status == prscore::NOT_RUN && c.by.is_empty()
}

/// What of `pr` only its session can say, and hasn't: whether it looked on
/// dev, and its planned checks without any result. None: nothing lacks, or
/// what does isn't its to bring (a review), or it was seen to fail.
fn wants(pr: &Pr) -> Option<(bool, Vec<&Check>)> {
    let lacks = to_prod::missing(pr);
    if !lacks.iter().any(|p| [OPEN, UNPLANNED, ON_DEV].contains(&p.kind.as_str())) || lacks.iter().any(|p| p.kind == to_prod::FAILED) {
        return None;
    }
    let checks = || pr.validation.iter().flat_map(|v| v.checks.iter());
    // Asked for its checks on dev, it has said what there is to say of dev.
    let look = look(pr).is_none() && pr.follow.is_none() && !checks().any(|c| c.on_dev() && c.passed());
    let left: Vec<&Check> = checks().filter(|c| !c.on_dev() && (unsaid(c) || c.passed() && c.proof.trim().is_empty())).collect();
    (look || !left.is_empty()).then_some((look, left))
}

/// Whether there is something to ask the session of `pr` now, asked before or not.
fn open(pr: &Pr, at: &Place, now: u64) -> bool {
    let Some(merged) = merged(pr) else { return false };
    let since = now.saturating_sub(merged);
    let there = match at.on_dev {
        OnDev::Yes => true,
        OnDev::Unknown => since >= into_dev::UNSEEN_MS,
        OnDev::NotYet => false,
    };
    there && at.ships && !at.released && !at.broken && (at.going || since < WITHIN_MS) && !pr.session.trim().is_empty() && !into_dev::owing(pr) && wants(pr).is_some()
}

/// The note that asked about `pr`, if one did.
pub fn asked_in(pr: &Pr) -> Option<&str> {
    pr.for_prod.as_ref().filter(|f| f.asked_ms > 0).map(|f| f.note.as_str())
}

/// Whether the note `key` asks about `pr`: nobody was asked yet, or it was
/// this very note, which goes in only now or has to be sent again.
pub fn asks(pr: &Pr, key: &str, at: &Place, now: u64) -> bool {
    asked_in(pr).is_none_or(|note| note == key) && open(pr, at, now)
}

/// A bug space whose fix is in dev stays open a while for `pr`: its session
/// is asked soon, or was and may still answer.
pub fn settling(pr: &Pr, now: u64) -> bool {
    merged(pr).is_some_and(|at| now.saturating_sub(at) < STAYS_MS) && !pr.session.trim().is_empty() && wants(pr).is_some()
}

/// What came of asking, for the card. None: nothing lacks that a session
/// brings, or nobody was asked yet. `ended`: its session is gone.
pub fn asked(pr: &Pr, ended: impl FnOnce() -> bool) -> Option<Asked> {
    let kinds = to_prod::missing(pr);
    if !kinds.iter().any(|p| [OPEN, UNPLANNED, ON_DEV].contains(&p.kind.as_str())) {
        return None;
    }
    let of = |state: &str, said: String| Some(Asked { state: state.into(), said });
    // In its own words, since the merge: why it didn't look, or didn't run a check there.
    let unrun = look(pr).into_iter().chain(pr.validation.iter().flat_map(|v| v.checks.iter()));
    let after = |c: &&Check| c.status == prscore::NOT_RUN && (c.id == LOOK || !unsaid(c)) && !c.proof.trim().is_empty() && c.at_ms.zip(pr.merged_ms).is_some_and(|(at, merged)| at >= merged);
    if let Some(c) = unrun.filter(after).max_by_key(|c| (c.id == LOOK, c.at_ms)) {
        return of(ANSWERED, crate::agenda::clip(c.proof.trim(), 200));
    }
    if ended() {
        return of(ENDED, String::new());
    }
    // It looked, and what is left are checks it said nothing of.
    if look(pr).is_some() {
        return None;
    }
    let was = pr.for_prod.as_ref().is_some_and(|f| f.asked_ms > 0) || pr.follow.as_ref().is_some_and(|f| matches!(f.state.as_str(), "asked" | "handed"));
    if was { of(ASKED, String::new()) } else { None }
}

/// The note to a session about its changes `prs`, all of them on dev.
pub fn note(prs: &[&Pr], tower: &str) -> String {
    let names: Vec<String> = prs.iter().map(|p| format!("PR #{} ({})", p.number, p.repo)).collect();
    let (are, them, goes) = if prs.len() == 1 { ("is", "it", "goes") } else { ("are", "them", "go") };
    let mut out = format!(
        "[tower] {} {are} on dev now. Before {} {goes} to production, the user's release card says what was seen of {them} there. Look once at what you changed, and only look: no new code, no deploy, no data or settings that others use. Report what you saw, not that it works:",
        names.join(", "),
        if prs.len() == 1 { "it" } else { "they" },
    );
    for p in prs {
        let (look, left) = wants(p).unwrap_or_default();
        let cmd = format!("{tower} validate {}", p.key());
        let says = "passed|failed|not-run --evidence \"<what you saw: output, a screenshot's path, a log line>\"";
        if look {
            out.push_str(&format!("\n- {cmd} {LOOK} {says}"));
        }
        if !left.is_empty() {
            let names: Vec<String> = left.iter().map(|c| if c.id == c.what { format!("\"{}\"", c.what) } else { format!("{} {}", c.id, c.what) }).collect();
            out.push_str(&format!("\n- PR #{} has checks without a result; those you can run now: {cmd} \"<check>\" {says}: {}", p.number, names.join("; ")));
        }
    }
    out.push_str("\nIf you didn't or can't look, say so: not-run with the reason is a full answer. You are asked this once.");
    out
}

/// Words that say it is fine and nothing of what was seen.
const YES: &[&str] = &[
    "a", "all", "and", "as", "checked", "confirmed", "correct", "correctly", "dev", "did", "done", "everything", "expected", "fine", "good", "great", "i", "in", "is", "it", "its", "just", "looked", "looks", "no", "ok", "okay", "on",
    "passed", "passes", "perfect", "perfectly", "problems", "saw", "seen", "successfully", "tested", "that", "the", "there", "this", "true", "validated", "verified", "well", "with", "without", "work", "worked", "working", "works", "yes", "alles",
    "auf", "das", "es", "funktioniert", "geht", "geprüft", "getestet", "gut", "ist", "ja", "läuft", "passt",
];

/// Whether `proof` says anything beyond that it works. (A floor, no judge:
/// one word more passes. The card shows nobody's words as proof.)
pub fn shows(proof: &str) -> bool {
    proof.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).any(|w| !YES.contains(&w.to_lowercase().as_str()))
}

/// `tower validate <pr> dev …` is the look on dev: once it is merged into
/// dev, unless a check of it that runs there has that very name.
pub fn is_look(pr: &Pr, check: &str) -> bool {
    merged(pr).is_some() && check.trim().eq_ignore_ascii_case(LOOK) && !pr.validation.iter().flat_map(|v| v.checks.iter()).any(|c| c.on_dev() && c.id.eq_ignore_ascii_case(LOOK))
}

/// The look on dev of `pr`, reported: the newest counts. One that failed is
/// dev broken by it, and followed until it works or is reverted, as a planned
/// check that fails there is (`into_dev::step`).
pub fn report(pr: &mut Pr, status: &str, proof: &str, by: &str, now: u64) -> Result<()> {
    let (status, proof) = prscore::reported(status, proof)?;
    let key = pr.key();
    if merged(pr).is_none() {
        bail!("{key} isn't merged into dev: there is nothing of it to see there yet");
    }
    if status == prscore::AFTER {
        bail!("{key} is merged: look at it on dev now, and report it passed, failed or not-run");
    }
    if status == prscore::PASSED && !shows(proof) {
        bail!("say what you saw on dev (output, a screenshot's path, a log line): that it works shows nothing. If you didn't look, report not-run and why");
    }
    // It was seen broken: silence doesn't mend it. (Its space's tower, which has it by then, may settle it so.)
    let handed = pr.follow.as_ref().is_some_and(|f| f.state == "handed");
    if status == prscore::NOT_RUN && !handed && look(pr).is_some_and(|c| c.status == prscore::FAILED) {
        bail!("it failed on dev when it was looked at: fix or revert it, then report what is there now");
    }
    let look = Check { id: LOOK.into(), what: "It works on dev".into(), how: "a look at it on dev".into(), when: prscore::AFTER.into(), status: status.into(), proof: proof.chars().take(2_000).collect(), by: by.into(), at_ms: Some(now), ..Default::default() };
    pr.for_prod.get_or_insert_with(Default::default).look = Some(look);
    if status == prscore::FAILED && !pr.follow.as_ref().is_some_and(Follow::open) {
        pr.follow = Some(Follow { state: "asked".into(), since_ms: now.saturating_sub(1), ..Default::default() });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::into_dev::Step;
    use crate::prscore::Validation;
    use crate::to_prod::{FAILED, REVIEW, missing, tests::followed};

    const MERGED: u64 = 1_000_000;
    const MIN: u64 = 60_000;
    pub const PLACE: Place = Place { on_dev: OnDev::Yes, ships: true, going: false, released: false, broken: false };

    /// A note nobody has had yet asks about it.
    fn due(p: &Pr, at: &Place, now: u64) -> bool {
        asks(p, "for-prod:new", at, now)
    }

    fn check(id: &str, status: &str, at_ms: Option<u64>) -> Check {
        Check { id: id.into(), what: format!("shows {id}"), status: status.into(), by: if at_ms.is_some() { "t1".into() } else { String::new() }, proof: if at_ms.is_some() { format!("output of {id}") } else { String::new() }, at_ms, ..Default::default() }
    }

    /// Merged and reviewed; its one planned check ran before the merge, so nothing is known of dev.
    pub fn unseen(number: u64) -> Pr {
        let mut p = followed(number, &format!("m{number}"));
        p.validation = Some(Validation { checks: vec![check("c1", prscore::PASSED, Some(MERGED - 10))], ..Default::default() });
        p
    }

    fn kinds(p: &Pr) -> Vec<String> {
        missing(p).into_iter().map(|p| p.kind).collect()
    }

    /// Every planned check ran before the merge: until now nobody could say afterwards that it works on dev.
    #[test]
    fn a_look_on_dev_after_the_merge_counts() {
        let mut p = unseen(1);
        assert_eq!(kinds(&p), [ON_DEV]);
        assert!(is_look(&p, "dev") && is_look(&p, " Dev "));
        report(&mut p, "passed", "GET /search on dev answers 200 with 12 hits", "t1", MERGED + 5).unwrap();
        assert_eq!(kinds(&p), [""; 0]);
        // It holds nothing: no check of its plan, nothing to follow on dev.
        assert!(p.validation.as_ref().unwrap().checks.len() == 1 && p.follow.is_none() && !into_dev::owing(&p));
        // Nor were any checks planned at all.
        let mut p = Pr { validation: None, ..unseen(1) };
        assert_eq!(kinds(&p), [UNPLANNED]);
        report(&mut p, "passed", "the list shows 3 rows", "t1", MERGED + 5).unwrap();
        assert_eq!(kinds(&p), [""; 0]);
        // It says nothing for a review that is missing, nor for a planned check nobody ran.
        let mut p = Pr { review: None, ..unseen(1) };
        p.validation.as_mut().unwrap().checks.push(check("c2", prscore::PLANNED, None));
        report(&mut p, "passed", "the list shows 3 rows", "t1", MERGED + 5).unwrap();
        assert_eq!(kinds(&p), [REVIEW, OPEN]);
    }

    #[test]
    fn only_what_was_seen_counts_and_only_after_the_merge() {
        let mut p = unseen(1);
        for yes in ["works", "Yes, it works on dev.", "Tested, everything as expected", "läuft, passt", "\u{2713}"] {
            assert!(report(&mut p, "passed", yes, "t1", MERGED + 5).is_err(), "{yes}");
        }
        assert!(report(&mut p, "passed", "", "t1", MERGED + 5).is_err() && report(&mut p, "after-merge", "later", "t1", MERGED + 5).is_err());
        assert!(look(&p).is_none(), "nothing refused is kept");
        for seen in ["200 OK", "/tmp/dev-search.png", "the badge says 3", "12 passed; 0 failed"] {
            assert!(shows(seen), "{seen}");
        }
        // Not merged, or not into dev: there is nothing to look at.
        for mut p in [Pr { state: "open".into(), merged_ms: None, ..unseen(1) }, Pr { base: "main".into(), ..unseen(1) }] {
            assert!(!is_look(&p, "dev") && report(&mut p, "passed", "200 OK", "t1", MERGED + 5).is_err());
            assert!(p.for_prod.is_none());
        }
        // A planned check for dev that has this name is that check; one from before the merge isn't in the way.
        let mut p = unseen(1);
        p.validation.as_mut().unwrap().checks.push(check("dev", prscore::PASSED, Some(MERGED - 5)));
        assert!(is_look(&p, "dev"));
        p.validation.as_mut().unwrap().checks[1].when = prscore::AFTER.into();
        assert!(!is_look(&p, "dev"));
    }

    /// "I didn't check that" is an answer: it stands on the card, holds nothing, and nobody asks again.
    #[test]
    fn not_looked_is_a_full_answer() {
        let mut p = unseen(1);
        assert_eq!(asked(&p, || false), None, "nobody was asked yet");
        assert_eq!(asked(&p, || true).unwrap().state, ENDED);
        assert!(due(&p, &PLACE, MERGED + MIN));
        p.for_prod = Some(ForProd { asked_ms: MERGED + MIN, note: "for-prod:1".into(), look: None });
        assert_eq!(asked(&p, || false).unwrap().state, ASKED);
        report(&mut p, "not-run", "no test account on dev", "t1", MERGED + 2 * MIN).unwrap();
        assert_eq!(kinds(&p), [ON_DEV], "it is still missing");
        assert_eq!(asked(&p, || true), Some(Asked { state: ANSWERED.into(), said: "no test account on dev".into() }), "also once it has ended");
        assert!(!due(&p, &PLACE, MERGED + 3 * MIN) && !settling(&p, MERGED + 3 * MIN) && !into_dev::owing(&p) && p.follow.is_none());
        // What it said of a check before the merge is no answer to this.
        let mut p = unseen(1);
        p.validation.as_mut().unwrap().checks.push(check("c2", prscore::NOT_RUN, Some(MERGED - 5)));
        assert_eq!(asked(&p, || false), None);
        // The tower's own words about its checks on dev aren't the session's.
        let mut p = unseen(1);
        p.validation.as_mut().unwrap().checks.push(Check { when: prscore::AFTER.into(), ..check("c2", prscore::AFTER, None) });
        p.follow = Some(Follow { state: "handed".into(), why: "its checks on dev have no result yet".into(), ..Default::default() });
        assert_eq!(asked(&p, || false), Some(Asked { state: ASKED.into(), said: String::new() }));
        p.validation.as_mut().unwrap().checks[1] = Check { when: prscore::AFTER.into(), ..check("c2", prscore::NOT_RUN, Some(MERGED + 5)) };
        assert_eq!(asked(&p, || false).unwrap().said, "output of c2");
        // Nothing lacks that it could bring.
        assert_eq!(asked(&Pr { review: None, ..followed(1, "m1") }, || true), None);
    }

    /// Seen broken there, dev is broken by it: followed as a planned check that fails is.
    #[test]
    fn a_look_that_failed_is_followed_until_it_works() {
        let mut p = unseen(1);
        report(&mut p, "failed", "500 on /search", "t1", MERGED + 5).unwrap();
        assert_eq!(kinds(&p), [FAILED]);
        assert!(missing(&p)[0].what.contains("500 on /search"));
        assert!(into_dev::owing(&p) && !due(&p, &PLACE, MERGED + MIN) && asked(&p, || true).is_none());
        let (f, step) = into_dev::step(&p, OnDev::Yes, "tower", MERGED + 6);
        assert!(f.state == "fixing" && matches!(&step, Step::Tell(t) if t.contains("500 on /search") && t.contains("gh pr revert")), "{f:?} {step:?}");
        p.follow = Some(f);
        assert!(report(&mut p, "not-run", "no time", "t1", MERGED + 7).is_err(), "silence doesn't mend it");
        report(&mut p, "passed", "/search answers 200 since #2", "t1", MERGED + 8).unwrap();
        let (f, _) = into_dev::step(&p, OnDev::Yes, "tower", MERGED + 9);
        assert_eq!((kinds(&p).len(), f.state.as_str()), (0, "done"));
        p.follow = Some(f);
        // Its space's tower, which has it by then, may settle it.
        report(&mut p, "failed", "500 again", "t1", MERGED + 10).unwrap();
        assert_eq!(p.follow.as_ref().unwrap().state, "asked", "it came back: followed again");
        p.follow = Some(Follow { state: "handed".into(), ..Default::default() });
        report(&mut p, "not-run", "the page is gone from dev", "t9", MERGED + 11).unwrap();
        assert!(into_dev::owed(&p).is_empty());
    }

    #[test]
    fn it_is_asked_once_and_only_when_it_can_answer() {
        let now = MERGED + 20 * MIN;
        let p = unseen(1);
        assert!(due(&p, &PLACE, now));
        // Each of these alone keeps it from being asked.
        for (why, at) in [
            ("dev doesn't have it yet", Place { on_dev: OnDev::NotYet, ..PLACE }),
            ("its repo has no releases", Place { ships: false, ..PLACE }),
            ("prod has it", Place { released: true, ..PLACE }),
            ("dev is broken", Place { broken: true, ..PLACE }),
        ] {
            assert!(!due(&p, &at, now), "{why}");
        }
        let with = |f: &dyn Fn(&mut Pr)| {
            let mut p = unseen(1);
            f(&mut p);
            p
        };
        for (why, p) in [
            ("no session followed it", with(&|p| p.session = " ".into())),
            ("it is open", with(&|p| p.state = "open".into())),
            ("it went elsewhere", with(&|p| p.base = "feature".into())),
            ("it was asked", with(&|p| p.for_prod = Some(ForProd { asked_ms: 1, ..Default::default() }))),
            ("only a review is missing", Pr { review: None, ..followed(1, "m1") }),
            ("nothing is missing", followed(1, "m1")),
            ("a planned check failed", with(&|p| p.validation.as_mut().unwrap().checks.push(check("c2", prscore::FAILED, Some(MERGED - 5))))),
            ("its checks on dev are asked for already", with(&|p| p.validation.as_mut().unwrap().checks.push(Check { when: prscore::AFTER.into(), ..check("c2", prscore::AFTER, None) }))),
            ("those it had were asked for, and it said why they didn't run", with(&|p| {
                p.validation.as_mut().unwrap().checks.push(Check { when: prscore::AFTER.into(), ..check("c2", prscore::NOT_RUN, Some(MERGED + 5)) });
                p.follow = Some(Follow { state: "done".into(), ..Default::default() });
            })),
        ] {
            assert!(!due(&p, &PLACE, now), "{why}");
        }
        // Deploys nobody sees: after a quarter of an hour it asks anyway.
        let unknown = Place { on_dev: OnDev::Unknown, ..PLACE };
        assert!(!due(&p, &unknown, MERGED + 14 * MIN) && due(&p, &unknown, MERGED + 15 * MIN));
        // An old one only while a release has it: switched on, it doesn't ask about everything of before.
        assert!(!due(&p, &PLACE, MERGED + WITHIN_MS) && due(&p, &Place { going: true, ..PLACE }, MERGED + WITHIN_MS));
        // A planned check nobody ran is asked for with the look; one it said why it didn't run isn't.
        let p = with(&|p| p.validation.as_mut().unwrap().checks.extend([check("c2", prscore::PLANNED, None), check("c3", prscore::NOT_RUN, Some(MERGED - 5))]));
        let said = note(&[&p], "tower");
        assert!(due(&p, &PLACE, now) && said.contains("c2 shows c2") && !said.contains("c3"), "{said}");
        // The tower marks what its session never reported "not run" itself: that is no answer of the session's.
        let marked = |at: u64| with(&|p| p.validation.as_mut().unwrap().checks.push(Check { by: String::new(), ..check("c4", prscore::NOT_RUN, Some(at)) }));
        assert!(note(&[&marked(MERGED - 5)], "tower").contains("c4 shows c4"));
        assert_eq!(asked(&marked(MERGED + 5), || false), None, "nor on the card");
        // Seen on dev already, by a check of its plan: only the one without a result is asked for.
        let p = with(&|p| p.validation.as_mut().unwrap().checks.extend([check("c2", prscore::PLANNED, None), Check { when: prscore::AFTER.into(), ..check("c3", prscore::PASSED, Some(MERGED + 5)) }]));
        let said = note(&[&p], "tower");
        assert!(due(&p, &PLACE, now) && said.contains("c2 shows c2") && !said.contains("#1 dev "), "{said}");
        // One failed and one wasn't run: that is for a repair, no question of what was seen.
        assert!(!due(&with(&|p| p.validation.as_mut().unwrap().checks.extend([check("c2", prscore::PLANNED, None), check("c3", prscore::FAILED, Some(MERGED - 5))])), &PLACE, now));
    }

    /// A note that has to be sent again asks for the same; another note doesn't.
    #[test]
    fn the_same_note_may_ask_again() {
        let mut p = unseen(1);
        assert!(asks(&p, "for-prod:7", &PLACE, MERGED + MIN));
        p.for_prod = Some(ForProd { asked_ms: MERGED + MIN, note: "for-prod:7".into(), look: None });
        assert!(asks(&p, "for-prod:7", &PLACE, MERGED + 2 * MIN) && !asks(&p, "for-prod:8", &PLACE, MERGED + 2 * MIN));
        report(&mut p, "passed", "3 rows", "t1", MERGED + 5).unwrap();
        assert!(!asks(&p, "for-prod:7", &PLACE, MERGED + 2 * MIN));
    }

    #[test]
    fn one_note_names_every_change_and_what_it_asks() {
        let (a, b) = (unseen(1), unseen(2));
        let one = note(&[&a], "tower");
        assert!(one.starts_with("[tower] PR #1 (o/shop) is on dev now. Before it goes to production"), "{one}");
        assert_eq!(one.matches("tower validate o/shop#1 dev passed|failed|not-run").count(), 1);
        let two = note(&[&a, &b], "tower");
        assert!(two.contains("PR #1 (o/shop), PR #2 (o/shop) are on dev now. Before they go to production"), "{two}");
        assert!(two.contains("validate o/shop#1 dev") && two.contains("validate o/shop#2 dev") && two.contains("not-run with the reason is a full answer"), "{two}");
    }

    #[test]
    fn a_bug_space_stays_a_while_for_it() {
        let p = unseen(1);
        assert!(settling(&p, MERGED + MIN) && !settling(&p, MERGED + STAYS_MS));
        assert!(!settling(&followed(1, "m1"), MERGED + MIN) && !settling(&Pr { session: String::new(), ..p }, MERGED + MIN));
    }
}
