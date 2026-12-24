//! The Claude Code watch in the daemon (`crate::claude_code`): every few
//! minutes, on a thread of its own at background priority, whether the
//! newest installed Claude Code changed; when it did, what of the update
//! may touch the tower, on one card per version.
//!
//! - **The first look** records the newest version and raises nothing.
//! - **A newer version**: its changelog lines since the last one read, and
//!   the text new in its binary, matched against what the tower reads. One
//!   card (`Decisions::offer_claude_code`) when anything matches; none
//!   when nothing does.
//! - **A lagging changelog** (it often has no section yet for the newest
//!   version) is fetched again every `claude_code::REFETCH_MS` until it
//!   has it. Its lines go onto the version's card while it is open (the
//!   same card, changed in place); once it is answered or dismissed, they
//!   are a card of their own.
//! - Nothing here asks a model anything: a release costs the user no usage.

use std::path::Path;
use std::time::Duration;

use super::decisions::Decisions;
use crate::claude_code::{self as cc, Found, Seen, World};

/// How often the installed versions are looked at.
pub const EVERY: Duration = Duration::from_secs(10 * 60);
/// The first look after the daemon starts.
pub const FIRST: Duration = Duration::from_secs(3 * 60);
/// A version written this recently is left until it is whole.
pub const SETTLE: Duration = Duration::from_secs(2 * 60);

/// Watches Claude Code's versions (not in a test daemon; `[claude_code] watch = false` turns it off).
pub fn start(decisions: Decisions) {
    if super::watch::test_daemon() {
        return;
    }
    let spawned = std::thread::Builder::new().name("claude-code-watch".into()).spawn(move || {
        background();
        std::thread::sleep(FIRST);
        loop {
            if crate::config::Config::live().claude_code.watch {
                let w = World {
                    installed: cc::installed(&cc::versions_dir(), SETTLE),
                    changelog: &cc::fetch_changelog,
                    text: &cc::text_of,
                    now: crate::history::now_ms(),
                };
                check(&cc::state_path(), &decisions, &w);
            }
            std::thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        eprintln!("[claude-code] the watch couldn't start: {e:#}");
    }
}

/// This thread at background priority: its reads of a binary and its
/// matching wait for everything else.
fn background() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes this thread's own priority, nothing else.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG);
    }
}

/// One look (`claude_code::look`) with what it keeps at `path`: its card
/// raised or changed. The card's id, when one was.
pub fn check(path: &Path, decisions: &Decisions, w: &World) -> Option<String> {
    let mut seen = Seen::load(path);
    let had = seen.clone();
    let raised = match cc::look(&mut seen, w) {
        Found::Nothing => None,
        Found::First(v) => {
            eprintln!("[claude-code] {v} is the newest Claude Code installed: noted, nothing raised the first time");
            None
        }
        Found::Update(r) => match cc::card(&r, false) {
            Some(c) => {
                let raised = decisions.offer_claude_code(&r.to, c).map(|(id, _)| id);
                if let Some(id) = &raised {
                    eprintln!("[claude-code] {id}: Claude Code {}: {} changes may touch the tower", r.to, r.changes.len());
                }
                raised
            }
            None => {
                eprintln!("[claude-code] Claude Code {}: nothing in it touches the tower", r.to);
                None
            }
        },
        Found::Late(r) => {
            // Its card still open: the same card, with them. Over: a card of their own.
            let open = !seen.card.is_empty() && decisions.get(&seen.card).is_some_and(|d| d.closed_ms.is_none());
            let card = match (&seen.report, open) {
                (Some(all), true) => cc::card(all, false),
                _ => cc::card(&r, true),
            };
            let raised = card.and_then(|c| decisions.offer_claude_code(&r.to, c).map(|(id, _)| id));
            if let Some(id) = &raised {
                eprintln!("[claude-code] {id}: {}'s changelog came: {} more changes may touch the tower", r.to, r.changes.len());
            }
            raised
        }
    };
    if let Some(id) = &raised {
        seen.card = id.clone();
    }
    if seen != had
        && let Err(e) = seen.save(path)
    {
        eprintln!("[claude-code] {} wasn't written: {e:#}", path.display());
    }
    raised
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use anyhow::Result;

    use super::*;
    use crate::decisions::{CLAUDE_CODE_KEY, CLAUDE_CODE_WHY, Kind};

    const LOG: &str = "# Changelog\n\n## 9.4.12\n\n- Mended the usage limit notice showing twice\n- Added a garden view\n\n## 9.4.10\n\n- Added emoji to the banner\n";
    const LOG_NOTHING: &str =
        "# Changelog\n\n## 9.4.14\n\n- Added a garden view\n\n## 9.4.12\n\n- Mended the usage limit notice showing twice\n";

    fn decisions(dir: &Path) -> Decisions {
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        Decisions::at(shared, dir.join("decisions.json"))
    }

    fn installed(vs: &[&str]) -> Vec<(cc::Version, PathBuf)> {
        vs.iter().map(|v| (cc::Version::parse(v).unwrap(), PathBuf::from(format!("/v/{v}")))).collect()
    }

    /// Each version's invented text: 9.4.12 turned a key hint lower case; 9.4.14 changed nothing the tower reads.
    fn text(p: &Path) -> Result<String> {
        Ok(match p.file_name().and_then(|n| n.to_str()).unwrap_or("") {
            "9.4.12" | "9.4.14" => "aaaaaaaaaaaaa\nHit esc to cancel this one\nA garden for each of you\n",
            _ => "aaaaaaaaaaaaa\nPress Esc to cancel this one\nA garden for all\n",
        }
        .to_string())
    }

    #[test]
    fn one_card_per_version_and_none_when_nothing_matches() {
        let dir = std::env::temp_dir().join(format!("tower-cc-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (d, state) = (decisions(&dir), dir.join("claude-code.json"));
        let log = || Ok(LOG.to_string());
        let w = |vs: &[&str], log: &dyn Fn() -> Result<String>, now: u64| -> Option<String> {
            check(&state, &d, &World { installed: installed(vs), changelog: log, text: &text, now })
        };
        // The first look: recorded, no card.
        assert_eq!(w(&["9.4.9"], &log, 1), None);
        assert_eq!(Seen::load(&state).version, "9.4.9");
        assert_eq!(d.list(None, false)["count"], 0);
        // 9.4.12: one card for it.
        let id = w(&["9.4.9", "9.4.12"], &log, 2).expect("a card");
        let card = d.get(&id).unwrap();
        assert_eq!(
            (card.kind, card.why.as_str(), card.key.as_str()),
            (Kind::Choice, CLAUDE_CODE_WHY, &*format!("{CLAUDE_CODE_KEY}9.4.12"))
        );
        assert_eq!(card.title, "Claude Code 9.4.12: 2 changes may touch the tower");
        assert!(card.read().contains("esc to cancel") && card.read().contains("usage limit notice"), "{}", card.read());
        assert!(!crate::gist::needed(&card) && !crate::gist::prose(&card), "no model call for it");
        assert_eq!(crate::decisions::rule_for(card.kind, &card.why, &card.title, None, "Look into it"), None, "never made a rule");
        assert!(!card.raised_by_a_brain());
        // Looked again: the same version, nothing more.
        assert_eq!(w(&["9.4.9", "9.4.12"], &log, 3), None);
        assert_eq!(d.list(None, false)["count"], 1);
        // 9.4.14, whose changes touch nothing the tower reads: no card.
        let nothing = || Ok(LOG_NOTHING.to_string());
        assert_eq!(w(&["9.4.9", "9.4.12", "9.4.14"], &nothing, 4), None);
        assert_eq!(d.list(None, false)["count"], 1);
        assert_eq!(Seen::load(&state).version, "9.4.14");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_changelog_joins_an_open_card_or_is_a_card_of_its_own() {
        let dir = std::env::temp_dir().join(format!("tower-cc-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (d, state) = (decisions(&dir), dir.join("claude-code.json"));
        Seen { version: "9.4.10".into(), changelog: "9.4.10".into(), ..Default::default() }.save(&state).unwrap();
        // 9.4.12 is out; the changelog has up to 9.4.10.
        let lagging = || Ok("# Changelog\n\n## 9.4.10\n\n- Added emoji to the banner\n".to_string());
        let check_at = |log: &dyn Fn() -> Result<String>, now: u64| {
            check(&state, &d, &World { installed: installed(&["9.4.10", "9.4.12"]), changelog: log, text: &text, now })
        };
        let first = check_at(&lagging, 10).expect("its binary's card");
        assert_eq!(d.get(&first).unwrap().title, "Claude Code 9.4.12: 1 change may touch the tower");
        assert!(d.get(&first).unwrap().read().contains("9.4.12 isn't in it yet"));
        // The changelog catches up while the card is open: the same card, with its line.
        let log = || Ok(LOG.to_string());
        assert_eq!(check_at(&log, 10 + cc::REFETCH_MS), Some(first.clone()));
        assert_eq!(d.list(None, false)["count"], 1);
        let card = d.get(&first).unwrap();
        assert_eq!(card.title, "Claude Code 9.4.12: 2 changes may touch the tower");
        assert!(!card.read().contains("isn't in it yet"), "{}", card.read());

        // Again, with the card dismissed before the changelog comes: a card of its own.
        let (dir2, state2) = (dir.join("two"), dir.join("two").join("claude-code.json"));
        std::fs::create_dir_all(&dir2).unwrap();
        let d2 = decisions(&dir2);
        Seen { version: "9.4.10".into(), changelog: "9.4.10".into(), ..Default::default() }.save(&state2).unwrap();
        let check2 = |log: &dyn Fn() -> Result<String>, now: u64| {
            check(&state2, &d2, &World { installed: installed(&["9.4.10", "9.4.12"]), changelog: log, text: &text, now })
        };
        let first = check2(&lagging, 10).unwrap();
        d2.dismiss(&first).unwrap();
        // (A card's id is made of its key and when it opened: not the same millisecond.)
        std::thread::sleep(Duration::from_millis(5));
        let later = check2(&log, 10 + cc::REFETCH_MS).expect("a card of its own");
        assert_ne!(later, first);
        let card = d2.get(&later).unwrap();
        assert_eq!(card.title, "Claude Code 9.4.12: 1 change may touch the tower");
        assert!(card.read().contains("From 9.4.12's changelog section, which came after its first card."), "{}", card.read());
        assert!(card.read().contains("usage limit notice") && !card.read().contains("esc to cancel"), "{}", card.read());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_card_is_looked_into_or_dismissed() {
        let dir = std::env::temp_dir().join(format!("tower-cc-answer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (d, state) = (decisions(&dir), dir.join("claude-code.json"));
        Seen { version: "9.4.9".into(), changelog: "9.4.9".into(), ..Default::default() }.save(&state).unwrap();
        let log = || Ok(LOG.to_string());
        let id = check(&state, &d, &World { installed: installed(&["9.4.9", "9.4.12"]), changelog: &log, text: &text, now: 1 }).unwrap();
        let card = d.get(&id).unwrap();
        use crate::decisions::{Act, act};
        let look = |body: serde_json::Value| act(&card, &body, true).unwrap();
        assert_eq!(
            look(serde_json::json!({ "choice": 0 })),
            Act::ClaudeCode { version: "9.4.12".into(), look: true, label: "Look into it".into() }
        );
        assert_eq!(
            look(serde_json::json!({ "choice": 1 })),
            Act::ClaudeCode { version: "9.4.12".into(), look: false, label: "Dismiss".into() }
        );
        assert!(matches!(look(serde_json::json!({ "other": "yes, look into it" })), Act::ClaudeCode { look: true, .. }));
        // What the button files, and that it is published, stands on the card.
        let sends = card.sends_now();
        assert_eq!((sends.len(), sends[0].label.as_str(), sends[0].note.as_str()), (1, "Look into it", cc::LOOK_DOES));
        cc::look_into_at(&dir.join("findings.json"), "9.4.12", card.read(), Some("/repo".into()), |_| false, &|_| Ok(()), 5).unwrap();
        let filed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("findings.json")).unwrap()).unwrap();
        assert!(filed.to_string().contains(&serde_json::to_string(&sends[0].text).unwrap()), "{filed}");
        assert!(matches!(look(serde_json::json!({ "other": "dismiss it" })), Act::ClaudeCode { look: false, .. }));
        assert!(act(&card, &serde_json::json!({ "other": "hmm" }), true).is_err(), "neither: asked again");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
