use super::super::*;
use super::*;

pub(crate) fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/questions/claude-dialog-{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// The questions of a made-up call, as the transcript has them.
pub(crate) fn asked(name: &str) -> Vec<Tab> {
    let input = json!({ "questions": serde_json::from_str::<Value>(&fixture(&format!("{name}.json"))).unwrap() });
    let line = json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "tool_use", "id": "a", "name": "AskUserQuestion", "input": input }] } });
    transcript_questions(&line.to_string()).unwrap().tabs
}

fn one_of(tabs: &[Tab], i: usize) -> Vec<Tab> {
    vec![tabs[i].clone()]
}

pub(crate) fn screen(name: &str) -> String {
    fixture(&format!("{name}.txt"))
}

fn set_of(name: &str, tabs: &[Tab]) -> QuestionSet {
    build("t1", "shed", false, &asked_on(&screen(name), tabs).unwrap_or_else(|| panic!("{name} isn't matched")), Some(tabs.to_vec()), "answer: x", "")
}

/// Every screen here is Claude Code 2.1.358's own (2.1.357 draws the same), with made-up questions: which question it
/// shows, where its cursor is, and what is ticked.
#[test]
fn every_shape_of_the_newer_dialog_is_found_in_its_questions() {
    let (three, wide, long, para) = (asked("three"), asked("wide"), asked("long"), asked("para"));
    let (one, tools) = (one_of(&three, 0), one_of(&three, 1));
    let no = "";
    for (name, tabs, at, cursor, button, ticks) in [
        ("first", &three, 0, Some(1), false, "---"),
        ("tools", &three, 1, Some(1), false, "---"),
        ("tools-ticked", &three, 1, Some(1), false, "-x-"),
        ("next", &three, 1, None, true, "-x-"),
        ("own-empty", &three, 0, Some(4), false, "---"),
        ("own-back", &three, 0, Some(1), false, "x--"),
        ("own-typed", &three, 1, None, true, "-x-"),
        ("picked-back", &three, 0, Some(1), false, "x--"),
        ("review-empty", &three, 3, Some(1), false, "---"),
        ("review", &three, 3, Some(1), false, "xxx"),
        ("low", &three, 1, Some(1), false, "---"),
        ("low-next", &three, 1, None, true, "---"),
        ("one", &one, 0, Some(1), false, "-"),
        ("one-multi", &tools, 0, Some(1), false, "-"),
        ("narrow", &wide, 0, Some(1), false, "----"),
        ("narrowest", &wide, 0, Some(1), false, "----"),
        ("narrow-extras", &wide, 3, None, true, "xxxx"),
        ("narrow-review", &wide, 4, Some(1), false, "xxxx"),
        ("narrowest-review", &wide, 4, Some(1), false, "xxxx"),
        ("paragraphs", &para, 0, Some(1), false, "--"),
        ("proceed", &para, 1, Some(1), false, "--"),
        ("long-title-review", &para, 2, Some(1), false, "-x"),
        ("long", &long, 0, Some(1), false, no),
        ("long-low", &long, 0, Some(1), false, no),
        ("long-low-own", &long, 0, Some(3), false, no),
    ] {
        let s = asked_on(&screen(name), tabs).unwrap_or_else(|| panic!("{name} isn't matched"));
        let set = build("t1", "shed", false, &s, Some(tabs.clone()), "", "");
        assert_eq!((set.kind.as_str(), set.exact, set.cut, set.current_tab), ("claude-ask", true, false, at), "{name}");
        assert_eq!((s.cursor(), s.on_button), (cursor, button), "{name}");
        assert_eq!((s.scrolled, set.ticks_unknown), (ticks == no, ticks == no), "{name}");
        assert_eq!(s.tabs.iter().map(|(_, a)| if *a { 'x' } else { '-' }).collect::<String>(), ticks, "{name}");
        // Nothing of the screen gets into what is asked.
        assert!(set.tabs.iter().zip(tabs).all(|(a, b)| same_tab(a, b)), "{name}");
        // Another question of the same shape isn't it.
        let mut other = tabs.clone();
        other.iter_mut().for_each(|t| t.question = "What else is there to say about it?".into());
        assert!(s.kind == "review" || asked_on(&screen(name), &other).is_none(), "{name}: matched to another question");
        let mut other = tabs.clone();
        other.iter_mut().for_each(|t| t.options[0].label = "Something else entirely".into());
        assert!(s.kind == "review" || !s.options.iter().any(|o| o.n == 1) || asked_on(&screen(name), &other).is_none(), "{name}: matched to other options");
    }
}

/// All its screens are one question set, with one id: tab after tab, the review, a scrolled one.
#[test]
fn one_dialog_is_one_set_all_the_way() {
    let three = asked("three");
    let first = set_of("first", &three);
    assert_eq!((first.title.as_str(), first.submit_state.as_str()), ("3 questions: Paint, Tools, When", "answering"));
    for name in ["tools", "tools-ticked", "next", "own-empty", "own-typed", "picked-back", "review-empty", "review", "low"] {
        let now = set_of(name, &three);
        assert_eq!(now.id, first.id, "{name}");
        assert!(redrawn(&first, &now) && same_dialog(&first, &now), "{name}");
    }
    // Not matched to its screen, it is still that set.
    let there = build("t1", "shed", false, &unmatched(&three), Some(three.clone()), "", "");
    assert_eq!((there.id.as_str(), there.kind.as_str(), there.tabs.len(), only_there(&there)), (first.id.as_str(), "claude-ask", 3, true));
    // It follows the user from tab to tab, and once it can be matched again.
    assert!(!moved_on(&first, &screen("first")) && moved_on(&first, &screen("tools")) && moved_on(&first, &screen("review-empty")));
    assert!(moved_on(&set_of("tools", &three), &screen("tools-ticked")) && moved_on(&there, &screen("first")));
    assert!(!moved_on(&first, &screen("answered")), "no dialog: Herdr says that it is over");
    // Also to a long question of which only the end shows, and not while that one stays.
    let long = asked("long");
    let when = QuestionSet { current_tab: 1, ..set_of("long", &long) };
    assert!(moved_on(&when, &screen("long-low")) && !moved_on(&set_of("long", &long), &screen("long-low-own")));
}

/// A question may be put as a permission is ("Do you want to proceed?"), and a dialog may not be readable at all: one
/// under these tabs is never another kind, also where nothing else is known of it.
#[test]
fn a_question_in_the_newer_dialog_is_never_a_permission() {
    for name in ["first", "tools", "low", "narrow", "narrowest", "narrow-extras", "paragraphs", "proceed", "one", "one-multi", "review", "long-title-review"] {
        let s = parse_screen(&screen(name)).unwrap_or_else(|| panic!("{name}"));
        assert!(matches!(s.kind.as_str(), "ask" | "review"), "{name}: {}", s.kind);
        assert_eq!(build("t1", "shed", false, &s, None, "", "").kind, "claude-ask", "{name}");
    }
    let odd = screen("proceed").replace("    3. Type something else", "  <3> Type something else");
    assert!(parse_screen(&odd).is_none(), "a line it doesn't know");
    // Without the transcript, the tab on screen and the others by their titles.
    let s = parse_screen(&screen("tools")).unwrap();
    let set = build("t1", "shed", false, &s, None, "", "");
    assert!(!set.exact && set.tabs.iter().any(|t| t.question == "Which tools go into the shed?" && t.multi && t.options.len() == 3));
    assert_eq!(set.tabs.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["Paint", "Tools", "When"]);
}

/// A prompt under a dialog that is over, and a dialog somebody wrote about: only what stands at the end is up.
#[test]
fn only_the_dialog_at_the_end_is_up() {
    let prompt = std::fs::read_to_string(format!("{}/tests/fixtures/questions/claude-permission.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    for name in ["first", "review", "one"] {
        let both = format!("{}\n{prompt}", screen(name));
        assert_eq!(parse_screen(&both).map(|s| s.kind).as_deref(), Some("permission"), "{name}");
        assert!(asked_on(&both, &asked("three")).is_none(), "{name}");
    }
    let written = format!("⏺ The dialog looks like this:\n\n  Ask  Paint   Tools   Submit\n\n  Which one?\n    1. This\n    2. That\n\n{prompt}");
    assert_eq!(parse_screen(&written).map(|s| s.kind).as_deref(), Some("permission"));
    // The end of a long question is enough only with its own options, and when it is long enough to say something.
    let long = asked("long");
    let own = |from: &str, to: &str| asked_on(&screen("long-low").replace(from, to), &long).is_some();
    assert!(own("", "") && !own("1. Repair it", "1. Sell it") && !own("old pier?", "new pier?"));
    let twice = [long[0].clone(), Tab { title: "Again".into(), ..long[0].clone() }];
    assert!(asked_on(&screen("long-low"), &twice).is_none(), "two questions with the same end: nobody knows which");
}

#[test]
fn what_was_answered_there_is_read_off_it() {
    let (three, wide) = (asked("three"), asked("wide"));
    let answers = |name: &str, tabs: &[Tab]| set_of(name, tabs).tabs.iter().map(|t| if t.answered { t.answer.clone() } else { "-".into() }).collect::<Vec<_>>();
    assert_eq!(answers("picked-back", &three), ["Dark green (Recommended)", "-", "-"]);
    assert_eq!(answers("own-back", &three), ["Red like the barn, but only the front", "-", "-"]);
    assert_eq!(answers("tools-ticked", &three), ["-", "Watering can", "-"]);
    assert_eq!(answers("own-typed", &three), ["-", "A long hose and a lamp", "-"]);
    assert_eq!(answers("review", &three), ["Dark green (Recommended)", "Rake, Ladder", "Next week"]);
    assert_eq!(answers("narrow-review", &wide), ["Write it into the green book on the shelf in the shed, because the other one is full, and tell everybody where it is from now on, please", "4h", "1h", "A bench, A bell for the gate"]);
    assert_eq!(answers("narrowest-review", &wide), ["Only the names", "3h, with the digging", "1h", "A bench, A light"]);
    // A dialog whose tabs are out of sight keeps what was known of them.
    let long = asked("long");
    let mut was = set_of("long", &long);
    (was.tabs[1].answered, was.tabs[1].answer) = (true, "In March".into());
    let mut now = set_of("long-low", &long);
    keep_ticks(&mut now, &was);
    assert_eq!((now.tabs[0].answered, now.tabs[1].answered, now.tabs[1].answer.as_str()), (false, true, "In March"));
    let mut seen = set_of("review-empty", &three);
    keep_ticks(&mut seen, &set_of("review", &three));
    assert!(seen.tabs.iter().all(|t| !t.answered), "a screen that shows them says so itself");
    // Once it is over, the session says what was chosen.
    let set = set_of("first", &three);
    assert_eq!(chosen_on_screen(&set, &screen("answered")).as_deref(), Some("Paint: Dark green (Recommended); Tools: Rake, Ladder; When: Next week"));
    assert_eq!(chosen_on_screen(&set, &screen("declined")), None);
    assert_eq!(chosen_on_screen(&set, &screen("review")), None, "still up");
}

/// A call that never got its answer (its session was killed with the question open) is over once the session goes on.
#[test]
fn a_question_is_open_until_its_session_goes_on() {
    let ask = |id: &str| json!({ "type": "assistant", "message": { "id": id, "content": [{ "type": "tool_use", "id": "a", "name": "AskUserQuestion", "input": { "questions": [{ "header": "Paint", "question": "Which?", "options": [{ "label": "A" }] }] } }] } });
    let beside = json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "tool_use", "id": "b", "name": "Bash", "input": { "command": "ls" } }] } });
    let helper = json!({ "type": "assistant", "isSidechain": true, "message": { "id": "m7", "content": [{ "type": "text", "text": "Looking." }] } });
    let done = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "b", "content": "a.txt" }] } });
    let own = json!({ "type": "user", "rowSource": "local", "message": { "content": "<command-name>/effort</command-name>" } });
    let next = json!({ "type": "user", "message": { "content": "Paint it green." } });
    let on = json!({ "type": "assistant", "message": { "id": "m2", "content": [{ "type": "text", "text": "I go on." }] } });
    let open = |rows: &[&Value]| transcript_questions(&rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")).is_some();
    let first = ask("m1");
    assert!(open(&[&first]) && open(&[&first, &beside, &done]) && open(&[&beside, &first, &helper, &own]));
    assert!(!open(&[&first, &next]) && !open(&[&first, &on]) && !open(&[&first, &beside, &next]));
    assert!(open(&[&first, &next, &ask("m3")]), "asked again");
    // A command of the same message can have its prompt up first, until it has run; one of another message can't.
    let beside_it = |rows: &[&Value]| transcript_questions(&rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")).unwrap().beside;
    assert!(beside_it(&[&first, &beside]) && beside_it(&[&beside, &first]));
    assert!(!beside_it(&[&first]) && !beside_it(&[&first, &beside, &done]) && !beside_it(&[&beside, &ask("m2")]));
    let helpers = json!({ "type": "assistant", "isSidechain": true, "message": beside["message"] });
    assert!(!beside_it(&[&first, &helpers]));
    // Two calls in one message: the first one shows, then the other.
    let mut second = ask("m1");
    (second["message"]["content"][0]["id"], second["message"]["content"][0]["input"]["questions"][0]["header"]) = (json!("c"), json!("When"));
    let shows = |rows: &[&Value]| transcript_questions(&rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")).map(|a| a.tabs[0].title.clone());
    let answered = |id: &str| json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": "x" }] } });
    assert_eq!(shows(&[&first, &second]).as_deref(), Some("Paint"));
    assert_eq!(shows(&[&first, &second, &answered("a")]).as_deref(), Some("When"));
    assert_eq!(shows(&[&first, &second, &answered("a"), &answered("c")]), None);
}

// ---- typing ----

/// Claude Code's dialog since 2.1.355, as it behaved in sealed runs with made-up questions.
pub(crate) struct Dialog {
    asked: Vec<Tab>,
    /// The tab, and the row on it: 1.. its options, then the one for own words, then `Next` or `Submit`.
    at: usize,
    row: usize,
    ticks: Vec<Vec<bool>>,
    /// The ones ticked here, in that order.
    order: Vec<Vec<usize>>,
    picked: Vec<Option<usize>>,
    own: Vec<String>,
    /// So many options fit into the window.
    fit: usize,
    /// What went to the session, or that it was sent away.
    pub(crate) sent: Option<Vec<String>>,
    pub(crate) gone: bool,
    pub(crate) log: Vec<String>,
    /// Shows this once so many keys went in.
    pub(crate) then: Option<(usize, String)>,
}

impl Dialog {
    pub(crate) fn new(asked: &[Tab]) -> Dialog {
        let ticks = asked.iter().map(|t| vec![false; t.options.len() + 1]).collect();
        let n = asked.len();
        Dialog { asked: asked.to_vec(), at: 0, row: 1, ticks, order: vec![vec![]; n], picked: vec![None; n], own: vec![String::new(); n], fit: 9, sent: None, gone: false, log: vec![], then: None }
    }
    fn own_row(&self) -> usize {
        self.asked[self.at].options.len() + 1
    }
    fn answer(&self, t: usize) -> Option<String> {
        let tab = &self.asked[t];
        let words = |i: usize| tab.options.get(i).map_or(self.own[t].clone(), |o| o.label.clone());
        // (Several of them: as they were ticked, and one with a comma or a quotation mark in it as a JSON string.)
        let quoted = |w: String| if w.contains(", ") || w.contains('"') { json!(w).to_string() } else { w };
        let ticked = || (0..=tab.options.len()).filter(|i| self.ticks[t][*i]);
        let (first, then): (Vec<usize>, Vec<usize>) = (ticked().filter(|i| !self.order[t].contains(i)).collect(), self.order[t].clone());
        let of: Vec<String> = if tab.multi { first.into_iter().chain(then).map(words).map(quoted).collect() } else { self.picked[t].map(words).into_iter().collect() };
        (!of.is_empty()).then(|| of.join(", "))
    }
    fn send(&mut self) {
        self.sent = Some((0..self.asked.len()).map(|t| self.answer(t).unwrap_or("-".into())).collect());
        self.gone = true;
    }
    fn on(&mut self) {
        if self.asked.len() == 1 {
            return self.send();
        }
        (self.at, self.row) = (self.at + 1, 1);
    }
    pub(crate) fn show(&self) -> String {
        if let Some((_, other)) = self.then.as_ref().filter(|(n, _)| self.log.len() >= *n) {
            return other.clone();
        }
        if self.gone {
            return "⏺ Answered Claude's questions:\n\n❯ \n".into();
        }
        let mark = |n: usize| if self.row == n { "❯" } else { " " };
        let tick = |on: bool| if on { " ✔" } else { "" };
        let mut s = format!("⏺ So far.\n\n{}\n", "─".repeat(80));
        match self.asked.as_slice() {
            [one] => s += &format!("  Ask · {}\n\n", one.title),
            tabs => s += &format!("  Ask  {}   Submit\n\n", tabs.iter().enumerate().map(|(i, t)| format!("{}{}", t.title, tick(self.answer(i).is_some()))).collect::<Vec<_>>().join("   ")),
        }
        if self.at == self.asked.len() {
            for (i, t) in self.asked.iter().enumerate() {
                s += &format!("  {}:  {}\n", t.title, self.answer(i).unwrap_or("Not answered".into()).replace('\n', "\n          "));
            }
            return s + &format!("\n  {} 1. Submit answers\n  {} 2. Cancel\n\n  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel\n", mark(1), mark(2));
        }
        let (tab, last) = (&self.asked[self.at], self.own_row());
        s += &format!("  {}\n", tab.question);
        let from = self.row.min(last).saturating_sub(self.fit - 1).max(1);
        let to = (from + self.fit - 1).min(last);
        for n in from..=to {
            let (label, under) = match tab.options.get(n - 1) {
                Some(o) => (o.label.clone(), o.description.clone()),
                None if self.own[self.at].is_empty() => ("Type something else".into(), String::new()),
                None => (self.own[self.at].replace('\n', "\n           "), String::new()),
            };
            let arrow = if n == from && from > 1 && self.row != n { "↑" } else if n == to && to < last && self.row != n { "↓" } else { mark(n) };
            let (check, chosen) = if tab.multi { (format!("[{}] ", if self.ticks[self.at][n - 1] { "✔" } else { " " }), "") } else { (String::new(), tick(self.picked[self.at] == Some(n - 1))) };
            s += &format!("  {arrow} {n}. {check}{label}{chosen}\n");
            if !under.is_empty() {
                s += &format!("{}{under}\n", " ".repeat(if tab.multi { 11 } else { 7 }));
            }
        }
        if tab.multi {
            s += &format!("  {}    {}\n", mark(last + 1), if self.asked.len() == 1 { "Submit" } else { "Next" });
        }
        if last > to - from + 1 {
            s += &format!("  +{} more options\n", last - (to - from + 1));
        } else {
            s += "\n";
        }
        s + "  ↑/↓ to navigate · enter to select · esc to cancel\n"
    }
    /// A tick set, or taken away.
    fn tick(&mut self, i: usize) {
        let t = self.at;
        self.ticks[t][i] ^= true;
        self.order[t].retain(|o| *o != i);
        if self.ticks[t][i] {
            self.order[t].push(i);
        }
    }
    fn enter(&mut self) {
        if self.at == self.asked.len() {
            return if self.row == 1 { self.send() } else { self.gone = true };
        }
        let (own, t) = (self.own_row(), self.at);
        match self.asked[t].multi {
            true if self.row == own + 1 => self.on(),
            true if self.row == own => self.row += 1,
            true => self.tick(self.row - 1),
            false if self.row == own && self.own[t].is_empty() => {}
            false => {
                self.picked[t] = Some(self.row - 1);
                self.on();
            }
        }
    }
    pub(crate) fn key(&mut self, k: &str) {
        self.log.push(k.into());
        if self.gone || k == "f12" {
            return;
        }
        let review = self.at == self.asked.len();
        let own = if review { 0 } else { self.own_row() };
        let last = if review { 2 } else { own + usize::from(self.asked[self.at].multi) };
        match k {
            "up" => self.row = (self.row - 1).max(1),
            "down" => self.row = (self.row + 1).min(last),
            "enter" => self.enter(),
            // Into the words, also while there are none.
            k if !review && self.row == own => {
                if k != "left" && k != "right" {
                    self.own[self.at] += k;
                    if !self.ticks[self.at][own - 1] {
                        self.tick(own - 1);
                    }
                }
            }
            "left" if self.at > 0 && self.row <= last.max(own) && (review || self.row < own) => (self.at, self.row) = (self.at - 1, 1),
            "right" if !review && self.asked.len() > 1 && self.row < own => (self.at, self.row) = (self.at + 1, 1),
            "left" | "right" => {}
            // (No row has that number, or it is a letter: nothing happens.)
            n if n.parse().is_ok_and(|n: usize| n == 0 || n > if review { last } else { own }) || n.parse::<usize>().is_err() => {}
            n if review => {
                self.row = n.parse().unwrap();
                self.enter();
            }
            n => {
                let n: usize = n.parse().unwrap();
                match self.asked[self.at].multi {
                    true => self.tick(n - 1),
                    false if n == own => self.row = own,
                    false => {
                        self.picked[self.at] = Some(n - 1);
                        self.on();
                    }
                }
            }
        }
    }
}

impl Term for Dialog {
    fn read(&mut self) -> String {
        self.show()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        keys.iter().for_each(|k| self.key(k));
        Ok(())
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        if self.at == self.asked.len() || self.row != self.own_row() {
            bail!("pasted off its row");
        }
        self.log.push("paste".into());
        let own = self.row;
        self.own[self.at] += text;
        if !self.ticks[self.at][own - 1] {
            self.tick(own - 1);
        }
        self.enter();
        Ok(())
    }
}

fn read_now(d: &Dialog) -> QuestionSet {
    let s = asked_on(&d.show(), &d.asked).unwrap_or_else(|| panic!("not matched:\n{}", d.show()));
    build("t1", "shed", false, &s, Some(d.asked.clone()), "", "")
}

fn answer(tab: usize, choice: Value) -> Answer {
    Answer { tab, choice, attachments: vec![] }
}

pub(crate) fn all() -> Vec<Answer> {
    vec![answer(0, json!({ "other": "Red like the barn,\nbut only the front" })), answer(1, json!({ "options": [0, 2], "other": "A long hose, 20 m" })), answer(2, json!(1))]
}

pub(crate) const ALL: [&str; 3] = ["Red like the barn,\nbut only the front", "Rake, Ladder, \"A long hose, 20 m\"", "Next week"];

/// Every kind of answer, from wherever the cursor stands, in a window of any height: just what was chosen is sent, and
/// not a key of it lands in the words.
#[test]
fn the_newer_dialog_gets_just_the_answers() {
    let three = asked("three");
    for fit in [9, 3, 2] {
        for (at, row) in [(0, 1), (0, 4), (1, 1), (1, 4), (1, 5), (2, 3), (3, 1), (3, 2)] {
            let mut d = Dialog { fit, at, row, ..Dialog::new(&three) };
            let set = read_now(&d);
            drive(&mut d, &set, &all(), true).unwrap_or_else(|e| panic!("{fit} rows, from {at}/{row}: {e}\n{:?}\n{}", d.log, d.show()));
            assert_eq!(d.sent.as_deref().unwrap(), ALL, "{fit} rows, from {at}/{row}: {:?}", d.log);
        }
    }
    // Some of them ticked before, and what isn't wanted is taken away again.
    let mut d = Dialog::new(&three);
    (d.ticks[1], d.own[1]) = (vec![true, true, false, true], "a rope".into());
    let set = read_now(&d);
    drive(&mut d, &set, &[answer(0, json!(2)), answer(1, json!({ "options": [2] })), answer(2, json!(0))], true).unwrap();
    assert_eq!(d.sent.unwrap(), ["Leave it", "Ladder", "This week"]);
    // Everything is answered there, and the cursor stands on Cancel: a number would send before the last look.
    let mut d = Dialog { at: 3, row: 2, picked: vec![Some(0), None, Some(1)], ..Dialog::new(&three) };
    d.ticks[1][0] = true;
    let set = read_now(&d);
    drive(&mut d, &set, &[], true).unwrap();
    assert_eq!((d.sent.unwrap(), d.log), (["Dark green (Recommended)", "Rake", "Next week"].map(String::from).to_vec(), ["up", "enter"].map(String::from).to_vec()));
    // Only filled in.
    let mut d = Dialog::new(&three);
    let set = read_now(&d);
    drive(&mut d, &set, &all(), false).unwrap();
    assert!(d.sent.is_none() && (0..3).all(|t| d.answer(t).is_some()));
}

/// One question alone has no review: one choice goes at once, several go by their `Submit`, and only when they should.
#[test]
fn one_question_alone_is_sent_by_its_choice_or_its_submit() {
    let three = asked("three");
    for (choice, sent) in [(json!(1), "Sea blue"), (json!({ "other": "Blue, but only the front" }), "Blue, but only the front")] {
        let mut d = Dialog::new(&one_of(&three, 0));
        let set = read_now(&d);
        assert_eq!(set.submit_state, "single");
        drive(&mut d, &set, &[answer(0, choice)], true).unwrap();
        assert_eq!(d.sent.unwrap(), [sent]);
    }
    for (fit, row) in [(9, 1), (9, 5), (2, 1), (2, 4)] {
        let mut d = Dialog { fit, row, ..Dialog::new(&one_of(&three, 1)) };
        let set = read_now(&d);
        assert_eq!(set.submit_state, "answering");
        let choice = answer(0, json!({ "options": [0, 2], "other": "A lamp" }));
        drive(&mut d, &set, &[choice.clone()], true).unwrap_or_else(|e| panic!("{fit}/{row}: {e}\n{:?}", d.log));
        assert_eq!(d.sent.unwrap(), ["Rake, Ladder, A lamp"], "{fit}/{row}");
        let mut d = Dialog { fit, row, ..Dialog::new(&one_of(&three, 1)) };
        drive(&mut d, &set, &[choice], false).unwrap();
        assert_eq!((d.sent.is_none(), d.answer(0).as_deref()), (true, Some("Rake, Ladder, A lamp")), "{fit}/{row}: only filled in");
    }
}

/// Nothing is pressed, or nothing more, where the screen isn't what it should be.
#[test]
fn nothing_is_pressed_into_a_dialog_it_does_not_know() {
    let three = asked("three");
    let keys = |d: &Dialog| d.log.iter().filter(|k| *k != "f12").cloned().collect::<Vec<_>>();
    // Not matched: all its questions show, and it takes no answer from here.
    let there = build("t1", "shed", false, &unmatched(&three), Some(three.clone()), "", "");
    let mut d = Dialog::new(&three);
    assert_eq!(drive(&mut d, &there, &all(), true).unwrap_err().message, ONLY_THERE);
    assert!(d.log.is_empty());
    // It was matched, and looks like something else by now; or another question has its place.
    let other = Dialog::new(&asked("para")).show();
    for now in ["Pick one\n  (a) green\n  (b) blue\n".to_string(), other] {
        let set = read_now(&d);
        let mut d = Dialog { then: Some((0, now)), ..Dialog::new(&three) };
        assert!(drive(&mut d, &set, &all(), true).is_err());
        assert!(keys(&d).is_empty(), "{:?}", keys(&d));
    }
    // The user's own words stand in the row: they stay, and nothing goes in behind them.
    for t in [0, 1] {
        let mut d = Dialog::new(&three);
        d.own[t] = "my own".into();
        let set = read_now(&d);
        let e = drive(&mut d, &set, &[answer(t, json!({ "other": "Red" }))], true).unwrap_err();
        assert!(e.message.contains("other words stand there"), "{e}");
        assert_eq!((d.own[t].as_str(), d.sent.is_none()), ("my own", true));
    }
    // Answered in the terminal, which nobody could see when it was read.
    let mut d = Dialog { picked: vec![None, None, Some(0)], ..Dialog::new(&three) };
    let set = QuestionSet { ticks_unknown: true, ..read_now(&Dialog::new(&three)) };
    let e = drive(&mut d, &set, &[answer(2, json!(1))], true).unwrap_err();
    assert!(e.message.contains("answered in the terminal already"), "{e}");
    assert_eq!((d.picked[2], d.sent.is_none()), (Some(0), true));
    // A review that says something else than was chosen, or that not all is answered.
    let mut d = Dialog::new(&three);
    let set = read_now(&d);
    assert!(drive(&mut d, &set, &[answer(0, json!(1))], true).unwrap_err().message.contains("not every question"));
    assert!(d.sent.is_none());
    let mut d = Dialog { picked: vec![Some(0), None, Some(0)], ticks: vec![vec![false; 4], vec![true, false, false, false], vec![false; 3]], ..Dialog::new(&three) };
    let set = read_now(&d);
    let wrong = d.show().lines().take(3).collect::<Vec<_>>().join("\n") + "\n  Ask  Paint ✔   Tools ✔   When ✔   Submit\n\n  Paint:  Leave it\n  Tools:  Rake\n  When:   This week\n\n  ❯ 1. Submit answers\n    2. Cancel\n\n  enter to select · esc to cancel\n";
    d.then = Some((3, wrong));
    let e = drive(&mut d, &set, &[answer(0, json!(1))], true).unwrap_err();
    assert_eq!(e.message, "the review shows \"Leave it\" for Paint, not just your answer; nothing sent");
    assert!(d.sent.is_none() && !d.log.contains(&"enter".to_string()));
    // The chosen words stand there, at another question.
    let mut d = Dialog { picked: vec![Some(0), None, Some(0)], ticks: vec![vec![false; 4], vec![true, false, false, false], vec![false; 3]], ..Dialog::new(&three) };
    let at = "Ask  Paint ✔   Tools ✔   When ✔   Submit\n\n  Paint:  Leave it\n  Tools:  Rake, Sea blue\n  When:   This week\n\n  ❯ 1. Submit answers\n    2. Cancel\n\n  enter to select · esc to cancel\n";
    d.then = Some((3, format!("{}\n  {at}", "─".repeat(80))));
    let e = drive(&mut d, &set, &[answer(0, json!(1))], true).unwrap_err();
    assert!(e.message.contains("the review shows \"Leave it\" for Paint") && d.sent.is_none(), "{e}");
}

/// Somebody is at the dialog's keys too: `does` comes in behind the driver's `nth` key, while the dialog is drawn anew.
struct Beside<'a> {
    d: Dialog,
    nth: usize,
    does: &'a [&'a str],
    count: usize,
    /// What they did sent it: that is their own answer.
    theirs: bool,
}

impl Beside<'_> {
    fn went(&mut self) {
        self.count += 1;
        if self.count == self.nth && !self.d.gone {
            self.does.iter().for_each(|k| self.d.key(k));
            self.theirs = self.d.gone;
        }
    }
}

impl Term for Beside<'_> {
    fn read(&mut self) -> String {
        self.d.show()
    }
    fn keys(&mut self, keys: &[&str]) -> Result<()> {
        for k in keys {
            self.d.key(k);
            self.went();
        }
        Ok(())
    }
    fn paste(&mut self, text: &str) -> Result<()> {
        let r = self.d.paste(text);
        self.went();
        r
    }
}

/// Whatever somebody presses there while the answers go in: just what was chosen is sent, or nothing. One question of
/// several choices alone has no review: what a low window hides of it can't be looked at once more before its `Submit`.
#[test]
fn a_key_of_somebody_else_is_never_sent_with_the_answers() {
    let three = asked("three");
    let some = vec![answer(0, json!(1)), answer(1, json!({ "options": [0, 2] })), answer(2, json!(0))];
    let own = |t: usize| vec![answer(t, json!({ "other": "Red" }))];
    let (one, tools) = (one_of(&three, 0), one_of(&three, 1));
    let sorts = [
        ("own words", &three, all(), ALL.map(String::from).to_vec()),
        ("choices", &three, some, ["Sea blue", "Rake, Ladder", "This week"].map(String::from).to_vec()),
        ("quoted", &three, vec![answer(0, json!({ "other": "So \"red\", or so" })), answer(1, json!({ "options": [2], "other": "A \"long\" hose, 20 m" })), answer(2, json!(0))], ["So \"red\", or so", r#"Ladder, "A \"long\" hose, 20 m""#, "This week"].map(String::from).to_vec()),
        ("one, own words", &one, own(0), vec!["Red".to_string()]),
        ("one, a choice", &one, vec![answer(0, json!(1))], vec!["Sea blue".into()]),
        ("one, several", &tools, vec![answer(0, json!({ "options": [0, 2], "other": "A lamp" }))], vec!["Rake, Ladder, A lamp".into()]),
    ];
    let keys: [&[&str]; 15] = [&["x"], &["up", "x"], &["n", "o"], &[","], &["1"], &["2"], &["3"], &["4"], &["4", "x"], &["up"], &["down"], &["left"], &["right"], &["enter"], &["right", "2"]];
    // (Several choices stand there as they were ticked: the same ones in another order are the same answer.)
    let parts = |answers: &[String]| -> Vec<Vec<String>> {
        let sorted = |a: &String| {
            let mut p: Vec<String> = a.split(", ").map(String::from).collect();
            p.sort();
            p
        };
        answers.iter().map(sorted).collect()
    };
    let (mut sent, mut stopped, mut hidden, mut wrong) = (0, 0, 0, vec![]);
    for (what, tabs, answers, want) in &sorts {
        for fit in [9, 3, 2] {
            for does in keys {
                for nth in 1.. {
                    let d = Dialog { fit, ..Dialog::new(tabs) };
                    let set = read_now(&d);
                    let mut t = Beside { d, nth, does, count: 0, theirs: false };
                    let r = drive(&mut t, &set, answers, true);
                    if t.count < nth {
                        break;
                    }
                    // Nor do the card's words go in behind theirs, sent or not.
                    let card = |t: usize| answers.iter().find(|a| a.tab == t).and_then(|a| a.choice["other"].as_str());
                    for (i, own) in t.d.own.iter().enumerate() {
                        if card(i).is_some_and(|c| own.contains(c) && !own.starts_with(c)) {
                            wrong.push(format!("{what}, {fit} rows, {does:?} behind key {nth}: {own:?} stands there"));
                        }
                    }
                    match &t.d.sent {
                        Some(s) if parts(s) == parts(want) => sent += 1,
                        Some(_) if t.theirs => {}
                        Some(s) if set.tabs.len() == 1 && fit < 4 && s[0].split(", ").any(|p| p == "A lamp") => hidden += 1,
                        Some(s) => wrong.push(format!("{what}, {fit} rows, {does:?} behind key {nth}: {s:?}, {r:?}")),
                        None => stopped += 1,
                    }
                }
            }
        }
    }
    println!("sent {sent}, stopped {stopped}, hidden {hidden}, wrong {}", wrong.len());
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
    assert!(sent > 0 && stopped > 0);
}

/// The review's line for a tab, as Claude Code draws it, is held against the whole answer: every line of it, the signs
/// a terminal may draw otherwise left out.
#[test]
fn the_review_is_held_against_the_whole_answer() {
    let tools = &asked("three")[1];
    let pick = |options: &[usize], other: Option<&str>| Pick { options: options.to_vec(), other: other.map(String::from) };
    let lines = "Red like the barn,\nbut only the front\n\nand the back in spring";
    let signs = "Red ❤️ “like” the barn – 50 % … über’s → tab\there │ and 👩‍🌾 too";
    for (shows, p, fits) in [
        ("Red like the barn, but only the front and the back in spring", pick(&[], Some(lines)), true),
        ("Red like the barn, but only the front and the back in springx", pick(&[], Some(lines)), false),
        ("Red like the barn, but only the front", pick(&[], Some(lines)), false),
        ("Red ❤️ “like” the barn – 50 % … über’s → tab    here │ and 👩‍ too", pick(&[], Some(signs)), true),
        ("Red ❤️ “like” the barn – 50 % … übers → tab    here │ and 👩‍ too", pick(&[], Some(signs)), false),
        ("Do this: - first the hinges 1. then the boards", pick(&[], Some("Do this:\n  - first the hinges\n    1. then the boards")), true),
        ("👍", pick(&[], Some("👍")), true),
        ("n👍", pick(&[], Some("👍")), false),
        ("Rake, Ladder", pick(&[0, 2], None), true),
        ("Ladder, Rake", pick(&[0, 2], None), true),
        ("Ladder", pick(&[0, 2], None), false),
        ("Rake, Watering can, Ladder", pick(&[0, 2], None), false),
        ("Rake, Ladder,", pick(&[0, 2], None), false),
        ("Ladder, \"A hose, 20 m\"", pick(&[2], Some("A hose, 20 m")), true),
        ("Ladder, \"xA hose, 20 m\"", pick(&[2], Some("A hose, 20 m")), false),
        ("Ladder, \"A hose, 20 m\", Rake", pick(&[2], Some("A hose, 20 m")), false),
        (r#"Ladder, "Red,\nand \"blue\", too""#, pick(&[2], Some("Red,\nand \"blue\", too")), true),
        (r#"Ladder, "a \\ b, c""#, pick(&[2], Some("a \\ b, c")), true),
        ("Ladder, a,b", pick(&[2], Some("a,b")), true),
        ("Rake, Ladder, Rake it", pick(&[0, 2], Some("Rake it")), true),
        ("Not answered", pick(&[0], None), false),
        ("", pick(&[0], None), false),
    ] {
        assert_eq!(just_that(shows, tools, &p), fits, "{shows}");
    }
}

/// Answers that only a sign tells apart are held against each other with their signs: none passes as its opposite.
#[test]
fn an_answer_never_passes_as_one_with_another_sign() {
    let tab = |labels: &[&str]| Tab { multi: true, options: labels.iter().map(|l| Opt { label: l.to_string(), ..Default::default() }).collect(), ..Default::default() };
    for pair in [["5 MB ≤", "5 MB ≥"], ["A → B", "A ← B"], ["✅", "❌"], ["Up", "Up ↑"], ["Yes, ✅", "Yes, ❌"]] {
        let of = tab(&pair);
        for (i, shows) in pair.iter().enumerate() {
            for shows in [shows.to_string(), json!(shows).to_string()] {
                let fits = [0, 1].map(|n| just_that(&shows, &of, &Pick { options: vec![n], other: None }));
                assert_eq!(fits, [i == 0, i == 1], "{shows}");
            }
        }
        assert!(just_that(&pair.join(", "), &of, &Pick { options: vec![1, 0], other: None }), "{pair:?}");
        // Words of one's own beside such an option, too.
        let own = Pick { options: vec![], other: Some(pair[1].into()) };
        assert_eq!([pair[1], pair[0]].map(|shows| just_that(shows, &tab(&pair[..1]), &own)), [true, false], "{pair:?}");
    }
    // (Where nothing else looks like it, a sign that a terminal draws otherwise is no other answer.)
    let heart = Pick { options: vec![0], other: None };
    assert!(just_that("Red ❤️", &tab(&["Red ❤", "Blue"]), &heart) && just_that("Red", &tab(&["Red ❤", "Blue"]), &heart));
    assert!(just_that("Red ❤️", &tab(&["Red ❤", "Red ✿"]), &heart) && !just_that("Red ✿", &tab(&["Red ❤", "Red ✿"]), &heart));
}
