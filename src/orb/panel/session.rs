//! One session, opened from its space in the full window (W20 in the
//! design): what it was asked, what it last said, its screen as it is now
//! (read again every couple of seconds; what is above it once, when it is
//! opened), and a button that shows it in Herdr.
//! A decision that waits on it is named, with the way to its card.

use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, FontWeight, div, prelude::*, px};
use crate::orb::look::{self, fill, rgb, rgba};
use gpui_kit::component::{h_flex, v_flex};

use super::home::{LINE, acts_row, bay_label, cstat, empty_box, mbtn, tg};
use super::window::whead;
use super::{AMBER, NAVY, PALE, Panel, glass};
use crate::history::Entry;
use crate::orb::model::{Decision, Missions};
use crate::orb::nav::Scope;

/// A test session (`hc run --label tower.test=1 --name qfix-…`): never listed.
/// History keeps names only, so the name says it.
pub(super) fn is_test(name: &str) -> bool {
    let n = name.trim().to_lowercase();
    n.starts_with("qfix") || n.starts_with("tower.test")
}

/// What a session last said, from the history: the latest word on a job of
/// its that isn't just starting (a watch report, `tower job done`), or its
/// summary. One line of it.
pub(super) fn last_words(entries: &[Entry], addr: &str) -> Option<String> {
    entries
        .iter()
        .rev()
        .filter(|e| e.session.as_deref() == Some(addr) && !e.text.trim().is_empty())
        .find(|e| match e.kind.as_str() {
            "job" => e.status.as_deref() != Some("working"),
            "summary" => true,
            _ => false,
        })
        .map(|e| {
            let line = e.text.trim().lines().next().unwrap_or("").trim();
            if line.chars().count() > 240 { format!("{}…", line.chars().take(240).collect::<String>()) } else { line.to_string() }
        })
}

/// The session view's state.
#[derive(Default)]
pub(super) struct SessionUi {
    /// The session showing.
    addr: Option<String>,
    /// Its screen, as last read, and when.
    screen: String,
    read_at: Option<Instant>,
    reading: bool,
    /// What was above it, once that was looked for.
    above: Option<Above>,
    /// A session that couldn't be shown in Herdr, and why (said where its
    /// button is: a card, the session view, the planner's row).
    note: Option<(String, String)>,
}

/// What was above a session's screen when it was opened, and the upper half
/// of the screen then: while that stands, it is still what comes before.
#[derive(Default)]
struct Above {
    lines: String,
    under: String,
}

fn upper_half(screen: &str) -> String {
    let all: Vec<&str> = screen.lines().collect();
    all[..all.len() / 2].join("\n")
}

impl Above {
    /// From a look above the screen, and the `screen` right after it.
    fn of(history: &str, screen: &str) -> Above {
        let (all, under) = (history.lines().collect::<Vec<_>>(), upper_half(screen));
        let at = all.len().saturating_sub(screen.lines().count());
        // (It went on in between: they don't join any more.)
        let joins = all[at..].join("\n").starts_with(&under);
        Above { lines: if joins { all[..at].join("\n") } else { String::new() }, under }
    }

    /// The `screen` as it is now, with what is above it.
    fn with(&self, screen: &str) -> String {
        if self.lines.is_empty() || upper_half(screen) != self.under { screen.to_string() } else { format!("{}\n{screen}", self.lines) }
    }
}

/// What the session view reads next.
#[derive(Debug, PartialEq)]
enum Look {
    Screen,
    Above,
}

/// The screen at once and then every couple of seconds; what is above it
/// once, after the first: what is typed into the session may wait behind that
/// look (`hc::history`). `read`: how long ago the last one was.
fn next_look(reading: bool, read: Option<Duration>, above: bool) -> Option<Look> {
    match read {
        _ if reading => None,
        None => Some(Look::Screen),
        Some(_) if !above => Some(Look::Above),
        Some(ago) => (ago >= Duration::from_millis(1900)).then_some(Look::Screen),
    }
}

impl Panel {
    /// The space a session is in (from the live spaces, else its history).
    pub(super) fn space_of(&self, addr: &str) -> String {
        self.live
            .iter()
            .find(|l| l.sessions.iter().any(|s| s.0 == addr))
            .map(|l| l.name.clone())
            .or_else(|| self.entries.iter().rev().find(|e| e.session.as_deref() == Some(addr)).and_then(|e| e.space.clone()))
            .unwrap_or_default()
    }

    /// "Show in Herdr": Herdr on the session's space and tab, in front of
    /// the app the user is in (`crate::show_in_front`). The tower's windows
    /// sit above every app's, so they step out of its way
    /// (`crate::orb::step_aside`). Why it couldn't be is said beside the button.
    pub(super) fn show_in_herdr(&mut self, addr: &str, cx: &mut Context<Self>) {
        let addr = addr.to_string();
        let task = cx.background_executor().spawn({
            let addr = addr.clone();
            async move { crate::show_in_front(&addr) }
        });
        let tower = self.tower.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            match &result {
                Ok(()) => eprintln!("[orb] {addr}: shown in Herdr"),
                Err(e) => eprintln!("[orb] {addr}: not shown in Herdr: {e:#}"),
            }
            let shown = result.is_ok();
            let _ = this.update(cx, |this, cx| {
                this.session.note = result.err().map(|e| (addr.clone(), format!("Couldn't show it in Herdr: {e:#}")));
                cx.notify();
            });
            // Out of the panel's own update: the floating panel may close.
            if shown {
                cx.update(|cx| crate::orb::step_aside(&tower, cx));
            }
        })
        .detach();
    }

    /// Why `addr` couldn't be shown in Herdr, if its last try failed.
    pub(super) fn show_note(&self, addr: &str) -> Option<AnyElement> {
        self.session.note.as_ref().filter(|(a, _)| a == addr).map(|(_, why)| cstat(why.clone(), true))
    }

    /// The session the window shows (none: another view): a new one's screen is read at once.
    pub(super) fn watch_session(&mut self, addr: Option<&str>, cx: &mut Context<Self>) {
        if self.session.addr.as_deref() == addr {
            return;
        }
        // (A note on why a session wasn't shown stays with its own button.)
        self.session = SessionUi { addr: addr.map(String::from), note: self.session.note.take(), ..Default::default() };
        self.session_tick(cx);
    }

    /// Every second while a session shows: what `next_look` says.
    pub(super) fn session_tick(&mut self, cx: &mut Context<Self>) {
        let Some(addr) = self.session.addr.clone() else { return };
        let Some(look) = next_look(self.session.reading, self.session.read_at.map(|t| t.elapsed()), self.session.above.is_some()) else { return };
        self.session.reading = true;
        let task = cx.background_executor().spawn({
            let addr = addr.clone();
            async move {
                let said = |o: anyhow::Result<crate::hc::Output>| o.ok().filter(|o| o.code == 0).map(|o| o.stdout).unwrap_or_default();
                let history = (look == Look::Above).then(|| said(crate::hc::history(&addr, 40)));
                let screen = said(crate::hc::screen(&addr));
                (history.map(|h| Above::of(&h, &screen)), screen)
            }
        });
        cx.spawn(async move |this, cx| {
            let (above, screen) = task.await;
            let _ = this.update(cx, |this, cx| {
                // Another session was opened meanwhile: this isn't its screen.
                if this.session.addr.as_deref() != Some(addr.as_str()) {
                    return;
                }
                this.session.reading = false;
                this.session.read_at = Some(Instant::now());
                this.session.above = above.or(this.session.above.take());
                this.session.screen = screen;
                cx.notify();
            });
        })
        .detach();
    }

    /// The session `addr` of `space`: its head and its body.
    pub(super) fn session_pane(&mut self, space: &str, addr: &str, all: &[Decision], missions: &Missions, cx: &mut Context<Self>) -> (AnyElement, Vec<AnyElement>) {
        let g = glass();
        let scope = Scope::Session { space: space.to_string(), addr: addr.to_string() };
        let back = scope.back().map(|(label, to)| tg("session-back", &label, false).on_click(cx.listener(move |this, _, _, cx| this.nav_to(to.clone(), cx))).into_any_element());
        let mission = missions.open.iter().find(|m| m.name == space);
        let member = mission.and_then(|m| m.sessions.iter().find(|s| s.address == addr)).cloned();
        let agent = self.tower.read(cx).s("agents").as_array().and_then(|a| a.iter().find(|x| x["address"] == addr)).cloned();
        let name = member
            .as_ref()
            .map(|m| m.name.clone())
            .or_else(|| agent.as_ref().and_then(|a| a["name"].as_str().map(String::from)))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| addr.to_string());
        let title = if space.is_empty() { name.clone() } else { format!("{space} › {name}") };
        let Some(status) = member.as_ref().map(|m| m.status.clone()).or_else(|| agent.as_ref().and_then(|a| a["status"].as_str().map(String::from))) else {
            return (whead(&title, vec![], back), vec![empty_box("This session is gone.")]);
        };
        let mut sub = vec![super::space::status_word(&status).to_string()];
        sub.extend(member.as_ref().map(|m| m.place()).filter(|p| !p.is_empty()));
        sub.extend(member.as_ref().and_then(|m| m.account.clone()).map(|a| format!("on {a}")));
        let mut lines = vec![div().child(sub.join(" · ")).into_any_element()];
        // A browser it uses now: which, its site, since when (amber when it shares the user's).
        let browser = member
            .as_ref()
            .and_then(|m| m.browser.clone())
            .or_else(|| agent.as_ref().and_then(|a| serde_json::from_value::<Vec<crate::browsers::Use>>(a["browsers"].clone()).ok()).and_then(|b| b.into_iter().next()));
        if let Some(b) = browser {
            let colour = if b.shared_with.is_empty() { super::CYAN } else { super::AMBER };
            lines.push(div().text_color(rgb(colour)).child(b.line).into_any_element());
        }
        // While it works: how its turn goes, and a side question to it that doesn't stop it.
        if status == "working" {
            let progress = member
                .as_ref()
                .and_then(|m| m.progress.clone())
                .or_else(|| agent.as_ref().and_then(|a| serde_json::from_value::<crate::progress::Progress>(a["progress"].clone()).ok()));
            if let Some(p) = progress {
                lines.push(super::space::progress_line(&p, crate::history::now_ms()));
            }
            let place = format!("progress:{addr}");
            let asking = self.full.as_ref().is_some_and(|f| f.busy.contains(&place));
            let who = addr.to_string();
            lines.push(
                h_flex()
                    .pt(px(4.0))
                    .child(
                        mbtn("session-progress", if asking { "Asking it aside…" } else { "How is it going?" }, false, None)
                            .on_click(cx.listener(move |this, _, _, cx| this.ask_progress(&who, cx))),
                    )
                    .into_any_element(),
            );
        }
        // Its task list, working or not: a line, a click opens it whole.
        let tasks = member
            .as_ref()
            .and_then(|m| m.tasks.clone())
            .or_else(|| agent.as_ref().and_then(|a| serde_json::from_value::<crate::progress::TaskList>(a["tasks"].clone()).ok()));
        if let Some(t) = tasks {
            lines.push(self.tasks_block(addr, &t, cx));
        }
        // To its terminal: at the top, where the way back is (its conversation can be long).
        let before = crate::orb::look::before();
        let to_herdr = |cx: &mut Context<Self>| {
            let a = addr.to_string();
            mbtn("session-show", "Show in Herdr", before, None).on_click(cx.listener(move |this, _, _, cx| this.show_in_herdr(&a, cx)))
        };
        let right = match before {
            true => back,
            false => Some(h_flex().gap(px(8.0)).items_center().child(to_herdr(cx)).children(back).into_any_element()),
        };
        let head = whead(&title, lines, right);

        let said = |text: String| div().px(px(4.0)).text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).child(super::talk::words(&addr, text));
        let mut items: Vec<AnyElement> = vec![];
        if !before {
            items.extend(self.show_note(addr));
        }
        // A decision that waits on it: named, with the way to its card.
        if let Some(d) = all.iter().find(|d| d.yours() && d.sessions.iter().any(|s| s.address == addr && s.waiting)) {
            // Its card is in its space's own queue (the only place a muted space's shows), if that space is open.
            let open = missions.open.iter().find(|m| d.in_space(&m.name)).map(|m| m.name.clone());
            let (id, to) = (d.id.clone(), open.map(Scope::Space).unwrap_or(Scope::All));
            items.push(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(rgb(AMBER))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(12.0)).text_color(rgb(AMBER)).child("It waits for your answer"))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).map(look::lines(2)).child(d.title.clone())),
                    )
                    .child(super::home::asking("session-card", "Open its card").on_click(cx.listener(move |this, _, _, cx| {
                        this.pick(&id, cx);
                        this.nav_to(to.clone(), cx);
                    })))
                    .into_any_element(),
            );
        }
        // Its brief, whole, and the job it left running (its row in the space says neither).
        if !before
            && let Some(m) = &member
        {
            let mut lines: Vec<AnyElement> = m.brief.iter().flat_map(|b| crate::briefs::session_lines(b)).filter(|(label, _)| *label != "Asked").map(|(label, text)| super::window::named(label, &text)).collect();
            lines.extend(m.job.as_ref().map(|j| div().text_color(rgb(if j.stuck { super::AMBER } else { super::CYAN })).child(j.line.clone()).into_any_element()));
            if !lines.is_empty() {
                items.push(v_flex().gap(px(6.0)).child(bay_label("Where it is")).child(v_flex().px(px(4.0)).gap(px(3.0)).text_size(px(13.0)).line_height(px(19.0)).text_color(g.muted).children(lines)).into_any_element());
            }
        }
        // What it was asked: its latest job, else its space's current request.
        let asked = self
            .jobs
            .iter()
            .rev()
            .find(|j| j.session == addr && !j.title.trim().is_empty())
            .map(|j| j.title.clone())
            .or_else(|| mission.and_then(|m| m.current()).map(|r| r.title.clone()));
        if let Some(asked) = asked {
            items.push(v_flex().gap(px(6.0)).child(bay_label("Asked")).child(said(asked)).into_any_element());
        }
        // Its last words: as its hooks heard them (the daemon's word), else from the history.
        if let Some(words) = member.as_ref().and_then(|m| m.said.as_deref().map(str::trim).filter(|w| !w.is_empty()).map(String::from)).or_else(|| last_words(&self.entries, addr)) {
            items.push(v_flex().gap(px(6.0)).child(bay_label("Last said")).child(said(words)).into_any_element());
        }
        // What still waits to go to it: a section of its own, above what
        // passed between you, the tower and it (which has it once it went in).
        let waiting = agent.as_ref().and_then(|a| a["waiting"].as_array().cloned()).unwrap_or_default();
        let pending = super::talk::pending_of(addr, &name, None, &waiting);
        items.extend(self.waiting_bay(&pending, false, cx));
        let thread = super::talk::without_waiting(super::talk::session_thread(&self.entries, addr, 60), &super::talk::waiting_texts(addr, &waiting));
        if !thread.is_empty() {
            items.push(
                v_flex()
                    .gap(px(8.0))
                    .child(bay_label(&format!("Between you, the tower and {name}")))
                    .children(thread.iter().map(|s| super::talk::said_row(s, "The tower", vec![])))
                    .into_any_element(),
            );
        }
        items.push(
            v_flex()
                .gap(px(6.0))
                .child(bay_label("Its screen now"))
                .child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(rgb(NAVY))
                        .border_1()
                        .border_color(rgba(LINE))
                        .font_family("Menlo")
                        .text_size(px(11.5))
                        .line_height(px(17.0))
                        .text_color(fill(PALE))
                        .child(match (self.session.screen.trim().is_empty(), self.session.read_at.is_some()) {
                            (false, _) => self.session.above.as_ref().map_or(self.session.screen.clone(), |a| a.with(&self.session.screen)).trim_end().to_string(),
                            (true, true) => "Nothing to read: it isn’t on this Mac, or Herdr isn’t open.".to_string(),
                            (true, false) => "Reading…".to_string(),
                        }),
                )
                .into_any_element(),
        );
        if before {
            items.push(acts_row().child(to_herdr(cx)).into_any_element());
            items.extend(self.show_note(addr));
        }
        (head, items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(kind: &str, session: &str, status: Option<&str>, text: &str, at: u64) -> Entry {
        Entry { kind: kind.into(), session: Some(session.into()), status: status.map(String::from), text: text.into(), at, ..Default::default() }
    }

    #[test]
    fn a_session_last_said_what_its_latest_report_says() {
        let entries = vec![
            e("job", "t1", Some("working"), "Plan the storefront live editor", 1),
            e("summary", "t1", None, "Reading the editor's code.", 2),
            e("job", "t1", Some("done"), "Wrote the plan.\nThree files changed.", 3),
            e("watch", "t1", None, "t1 (eyzflow) is now done. You had asked it: plan.", 4),
            e("job", "t2", Some("done"), "Answered the planning questions", 5),
            e("job", "t1", Some("working"), "Check the estimate", 6),
            e("job", "t3", Some("done"), "  ", 7),
        ];
        // What it was asked, the tower's own notes and other sessions don't count.
        assert_eq!(last_words(&entries, "t1").as_deref(), Some("Wrote the plan."));
        assert_eq!(last_words(&entries, "t2").as_deref(), Some("Answered the planning questions"));
        assert_eq!(last_words(&entries[..2], "t1").as_deref(), Some("Reading the editor's code."));
        assert_eq!((last_words(&entries, "t3"), last_words(&entries, "t9"), last_words(&entries[..1], "t1")), (None, None, None));
        let long = vec![e("job", "t1", Some("failed"), &"x".repeat(300), 1)];
        assert_eq!(last_words(&long, "t1").unwrap().chars().count(), 241);
    }

    /// Opened: its screen, then once what is above it, and from then on only the screen.
    #[test]
    fn what_is_above_a_screen_is_read_once() {
        let s = |n: u64| Some(Duration::from_secs(n));
        assert_eq!(next_look(false, None, false), Some(Look::Screen));
        assert_eq!(next_look(true, None, false), None, "one at a time");
        assert_eq!(next_look(false, s(0), false), Some(Look::Above));
        assert_eq!(next_look(true, s(5), false), None, "one at a time");
        assert_eq!((next_look(false, s(1), true), next_look(false, s(2), true), next_look(false, s(60), true)), (None, Some(Look::Screen), Some(Look::Screen)));
    }

    /// What is above stays there while the upper half of the screen does: the lines at its foot may change.
    #[test]
    fn what_is_above_a_screen_shows_while_it_joins() {
        let rows = |n: std::ops::Range<u32>, foot: &str| n.map(|i| format!("row {i}\n")).collect::<String>() + foot + "\n";
        let (screen, all) = (rows(40..50, "12:00"), rows(1..50, "12:00"));
        let above = Above::of(&all, &screen);
        assert_eq!(above.with(&screen), all.trim_end().to_string() + "\n");
        assert_eq!(above.with(&rows(40..50, "12:07")), rows(1..50, "12:07"));
        // It went on: the first rows would be missing between them.
        assert_eq!(above.with(&rows(43..53, "12:09")), rows(43..53, "12:09"));
        assert_eq!(Above::of(&all, &rows(43..53, "12:01")).with(&rows(43..53, "12:01")), rows(43..53, "12:01"));
        // Nothing above it was to be had, or nothing at all.
        assert_eq!(Above::of(&screen, &screen).with(&screen), screen);
        assert_eq!((Above::of("", &screen).with(&screen), Above::of("", "").with("")), (screen, String::new()));
    }

    #[test]
    fn test_sessions_are_never_listed() {
        assert!(is_test("qfix-two") && is_test(" Tower.Test=1 ") && !is_test("eyzflow") && !is_test("fix-q"));
    }
}

impl Panel {
    /// "How is it going?": `tower progress <session>`; the question and its
    /// answer land in its thread (the history), a failure says why here.
    pub(super) fn ask_progress(&mut self, addr: &str, cx: &mut Context<Self>) {
        let place = format!("progress:{addr}");
        let at = self.tower.read(cx).nav.scope.clone();
        self.run(&place, vec!["progress".into(), addr.to_string(), "--json".into()], cx, move |this, result, cx| {
            if let Err(e) = result {
                let text = format!("It couldn't be asked: {}", e.trim());
                this.tower.update(cx, |t, cx| {
                    t.nav.said_from(&at, at.clone(), text);
                    cx.notify();
                });
            }
            cx.notify();
        });
    }
}
