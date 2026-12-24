//! Answering what sessions ask, through the voice daemon (which reads the
//! dialog again and types the answers in, see `questions`): `tower answer`,
//! `tower dismiss`, `tower policy` and the orb's panel all go through here.

use anyhow::{Result, bail};
use serde_json::Value;

use crate::protocol::{self, Request};

/// The policies `tower policy` takes.
pub const POLICIES: [&str; 3] = ["normal", "keep-moving", "ask-everything"];

/// Answers a question set (`target`: its id, or a session's address) with
/// `answers` (`[{tab, choice, attachments?}]`); `submit` sends them (else
/// they are only filled in). What became of it: the set, or its card's reply
/// (`reading`: its words are read first). Pressed in a window: the
/// user's (`answer_as` for a command).
pub fn answer(target: &str, answers: Value, submit: bool) -> Result<Value> {
    answer_as(target, answers, submit, Some(crate::peers::PRESSED.into()), "")
}

/// `answer`, given by `from` (`peers::caller`), on what the user `said`.
pub fn answer_as(target: &str, answers: Value, submit: bool, from: Option<String>, said: &str) -> Result<Value> {
    let r = protocol::send(&Request::Answer { target: target.into(), answers, submit, from, said: said.trim().into() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    Ok(r.state.unwrap_or_default())
}

/// The user doesn't want to answer it here (pressed in a window).
pub fn dismiss(id: &str) -> Result<()> {
    dismiss_shown(id, vec![]).map(drop)
}

/// `dismiss`, pressed on a card that showed the question sets `shown`: what
/// it asks by now, unseen, isn't dismissed with it.
/// False: it does, and stays open.
pub fn dismiss_shown(id: &str, shown: Vec<String>) -> Result<bool> {
    let r = send_dismiss(Request::Dismiss { id: id.into(), from: Some(crate::peers::PRESSED.into()), said: String::new(), shown })?;
    Ok(r.state.is_none_or(|v| v["state"] != "open"))
}

/// `dismiss`, given by `from`, on what the user `said`. What is to be said of it (mostly nothing).
pub fn dismiss_as(id: &str, from: Option<String>, said: &str) -> Result<String> {
    send_dismiss(Request::Dismiss { id: id.into(), from, said: said.trim().into(), shown: vec![] }).map(|r| r.says())
}

fn send_dismiss(req: Request) -> Result<protocol::Response> {
    let r = protocol::send(&req)?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    Ok(r)
}

/// How questions are handled from now on: kept in config.toml, and told to
/// the daemon if it runs.
pub fn set_policy(policy: &str) -> Result<()> {
    if !POLICIES.contains(&policy) {
        bail!("tower policy normal|keep-moving|ask-everything");
    }
    crate::phone::set_question_policy(policy)?;
    let _ = protocol::send(&Request::Policy { policy: policy.into() });
    Ok(())
}
