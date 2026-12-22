//! Settings in the full window (W17 in the design): how the tower behaves,
//! in one place, a card each.
//!
//! - **How much it tells you** (`tower tell`): decisions, decisions and
//!   results, or everything.
//! - **Tower's model** (`tower model`): the model and the effort every
//!   tower brain is started on (the main one, and each space's own), what
//!   the running brain uses, and "Restart the tower's brain" when a
//!   restart is needed for the choice to apply.
//! - **Sessions' model** (`tower session-model`), beside it: the model and
//!   the effort every session the tower opens is started on (reviewers, bug
//!   spaces and the planner too), or the account's own.
//! - **Voice**: what it says out loud, `Off`, `Decisions` or `Replies and
//!   decisions` (`tower tell --voice`; off is `tower mute`), and, as a
//!   switch of its own, whether everything it says plays on this Mac
//!   (`tower mac-voice`).
//! - **Questions it answers for you**: the policy, as before.
//! - **Pull requests** (`tower automerge`): whether the tower merges
//!   reviewed PRs into dev itself (off until the user says so).
//! - **Follow and Mute**, per open space (the switches each space has at
//!   its top).
//! - **Behaviors**: a line, and the way to its view.
//! - **Phone** (`phone`), the width of the pane: where the tower can be
//!   reached now (the network, Tailscale), pairing a phone in place, and the
//!   paired phones. `Scope::Phone` opens Settings scrolled to it.
//! - **Accounts** (the accounts mod's) and the **projects** the launcher
//!   offers (`tower setups`), with the way to their page.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use crate::orb::look::{self, rgba};
use gpui_kit::component::{h_flex, v_flex};

use super::home::{SOFT, acts_row, mbtn, tg};
use super::window::whead;
use super::{Panel, glass};
use crate::orb::model::{self, Missions};
use crate::orb::nav::Scope;

/// What a tell level means, in a line.
pub(super) fn tell_line(level: Option<&str>) -> &'static str {
    match level {
        Some("decisions") => "Only what is yours reaches you. Everything else goes to the record.",
        Some("results") => "Also one receipt when something you asked for is finished.",
        Some("everything") => "Every event as it happens, as before.",
        _ => "Choose what reaches you. The rest goes to the record.",
    }
}

/// What a voice setting means, in a line (the design's words; `tell::Voice::says`).
pub(super) fn voice_line(voice: &str) -> &'static str {
    crate::tell::Voice::parse(voice).unwrap_or_default().says()
}

/// What the task-list switch means, in a line.
pub(super) fn todo_tools_line(on: bool) -> &'static str {
    if on {
        "On: the Claude sessions the tower starts keep a task list (Claude Code's own, off for current models unless asked for), so their progress reads step 3 of 7 and what is next. For sessions started from now on."
    } else {
        "Off: the sessions the tower starts get Claude Code's default, and their progress shows the call at work and their latest words."
    }
}

/// The same, while the user hasn't answered what it covers now
/// (`prscore::Reach::Asked`; `low_risk`: low-risk PRs are merged meanwhile).
pub(super) fn auto_merge_asked_line(low_risk: bool) -> &'static str {
    if low_risk {
        "Waiting for you: the tower merges low-risk PRs into dev, as before. Switch it on and it merges every PR into dev once its reviewer agrees and its CI passes; what only you decide (a migration, secrets, money, deleted data, infrastructure, auth, a confirmed break), and every merge into main or prod, still comes to you."
    } else {
        "Waiting for you: every PR comes to you to merge. Switch it on and the tower merges PRs into dev itself once their reviewer agrees and their CI passes; what only you decide (a migration, secrets, money, deleted data, infrastructure, auth, a confirmed break), and every merge into main or prod, still comes to you."
    }
}

/// What the auto-merge switch means, in a line.
pub(super) fn auto_merge_line(on: bool) -> &'static str {
    if on {
        "The tower merges a PR into dev itself once its reviewer agrees and its CI passes. These still come to you: a database migration, secrets, money, deleting data, a real infrastructure or deploy change, a real auth or security change, a confirmed break for someone else's code, a PR you hold, a check that failed or could have run and didn't, and every merge into main or prod."
    } else {
        "Off: every PR comes to you to merge. On, the tower merges PRs into dev itself once their reviewer agrees and their CI passes; what only you decide (a migration, secrets, money, deleted data, infrastructure, auth, a confirmed break), and every merge into main or prod, still comes to you."
    }
}

/// What the driving switch means, in a line.
pub(super) fn drive_line(on: bool) -> &'static str {
    if on {
        "When every session of a space has stopped short of its goal, its tower hands out the next step, until each thing that counts as done is shown. What only you can decide still comes to you. Stop a single space in its own view."
    } else {
        "Off: a space whose sessions have stopped waits for you. On, its tower hands out the next step toward its goal until it is met."
    }
}

/// What a questions policy means, in a line.
/// What the bug spaces' cap does.
pub(super) fn bug_cap_line(cap: u64) -> String {
    match cap {
        0 => "Every bug found off a goal opens its own space at once, with its session and its tower.".to_string(),
        n => format!(
            "At most {n} bug spaces at once. The rest wait in line, with no space and no tower yet, and open as one closes, or goes quiet or ready with nothing of it left running: a ready space whose session still runs keeps its place."
        ),
    }
}

/// What the cap on bug work's Claude processes does.
pub(super) fn bug_sessions_line(n: u64) -> String {
    match n {
        0 => "Bug work’s Claude processes aren’t counted.".to_string(),
        n => format!(
            "At most {n} Claude processes for bug work: each bug space’s session, its tower and its reviewer, counted as at least 3 a space. A new space opens only with room for its 3; a reviewer or tower past its space’s 3 waits too."
        ),
    }
}

/// What waiting for memory does, and what macOS says now.
pub(super) fn bug_memory_line(guard: &str, now: &crate::orb::model::LineMemory) -> String {
    let pressure = match guard {
        "off" => "Memory pressure doesn’t hold bug work back".to_string(),
        "critical" => "Nothing new starts for bug work (no space, session, reviewer or tower) while macOS reports critical memory pressure".to_string(),
        _ => "Nothing new starts for bug work (no space, session, reviewer or tower) while macOS reports memory pressure".to_string(),
    };
    let mut rule = pressure;
    if now.min_free_percent > 0 {
        rule += &format!(", while under {}% of the RAM is free", now.min_free_percent);
    }
    if now.max_swap_gb > 0 {
        rule += &format!(", or while {} GB of swap is in use and under {}% is free", now.max_swap_gb, now.min_free_percent * 2);
    }
    rule += ". When it stays tight, idle bug spaces’ towers stop until it eases.";
    let free = match (now.free_gb, now.free_percent) {
        (Some(gb), Some(p)) => format!(", {gb:.1} GB free ({p}%)"),
        _ => String::new(),
    };
    match (now.pressure.as_deref(), now.swap_used_gb) {
        (Some(p), Some(gb)) => format!("{rule} Now: {p}{free}, {gb:.1} GB of swap in use."),
        (Some(p), None) => format!("{rule} Now: {p}{free}."),
        _ => rule,
    }
}

pub(super) fn policy_line(policy: &str) -> &'static str {
    match policy {
        "keep-moving" => "It answers the borderline ones too.",
        "ask-everything" => "Nothing is answered for you: every question comes to your queue.",
        _ => "The tower answers routine questions and leaves the rest to you.",
    }
}

/// What the model's card says under its choices: what runs, and when a
/// choice applies (`says` is the tower's own sentence; it already says so
/// when a restart is needed, when the user's arguments win, or for Codex).
pub(super) fn model_line(m: &model::BrainModel) -> String {
    if m.restart_needed || m.locked_by_args || m.program == "codex" {
        m.says.clone()
    } else {
        format!("{} A change applies when the tower’s brain restarts.", m.says)
    }
}

/// What the sessions' model card says under its choices.
fn session_model_line(runs: &crate::config::RunsOn) -> String {
    format!(
        "The sessions the tower opens start on {}: those you ask for, launches, dispatches, reviewers, bug spaces and the planner. For sessions started from now on: one that runs keeps its own, and your accounts’ defaults stay as they are.",
        runs.says()
    )
}

/// What the talk key is, as the state's `talk_key` says it.
pub(super) fn talk_key_line(key: &str) -> &'static str {
    match key {
        "off" => "The talk key is off.",
        "needs-permission" => "The talk key needs Input Monitoring allowed for Herdr Core.",
        "left_ctrl" => "Talk key: left Control.",
        "right_ctrl" => "Talk key: right Control.",
        _ => "Talk key: Control.",
    }
}

/// `default and orca`, `a, b and c`.
pub(super) fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A card of the settings: its title and what is in it.
fn card(title: &str, items: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .w_full()
        .min_w_0()
        .p(px(14.0))
        .gap(px(9.0))
        .rounded(px(16.0))
        .bg(rgba(SOFT))
        .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
        .children(items)
        .into_any_element()
}

/// A paragraph of a card.
fn para(text: impl Into<SharedString>) -> AnyElement {
    div().text_size(px(13.0)).line_height(px(18.0)).text_color(glass().muted).child(text.into()).into_any_element()
}

impl Panel {
    /// `tower tell <level>`: chosen at once, and back if the tower refuses.
    pub(super) fn set_tell(&mut self, level: &'static str, cx: &mut Context<Self>) {
        if self.running("tell") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.tell = Some(level.to_string());
        }
        self.run("tell", vec!["tell".into(), level.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.tell = None;
            }
        });
    }

    /// `tower automerge on|off`: switched at once, and back if the tower refuses.
    pub(super) fn set_auto_merge(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.running("automerge") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.auto_merge = Some(on);
        }
        self.run("automerge", vec!["automerge".into(), if on { "on" } else { "off" }.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.auto_merge = None;
            }
        });
    }

    /// `tower drive on|off`: switched at once, and back if the tower refuses.
    fn set_drive(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.running("drive") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.drive = Some(on);
        }
        self.run("drive", vec!["drive".into(), if on { "on" } else { "off" }.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.drive = None;
            }
        });
    }

    /// `tower scoring preset <name>`: picked at once, and back if the tower refuses.
    pub(super) fn set_scoring(&mut self, preset: &'static str, cx: &mut Context<Self>) {
        if self.running("scoring") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.scoring = Some(preset.to_string());
        }
        self.run("scoring", vec!["scoring".into(), "preset".into(), preset.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.scoring = None;
            }
        });
    }

    /// `tower todo-tools on|off`: switched at once, and back if the tower refuses.
    pub(super) fn set_todo_tools(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.running("todo-tools") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.todo_tools = Some(on);
        }
        self.run("todo-tools", vec!["todo-tools".into(), if on { "on" } else { "off" }.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.todo_tools = None;
            }
        });
    }

    /// `tower finding cap <n>` or `tower finding cap --bug-sessions <n>`:
    /// chosen at once, and back if the tower refuses.
    pub(super) fn set_bug_cap(&mut self, spaces: Option<u64>, sessions: Option<u64>, cx: &mut Context<Self>) {
        if self.running("bug-cap") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.bug_cap = spaces.or(full.bug_cap);
            full.bug_sessions = sessions.or(full.bug_sessions);
        }
        let mut args = vec!["finding".to_string(), "cap".to_string()];
        args.extend(spaces.map(|n| n.to_string()));
        if let Some(n) = sessions {
            args.extend(["--bug-sessions".to_string(), n.to_string()]);
        }
        self.run("bug-cap", args, cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                (full.bug_cap, full.bug_sessions) = (None, None);
            }
        });
    }

    /// `tower finding cap --memory <warning|critical|off>`: chosen at once,
    /// and back if the tower refuses.
    pub(super) fn set_bug_memory(&mut self, guard: &'static str, cx: &mut Context<Self>) {
        if self.running("bug-cap") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.bug_memory = Some(guard.to_string());
        }
        let args = ["finding", "cap", "--memory", guard].map(String::from).to_vec();
        self.run("bug-cap", args, cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.bug_memory = None;
            }
        });
    }

    /// `tower tell --voice <off|decisions|replies>`: chosen at once, and back
    /// if the tower refuses.
    pub(super) fn set_voice(&mut self, voice: &'static str, cx: &mut Context<Self>) {
        if self.running("voice") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            full.voice = Some(voice.to_string());
        }
        self.run("voice", vec!["tell".into(), "--voice".into(), voice.into()], cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.voice = None;
            }
        });
    }

    /// `tower model <model>` or `tower model --effort <level>`: chosen at
    /// once, and back if the tower refuses. It is kept for the next start
    /// of a brain: nothing is typed into the one that runs.
    pub(super) fn set_model(&mut self, model: Option<String>, effort: Option<String>, cx: &mut Context<Self>) {
        if self.running("model") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            let chosen = full.model.get_or_insert_with(Default::default);
            if model.is_some() {
                chosen.0 = model.clone();
            }
            if effort.is_some() {
                chosen.1 = effort.clone();
            }
        }
        let mut args = vec!["model".to_string()];
        args.extend(model);
        if let Some(e) = effort {
            args.extend(["--effort".to_string(), e]);
        }
        self.run("model", args, cx, |this, result, _| {
            if result.is_err()
                && let Some(full) = this.full.as_mut()
            {
                full.model = None;
            }
        });
    }

    /// `tower session-model <model>` or `tower session-model --effort <level>`:
    /// chosen at once, and back if the tower refuses. For the next session it
    /// opens: nothing is typed into one that runs.
    fn set_session_model(&mut self, model: Option<String>, effort: Option<String>, cx: &mut Context<Self>) {
        if self.running("session-model") {
            return;
        }
        if let Some(full) = self.full.as_mut() {
            let chosen = full.session_model.get_or_insert_with(Default::default);
            chosen.0 = model.clone().or(chosen.0.take());
            chosen.1 = effort.clone().or(chosen.1.take());
        }
        let mut args = vec!["session-model".to_string()];
        args.extend(model);
        if let Some(e) = effort {
            args.extend(["--effort".to_string(), e]);
        }
        // Kept once it has run: config.toml says the same then, or what it was.
        self.run("session-model", args, cx, |this, _, _| {
            if let Some(full) = this.full.as_mut() {
                full.session_model = None;
            }
        });
    }

    /// "Restart the tower's brain": `tower model --restart`, so every brain
    /// that runs starts again on the setting.
    pub(super) fn restart_brains(&mut self, cx: &mut Context<Self>) {
        self.run("model", vec!["model".into(), "--restart".into()], cx, |_, _, _| {});
    }

    /// The questions policy: through the daemon, as the phone sets it.
    pub(super) fn set_policy(&mut self, policy: &'static str, cx: &mut Context<Self>) {
        self.asks.policy = Some(policy.to_string());
        if let Some(full) = self.full.as_mut() {
            full.notes.remove("policy");
        }
        let task = cx.background_executor().spawn(async move { crate::answers::set_policy(policy) });
        cx.spawn(async move |this, cx| {
            let failed = task.await.err();
            let _ = this.update(cx, |this, cx| {
                if let Some(e) = failed {
                    this.asks.policy = None;
                    if let Some(full) = this.full.as_mut() {
                        full.notes.insert("policy".into(), (false, format!("{e:#}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Another look, shown at once in both windows.
    pub(super) fn set_look(&mut self, choice: look::Choice, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let kept = look::choose(choice);
        if let Some(full) = self.full.as_mut() {
            full.notes.remove("look");
            if let Err(e) = kept {
                full.notes.insert("look".into(), (false, format!("Not kept for the next start: {e}")));
            }
        }
        super::dress(window, cx);
        cx.notify();
    }

    /// The settings' head and body.
    pub(super) fn settings_view(&mut self, missions: &Missions, cx: &mut Context<Self>) -> (AnyElement, Vec<AnyElement>) {
        let g = glass();
        let head = whead("Settings", vec![div().child("How the tower behaves, in one place.").into_any_element()], None);
        let (alive, said_voice, on_mac, talk_key, said_level, said_policy, behaviors, brains) = {
            let t = self.tower.read(cx);
            (
                t.alive,
                model::tell_voice(t.state.as_ref().unwrap_or(&serde_json::Value::Null)),
                t.voice_on_mac(),
                talk_key_line(t.s("talk_key").as_str().unwrap_or("")),
                t.state.as_ref().and_then(|s| model::tell_level(s)).map(String::from),
                t.s("question_policy").as_str().unwrap_or("normal").to_string(),
                t.s("behaviors").clone(),
                t.state.as_ref().filter(|_| t.alive).and_then(model::brain_model),
            )
        };
        // What was just chosen here, until the state says the same.
        if let Some(full) = self.full.as_mut()
            && full.tell.is_some()
            && full.tell == said_level
        {
            full.tell = None;
        }
        if self.asks.policy.as_deref() == Some(said_policy.as_str()) {
            self.asks.policy = None;
        }
        if let Some(full) = self.full.as_mut()
            && full.voice.as_deref() == Some(said_voice)
        {
            full.voice = None;
        }
        let voice_now = self.full.as_ref().and_then(|f| f.voice.clone()).unwrap_or_else(|| said_voice.to_string());
        let level = self.full.as_ref().and_then(|f| f.tell.clone()).or(said_level);
        let policy = self.asks.policy.clone().unwrap_or(said_policy);
        let seg = || h_flex().flex_wrap().gap(px(6.0));

        // How it looks: this Mac's choice, kept here and not by the daemon.
        let chosen = look::choice();
        let looks = card(
            "Look",
            vec![
                seg()
                    .children(look::Choice::ALL.map(|c| {
                        tg(SharedString::from(format!("look-{}", c.label())), c.label(), c == chosen).on_click(cx.listener(move |this, _, window, cx| this.set_look(c, window, cx)))
                    }))
                    .into_any_element(),
                para(chosen.says()),
            ]
            .into_iter()
            .chain(self.said("look"))
            .collect(),
        );

        let keys = card(
            "Keyboard",
            vec![
                v_flex()
                    .w_full()
                    .gap(px(5.0))
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .children(super::keys::KEYS.iter().map(|(key, does)| {
                        h_flex().w_full().items_start().gap(px(10.0)).child(div().w(px(82.0)).flex_none().font_weight(FontWeight::SEMIBOLD).child(*key)).child(div().flex_1().min_w_0().text_color(glass().muted).child(*does))
                    }))
                    .into_any_element(),
            ],
        );

        // How much it tells you.
        let tell = card(
            "How much it tells you",
            vec![
                seg()
                    .children([("decisions", "Decisions"), ("results", "Decisions and results"), ("everything", "Everything")].map(|(l, text)| {
                        tg(SharedString::from(format!("tell-{l}")), text, level.as_deref() == Some(l)).on_click(cx.listener(move |this, _, _, cx| this.set_tell(l, cx)))
                    }))
                    .into_any_element(),
                para(tell_line(level.as_deref())),
            ]
            .into_iter()
            .chain(self.said("tell"))
            .collect(),
        );

        // The model the tower's brains run on.
        let brain = match brains {
            None => card("Tower’s model", vec![para(if alive { "This tower doesn’t say what its brain runs on." } else { "The tower is off: its brain’s model shows here once it runs." })]),
            Some(m) => {
                // What was just chosen here, until the state says the same.
                if let Some(full) = self.full.as_mut()
                    && let Some((model, effort)) = &full.model
                    && model.as_deref().is_none_or(|x| x == m.model)
                    && effort.as_deref().is_none_or(|x| x == m.effort)
                    && !full.busy.contains("model")
                {
                    full.model = None;
                }
                let chosen = self.full.as_ref().and_then(|f| f.model.clone()).unwrap_or_default();
                let (model_now, effort_now) = (chosen.0.unwrap_or_else(|| m.model.clone()), chosen.1.unwrap_or_else(|| m.effort.clone()));
                let busy = self.running("model");
                let mut items = vec![
                    seg()
                        .children(m.models.iter().map(|c| {
                            let id = c.id.clone();
                            tg(SharedString::from(format!("model-{}", c.id)), &c.label, model_now == c.id).on_click(cx.listener(move |this, _, _, cx| this.set_model(Some(id.clone()), None, cx)))
                        }))
                        .into_any_element(),
                    seg()
                        .children(m.efforts.iter().map(|e| {
                            let level = e.clone();
                            tg(SharedString::from(format!("effort-{e}")), e, effort_now == *e).on_click(cx.listener(move |this, _, _, cx| this.set_model(None, Some(level.clone()), cx)))
                        }))
                        .into_any_element(),
                    para(model_line(&m)),
                ];
                if m.restart_needed || busy {
                    items.push(
                        acts_row()
                            .child(mbtn("model-restart", if busy { "Working…" } else { "Restart the tower’s brain" }, true, None).when(busy, |el| el.opacity(0.5)).when(!busy, |el| el.on_click(cx.listener(|this, _, _, cx| this.restart_brains(cx)))))
                            .child(div().min_w_0().text_size(px(12.0)).text_color(g.faint).child("It starts a new conversation."))
                            .into_any_element(),
                    );
                }
                items.extend(self.said("model"));
                card("Tower’s model", items)
            }
        };

        // The model the sessions it opens start on (config.toml's, read here as the task lists' switch is).
        let kept = crate::config::session_model();
        let chosen = self.full.as_ref().and_then(|f| f.session_model.clone()).unwrap_or_default();
        const OWN: &str = "default";
        let own = |v: Option<String>| v.unwrap_or_else(|| OWN.to_string());
        let (model_now, effort_now) = (chosen.0.unwrap_or_else(|| own(kept.0)), chosen.1.unwrap_or_else(|| own(kept.1)));
        let mut models = seg();
        for (id, label) in crate::brains::MODELS.into_iter().chain([(OWN, "Account’s own")]) {
            models = models.child(tg(SharedString::from(format!("session-model-{id}")), label, model_now == id).on_click(cx.listener(move |this, _, _, cx| this.set_session_model(Some(id.to_string()), None, cx))));
        }
        let mut efforts = seg();
        for (id, label) in crate::brains::EFFORTS.into_iter().map(|e| (e, e)).chain([(OWN, "Account’s own")]) {
            efforts = efforts.child(tg(SharedString::from(format!("session-effort-{id}")), label, effort_now == id).on_click(cx.listener(move |this, _, _, cx| this.set_session_model(None, Some(id.to_string()), cx))));
        }
        let runs = crate::config::RunsOn::of((None, None), Some(&model_now), Some(&effort_now));
        let session_model = card(
            "Sessions’ model",
            vec![models.into_any_element(), efforts.into_any_element()].into_iter().chain(runs.ok().map(|r| para(session_model_line(&r)))).chain(self.said("session-model")).collect(),
        );

        // Voice: what it says out loud, and (a switch of its own) where.
        let voice = card(
            "Voice",
            if alive {
                vec![
                    seg()
                        .children([("off", "Off"), ("decisions", "Decisions"), ("replies", "Replies and decisions")].map(|(v, text)| {
                            tg(SharedString::from(format!("voice-{v}")), text, voice_now == v).on_click(cx.listener(move |this, _, _, cx| this.set_voice(v, cx)))
                        }))
                        .into_any_element(),
                    para(format!("{} {talk_key}", voice_line(&voice_now))),
                    seg().child(tg("voice-mac", "Always on this Mac", on_mac).on_click(cx.listener(|_, _, _, cx| crate::orb::toggle_mac_voice(cx)))).into_any_element(),
                    para(if on_mac {
                        "Everything it says plays here, even while a phone is the voice."
                    } else {
                        "A phone that is the voice plays it, and hears its own replies; this Mac otherwise."
                    }),
                ]
                .into_iter()
                .chain(self.said("voice"))
                .collect()
            } else {
                vec![para("The tower is off: nothing is said.")]
            },
        );

        // Questions it answers for you.
        let questions = card(
            "Questions it answers for you",
            vec![
                seg()
                    .children([("normal", "Normal"), ("keep-moving", "Keep moving"), ("ask-everything", "Ask me everything")].map(|(p, text)| {
                        tg(SharedString::from(format!("policy-{p}")), text, policy == p).on_click(cx.listener(move |this, _, _, cx| this.set_policy(p, cx)))
                    }))
                    .into_any_element(),
                para(format!("{} Deploys, deletes, production data, secrets and money always come to you.", policy_line(&policy))),
            ]
            .into_iter()
            .chain(self.said("policy"))
            .collect(),
        );

        // Pull requests: whether the tower merges reviewed ones into dev itself.
        // (Asked and not answered: shown off, so that one tap switches on all it covers now.)
        let merges = self.tower.read(cx).s("auto_merge").as_bool().unwrap_or(false);
        let asked = self.tower.read(cx).s("auto_merge_asked").as_bool().unwrap_or(false);
        let said_auto = merges && !asked;
        if let Some(full) = self.full.as_mut()
            && full.auto_merge == Some(said_auto)
        {
            full.auto_merge = None;
        }
        let auto_on = self.full.as_ref().and_then(|f| f.auto_merge).unwrap_or(said_auto);
        let prs = card(
            "Pull requests",
            vec![
                seg()
                    .child(tg("automerge", "Merge reviewed PRs into dev for you", auto_on).on_click(cx.listener(move |this, _, _, cx| this.set_auto_merge(!auto_on, cx))))
                    .into_any_element(),
                para(if asked && !auto_on { auto_merge_asked_line(merges) } else { auto_merge_line(auto_on) }),
            ]
            .into_iter()
            .chain(self.said("automerge"))
            .collect(),
        );

        // Goals: whether the tower drives each space until its goal is met.
        let said_drive = self.tower.read(cx).s("drive").as_bool().unwrap_or(false);
        if let Some(full) = self.full.as_mut()
            && full.drive == Some(said_drive)
        {
            full.drive = None;
        }
        let drive_on = self.full.as_ref().and_then(|f| f.drive).unwrap_or(said_drive);
        let goals = card(
            "Goals",
            vec![
                seg().child(tg("drive", "Drive each space to its goal", drive_on).on_click(cx.listener(move |this, _, _, cx| this.set_drive(!drive_on, cx)))).into_any_element(),
                para(drive_line(drive_on)),
            ]
            .into_iter()
            .chain(self.said("drive"))
            .collect(),
        );

        // Sessions: whether the ones the tower starts keep a task list (step N of M).
        let said_todo = crate::config::todo_tools();
        if let Some(full) = self.full.as_mut()
            && full.todo_tools == Some(said_todo)
        {
            full.todo_tools = None;
        }
        let todo_on = self.full.as_ref().and_then(|f| f.todo_tools).unwrap_or(said_todo);
        let sessions = card(
            "Sessions",
            vec![
                seg()
                    .child(tg("todo-tools", "Give the sessions I start a task list", todo_on).on_click(cx.listener(move |this, _, _, cx| this.set_todo_tools(!todo_on, cx))))
                    .into_any_element(),
                para(todo_tools_line(todo_on)),
            ]
            .into_iter()
            .chain(self.said("todo-tools"))
            .collect(),
        );

        // Bug spaces: how many spaces bugs found off a goal work in at once; the rest wait in line.
        let caps = crate::config::Config::load().map(|c| c.findings).unwrap_or_default();
        if let Some(full) = self.full.as_mut() {
            if full.bug_cap == Some(caps.max_open_spaces) {
                full.bug_cap = None;
            }
            if full.bug_sessions == Some(caps.max_bug_sessions) {
                full.bug_sessions = None;
            }
            if full.bug_memory.as_deref() == Some(crate::memory::Guard::of(&caps.memory).word()) {
                full.bug_memory = None;
            }
        }
        let cap_now = self.full.as_ref().and_then(|f| f.bug_cap).unwrap_or(caps.max_open_spaces);
        let sessions_now = self.full.as_ref().and_then(|f| f.bug_sessions).unwrap_or(caps.max_bug_sessions);
        let mut at_once = seg();
        for (n, label) in [(2u64, "2"), (4, "4"), (8, "8"), (0, "No cap")] {
            at_once = at_once.child(tg(SharedString::from(format!("bug-cap-{n}")), label, cap_now == n).on_click(cx.listener(move |this, _, _, cx| this.set_bug_cap(Some(n), None, cx))));
        }
        let mut live = seg();
        for (n, label) in [(6u64, "6"), (12, "12"), (24, "24"), (0, "No cap")] {
            live = live.child(tg(SharedString::from(format!("bug-sessions-{n}")), label, sessions_now == n).on_click(cx.listener(move |this, _, _, cx| this.set_bug_cap(None, Some(n), cx))));
        }
        let memory_now = self.full.as_ref().and_then(|f| f.bug_memory.clone()).unwrap_or_else(|| crate::memory::Guard::of(&caps.memory).word().to_string());
        let mut tight = seg();
        for (g, label) in [("warning", "Warning"), ("critical", "Critical"), ("off", "Off")] {
            tight = tight.child(tg(SharedString::from(format!("bug-memory-{g}")), label, memory_now == g).on_click(cx.listener(move |this, _, _, cx| this.set_bug_memory(g, cx))));
        }
        let line = &missions.line;
        let mut bug_items = vec![
            at_once.into_any_element(),
            para(bug_cap_line(cap_now)),
            para("Also wait while macOS reports memory pressure, or memory runs low:"),
            tight.into_any_element(),
            para(bug_memory_line(&memory_now, &line.memory)),
            para("Claude processes for bug work, at most:"),
            live.into_any_element(),
            para(bug_sessions_line(sessions_now)),
        ];
        bug_items.push(para(match line.queued.len() {
            0 => format!("{} now; none waiting.", line.room()),
            n => format!("{} now; {n} waiting, listed under All spaces.", line.room()),
        }));
        let bugs = card("Bug spaces", bug_items.into_iter().chain(self.said("bug-cap")).collect());

        // Risk and confidence: when the tower answers a question for you.
        let t = crate::config::Config::load().map(|c| c.scoring).unwrap_or_default();
        let said_preset = t.preset_name().map(String::from);
        if let Some(full) = self.full.as_mut()
            && full.scoring.is_some()
            && full.scoring == said_preset
        {
            full.scoring = None;
        }
        let preset_now = self.full.as_ref().and_then(|f| f.scoring.clone()).or(said_preset);
        let mut presets = seg();
        for (p, label) in [("fewer", "Fewer prompts"), ("balanced", "Balanced"), ("careful", "Careful")] {
            presets = presets.child(tg(SharedString::from(format!("scoring-{p}")), label, preset_now.as_deref() == Some(p)).on_click(cx.listener(move |this, _, _, cx| this.set_scoring(p, cx))));
        }
        let lately: Vec<String> = self.entries.iter().rev().filter(|e| e.kind == "answered" && e.status.as_deref() == Some("auto")).take(3).map(|e| format!("{}: {}", e.name.clone().unwrap_or_default(), e.text.trim_start_matches("answered for you: "))).collect();
        let mut scoring_items = vec![
            presets.into_any_element(),
            para(format!(
                "Low risk is answered for you from confidence {:.2}, medium from {:.2}; high risk, and anything on the escalate list (deploys, pushes, merges, deletes, secrets, infrastructure, money), always comes to you. Your answers on cards {} the confidence for that kind of question.",
                t.low,
                t.medium,
                if t.learn { "move" } else { "don't move" }
            )),
        ];
        if !lately.is_empty() {
            scoring_items.push(para(format!("Answered for you lately: {}", lately.join(" · "))));
        }
        scoring_items.push(para("All of it, with why: tower scoring answered."));
        let scoring = card("Risk and confidence", scoring_items.into_iter().chain(self.said("scoring")).collect());

        // Follow and Mute, per open space.
        let mut marks: Vec<AnyElement> = vec![];
        for (i, m) in missions.open.iter().enumerate() {
            let (n1, n2, follow, mute) = (m.name.clone(), m.name.clone(), m.follow, m.mute);
            marks.push(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.0)).child(m.name.clone()))
                    .child(tg(SharedString::from(format!("set-follow-{i}")), "Follow", follow).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n1, true, !follow, cx))))
                    .child(tg(SharedString::from(format!("set-mute-{i}")), "Mute", mute).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n2, false, !mute, cx))))
                    .into_any_element(),
            );
            marks.extend(self.said(&format!("space:{}", m.name)));
        }
        if marks.is_empty() {
            marks.push(para("No space is open."));
        }
        marks.push(para("Follow: its results reach you as they land. Mute: its decisions stay in its own view."));
        let follow = card("Follow and Mute", marks);

        // Behaviors, and the phone.
        let rules = match (behaviors["enabled"].as_u64(), behaviors["count"].as_u64()) {
            (Some(on), Some(n)) => format!("The rules that say how the tower works: {on} of {n} are on. Read, switch or rewrite any of them."),
            _ => "The rules that say how the tower works. Read, switch or rewrite any of them.".to_string(),
        };
        let behaviors = card(
            "Behaviors",
            vec![
                para(rules),
                acts_row().child(mbtn("open-behaviors", "Open behaviors", false, None).on_click(cx.listener(|this, _, _, cx| this.nav_to(Scope::Behaviors, cx)))).into_any_element(),
            ],
        );
        // The phone: as wide as the pane, and where `Scope::Phone` scrolls to.
        let anchor = self.full.as_ref().map(|f| f.phone_anchor.clone());
        let phone = div().id("phone-card").w_full().anchor_scroll(anchor).child(self.phone_card(cx)).into_any_element();

        // Accounts, and the setups the launcher offers.
        let accounts = card(
            "Accounts",
            vec![para(match self.accounts.as_deref() {
                None => "Reading…".to_string(),
                Some([]) => "No accounts mod here: every session runs on this Mac’s own login.".to_string(),
                Some([one]) => format!("{one}, read from the accounts mod."),
                Some(list) => format!("{}, read from the accounts mod. A session uses {} unless a setup or your request names another.", listed(list), list[0]),
            })],
        );
        // The projects New space offers: their names here, the rest on their page.
        let list = self.full.as_ref().and_then(|f| f.launch.setups()).map(|s| s.to_vec());
        let mut saved: Vec<AnyElement> = vec![para(match list.as_deref() {
            None => "Asking the tower…".to_string(),
            Some([]) => "None yet. A project is its repos and a line on what each is for: New space reads them to draft a space from a ticket.".to_string(),
            Some(list) => {
                let names: Vec<String> = list.iter().map(|s| s.name.clone()).collect();
                format!("{}. New space offers them, and reads what each repo is for to draft a space from a ticket.", listed(&names))
            }
        })];
        saved.push(acts_row().child(mbtn("open-projects", "Open projects", false, None).on_click(cx.listener(|this, _, _, cx| this.nav_to(Scope::Projects, cx)))).into_any_element());
        saved.extend(self.said("setups"));
        let setups = card("Projects", saved);

        // Two by two when the pane has room, else one under another.
        let cols = if self.full.as_ref().map(|f| f.pane_w).unwrap_or(900.0) >= super::window::TWO_COLS_W { 2 } else { 1 };
        let grid = |cards: Vec<AnyElement>| div().w_full().grid().grid_cols(cols).gap(px(12.0)).children(cards).into_any_element();
        (head, vec![v_flex().w_full().gap(px(12.0)).child(grid(vec![looks, keys, tell, voice, brain, session_model, questions, scoring, prs, goals, sessions, bugs, follow, behaviors])).child(phone).child(grid(vec![accounts, setups])).into_any_element()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_choice_says_what_it_does() {
        assert!(tell_line(Some("decisions")).starts_with("Only what is yours"));
        assert!(tell_line(Some("results")).contains("receipt"));
        assert!(tell_line(Some("everything")).contains("Every event"));
        // A tower that doesn't say its level: none is marked, and the line says what choosing does.
        assert!(tell_line(None).starts_with("Choose"));
        assert_eq!((talk_key_line("ctrl"), talk_key_line("off"), talk_key_line("right_ctrl")), ("Talk key: Control.", "The talk key is off.", "Talk key: right Control."));
        assert_ne!(policy_line("normal"), policy_line("keep-moving"));
        assert_ne!(policy_line("normal"), policy_line("ask-everything"));
        assert_eq!(policy_line("anything else"), policy_line("normal"));
    }

    #[test]
    fn the_models_card_says_what_runs_and_when_a_choice_applies() {
        let said = |cfg: &crate::config::Config, running: &[crate::brains::Running]| model_line(&model::brain_model(&serde_json::json!({ "brain_model": crate::brains::report(cfg, running) })).unwrap());
        let runs = |argv: &[&str]| crate::brains::Running { brain: "tower".into(), space: None, address: "t7".into(), argv: argv.iter().map(|s| s.to_string()).collect() };
        let cfg = crate::config::Config::default();
        // Started on the setting: what it runs on, and that a change waits for a restart.
        assert_eq!(
            said(&cfg, &[runs(&["claude", "-n", "tower", "--model", "claude-opus-5-5", "--effort", "high"])]),
            "The tower's brain runs on Opus 5.5 at high effort. A change applies when the tower’s brain restarts."
        );
        // Started on something else: the tower's sentence already says what applies when.
        assert_eq!(
            said(&cfg, &[runs(&["claude", "-n", "tower", "--model", "sonnet", "--effort", "medium"])]),
            "The tower's brain runs on sonnet at medium effort. Opus 5.5 at high effort applies when it restarts."
        );
        // The user's own arguments win, and a Codex brain has its own settings: said as they are, with nothing promised.
        let mut own = crate::config::Config::default();
        own.claude_args = vec!["--model".into(), "sonnet".into()];
        assert!(said(&own, &[]).ends_with("that wins over the choice here."));
        let mut codex = crate::config::Config::default();
        codex.brain = "codex".into();
        assert!(said(&codex, &[]).starts_with("The tower's brain is Codex") && !said(&codex, &[]).contains("A change applies"));
    }

    #[test]
    fn the_sessions_card_says_what_they_start_on() {
        let line = |m: &str, e: &str| session_model_line(&crate::config::RunsOn::of((None, None), Some(m), Some(e)).unwrap());
        assert!(line("claude-opus-5-6", "xhigh").starts_with("The sessions the tower opens start on Opus 5.6 at xhigh effort: "));
        assert!(line("default", "default").contains("start on the account's own model: ") && line("default", "high").contains("the account's own model at high effort"));
        // The setting it opens with, and that model is one of the choices.
        let (m, e) = crate::config::session_model();
        assert_eq!((m.as_deref(), e.as_deref()), (Some("claude-opus-5-6"), Some("xhigh")));
        assert!(crate::brains::MODELS.iter().any(|(id, _)| Some(*id) == m.as_deref()));
    }

    #[test]
    fn accounts_are_listed_as_a_sentence_has_them() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(listed(&names(&["default", "orca"])), "default and orca");
        assert_eq!(listed(&names(&["a", "b", "c"])), "a, b and c");
        assert_eq!((listed(&names(&["solo"])), listed(&[])), ("solo".to_string(), String::new()));
    }
}
