//! The buttons of a card the tower leaves to the user with nothing to tap:
//! a session's turn that ended waiting for them (`questions::WAITS`), or a
//! question at the end of a turn they typed in its terminal
//! (`questions::TYPED_THERE`). The brain isn't asked about those, so they
//! came with no answers at all, only the field for the user's own words.
//!
//! - **Its own**: two or three choices (`derive`), read from what the
//!   session said by one headless call (as `covered::judge` reads: the
//!   default account, `[brains] model` at low effort, no tools, nothing
//!   kept, 60 s at most): a short label for each button, the tower's pick
//!   first with why. The card comes with them, and they never change from
//!   then on.
//! - **A button sends its label**, word for word, and nothing else. The
//!   model writes no other words for it, so none can hold a condition, a
//!   further step or a "don't" that the user never saw. Not the reason
//!   either: the windows and the phone may cut that, a label never.
//!   The two of `generic` are the exception: each sends its label in a whole
//!   sentence, always the same one.
//! - A card kept from before that sends its labels too (`labelled`), also one
//!   whose answers a tower wrote: nothing in it says who did. Where a label
//!   was cut, the button has the whole reply. Where a tower put the question
//!   in its own words, the session never saw that: it goes in front of the
//!   label ("Delete the old menu? Yes").
//! - **Else** `generic` ("Go ahead", "Not yet"): when none can be read, or
//!   none are there in fifteen seconds. Never a card without a button.
//! - Each is a recommendation of the set's one question (its reply is the
//!   label), so the card, the queue's decision (its `options`, the
//!   phone's buttons) and the answer that is typed in all work as for any
//!   question the tower reads. "Other" stays below.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::questions::Rec;

/// The generic buttons, when nothing more fitting is known.
pub fn generic() -> Vec<Rec> {
    vec![
        Rec { label: "Go ahead".into(), why: String::new(), choice: json!({ "other": "Go ahead with what you proposed." }), ..Default::default() },
        Rec { label: "Not yet".into(), why: String::new(), choice: json!({ "other": "Not yet: hold off and wait for me." }), ..Default::default() },
    ]
}

/// The answers of a card kept from before an update: whatever else one was to
/// send that the card never showed, it sends its label now. A label that
/// was cut doesn't say all it decides: the button gets the whole reply, on one
/// line. Either way it sends what stands on the card, and which answers there
/// are, their order and their reasons stay. `question`: the card's, where a
/// tower worded it (`questions::in_its_own_words`): "Yes" alone would say
/// nothing to a session that never saw it.
pub fn labelled(recs: Vec<Rec>, question: Option<&str>) -> Vec<Rec> {
    if recs == generic() {
        return recs;
    }
    let says = |r: Rec| match r.choice["other"].as_str() {
        Some(o) if o != r.label => {
            let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            let (label, asked) = if r.label.ends_with('…') { (line(o), String::new()) } else { (r.label, line(question.unwrap_or_default())) };
            let sends = match asked.chars().last() {
                None => label.clone(),
                Some(c) if c.is_alphanumeric() => format!("{asked}: {label}"),
                Some(_) => format!("{asked} {label}"),
            };
            Rec { choice: json!({ "other": sends }), label, why: r.why, was: r.was }
        }
        _ => r,
    };
    recs.into_iter().map(says).collect()
}

/// They are the generic ones.
#[cfg(test)]
pub fn is_generic(recs: &[Rec]) -> bool {
    recs == generic().as_slice()
}

/// Two or three choices of its own for what the session (`name`) said
/// (`message`, the end of its turn) and waits for (`request`). Err: the
/// model couldn't be asked, or answered nothing usable.
pub fn derive(name: &str, message: &str, request: &str) -> Result<Vec<Rec>> {
    parse(&crate::covered::ask(&prompt(name, message, request))?)
}

/// What the model is asked.
fn prompt(name: &str, message: &str, request: &str) -> String {
    format!(
        "A coding agent's terminal session (\"{}\") ended its turn waiting for the user. Offer the user two or three concrete answers \
         they could give, as buttons. Each is a label that says the whole decision in two to ten words, like \"Push and open the PR \
         into dev\", \"Push, no PR yet\", \"Delete the old copy, keep the backup\" or \"Not yet\". Pressing a button sends the \
         session its label, word for word, and nothing else. So a label must be clear to the session by itself, and what the session \
         has to wait for or must not do yet stands in it, where its message leaves that open. Only what the session proposed or asked \
         about, or holding off; never something the user must do by hand, and never more than it asked for. The first one is the \
         answer you would pick. Give a short reason for it, one plain \
         sentence for the user alone: the session never sees it, so it holds no instruction and no condition. Never say there what the \
         user has read, tested or done: you don't know it. Include a way to hold off when that is sensible.\n\n\
         <what_it_waits_for>{}</what_it_waits_for>\n<its_message>{}</its_message>\n\n\
         Answer with JSON only, no other words: {{\"options\": [{{\"label\": \"…\", \"why\": \"…\"}}, {{\"label\": \"…\"}}]}}",
        if name.is_empty() { "the session" } else { name },
        clip(request, 600),
        clip(message, 3000)
    )
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n { s.to_string() } else { format!("…{}", s.chars().rev().take(n).collect::<Vec<_>>().into_iter().rev().collect::<String>()) }
}

/// The most characters of a label: the button sends it as it is, so a longer
/// one isn't cut.
const LABEL: usize = 90;

/// The choices of the model's answer: two or three with a label, which is
/// what each sends. The first one's why is kept, for the user to read. What
/// else the model wrote for a button is not used: nobody would see it.
fn parse(out: &str) -> Result<Vec<Rec>> {
    let v: Value = crate::ticket::parse_reply(out)?;
    let Some(list) = v["options"].as_array() else { bail!("the answer has no \"options\"") };
    let mut recs: Vec<Rec> = vec![];
    for (i, o) in list.iter().enumerate() {
        let label = o["label"].as_str().unwrap_or("").trim();
        if label.is_empty() || label.chars().count() > LABEL {
            // Without its pick the next one would stand there as the tower's, and that may do more.
            if i == 0 {
                bail!("its first choice has no label a button can show");
            }
            continue;
        }
        if recs.iter().any(|r| r.label.eq_ignore_ascii_case(label)) {
            continue;
        }
        let why = if i == 0 { o["why"].as_str().unwrap_or("").trim() } else { "" };
        recs.push(Rec { label: label.into(), why: why.into(), choice: json!({ "other": label }), ..Default::default() });
        if recs.len() == 3 {
            break;
        }
    }
    if recs.len() < 2 {
        bail!("fewer than two choices came back");
    }
    Ok(recs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sends(r: &Rec) -> &str {
        r.choice["other"].as_str().unwrap()
    }

    #[test]
    fn the_models_choices_become_buttons_that_send_their_label() {
        let out = concat!(
            r#"{"type":"result","result":"{\"options\": ["#,
            r#"{\"label\": \"Publish the timetable, no mail yet\", \"why\": \"All ferries match the printed one.\"}, "#,
            r#"{\"label\": \"Publish it and send the mail\"}, "#,
            r#"{\"label\": \"Not yet\"}, "#,
            r#"{\"label\": \"A fourth\"}]}"}"#
        );
        let recs = parse(out).unwrap();
        assert_eq!(
            recs.iter().map(|r| (r.label.as_str(), r.why.as_str(), r.choice.clone())).collect::<Vec<_>>(),
            [
                ("Publish the timetable, no mail yet", "All ferries match the printed one.", json!({ "other": "Publish the timetable, no mail yet" })),
                ("Publish it and send the mail", "", json!({ "other": "Publish it and send the mail" })),
                ("Not yet", "", json!({ "other": "Not yet" })),
            ]
        );
        // Too few, or none usable: the generic ones stay.
        assert!(parse(r#"{"options": [{"label": "Go"}]}"#).is_err());
        assert!(parse(r#"{"options": [{"label": "Yes"}, {"label": ""}, {"label": "yes"}]}"#).is_err());
        assert!(parse("I'd push it").is_err());
        // Nor does the second one become the tower's pick when the first can't be shown whole.
        let long = "Push both of the commits ".repeat(5);
        for first in ["", long.trim()] {
            assert!(parse(&json!({ "options": [{ "label": first, "why": "x" }, { "label": "Push and merge" }, { "label": "No" }] }).to_string()).is_err());
        }
        let recs = parse(&json!({ "options": [{ "label": "No" }, { "label": long }, { "label": "Push" }] }).to_string()).unwrap();
        assert_eq!(recs.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["No", "Push"]);
    }

    /// The model may still write more for a button than its card shows (it
    /// was asked for that before), and a reason may be cut on a card: a
    /// condition, a "don't", a further step. The user may not know of it, so
    /// it isn't sent.
    #[test]
    fn nothing_goes_to_the_session_that_a_card_may_not_show() {
        let recs = parse(
            r#"{"options": [
                {"label": "Merge it now", "why": "It is ready. Leave the two faults for later.", "instruction": "Merge it, but do not install it."},
                {"label": "Merge and install", "why": "Only if nobody works today.", "instruction": "Merge it and install it only if nobody works today."},
                {"label": "Not yet", "instruction": "Don't merge, and close the other one."}]}"#,
        )
        .unwrap();
        for r in &recs {
            assert_eq!(r.choice, json!({ "other": r.label }));
        }
        assert_eq!(recs.iter().map(|r| r.why.as_str()).collect::<Vec<_>>(), ["It is ready. Leave the two faults for later.", "", ""]);
    }

    #[test]
    fn the_generic_buttons_go_ahead_or_hold_off() {
        let g = generic();
        assert_eq!(g.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Go ahead", "Not yet"]);
        assert!(is_generic(&g) && !is_generic(&g[..1]));
        let p = prompt("eyzflow", "Both commits are still local.", "your call on a push and PR");
        assert!(p.contains("(\"eyzflow\")") && p.contains("<what_it_waits_for>your call on a push and PR</what_it_waits_for>") && p.contains("{\"options\""));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// One real call (`cargo test live_choices -- --ignored`): the push/PR wait of the screenshot.
    #[test]
    #[ignore]
    fn live_choices() {
        let message = "Production confirms the number: Isa's filter returns 22 offers once these commits ship. Nothing else changes on my side. Both commits (1a235c3a, 8d2d649d) are still local on isa-requests-insight/eyzflow, waiting for your call on a push and PR.";
        let started = std::time::Instant::now();
        let recs = derive("eyzflow", message, "Both commits (1a235c3a, 8d2d649d) are still local on isa-requests-insight/eyzflow, waiting for your call on a push and PR.").unwrap();
        eprintln!("took {} ms: {recs:#?}", started.elapsed().as_millis());
        assert!((2..=3).contains(&recs.len()));
    }
}
