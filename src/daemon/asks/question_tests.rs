//! Claude's questions: told from the transcript and Herdr's word before the
//! screen, one card for one dialog, answered where they can be.

use super::command_tests::until;
use super::tests::{decided_auto, deciding, perm};
use super::*;
use crate::questions::dialog_tests::{ALL, Dialog, all, asked, screen};

fn prompt_screen() -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/questions/claude-permission.txt", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// What Herdr says of a session that asks, one that wants a permission, and one it knows nothing of.
fn says(kind: &str) -> Value {
    match kind {
        "question" => json!({ "state": "blocked", "kind": "question", "msg": "answer: Which colour should the garden gate get? (Dark green · Sea blue)" }),
        "permission" => json!({ "state": "blocked", "kind": "permission", "msg": "approve Bash: touch it" }),
        _ => json!({ "state": "blocked", "msg": "needs you" }),
    }
}

/// A question put as a permission is, in a look nobody knows: `prompt_screen`'s words over it, and it is no permission.
#[test]
fn a_question_with_a_prompts_words_is_no_prompt() {
    let screen = questions::parse_screen(&prompt_screen()).unwrap();
    let tabs = vec![questions::Tab { title: "Go".into(), question: screen.question.clone(), options: asked("three")[0].options.clone(), ..Default::default() }];
    for (says_it, beside, kind) in [("", false, "claude-ask"), ("permission", false, "claude-ask"), ("question", true, "claude-ask"), ("", true, "claude-ask"), ("permission", true, "claude-permission")] {
        let (s, tabs) = claudes_dialog(&prompt_screen(), &says(says_it), false, || Some(questions::Asked { tabs: tabs.clone(), beside, ..Default::default() }), || false).unwrap();
        assert_eq!(questions::build("t21", "shed", false, &s, tabs, "", "").kind, kind, "{says_it}, {beside}");
    }
}

/// Another look, as no Claude Code has drawn it so far: no tabs, no numbers' places, other key hints.
const NEXT_LOOK: &str = "────────────────────\n Claude would like to know (1 of 3)\n\n Which colour should the garden gate get?\n\n ❯ 1. Dark green (Recommended)\n   2. Sea blue\n   3. Leave it\n\n enter to choose · esc to cancel\n";

/// A question is never a permission: the open call says what it asks, whatever the screen looks like. A real prompt
/// stays one, also with a question of the same message still to come.
#[test]
fn an_open_question_is_told_from_the_transcript_before_the_screen() {
    let three = asked("three");
    let odd = "Something is drawn here that nobody knows.\n".to_string();
    // (What shows; what Herdr says; is a question open, and a command of its message; something in front) -> (kind, all known, only to be answered there).
    let ask = |there: bool| Some(("claude-ask", true, there));
    let only_seen = Some(("claude-ask", false, false));
    let prompt = Some(("claude-permission", false, false));
    for (what, text, says_it, open, covered, want) in [
        ("the newer look", screen("tools"), "question", "alone", false, ask(false)),
        ("Herdr says nothing of it", screen("tools"), "", "alone", false, ask(false)),
        ("Herdr is a step behind", screen("tools"), "permission", "alone", false, ask(false)),
        ("a question put as a permission is", screen("first"), "question", "alone", false, ask(false)),
        ("the next look", NEXT_LOOK.into(), "question", "alone", false, ask(true)),
        ("the next look, and Herdr says nothing of it", NEXT_LOOK.into(), "", "alone", false, ask(true)),
        ("half drawn", odd.clone(), "question", "alone", false, ask(true)),
        ("nothing at all", String::new(), "question", "alone", false, ask(true)),
        ("other words in the dialog", screen("first").replace("garden gate", "front door"), "question", "alone", false, ask(true)),
        ("a side chat in front of it", odd.clone(), "question", "alone", true, None),
        ("not in the transcript yet", screen("tools"), "question", "none", false, only_seen),
        ("not in the transcript yet, in the next look", NEXT_LOOK.into(), "question", "none", false, None),
        ("a command of the same message comes first", prompt_screen(), "permission", "beside", false, prompt),
        ("Herdr says nothing of that prompt", prompt_screen(), "", "beside", false, prompt),
        ("a prompt after a question that is over", prompt_screen(), "question", "none", false, prompt),
        ("a permission in a look nobody knows, a question to come", NEXT_LOOK.into(), "permission", "beside", false, prompt),
        ("the next look, and Herdr is a step behind", NEXT_LOOK.into(), "permission", "alone", false, ask(true)),
        ("the next look with a command to come, which Herdr hasn't heard of", NEXT_LOOK.into(), "", "beside", false, ask(true)),
        ("a helper's command, and no other of its message", prompt_screen(), "permission", "alone", false, prompt),
        ("a menu, no question anywhere", NEXT_LOOK.into(), "", "none", false, prompt),
    ] {
        let of = |tabs: &Vec<questions::Tab>, beside: bool| questions::Asked { tabs: tabs.clone(), beside, ..Default::default() };
        let got = claudes_dialog(&text, &says(says_it), false, || (open != "none").then(|| of(&three, open == "beside")), || covered).map(|(s, tabs)| questions::build("t21", "shed", false, &s, tabs, "", ""));
        assert_eq!(got.as_ref().map(|s| (s.kind.as_str(), s.exact, questions::only_there(s))), want, "{what}");
        if let Some(s) = got.filter(|s| s.exact) {
            assert!(s.tabs.iter().zip(&three).all(|(a, b)| questions::same_tab(a, b)) && s.tabs.len() == 3, "{what}: every tab, with its options");
        }
    }
}

type Shows = Arc<Mutex<(String, &'static str)>>;

/// A tower whose session `t21` asks the made-up questions, and shows what `Shows` holds. What its brain and the user hear.
#[allow(clippy::type_complexity)]
fn asking(first: &str) -> (Asks, super::super::decisions::Decisions, Shows, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
    let (mut a, d, user) = deciding(|| crate::tell::Level::Decisions);
    let told = Arc::new(Mutex::new(vec![]));
    let (t, shows) = (told.clone(), Arc::new(Mutex::new((first.to_string(), "question"))));
    a.brain = Arc::new(move |text: &str| t.lock().unwrap().push(text.to_string()));
    let s = shows.clone();
    a.looks = Arc::new(move |_: &str| {
        let (text, says_it) = s.lock().unwrap().clone();
        let status = says(says_it);
        match claudes_dialog(&text, &status, false, || Some(questions::Asked { tabs: asked("three"), ..Default::default() }), || false) {
            Some((s, tabs)) => Shown::Dialog(Box::new(QuestionSet { at_ms: crate::history::now_ms(), ..questions::build("t21", "shed", false, &s, tabs, "", "") })),
            None => Shown::Unread(json!({ "status": status })),
        }
    });
    (a, d, shows, told, user)
}

/// Three questions in one dialog, answered one after the other in the terminal: one set and one card all the way,
/// which the tower's brain hears of first.
#[test]
fn three_questions_in_one_dialog_are_one_card() {
    let (a, d, shows, told, user) = asking(&screen("first"));
    let first = a.refresh("t21").unwrap();
    assert_eq!((first.kind.as_str(), first.title.as_str(), first.state.decision.clone()), ("claude-ask", "3 questions: Paint, Tools, When", Decision::Deciding));
    until(|| !told.lock().unwrap().is_empty());
    let heard = told.lock().unwrap().clone();
    assert!(heard.len() == 1 && heard[0].starts_with(&format!("[question] t21 {}", first.id)), "{heard:?}");
    for words in ["Which colour should the garden gate get?", "Which tools go into the shed?", "When should the work start?", "Rain is likely."] {
        assert!(heard[0].contains(words), "the brain hears all of it: {words}");
    }
    assert!(user.lock().unwrap().is_empty(), "nobody but the brain so far");
    a.escalate(&first.id, "the user decides");
    let card = d.for_question(&first.id);
    assert_eq!(card.len(), 1);
    for (name, at) in [("picked-back", 0), ("tools", 1), ("tools-ticked", 1), ("own-typed", 1), ("low", 1), ("review-empty", 3), ("review", 3)] {
        shows.lock().unwrap().0 = screen(name);
        let now = a.refresh("t21").unwrap();
        assert_eq!((now.id.as_str(), now.current_tab, now.replaces.as_ref()), (first.id.as_str(), at, None), "{name}");
        assert_eq!((a.list().len(), d.for_question(&first.id)), (1, card.clone()), "{name}");
    }
    assert_eq!((told.lock().unwrap().len(), user.lock().unwrap().len()), (1, 1), "told once");
}

/// A question so long that only its end shows: what was answered before, on the tabs out of sight, stays answered.
#[test]
fn the_answers_out_of_sight_stay_known() {
    let (a, ..) = asking("");
    let long = asked("long");
    let of = |name: &str| questions::build("t22", "shed", false, &questions::asked_on(&screen(name), &long).unwrap(), Some(long.clone()), "", "");
    let mut first = of("long");
    (first.ticks_unknown, first.tabs[1].answered, first.tabs[1].answer) = (false, true, "In March".into());
    a.upsert(first.clone());
    let now = a.upsert(of("long-low-own"));
    assert_eq!((now.id.as_str(), now.tabs[0].answered, now.tabs[1].answered, now.tabs[1].answer.as_str()), (first.id.as_str(), false, true, "In March"));
}

/// It can take a while until the screen shows the question (a busy computer): the brain still hears of it first.
#[test]
fn a_question_that_is_slow_to_show_goes_to_the_brain_first() {
    let (mut a, _d, shows, told, user) = asking(NEXT_LOOK);
    let (looks, left) = (a.looks.clone(), Arc::new(AtomicU64::new(0)));
    let l = left.clone();
    a.looks = Arc::new(move |address: &str| {
        if l.fetch_add(1, Ordering::SeqCst) == 4 {
            shows.lock().unwrap().0 = screen("first");
        }
        looks(address)
    });
    a.seen("t21", &json!({ "address": "t21", "status": says("question") }), &SessionStatus::Blocked);
    super::tests::until("the brain hears of it", || !told.lock().unwrap().is_empty());
    let set = a.list().remove(0);
    assert_eq!((set.kind.as_str(), set.cut, set.state.decision.clone(), left.load(Ordering::SeqCst)), ("claude-ask", false, Decision::Deciding, 6));
    assert!(user.lock().unwrap().is_empty());
}

/// A look the tower doesn't know: the card has the whole question and says where it can be answered; nothing is pressed.
/// Once the screen can be matched, it is a card as any other.
#[test]
fn a_question_in_an_unknown_look_shows_whole_and_says_where_to_answer_it() {
    let (mut a, d, shows, told, _) = asking(NEXT_LOOK);
    let term = Arc::new(Mutex::new(Dialog::new(&asked("three"))));
    let t = term.clone();
    a.keys = Arc::new(move |_: &str| Box::new(Terminal(t.clone())));
    let set = a.refresh("t21").unwrap();
    assert_eq!((set.kind.as_str(), set.tabs.len(), set.state.decision.clone(), set.reason.as_str()), ("claude-ask", 3, Decision::Escalated, questions::ONLY_THERE));
    assert!(told.lock().unwrap().is_empty(), "there is nothing the brain could press");
    let card = d.listed(None, false)["decisions"][0].clone();
    assert_eq!((card["kind"].as_str(), card["title"].as_str()), (Some("question"), Some("Which colour should the garden gate get? (and 2 more)")));
    assert_eq!((card["why"].as_str(), card["cut"].as_bool(), card["question_id"].as_str()), (Some(questions::ONLY_THERE), Some(true), Some(set.id.as_str())));
    assert!(set.tabs.iter().zip(asked("three")).all(|(a, b)| questions::same_tab(a, &b)), "all of it is on the card");
    let e = a.answer(&set.id, &all(), true).unwrap_err().to_string();
    assert!(e.contains("nothing was typed") && e.contains("in the session itself"), "{e}");
    assert!(term.lock().unwrap().log.is_empty(), "not one key");
    assert_eq!(a.list().len(), 1, "its card stays");
    shows.lock().unwrap().0 = screen("first");
    let now = a.refresh("t21").unwrap();
    assert_eq!((now.id.as_str(), now.cut, now.state.decision.clone(), now.reason.as_str()), (set.id.as_str(), false, Decision::Escalated, "it needs your call"));
    let now = d.listed(None, false)["decisions"][0].clone();
    assert!(now["id"] == card["id"] && now["cut"].is_null() && now["why"] == "it needs your call", "the same card, and one like any other: {now}");
}

/// What was on the screen once stays answerable: a look that doesn't show it (half drawn, something in front) takes it
/// neither from the brain nor from the card, and an answer looks again.
#[test]
fn one_look_that_misses_it_changes_nothing() {
    let (mut a, _d, shows, told, user) = asking(&screen("tools"));
    let set = a.refresh("t21").unwrap();
    shows.lock().unwrap().0 = NEXT_LOOK.into();
    let now = a.refresh("t21").unwrap();
    assert_eq!((now.id.as_str(), now.cut, now.current_tab, now.state.decision.clone()), (set.id.as_str(), false, 1, Decision::Deciding));
    assert!(user.lock().unwrap().is_empty());
    super::tests::until("the brain heard of it", || told.lock().unwrap().len() == 1);
    let term = Arc::new(Mutex::new(Dialog::new(&asked("three"))));
    let (t, looks, left) = (term.clone(), a.looks.clone(), Arc::new(AtomicU64::new(0)));
    a.keys = Arc::new(move |_: &str| Box::new(Terminal(t.clone())));
    a.looks = Arc::new(move |address: &str| {
        if left.fetch_add(1, Ordering::SeqCst) == 1 {
            shows.lock().unwrap().0 = screen("first");
        }
        looks(address)
    });
    a.answer(&set.id, &all(), true).unwrap();
    assert_eq!(term.lock().unwrap().sent.clone().unwrap(), ALL);
}

struct Terminal(Arc<Mutex<Dialog>>);

impl questions::Term for Terminal {
    fn read(&mut self) -> String {
        self.0.lock().unwrap().show()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        questions::Term::keys(&mut *self.0.lock().unwrap(), keys)
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        questions::Term::paste(&mut *self.0.lock().unwrap(), text)
    }
}

/// The user's answers on the card go into the dialog, all of them and nothing else; what they had answered in the
/// terminal before stands.
#[test]
fn answers_on_the_card_go_into_the_newer_dialog() {
    for there in [false, true] {
        let (mut a, _d, shows, ..) = asking("");
        let term = Arc::new(Mutex::new(Dialog::new(&asked("three"))));
        if there {
            term.lock().unwrap().key("2");
        }
        shows.lock().unwrap().0 = term.lock().unwrap().show();
        let t = term.clone();
        a.keys = Arc::new(move |_: &str| Box::new(Terminal(t.clone())));
        let set = a.refresh("t21").unwrap();
        a.escalate(&set.id, "the user decides");
        a.answer(&set.id, &all(), true).unwrap();
        let sent = term.lock().unwrap().sent.clone().unwrap();
        assert_eq!(sent[1..], ALL[1..], "there: {there}");
        assert_eq!(sent[0], if there { "Sea blue" } else { ALL[0] }, "there: {there}");
    }
}

/// The tower's own answer stays out of a dialog it can't press, and out of one of a command.
#[test]
fn a_question_only_to_be_answered_there_is_the_users() {
    let there = questions::build("t21", "shed", false, &questions::unmatched(&asked("three")), Some(asked("three")), "", "");
    assert_eq!(questions::must_escalate(&there), Some(questions::ONLY_THERE));
    for policy in ["normal", "keep-moving", "ask-everything"] {
        assert_eq!(questions::decide(&there, Some("auto"), "it is small", policy), ("escalate".to_string(), questions::ONLY_THERE.to_string()), "{policy}");
    }
    // A card's reason follows what its screen says; that of a prompt isn't touched.
    let matched = QuestionSet { cut: false, ..there.clone() };
    assert_eq!(questions::reason_now(&there, "it costs money"), questions::ONLY_THERE);
    assert_eq!(questions::reason_now(&matched, "it costs money"), "it costs money");
    let cut = QuestionSet { cut: true, ..perm("approve Bash: x") };
    assert_eq!((questions::reason_now(&cut, "it needs your call"), questions::out_of_reach(&perm("approve Bash: x"))), (questions::UNREAD.to_string(), None));
}

/// Something else of its session is open while a question stands (a helper's command), or nobody can tell: not a key
/// goes in, and the card says why. Once that is over the same answer goes in. The tower's own answer becomes the user's.
#[test]
fn no_key_goes_to_a_question_with_something_open_beside_it() {
    for own in [false, true] {
        for open in [Some(true), None] {
            let (mut a, d, shows, ..) = asking("");
            let term = Arc::new(Mutex::new(Dialog::new(&asked("three"))));
            shows.lock().unwrap().0 = term.lock().unwrap().show();
            let (t, now) = (term.clone(), Arc::new(Mutex::new(open)));
            a.keys = Arc::new(move |_: &str| Box::new(Terminal(t.clone())));
            let is = now.clone();
            a.open_beside = Arc::new(move |_: &str| *is.lock().unwrap());
            let set = a.refresh("t21").unwrap();
            if own {
                let recs = Value::Array((0..3).map(|t| json!({ "tab": t, "options": [{ "label": "The first", "why": "", "choice": 0 }] })).collect());
                decided_auto(&a, &set.id, questions::parse_recs(&recs, &set).unwrap());
                a.auto_answer(&set.id);
                until(|| a.get(&set.id).is_some_and(|s| s.state.decision == Decision::Escalated && s.state.phase == Phase::Open));
                assert!(term.lock().unwrap().log.is_empty() && !d.for_question(&set.id).is_empty(), "{open:?}");
                continue;
            }
            a.escalate(&set.id, "the user decides");
            let e = a.answer(&set.id, &all(), true).unwrap_err().to_string();
            let card = d.for_question(&set.id)[0].clone();
            let why = d.get(&card).unwrap().again.unwrap().why;
            let word = if open.is_some() { "a helper or another command of that session is open too" } else { "whether that session waits for something else too can't be read" };
            assert!(e.contains(word) && why.contains(word), "{e} / {why}");
            assert!(term.lock().unwrap().log.is_empty() && a.get(&set.id).is_some(), "{open:?}");
            *now.lock().unwrap() = Some(false);
            a.answer(&set.id, &all(), true).unwrap();
            assert_eq!(term.lock().unwrap().sent.clone().unwrap(), ALL);
        }
    }
}
