//! A Claude account at its usage limit, and the work moved off it.
//!
//! - **The limit.** A turn that ends on an API error fires Claude Code's
//!   StopFailure hook (`error`, and the message it showed as
//!   `last_assistant_message`): "You've hit your 5-hour limit · resets 3pm
//!   (Europe/Berlin)", "You're out of usage credits", the older "Claude AI
//!   usage limit reached|<reset>". `limit_of` reads one of those as the
//!   account's usage limit; a plain rate limit (Claude Code retries those)
//!   is none. The mod's own record of each account's usage (`cca
//!   --porcelain`'s `U` lines) says the same of a window at 100%.
//! - **Out.** The account the session ran on is out until its reset (from
//!   the message, else the mod's record, else `UNKNOWN_OUT_MS` from now),
//!   kept in `failover.json` in the state folder. So is one the mod records
//!   at 100% (`Book::spent`): with paid usage credits on, no message comes.
//! - **Back.** At that reset. Before it, a turn that goes through there
//!   proves nothing: paid usage credits let one through too. Only Claude
//!   Code's own count of the plan's usage, taken since the limit, with that
//!   window really lower (`stands_lower`), or the user's word (`tower
//!   failover clear <account>`) brings it back.
//! - **Where to.** `pick`: the accounts in the mod's order (the default
//!   first), less the one it ran on, those out, and those not signed in.
//!   None left: every account is out, and the first back is the one whose
//!   reset comes first.
//! - **The move** (`crate::daemon::failover`): in place, in the session's
//!   own terminal, so its address, and with it its agenda tasks, queued
//!   instructions, watch and cards, stay what they were: Herdr keeps the
//!   terminal (`hc keep`), its `claude` is ended, and the shell Herdr leaves
//!   runs `cd <folder> && exec cca <account> -n <name> <flags> --resume
//!   <session>`. What it was doing is sent once more (`carry_on`), and the
//!   user is told in one line (`told`).
//! - **All out.** One decision (`card`) says when the first account
//!   resets; the sessions wait in the book, and the tower moves or
//!   continues each one as soon as an account has usage again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::accounts::{Account, Usage};

/// An account out of usage whose reset isn't known is tried again after this long.
pub const UNKNOWN_OUT_MS: u64 = 60 * 60_000;
/// Two resets this close are one window's (as the mod reads them).
const SAME_WINDOW_MS: u64 = 60 * 60_000;
/// A window is really lower again under this percent: one at its limit can read as 99.
const LOWER: f64 = 90.0;
/// What the mod records of a spent window is written down again when it moved by more than this.
const SPENT_MOVED_MS: u64 = 5 * 60_000;
/// The moves kept for `tower failover`.
const KEEP_MOVES: usize = 50;
/// The longest instruction carried over into the note a moved session gets.
const PROMPT_CHARS: usize = 1500;

// ---- the limit ----

/// A usage limit, as the message that ended a turn says it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    /// Which: "5-hour limit", "weekly limit", "usage credits", or "usage limit".
    pub what: String,
    /// When it resets, in the message's words ("3pm (Europe/Berlin)").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resets: String,
    /// The same, as a time (Unix ms), when it reads as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_ms: Option<u64>,
}

/// Whether a failed turn (`error`: StopFailure's error type, `text`: the
/// message Claude Code showed) ended on the account's usage limit.
pub fn limit_of(error: &str, text: &str, now_ms: u64) -> Option<Limit> {
    let t = text.replace(['\u{2019}', '\u{2018}'], "'");
    let lower = t.to_lowercase();
    // The older form: "Claude AI usage limit reached|1700000000".
    if let Some(at) = lower.find("usage limit reached") {
        let epoch = t
            .get(at..)
            .unwrap_or("")
            .split('|')
            .nth(1)
            .and_then(|s| s.trim().split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|s| s.parse::<u64>().ok());
        let resets_ms =
            epoch.map(|s| if s > 100_000_000_000 { s } else { s * 1000 }).or_else(|| resets_words(&t).and_then(|w| reset_ms(&w, now_ms)));
        return Some(Limit { what: "usage limit".into(), resets: resets_words(&t).unwrap_or_default(), resets_ms });
    }
    let what = ["you've hit your ", "you have hit your ", "you've reached your ", "you have reached your "].iter().find_map(|p| {
        let at = lower.find(p)? + p.len();
        let rest = t.get(at..)?;
        let end = rest.find(['·', '\u{2219}', '.', '\n', '(']).unwrap_or(rest.len());
        Some(rest[..end].trim().to_string())
    });
    let what = match what {
        Some(w) if w.to_lowercase().contains("limit") || w.to_lowercase().contains("budget") || w.to_lowercase().contains("usage") => w,
        Some(_) => return None,
        None if lower.contains("out of usage") || lower.contains("out of extra usage") => "usage credits".to_string(),
        // "rate_limit" alone is a busy API, which Claude Code waits out itself.
        None if error == "rate_limit" && (lower.contains("usage limit") || lower.contains("limit reached")) => "usage limit".to_string(),
        None => return None,
    };
    let resets = resets_words(&t).unwrap_or_default();
    let resets_ms = if resets.is_empty() { None } else { reset_ms(&resets, now_ms) };
    Some(Limit { what, resets, resets_ms })
}

/// "… · resets 3pm (Europe/Berlin)" → "3pm (Europe/Berlin)".
fn resets_words(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let at = lower.find("resets ")? + "resets ".len();
    let rest = text.get(at..)?;
    let end = rest.find(['·', '\u{2219}', '\n']).unwrap_or(rest.len());
    let words = rest[..end].trim().trim_end_matches('.').trim();
    (!words.is_empty()).then(|| words.to_string())
}

const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// When reset words fall, in local time: the next such moment after `now`.
/// "3pm", "3:30pm", "15:00", "Mon 9am", "Nov 18, 9am", "Nov 18 at 9:30am";
/// a zone in parentheses is the Mac's own (it isn't converted).
pub fn reset_ms(words: &str, now_ms: u64) -> Option<u64> {
    let words = words.split('(').next().unwrap_or("").to_lowercase();
    let tokens: Vec<&str> =
        words.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty() && *w != "at" && *w != "on").collect();
    let mut clock: Option<(i32, i32)> = None;
    let mut weekday: Option<i32> = None;
    let mut month: Option<i32> = None;
    let mut mday: Option<i32> = None;
    for (i, w) in tokens.iter().enumerate() {
        if let Some(c) = clock_of(w, tokens.get(i + 1).copied()) {
            clock = Some(c);
        } else if let Some(d) = DAYS.iter().position(|d| w.starts_with(d)) {
            weekday = Some(d as i32);
        } else if let Some(m) = MONTHS.iter().position(|m| w.starts_with(m)) {
            month = Some(m as i32);
        } else if let Ok(n) = w.trim_end_matches(|c: char| c.is_alphabetic()).parse::<i32>()
            && (1..=31).contains(&n)
            && month.is_some()
        {
            mday = Some(n);
        }
    }
    let (hour, min) = clock.unwrap_or((0, 0));
    if clock.is_none() && month.is_none() && weekday.is_none() {
        return None;
    }
    let secs = (now_ms / 1000) as libc::time_t;
    // SAFETY: localtime_r fills the struct we own; mktime reads it.
    let at = |days: i32, mon: Option<i32>, day: Option<i32>, year_plus: i32| unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        (tm.tm_hour, tm.tm_min, tm.tm_sec) = (hour, min, 0);
        if let (Some(m), Some(d)) = (mon, day) {
            (tm.tm_mon, tm.tm_mday) = (m, d);
        }
        tm.tm_year += year_plus;
        tm.tm_mday += days;
        tm.tm_isdst = -1;
        let t = libc::mktime(&mut tm);
        (t > 0).then_some(t as u64 * 1000)
    };
    if let Some(m) = month {
        let day = mday.unwrap_or(1);
        let this = at(0, Some(m), Some(day), 0)?;
        return Some(if this > now_ms { this } else { at(0, Some(m), Some(day), 1)? });
    }
    if let Some(d) = weekday {
        // SAFETY: as above.
        let today = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&secs, &mut tm);
            tm.tm_wday
        };
        let mut ahead = (d - today).rem_euclid(7);
        let mut t = at(ahead, None, None, 0)?;
        if t <= now_ms {
            ahead += 7;
            t = at(ahead, None, None, 0)?;
        }
        return Some(t);
    }
    let t = at(0, None, None, 0)?;
    Some(if t > now_ms { t } else { at(1, None, None, 0)? })
}

/// "3pm", "3:30pm", "15:00", "9" followed by "am": (hour, minute).
fn clock_of(w: &str, next: Option<&str>) -> Option<(i32, i32)> {
    let (num, half) = if let Some(n) = w.strip_suffix("am") {
        (n, Some(false))
    } else if let Some(n) = w.strip_suffix("pm") {
        (n, Some(true))
    } else if matches!(next, Some("am") | Some("pm")) {
        (w, Some(next == Some("pm")))
    } else {
        (w, None)
    };
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit() || c == ':') {
        return None;
    }
    let (h, m) = match num.split_once(':') {
        Some((h, m)) => (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?),
        // A bare number is a clock only with am/pm ("18" alone is a day).
        None if half.is_some() => (num.parse::<i32>().ok()?, 0),
        None => return None,
    };
    if !(0..60).contains(&m) {
        return None;
    }
    let h = match half {
        Some(pm) if (1..=12).contains(&h) => (h % 12) + if pm { 12 } else { 0 },
        Some(_) => return None,
        None if (0..24).contains(&h) => h,
        None => return None,
    };
    Some((h, m))
}

/// A time as the user reads it: "15:00", or "Mon 15:00" when not today.
pub fn when(ms: u64, now_ms: u64) -> String {
    let tm = |ms: u64| {
        let secs = (ms / 1000) as libc::time_t;
        // SAFETY: localtime_r fills the struct we own.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&secs, &mut tm);
            tm
        }
    };
    let (t, n) = (tm(ms), tm(now_ms));
    let clock = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    if (t.tm_year, t.tm_yday) == (n.tm_year, n.tm_yday) {
        return clock;
    }
    let day = DAYS[t.tm_wday.clamp(0, 6) as usize];
    let day = format!("{}{}", day[..1].to_uppercase(), &day[1..]);
    if ms.saturating_sub(now_ms) < 6 * 86_400_000 {
        format!("{day} {clock}")
    } else {
        format!("{day} {} {}, {clock}", t.tm_mday, MONTHS[t.tm_mon.clamp(0, 11) as usize])
    }
}

// ---- what is kept ----

/// An account the tower found out of usage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Out {
    pub since_ms: u64,
    /// Its latest limit message: only a count of its usage taken after it says anything of now.
    pub last_ms: u64,
    /// When it has usage again (None: not known, see `UNKNOWN_OUT_MS`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    pub limit: Limit,
}

/// An account found with usage again before the reset its limit named: a
/// limit reset the user used, which refills the usage and keeps the reset
/// day (Claude Code counts the window lower, or the user said so). What
/// held it out then was refilled: what the mod still records of those
/// windows (a window's percent only ever goes up there until it resets)
/// doesn't hold it out any more.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Back {
    pub at_ms: u64,
    /// The session whose turn went through.
    pub by: String,
    /// The windows refilled, by their reset (Unix ms): the one its limit
    /// named, and those the mod recorded as spent then.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<u64>,
}

/// A session moved to another account.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Moved {
    pub at_ms: u64,
    pub address: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// The tower it is (`tower`, `tower-<space>`), when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tower: Option<String>,
    pub from: String,
    pub to: String,
    pub session_id: String,
    /// `moved`, or `failed` (and why).
    pub how: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// The MCP servers it used that `from` had connected and `to` hasn't (`crate::mcps::lost`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<String>,
}

/// A session that waits for an account: every one was out when it hit its limit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waiting {
    pub address: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tower: Option<String>,
    /// The account it runs on.
    pub account: String,
    pub since_ms: u64,
    pub limit: Limit,
    /// What it was doing when it stopped: sent again when it goes on.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// The MCP servers it used, by tool key (`crate::mcps::used_in`): where it goes should have them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
}

impl Waiting {
    /// How it is called on the card: a tower by its space.
    pub fn called(&self) -> String {
        called(&self.name, self.space.as_deref(), self.tower.as_deref())
    }
}

/// "fix-login (sandbox)", "the sandbox tower", "the tower".
pub fn called(name: &str, space: Option<&str>, tower: Option<&str>) -> String {
    match (tower, space) {
        (Some(_), Some(sp)) => format!("the {sp} tower"),
        (Some(_), None) => "the tower".into(),
        (None, Some(sp)) if !sp.eq_ignore_ascii_case(name) => format!("{name} ({sp})"),
        _ => name.to_string(),
    }
}

/// `failover.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    /// By account name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub out: BTreeMap<String, Out>,
    /// Accounts found with usage again before their reset, by name (`Back`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub back: BTreeMap<String, Back>,
    /// Accounts with a window the mod records at 100%, and until when
    /// (`note_spent`): out for what starts a session too, which doesn't
    /// read the mod's record.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub spent: BTreeMap<String, u64>,
    /// Accounts out of usage on which a turn went through all the same,
    /// and since when: they may be paid, with usage credits. Told once.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub paid: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<Moved>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<Waiting>,
    /// The card saying every account is out, while it is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The user said to leave the waiting ones stopped: nothing goes on by itself.
    pub hold: bool,
    /// The card was answered or put away: not raised again until one more session waits.
    pub card_closed: bool,
}

impl Book {
    /// An account found out (again): until the later of what is known.
    pub fn mark_out(&mut self, account: &str, limit: &Limit, until_ms: Option<u64>, now_ms: u64) {
        // That window spent again (any, when its reset isn't known): what the mod records of it counts again.
        match (until_ms, self.back.get_mut(account)) {
            (Some(u), Some(b)) => {
                b.windows.retain(|w| w.abs_diff(u) > SAME_WINDOW_MS);
                if b.windows.is_empty() {
                    self.back.remove(account);
                }
            }
            _ => {
                self.back.remove(account);
            }
        }
        let o = self.out.entry(account.to_string()).or_default();
        if o.until_ms.is_none_or(|u| u <= now_ms) || o.since_ms == 0 {
            o.since_ms = now_ms;
        }
        o.last_ms = now_ms;
        o.until_ms = match (o.until_ms.filter(|u| *u > now_ms), until_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => b.or(a),
        };
        o.limit = limit.clone();
    }

    /// `account` has usage again (`by`: whose turn went through, or who
    /// said so; `spent`: the windows the mod records as spent now,
    /// `Usage::spent`): what the tower found is forgotten, and those
    /// windows and the one its limit named read as refilled. What the
    /// tower had found (None: it hadn't, or it was over).
    pub fn found_back(&mut self, account: &str, by: &str, spent: &[u64], now_ms: u64) -> Option<Out> {
        let o = self.out.remove(account).filter(|o| out_until(o, now_ms).is_some());
        self.spent.remove(account);
        self.paid.remove(account);
        let mut windows: Vec<u64> = o.as_ref().and_then(|o| o.until_ms).into_iter().chain(spent.iter().copied()).collect();
        windows.sort_unstable();
        windows.dedup();
        if !windows.is_empty() {
            let b = self.back.entry(account.to_string()).or_default();
            b.at_ms = now_ms;
            b.by = by.to_string();
            b.windows.extend(windows);
            b.windows.sort_unstable();
            b.windows.dedup();
        }
        o
    }

    /// The accounts the mod records as spent now, less the windows refilled
    /// since. Whether that changed what is kept.
    pub fn note_spent(&mut self, usage: &BTreeMap<String, Usage>, now_ms: u64) -> bool {
        let now: BTreeMap<String, u64> = usage
            .iter()
            .filter_map(|(name, u)| {
                let until = u.spent(now_ms).into_iter().filter(|r| !refilled(self.back.get(name), *r)).max()?;
                // (A reset not known is an hour from now, at every look.)
                let kept = self.spent.get(name).filter(|k| k.abs_diff(until) <= SPENT_MOVED_MS);
                Some((name.clone(), *kept.unwrap_or(&until)))
            })
            .collect();
        let changed = now != self.spent;
        self.spent = now;
        changed
    }

    /// What is over: accounts back, the windows refilled early that have
    /// reset since, moves past `KEEP_MOVES`.
    pub fn tidy(&mut self, now_ms: u64) -> bool {
        let count = |b: &Book| (b.out.len(), b.back.len(), b.spent.len(), b.paid.len(), b.moves.len());
        let before = count(self);
        self.out.retain(|_, o| out_until(o, now_ms).is_some());
        self.back.retain(|_, b| b.windows.iter().any(|w| *w > now_ms));
        self.spent.retain(|_, until| *until > now_ms);
        let (out, spent) = (&self.out, &self.spent);
        self.paid.retain(|a, _| out.contains_key(a) || spent.contains_key(a));
        if self.moves.len() > KEEP_MOVES {
            let cut = self.moves.len() - KEEP_MOVES;
            self.moves.drain(..cut);
        }
        before != count(self)
    }

    pub fn moved(&mut self, m: Moved) {
        self.moves.push(m);
        self.tidy(crate::history::now_ms());
    }
}

/// Until when an account found out stays out (None: it is back).
pub fn out_until(o: &Out, now_ms: u64) -> Option<u64> {
    let until = o.until_ms.unwrap_or(o.since_ms + UNKNOWN_OUT_MS);
    (until > now_ms).then_some(until)
}

/// Until when an account has no usage: what the tower found, or what the
/// mod recorded (`usage`, or as the daemon last saw it when that isn't
/// given: `Book::spent`), the later. None: it has usage. A window the mod
/// records as spent doesn't count once the account was found with usage
/// again before that window's reset (`Back`): the mod keeps a window's
/// highest percent until it resets, so a refilled one still reads as spent
/// there.
pub fn account_out(book: &Book, usage: Option<&Usage>, name: &str, now_ms: u64) -> Option<u64> {
    let found = book.out.get(name).and_then(|o| out_until(o, now_ms));
    let back = book.back.get(name);
    let spent = match usage {
        Some(u) => u.spent(now_ms),
        None => book.spent.get(name).copied().filter(|r| *r > now_ms).into_iter().collect(),
    };
    found.max(spent.into_iter().filter(|r| !refilled(back, *r)).max())
}

/// Whether a spent window resetting at `resets_ms` is one found refilled
/// (within the hour the mod reads as one window).
fn refilled(back: Option<&Back>, resets_ms: u64) -> bool {
    back.is_some_and(|b| b.windows.iter().any(|w| w.abs_diff(resets_ms) <= SAME_WINDOW_MS))
}

/// Whether `account`'s window resetting at `resets_ms` was refilled since
/// the mod recorded it: its percent there is from before (`Back`).
pub fn refilled_window(book: &Book, account: &str, resets_ms: Option<u64>) -> bool {
    resets_ms.is_some_and(|r| refilled(book.back.get(account), r))
}

// ---- back before the reset ----

/// The plan's usage as Claude Code last counted it, in percent: what it
/// keeps of its server's answer in the account's `.claude.json`. Unlike
/// the mod's record it can go down again before the window's reset. (That
/// paid usage credits don't bring it down isn't said anywhere: it is taken
/// to be so.)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Counted {
    pub at_ms: u64,
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
}

/// `Counted`, from the text of a `.claude.json`. None: it keeps none, or
/// one of another account than is signed in there now.
pub fn counted_in(claude_json: &str) -> Option<Counted> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct File {
        cached_usage_utilization: Kept,
        oauth_account: Signed,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Kept {
        fetched_at_ms: u64,
        account_uuid: String,
        utilization: Windows,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Signed {
        account_uuid: String,
    }
    #[derive(Deserialize)]
    struct Windows {
        five_hour: Option<Percent>,
        seven_day: Option<Percent>,
    }
    #[derive(Deserialize)]
    struct Percent {
        utilization: f64,
    }
    let f: File = serde_json::from_str(claude_json).ok()?;
    let k = f.cached_usage_utilization;
    (!k.account_uuid.is_empty() && k.account_uuid == f.oauth_account.account_uuid).then(|| Counted {
        at_ms: k.fetched_at_ms,
        five_hour: k.utilization.five_hour.map(|w| w.utilization),
        seven_day: k.utilization.seven_day.map(|w| w.utilization),
    })
}

/// Which window a limit is of: the week's (true) or the five hours'
/// (false). None: another (a model's, "usage credits"), or not said.
fn weekly(limit: &Limit) -> Option<bool> {
    match limit.what.to_lowercase().as_str() {
        "weekly limit" | "7-day limit" => Some(true),
        "5-hour limit" | "session limit" => Some(false),
        _ => None,
    }
}

/// Whether the window `limit` is of really stands lower again: counted
/// after `after_ms` (the limit), well under it, and the other window not
/// spent either. The percent it stands at. Anything else (no count since,
/// a model's limit, a window not counted) shows nothing: None.
pub fn stands_lower(limit: &Limit, counted: Option<Counted>, after_ms: u64) -> Option<f64> {
    let c = counted.filter(|c| c.at_ms > after_ms)?;
    let (own, other) = if weekly(limit)? { (c.seven_day, c.five_hour) } else { (c.five_hour, c.seven_day) };
    own.filter(|p| *p < LOWER && other.is_none_or(|o| o < 100.0))
}

/// When the window `limit` is of resets, by the mod's record, spent there
/// or not (it can read as 99 % at the limit).
pub fn window_reset(limit: &Limit, usage: &Usage, now_ms: u64) -> Option<u64> {
    let w = if weekly(limit)? { &usage.seven_day } else { &usage.five_hour };
    w.as_ref()?.resets_ms.filter(|r| *r > now_ms)
}

/// Who brought accounts back when the user said they have usage again.
pub const BY_CLEAR: &str = "tower failover clear";

/// `tower failover`, of an account back before its reset: since when, and by what.
pub fn said_back(at: &str, by: &str) -> String {
    match by {
        BY_CLEAR => format!("has usage again since {at}, before its reset (you said so: {BY_CLEAR})"),
        _ => format!("has usage again since {at}, before its reset (a turn of {by} went through, and Claude Code counts it lower)"),
    }
}

/// The model families a limit can be of ("You've reached your Fable limit
/// for this week").
pub const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// Whether a turn that went through on `model` (asked only for a model's
/// limit) went past the limit at all: any model does for the account's own
/// limits, only that model for one of a model's ("Fable limit for this
/// week"; a model not known: no).
pub fn past_limit(limit: &Limit, model: &dyn Fn() -> Option<String>) -> bool {
    let what = limit.what.to_lowercase();
    match FAMILIES.iter().find(|f| what.contains(*f)) {
        None => true,
        Some(f) => model().is_some_and(|m| m.to_lowercase().contains(f)),
    }
}

/// The model of the last reply in a Claude Code transcript (its last
/// lines: a reply's `message.model`, not Claude Code's own `<synthetic>`).
pub fn last_model(transcript: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 256 * 1024;
    let mut f = std::fs::File::open(transcript).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut bytes = vec![];
    f.take(TAIL).read_to_end(&mut bytes).ok()?;
    String::from_utf8_lossy(&bytes).lines().rev().filter(|l| l.contains("\"assistant\"")).find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        let m = v["message"]["model"].as_str()?;
        (v["type"] == "assistant" && !m.starts_with('<')).then(|| m.to_string())
    })
}

/// What the user is told when an account they used a limit reset on is
/// found with usage again: "The default account has usage again before
/// its weekly limit reset (it was out until Sun 02:00): a turn of
/// fix-login went through at 19:20, and Claude Code counts 4% used."
pub fn told_reset(account: &str, who: &str, out: &Out, used: f64, now_ms: u64) -> String {
    let reset = out.until_ms.map(|u| format!(" (it was out until {})", when(u, now_ms))).unwrap_or_default();
    format!(
        "The {account} account has usage again before its {} reset{reset}: a turn of {who} went through at {}, and Claude Code counts {used:.0}% used.",
        out.limit.what,
        when(now_ms, now_ms)
    )
}

/// What the user is told, once, when a turn went through on an account
/// that is out and nothing shows its usage is back: "A turn of fix-login
/// went through on the default account, which is out of usage until Sun
/// 02:00. The tower can't tell a limit reset from paid usage credits, so
/// nothing else goes there until then. If you used a limit reset, say so:
/// tower failover clear default."
pub fn told_paid(account: &str, who: &str, until_ms: u64, now_ms: u64) -> String {
    format!(
        "A turn of {who} went through on the {account} account, which is out of usage until {}. The tower can't tell a limit reset from paid usage credits, so nothing else goes there until then. If you used a limit reset, say so: {BY_CLEAR} {account}.",
        when(until_ms, now_ms)
    )
}

pub fn path() -> PathBuf {
    // Tests keep theirs in a temporary folder, never in the user's state folder.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("herder-tower-test-{}", std::process::id())).join("failover.json");
    }
    crate::config::state_dir().join("failover.json")
}

pub fn load_from(path: &Path) -> Book {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_to(path: &Path, b: &Book) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(b)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Whether the tower hasn't found this account out of usage.
pub fn usable(account: &str) -> bool {
    account_out(&load_from(&path()), None, account, crate::history::now_ms()).is_none()
}

/// The account of `list` for what names none: the first that has usage
/// (the default first). Every one out: the first that no turn went through
/// on since (what starts there waits for its reset; on one with paid usage
/// credits it would be paid), else the first. None: there are none.
pub fn starts_on(book: &Book, list: &[Account], now_ms: u64) -> Option<String> {
    let has = |a: &&Account| account_out(book, None, &a.name, now_ms).is_none();
    let unpaid = |a: &&Account| !book.paid.contains_key(&a.name);
    list.iter().find(has).or_else(|| list.iter().find(unpaid)).or(list.first()).map(|a| a.name.clone())
}

/// Until when `account` is out of usage, when a turn went through on it
/// since (`Book::paid`): what starts there may be paid.
pub fn paid_until(book: &Book, account: &str, now_ms: u64) -> Option<u64> {
    book.paid.get(account).and_then(|_| account_out(book, None, account, now_ms))
}

/// Why nothing opens by itself now (None: it may): every account is out of
/// usage, and on each a turn went through since, so what starts may be
/// paid. Asked with the disk's room (`crate::disk::hold`): the same starts
/// wait, and the user's own open.
pub fn hold() -> Option<String> {
    #[cfg(test)]
    return tests::HOLD.with_borrow(Clone::clone);
    #[cfg(not(test))]
    {
        let book = load_from(&path());
        // (Nearly always: the mod isn't asked for its accounts then.)
        if book.paid.is_empty() {
            return None;
        }
        held(&book, &crate::accounts::list().ok()?, crate::history::now_ms())
    }
}

fn held(book: &Book, list: &[Account], now_ms: u64) -> Option<String> {
    paid_until(book, &starts_on(book, list, now_ms)?, now_ms)?;
    let first = list.iter().filter_map(|a| account_out(book, None, &a.name, now_ms)).min()?;
    Some(format!("every Claude account is out of usage, the first until {}, and what starts now may be paid (usage credits)", when(first, now_ms)))
}

// ---- where to ----

/// Where a session at its limit goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    /// This account has usage left.
    To(String),
    /// Every account is out. The first back, and when (None: not known).
    AllOut { first: Option<(String, u64)> },
    /// No accounts are known (the mod isn't installed): nowhere to go.
    NoAccounts,
}

/// The account a session on `from` goes to: the first in the mod's order
/// (the default first) that isn't `from`, isn't out, and is signed in.
pub fn pick(list: &[Account], usage: &BTreeMap<String, Usage>, book: &Book, from: Option<&str>, now_ms: u64) -> Pick {
    if list.is_empty() {
        return Pick::NoAccounts;
    }
    let signed_in = |a: &Account| a.email.trim() != "not signed in";
    let out = |a: &Account| account_out(book, usage.get(&a.name), &a.name, now_ms);
    if let Some(a) = list.iter().find(|a| Some(a.name.as_str()) != from && signed_in(a) && out(a).is_none()) {
        return Pick::To(a.name.clone());
    }
    let first = list
        .iter()
        .filter(|a| signed_in(a) || Some(a.name.as_str()) == from)
        .filter_map(|a| out(a).map(|u| (a.name.clone(), u)))
        .min_by_key(|(_, u)| *u);
    Pick::AllOut { first }
}

/// `pick`, keeping a session's MCP servers where it can: of the accounts
/// it could go to, the first that loses none of those it used (`lost`: what
/// it would lose on an account), else the one that loses the fewest (the
/// first of those). With what it loses there.
pub fn pick_keeping(list: &[Account], usage: &BTreeMap<String, Usage>, book: &Book, from: Option<&str>, now_ms: u64, lost: &dyn Fn(&str) -> Vec<String>) -> (Pick, Vec<String>) {
    let signed_in = |a: &Account| a.email.trim() != "not signed in";
    let open: Vec<&Account> =
        list.iter().filter(|a| Some(a.name.as_str()) != from && signed_in(a) && account_out(book, usage.get(&a.name), &a.name, now_ms).is_none()).collect();
    match open.iter().map(|a| (a.name.clone(), lost(&a.name))).min_by_key(|(_, l)| l.len()) {
        Some((to, l)) => (Pick::To(to), l),
        None => (pick(list, usage, book, from, now_ms), vec![]),
    }
}

/// What is said of the MCP servers a move loses: ` It used Sentry, which
/// orca doesn't have connected.` (`lost`: their labels; none: nothing).
pub fn lost_words(to: &str, lost: &[String]) -> String {
    match lost {
        [] => String::new(),
        [one] => format!(" It used {one}, which {to} doesn't have connected."),
        [rest @ .., last] => format!(" It used {} and {last}, which {to} doesn't have connected.", rest.join(", ")),
    }
}

/// What a moved session is told of the MCP servers it lost.
pub fn lost_note(to: &str, lost: &[String]) -> String {
    if lost.is_empty() {
        return String::new();
    }
    let names = match lost {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => unreachable!(),
    };
    format!(
        "\n\nNote: you used {names} before the move, and the {to} account doesn't have {} connected, so {} tools aren't here now. If what you're doing needs {}, say so in your answer instead of working around it.",
        if lost.len() == 1 { "it" } else { "them" },
        if lost.len() == 1 { "its" } else { "their" },
        if lost.len() == 1 { "it" } else { "them" }
    )
}

// ---- the move ----

/// The command line that resumes a session's conversation on `account`:
/// the tower's own folders first when they aren't the usual ones (a tower
/// run beside the real one: its hooks reach it), then `cca <account> -n
/// <name> <flags> --resume <session>`.
pub fn resume_argv(cca: &str, account: &str, name: &str, flags: &[String], session_id: &str, env: &[(String, String)]) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    if !env.is_empty() {
        a.push("env".into());
        a.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    }
    a.extend([cca.to_string(), account.to_string()]);
    if !name.trim().is_empty() {
        a.extend(["-n".into(), name.to_string()]);
    }
    a.extend(flags.iter().cloned());
    a.extend(["--resume".into(), session_id.to_string()]);
    a
}

/// What is typed into the shell Herdr left: into its folder, and the
/// resume in the shell's place (so the terminal ends with it, as before).
pub fn resume_line(cwd: &str, argv: &[String]) -> String {
    let cmd = argv.iter().map(|a| crate::reopen::quote(a)).collect::<Vec<_>>().join(" ");
    if cwd.is_empty() { format!("exec {cmd}") } else { format!("cd {} && exec {cmd}", crate::reopen::quote(cwd)) }
}

/// The start and the end of a long instruction.
fn clip(text: &str, n: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= n {
        return text.to_string();
    }
    let head: String = text.chars().take(n * 2 / 3).collect();
    let tail: String = text.chars().skip(count - n / 3).collect();
    format!("{head} … {tail}")
}

/// What a moved session is told once it runs again: why, and to go on
/// with what it was doing (`prompt`: its last instruction, when known).
pub fn carry_on(from: &str, to: &str, limit: &Limit, prompt: &str) -> String {
    let mut s = format!(
        "The Claude account {from} hit its {}, so the tower moved you to the {to} account: this is the same conversation, resumed where it stopped. Carry on with what you were doing; nothing of it is done unless you did it.",
        limit.what
    );
    let prompt = prompt.trim();
    if !prompt.is_empty() {
        s.push_str(&format!(" Your last instruction was:\n\n{}", clip(prompt, PROMPT_CHARS)));
    }
    s
}

/// Who, as a sentence opens with it: "The sandbox tower", but a session's
/// name as it is spelled ("fix-login").
pub fn opening(who: &str) -> String {
    match who.strip_prefix("the ") {
        Some(rest) => format!("The {rest}"),
        None => who.to_string(),
    }
}

/// The one line the user is told of a move.
pub fn told(who: &str, from: &str, to: &str, limit: &Limit, until_ms: Option<u64>, now_ms: u64) -> String {
    let back = match until_ms {
        Some(u) => format!(" (back at {})", when(u, now_ms)),
        None if !limit.resets.is_empty() => format!(" (resets {})", limit.resets),
        None => String::new(),
    };
    let who = opening(who);
    format!("{who} moved from the {from} account to {to}: {from} hit its {}{back}.", limit.what)
}

/// Claude Code goes on by itself at a usage limit's reset ("Continue
/// automatically at usage limit", on unless turned off in /config): the
/// last lines of its screen say it will, or does ("Continuing automatically
/// 3pm", "Usage limit has reset · Continuing automatically", "Usage limit
/// available again · continuing now"). The latest such line decides: one
/// that says it won't ends it ("this task will not resume on its own",
/// "Automatic continue cancelled", "… was cancelled", "… stopped", "… was
/// turned off", "your login changed or ended"). Its words read in Claude
/// Code 2.1.352 and 2.1.353.
///
/// It goes on at the reset only: an account back before (a limit reset
/// used, `tower failover clear`) has it still waiting for that time.
pub fn continues_itself(screen: &str) -> bool {
    let lines: Vec<String> = screen.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect();
    let wont = |l: &str| {
        l.contains("will not resume on its own")
            || l.contains("login changed or ended")
            || (l.contains("automatic continue") && (l.contains("cancel") || l.contains("stopped") || l.contains("turned off")))
    };
    let will = |l: &str| l.contains("continuing automatically") || l.contains("continue automatically") || l.contains("continuing now");
    lines[lines.len().saturating_sub(12)..]
        .iter()
        .rev()
        .find_map(|l| if wont(l) { Some(false) } else if will(l) { Some(true) } else { None })
        .unwrap_or(false)
}

/// What a session that waited on its own account is told once that one is back.
pub fn carry_back(account: &str, limit: &Limit, prompt: &str) -> String {
    let mut s = format!(
        "The Claude account {account} has usage again after its {}. Carry on with what you were doing when it stopped.",
        limit.what
    );
    let prompt = prompt.trim();
    if !prompt.is_empty() {
        s.push_str(&format!(" Your last instruction was:\n\n{}", clip(prompt, PROMPT_CHARS)));
    }
    s
}

/// The line the user is told when one that waited goes on where it is.
pub fn told_back(who: &str, account: &str) -> String {
    let who = opening(who);
    format!("{who} goes on: the {account} account has usage again.")
}

/// The card while every account is out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub title: String,
    pub detail: String,
    /// (label, why, code, the tower's pick).
    pub options: Vec<(String, String, String, bool)>,
}

/// The code an option of the card carries (`decisions::Opt::text`).
pub const WAIT: &str = "accounts:wait";
pub const STOP: &str = "accounts:stop";

/// The card for the sessions that wait (None: none wait). `first`: the
/// first account back, and when; `out`: every account and until when.
pub fn card(waiting: &[Waiting], first: Option<&(String, u64)>, out: &[(String, Option<u64>)], now_ms: u64) -> Option<Card> {
    if waiting.is_empty() {
        return None;
    }
    let names: Vec<String> = waiting.iter().map(Waiting::called).collect();
    let who =
        if names.len() == 1 { format!("{} waits", names[0]) } else { format!("{} sessions wait ({})", names.len(), names.join(", ")) };
    let first_line = match first {
        Some((a, u)) => format!("The first back is {a}, at {}.", when(*u, now_ms)),
        None => "When the first one resets isn't known.".to_string(),
    };
    let title = format!("Every Claude account is out of usage: {who}. {first_line}");
    let detail = out
        .iter()
        .map(|(a, u)| match u {
            Some(u) => format!("{a}: out until {}", when(*u, now_ms)),
            None => format!("{a}: out"),
        })
        // It isn't always noticed by itself: said where they'd look for it.
        .chain([format!("If you used a limit reset on one, say so, and what waits for it goes on at once: {BY_CLEAR} <account>")])
        .collect::<Vec<_>>()
        .join("\n");
    let at = first.map(|(a, u)| format!("{a} at {}", when(*u, now_ms))).unwrap_or_else(|| "the first reset".into());
    let options = vec![
        (
            format!("Go on at {}", first.map(|(_, u)| when(*u, now_ms)).unwrap_or_else(|| "the reset".into())),
            format!("the tower moves or continues each one as soon as an account has usage again ({at})"),
            WAIT.to_string(),
            true,
        ),
        ("Leave them stopped".to_string(), "nothing goes on by itself: continue them yourself".to_string(), STOP.to_string(), false),
    ];
    Some(Card { title, detail, options })
}

/// What the card's answer asks: wait (true) or leave them stopped (false).
pub fn of_code(code: &str) -> Option<bool> {
    match code {
        WAIT => Some(true),
        STOP => Some(false),
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    thread_local! {
        /// A stand-in for `hold`: tests never see the user's own accounts.
        pub static HOLD: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    fn acc(name: &str) -> Account {
        Account { name: name.into(), email: format!("{name}@example.com"), browser: None }
    }

    /// Unix ms of a local time today (hour, minute).
    fn today_at(now_ms: u64, h: i32, m: i32) -> u64 {
        let secs = (now_ms / 1000) as libc::time_t;
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&secs, &mut tm);
            (tm.tm_hour, tm.tm_min, tm.tm_sec) = (h, m, 0);
            tm.tm_isdst = -1;
            libc::mktime(&mut tm) as u64 * 1000
        }
    }

    #[test]
    fn a_usage_limit_is_read_off_the_message_a_plain_rate_limit_is_not() {
        let now = today_at(crate::history::now_ms(), 10, 0);
        let l = limit_of("rate_limit", "You've hit your 5-hour limit · resets 3pm (Europe/Berlin)", now).unwrap();
        assert_eq!((l.what.as_str(), l.resets.as_str()), ("5-hour limit", "3pm (Europe/Berlin)"));
        assert_eq!(l.resets_ms, Some(today_at(now, 15, 0)));
        let l = limit_of("", "You’ve hit your weekly limit ∙ resets Mon 9am", now).unwrap();
        assert_eq!(l.what, "weekly limit");
        assert!(l.resets_ms.is_some_and(|r| r > now && r - now <= 7 * 86_400_000));
        assert_eq!(
            limit_of("billing_error", "You're out of usage credits. Run /usage-credits to continue", now).unwrap().what,
            "usage credits"
        );
        let old = limit_of("", "Claude AI usage limit reached|1794600000", now).unwrap();
        assert_eq!(old.resets_ms, Some(1_794_600_000_000));
        // A busy API, a refusal, an answer that talks about limits: none.
        assert_eq!(limit_of("rate_limit", "API Error: Request rejected (429) · retrying", now), None);
        assert_eq!(limit_of("server_error", "API Error: 500", now), None);
        assert_eq!(limit_of("", "I raised the upload size limit to 10 MB.", now), None);
        assert_eq!(limit_of("", "You've hit your stride, nice", now), None);
    }

    #[test]
    fn claude_code_going_on_by_itself_at_the_reset_is_read_off_its_screen() {
        let foot = "\n\n╭──────╮\n│ >    │\n╰──────╯";
        let at = |line: &str| format!("  ⎿  You've hit your weekly limit · resets Mon 9am\n     {line}{foot}");
        // Its words, as Claude Code 2.1.352 and 2.1.353 have them.
        for line in ["Continuing automatically Mon 9am", "Usage limit reached again · set to continue automatically Mon 9am", "Usage limit has reset · Continuing automatically", "Usage limit available again · continuing now"] {
            assert!(continues_itself(&at(line)), "{line}");
        }
        for line in [
            "Automatic continue was turned off · this task will not resume on its own",
            "Automatic continue stopped after repeated usage limit hits\n     This task will not resume on its own (/rate-limit-options to try again)",
            "Automatic continue stopped · the usage limit now resets more than 24 hours out, so this task will not resume on its own (/rate-limit-options to wait anyway)",
            "/rate-limit-options to see what you can do",
            // It said it would, then was turned off while it waited.
            "Continuing automatically Mon 9am\n     Automatic continue was turned off · this task will not resume on its own",
            "Continuing automatically Mon 9am\n     The automatic continue at the usage-limit reset was cancelled (/rate-limit-options to wait again)",
            "Continuing automatically Mon 9am\n     Automatic continue cancelled · your login changed or ended",
            "Continuing automatically Mon 9am\n     Automatic continue cancelled",
            "Continuing automatically Mon 9am\n     Automatic continue stopped",
            "Continuing automatically Mon 9am\n     Claude Code exited during the wait, so the task will not resume on its own when the usage limit resets (send a prompt after the reset to continue)",
            "Continuing automatically Mon 9am\n     your login changed or ended",
        ] {
            assert!(!continues_itself(&at(line)), "{line}");
        }
        assert!(!continues_itself(""));
        // A wait cancelled earlier, then a new one it will go on from: the latest says.
        assert!(continues_itself(&at("Automatic continue cancelled\n     Usage limit reached again · set to continue automatically Mon 9am")));
        let old = format!("{}\n{}", at("Continuing automatically Mon 9am"), "a later line\n".repeat(20));
        assert!(!continues_itself(&old), "what scrolled up doesn't count");
    }

    #[test]
    fn reset_words_are_the_next_such_time() {
        let now = today_at(crate::history::now_ms(), 16, 0);
        assert_eq!(reset_ms("3pm", now), Some(today_at(now, 15, 0) + 86_400_000), "3pm has passed today: tomorrow's");
        assert_eq!(reset_ms("5:30pm (Europe/Berlin)", now), Some(today_at(now, 17, 30)));
        assert_eq!(reset_ms("21:15", now), Some(today_at(now, 21, 15)));
        assert!(reset_ms("Nov 18, 9am", now).is_some_and(|t| t > now));
        assert!(reset_ms("Nov 18 at 9:30am", now).is_some_and(|t| t > now));
        assert_eq!(reset_ms("soon", now), None);
        assert_eq!(clock_of("13pm", None), None);
        assert_eq!(clock_of("9", Some("am")), Some((9, 0)));
        assert_eq!(clock_of("18", None), None, "a bare number is no clock");
    }

    #[test]
    fn a_session_goes_to_the_first_account_with_usage_the_default_first() {
        let now = 1_000_000_000_000;
        let list = vec![acc("default"), acc("work"), acc("side")];
        let mut book = Book::default();
        let none = BTreeMap::new();
        assert_eq!(pick(&list, &none, &book, Some("default"), now), Pick::To("work".into()));
        assert_eq!(pick(&list, &none, &book, Some("work"), now), Pick::To("default".into()), "the default first");
        book.mark_out("default", &Limit { what: "5-hour limit".into(), ..Default::default() }, Some(now + 3_600_000), now);
        assert_eq!(pick(&list, &none, &book, Some("work"), now), Pick::To("side".into()), "the default is out");
        // Not signed in: never a place to go.
        let unsigned = vec![acc("default"), Account { name: "new".into(), email: "not signed in".into(), browser: None }];
        assert_eq!(pick(&unsigned, &none, &book, Some("default"), now), Pick::AllOut { first: Some(("default".into(), now + 3_600_000)) });
        // What the mod recorded counts too.
        let mut usage = BTreeMap::new();
        usage.insert(
            "work".to_string(),
            Usage { five_hour: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 600_000) }), seven_day: None },
        );
        usage.insert(
            "side".to_string(),
            Usage { five_hour: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now - 1) }), seven_day: None },
        );
        assert_eq!(pick(&list, &usage, &book, Some("default"), now), Pick::To("side".into()), "side's window reset already");
        usage.get_mut("side").unwrap().seven_day = Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 7_200_000) });
        assert_eq!(
            pick(&list, &usage, &book, Some("default"), now),
            Pick::AllOut { first: Some(("work".into(), now + 600_000)) },
            "work is back first"
        );
        assert_eq!(pick(&[], &usage, &book, None, now), Pick::NoAccounts);
        // An account out with no reset known is tried again after a while.
        let mut b = Book::default();
        b.mark_out("work", &Limit::default(), None, now);
        assert_eq!(account_out(&b, None, "work", now + 1), Some(now + UNKNOWN_OUT_MS));
        assert_eq!(account_out(&b, None, "work", now + UNKNOWN_OUT_MS), None);
        assert!(b.tidy(now + UNKNOWN_OUT_MS) && b.out.is_empty());
    }

    #[test]
    fn the_resume_runs_in_the_shells_place_on_the_other_account() {
        let flags = vec!["--model".to_string(), "claude-opus-5-5".to_string()];
        let argv = resume_argv("/u/cca", "orca", "fix-login", &flags, "s-1", &[]);
        assert_eq!(argv, ["/u/cca", "orca", "-n", "fix-login", "--model", "claude-opus-5-5", "--resume", "s-1"]);
        assert_eq!(resume_line("/w/my app", &argv), "cd '/w/my app' && exec /u/cca orca -n fix-login --model claude-opus-5-5 --resume s-1");
        let env = vec![("HERDER_TOWER_STATE".to_string(), "/tmp/t".to_string())];
        assert_eq!(
            resume_argv("cca", "default", "", &[], "s-2", &env),
            ["env", "HERDER_TOWER_STATE=/tmp/t", "cca", "default", "--resume", "s-2"]
        );
    }

    #[test]
    fn the_user_is_told_in_one_line_and_the_session_what_to_go_on_with() {
        let now = today_at(crate::history::now_ms(), 10, 0);
        let limit = Limit { what: "5-hour limit".into(), resets: "3pm".into(), resets_ms: Some(today_at(now, 15, 0)) };
        assert_eq!(
            told(&called("fix-login", Some("sandbox"), None), "default", "orca", &limit, limit.resets_ms, now),
            "fix-login (sandbox) moved from the default account to orca: default hit its 5-hour limit (back at 15:00)."
        );
        assert_eq!(
            told(&called("tower-sandbox", Some("sandbox"), Some("tower-sandbox")), "default", "orca", &limit, None, now),
            "The sandbox tower moved from the default account to orca: default hit its 5-hour limit (resets 3pm)."
        );
        let note = carry_on("default", "orca", &limit, "fix the login bug");
        assert!(
            note.contains("moved you to the orca account") && note.ends_with("Your last instruction was:\n\nfix the login bug"),
            "{note}"
        );
        assert!(!carry_on("default", "orca", &limit, " ").contains("last instruction"));
    }

    #[test]
    fn every_account_out_is_one_card_saying_when_the_first_is_back() {
        let now = today_at(crate::history::now_ms(), 10, 0);
        assert_eq!(card(&[], None, &[], now), None);
        let w = |name: &str, tower: Option<&str>| Waiting {
            address: "t1".into(),
            name: name.into(),
            space: Some("sandbox".into()),
            tower: tower.map(String::from),
            account: "default".into(),
            ..Default::default()
        };
        let first = ("orca".to_string(), today_at(now, 15, 0));
        let c = card(
            &[w("fix-login", None), w("tower-sandbox", Some("tower-sandbox"))],
            Some(&first),
            &[("default".into(), Some(today_at(now, 16, 0))), ("orca".into(), Some(first.1))],
            now,
        )
        .unwrap();
        assert_eq!(
            c.title,
            "Every Claude account is out of usage: 2 sessions wait (fix-login (sandbox), the sandbox tower). The first back is orca, at 15:00."
        );
        assert_eq!(
            c.detail,
            format!("default: out until 16:00\n{}: out until 15:00\nIf you used a limit reset on one, say so, and what waits for it goes on at once: tower failover clear <account>", first.0)
        );
        assert_eq!(
            c.options.iter().map(|o| (o.0.as_str(), o.2.as_str(), o.3)).collect::<Vec<_>>(),
            [("Go on at 15:00", WAIT, true), ("Leave them stopped", STOP, false)]
        );
        assert_eq!((of_code(WAIT), of_code(STOP), of_code("reopen:*")), (Some(true), Some(false), None));
        let unknown = card(&[w("fix-login", None)], None, &[("default".into(), None)], now).unwrap();
        assert!(unknown.title.ends_with("fix-login (sandbox) waits. When the first one resets isn't known."), "{}", unknown.title);
    }

    /// A limit reset refills an account's usage and keeps its reset day:
    /// the mod still records that window at its highest (99 % or 100 %),
    /// and the tower had it out until the reset its limit named. Once a
    /// turn went through on it, neither holds it out; a new hit does again.
    #[test]
    fn an_account_found_with_usage_again_is_out_no_more_until_its_next_hit() {
        let now = 1_000_000_000_000;
        let reset = now + 30 * 3_600_000;
        let weekly = Limit { what: "weekly limit".into(), resets: "Sun 2am".into(), resets_ms: Some(reset) };
        let window = |used: f64, resets_ms: u64| Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used, resets_ms: Some(resets_ms) }) };
        let mut b = Book::default();
        assert_eq!(b.found_back("default", "fix-login", &[], now), None, "not out: nothing to bring back");
        b.mark_out("default", &weekly, Some(reset), now);
        let full = window(100.0, reset);
        assert_eq!(account_out(&b, Some(&full), "default", now + 60_000), Some(reset));
        assert_eq!(account_out(&b, Some(&window(99.0, reset)), "default", now + 60_000), Some(reset), "99 %: out by what the tower found");
        // A turn went through: out no more, though the mod still reads that window as spent.
        let o = b.found_back("default", "fix-login", &[], now + 120_000).unwrap();
        assert_eq!((o.limit.what.as_str(), o.until_ms), ("weekly limit", Some(reset)));
        assert!(b.out.is_empty());
        assert_eq!(b.back["default"], Back { at_ms: now + 120_000, by: "fix-login".into(), windows: vec![reset] });
        assert_eq!(account_out(&b, Some(&full), "default", now + 180_000), None, "the refilled window, at its highest");
        assert_eq!(account_out(&b, Some(&window(100.0, reset + 1_800_000)), "default", now + 180_000), None, "the same window, as the mod reads one");
        // Another window spent since: that counts.
        assert_eq!(account_out(&b, Some(&window(100.0, reset + 7 * 86_400_000)), "default", now + 180_000), Some(reset + 7 * 86_400_000));
        let five = Usage { five_hour: Some(crate::accounts::Window { used: 100.0, resets_ms: Some(now + 3_600_000) }), seven_day: full.seven_day.clone() };
        assert_eq!(account_out(&b, Some(&five), "default", now + 180_000), Some(now + 3_600_000), "its 5-hour window spent since");
        // One recorded as spent when the turn went through was refilled with it.
        let mut b2 = Book::default();
        b2.mark_out("default", &weekly, Some(reset), now);
        b2.found_back("default", "fix-login", &five.spent(now + 120_000), now + 120_000).unwrap();
        assert_eq!(b2.back["default"].windows, [now + 3_600_000, reset]);
        assert_eq!(account_out(&b2, Some(&five), "default", now + 180_000), None);
        assert!(!b2.tidy(now + 3_600_000) && b2.tidy(reset) && b2.back.is_empty(), "kept until the last of them resets");
        // Only this account's.
        b.mark_out("spare", &weekly, Some(reset), now);
        assert_eq!(account_out(&b, Some(&full), "spare", now + 180_000), Some(reset));
        // A 5-hour limit since: that window counts, the refilled week still doesn't.
        let mut b3 = Book::default();
        b3.mark_out("default", &weekly, Some(reset), now);
        b3.found_back("default", "fix-login", &five.spent(now + 120_000), now + 120_000).unwrap();
        b3.mark_out("default", &Limit { what: "5-hour limit".into(), ..Default::default() }, Some(now + 3_600_000), now + 300_000);
        assert_eq!(b3.back["default"].windows, [reset]);
        assert_eq!(account_out(&b3, Some(&full), "default", now + 3_600_000), None, "past the 5-hour reset, the week still refilled");
        // Out only by what the mod records (no limit the tower saw): the windows alone are refilled.
        let mut b4 = Book::default();
        assert_eq!(b4.found_back("default", "fix-login", &full.spent(now), now), None);
        assert_eq!(b4.back["default"].windows, [reset]);
        assert_eq!(account_out(&b4, Some(&full), "default", now + 60_000), None);
        // At its next limit it is out again, the window as recorded with it.
        b.mark_out("default", &weekly, None, now + 600_000);
        assert!(!b.back.contains_key("default"));
        assert_eq!(account_out(&b, Some(&full), "default", now + 660_000), Some(reset));
        // A reset not known and nothing recorded: out no more, nothing to keep.
        let mut b = Book::default();
        b.mark_out("default", &Limit { what: "usage limit".into(), ..Default::default() }, None, now);
        b.found_back("default", "fix-login", &[], now + 60_000).unwrap();
        assert_eq!(account_out(&b, None, "default", now + 120_000), None);
        assert!(b.out.is_empty() && b.back.is_empty(), "nothing to keep: {b:?}");
        // Past the reset its limit named, the window would have reset anyway: forgotten.
        let mut b = Book::default();
        b.mark_out("default", &weekly, Some(reset), now);
        b.found_back("default", "fix-login", &[], now + 60_000).unwrap();
        assert!(!b.tidy(reset - 1) && b.tidy(reset) && b.back.is_empty());
        // Kept in failover.json.
        let mut b = Book::default();
        b.mark_out("default", &weekly, Some(reset), now);
        b.found_back("default", "fix-login", &[], now + 60_000).unwrap();
        let read: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(read, b);
    }

    #[test]
    fn a_limit_of_a_model_is_lifted_only_by_a_turn_on_that_model() {
        let now = 1_000_000_000_000;
        let fable = limit_of("rate_limit", "You've reached your Fable limit for this week. Switch models?", now).unwrap();
        assert_eq!(fable.what, "Fable limit for this week");
        assert!(past_limit(&fable, &|| Some("claude-fable-5-2".into())));
        assert!(!past_limit(&fable, &|| Some("claude-opus-5-5".into())), "another model's turn says nothing of Fable's limit");
        assert!(!past_limit(&fable, &|| None), "a model not known: no");
        // The account's own limits: any turn, the transcript not even read.
        for what in ["weekly limit", "5-hour limit", "usage limit", "session limit", "usage credits"] {
            assert!(past_limit(&Limit { what: what.into(), ..Default::default() }, &|| panic!("read for {what}")));
        }
    }

    #[test]
    fn only_its_own_window_counted_lower_since_the_limit_shows_a_reset() {
        let limit = |what: &str| Limit { what: what.into(), ..Default::default() };
        let c = |at_ms: u64, five_hour: Option<f64>, seven_day: Option<f64>| Some(Counted { at_ms, five_hour, seven_day });
        for (what, counted, lower) in [
            ("weekly limit", c(101, None, Some(3.5)), Some(3.5)),
            ("Weekly limit", c(101, Some(60.0), Some(89.9)), Some(89.9)),
            ("5-hour limit", c(101, Some(0.0), Some(97.0)), Some(0.0)),
            ("session limit", c(101, Some(12.0), None), Some(12.0)),
            // Not since the limit, or no count at all.
            ("weekly limit", c(100, None, Some(3.5)), None),
            ("weekly limit", None, None),
            // Still at it.
            ("weekly limit", c(101, None, Some(100.0)), None),
            ("weekly limit", c(101, None, Some(99.0)), None),
            ("weekly limit", c(101, None, Some(90.0)), None),
            // Not counted, or only the other one lower, or the other one spent.
            ("weekly limit", c(101, Some(3.0), None), None),
            ("5-hour limit", c(101, Some(100.0), Some(3.0)), None),
            ("5-hour limit", c(101, Some(0.0), Some(100.0)), None),
            // Another limit: no window of the plan's says anything of it.
            ("usage credits", c(101, Some(1.0), Some(1.0)), None),
            ("usage limit", c(101, Some(1.0), Some(1.0)), None),
            ("Fable limit for this week", c(101, Some(1.0), Some(1.0)), None),
            ("monthly budget", c(101, Some(1.0), Some(1.0)), None),
        ] {
            assert_eq!(stands_lower(&limit(what), counted, 100), lower, "{what} {counted:?}");
        }
    }

    #[test]
    fn the_plans_usage_is_read_only_of_the_account_signed_in() {
        let file = |signed: &str, kept: serde_json::Value| serde_json::json!({ "oauthAccount": { "accountUuid": signed }, "cachedUsageUtilization": kept, "projects": {} }).to_string();
        let kept = |five: serde_json::Value, week: serde_json::Value| serde_json::json!({ "fetchedAtMs": 5_000, "accountUuid": "a-1", "utilization": { "five_hour": five, "seven_day": week, "other": null } });
        let week = serde_json::json!({ "utilization": 47, "resets_at": "2031-01-05T01:00:00+00:00" });
        assert_eq!(counted_in(&file("a-1", kept(serde_json::Value::Null, week.clone()))), Some(Counted { at_ms: 5_000, five_hour: None, seven_day: Some(47.0) }));
        assert_eq!(counted_in(&file("a-2", kept(serde_json::Value::Null, week.clone()))), None, "of the account signed in there before");
        assert_eq!(counted_in(&file("", serde_json::json!({ "fetchedAtMs": 5_000, "accountUuid": "", "utilization": {} }))), None);
        // A percent that isn't a number, or anything missing: nothing is read of it.
        assert_eq!(counted_in(&file("a-1", kept(serde_json::Value::Null, serde_json::json!({ "utilization": "47%" })))), None);
        assert_eq!(counted_in(&file("a-1", serde_json::Value::Null)), None);
        for text in ["", "{}", "{\"cachedUsageUtilization\": {"] {
            assert_eq!(counted_in(text), None, "{text}");
        }
    }

    /// What starts a session reads the book alone: what the mod records at
    /// 100 % is in it. With every account out, the one that goes on with
    /// paid usage credits is the last to get anything.
    #[test]
    fn what_starts_a_session_leaves_out_what_the_mod_records_as_spent_and_what_is_paid() {
        let now = 1_000_000_000_000;
        let reset = now + 30 * 3_600_000;
        let list = vec![acc("default"), acc("work")];
        let week = |used: f64, resets_ms: Option<u64>| Usage { five_hour: None, seven_day: Some(crate::accounts::Window { used, resets_ms }) };
        let of = |d: Usage, w: Usage| BTreeMap::from([("default".to_string(), d), ("work".to_string(), w)]);
        let mut b = Book::default();
        assert_eq!(starts_on(&b, &list, now).as_deref(), Some("default"));
        assert!(b.note_spent(&of(week(100.0, Some(reset)), week(99.0, Some(reset))), now));
        assert!(!b.note_spent(&of(week(100.0, Some(reset + 1_000)), week(99.0, Some(reset))), now), "the same window: not written again");
        assert_eq!((b.spent.clone(), starts_on(&b, &list, now).as_deref()), (BTreeMap::from([("default".into(), reset)]), Some("work")));
        assert_eq!(starts_on(&b, &list, reset).as_deref(), Some("default"), "past its reset");
        // Both out: the first, unless a turn goes through there.
        b.mark_out("work", &Limit { what: "weekly limit".into(), ..Default::default() }, Some(reset), now);
        assert_eq!((starts_on(&b, &list, now).as_deref(), paid_until(&b, "default", now)), (Some("default"), None));
        b.paid.insert("default".into(), now);
        assert_eq!((starts_on(&b, &list, now).as_deref(), paid_until(&b, "default", now)), (Some("work"), Some(reset)));
        b.paid.insert("work".into(), now);
        assert_eq!(starts_on(&b, &list, now).as_deref(), Some("default"), "both: the first");
        assert_eq!(starts_on(&b, &[], now), None);
        // Then nothing opens by itself, until the first is back.
        b.out.get_mut("work").unwrap().until_ms = Some(reset - 3_600_000);
        let why = format!("every Claude account is out of usage, the first until {}, and what starts now may be paid (usage credits)", when(reset - 3_600_000, now));
        assert_eq!(held(&b, &list, now), Some(why));
        assert_eq!((held(&b, &list, reset - 3_600_000), held(&b, &[], now)), (None, None));
        let mut one = b.clone();
        one.paid.remove("work");
        assert_eq!(held(&one, &list, now), None, "on that one it waits for the reset, and is never paid");
        // A window refilled since doesn't count, though the mod still reads it as spent.
        b.found_back("default", "fix-login", &[reset], now);
        assert!(!b.spent.contains_key("default") && !b.paid.contains_key("default"));
        assert!(!b.note_spent(&of(week(100.0, Some(reset)), week(99.0, Some(reset))), now), "{b:?}");
        assert_eq!(starts_on(&b, &list, now).as_deref(), Some("default"));
        // A reset not known is an hour from now at every look: not a new line in the file each time.
        assert!(b.note_spent(&of(week(100.0, None), week(0.0, None)), now));
        assert!(!b.note_spent(&of(week(100.0, None), week(0.0, None)), now + 15_000));
        assert!(b.note_spent(&of(week(100.0, None), week(0.0, None)), now + SPENT_MOVED_MS + 1));
        // Over: forgotten, the paid mark with it.
        b.paid.insert("default".into(), now);
        assert!(b.tidy(now + 2 * UNKNOWN_OUT_MS) && b.spent.is_empty() && b.paid.keys().eq(["work"]), "{b:?}");
        assert!(b.tidy(reset) && b.paid.is_empty() && b.out.is_empty());
        // Kept in failover.json.
        b.spent.insert("work".into(), reset);
        b.paid.insert("work".into(), now);
        assert_eq!(serde_json::from_str::<Book>(&serde_json::to_string(&b).unwrap()).unwrap(), b);
    }

    #[test]
    fn the_model_is_the_last_replys() {
        let dir = std::env::temp_dir().join(format!("tower-last-model-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.jsonl");
        let line = |kind: &str, model: &str| serde_json::json!({ "type": kind, "message": { "role": kind, "model": model, "content": "ok" } }).to_string();
        let lines = [line("assistant", "claude-fable-5-2"), line("assistant", "claude-opus-5-5"), line("user", "claude-haiku-5-5"), line("assistant", "<synthetic>"), "{not json".into()];
        std::fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(last_model(path.to_str().unwrap()).as_deref(), Some("claude-opus-5-5"));
        std::fs::write(&path, line("user", "x")).unwrap();
        assert_eq!(last_model(path.to_str().unwrap()), None);
        assert_eq!(last_model(dir.join("none.jsonl").to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_user_is_told_the_account_is_back_and_by_which_turn() {
        let now = 1_000_000_000_000;
        let out = Out { since_ms: now - 3_600_000, until_ms: Some(now + 3_600_000), limit: Limit { what: "weekly limit".into(), ..Default::default() }, ..Default::default() };
        let line = told_reset("default", "fix-login (sandbox)", &out, 3.6, now);
        assert_eq!(
            line,
            format!("The default account has usage again before its weekly limit reset (it was out until {}): a turn of fix-login (sandbox) went through at {}, and Claude Code counts 4% used.", when(now + 3_600_000, now), when(now, now))
        );
        let unknown = Out { until_ms: None, ..out };
        assert!(told_reset("default", "fix-login", &unknown, 0.0, now).starts_with("The default account has usage again before its weekly limit reset: a turn of fix-login"));
    }
}
