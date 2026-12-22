//! How the windows look: by night, by day, or as they were before.
//!
//! - **One meaning a colour.** Amber is the user's (something waits for
//!   them), blue moves, green is done, rose failed or destroys something.
//!   Nothing else is drawn in them.
//! - **Two themes, one set of names.** The panels keep their names for the
//!   colours (`AMBER`, `SOFT`, `LINE`, …), and `rgb` and `rgba` here say what
//!   each is in the look showing. By day an accent as text is a dark ink of
//!   its hue; as a surface under dark text (`fill`) it stays the light lamp
//!   it is by night.
//! - **Readable over anything.** The glass is nearly solid: every text colour
//!   keeps 4.5:1 on every surface, with a white desktop behind the window or
//!   a black one (`tests::every_text_reads`).
//! - **The way back.** `Settings › Look › As before` is the glass as it was
//!   until December 2026, colours and layout. It is this Mac's choice, kept in
//!   `look.json` beside `window.json`; the daemon has no part in it.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Hsla, Rgba, StyleRefinement, Styled, WindowAppearance};
use serde::{Deserialize, Serialize};

/// What is drawn now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Night,
    Day,
    Before,
}

/// What the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    /// As the Mac's own appearance: day in light, night in dark.
    #[default]
    Mac,
    Day,
    Night,
    /// As it was: one blue glass, and the layout it had.
    Before,
}

impl Choice {
    pub const ALL: [Choice; 4] = [Choice::Mac, Choice::Day, Choice::Night, Choice::Before];

    pub fn label(self) -> &'static str {
        match self {
            Choice::Mac => "As the Mac",
            Choice::Day => "Day",
            Choice::Night => "Night",
            Choice::Before => "As before",
        }
    }

    /// What it means, in a line.
    pub fn says(self) -> &'static str {
        match self {
            Choice::Mac => "Day while the Mac is light, night while it is dark.",
            Choice::Day => "Always the light look.",
            Choice::Night => "Always the dark look.",
            Choice::Before => "The blue glass and the layout from before December 2026.",
        }
    }

    fn look(self, dark: bool) -> Look {
        match self {
            Choice::Before => Look::Before,
            Choice::Day => Look::Day,
            Choice::Night => Look::Night,
            Choice::Mac if dark => Look::Night,
            Choice::Mac => Look::Day,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    look: Choice,
}

#[cfg(test)]
thread_local! {
    /// The look one test's window has, whatever the others have.
    pub(crate) static TESTS: std::cell::Cell<Option<Choice>> = const { std::cell::Cell::new(None) };
}

/// The choice and the Mac's appearance, as `now` needs them at every colour.
static CHOICE: AtomicU8 = AtomicU8::new(UNREAD);
static DARK: AtomicU8 = AtomicU8::new(1);
const UNREAD: u8 = u8::MAX;

fn file() -> std::path::PathBuf {
    crate::config::state_dir().join("look.json")
}

/// What the user chose (`look.json`; read once).
pub fn choice() -> Choice {
    #[cfg(test)]
    if let Some(c) = TESTS.get() {
        return c;
    }
    let kept = CHOICE.load(Ordering::Relaxed);
    if let Some(c) = Choice::ALL.get(kept as usize) {
        return *c;
    }
    // A test's windows can be opened in any of them.
    let named = std::env::var("HERDER_TOWER_ORB_LOOK").ok().and_then(|v| serde_json::from_value(serde_json::Value::String(v)).ok());
    let c = named.unwrap_or_else(|| std::fs::read(file()).ok().and_then(|b| serde_json::from_slice::<Kept>(&b).ok()).unwrap_or_default().look);
    CHOICE.store(at(c), Ordering::Relaxed);
    c
}

fn at(c: Choice) -> u8 {
    Choice::ALL.iter().position(|x| *x == c).unwrap_or(0) as u8
}

/// Chosen in Settings: shown at once, and kept.
pub fn choose(c: Choice) -> std::io::Result<()> {
    CHOICE.store(at(c), Ordering::Relaxed);
    crate::save::whole(file(), serde_json::to_vec(&Kept { look: c })?)
}

/// The Mac's appearance as a window has it now. True when it changed.
pub fn sees(a: WindowAppearance) -> bool {
    let dark = matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark) as u8;
    DARK.swap(dark, Ordering::Relaxed) != dark
}

/// The look showing.
pub fn now() -> Look {
    choice().look(DARK.load(Ordering::Relaxed) == 1)
}

/// "As before" is chosen: the layout from before December 2026 too, not only its colours.
pub fn before() -> bool {
    choice() == Choice::Before
}

/// The glass itself, and what is written on it.
pub struct Glass {
    pub tint: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub bubble_tower: Hsla,
    pub edge: Hsla,
    /// The field one types in, its button for sending, and what is on them.
    pub pill: Hsla,
    pub pill_text: Hsla,
    pub pill_muted: Hsla,
    pub pill_hover: Hsla,
    pub pill_edge: Hsla,
    pub send: Hsla,
    pub on_send: Hsla,
    pub send_off: Hsla,
    /// The dot beside the seconds while it listens.
    pub listening: Hsla,
    /// The small wheel of what is under way.
    pub busy: Hsla,
}

pub fn glass() -> Glass {
    let c = |v: u32| Hsla::from(gpui::rgba(v));
    let of = |t: [u32; 16]| Glass {
        tint: c(t[0]),
        text: c(t[1]),
        muted: c(t[2]),
        faint: c(t[3]),
        bubble_tower: c(t[4]),
        edge: c(t[5]),
        pill: c(t[6]),
        pill_text: c(t[7]),
        pill_muted: c(t[8]),
        pill_hover: c(t[9]),
        send: c(t[10]),
        on_send: c(t[11]),
        send_off: c(t[12]),
        pill_edge: c(t[13]),
        listening: c(t[14]),
        busy: c(t[15]),
    };
    of(match now() {
        Look::Night => NIGHT,
        Look::Day => DAY,
        Look::Before => BEFORE,
    })
}

const NIGHT: [u32; 16] = [
    0x0e1624ee, 0xf3f6fbff, 0xc0cbdaff, 0xaab7c9ff, 0xd9e6ff17, 0xd9e6ff2b, 0x1d2a3cff, 0xf3f6fbff, 0xaab7c9ff, 0x2a394fff, 0xe6edf8ff, 0x141d2bff, 0x2a394fff, 0xd9e6ff1f, 0xaab7c9ff, 0xc0cbdaff,
];
const DAY: [u32; 16] = [
    0xeef2f7f2, 0x141d2bff, 0x3b485bff, 0x4b586bff, 0xffffffd9, 0x1a2a4233, 0xffffffff, 0x141d2bff, 0x5b687bff, 0xe6ebf2ff, 0x1d2330ff, 0xffffffff, 0x8b96a6ff, 0x1a2a4229, 0x5b687bff, 0x3b485bff,
];
const BEFORE: [u32; 16] = [
    0x4a6280a6, 0xffffffff, 0xffffffcc, 0xffffffa3, 0xffffff26, 0xffffff4d, 0xfffffff0, 0x1d2330ff, 0x8a93a3ff, 0xeef1f5ff, 0x1d2330ff, 0xffffffff, 0xd5dae2ff, 0xffffff00, 0x9aa3b2ff, 0xffffffff,
];

/// A field one types in has a hairline around it, so that it is seen on a
/// light card. "As before" had none, and its fields are as high as they were.
pub fn edged<E: Styled>(el: E) -> E {
    edged_in(now(), el)
}

fn edged_in<E: Styled>(look: Look, el: E) -> E {
    if look == Look::Before { el } else { el.border_1().border_color(glass().pill_edge) }
}

/// At most `n` lines, with "…" where the rest is cut off: `line_clamp` alone
/// cuts in the middle of a word, and nothing says that there is more. ("As
/// before" cuts as it did.)
pub fn lines<E: Styled>(n: usize) -> impl FnOnce(E) -> E {
    move |el| lines_in(now(), n, el)
}

fn lines_in<E: Styled>(look: Look, n: usize, el: E) -> E {
    let el = el.line_clamp(n);
    if look == Look::Before { el } else { el.text_ellipsis() }
}

/// The button for sending, under the pointer.
pub fn send_under(s: StyleRefinement) -> StyleRefinement {
    send_under_in(now(), s)
}

fn send_under_in(look: Look, s: StyleRefinement) -> StyleRefinement {
    if look == Look::Before { s.bg(gpui::rgb(0x2f3746)) } else { s.opacity(0.85) }
}

/// A named colour as text, a line or a mark, in the look showing. (On paper
/// and in the pictures' own window a colour is `gpui::rgb`'s.)
pub fn rgb(c: u32) -> Rgba {
    gpui::rgb(ink(c, now()))
}

fn ink(c: u32, look: Look) -> u32 {
    let (night, day) = match c {
        // Yours.
        0xffcf70 => (0xffc861, 0x7d4a00),
        // Moving.
        0x59d9ff => (0x86c8ff, 0x0a559e),
        // Failed, or destroys something.
        0xff8f8f | 0xffb3b3 => (0xffa49d, 0xa8231b),
        // Done.
        0x59d9fe | 0x7fd6a4 | 0x6eeaa8 | 0x9ff0c4 => (0x7fdba6, 0x17623a),
        // Chosen.
        0xcce0ff => (0xd3e0f5, 0x274a7d),
        // Of no weight.
        0xcdd6e6 | 0x9aa3b2 => (0xaab7c9, 0x4b586b),
        _ => (c, c),
    };
    match look {
        Look::Night => night,
        Look::Day => day,
        // A tick had the blue of what moves.
        Look::Before if c == 0x59d9fe => 0x59d9ff,
        Look::Before => c,
    }
}

/// A named colour as a surface under dark text (`NAVY`): a lamp, light in
/// every look.
pub fn fill(c: u32) -> Rgba {
    gpui::rgb(match (now(), c) {
        (Look::Before, c) => c,
        (_, 0xffcf70 | 0xffd98a) => 0xffc861,
        (_, 0x59d9ff) => 0x86c8ff,
        (_, 0xff8f8f) => 0xffa49d,
        (_, 0x6eeaa8 | 0x7fd6a4) => 0x7fdba6,
        (Look::Day, 0xcce0ff) => 0xc3d8f9,
        (_, c) => c,
    })
}

/// A named surface, line or veil, in the look showing.
pub fn rgba(c: u32) -> Rgba {
    gpui::rgba(veil(c, now()))
}

/// The empty part of a bar, in the look showing: seen on the glass and on a card.
pub fn track() -> Rgba {
    gpui::rgba(match now() {
        Look::Before => 0xffffff24,
        Look::Night => 0xd9e6ff2b,
        Look::Day => 0x1a2a4224,
    })
}

fn veil(c: u32, look: Look) -> u32 {
    let (rgb, a) = (c >> 8, c & 0xff);
    match (look, rgb) {
        (Look::Before, _) => c,
        // Raised over the glass: lighter than it, in both.
        (Look::Night, 0xffffff) if a <= 0x14 => 0xd9e6ff00 | (a * 2 / 3).max(7),
        (Look::Night, 0xffffff) if a <= 0x26 => 0xd9e6ff17,
        (Look::Night, 0xffffff) => 0xd9e6ff00 | a,
        (Look::Day, 0xffffff) if a <= 0x14 => 0xffffff8c,
        (Look::Day, 0xffffff) if a <= 0x26 => 0xffffffd9,
        // Lines, and what is chosen or held: ink by day.
        (Look::Day, 0xffffff) if a <= 0x40 => 0x1a2a4200 | (a * 3 / 5),
        (Look::Day, 0xffffff) => 0x1a2a4200 | a,
        // Sunk into it: code, a field.
        (Look::Day, 0x000000) => 0x1a2a4214,
        (Look::Night, 0x000000) => 0x00000040,
        (Look::Night, 0xff8f8f) => 0xffa49d00 | (a * 4 / 5),
        (Look::Day, 0xff8f8f) => 0xa8231b00 | if a > 0x40 { a } else { 0x14 },
        (_, 0xffcf70) => ink(0xffcf70, look) << 8 | a,
        _ => c,
    }
}

/// The controls of GPUI Kit (a text field's caret and selection, a tooltip)
/// go with the look.
pub fn dark_controls() -> bool {
    now() == Look::Night
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(c: u32) -> [f64; 3] {
        [(c >> 16 & 255) as f64, (c >> 8 & 255) as f64, (c & 255) as f64]
    }

    /// `c` (with its alpha) over an opaque ground.
    fn over(c: u32, ground: [f64; 3]) -> [f64; 3] {
        let (p, a) = (parts(c >> 8), (c & 255) as f64 / 255.0);
        std::array::from_fn(|i| p[i] * a + ground[i] * (1.0 - a))
    }

    fn luminance(c: [f64; 3]) -> f64 {
        let f = |v: f64| if v / 255.0 <= 0.03928 { v / 255.0 / 12.92 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    }

    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    const AMBER: u32 = 0xffcf70;
    const CYAN: u32 = 0x59d9ff;
    const ROSE: u32 = 0xff8f8f;
    const GREEN: u32 = 0x7fd6a4;
    const PALE: u32 = 0xcce0ff;

    #[test]
    fn every_text_reads() {
        for (look, glass) in [(Look::Night, NIGHT), (Look::Day, DAY)] {
            for desktop in [[0.0; 3], [255.0; 3]] {
                let ground = over(glass[0], desktop);
                // The glass, a row, a card, what is chosen, code, a warning.
                let surfaces = [0xffffff14, 0xffffff1c, 0xffffff2b, 0x0000002e, 0xff8f8f26].map(|s| over(veil(s, look), ground));
                for surface in std::iter::once(ground).chain(surfaces) {
                    let inks = [AMBER, CYAN, ROSE, GREEN, PALE, 0xcdd6e6].map(|c| ink(c, look));
                    for text in glass[1..4].iter().map(|c| c >> 8).chain(inks) {
                        let r = contrast(parts(text), surface);
                        assert!(r >= 4.5, "{look:?}: #{text:06x} is {r:.2}:1 on {surface:?} over {desktop:?}");
                    }
                }
            }
            // The field, and its button.
            assert!(contrast(parts(glass[7] >> 8), parts(glass[6] >> 8)) >= 7.0);
            assert!(contrast(parts(glass[8] >> 8), parts(glass[6] >> 8)) >= 4.5);
            assert!(contrast(parts(glass[11] >> 8), parts(glass[10] >> 8)) >= 7.0);
        }
    }

    #[test]
    fn dark_text_reads_on_every_fill() {
        for c in [0xffc861, 0x86c8ff, 0xffa49d, 0x7fdba6, 0xc3d8f9, PALE] {
            assert!(contrast(parts(0x16233a), parts(c)) >= 7.0, "{c:06x}");
        }
    }

    #[test]
    fn as_before_changes_no_colour() {
        for c in [AMBER, CYAN, ROSE, GREEN, PALE, 0xffffff] {
            assert_eq!(ink(c, Look::Before), c);
        }
        for c in [0xffffff14, 0xffffff2e, 0x0000002e, 0xff8f8f26] {
            assert_eq!(veil(c, Look::Before), c);
        }
    }

    /// What the windows had before December 2026, to the point and the shade.
    #[test]
    fn as_before_is_the_look_it_was() {
        assert_eq!(ink(0x59d9fe, Look::Before), CYAN, "a tick");
        let edge = |look| edged_in(look, gpui::div()).style().border_widths.top;
        assert_eq!(edge(Look::Before), None, "a field without an edge isn't two points higher");
        assert!(edge(Look::Day).is_some() && edge(Look::Night).is_some());
        let under = send_under_in(Look::Before, StyleRefinement::default());
        assert_eq!((under.background, under.opacity), (StyleRefinement::default().bg(gpui::rgb(0x2f3746)).background, None));
        assert_eq!((BEFORE[14], BEFORE[15]), (0x9aa3b2ff, 0xffffffff), "the dot while it listens, the small wheel");
    }

    #[test]
    fn text_that_is_cut_off_says_so() {
        let ends = |look| {
            let mut el = lines_in(look, 2, gpui::div());
            assert_eq!(el.text_style().line_clamp, Some(2));
            el.text_style().text_overflow.clone()
        };
        assert_eq!((ends(Look::Night), ends(Look::Day)), (Some(gpui::TextOverflow::Truncate("…".into())), Some(gpui::TextOverflow::Truncate("…".into()))));
        assert_eq!(ends(Look::Before), None, "as it was");
        // Nothing in the panels is cut without it.
        for (f, text) in panels() {
            for (i, l) in text.lines().enumerate().filter(|(_, l)| l.contains(".line_clamp(")) {
                assert!(l.contains(").text_ellipsis()"), "{f}:{}: use look::lines", i + 1);
            }
        }
    }

    /// The panels' source: file and text.
    fn panels() -> Vec<(String, String)> {
        let orb = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/orb");
        let files = std::fs::read_dir(orb.join("panel")).unwrap().flatten().map(|f| f.path()).chain([orb.join("panel.rs")]);
        files.map(|f| (f.display().to_string(), std::fs::read_to_string(&f).unwrap())).collect()
    }

    /// A field's edge is drawn in one place, which knows that "As before" has none.
    #[test]
    fn every_field_has_its_edge_from_here() {
        for (f, text) in panels() {
            assert!(!text.contains("pill_edge"), "{f}: use look::edged");
        }
    }

    #[test]
    fn the_mac_says_day_or_night() {
        assert_eq!(Choice::Mac.look(true), Look::Night);
        assert_eq!(Choice::Mac.look(false), Look::Day);
        assert_eq!(Choice::Day.look(true), Look::Day);
        assert_eq!(Choice::Before.look(false), Look::Before);
        assert_eq!(serde_json::from_str::<Kept>(r#"{"look":"night"}"#).unwrap().look, Choice::Night);
        // One it doesn't know: the Mac's.
        assert_eq!(serde_json::from_str::<Kept>("{}").unwrap().look, Choice::Mac);
    }

    /// A panel's colours are the look's: `gpui::rgb`'s are the night's, too light to
    /// read by day. (`viewer.rs` is the pictures' own window, dark in every look.)
    #[test]
    fn a_panel_takes_its_colours_from_the_look() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/orb/panel");
        for f in std::fs::read_dir(dir).unwrap().flatten().filter(|f| f.file_name() != "viewer.rs") {
            let text = std::fs::read_to_string(f.path()).unwrap();
            for list in text.split("use gpui::{").skip(1).filter_map(|t| t.split("};").next()) {
                assert!(!list.split(',').any(|n| matches!(n.trim(), "rgb" | "rgba")), "{}: use look's rgb", f.path().display());
            }
        }
    }

    /// A lamp under dark text is a `fill`: drawn with `rgb` it is a dark ink by day.
    #[test]
    fn surfaces_are_fills() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/orb/panel");
        for f in std::fs::read_dir(dir).unwrap().flatten() {
            let text = std::fs::read_to_string(f.path()).unwrap();
            for (i, l) in text.lines().enumerate().filter(|(_, l)| l.contains("NAVY")) {
                for c in ["AMBER", "PALE", "CYAN", "ROSE"] {
                    assert!(!l.contains(&format!(".bg(rgb({c}))")), "{}:{}: use fill({c}) under dark text", f.path().display(), i + 1);
                }
            }
        }
    }
}
