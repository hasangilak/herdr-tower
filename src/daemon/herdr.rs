//! Herdr's window, checked every minute: one that stops answering while
//! Herdr still runs is hung, and the user is told on one card.
//!
//! - **The check** (`probe`): `herdr-app ls`, as the tower asks it for the
//!   window's spaces. Anything but its spaces (an error, the window hanging
//!   up, refusing, no answer in `PROBE_LIMIT`) is a failure.
//! - **Hung, not closed** (`holder`): only when Herdr still holds its
//!   socket (`lsof`) is a failure counted. Herdr quit, or not yet listening,
//!   is no hang: nothing is said.
//! - **One card** (`Decisions::offer_herdr`) after `FAILS` failures in a
//!   row, its words the same for the whole hang (since when, what the check
//!   got, Herdr's pid). It closes by itself once Herdr answers again or is
//!   gone. Answered or dismissed, it isn't raised again until Herdr has
//!   answered once. The tower never restarts Herdr: the user does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How often Herdr's window is checked.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);
/// The first check after the daemon starts (a card left open before closes then, if Herdr answers).
pub const FIRST_CHECK: Duration = Duration::from_secs(20);
/// Failures in a row (Herdr still running) before the user is told.
pub const FAILS: u32 = 3;
/// How long `herdr-app ls` may take before it counts as no answer.
pub const PROBE_LIMIT: Duration = Duration::from_secs(15);
/// The card's one option: taken in.
pub const NOTED: &str = "herdr:noted";

/// What one check of Herdr's window got.
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    /// Its spaces.
    Answers,
    /// Anything else: what it said (or that it said nothing in time).
    Fails(String),
    /// No `herdr-app` to ask: nothing to tell from it.
    Unknown,
}

/// `herdr-app ls` (`bin`), within `limit`.
pub fn probe(bin: &Path, limit: Duration) -> Probe {
    let mut cmd = Command::new(bin);
    cmd.arg("ls");
    let out = match crate::hc::output_within(cmd, "herdr-app ls", limit) {
        Ok(o) => o,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => return Probe::Unknown,
        Err(_) => return Probe::Fails(format!("no answer within {} s", limit.as_secs())),
    };
    let spaces = serde_json::from_str::<serde_json::Value>(out.stdout.trim()).ok().is_some_and(|v| v["spaces"].is_array());
    if out.code == 0 && spaces {
        return Probe::Answers;
    }
    let said = [out.stderr.trim(), out.stdout.trim()].into_iter().find(|t| !t.is_empty()).unwrap_or("").lines().next().unwrap_or("").trim();
    let said = said.strip_prefix("herdr-app: ").unwrap_or(said);
    // "no Herdr window at <its socket>: Connection refused (os error 61)": what happened, not where.
    let said = said.split_once(".sock: ").map(|(_, why)| why).unwrap_or(said);
    Probe::Fails(if said.is_empty() { format!("exit {}", out.code) } else { said.chars().take(200).collect() })
}

/// Herdr's socket, which `herdr-app` asks.
pub fn sock() -> PathBuf {
    crate::install::herdr_app_dir().join("herdr-app.sock")
}

/// The process that holds `sock` open (Herdr, running), if one does.
pub fn holder(sock: &Path) -> Option<u32> {
    let mut cmd = Command::new("lsof");
    cmd.args(["-t", "--"]).arg(sock);
    let out = crate::hc::output_within(cmd, "lsof", Duration::from_secs(10)).ok()?;
    out.stdout.lines().find_map(|l| l.trim().parse::<u32>().ok())
}

/// What the card should be, after a check.
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    /// This card (the same words for the whole hang).
    Card(crate::failover::Card),
    /// No card: an open one stops.
    None,
    /// As it is.
    Leave,
}

/// The checks so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Watch {
    /// Failures in a row, Herdr running.
    fails: u32,
    /// The first of them: when (as the user reads it), what it got, Herdr's pid.
    since: String,
    error: String,
    pid: u32,
    /// Raised in this hang.
    raised: bool,
    /// Answered or dismissed in this hang: not raised again until Herdr answers.
    quiet: bool,
}

impl Watch {
    /// After a check: `probe`, what it got; `holder`, Herdr's pid if it
    /// still holds its socket (asked only after a failure); `open`, whether
    /// the card is open now; `since`, the time now as the user reads it.
    pub fn step(&mut self, probe: Probe, holder: impl FnOnce() -> Option<u32>, open: bool, since: impl FnOnce() -> String) -> Want {
        let error = match probe {
            Probe::Unknown => return Want::Leave,
            Probe::Answers => {
                *self = Watch::default();
                return Want::None;
            }
            Probe::Fails(e) => e,
        };
        let Some(pid) = holder() else {
            // Quit, or not listening yet: no hang.
            *self = Watch::default();
            return Want::None;
        };
        if self.fails == 0 || pid != self.pid {
            (self.since, self.error, self.pid) = (since(), error, pid);
            self.fails = 0;
        }
        self.fails += 1;
        if self.fails < FAILS || self.quiet {
            return Want::Leave;
        }
        if self.raised && !open {
            self.quiet = true;
            return Want::Leave;
        }
        self.raised = true;
        Want::Card(card(&self.since, &self.error, self.pid))
    }
}

/// The card: since when, what the check got, Herdr's pid.
pub fn card(since: &str, error: &str, pid: u32) -> crate::failover::Card {
    crate::failover::Card {
        title: format!("Herdr's window isn't answering (since {since}), though Herdr is still running"),
        detail: format!(
            "Quit and reopen Herdr when you can: this card closes by itself once it answers. Until then the tower can't open spaces or tabs. Every check since {since} got: {error}, while Herdr (pid {pid}) still holds its socket."
        ),
        options: vec![("Noted".into(), "this card closes by itself once Herdr answers again".into(), NOTED.into(), false)],
    }
}

/// Checks Herdr's window every `CHECK_EVERY` (not in a test daemon).
pub fn start(decisions: super::decisions::Decisions) {
    if super::watch::test_daemon() {
        return;
    }
    let _ = std::thread::Builder::new().name("herdr-watch".into()).spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        let (bin, sock) = (crate::config::herdr_app_bin(), sock());
        let mut watch = Watch::default();
        let mut id: Option<String> = None;
        loop {
            check(&mut watch, &mut id, &decisions, || probe(&bin, PROBE_LIMIT), || holder(&sock));
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

/// One check, its card raised, kept or stopped.
fn check(watch: &mut Watch, id: &mut Option<String>, decisions: &super::decisions::Decisions, probe: impl FnOnce() -> Probe, holder: impl FnOnce() -> Option<u32>) {
    let open = id.as_deref().and_then(|i| decisions.get(i)).is_some_and(|d| d.closed_ms.is_none());
    let now = crate::history::now_ms();
    match watch.step(probe(), holder, open, || crate::failover::when(now, now)) {
        Want::Card(c) => {
            if let Some((i, _)) = decisions.offer_herdr(Some(c)) {
                if id.as_deref() != Some(i.as_str()) {
                    eprintln!("[herdr] {i}: Herdr's window isn't answering though Herdr runs: the user is told");
                }
                *id = Some(i);
            }
        }
        Want::None => {
            if open {
                eprintln!("[herdr] Herdr answers again (or is gone): the card stops");
            }
            decisions.offer_herdr(None);
            *id = None;
        }
        Want::Leave => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fails() -> Probe {
        Probe::Fails("Connection refused (os error 61)".into())
    }

    #[test]
    fn a_hung_window_is_one_card_after_three_failures_and_closes_when_it_answers() {
        let mut w = Watch::default();
        let at = |t: &str| t.to_string();
        // Two failures, Herdr running: nothing yet.
        assert_eq!(w.step(fails(), || Some(828), false, || at("19:44")), Want::Leave);
        assert_eq!(w.step(fails(), || Some(828), false, || at("19:45")), Want::Leave);
        // The third: the card, from the first failure.
        let Want::Card(c) = w.step(fails(), || Some(828), false, || at("19:46")) else { panic!("a card") };
        assert_eq!(c.title, "Herdr's window isn't answering (since 19:44), though Herdr is still running");
        assert!(c.detail.starts_with("Quit and reopen Herdr when you can"), "what to do first: {}", c.detail);
        assert!(c.detail.ends_with("Every check since 19:44 got: Connection refused (os error 61), while Herdr (pid 828) still holds its socket."), "{}", c.detail);
        assert_eq!(c.options.len(), 1);
        assert!(!c.options[0].3, "never the tower's pick");
        // More failures: the same words (the card isn't changed or told again).
        let Want::Card(again) = w.step(Probe::Fails("the window hung up".into()), || Some(828), true, || at("19:47")) else { panic!("kept") };
        assert_eq!(again, c);
        // It answers: the card stops, and the count starts over.
        assert_eq!(w.step(Probe::Answers, || panic!("not asked when it answers"), true, || at("19:50")), Want::None);
        assert_eq!(w, Watch::default());
        assert_eq!(w.step(fails(), || Some(828), false, || at("20:00")), Want::Leave);
    }

    #[test]
    fn herdr_quit_or_not_listening_is_no_hang() {
        let mut w = Watch::default();
        for _ in 0..5 {
            assert_eq!(w.step(fails(), || None, false, || "19:44".into()), Want::None);
        }
        // Hung, told, then quit (the user restarts it): the card stops.
        let mut w = Watch::default();
        for _ in 0..2 {
            w.step(fails(), || Some(828), false, || "19:44".into());
        }
        assert!(matches!(w.step(fails(), || Some(828), false, || "19:46".into()), Want::Card(_)));
        assert_eq!(w.step(fails(), || None, true, || "19:47".into()), Want::None);
        // A new Herdr that hangs too: counted from its own first failure.
        let mut w = Watch::default();
        for _ in 0..2 {
            w.step(fails(), || Some(828), false, || "19:44".into());
        }
        assert_eq!(w.step(fails(), || Some(29191), false, || "19:50".into()), Want::Leave, "another pid starts over");
        // No herdr-app at all: nothing said, nothing counted.
        assert_eq!(w.step(Probe::Unknown, || panic!("not asked"), false, || "19:51".into()), Want::Leave);
    }

    #[test]
    fn a_card_answered_or_dismissed_isnt_raised_again_until_herdr_answers() {
        let mut w = Watch::default();
        for _ in 0..2 {
            w.step(fails(), || Some(828), false, || "19:44".into());
        }
        assert!(matches!(w.step(fails(), || Some(828), false, || "19:46".into()), Want::Card(_)));
        // The user dismissed it: still hung, nothing more.
        for _ in 0..5 {
            assert_eq!(w.step(fails(), || Some(828), false, || "19:50".into()), Want::Leave);
        }
        // Herdr answers once, then hangs again: a new card after three more.
        assert_eq!(w.step(Probe::Answers, || None, false, || "20:00".into()), Want::None);
        for _ in 0..2 {
            assert_eq!(w.step(fails(), || Some(828), false, || "20:10".into()), Want::Leave);
        }
        let Want::Card(c) = w.step(fails(), || Some(828), false, || "20:12".into()) else { panic!("a new card") };
        assert!(c.title.contains("since 20:10"), "{}", c.title);
    }

    #[test]
    fn the_card_is_one_decision_the_user_notes_and_it_stops_by_itself() {
        let dir = std::env::temp_dir().join(format!("tower-herdr-card-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let (mut w, mut id) = (Watch::default(), None);
        for _ in 0..3 {
            check(&mut w, &mut id, &decisions, fails, || Some(828));
        }
        let first = id.clone().expect("raised");
        let d = decisions.get(&first).unwrap();
        assert_eq!((d.kind, d.why.as_str(), d.key.as_str()), (crate::decisions::Kind::Choice, crate::decisions::HERDR_WHY, crate::decisions::HERDR_KEY));
        assert_eq!(crate::decisions::rule_for(d.kind, &d.why, &d.title, None, "Noted"), None, "never made a rule");
        // Still hung: the same card, not a second.
        check(&mut w, &mut id, &decisions, || Probe::Fails("the window hung up".into()), || Some(828));
        assert_eq!(id.as_deref(), Some(first.as_str()));
        assert_eq!(decisions.list(None, false)["count"], 1);
        // Herdr answers: it stops.
        check(&mut w, &mut id, &decisions, || Probe::Answers, || None);
        assert!(decisions.get(&first).unwrap().closed_ms.is_some());
        assert_eq!(decisions.list(None, false)["count"], 0);

        // Raised again, then noted by the user: answered, and not raised again in this hang.
        for _ in 0..3 {
            check(&mut w, &mut id, &decisions, fails, || Some(828));
        }
        let second = id.clone().expect("raised again");
        assert_ne!(second, first);
        let d = decisions.get(&second).unwrap();
        assert!(matches!(crate::decisions::act(&d, &serde_json::json!({ "choice": 0 }), true).unwrap(), crate::decisions::Act::Noted { .. }));
        decisions.answered(&second, "Noted");
        for _ in 0..3 {
            check(&mut w, &mut id, &decisions, fails, || Some(828));
        }
        assert_eq!(decisions.list(None, false)["count"], 0, "not raised again in the same hang");

        // Put on hold: still one card, kept on hold while Herdr stays hung, stopped when it answers.
        check(&mut w, &mut id, &decisions, || Probe::Answers, || None);
        for _ in 0..3 {
            check(&mut w, &mut id, &decisions, fails, || Some(828));
        }
        let held = id.clone().expect("raised after Herdr answered once");
        decisions.hold(&held, "", "user").unwrap();
        for _ in 0..3 {
            check(&mut w, &mut id, &decisions, fails, || Some(828));
        }
        assert_eq!(id.as_deref(), Some(held.as_str()));
        let d = decisions.get(&held).unwrap();
        assert!(d.held() && d.closed_ms.is_none(), "{d:?}");
        check(&mut w, &mut id, &decisions, || Probe::Answers, || None);
        assert!(decisions.get(&held).unwrap().closed_ms.is_some());

        // A card left open by a daemon before this one: the new one's first check that answers stops it.
        let (mut old, mut old_id) = (Watch::default(), None);
        for _ in 0..3 {
            check(&mut old, &mut old_id, &decisions, fails, || Some(29191));
        }
        assert_eq!(decisions.list(None, false)["count"], 1);
        check(&mut Watch::default(), &mut None, &decisions, || Probe::Answers, || None);
        assert_eq!(decisions.list(None, false)["count"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_check_reads_what_herdr_app_says() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tower-herdr-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let answers = script("answers", r#"echo '{"spaces": []}'"#);
        assert_eq!(probe(&answers, PROBE_LIMIT), Probe::Answers);
        let refused = script("refused", r#"echo "herdr-app: no Herdr window at /h/herdr-app.sock: Connection refused (os error 61)" >&2; exit 2"#);
        assert_eq!(probe(&refused, PROBE_LIMIT), Probe::Fails("Connection refused (os error 61)".into()), "what happened, not where");
        let hung_up = script("hung", r#"echo "herdr-app: the window hung up" >&2; exit 1"#);
        assert_eq!(probe(&hung_up, PROBE_LIMIT), Probe::Fails("the window hung up".into()));
        let garbled = script("garbled", "echo 'not json'");
        assert_eq!(probe(&garbled, PROBE_LIMIT), Probe::Fails("not json".into()));
        let silent = script("silent", "sleep 30");
        assert_eq!(probe(&silent, Duration::from_secs(1)), Probe::Fails("no answer within 1 s".into()));
        assert_eq!(probe(&dir.join("no-such-herdr-app"), PROBE_LIMIT), Probe::Unknown);
        // Nobody holds a socket that isn't there.
        assert_eq!(holder(&dir.join("herdr-app.sock")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
