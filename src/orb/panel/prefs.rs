//! Settings in the new look (`settings.rs` is the one from before): a row
//! for each, in groups by what it is about. A row says in one sentence what
//! its choice does; how exactly is behind "More".

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, Div, FontWeight, SharedString, Stateful, Window, div, px};

use super::home::{LINE, SOFT, bay_label, mbtn, tg};
use super::keys::{KEYS, Reach as _};
use super::settings::{auto_merge_line, bug_cap_line, bug_memory_line, bug_sessions_line, listed, model_line, policy_line, restart_line, talk_key_line, todo_tools_line, voice_line};
use super::window::whead;
use super::{AMBER, NAVY, PALE, Panel, glass};
use crate::orb::look::{self, fill, rgb, rgba};
use crate::orb::model::{self, Missions};
use crate::orb::nav::Scope;

/// The list is never wider: a row's name and its choice belong together.
const WIDE: f32 = 860.0;
/// Under this a row's choice is below its words, not beside them.
const BESIDE: f32 = 560.0;
/// The same for one with a long list of choices.
const BESIDE_LONG: f32 = 760.0;

/// One setting: what it is, what it does as it is now, and what sets it.
struct Setting {
    title: SharedString,
    says: String,
    /// All there is to know, when `says` isn't all of it.
    more: Option<String>,
    sets: Vec<AnyElement>,
    /// Under it: what went wrong with it, a restart it needs.
    under: Vec<AnyElement>,
    /// Its choices take a line's width.
    long: bool,
}

fn setting(title: impl Into<SharedString>, says: impl Into<String>) -> Setting {
    Setting { title: title.into(), says: says.into(), more: None, sets: vec![], under: vec![], long: false }
}

impl Setting {
    fn more(mut self, all: impl Into<String>) -> Self {
        self.more = Some(all.into());
        self
    }

    fn set(mut self, el: impl IntoElement) -> Self {
        self.sets.push(el.into_any_element());
        self
    }

    fn under(mut self, els: impl IntoIterator<Item = AnyElement>) -> Self {
        self.under.extend(els);
        self
    }
}

/// A choice made here shows at once; it is forgotten when the tower says the same.
fn now<T: PartialEq + Clone>(chosen: Option<&mut Option<T>>, said: T) -> T {
    let Some(chosen) = chosen else { return said };
    if chosen.as_ref() == Some(&said) {
        *chosen = None;
    }
    chosen.clone().unwrap_or(said)
}

/// On or off, as a switch.
pub(super) fn switch(id: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .reach_filled(on)
        .flex_none()
        .w(px(42.0))
        .h(px(24.0))
        .p(px(3.0))
        .flex()
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .when(on, |el| el.justify_end().bg(fill(PALE)).border_color(fill(PALE)))
        .when(!on, |el| el.border_color(glass().muted).hover(|s| s.bg(rgba(SOFT))))
        .child(div().size(px(16.0)).rounded_full().map(|el| if on { el.bg(rgb(NAVY)) } else { el.bg(glass().muted) }))
}

fn tells_line(level: Option<&str>) -> &'static str {
    match level {
        Some("decisions") => "Only what needs you. The rest is in the Record.",
        Some("results") => "What needs you, and one line when something you asked for is finished.",
        Some("everything") => "Every event as it happens.",
        _ => "Choose what reaches you. The rest is in the Record.",
    }
}

/// What the tower itself runs on. (Its own sentence when a restart is due,
/// when the config file's arguments win, or for Codex.)
fn runs_line(m: &model::BrainModel) -> String {
    if m.restart_needed || m.locked_by_args || m.program == "codex" {
        return model_line(m);
    }
    let name = m.models.iter().find(|c| c.id == m.model).map(|c| c.label.clone()).unwrap_or_else(|| m.model.clone());
    format!("It runs on {name} at {} effort. A change applies when it restarts.", m.effort)
}

/// How sure the tower is before it answers by itself.
fn sure_line(preset: Option<&str>) -> &'static str {
    match preset {
        Some("fewer") => "It answers when it is fairly sure. You are asked the least.",
        Some("balanced") => "It answers when it is sure.",
        Some("careful") => "It answers only when it is very sure. You are asked the most.",
        _ => "Set by hand in the config file.",
    }
}

/// What the row about merging says.
#[derive(Debug, PartialEq)]
struct Merging {
    title: &'static str,
    on: bool,
    says: &'static str,
    /// All of it, where that isn't the old view's text (`auto_merge_line`).
    more: Option<&'static str>,
}

/// How a line begins that waits for the user's answer.
const WAITS: &str = "Waiting for you:";

/// The row about merging, from the state's `auto_merge` and
/// `auto_merge_asked`. A tower that doesn't know the second merges low-risk
/// PRs only. One that does merges every reviewed one, and until the user has
/// answered that (`asked`) it shows off and says what it does meanwhile.
/// (`chosen`: just switched here.)
fn merging(merges: bool, asked: Option<bool>, chosen: impl FnOnce(bool) -> bool) -> Merging {
    let Some(asked) = asked else {
        let on = chosen(merges);
        let says = if on { "Once the checks and the reviewer agree. Risky ones, and everything into main, come to you." } else { "Off: every pull request comes to you." };
        return Merging { title: "Merge pull requests into dev for you", on, says, more: None };
    };
    let on = chosen(merges && !asked);
    let (says, more) = match (on, asked, merges) {
        (true, ..) => ("Once its reviewer agrees and its CI passes. What only you decide, and everything into main, comes to you.", None),
        (_, true, true) => (
            "Waiting for you: only low-risk ones are merged for you now. On, it is every one whose reviewer agrees and whose CI passes.",
            Some("The tower merges low-risk PRs into dev, as before. Switch it on and it merges every PR into dev once its reviewer agrees and its CI passes. What only you decide (a migration, secrets, money, deleted data, infrastructure, auth, a confirmed break), and every merge into main or prod, still comes to you."),
        ),
        (_, true, false) => (
            "Waiting for you: every one comes to you now. On, the tower merges those whose reviewer agrees and whose CI passes.",
            Some("Every PR comes to you to merge. Switch it on and the tower merges PRs into dev itself once their reviewer agrees and their CI passes. What only you decide (a migration, secrets, money, deleted data, infrastructure, auth, a confirmed break), and every merge into main or prod, still comes to you."),
        ),
        _ => ("Off: every one comes to you.", None),
    };
    Merging { title: "Merge reviewed PRs into dev for you", on, says, more }
}

/// `t`, with its "Waiting for you:" in the colour of what needs the user.
fn waiting(t: String) -> AnyElement {
    if !t.starts_with(WAITS) {
        return t.into_any_element();
    }
    let mark = gpui_kit::HighlightStyle { color: Some(rgb(AMBER).into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    gpui_kit::StyledText::new(t).with_highlights([(0..WAITS.len(), mark)]).into_any_element()
}

/// How bug work stands: "4 at work, 2 wait in line."
fn bugs_line(at_work: u64, waiting: u64) -> String {
    match (at_work, waiting) {
        (0, 0) => "None at work now.".into(),
        (n, 0) => format!("{n} at work now, none waiting."),
        (n, w) => format!("{n} at work now, {w} {} in line.", if w == 1 { "waits" } else { "wait" }),
    }
}

fn memory_line(guard: &str, now: &model::LineMemory) -> String {
    let rule = match guard {
        "off" => "New bug work starts however little memory is free.",
        "critical" => "New bug work waits only when the Mac is nearly out of memory.",
        _ => "New bug work waits as soon as the Mac is short of memory.",
    };
    match now.free_gb {
        _ if guard != "off" && now.tight.is_some() => format!("{rule} It waits now."),
        Some(gb) => format!("{rule} {gb:.0} GB are free now."),
        None => rule.to_string(),
    }
}

impl Panel {
    /// The settings, in groups.
    pub(super) fn prefs_view(&mut self, missions: &Missions, cx: &mut Context<Self>) -> (AnyElement, Vec<AnyElement>) {
        let head = whead("Settings", vec![div().child("What reaches you, how the tower works, and your phone.").into_any_element()], None);
        let reaches = self.prefs_reaching(missions, cx);
        let looks = self.prefs_looks(cx);
        let works = self.prefs_working(cx);
        let bugs = self.prefs_bugs(missions, cx);
        let anchor = self.full.as_ref().map(|f| f.phone_anchor.clone());
        let phone = div().id("phone-card").w_full().anchor_scroll(anchor).child(self.phone_card(cx)).into_any_element();
        let keys = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT)).px(px(14.0)).py(px(11.0)).gap(px(6.0)).text_size(px(13.0)).line_height(px(18.0)).children(
            KEYS.iter().map(|(key, does)| h_flex().w_full().items_start().gap(px(10.0)).child(div().w(px(96.0)).flex_none().font_weight(FontWeight::SEMIBOLD).child(*key)).child(div().flex_1().min_w_0().text_color(glass().muted).child(*does))),
        );
        let groups = [("What reaches you", reaches), ("Look and voice", looks), ("How it works", works), ("Bugs found on the way", bugs)];
        let mut all = v_flex().w_full().max_w(px(WIDE)).gap(px(22.0));
        for (name, list) in groups {
            all = all.child(v_flex().w_full().gap(px(8.0)).child(bay_label(name)).child(self.prefs_rows(list, cx)));
        }
        let all = all.child(v_flex().w_full().gap(px(8.0)).child(bay_label("Phone")).child(phone)).child(v_flex().w_full().gap(px(8.0)).child(bay_label("Keyboard")).child(keys));
        (head, vec![all.into_any_element()])
    }

    /// The rows of a group, a line between two.
    fn prefs_rows(&mut self, list: Vec<Setting>, cx: &mut Context<Self>) -> AnyElement {
        let g = glass();
        let pane_w = self.full.as_ref().map(|f| f.pane_w).unwrap_or(WIDE);
        let mut rows = v_flex().w_full().rounded(px(14.0)).bg(rgba(SOFT));
        for (i, s) in list.into_iter().enumerate() {
            let beside = pane_w >= if s.long { BESIDE_LONG } else { BESIDE };
            let key = format!("setting:{}", s.title);
            let open = self.acts(cx).bodies.contains(&key);
            let more = s.more.is_some().then(|| {
                let key = key.clone();
                div()
                    .id(SharedString::from(key.clone()))
                    .reach()
                    .flex_none()
                    .px(px(6.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(g.muted)
                    .hover(|s| s.text_color(glass().text))
                    .child(if open { "Less" } else { "More" })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_body(&key, cx)))
            });
            let line = |t: AnyElement| div().w_full().text_size(px(13.0)).line_height(px(18.0)).text_color(g.muted).child(t);
            let words = v_flex()
                .min_w_0()
                .gap(px(2.0))
                .child(h_flex().gap(px(4.0)).items_center().child(div().min_w_0().text_size(px(14.0)).line_height(px(20.0)).font_weight(FontWeight::MEDIUM).child(s.title)).children(more))
                .when(!s.says.is_empty(), |el| el.child(line(waiting(s.says))))
                .children(s.more.filter(|_| open).map(|t| line(t.into_any_element())));
            let sets = v_flex().gap(px(6.0)).children(s.sets);
            rows = rows.child(
                v_flex()
                    .w_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .gap(px(9.0))
                    .when(i > 0, |el| el.border_t_1().border_color(rgba(LINE)))
                    .child(if beside { h_flex().w_full().items_start().gap(px(20.0)).child(words.flex_1()).child(sets.flex_none().max_w(px(if s.long { 470.0 } else { 400.0 })).items_end()) } else { v_flex().w_full().gap(px(9.0)).child(words).child(sets) })
                    .children(s.under),
            );
        }
        rows.into_any_element()
    }

    /// Choices side by side, one of them on.
    fn choices<T: Clone + PartialEq + 'static>(&self, id: &str, list: &[(T, &str)], on: Option<&T>, cx: &mut Context<Self>, set: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + Clone + 'static) -> AnyElement {
        let beside = self.full.as_ref().is_none_or(|f| f.pane_w >= BESIDE);
        h_flex()
            .flex_wrap()
            .gap(px(6.0))
            // (A long list that is under its words starts where they do.)
            .when(beside && list.len() < 5, |el| el.justify_end())
            .children(list.iter().enumerate().map(|(i, (to, name))| {
                let (to, set) = (to.clone(), set.clone());
                tg(SharedString::from(format!("{id}-{i}")), name, on == Some(&to)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| set(this, to.clone(), window, cx)))
            }))
            .into_any_element()
    }

    fn prefs_reaching(&mut self, missions: &Missions, cx: &mut Context<Self>) -> Vec<Setting> {
        let (said_level, said_policy, merges, asked) = {
            let t = self.tower.read(cx);
            (t.state.as_ref().and_then(model::tell_level).map(String::from), t.s("question_policy").as_str().unwrap_or("normal").to_string(), t.s("auto_merge").as_bool().unwrap_or(false), t.s("auto_merge_asked").as_bool())
        };
        if let Some(full) = self.full.as_mut().filter(|f| f.tell.is_some() && f.tell == said_level) {
            full.tell = None;
        }
        let level = self.full.as_ref().and_then(|f| f.tell.clone()).or(said_level);
        let policy = now(Some(&mut self.asks.policy), said_policy);
        let merge = merging(merges, asked, |said| now(self.full.as_mut().map(|f| &mut f.auto_merge), said));
        let auto = merge.on;
        let sure = crate::config::Config::load().map(|c| c.scoring).unwrap_or_default();
        let said_preset = sure.preset_name().map(String::from);
        if let Some(full) = self.full.as_mut().filter(|f| f.scoring.is_some() && f.scoring == said_preset) {
            full.scoring = None;
        }
        let preset = self.full.as_ref().and_then(|f| f.scoring.clone()).or(said_preset);

        let tell = self.choices("tell", &[("decisions", "Decisions"), ("results", "And results"), ("everything", "Everything")], level.as_deref().and_then(|l| ["decisions", "results", "everything"].into_iter().find(|x| *x == l)).as_ref(), cx, |this, l, _, cx| this.set_tell(l, cx));
        let ask = self.choices("policy", &[("normal", "Routine ones"), ("keep-moving", "Unsure ones too"), ("ask-everything", "None")], ["normal", "keep-moving", "ask-everything"].into_iter().find(|x| *x == policy).as_ref(), cx, |this, p, _, cx| this.set_policy(p, cx));
        let how = self.choices("sure", &[("fewer", "Fairly sure"), ("balanced", "Sure"), ("careful", "Very sure")], preset.as_deref().and_then(|p| ["fewer", "balanced", "careful"].into_iter().find(|x| *x == p)).as_ref(), cx, |this, p, _, cx| this.set_scoring(p, cx));
        let mut list = vec![
            setting("What it tells you", tells_line(level.as_deref())).set(tell).under(self.said("tell")),
            setting("Questions it answers for you", format!("{} What ships to production, deletes your data or costs money always comes to you.", policy_line(&policy))).set(ask).under(self.said("policy")),
            setting("How sure it has to be", sure_line(preset.as_deref()))
                .more(format!(
                    "Every question gets a risk and a confidence from 0 to 1. Low risk is answered for you from {:.2}, medium risk from {:.2}. High risk always comes to you: what ships to production, deletes your data, touches secrets or infrastructure, or costs money. {}",
                    sure.low,
                    sure.medium,
                    if sure.learn { "Your answers move the confidence for that kind of question." } else { "Your answers don't change the confidence." }
                ))
                .set(how)
                .under(self.said("scoring")),
            setting(merge.title, merge.says)
                .more(merge.more.unwrap_or(auto_merge_line(auto)))
                .set(switch("automerge", auto).on_click(cx.listener(move |this, _, _, cx| this.set_auto_merge(!auto, cx))))
                .under(self.said("automerge")),
        ];
        // Each open space's two switches.
        let (follow, mute) = (missions.open.iter().filter(|m| m.follow).count(), missions.open.iter().filter(|m| m.mute).count());
        let mut spaces: Vec<AnyElement> = vec![];
        for (i, m) in missions.open.iter().enumerate() {
            let (n1, n2, follow, mute) = (m.name.clone(), m.name.clone(), m.follow, m.mute);
            spaces.push(
                h_flex()
                    .w_full()
                    .gap(px(6.0))
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.0)).child(m.name.clone()))
                    .child(tg(SharedString::from(format!("set-follow-{i}")), "Follow", follow).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n1, true, !follow, cx))))
                    .child(tg(SharedString::from(format!("set-mute-{i}")), "Mute", mute).on_click(cx.listener(move |this, _, _, cx| this.set_switch(&n2, false, !mute, cx))))
                    .into_any_element(),
            );
            spaces.extend(self.said(&format!("space:{}", m.name)));
        }
        let open = self.acts(cx).bodies.contains("settings:spaces");
        let says = match missions.open.len() {
            0 => "No space is open.".to_string(),
            n => format!("Follow one to hear its results, mute one to keep its questions in its own view. {follow} of {n} followed, {mute} muted."),
        };
        let each = mbtn("settings-spaces", if open { "Close" } else { "Choose" }, false, None).on_click(cx.listener(|this, _, _, cx| this.toggle_body("settings:spaces", cx)));
        let row = setting("Single spaces", says);
        list.push(if spaces.is_empty() { row } else { row.set(each).under(if open { spaces } else { vec![] }) });
        list
    }

    fn prefs_looks(&mut self, cx: &mut Context<Self>) -> Vec<Setting> {
        let chosen = look::choice();
        let (alive, said_voice, on_mac, key) = {
            let t = self.tower.read(cx);
            (t.alive, model::tell_voice(t.state.as_ref().unwrap_or(&serde_json::Value::Null)).to_string(), t.voice_on_mac(), talk_key_line(t.s("talk_key").as_str().unwrap_or("")))
        };
        let voice = now(self.full.as_mut().map(|f| &mut f.voice), said_voice);
        let looks = self.choices("look", &look::Choice::ALL.map(|c| (c, c.label())), Some(&chosen), cx, |this, c, window, cx| this.set_look(c, window, cx));
        let mut list = vec![setting("Look", chosen.says()).set(looks).under(self.said("look"))];
        if !alive {
            list.push(setting("What it says out loud", "The tower is off: nothing is said."));
            return list;
        }
        let loud = self.choices("voice", &[("off", "Nothing"), ("decisions", "Decisions"), ("replies", "Replies too")], ["off", "decisions", "replies"].into_iter().find(|x| *x == voice).as_ref(), cx, |this, v, _, cx| this.set_voice(v, cx));
        list.push(setting("What it says out loud", format!("{} {key}", voice_line(&voice))).set(loud).under(self.said("voice")));
        list.push(
            setting("Always speak on this Mac", if on_mac { "It speaks here, even while a phone has the voice." } else { "A phone that has the voice speaks instead of this Mac." })
                .set(switch("voice-mac", on_mac).on_click(cx.listener(|_, _, _, cx| crate::orb::toggle_mac_voice(cx)))),
        );
        list
    }

    fn prefs_working(&mut self, cx: &mut Context<Self>) -> Vec<Setting> {
        let (alive, brains, rules) = {
            let t = self.tower.read(cx);
            let b = t.s("behaviors");
            (t.alive, t.state.as_ref().filter(|_| t.alive).and_then(model::brain_model), b["enabled"].as_u64().zip(b["count"].as_u64()))
        };
        let mut list = vec![match brains {
            None => setting("The tower’s own model", if alive { "This tower doesn’t say which model it runs on." } else { "The tower is off. Its model shows here once it runs." }),
            Some(m) => {
                if let Some(full) = self.full.as_mut()
                    && let Some((model, effort)) = &full.model
                    && model.as_deref().is_none_or(|x| x == m.model)
                    && effort.as_deref().is_none_or(|x| x == m.effort)
                    && !full.busy.contains("model")
                {
                    full.model = None;
                }
                let (model, effort) = self.full.as_ref().and_then(|f| f.model.clone()).unwrap_or_default();
                let (model, effort) = (model.unwrap_or_else(|| m.model.clone()), effort.unwrap_or_else(|| m.effort.clone()));
                let busy = self.running("model");
                let models: Vec<(String, &str)> = m.models.iter().map(|c| (c.id.clone(), c.label.as_str())).collect();
                let efforts: Vec<(String, &str)> = m.efforts.iter().map(|e| (e.clone(), e.as_str())).collect();
                let models = self.choices("model", &models, Some(&model), cx, |this, id, _, cx| this.set_model(Some(id), None, cx));
                let efforts = self.choices("effort", &efforts, Some(&effort), cx, |this, e, _, cx| this.set_model(None, Some(e), cx));
                let restart = (m.restart_needed || busy).then(|| {
                    h_flex()
                        .gap(px(9.0))
                        .items_center()
                        .child(mbtn("model-restart", if busy { "Working…" } else { "Restart it now" }, true, None).when(busy, |el| el.opacity(0.5)).when(!busy, |el| el.on_click(cx.listener(|this, _, _, cx| this.restart_brains(cx)))))
                        .child(div().min_w_0().text_size(px(12.5)).text_color(glass().muted).child("It starts a new conversation."))
                        .into_any_element()
                });
                Setting { long: true, ..setting("The tower’s own model", runs_line(&m)) }.set(models).set(efforts).under(restart).under(self.said("model"))
            }
        }];
        let steps = now(self.full.as_mut().map(|f| &mut f.todo_tools), crate::config::todo_tools());
        list.push(
            setting("Sessions show their steps", if steps { "New sessions keep a task list, so you see “step 3 of 7”." } else { "You see what a session does now, not which step it is at." })
                .more(todo_tools_line(steps))
                .set(switch("todo-tools", steps).on_click(cx.listener(move |this, _, _, cx| this.set_todo_tools(!steps, cx))))
                .under(self.said("todo-tools")),
        );
        let restart = now(self.full.as_mut().map(|f| &mut f.restart_on_update), crate::config::restart_on_update());
        list.push(
            setting("Restart sessions on a Claude Code update", if restart { "Idle sessions get the update, and ultracode comes back on." } else { "You type /restart yourself; that turns ultracode off." })
                .more(restart_line(restart))
                .set(switch("auto-restart", restart).on_click(cx.listener(move |this, _, _, cx| this.set_restart_on_update(!restart, cx))))
                .under(self.said("auto-restart")),
        );
        let go = |id: &'static str, to: Scope, cx: &mut Context<Self>| mbtn(id, "Open", false, None).on_click(cx.listener(move |this, _, _, cx| this.nav_to(to.clone(), cx)));
        list.push(
            setting(
                "Rules it works by",
                match rules {
                    Some((on, n)) => format!("{on} of {n} are on. Read them, switch them off, or rewrite them."),
                    None => "Read them, switch them off, or rewrite them.".into(),
                },
            )
            .set(go("open-behaviors", Scope::Behaviors, cx)),
        );
        let projects = self.full.as_ref().and_then(|f| f.launch.setups()).map(|s| s.iter().map(|s| s.name.clone()).collect::<Vec<_>>());
        list.push(
            setting(
                "Projects",
                match projects.as_deref() {
                    None => "Asking the tower…".to_string(),
                    Some([]) => "None yet. With one, a new space knows which repos to work in.".into(),
                    Some(names) => format!("{}. A new space reads from them which repos to work in.", listed(names)),
                },
            )
            .set(go("open-projects", Scope::Projects, cx))
            .under(self.said("setups")),
        );
        list.push(
            setting(
                "Claude accounts",
                match self.accounts.as_deref() {
                    None => "Reading…".to_string(),
                    Some([]) => "Every session runs on this Mac’s own login.".into(),
                    Some([one]) => format!("Every session runs on {one}."),
                    Some(names) => format!("{}. A session runs on {} unless its project or your request names another.", listed(names), names[0]),
                },
            )
            .set(go("open-accounts", Scope::Accounts, cx)),
        );
        list
    }

    fn prefs_bugs(&mut self, missions: &Missions, cx: &mut Context<Self>) -> Vec<Setting> {
        let caps = crate::config::Config::load().map(|c| c.findings).unwrap_or_default();
        let guard = crate::memory::Guard::of(&caps.memory).word().to_string();
        let spaces = now(self.full.as_mut().map(|f| &mut f.bug_cap), caps.max_open_spaces);
        let programs = now(self.full.as_mut().map(|f| &mut f.bug_sessions), caps.max_bug_sessions);
        let memory = now(self.full.as_mut().map(|f| &mut f.bug_memory), guard);
        let line = &missions.line;
        let at_once = self.choices("bug-cap", &[(2u64, "2"), (4, "4"), (8, "8"), (0, "No limit")], Some(&spaces), cx, |this, n, _, cx| this.set_bug_cap(Some(n), None, cx));
        let live = self.choices("bug-sessions", &[(6u64, "6"), (12, "12"), (24, "24"), (0, "No limit")], Some(&programs), cx, |this, n, _, cx| this.set_bug_cap(None, Some(n), cx));
        let tight = self.choices("bug-memory", &[("warning", "Early"), ("critical", "Late"), ("off", "Never")], ["warning", "critical", "off"].into_iter().find(|x| *x == memory).as_ref(), cx, |this, g, _, cx| this.set_bug_memory(g, cx));
        vec![
            setting("Bug spaces at once", bugs_line(line.at_work, line.queued.len() as u64)).more(bug_cap_line(spaces)).set(at_once).under(self.said("bug-cap")),
            setting("Claude programs for bugs", format!("{} run now. Each bug space needs about three.", line.processes)).more(bug_sessions_line(programs)).set(live),
            setting("Wait when memory is short", memory_line(&memory, &line.memory)).more(bug_memory_line(&memory, &line.memory)).set(tight),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_shows_until_the_tower_says_the_same() {
        let mut chosen = Some(8u64);
        assert_eq!((now(Some(&mut chosen), 4), chosen), (8, Some(8)), "still on its way");
        assert_eq!((now(Some(&mut chosen), 8), chosen), (8, None), "it is there");
        assert_eq!(now(Some(&mut chosen), 2), 2, "and what is changed elsewhere shows");
    }

    /// Without `auto_merge_asked` the tower is one that merges low-risk PRs only.
    #[test]
    fn the_merge_row_says_what_waits_for_the_user() {
        let row = |merges, asked| merging(merges, asked, |said| said);
        let (low, off) = (row(true, None), row(false, None));
        assert_eq!((low.on, off.on, low.title, low.title == off.title), (true, false, "Merge pull requests into dev for you", true));
        assert!(low.says.contains("Risky ones") && !low.says.starts_with(WAITS) && !off.says.starts_with(WAITS));
        // Answered: on or off, and nothing waits.
        let (on, off) = (row(true, Some(false)), row(false, Some(false)));
        assert_eq!((on.on, off.on, on.title), (true, false, "Merge reviewed PRs into dev for you"));
        assert!(!on.says.starts_with(WAITS) && !off.says.starts_with(WAITS) && on.more.is_none() && off.more.is_none());
        // Not answered: it shows off, so one click switches on all it covers now, and says what holds meanwhile.
        let (some, none) = (row(true, Some(true)), row(false, Some(true)));
        assert_eq!((some.on, none.on), (false, false));
        assert!(some.says.starts_with(WAITS) && some.says.contains("only low-risk") && some.more.unwrap().contains("as before"));
        assert!(none.says.starts_with(WAITS) && none.says.contains("every one comes to you") && none.more.unwrap().starts_with("Every PR comes to you"));
        // Just switched on here: it says so at once.
        let now = merging(true, Some(true), |_| true);
        assert!(now.on && !now.says.starts_with(WAITS));
    }

    #[test]
    fn bug_work_in_a_line() {
        assert_eq!((bugs_line(0, 0), bugs_line(4, 0)), ("None at work now.".into(), "4 at work now, none waiting.".into()));
        assert_eq!((bugs_line(4, 1), bugs_line(4, 2)), ("4 at work now, 1 waits in line.".into(), "4 at work now, 2 wait in line.".into()));
        let memory = |tight: Option<&str>| model::LineMemory { free_gb: Some(21.4), tight: tight.map(String::from), ..Default::default() };
        assert!(memory_line("warning", &memory(None)).ends_with("21 GB are free now."));
        assert!(memory_line("warning", &memory(Some("swap"))).ends_with("It waits now."));
        assert!(!memory_line("off", &memory(Some("swap"))).contains("waits now"));
    }
}
