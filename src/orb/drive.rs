//! `HERDER_TOWER_ORB_DRIVE=<file>`: a test copy's windows are used as a
//! person would, without the pointer or the keyboard. Each line appended to
//! the file is one step, done through the window's own event handling (the
//! window needn't be in front, and nothing else on the Mac gets the event):
//!
//!   win floating|full     which window the next steps go to
//!   panel                 opens the floating panel (as a click on the orb), timed
//!   view <scope>          the full window at a view (`nav::Scope::parse`)
//!   size <w> <h>          the window's size, in points
//!   move|click <x> <y>    the pointer, in the window's points from its top left
//!   scroll <x> <y> <dy>   a wheel step there (dy < 0 goes down)
//!   key <keystroke>       a key press (`enter`, `cmd-k`, `1`, `shift-tab`)
//!   type <text>           the text as key presses
//!   wait <ms>
//!   bench <name> <x> <y> <dy> <n>   n wheel steps, a frame apart: what a frame cost
//!   mark <words>          said in the log
//!
//! Each step is said in the log once done (`[drive] <step>`), so a script
//! can wait for it. Only with `HERDER_TOWER_ORB_GHOST=1`: never the user's own orb,
//! and only in a debug build: a release build has none of this.
//! While it is on, `frame` times each drawing of a panel.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, point, px, size};

use super::{Tower, mac, nav};

/// The file the steps come from, if this orb is one that is driven.
pub fn file() -> Option<PathBuf> {
    static FILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("HERDER_TOWER_ORB_DRIVE").filter(|_| mac::ghost()).map(PathBuf::from)).clone()
}

thread_local! {
    /// When the drawing under way began, and what each since the last look cost.
    static FRAMES: RefCell<(Option<Instant>, Vec<Duration>)> = const { RefCell::new((None, vec![])) };
}

/// A panel starts drawing itself.
pub fn frame_begins() {
    if file().is_some() {
        FRAMES.with_borrow_mut(|f| f.0 = Some(Instant::now()));
    }
}

/// It is laid out and painted (called from its last child's paint).
pub fn frame_ends() {
    FRAMES.with_borrow_mut(|f| {
        if let Some(t) = f.0.take() {
            f.1.push(t.elapsed());
        }
    });
}

fn frames_taken() -> Vec<Duration> {
    FRAMES.with_borrow_mut(|f| std::mem::take(&mut f.1))
}

/// The process's own CPU time so far.
fn cpu() -> Duration {
    // SAFETY: getrusage fills the struct we own.
    let u = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u
    };
    let of = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    of(u.ru_utime) + of(u.ru_stime)
}

/// "n frames, median 3.1 ms, p95 6.0, worst 9.2".
fn costs(mut took: Vec<Duration>) -> String {
    if took.is_empty() {
        return "no frames".into();
    }
    took.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let at = |q: f64| ms(took[((took.len() - 1) as f64 * q).round() as usize]);
    format!("{} frames, median {:.1} ms, p95 {:.1}, worst {:.1}", took.len(), at(0.5), at(0.95), at(1.0))
}

/// Follows the file from its start, one step at a time.
pub fn start(tower: Entity<Tower>, cx: &mut App) {
    let Some(file) = file() else { return };
    eprintln!("[drive] following {}", file.display());
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut read = 0usize;
        let mut full = true;
        loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let whole = text.rfind('\n').map_or(0, |i| i + 1);
            let steps: Vec<String> = text.get(read..whole).unwrap_or("").lines().map(str::to_string).collect();
            read = whole.max(read);
            for step in steps.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let said = run(step, &mut full, &tower, cx).await;
                eprintln!("[drive] {step}{}{said}", if said.is_empty() { "" } else { ": " });
            }
            cx.background_executor().timer(Duration::from_millis(30)).await;
        }
    })
    .detach();
}

fn target(tower: &Entity<Tower>, full: bool, cx: &mut AsyncApp) -> Option<AnyWindowHandle> {
    cx.update(|cx| {
        let t = tower.read(cx);
        if full { t.full } else { t.floating }
    })
}

fn send(window: AnyWindowHandle, event: PlatformInput, cx: &mut AsyncApp) {
    let _ = window.update(cx, |_, window, cx| window.dispatch_event(event, cx));
}

fn wheel(x: f32, y: f32, dy: f32) -> PlatformInput {
    PlatformInput::Scroll(ScrollEvent {
        position: point(px(x), px(y)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    })
}

async fn run(step: &str, full: &mut bool, tower: &Entity<Tower>, cx: &mut AsyncApp) -> String {
    let (word, rest) = step.split_once(' ').unwrap_or((step, ""));
    let nums: Vec<f32> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
    let clock = cx.background_executor().clone();
    let wait = |ms: u64| clock.timer(Duration::from_millis(ms));
    match (word, nums.as_slice()) {
        ("win", _) => {
            *full = rest != "floating";
            return String::new();
        }
        ("mark", _) => return String::new(),
        ("wait", [ms]) => {
            wait(*ms as u64).await;
            return String::new();
        }
        ("panel", _) => {
            *full = false;
            frames_taken();
            let (began, used) = (Instant::now(), cpu());
            let orb = cx.update(|cx| tower.read(cx).orb);
            if let Some(o) = orb {
                let _ = o.update(cx, |orb, _, cx| orb.open_panel(true, cx));
                let _ = o.update(cx, |orb, _, _| {
                    if let Some(p) = orb.panel.as_mut() {
                        p.held = true;
                    }
                });
            }
            let opened = began.elapsed();
            // Its first drawing is on screen.
            for _ in 0..400 {
                if FRAMES.with_borrow(|f| !f.1.is_empty()) {
                    break;
                }
                wait(1).await;
            }
            let first = began.elapsed();
            wait(600).await;
            return format!("opened in {:.0} ms, first drawn at {:.0} ms, {:.0} ms of CPU with the half second after; {}", opened.as_secs_f64() * 1e3, first.as_secs_f64() * 1e3, (cpu() - used).as_secs_f64() * 1e3, costs(frames_taken()));
        }
        ("view", _) => {
            let (scope, _) = nav::Scope::parse(rest);
            tower.update(cx, |t, cx| {
                t.nav.go(scope);
                cx.notify();
            });
            return String::new();
        }
        _ => {}
    }
    let Some(window) = target(tower, *full, cx) else { return "no such window".into() };
    match (word, nums.as_slice()) {
        ("size", [w, h]) => {
            let _ = window.update(cx, |_, window, _| window.resize(size(px(*w), px(*h))));
        }
        ("move", [x, y]) => send(window, PlatformInput::MouseMove(MouseMoveEvent { position: point(px(*x), px(*y)), pressed_button: None, modifiers: Modifiers::default() }), cx),
        ("click", [x, y]) => {
            let (position, modifiers, button) = (point(px(*x), px(*y)), Modifiers::default(), MouseButton::Left);
            send(window, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
            wait(40).await;
            send(window, PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false }), cx);
            send(window, PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: 1 }), cx);
        }
        ("scroll", [x, y, dy]) => send(window, wheel(*x, *y, *dy), cx),
        ("key", _) => match Keystroke::parse_with_os(rest, gpui::OperatingSystem::Mac) {
            Ok(k) => {
                // Down and up again: a button is pressed by the key let go.
                let _ = window.update(cx, |_, window, cx| {
                    window.dispatch_keystroke(k.clone(), cx);
                    window.dispatch_event(gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: k }), cx);
                });
            }
            Err(e) => return format!("{e}"),
        },
        ("type", _) => {
            for c in rest.chars() {
                let key = if c == ' ' { "space".to_string() } else { c.to_lowercase().to_string() };
                let k = Keystroke { modifiers: Modifiers { shift: c.is_uppercase(), ..Default::default() }, key, key_char: Some(c.to_string()) };
                let _ = window.update(cx, |_, window, cx| window.dispatch_keystroke(k, cx));
            }
        }
        _ if word == "bench" => {
            let mut parts = rest.split_whitespace().skip(1).filter_map(|n| n.parse::<f32>().ok());
            let (Some(x), Some(y), Some(dy), Some(n)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return "bench <name> <x> <y> <dy> <n>".into() };
            frames_taken();
            let (began, used) = (Instant::now(), cpu());
            // The longest the UI thread didn't answer: a freeze between frames is in no frame's time.
            let mut stuck = Duration::ZERO;
            for _ in 0..n as usize {
                let at = Instant::now();
                send(window, wheel(x, y, dy), cx);
                wait(16).await;
                stuck = stuck.max(at.elapsed());
            }
            let (took, spent) = (began.elapsed(), cpu() - used);
            return format!(
                "{}; {:.0} ms of CPU over {:.0} ms; longest without an answer {:.0} ms",
                costs(frames_taken()),
                spent.as_secs_f64() * 1e3,
                took.as_secs_f64() * 1e3,
                stuck.as_secs_f64() * 1e3
            );
        }
        _ => return "not a step".into(),
    }
    String::new()
}
