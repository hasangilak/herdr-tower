//! How tight memory is on this Mac, as macOS itself says: its memory
//! pressure level (`kern.memorystatus_vm_pressure_level`: normal, warning,
//! critical), how much of the RAM is free to use (`kern.memorystatus_level`,
//! the "memory free percentage" `memory_pressure` prints, of `hw.memsize`)
//! and the swap in use (`vm.swapusage`). Bug work (`crate::findings`) waits
//! while it is tight: a new space is a session, a tower, a worktree and
//! often a dev server more.
//!
//! Swap is the slow signal: macOS adds swap files as it needs them, so the
//! swap's own total is always nearly used, and pages stay in swap long after
//! the pressure is gone. So swap holds only while free memory is low too.
//!
//! `HERDER_TOWER_MEMORY` stands in for macOS (a test, a live check):
//! `pressure=warning,free=8,swap=12.5,ram=64` (free in percent, sizes in GB).

use std::process::Command;

/// macOS's memory pressure level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    #[default]
    Normal,
    Warning,
    Critical,
}

impl Pressure {
    /// From `kern.memorystatus_vm_pressure_level` (1, 2, 4).
    pub fn of_level(level: u64) -> Pressure {
        match level {
            4.. => Pressure::Critical,
            2 | 3 => Pressure::Warning,
            _ => Pressure::Normal,
        }
    }

    /// "normal", "warning", "critical" (or 1, 2, 4).
    pub fn of_word(w: &str) -> Pressure {
        match w.trim().to_ascii_lowercase().as_str() {
            "critical" | "4" => Pressure::Critical,
            "warning" | "warn" | "2" => Pressure::Warning,
            _ => Pressure::Normal,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Pressure::Normal => "normal",
            Pressure::Warning => "warning",
            Pressure::Critical => "critical",
        }
    }
}

/// What macOS says about memory now.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Memory {
    pub pressure: Pressure,
    /// Swap in use and in all, in MB.
    pub swap_used_mb: f64,
    pub swap_total_mb: f64,
    /// The share of the RAM free to use, in percent (None: not said).
    pub free_percent: Option<u64>,
    /// The RAM, in MB (0: not said).
    pub ram_mb: f64,
}

/// The test reading's name (`HERDER_TOWER_MEMORY`).
pub const FAKE: &str = "HERDER_TOWER_MEMORY";

impl Memory {
    /// As macOS says now (or `HERDER_TOWER_MEMORY`, when set). None: it
    /// didn't say (not a Mac, or sysctl failed).
    pub fn now() -> Option<Memory> {
        if let Some(fake) = std::env::var(FAKE).ok().filter(|v| !v.trim().is_empty()) {
            return Some(fake_of(&fake));
        }
        let out = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.memorystatus_vm_pressure_level", "vm.swapusage", "kern.memorystatus_level", "hw.memsize"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse(&String::from_utf8_lossy(&out.stdout))
    }

    pub fn swap_used_gb(&self) -> f64 {
        self.swap_used_mb / 1024.0
    }

    /// The RAM free to use, in GB (None: not said).
    pub fn free_gb(&self) -> Option<f64> {
        self.free_percent.filter(|_| self.ram_mb > 0.0).map(|p| self.ram_mb * p as f64 / 100.0 / 1024.0)
    }

    /// "memory pressure warning, 9.6 of 64 GB free (15%), 16.1 GB of swap in use".
    pub fn said(&self) -> String {
        let free = match (self.free_percent, self.free_gb()) {
            (Some(p), Some(gb)) => format!(", {gb:.1} of {:.0} GB free ({p}%)", self.ram_mb / 1024.0),
            (Some(p), None) => format!(", {p}% of the RAM free"),
            _ => String::new(),
        };
        format!("memory pressure {}{free}, {:.1} GB of swap in use", self.pressure.word(), self.swap_used_gb())
    }
}

/// `HERDER_TOWER_MEMORY`'s reading: `pressure=warning,free=8,swap=12.5,ram=64`.
pub fn fake_of(text: &str) -> Memory {
    let mut m = Memory { ram_mb: 64.0 * 1024.0, free_percent: Some(100), ..Default::default() };
    for part in text.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        let Some((k, v)) = part.split_once('=') else { continue };
        let n: f64 = v.trim().trim_end_matches(['%', 'G', 'g', 'B', 'b']).parse().unwrap_or(0.0);
        match k.trim() {
            "pressure" => m.pressure = Pressure::of_word(v),
            "free" => m.free_percent = Some(n.clamp(0.0, 100.0) as u64),
            "swap" => m.swap_used_mb = n * 1024.0,
            "ram" => m.ram_mb = n * 1024.0,
            _ => {}
        }
    }
    m.swap_total_mb = m.swap_used_mb;
    m
}

/// `sysctl -n kern.memorystatus_vm_pressure_level vm.swapusage
/// kern.memorystatus_level hw.memsize`'s lines: "2", "total = 18432.00M
/// used = 16482.50M  free = 1949.50M  (encrypted)", "15" and "68719476736"
/// (the last two may be missing).
pub fn parse(text: &str) -> Option<Memory> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let level: u64 = lines.next()?.parse().ok()?;
    let words: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let free_percent: Option<u64> = lines.next().and_then(|l| l.parse().ok()).filter(|p| *p <= 100);
    let ram_mb: f64 = lines.next().and_then(|l| l.parse::<f64>().ok()).map(|b| b / 1024.0 / 1024.0).unwrap_or(0.0);
    // "used = 16482.50M": the word, "=", the size with its unit.
    let field = |name: &str| -> f64 {
        words
            .windows(3)
            .find(|w| w[0] == name && w[1] == "=")
            .and_then(|w| {
                let v = w[2];
                let (n, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(v.len()));
                let n: f64 = n.parse().ok()?;
                Some(match unit {
                    "G" => n * 1024.0,
                    "K" => n / 1024.0,
                    _ => n,
                })
            })
            .unwrap_or(0.0)
    };
    Some(Memory { pressure: Pressure::of_level(level), swap_used_mb: field("used"), swap_total_mb: field("total"), free_percent, ram_mb })
}

/// Waiting for memory (`[findings] memory`): from this level on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Guard {
    #[default]
    Off,
    Warning,
    Critical,
}

impl Guard {
    /// "warning" (and anything unknown: the safe side), "critical", "off".
    pub fn of(word: &str) -> Guard {
        match word.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "none" | "false" => Guard::Off,
            "critical" => Guard::Critical,
            _ => Guard::Warning,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Guard::Off => "off",
            Guard::Warning => "warning",
            Guard::Critical => "critical",
        }
    }

    /// Whether `m` is as tight as this guards against.
    pub fn holds(self, m: &Memory) -> bool {
        match self {
            Guard::Off => false,
            Guard::Warning => m.pressure >= Pressure::Warning,
            Guard::Critical => m.pressure >= Pressure::Critical,
        }
    }
}

/// When memory is too tight for more bug work (`[findings] memory`,
/// `min_free_percent`, `max_swap_gb`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Thresholds {
    /// From this pressure level on.
    pub pressure: Guard,
    /// Below this share of the RAM free (0: never).
    pub min_free_percent: u64,
    /// From this much swap on (0: never), while free memory is low too:
    /// under twice `min_free_percent` (or not said).
    pub max_swap_gb: u64,
}

impl Thresholds {
    /// Whether any of them is set (else macOS needn't be asked).
    pub fn on(&self) -> bool {
        self.pressure != Guard::Off || self.min_free_percent > 0 || self.max_swap_gb > 0
    }

    /// Why `m` is too tight (None: it isn't).
    pub fn tight(&self, m: &Memory) -> Option<String> {
        if self.pressure.holds(m) {
            return Some(format!("macOS reports {}", m.said()));
        }
        if self.min_free_percent > 0
            && let Some(p) = m.free_percent
            && p < self.min_free_percent
        {
            return Some(format!("{}, under {}% free", m.said(), self.min_free_percent));
        }
        let low = self.min_free_percent == 0 || m.free_percent.is_none_or(|p| p < self.min_free_percent * 2);
        if self.max_swap_gb > 0 && m.swap_used_gb() >= self.max_swap_gb as f64 && low {
            return Some(format!("{}, at most {} GB of swap while under {}% is free", m.said(), self.max_swap_gb, self.min_free_percent * 2));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_says_how_tight_memory_is() {
        let m = parse("2\ntotal = 18432.00M  used = 16482.50M  free = 1949.50M  (encrypted)\n").unwrap();
        assert_eq!(m.pressure, Pressure::Warning);
        assert!((m.swap_used_gb() - 16.096).abs() < 0.01 && (m.swap_total_mb - 18432.0).abs() < 0.01, "{m:?}");
        assert_eq!(m.said(), "memory pressure warning, 16.1 GB of swap in use");
        let calm = parse("1\ntotal = 0.00M  used = 0.00M  free = 0.00M  (encrypted)").unwrap();
        assert_eq!((calm.pressure, calm.swap_used_mb), (Pressure::Normal, 0.0));
        assert_eq!(
            parse("4\ntotal = 2.00G  used = 1.50G  free = 512.00M").unwrap(),
            Memory { pressure: Pressure::Critical, swap_used_mb: 1536.0, swap_total_mb: 2048.0, ..Default::default() }
        );
        // With the free share and the RAM: what `memory_pressure` calls the free percentage.
        let full = parse("1\ntotal = 0.00M  used = 0.00M  free = 0.00M  (encrypted)\n15\n68719476736\n").unwrap();
        assert_eq!((full.free_percent, full.ram_mb), (Some(15), 65536.0));
        assert_eq!(full.said(), "memory pressure normal, 9.6 of 64 GB free (15%), 0.0 GB of swap in use");
        assert!(parse("").is_none() && parse("not a level").is_none());
        // Waiting from warning on (the default), from critical on, or never.
        let (warn, crit) = (Memory { pressure: Pressure::Warning, ..calm }, Memory { pressure: Pressure::Critical, ..calm });
        assert!(Guard::of("warning").holds(&warn) && Guard::of("Warning").holds(&crit) && !Guard::of("warning").holds(&calm));
        assert!(!Guard::of("critical").holds(&warn) && Guard::of("critical").holds(&crit));
        assert!(!Guard::of("off").holds(&crit));
        assert_eq!(Guard::of("whatever"), Guard::Warning, "unknown: the safe side");
    }

    #[test]
    fn bug_work_waits_for_low_free_memory_pressure_or_swap_while_memory_is_low() {
        let t = Thresholds { pressure: Guard::Warning, min_free_percent: 15, max_swap_gb: 8 };
        let calm = fake_of("pressure=normal,free=70,swap=0");
        assert_eq!(t.tight(&calm), None);
        // Free memory under its floor.
        let low = fake_of("free=10");
        assert!(t.tight(&low).is_some_and(|w| w.contains("6.4 of 64 GB free (10%)") && w.contains("under 15% free")), "{:?}", t.tight(&low));
        // Pressure, whatever is free.
        assert!(t.tight(&fake_of("pressure=warning,free=60")).is_some_and(|w| w.starts_with("macOS reports memory pressure warning")));
        // Swap left over from a tight hour, with plenty free now: no hold (pages stay in swap).
        assert_eq!(t.tight(&fake_of("pressure=normal,free=70,swap=9")), None);
        // Swap with little free: a hold.
        assert!(t.tight(&fake_of("free=25,swap=9")).is_some_and(|w| w.contains("at most 8 GB of swap")));
        // Off, all three.
        let off = Thresholds { pressure: Guard::Off, min_free_percent: 0, max_swap_gb: 0 };
        assert!(!off.on() && off.tight(&fake_of("pressure=critical,free=1,swap=40")).is_none());
        // The test reading stands in for macOS.
        let fake = fake_of("pressure=critical,free=5,swap=11.5,ram=64");
        assert_eq!((fake.pressure, fake.free_percent, fake.swap_used_gb()), (Pressure::Critical, Some(5), 11.5));
    }
}
