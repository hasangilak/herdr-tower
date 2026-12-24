//! Prompts Claude Code takes back by itself.
//!
//! When it can't rule out a dangerous removal it asks, and with nobody to
//! answer it counts down ("will automatically block this request in 1:56"),
//! refuses the command and goes on. A card for that is gone before it is
//! read. So the prompt stays with the space's tower while it counts down
//! (`Asks::passing`, by `questions::passes`), nobody says yes to it, and the
//! user hears of it only when it matters: the same removal comes a second
//! time, the session stops there, or the prompt still stands when its time
//! is over. Each refusal is written down.

use std::path::PathBuf;

use super::*;
use crate::calls::Call;

/// How long after its countdown a prompt may still stand there (the screen
/// was read a moment after it was drawn).
const SLACK_MS: u64 = 20_000;
/// The refusals kept, over all sessions.
const KEPT: usize = 100;
/// A prompt gone this long before its countdown was over was answered.
const EARLY_MS: u64 = 10_000;
/// A session that asks for a removal this soon after one was refused wants
/// the same again, however it is written now.
const SOON_MS: u64 = 10 * 60_000;

/// A command Claude Code refused by itself: nobody answered its prompt in time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Withdrawn {
    pub session: String,
    pub created_ms: Option<u64>,
    pub command: String,
    /// Where it would have deleted temporary files of its session's own, when that is all it would have deleted.
    pub own: Vec<String>,
    pub at_ms: u64,
}

/// Why `set` is the user's when nobody recommended anything in time.
pub(super) fn no_word(set: &QuestionSet) -> String {
    if set.asks_tower.is_empty() { "no recommendation came in time".to_string() } else { super::after_all(set, questions::NO_WORD) }
}

impl Withdrawn {
    /// `set` asks for the same removal again: the same command, or one that
    /// deletes one of the same places (`own`).
    fn same(&self, set: &QuestionSet, own: &[String]) -> bool {
        let flat = |c: &str| c.split_whitespace().collect::<Vec<_>>().join(" ");
        self.session == set.session
            && !matches!((self.created_ms, set.created_ms), (Some(a), Some(b)) if a != b)
            && (flat(&self.command) == flat(&set.command) || self.own.iter().any(|o| o.starts_with('/') && own.contains(o)))
    }
}

/// What the transcripts say of a refusal; tests give their own.
#[derive(Clone)]
pub(super) struct Transcripts {
    /// Whether the command of a prompt that is gone was refused by itself. None: it has no result yet.
    #[allow(clippy::type_complexity)]
    pub refused: Arc<dyn Fn(&QuestionSet) -> Option<bool> + Send + Sync>,
    /// The call a turn that just ended (its session's address, the radar's row) had refused by itself in its last step.
    #[allow(clippy::type_complexity)]
    pub stopped_on: Arc<dyn Fn(&str, &Value) -> Option<Call> + Send + Sync>,
}

impl Default for Transcripts {
    fn default() -> Transcripts {
        if cfg!(test) {
            return Transcripts { refused: Arc::new(|_: &QuestionSet| Some(false)), stopped_on: Arc::new(|_: &str, _: &Value| None) };
        }
        Transcripts {
            refused: Arc::new(|set: &QuestionSet| crate::calls::refused(&transcript(&set.session, &Value::Null)?, &set.command, set.at_ms)),
            stopped_on: Arc::new(|address: &str, t: &Value| crate::calls::stopped_on_refusal(&transcript(address, t)?)),
        }
    }
}

/// The transcript of a Claude Code session on this Mac.
pub(super) fn transcript(address: &str, t: &Value) -> Option<PathBuf> {
    questions::transcript_path_of(process(address, t, &hc::get)?)
}

/// The `claude` of the session at `address`. The radar's row of it has no
/// process: the terminal itself has (`get`).
fn process(address: &str, t: &Value, get: &dyn Fn(&str) -> Option<Value>) -> Option<u32> {
    if address.contains('/') {
        return None;
    }
    let full = if t["foreground"]["pid"].is_null() { get(address) } else { None };
    let t = full.as_ref().unwrap_or(t);
    t["foreground"]["pid"].as_u64().filter(|_| hc::agent_app(t).as_deref() == Some("claude-code")).map(|p| p as u32)
}

/// A refused command in a few words: what it was for, and its first line.
fn in_words(call: &Call) -> String {
    let line = clip(call.command.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), 120);
    if call.what.is_empty() { line } else { format!("{} ({line})", clip(&call.what, 120)) }
}

/// The card of a turn that ended on a refusal: what was refused.
fn stopped_line(call: &Call) -> String {
    format!("Claude Code refused a command that may delete files, as nobody answered in time, and it stopped there: {}", in_words(call))
}

/// How such a card says that a removal was refused.
pub(super) const BEFORE: &str = "a removal was refused just before";

/// What its session was at, on the card of what it asks or waits for right after a refusal.
fn beside(context: &str, call: &Call) -> String {
    let what = if call.what.is_empty() { in_words(call) } else { call.what.clone() };
    let refused = format!("{BEFORE}: {}", clip(what.trim_end_matches('.'), 80));
    if context.is_empty() { refused } else { format!("{context}; {refused}") }
}

/// Why the same removal is the user's the second time.
pub const AGAIN: &str = "Claude Code refused the same removal before, as nobody answered in time";
/// Why another one soon after a refusal is (what was refused follows).
const SOON: &str = "Claude Code refused a removal of this session a moment ago, as nobody answered in time";
/// Why a prompt is the user's that should have been gone.
pub const STANDS: &str = "its countdown is over, and it still waits for an answer";

impl Asks {
    /// Until when (ms) the prompt `set` stays with its space's tower: it is
    /// refused by itself when nobody answers it (`questions::passes`), and
    /// that removal wasn't refused to this session before. None: the user's
    /// as ever, or its time is over.
    pub(super) fn passing(&self, set: &QuestionSet) -> Option<u64> {
        if self.policy() == "ask-everything" || self.refused_before(set).is_some() {
            return None;
        }
        questions::passes(set)?;
        questions::withdraws_ms(set).map(|at| at + SLACK_MS).filter(|until| *until > crate::history::now_ms())
    }

    /// Claude Code refused the same removal to this session once, or another
    /// a moment ago: why this one is the user's.
    pub(super) fn refused_before(&self, set: &QuestionSet) -> Option<String> {
        let own = questions::passes(set)?;
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if i.withdrawn.iter().any(|w| w.same(set, &own)) {
            return Some(AGAIN.into());
        }
        let soon = |w: &&Withdrawn| w.session == set.session && set.at_ms.saturating_sub(w.at_ms) < SOON_MS;
        i.withdrawn.iter().rev().find(soon).map(|w| format!("{SOON}: {}", in_words(&Call { command: w.command.clone(), ..Default::default() })))
    }

    /// What nobody has decided goes to the user after `wait` ms; a dialog
    /// that is taken back by itself only when it still stands there then.
    pub(super) fn left_undecided(&self, set: &QuestionSet, wait: u64) {
        let (me, id, asking, mut until) = (self.clone(), set.id.clone(), set.asking, self.clock.now() + wait);
        let counts = questions::passes(set).is_some();
        let why = no_word(set);
        std::thread::spawn(move || {
            loop {
                me.clock.wait(until);
                // (Asked again since, it has its own wait; so has one whose words the brain was asked to put another way.)
                let open = |s: &QuestionSet| s.state == card::SetState::default() && s.first.is_none() && s.asking == asking;
                let Some(set) = me.get(&id).filter(open) else { return };
                match me.passing(&set) {
                    Some(at) => until = me.clock.now() + at.saturating_sub(crate::history::now_ms()) + 1,
                    // (Its countdown may be gone by now, too.)
                    None => return me.escalate_undecided(&id, if me.policy() != "ask-everything" && (counts || questions::passes(&set).is_some()) { STANDS } else { &why }),
                }
            }
        });
    }

    /// The prompt `x` is gone without an answer of the tower's: Claude Code
    /// refused it by itself (its transcript says so, a moment later). Written
    /// down then, and its space's tower hears of it; nothing is said.
    pub(super) fn withdrew(&self, x: &There) -> bool {
        let set = &x.set;
        let Some(over) = questions::withdraws_ms(set).filter(|at| x.closed_ms + EARLY_MS >= *at) else { return false };
        let until = crate::history::now_ms() + self.waits.words_ms;
        loop {
            match (self.transcripts.refused)(set) {
                Some(true) => break,
                None if crate::history::now_ms() < until => std::thread::sleep(std::time::Duration::from_millis(300)),
                _ => return false,
            }
        }
        eprintln!("[questions] {} ({}): Claude Code refused it by itself, {} s after its prompt was read", set.id, set.session, over.saturating_sub(set.at_ms) / 1_000);
        let own = questions::passes(set).unwrap_or_default();
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.withdrawn.push(Withdrawn { session: set.session.clone(), created_ms: set.created_ms, command: set.command.clone(), own, at_ms: x.closed_ms });
            let more = i.withdrawn.len().saturating_sub(KEPT);
            i.withdrawn.drain(..more);
        }
        self.save();
        const HOW: &str = "Claude Code refused it by itself, as nobody answered in time";
        if let (Some(d), Some(ds)) = (&x.decision, self.decisions.get()) {
            ds.note_answer(d, HOW);
        }
        (self.record)(crate::history::Entry {
            kind: "decision".into(),
            id: Some(x.decision.clone().unwrap_or_else(|| set.id.clone())),
            session: Some(set.session.clone()),
            name: Some(set.name.clone()).filter(|n| !n.is_empty()),
            space: set.space.clone(),
            status: Some("stopped".into()),
            text: format!("{} -> {HOW}", clip(set.title.trim(), 200)),
            record: true,
            ..Default::default()
        });
        let name = if set.name.is_empty() { &set.session } else { &set.name };
        // A `[question]` note: what a tower writes on such a turn is never shown or spoken, at no level.
        let note = format!(
            "[question] {} {} is over: {HOW} ({name}): {} It is written down, and no news for the user: don't raise it or tell them. The session goes on without it. If it needs help with that, tell it a way that deletes nothing (a new folder from `mktemp -d`, the old one left where it is); never another way to delete the same, which that refusal forbids.",
            set.session,
            set.id,
            serde_json::to_string(&clip(&set.command, 600)).unwrap_or_default()
        );
        let brain = self.brain.clone();
        std::thread::spawn(move || brain(&note));
        true
    }

    /// A turn of `address` ended with `message`, and a command Claude Code
    /// refused by itself was its last step: it stands still after that, so
    /// the user hears of it. What it asks them or waits for (`waits`) has its
    /// own card, which says what was refused (the context given back); one
    /// that just stops gets a card for that. When only temporary files of
    /// its own would have been deleted they may stay where they are: its
    /// space's tower hears of it, and sees to it that nothing lies there.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn after_refusal(&self, address: &str, name: &str, space: Option<String>, t: &Value, message: &str, waits: bool, context: String, watched: bool, own: bool) -> String {
        let Some(call) = (self.transcripts.stopped_on)(address, t) else { return context };
        let context = beside(&context, &call);
        let only_its_own = self.inner.lock().unwrap_or_else(|e| e.into_inner()).withdrawn.iter().rev().find(|w| w.session == address && w.command == call.command).is_some_and(|w| !w.own.is_empty());
        if waits || questions::looks_like_question(message) {
            return context;
        }
        if only_its_own {
            let note = format!(
                "[watch] {address} ({name}) stopped right after Claude Code refused a command of it by itself, as nobody answered in time: {} Only temporary files of its own would have been deleted, and they may stay, so the user has no card for it. If it has an open task and stands still, tell it to go on without deleting them; if it can't, the user has to hear that it stands still. Else there is nothing to do or to tell.",
                serde_json::to_string(&clip(&call.command, 600)).unwrap_or_default()
            );
            let brain = self.brain.clone();
            std::thread::spawn(move || brain(&note));
        } else {
            self.waiting_in(space, address, name, hc::created_ms(t), message, &stopped_line(&call), &context, watched, own);
        }
        context
    }
}

#[cfg(test)]
mod tests {
    use super::super::command_tests::{prompt, reading, until};
    use super::*;

    /// Counts the boats with a program Claude Code can't look into: its warning is all that speaks against it.
    const COUNT: &str = "node scripts/count.js boats";
    /// Clears a folder of the session's own.
    const TIDY: &str = "rm -rf /tmp/claude-1/s/7/scratchpad/out && node scripts/count.js boats";

    /// The prompt of `command`, warned of a removal, taken back by itself `secs` after `at_ms`.
    fn counting(session: &str, command: &str, at_ms: u64, secs: u64) -> QuestionSet {
        let mut set = prompt(session, command);
        let ends = format!("│ Dangerous rm operation not ruled out\n⚠ Claude Code will automatically block this request in {}:{:02}, to avoid holding up an unattended session", secs / 60, secs % 60);
        set.detail = set.detail.replace("This command requires approval", &ends);
        questions::set_command(&mut set, Call { command: command.into(), what: "Count the boats".into(), dir: "/tmp/shop".into(), ..Default::default() });
        set.own = crate::command::Own { scratch: Some("/tmp/claude-1/s/7/scratchpad".into()), ..Default::default() };
        set.at_ms = at_ms;
        set
    }

    fn now() -> u64 {
        crate::history::now_ms()
    }

    type Said = Arc<Mutex<Vec<String>>>;

    /// The keeper with nobody but the brain to ask: what the brain heard, what
    /// was answered, what the user heard, what was written down.
    fn keeper() -> (Asks, Said, Said, Said, Arc<Mutex<Vec<crate::history::Entry>>>) {
        let (mut a, told, answered, _) = reading(|_| anyhow::bail!("no model"));
        let (user, lines) = (Said::default(), Arc::new(Mutex::new(vec![])));
        let (u, l) = (user.clone(), lines.clone());
        a.set_notify(move |_, line| u.lock().unwrap().push(line.to_string()));
        a.record = Arc::new(move |e: crate::history::Entry| l.lock().unwrap().push(e));
        a.waits.words_ms = 1_000;
        (a, told, answered, user, lines)
    }

    /// Recommends a yes to `id`, as sure as can be.
    fn sure(a: &Asks, id: &str) -> QuestionSet {
        let said = questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.99), ..Default::default() };
        a.recommend_scored(id, &json!([{ "tab": 0, "options": [{ "label": "Yes", "choice": 0 }] }]), Some("auto"), "routine", false, &said).unwrap()
    }

    /// The prompt of `set` is gone, and its transcript says `refused` of it.
    fn gone(a: &Asks, set: &QuestionSet) -> bool {
        a.withdrew(&There { set: set.clone(), decision: None, over: false, closed_ms: questions::withdraws_ms(set).unwrap(), words: None, not_users: false, recorded: false })
    }

    #[test]
    fn a_prompt_that_takes_itself_back_is_no_card_and_gets_no_yes() {
        for command in [COUNT, TIDY] {
            let (a, told, answered, user, _) = keeper();
            let set = a.upsert(counting("t1", command, now(), 116));
            assert_eq!(set.state.decision, Decision::Deciding, "{command}");
            until(|| !told.lock().unwrap().is_empty());
            assert!(told.lock().unwrap()[0].contains(" withdraws=yes policy="), "{told:?}");
            // However sure the tower is: no yes, and no card.
            let s = sure(&a, "qt1");
            assert_eq!((s.state.decision, s.reason.as_str(), s.recommendations.is_some()), (Decision::Deciding, "", true), "{command}");
            // The usual wait is over: still none. And read again a moment later neither.
            a.left_undecided(&a.get("qt1").unwrap(), 1);
            a.upsert(counting("t1", command, now(), 100));
            // (Once its transcript couldn't be read: what was known of its command stays.)
            a.upsert(QuestionSet { command: String::new(), own: Default::default(), ..counting("t1", command, now(), 99) });
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert_eq!(a.get("qt1").unwrap().state.decision, Decision::Deciding, "{command}");
            assert!(answered.lock().unwrap().is_empty() && user.lock().unwrap().is_empty(), "{command}");
        }
        // Without its countdown it stands there for good: the user's, as ever. So is one that deletes, or deploys, anything else.
        let still = |mut s: QuestionSet| {
            s.detail = s.detail.lines().filter(|l| !l.contains("automatically block")).collect::<Vec<_>>().join("\n");
            s
        };
        for set in [still(counting("t1", COUNT, now(), 116)), counting("t1", "rm -rf /tmp/shop/photos", now(), 116), counting("t1", &format!("{TIDY} && npx acme deploy --prod"), now(), 116)] {
            let (a, told, _, user, _) = keeper();
            a.upsert(set.clone());
            until(|| !told.lock().unwrap().is_empty());
            assert!(!told.lock().unwrap()[0].contains("withdraws=yes"), "{set:?}");
            assert_eq!(sure(&a, "qt1").state.decision, Decision::Escalated, "{set:?}");
            until(|| user.lock().unwrap().len() == 1);
        }
        // The user wants to decide everything: this too.
        let (a, told, ..) = keeper();
        a.set_policy("ask-everything");
        a.upsert(counting("t1", COUNT, now(), 116));
        until(|| !told.lock().unwrap().is_empty());
        assert!(!told.lock().unwrap()[0].contains("withdraws=yes"));
        assert_eq!(sure(&a, "qt1").state.decision, Decision::Escalated);
    }

    /// Somebody pressed a key there and left: its countdown is gone, and nothing takes it back any more. The user's at
    /// once, once, as the prompt it was; and one that was the user's already stays as it is.
    #[test]
    fn a_prompt_whose_countdown_is_gone_is_the_users_at_once() {
        let stays = |set: &QuestionSet| QuestionSet { detail: questions::steady(&set.detail), ..set.clone() };
        for command in [COUNT, TIDY] {
            let (a, told, answered, user, _) = keeper();
            let set = a.upsert(counting("t1", command, now(), 116));
            until(|| !told.lock().unwrap().is_empty());
            a.left_undecided(&a.get("qt1").unwrap(), 1);
            // (Once its transcript couldn't be read: what was known of its command stays.)
            let read = a.upsert(QuestionSet { command: String::new(), own: Default::default(), ..stays(&set) });
            assert_eq!((read.state.decision, read.reason.as_str()), (Decision::Escalated, STANDS), "{command}");
            a.upsert(stays(&set));
            a.upsert(counting("t1", command, now(), 90));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!((a.list().len(), user.lock().unwrap().len(), answered.lock().unwrap().len()), (1, 1, 0), "{command}: {user:?}");
            assert_eq!(a.get("qt1").unwrap().reason, STANDS);
        }
        // It begins to count only after it was first read: no card from then on.
        let (a, told, answered, user, _) = keeper();
        a.upsert(stays(&counting("t1", COUNT, now(), 116)));
        until(|| !told.lock().unwrap().is_empty());
        a.upsert(counting("t1", COUNT, now(), 116));
        assert_eq!(sure(&a, "qt1").state.decision, Decision::Deciding);
        a.left_undecided(&a.get("qt1").unwrap(), 1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(a.get("qt1").unwrap().state.decision == Decision::Deciding && user.lock().unwrap().is_empty() && answered.lock().unwrap().is_empty());
    }

    /// Its time is over just as it is read again without its countdown: whoever is first, the user hears of it once,
    /// and the card says why.
    #[test]
    fn a_prompt_whose_countdown_is_gone_is_said_once_when_its_wait_ends_then() {
        for round in 0..40u64 {
            let (a, told, _, user, _) = keeper();
            let set = a.upsert(counting("t1", COUNT, now(), 116));
            until(|| !told.lock().unwrap().is_empty());
            // (Its countdown isn't on the screen any more, and its wait is over: from both sides at once.)
            let gone = QuestionSet { detail: questions::steady(&set.detail), ..set.clone() };
            let go = Arc::new(std::sync::Barrier::new(2));
            let (b, id, g) = (a.clone(), set.clone(), go.clone());
            let waits = std::thread::spawn(move || {
                g.wait();
                (0..12).for_each(|_| b.left_undecided(&id, 0));
            });
            go.wait();
            std::thread::sleep(std::time::Duration::from_micros(round * 5));
            a.upsert(gone);
            waits.join().unwrap();
            until(|| a.get("qt1").unwrap().state.decision == Decision::Escalated && !user.lock().unwrap().is_empty());
            std::thread::sleep(std::time::Duration::from_millis(15));
            assert_eq!((user.lock().unwrap().len(), a.get("qt1").unwrap().reason.as_str()), (1, STANDS), "{round}: {user:?}");
        }
    }

    /// Its time is over and it still stands there: nobody took it back.
    #[test]
    fn a_prompt_that_outlives_its_countdown_is_the_users() {
        let (a, _, answered, user, _) = keeper();
        a.upsert(counting("t1", COUNT, now() - SLACK_MS - 3_500, 5));
        a.left_undecided(&a.get("qt1").unwrap(), 1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(a.get("qt1").unwrap().state.decision, Decision::Deciding, "not before its time");
        until(|| a.get("qt1").unwrap().state.decision == Decision::Escalated);
        until(|| user.lock().unwrap().len() == 1);
        assert_eq!((a.get("qt1").unwrap().reason.as_str(), answered.lock().unwrap().len()), (STANDS, 0));
    }

    #[test]
    fn a_refusal_is_written_down_and_its_tower_hears_of_it() {
        let (mut a, told, _, user, lines) = keeper();
        // Its result comes a moment after the prompt is gone.
        let looks = Arc::new(Mutex::new(0));
        let n = looks.clone();
        a.transcripts.refused = Arc::new(move |_: &QuestionSet| {
            *n.lock().unwrap() += 1;
            (*n.lock().unwrap() > 1).then_some(true)
        });
        let set = counting("t1", COUNT, now() - 116_000, 116);
        assert!(gone(&a, &set));
        let e = lines.lock().unwrap().clone();
        assert_eq!((e.len(), e[0].status.as_deref(), e[0].record), (1, Some("stopped"), true));
        assert!(e[0].text.ends_with(" -> Claude Code refused it by itself, as nobody answered in time"), "{}", e[0].text);
        until(|| !told.lock().unwrap().is_empty());
        let note = told.lock().unwrap()[0].clone();
        assert!(note.starts_with("[question] t1 qt1 is over: ") && crate::brain::is_question_prompt(&note) && crate::brain::session_in(&note).as_deref() == Some("t1") && note.contains(COUNT) && note.contains("mktemp -d") && note.contains("don't raise it"), "{note}");
        assert!(user.lock().unwrap().is_empty());
        // All the way: the session goes on after its prompt, and nothing says that somebody answered it.
        let (mut a, _, _, user, lines) = keeper();
        a.transcripts.refused = Arc::new(|_: &QuestionSet| Some(true));
        a.upsert(counting("t1", COUNT, now() - 116_000, 116));
        a.seen("t1", &Value::Null, &SessionStatus::parse("working"));
        until(|| !lines.lock().unwrap().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(100));
        let e = lines.lock().unwrap().clone();
        assert!(e.len() == 1 && e[0].status.as_deref() == Some("stopped") && user.lock().unwrap().is_empty(), "{e:?}");
        assert_eq!(a.upsert(counting("t1", COUNT, now(), 116)).reason, AGAIN);
        // Answered by the user in its terminal, in time or refused by them: as before.
        for (said, closed) in [(Some(false), 116_000), (None, 116_000), (Some(true), 30_000)] {
            let (mut a, told, _, _, lines) = keeper();
            a.waits.words_ms = 50;
            a.transcripts.refused = Arc::new(move |_: &QuestionSet| said);
            let x = There { set: set.clone(), decision: None, over: false, closed_ms: set.at_ms + closed, words: None, not_users: false, recorded: false };
            assert!(!a.withdrew(&x) && lines.lock().unwrap().is_empty() && told.lock().unwrap().is_empty(), "{said:?} {closed}");
        }
    }

    #[test]
    fn the_same_removal_a_second_time_is_the_users() {
        let refused = |command: &str, at_ms: u64| {
            let (mut a, _, _, user, _) = keeper();
            a.transcripts.refused = Arc::new(|_: &QuestionSet| Some(true));
            assert!(gone(&a, &counting("t1", command, at_ms, 116)));
            (a, user)
        };
        let ago = |min: u64| now() - min * 60_000;
        // An hour later: the same command, or another way to delete the same.
        let again = format!("cd /tmp/shop; {}", TIDY.replace("boats", "jetties"));
        for (first, then) in [(COUNT, COUNT), (TIDY, TIDY), (TIDY, again.as_str())] {
            let (a, user) = refused(first, ago(60));
            let s = a.upsert(counting("t1", then, now(), 116));
            assert_eq!((s.state.decision, s.reason.as_str(), user.lock().unwrap().len()), (Decision::Escalated, AGAIN, 1), "{then}");
        }
        // Another removal: its own quiet time, but not right after the refusal. Another session's is its own.
        let other = "node scripts/count.js jetties";
        for (session, min, theirs) in [("t1", 60, false), ("t1", 5, true), ("t2", 5, false)] {
            let (a, _) = refused(COUNT, ago(min));
            let s = a.upsert(counting(session, other, now(), 116));
            assert_eq!(s.state.decision == Decision::Escalated, theirs, "{session} {min}");
            assert!(!theirs || (s.reason.starts_with(SOON) && s.reason.ends_with(COUNT)), "{}", s.reason);
        }
        let (a, _) = refused(COUNT, ago(60));
        assert_eq!(a.upsert(counting("t2", COUNT, now(), 116)).state.decision, Decision::Deciding, "another session's own");
        // A new session in the same terminal hasn't been refused anything.
        let (a, _) = refused(COUNT, ago(60));
        a.inner.lock().unwrap().withdrawn[0].created_ms = Some(1);
        assert_eq!(a.upsert(QuestionSet { created_ms: Some(2), ..counting("t1", COUNT, now(), 116) }).state.decision, Decision::Deciding);
    }

    /// Kept over a restart: what was refused, and a prompt still counting down.
    #[test]
    fn a_restart_keeps_what_was_refused_and_makes_no_card() {
        let path = std::env::temp_dir().join(format!("tower-withdrawn-{}/questions.json", std::process::id()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (a, ..) = keeper();
        let mut a = a.stored_at(path.clone());
        a.transcripts.refused = Arc::new(|_: &QuestionSet| Some(true));
        assert!(gone(&a, &counting("t1", TIDY, now() - 116_000, 116)));
        // With no prompt left on any screen too.
        let (c, ..) = keeper();
        let c = c.stored_at(path.clone());
        c.restore();
        assert_eq!(c.inner.lock().unwrap().withdrawn.len(), 1);
        a.upsert(counting("t2", COUNT, now(), 116));
        let (b, _, answered, user, _) = keeper();
        let b = b.stored_at(path.clone());
        let saved: Saved = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        b.restore_from(saved, &mut |_: &str| Terminal::Unknown, &|_| true, now());
        assert_eq!(b.get("qt2").unwrap().state.decision, Decision::Deciding);
        assert_eq!(sure(&b, "qt2").state.decision, Decision::Deciding);
        assert_eq!(b.upsert(counting("t1", TIDY, now(), 116)).reason, AGAIN);
        assert_eq!((answered.lock().unwrap().len(), user.lock().unwrap().len()), (0, 1));
        // (A look still waiting may write there a last time.)
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The radar's row says nothing of a session's process.
    #[test]
    fn the_transcript_is_found_from_the_radars_row_too() {
        let row = json!({ "address": "t1", "status": { "state": "done", "app": "claude-code" } });
        let full = json!({ "address": "t1", "status": { "state": "done", "app": "claude-code" }, "foreground": { "pid": 7 } });
        let get = |a: &str| (a == "t1").then(|| full.clone());
        assert_eq!((process("t1", &row, &get), process("t1", &Value::Null, &get), process("t1", &full, &|_| None)), (Some(7), Some(7), Some(7)));
        // One of another program, on another machine, or gone.
        let codex = json!({ "address": "t1", "status": { "app": "codex" }, "foreground": { "pid": 7 } });
        assert_eq!((process("t1", &codex, &get), process("mini/t1", &full, &get), process("t2", &row, &get)), (None, None, None));
    }

    #[test]
    fn a_session_that_stops_on_a_refusal_is_the_users_and_says_what_was_refused() {
        let call = Call { command: "rm -rf /tmp/shop/photos".into(), what: "Clear the old boat photos".into(), ..Default::default() };
        let ends = |call: Option<Call>, message: &str, own: &[&str]| {
            let (mut a, told, _, user, _) = keeper();
            if let Some(c) = &call {
                a.inner.lock().unwrap().withdrawn.push(Withdrawn { session: "t1".into(), command: c.command.clone(), own: own.iter().map(|o| o.to_string()).collect(), at_ms: now(), ..Default::default() });
            }
            a.transcripts.stopped_on = Arc::new(move |_: &str, _: &Value| call.clone());
            let context = a.after_refusal("t1", "Shop", None, &json!({}), message, questions::waits_for_user(message).is_some(), "Sort the photos".into(), false, false);
            let said = user.lock().unwrap().clone();
            (a.list(), context, said, told)
        };
        let report = "The photos are sorted. The old ones are still there: the removal was refused.";
        let (sets, context, said, told) = ends(Some(call.clone()), report, &[]);
        assert_eq!((sets.len(), sets[0].state.decision, said.len(), told.lock().unwrap().len()), (1, Decision::Escalated, 1, 0));
        assert!(sets[0].title.contains("refused") && sets[0].title.contains("Clear the old boat photos (rm -rf /tmp/shop/photos)"), "{}", sets[0].title);
        assert_eq!(context, "Sort the photos; a removal was refused just before: Clear the old boat photos");
        // What it asks or waits for has its own card, and that says it too.
        for asks in ["The photos are sorted. Shall I delete the old ones?", "The photos are sorted. Waiting on you: please delete the old ones."] {
            let (sets, says, ..) = ends(Some(call.clone()), asks, &[]);
            assert!(sets.is_empty() && says == context, "{asks}: {sets:?}");
        }
        // Its own temporary files may stay: no card, and its space's tower hears that it stopped there.
        let own = ["/tmp/claude-1/s/7/scratchpad/out"];
        let (sets, _, said, told) = ends(Some(call.clone()), report, &own);
        until(|| !told.lock().unwrap().is_empty());
        let note = told.lock().unwrap()[0].clone();
        assert!(sets.is_empty() && said.is_empty() && note.starts_with("[watch] t1 (Shop) stopped right after") && note.contains("open task"), "{note}");
        assert!(crate::brain::is_note_prompt(&note) && crate::brain::session_in(&note).as_deref() == Some("t1"));
        // (Not when it asks something: that has its card.) Nor when nothing was refused.
        let asked = ends(Some(call.clone()), "The photos are sorted. Shall I delete the old ones?", &own).3;
        let (sets, context, _, none) = ends(None, report, &[]);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(sets.is_empty() && context == "Sort the photos" && asked.lock().unwrap().is_empty() && none.lock().unwrap().is_empty());
    }

    /// Where the prompt's command isn't known, its card shows the prompt as it is, with the time that is left. That
    /// time is no news: what the user put on hold stays there until it asks something else.
    #[test]
    fn a_prompt_on_hold_stays_there_while_its_countdown_runs() {
        let (a, _, _, user, _) = keeper();
        let dir = super::super::tests::tmp("counts-on-hold");
        let d = super::super::super::decisions::Decisions::at(a.shared.clone(), dir.0.join("decisions.json"));
        let a = a.with_decisions(d.clone());
        let at = now();
        let shown = |secs: u64| QuestionSet { command: String::new(), ..counting("t1", "sudo rm -rf /srv/gate", at, secs) };
        let set = a.upsert(shown(116));
        a.escalate(&set.id, "it is the user's");
        let id = d.list(None, false)["decisions"][0]["id"].as_str().unwrap().to_string();
        assert!(d.list(None, false)["decisions"][0]["detail"].as_str().unwrap().contains("in 1:56"));
        d.hold_with(&id, "after lunch", false, "mac").unwrap();
        let held = || d.list(None, false)["on_hold"].as_array().unwrap().len();
        let over = QuestionSet { detail: questions::steady(&shown(110).detail), ..shown(110) };
        for (what, set) in [("three seconds on", shown(113)), ("its countdown is over", over.clone())] {
            a.upsert(set);
            assert_eq!((held(), user.lock().unwrap().len()), (1, 1), "{what}");
        }
        // Another line in it, and one more on top as its countdown goes: that can be the next prompt, which ends the same.
        let more = shown(107);
        for (what, detail) in [("under", format!("{}\n│ and the fence", more.detail)), ("on top", format!("│ cd /srv/yard\n{}", over.detail))] {
            a.upsert(QuestionSet { detail, ..more.clone() });
            let back = d.list(None, false)["decisions"][0].clone();
            assert_eq!((held(), &back["id"], &back["back"]["why"]), (0, &json!(id), &json!("it has more to read")), "{what}");
            a.upsert(shown(104));
            d.hold_with(&id, "after lunch", false, "mac").unwrap();
        }
    }
}
